//! Bounded summary, stitched digest, and deep search for one Codex thread.
//!
//! `summarize` keeps a head/tail slice. `load` and `iter_prompts` stream every
//! segment once. Compressed rollouts are decoded with `zstd_io` (pure Rust).
//! Deep search uses the child segment's byte cap, not its ordinal cap, and a
//! read or decode error means "not found".

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, Read};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::parser::{
    branch_of, cli_version, compaction_message, content_text, entrypoint, is_subagent, patch_paths,
    prompt_from_record, record_ordinal, resolve_edited_path, timestamp_re, tool_args, tool_detail,
    tool_name, turn_context_re, user_role_re, ToolArgs,
};
use super::stitch::{self, Segment};
use super::store::{self, meta_payload};
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::{choose_title, is_generic};
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{
    block_text, load_json_object, normalize_text, parse_timestamp, parse_timestamp_str,
};
use crate::zstd_io::{cached_scan, open_line_reader, scan_cache_key, ScanCacheKey};

const HEAD_BYTES: usize = 512_000;
const HEAD_RECORDS: usize = 120;
const TAIL_BYTES: usize = 1_000_000;
const META_BYTES: usize = 256_000;
const META_RECORDS: usize = 20;
const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_TEXTS: usize = 3;
const MAX_TOOLS: usize = 8;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED: usize = 30;
const CONTAINS_CHUNK: usize = 4 * 1024 * 1024;
const CONTAINS_OVERLAP: usize = 512;

struct ScanLines {
    head: Vec<Vec<u8>>,
    tail: Vec<Vec<u8>>,
}

enum Step {
    Next,
    Stop,
}

#[derive(Hash, Eq, PartialEq)]
enum Dedup {
    Ordinal(i64),
    At(usize, i64),
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

type MetaMap = HashMap<ScanCacheKey, Option<Map<String, Value>>>;

fn meta_cache() -> &'static Mutex<MetaMap> {
    static CACHE: OnceLock<Mutex<MetaMap>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(test)]
pub(super) fn clear_meta_cache() {
    lock(meta_cache()).clear();
}

pub(super) fn remember_meta(path: &Path, meta: &Map<String, Value>) {
    let Some(key) = scan_cache_key(path) else {
        return;
    };
    lock(meta_cache()).insert(key, Some(meta.clone()));
}

pub(super) fn session_meta(path: &Path) -> Option<Map<String, Value>> {
    let key = scan_cache_key(path)?;
    if let Some(hit) = lock(meta_cache()).get(&key) {
        return hit.clone();
    }
    let meta = read_meta_limited(path);
    lock(meta_cache()).insert(key, meta.clone());
    meta
}

fn is_compressed(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".zst"))
}

fn open_reader(path: &Path) -> FmsResult<Box<dyn BufRead + Send>> {
    open_line_reader(path, is_compressed(path))
}

fn read_raw(reader: &mut dyn BufRead, compressed: bool, path: &Path) -> FmsResult<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    match reader.read_until(b'\n', &mut buf) {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(buf)),
        Err(err) if compressed => Err(FmsError::Parse(format!(
            "cannot decompress {}: {err}",
            path.display()
        ))),
        Err(err) => Err(FmsError::Io(err.to_string())),
    }
}

fn read_meta_limited(path: &Path) -> Option<Map<String, Value>> {
    let compressed = is_compressed(path);
    let mut reader = open_reader(path).ok()?;
    let mut total = 0usize;
    let mut count = 0usize;
    loop {
        let raw = match read_raw(&mut *reader, compressed, path) {
            Ok(Some(raw)) => raw,
            Ok(None) => break,
            Err(_) => return None,
        };
        total += raw.len();
        count += 1;
        if let Some(record) = load_json_object(&raw) {
            if record.get("type").and_then(Value::as_str) == Some("session_meta") {
                return meta_payload(&record);
            }
        }
        if total >= META_BYTES || count >= META_RECORDS {
            break;
        }
    }
    None
}

fn scan_session(path: &Path) -> FmsResult<Arc<ScanLines>> {
    cached_scan(scan_cache_key(path), HEAD_BYTES + TAIL_BYTES, || {
        scan_uncached(path)
    })
}

fn scan_uncached(path: &Path) -> FmsResult<ScanLines> {
    let compressed = is_compressed(path);
    let mut reader = open_reader(path)?;
    let mut head = Vec::new();
    let mut tail = VecDeque::new();
    let mut head_total = 0usize;
    let mut tail_total = 0usize;
    let mut head_done = false;
    loop {
        let Some(raw) = read_raw(&mut *reader, compressed, path)? else {
            break;
        };
        if !head_done {
            head_total += raw.len();
            head.push(raw);
            if head.len() >= HEAD_RECORDS || head_total >= HEAD_BYTES {
                head_done = true;
            }
            continue;
        }
        tail_total += raw.len();
        tail.push_back(raw);
        while tail_total > TAIL_BYTES && tail.len() > 1 {
            if let Some(dropped) = tail.pop_front() {
                tail_total = tail_total.saturating_sub(dropped.len());
            }
        }
    }
    Ok(ScanLines {
        head,
        tail: tail.into_iter().collect(),
    })
}

fn read_head_records(path: &Path) -> FmsResult<Vec<Map<String, Value>>> {
    let compressed = is_compressed(path);
    let mut reader = open_reader(path)?;
    let mut total = 0usize;
    let mut count = 0usize;
    let mut records = Vec::new();
    loop {
        let Some(raw) = read_raw(&mut *reader, compressed, path)? else {
            break;
        };
        total += raw.len();
        count += 1;
        if let Some(record) = load_json_object(&raw) {
            records.push(record);
        }
        if total >= HEAD_BYTES || count >= HEAD_RECORDS {
            break;
        }
    }
    Ok(records)
}

fn parse_records(lines: &[Vec<u8>]) -> Vec<Map<String, Value>> {
    lines
        .iter()
        .filter_map(|raw| load_json_object(raw))
        .collect()
}

fn stream_records(
    path: &Path,
    mut visit: impl FnMut(i64, &Map<String, Value>) -> FmsResult<Step>,
) -> FmsResult<()> {
    let compressed = is_compressed(path);
    let mut reader = open_reader(path)?;
    let mut position = 0i64;
    loop {
        let Some(raw) = read_raw(&mut *reader, compressed, path)? else {
            break;
        };
        let Some(record) = load_json_object(&raw) else {
            continue;
        };
        if matches!(visit(position, &record)?, Step::Stop) {
            break;
        }
        position += 1;
    }
    Ok(())
}

fn string_field(meta: &Map<String, Value>, key: &str) -> String {
    meta.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn session_id_of(meta: &Map<String, Value>, path: &Path) -> String {
    for key in ["id", "session_id"] {
        if let Some(Value::String(text)) = meta.get(key) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    let parsed = store::session_id_for(path);
    if parsed.is_empty() {
        path.file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        parsed
    }
}

fn record_time(record: &Map<String, Value>) -> Option<DateTime<Utc>> {
    record.get("timestamp").and_then(parse_timestamp)
}

fn explicit_ordinal(record: &Map<String, Value>) -> Option<i64> {
    record.get("ordinal").and_then(Value::as_i64)
}

fn first_prompt(records: &[Map<String, Value>], cap: Option<i64>) -> String {
    for (position, record) in records.iter().enumerate() {
        if let Some(limit) = cap {
            if record_ordinal(record, position as i64) >= limit {
                break;
            }
        }
        let text = prompt_from_record(record);
        if !text.is_empty() {
            return block_text(&text, MAX_PROMPT_CHARS);
        }
    }
    String::new()
}

fn last_prompt_from_records(records: &[Map<String, Value>]) -> String {
    for record in records.iter().rev() {
        let text = prompt_from_record(record);
        if !text.is_empty() {
            return block_text(&text, MAX_PROMPT_CHARS);
        }
    }
    String::new()
}

fn last_prompt_from_lines(lines: &[Vec<u8>]) -> String {
    for raw in lines.iter().rev() {
        let text = String::from_utf8_lossy(raw);
        if !user_role_re().is_match(&text) {
            continue;
        }
        let Some(record) = load_json_object(raw) else {
            continue;
        };
        let prompt = prompt_from_record(&record);
        if !prompt.is_empty() {
            return block_text(&prompt, MAX_PROMPT_CHARS);
        }
    }
    String::new()
}

fn model_from_payload(payload: &Map<String, Value>) -> String {
    payload
        .get("model")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("")
        .to_string()
}

fn model_from_record(record: &Map<String, Value>) -> String {
    if record.get("type").and_then(Value::as_str) != Some("turn_context") {
        return String::new();
    }
    record
        .get("payload")
        .and_then(Value::as_object)
        .map(model_from_payload)
        .unwrap_or_default()
}

fn model_from_lines(lines: &[Vec<u8>]) -> String {
    for raw in lines.iter().rev() {
        let text = String::from_utf8_lossy(raw);
        if !turn_context_re().is_match(&text) {
            continue;
        }
        let Some(record) = load_json_object(raw) else {
            continue;
        };
        let model = model_from_record(&record);
        if !model.is_empty() {
            return model;
        }
    }
    String::new()
}

fn model_from_records(records: &[Map<String, Value>]) -> String {
    let mut model = String::new();
    for record in records {
        let next = model_from_record(record);
        if !next.is_empty() {
            model = next;
        }
    }
    model
}

fn latest_timestamp(lines: &[Vec<u8>]) -> Option<DateTime<Utc>> {
    for raw in lines.iter().rev() {
        let text = String::from_utf8_lossy(raw);
        let Some(caps) = timestamp_re().captures(&text) else {
            continue;
        };
        let Some(stamp) = caps.get(1) else {
            continue;
        };
        if let Some(parsed) = parse_timestamp_str(stamp.as_str()) {
            return Some(parsed);
        }
    }
    None
}

fn kind_of(record: &Map<String, Value>) -> &str {
    record.get("type").and_then(Value::as_str).unwrap_or("")
}

fn content_kind(payload: &Map<String, Value>) -> &str {
    payload.get("type").and_then(Value::as_str).unwrap_or("")
}

fn take_exchange(exchanges: &mut VecDeque<Exchange>, current: &mut Option<Exchange>) {
    let Some(exchange) = current.take() else {
        return;
    };
    if exchange.user_text.is_empty()
        && exchange.assistant_texts.is_empty()
        && exchange.tools.is_empty()
    {
        return;
    }
    if exchanges.len() == MAX_EXCHANGES {
        exchanges.pop_front();
    }
    exchanges.push_back(exchange);
}

fn trim_front<T>(items: &mut Vec<T>, max: usize) {
    if items.len() > max {
        let extra = items.len() - max;
        items.drain(0..extra);
    }
}

fn bump_edit(edited: &mut Vec<(String, usize)>, path: String) {
    if let Some((_, count)) = edited.iter_mut().find(|(existing, _)| existing == &path) {
        *count += 1;
        return;
    }
    edited.push((path, 1));
}

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    let scan = scan_session(path)?;
    let head_records = parse_records(&scan.head);
    let meta = head_records
        .iter()
        .find_map(meta_payload)
        .or_else(|| session_meta(path));
    let Some(meta) = meta else {
        return Err(FmsError::Parse(format!(
            "cannot read codex session metadata: {}",
            path.display()
        )));
    };
    remember_meta(path, &meta);
    if is_subagent(&meta) {
        return Err(FmsError::Parse(format!(
            "codex subagent session is not resumable: {}",
            path.display()
        )));
    }

    let segments = stitch::chain(path, Some(&meta));
    let oldest = segments
        .first()
        .map(|segment| segment.path.clone())
        .unwrap_or_else(|| path.to_path_buf());
    let oldest_cap = segments.first().and_then(|segment| segment.ordinal_cap);
    let same_file = oldest.as_path() == path;
    let oldest_owned = if same_file {
        None
    } else {
        Some(read_head_records(&oldest)?)
    };
    let oldest_records = oldest_owned.as_ref().unwrap_or(&head_records);
    let owned_oldest_meta = if same_file {
        None
    } else {
        session_meta(&oldest)
    };
    let oldest_meta = if same_file {
        Some(&meta)
    } else {
        owned_oldest_meta.as_ref()
    };

    let recent: &[Vec<u8>] = if scan.tail.is_empty() {
        &scan.head
    } else {
        &scan.tail
    };
    let mut last_prompt = last_prompt_from_lines(recent);
    if last_prompt.is_empty() {
        last_prompt = last_prompt_from_records(&head_records);
    }
    let mut opening = first_prompt(oldest_records, oldest_cap);
    if opening.is_empty() {
        opening = first_prompt(&head_records, None);
    }
    if opening.is_empty() {
        opening.clone_from(&last_prompt);
    }

    let session_id = session_id_of(&meta, path);
    let indexed = store::index_entries();
    let index_title = indexed
        .get(&session_id)
        .map(|entry| entry.title.clone())
        .unwrap_or_default();
    let index_updated = indexed.get(&session_id).and_then(|entry| entry.updated);
    let mut title = if !index_title.is_empty() && !is_generic(&index_title) {
        index_title
    } else {
        String::new()
    };
    if title.is_empty() {
        title = choose_title(&opening, &last_prompt);
        if title.is_empty() {
            title.clone_from(&session_id);
        }
    }

    let mut model = model_from_lines(recent);
    if model.is_empty() {
        model = model_from_records(&head_records);
    }

    let mut started = oldest_meta.and_then(|item| {
        item.get("timestamp")
            .and_then(parse_timestamp)
            .or_else(|| item.get("created_at").and_then(parse_timestamp))
    });
    if started.is_none() {
        started = oldest_records.iter().find_map(record_time);
    }
    let updated = latest_timestamp(recent)
        .or(index_updated)
        .or(started)
        .or_else(|| store::file_mtime(path))
        .unwrap_or_else(Utc::now);
    if started.is_none() {
        started = Some(updated);
    }

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: path.to_path_buf(),
        cwd: string_field(&meta, "cwd"),
        updated,
        title,
        first_prompt: opening,
        last_prompt,
        started,
        branch: branch_of(&meta),
        model,
        entrypoint: entrypoint(&meta),
        version: cli_version(&meta),
        size_bytes: store::file_size(path),
        variants: VARIANTS.to_string(),
        archived: store::is_archived(path),
        ref_id: String::new(),
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let mut prompts = Vec::new();
    let mut seen = HashSet::new();
    for (index, segment) in stitch::chain(&summary.path, None).iter().enumerate() {
        stream_records(&segment.path, |position, record| {
            let key = if let Some(ordinal) = explicit_ordinal(record) {
                if segment.ordinal_cap.is_some_and(|cap| ordinal >= cap) {
                    return Ok(Step::Stop);
                }
                Dedup::Ordinal(ordinal)
            } else {
                Dedup::At(index, position)
            };
            if !seen.insert(key) {
                return Ok(Step::Next);
            }
            let text = prompt_from_record(record);
            if text.is_empty() {
                return Ok(Step::Next);
            }
            prompts.push(UserPrompt {
                text,
                timestamp: record_time(record),
            });
            Ok(Step::Next)
        })?;
    }
    Ok(Box::new(prompts.into_iter()))
}

struct Digest {
    summary: SessionSummary,
    exchanges: VecDeque<Exchange>,
    current: Option<Exchange>,
    tool_counts: std::collections::BTreeMap<String, usize>,
    recent_tools: VecDeque<ToolCall>,
    edited: Vec<(String, usize)>,
    cwd: String,
    model: String,
    first_prompt: String,
    last_prompt: String,
    /// Parsed-record clock. `updated` starts at the summary value so a truncated
    /// tail timestamp (visible to the raw regex, not to JSON) is not moved backward.
    started: Option<DateTime<Utc>>,
    updated: DateTime<Utc>,
    compact_summary: String,
    turn_count: usize,
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut digest = Digest {
        cwd: summary.cwd.clone(),
        model: summary.model.clone(),
        first_prompt: summary.first_prompt.clone(),
        last_prompt: summary.last_prompt.clone(),
        started: summary.started,
        updated: summary.updated,
        summary: summary.clone(),
        exchanges: VecDeque::new(),
        current: None,
        tool_counts: std::collections::BTreeMap::new(),
        recent_tools: VecDeque::new(),
        edited: Vec::new(),
        compact_summary: String::new(),
        turn_count: 0,
    };

    let segments = stitch::chain(&digest.summary.path, None);
    for segment in &segments {
        digest.apply_segment(segment)?;
    }
    take_exchange(&mut digest.exchanges, &mut digest.current);

    if digest.first_prompt.is_empty() {
        digest.first_prompt.clone_from(&digest.last_prompt);
    }
    if !digest.cwd.is_empty() {
        digest.summary.cwd.clone_from(&digest.cwd);
    }
    digest.summary.model.clone_from(&digest.model);
    digest.summary.first_prompt.clone_from(&digest.first_prompt);
    digest.summary.last_prompt.clone_from(&digest.last_prompt);
    digest.summary.started = digest.started;
    digest.summary.updated = digest.updated;
    if digest.summary.title.is_empty() {
        let chosen = choose_title(&digest.first_prompt, &digest.last_prompt);
        if !chosen.is_empty() {
            digest.summary.title = chosen;
        }
    }

    let start = digest.edited.len().saturating_sub(MAX_EDITED);
    let edited_files = digest.edited[start..]
        .iter()
        .map(|(path, count)| EditedFile {
            path: path.clone(),
            count: *count,
        })
        .collect();

    Ok(SessionDetail {
        summary: digest.summary,
        compact_summary: digest.compact_summary,
        todos: Vec::new(),
        exchanges: digest.exchanges.into_iter().collect(),
        edited_files,
        tool_counts: digest.tool_counts,
        recent_tools: digest.recent_tools.into_iter().collect(),
        turn_count: digest.turn_count,
    })
}

impl Digest {
    fn apply_segment(&mut self, segment: &Segment) -> FmsResult<()> {
        stream_records(&segment.path, |position, record| {
            self.observe(segment, position, record)
        })
    }

    fn observe(
        &mut self,
        segment: &Segment,
        position: i64,
        record: &Map<String, Value>,
    ) -> FmsResult<Step> {
        if let Some(cap) = segment.ordinal_cap {
            if record_ordinal(record, position) >= cap {
                return Ok(Step::Stop);
            }
        }
        self.note_time(record_time(record));

        let kind = kind_of(record);
        if kind == "event_msg" {
            return Ok(Step::Next);
        }
        if kind == "session_meta" {
            self.note_meta(record);
            return Ok(Step::Next);
        }
        if kind == "turn_context" {
            self.note_turn(record);
            return Ok(Step::Next);
        }
        if kind == "compacted" {
            let message = compaction_message(record);
            if !message.trim().is_empty() {
                self.compact_summary = block_text(&message, MAX_SUMMARY_CHARS);
            }
            return Ok(Step::Next);
        }
        if kind != "response_item" {
            return Ok(Step::Next);
        }
        let Some(payload) = record.get("payload").and_then(Value::as_object) else {
            return Ok(Step::Next);
        };
        self.note_response(record, payload);
        Ok(Step::Next)
    }

    fn note_time(&mut self, timestamp: Option<DateTime<Utc>>) {
        let Some(timestamp) = timestamp else {
            return;
        };
        match self.started {
            None => self.started = Some(timestamp),
            Some(current) if timestamp < current => self.started = Some(timestamp),
            Some(_) => {}
        }
        if timestamp > self.updated {
            self.updated = timestamp;
        }
    }

    fn note_meta(&mut self, record: &Map<String, Value>) {
        let Some(payload) = record.get("payload").and_then(Value::as_object) else {
            return;
        };
        if let Some(value) = payload.get("cwd").and_then(Value::as_str) {
            if !value.is_empty() {
                self.cwd = value.to_string();
            }
        }
        let branch = branch_of(payload);
        if !branch.is_empty() {
            self.summary.branch = branch;
        }
        let version = cli_version(payload);
        if !version.is_empty() {
            self.summary.version = version;
        }
        let entry = entrypoint(payload);
        if !entry.is_empty() {
            self.summary.entrypoint = entry;
        }
    }

    fn note_turn(&mut self, record: &Map<String, Value>) {
        let Some(payload) = record.get("payload").and_then(Value::as_object) else {
            return;
        };
        if let Some(value) = payload.get("cwd").and_then(Value::as_str) {
            if !value.is_empty() {
                self.cwd = value.to_string();
            }
        }
        let next = model_from_payload(payload);
        if !next.is_empty() {
            self.model = next;
        }
    }

    fn note_response(&mut self, record: &Map<String, Value>, payload: &Map<String, Value>) {
        let text = prompt_from_record(record);
        if !text.is_empty() {
            let cleaned = block_text(&text, MAX_PROMPT_CHARS);
            take_exchange(&mut self.exchanges, &mut self.current);
            self.turn_count += 1;
            self.last_prompt.clone_from(&cleaned);
            if self.first_prompt.is_empty() {
                self.first_prompt.clone_from(&cleaned);
            }
            self.current = Some(Exchange {
                user_text: cleaned,
                timestamp: record_time(record),
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            });
            return;
        }

        let payload_kind = content_kind(payload);
        if payload_kind == "message"
            && payload.get("role").and_then(Value::as_str) == Some("assistant")
        {
            let text = content_text(payload);
            if text.trim().is_empty() {
                return;
            }
            let exchange = self.exchange_for(record_time(record));
            exchange
                .assistant_texts
                .push(block_text(&text, MAX_ASSISTANT_CHARS));
            trim_front(&mut exchange.assistant_texts, MAX_ASSISTANT_TEXTS);
            return;
        }
        if payload_kind != "custom_tool_call" && payload_kind != "function_call" {
            return;
        }
        let name = tool_name(payload);
        let args = tool_args(payload);
        let call = ToolCall {
            name: name.clone(),
            detail: tool_detail(&name, &args),
            timestamp: record_time(record),
        };
        {
            let exchange = self.exchange_for(record_time(record));
            exchange.tools.push(call.clone());
            trim_front(&mut exchange.tools, MAX_TOOLS);
        }
        *self.tool_counts.entry(name.clone()).or_insert(0) += 1;
        if self.recent_tools.len() == MAX_RECENT_TOOLS {
            self.recent_tools.pop_front();
        }
        self.recent_tools.push_back(call);
        if name == "apply_patch" {
            if let ToolArgs::Text(input) = &args {
                for raw in patch_paths(input) {
                    let edited_path = resolve_edited_path(&raw, &self.cwd);
                    if !edited_path.is_empty() {
                        bump_edit(&mut self.edited, edited_path);
                    }
                }
            }
        }
    }

    fn exchange_for(&mut self, timestamp: Option<DateTime<Utc>>) -> &mut Exchange {
        self.current.get_or_insert_with(|| Exchange {
            user_text: String::new(),
            timestamp,
            assistant_texts: Vec::new(),
            tools: Vec::new(),
        })
    }
}

pub(super) fn contains_tokens(summary: &SessionSummary, tokens: &[String]) -> bool {
    let mut remaining: HashSet<String> = tokens
        .iter()
        .map(|token| normalize_text(token))
        .filter(|token| !token.is_empty())
        .collect();
    if remaining.is_empty() {
        return true;
    }
    for segment in stitch::chain(&summary.path, None) {
        if scan_segment(&segment, &mut remaining).is_err() {
            return false;
        }
        if remaining.is_empty() {
            return true;
        }
    }
    remaining.is_empty()
}

fn scan_segment(segment: &Segment, remaining: &mut HashSet<String>) -> Result<(), ()> {
    let mut reader = open_reader(&segment.path).map_err(|_| ())?;
    let mut buf = vec![0u8; CONTAINS_CHUNK];
    let mut overlap = Vec::new();
    let mut consumed = 0u64;
    loop {
        let read = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return Err(()),
        };
        let mut end = read;
        if let Some(cap) = segment.byte_cap {
            if consumed >= cap {
                break;
            }
            let room = usize::try_from(cap - consumed).unwrap_or(usize::MAX);
            if end > room {
                end = room;
            }
        }
        consumed += end as u64;
        let mut data = Vec::with_capacity(overlap.len() + end);
        data.extend_from_slice(&overlap);
        data.extend_from_slice(&buf[..end]);
        let text = String::from_utf8_lossy(&data);
        let normalized = normalize_text(&text);
        remaining.retain(|token| !normalized.contains(token));
        if remaining.is_empty() {
            return Ok(());
        }
        let start = data.len().saturating_sub(CONTAINS_OVERLAP);
        overlap.clear();
        overlap.extend_from_slice(&data[start..]);
        if segment.byte_cap.is_some_and(|cap| consumed >= cap) {
            break;
        }
    }
    Ok(())
}
