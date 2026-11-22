//! Bounded summarize plus single-pass `load` and `iter_prompts`.
//!
//! `summarize` stops the head scan at the first human prompt and reads only a
//! tail slice (512 KB, or 4 MB when that slice has no `last-prompt` record).
//! `load` and `iter_prompts` stream the file once and keep capped digests.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
#[cfg(test)]
use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;

use super::db;
use super::parser::{
    compact_summary_text, edited_path, is_edit_tool, is_tool_result, json_truthy, loose_model,
    meaningful_prompt, record_text, tool_detail,
};
use super::store;
use super::FamilyConfig;
use crate::error::FmsResult;
use crate::harnesses::common::choose_title;
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{block_text, load_json_object, parse_timestamp};

const HEAD_BYTES: usize = 2_000_000;
const HEAD_RECORDS: usize = 200;
pub(crate) const TAIL_BYTES: u64 = 512_000;
const TAIL_BYTES_EXTENDED: u64 = 4_000_000;
const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;

#[cfg(test)]
thread_local! {
    static SUMMARIZE_BYTES: Cell<u64> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_summarize_bytes() {
    SUMMARIZE_BYTES.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn summarize_bytes_read() -> u64 {
    SUMMARIZE_BYTES.with(|cell| cell.get())
}

fn note_bytes(count: u64) {
    #[cfg(test)]
    SUMMARIZE_BYTES.with(|cell| cell.set(cell.get().saturating_add(count)));
    #[cfg(not(test))]
    let _ = count;
}

struct HeadScan {
    cwd: String,
    branch: String,
    model: String,
    entrypoint: String,
    version: String,
    started: Option<DateTime<Utc>>,
    first_prompt: String,
}

pub(super) fn summarize(config: FamilyConfig, path: &Path) -> FmsResult<SessionSummary> {
    let meta = std::fs::metadata(path)?;
    let mtime = file_mtime(&meta);
    let head = scan_head(path);
    let tail = scan_tail(path);

    let mut branch = head.branch;
    let mut entrypoint = head.entrypoint;
    let mut version = head.version;
    let mut last_prompt = String::new();
    let mut last_human = String::new();
    let mut updated: Option<DateTime<Utc>> = None;

    for record in &tail {
        if let Some(timestamp) = record.get("timestamp").and_then(parse_timestamp) {
            if updated.map(|current| timestamp > current).unwrap_or(true) {
                updated = Some(timestamp);
            }
        }
        assign_string(&mut branch, record.get("gitBranch"));
        assign_string(&mut entrypoint, record.get("entrypoint"));
        assign_string(&mut version, record.get("version"));
        if record.get("type").and_then(Value::as_str) == Some("last-prompt") {
            if let Some(candidate) = record.get("lastPrompt").and_then(Value::as_str) {
                if let Some(cleaned) = meaningful_prompt(candidate) {
                    last_prompt = block_text(&cleaned, MAX_PROMPT_CHARS);
                }
            }
        }
        if let Some(cleaned) = human_prompt_text(record) {
            last_human = block_text(&cleaned, MAX_PROMPT_CHARS);
        }
    }

    if last_prompt.is_empty() {
        last_prompt.clone_from(&last_human);
    }
    let mut first_prompt = head.first_prompt;
    if first_prompt.is_empty() {
        first_prompt = if last_human.is_empty() {
            last_prompt.clone()
        } else {
            last_human
        };
    }

    let session_id = session_id_of(path);
    let chosen = choose_title(&first_prompt, &last_prompt);
    let title = if chosen.is_empty() {
        session_id.clone()
    } else {
        chosen
    };

    Ok(SessionSummary {
        harness: config.name.to_string(),
        session_id: session_id.clone(),
        path: path.to_path_buf(),
        cwd: head.cwd,
        updated: updated.unwrap_or(mtime),
        title,
        first_prompt,
        last_prompt,
        started: head.started,
        branch,
        model: head.model,
        entrypoint,
        version,
        size_bytes: meta.len(),
        variants: config.variants.to_string(),
        archived: db::is_archived(config, &session_id),
        ref_id: String::new(),
    })
}

pub(super) fn load_session(
    config: FamilyConfig,
    summary: &SessionSummary,
) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited_order: Vec<String> = Vec::new();
    let mut edited_counts: HashMap<String, usize> = HashMap::new();
    let mut cwd = summary.cwd.clone();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut compact_summary = String::new();
    let mut turn_count = 0usize;

    for record in crate::util::iter_file_records(&summary.path) {
        if json_truthy(record.get("isSidechain")) {
            continue;
        }
        let timestamp = record.get("timestamp").and_then(parse_timestamp);
        if let Some(ts) = timestamp {
            if started.map(|current| ts < current).unwrap_or(true) {
                started = Some(ts);
            }
            if ts > updated {
                updated = ts;
            }
        }
        assign_nonempty(&mut cwd, record.get("cwd"));
        assign_string(&mut summary.branch, record.get("gitBranch"));
        assign_string(&mut summary.entrypoint, record.get("entrypoint"));
        assign_string(&mut summary.version, record.get("version"));

        match record.get("type").and_then(Value::as_str) {
            Some("user") => {
                if json_truthy(record.get("isCompactSummary")) {
                    let text = compact_summary_text(&record);
                    let trimmed = text.trim();
                    if !trimmed.is_empty() && !trimmed.starts_with("Conversation compacted") {
                        compact_summary = block_text(&text, MAX_SUMMARY_CHARS);
                    }
                    continue;
                }
                if json_truthy(record.get("isMeta")) || is_tool_result(&record) {
                    continue;
                }
                let Some(cleaned) = meaningful_prompt(&record_text(&record)) else {
                    continue;
                };
                push_exchange(&mut exchanges, current.take());
                let user_text = block_text(&cleaned, MAX_PROMPT_CHARS);
                current = Some(Exchange {
                    user_text: user_text.clone(),
                    timestamp,
                    assistant_texts: Vec::new(),
                    tools: Vec::new(),
                });
                turn_count += 1;
                last_prompt.clone_from(&user_text);
                if first_prompt.is_empty() {
                    first_prompt.clone_from(&user_text);
                }
            }
            Some("assistant") => {
                consume_assistant(
                    &record,
                    timestamp,
                    &cwd,
                    &mut AssistantAccum {
                        current: &mut current,
                        tool_counts: &mut tool_counts,
                        recent_tools: &mut recent_tools,
                        edited_order: &mut edited_order,
                        edited_counts: &mut edited_counts,
                    },
                );
            }
            _ => {}
        }
    }
    push_exchange(&mut exchanges, current.take());

    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if !cwd.is_empty() {
        summary.cwd = cwd;
    }
    summary.first_prompt.clone_from(&first_prompt);
    summary.last_prompt.clone_from(&last_prompt);
    summary.started = started;
    summary.updated = updated;
    let chosen = choose_title(&first_prompt, &last_prompt);
    if !chosen.is_empty() {
        summary.title = chosen;
    }

    let start = edited_order.len().saturating_sub(MAX_EDITED_FILES);
    let edited_files = edited_order[start..]
        .iter()
        .map(|path| EditedFile {
            path: path.clone(),
            count: edited_counts.get(path).copied().unwrap_or(1),
        })
        .collect();
    let todos = store::load_todos(&store::home_path(config), &summary.session_id);

    Ok(SessionDetail {
        summary,
        compact_summary,
        todos,
        exchanges: exchanges.into_iter().collect(),
        edited_files,
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    Ok(Box::new(PromptIter {
        inner: crate::util::iter_file_records(&summary.path),
    }))
}

struct PromptIter {
    inner: Box<dyn Iterator<Item = Map<String, Value>>>,
}

impl Iterator for PromptIter {
    type Item = UserPrompt;

    fn next(&mut self) -> Option<Self::Item> {
        for record in self.inner.by_ref() {
            if json_truthy(record.get("isSidechain")) {
                continue;
            }
            let Some(text) = human_prompt_text(&record) else {
                continue;
            };
            return Some(UserPrompt {
                text,
                timestamp: record.get("timestamp").and_then(parse_timestamp),
            });
        }
        None
    }
}

fn scan_head(path: &Path) -> HeadScan {
    let mut scan = HeadScan {
        cwd: String::new(),
        branch: String::new(),
        model: String::new(),
        entrypoint: String::new(),
        version: String::new(),
        started: None,
        first_prompt: String::new(),
    };
    let Ok(file) = File::open(path) else {
        return scan;
    };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut total = 0usize;
    let mut count = 0usize;

    loop {
        buf.clear();
        let Ok(read) = reader.read_until(b'\n', &mut buf) else {
            break;
        };
        if read == 0 {
            break;
        }
        note_bytes(read as u64);
        total += read;
        count += 1;
        if let Some(record) = load_json_object(&buf) {
            if scan.started.is_none() {
                scan.started = record.get("timestamp").and_then(parse_timestamp);
            }
            let record_type = record.get("type").and_then(Value::as_str);
            if scan.cwd.is_empty() && record_type == Some("workspace-directories") {
                if let Some(directory) = record
                    .get("directories")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
                    .and_then(Value::as_str)
                {
                    if !directory.is_empty() {
                        scan.cwd = directory.to_string();
                    }
                }
            }
            if scan.model.is_empty() && record_type == Some("runtime-config") {
                let model = loose_model(record.get("model"));
                if !model.is_empty() {
                    scan.model = model;
                }
            }
            assign_if_empty(&mut scan.cwd, record.get("cwd"));
            assign_if_empty(&mut scan.branch, record.get("gitBranch"));
            assign_if_empty(&mut scan.entrypoint, record.get("entrypoint"));
            assign_if_empty(&mut scan.version, record.get("version"));
            if let Some(cleaned) = human_prompt_text(&record) {
                scan.first_prompt = block_text(&cleaned, MAX_PROMPT_CHARS);
                break;
            }
        }
        if total >= HEAD_BYTES || count >= HEAD_RECORDS {
            break;
        }
    }
    scan
}

fn scan_tail(path: &Path) -> Vec<Map<String, Value>> {
    let tail = read_tail_records(path, TAIL_BYTES);
    if tail
        .iter()
        .any(|record| record.get("type").and_then(Value::as_str) == Some("last-prompt"))
    {
        return tail;
    }
    read_tail_records(path, TAIL_BYTES_EXTENDED)
}

fn read_tail_records(path: &Path, max_bytes: u64) -> Vec<Map<String, Value>> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let size = meta.len();
    if size == 0 {
        return Vec::new();
    }
    let start = size.saturating_sub(max_bytes);
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        return Vec::new();
    }
    note_bytes(data.len() as u64);

    let mut lines: Vec<&[u8]> = data.split(|&byte| byte == b'\n').collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    if let Some(last) = lines.last() {
        if last.is_empty() || load_json_object(last).is_none() {
            lines.pop();
        }
    }
    lines.into_iter().filter_map(load_json_object).collect()
}

fn human_prompt_text(record: &Map<String, Value>) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("user") {
        return None;
    }
    if json_truthy(record.get("isCompactSummary"))
        || json_truthy(record.get("isMeta"))
        || json_truthy(record.get("isSidechain"))
        || is_tool_result(record)
    {
        return None;
    }
    meaningful_prompt(&record_text(record))
}

struct AssistantAccum<'a> {
    current: &'a mut Option<Exchange>,
    tool_counts: &'a mut BTreeMap<String, usize>,
    recent_tools: &'a mut VecDeque<ToolCall>,
    edited_order: &'a mut Vec<String>,
    edited_counts: &'a mut HashMap<String, usize>,
}

fn consume_assistant(
    record: &Map<String, Value>,
    timestamp: Option<DateTime<Utc>>,
    cwd: &str,
    accum: &mut AssistantAccum<'_>,
) {
    let AssistantAccum {
        current,
        tool_counts,
        recent_tools,
        edited_order,
        edited_counts,
    } = accum;
    let Some(content) = record
        .get("message")
        .and_then(Value::as_object)
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
    else {
        return;
    };
    for block in content {
        let Some(block) = block.as_object() else {
            continue;
        };
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let Some(text) = block.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if text.trim().is_empty() {
                    continue;
                }
                let exchange = ensure_exchange(current, timestamp);
                push_last(
                    &mut exchange.assistant_texts,
                    block_text(text, MAX_ASSISTANT_CHARS),
                    MAX_ASSISTANT_BLOCKS,
                );
            }
            Some("tool_use") => {
                let name = tool_name(block.get("name"));
                let input = block.get("input");
                let call = ToolCall {
                    name: name.clone(),
                    detail: tool_detail(&name, input),
                    timestamp,
                };
                let exchange = ensure_exchange(current, timestamp);
                push_last(&mut exchange.tools, call.clone(), MAX_TOOLS_PER_EXCHANGE);
                *tool_counts.entry(name.clone()).or_insert(0) += 1;
                if recent_tools.len() == MAX_RECENT_TOOLS {
                    recent_tools.pop_front();
                }
                recent_tools.push_back(call);
                if is_edit_tool(&name) {
                    let path = edited_path(input, cwd);
                    if !path.is_empty() {
                        touch_edited(edited_order, edited_counts, path);
                    }
                }
            }
            _ => {}
        }
    }
}

fn ensure_exchange(
    current: &mut Option<Exchange>,
    timestamp: Option<DateTime<Utc>>,
) -> &mut Exchange {
    current.get_or_insert_with(|| Exchange {
        user_text: String::new(),
        timestamp,
        assistant_texts: Vec::new(),
        tools: Vec::new(),
    })
}

fn push_exchange(exchanges: &mut VecDeque<Exchange>, current: Option<Exchange>) {
    let Some(current) = current else {
        return;
    };
    if current.user_text.is_empty()
        && current.assistant_texts.is_empty()
        && current.tools.is_empty()
    {
        return;
    }
    if exchanges.len() == MAX_EXCHANGES {
        exchanges.pop_front();
    }
    exchanges.push_back(current);
}

fn push_last<T>(items: &mut Vec<T>, item: T, max: usize) {
    items.push(item);
    if items.len() > max {
        let overflow = items.len() - max;
        items.drain(0..overflow);
    }
}

fn touch_edited(order: &mut Vec<String>, counts: &mut HashMap<String, usize>, path: String) {
    if let Some(position) = order.iter().position(|item| item == &path) {
        order.remove(position);
    }
    order.push(path.clone());
    *counts.entry(path).or_insert(0) += 1;
}

fn tool_name(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Number(number)) if !number.as_f64().is_some_and(|value| value == 0.0) => {
            if let Some(integer) = number.as_i64() {
                integer.to_string()
            } else {
                number.to_string()
            }
        }
        _ => "tool".to_string(),
    }
}

fn assign_string(slot: &mut String, value: Option<&Value>) {
    if let Some(text) = value.and_then(Value::as_str) {
        *slot = text.to_string();
    }
}

fn assign_nonempty(slot: &mut String, value: Option<&Value>) {
    if let Some(text) = value.and_then(Value::as_str) {
        if !text.is_empty() {
            *slot = text.to_string();
        }
    }
}

fn assign_if_empty(slot: &mut String, value: Option<&Value>) {
    if !slot.is_empty() {
        return;
    }
    if let Some(text) = value.and_then(Value::as_str) {
        if !text.is_empty() {
            *slot = text.to_string();
        }
    }
}

fn session_id_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn file_mtime(meta: &std::fs::Metadata) -> DateTime<Utc> {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| {
            DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
        })
        .unwrap_or_else(Utc::now)
}
