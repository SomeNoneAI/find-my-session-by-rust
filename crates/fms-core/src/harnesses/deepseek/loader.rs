//! Bounded summary and one streaming digest pass for a DeepSeek transcript.
//!
//! zstd frames are not seekable and the title can sit in the middle of the
//! file, so `summarize` streams the whole log and keeps only bounded strings.
//! The scan is memoized by file identity. `load` and `iter_prompts` stream
//! once more. Decoding goes through `zstd_io` (pure Rust); the `zstd` CLI is
//! never invoked. A damaged stream fails the summary and makes deep search
//! report "not found".

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io::{BufRead, Read};
use std::path::Path;
use std::sync::Arc;
use std::time::UNIX_EPOCH;

use super::parser::{
    assistant_text, bare_session_id, chunk_error_text, compaction_text, cwd_of, edited_path,
    header_cwd, human_prompt, is_delegated, is_edit_tool, model_of, record_time, title_of,
    todos_from_record, todos_from_tool, tool_call, tool_detail, MAX_ASSISTANT_CHARS,
    MAX_PROMPT_CHARS, MAX_SUMMARY_CHARS,
};
use super::store::{self, is_archived};
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::choose_title;
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, TodoItem, ToolCall, UserPrompt,
};
use crate::util::{block_text, load_json_object, normalize_text, one_line, parse_timestamp};
use crate::zstd_io::{cached_scan, open_line_reader, scan_cache_key};

const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_TEXTS: usize = 3;
const MAX_TOOLS: usize = 8;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED: usize = 30;
const CONTAINS_CHUNK: usize = 4 * 1024 * 1024;
const CONTAINS_OVERLAP: usize = 512;
const SCAN_ESTIMATE: usize = 8 * 1024;

struct SessionScan {
    header: Option<Map<String, Value>>,
    first_prompt: String,
    last_prompt: String,
    title: String,
    cwd: String,
    model: String,
    updated: Option<DateTime<Utc>>,
}

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    let scan = scan_session(path)?;
    let Some(header) = scan.header.as_ref() else {
        return Err(FmsError::Parse(format!(
            "cannot read DeepSeek session header: {}",
            path.display()
        )));
    };
    if is_delegated(header) {
        return Err(FmsError::Parse(format!(
            "DeepSeek subagent session is not resumable: {}",
            path.display()
        )));
    }

    let session_id = session_id_of(header, path);
    let cwd = if scan.cwd.is_empty() {
        header_cwd(header)
    } else {
        scan.cwd.clone()
    };
    let updated = match scan.updated {
        Some(stamp) => stamp,
        None => file_mtime(path).unwrap_or_else(Utc::now),
    };
    let started = header
        .get("createdAt")
        .and_then(parse_timestamp)
        .unwrap_or(updated);

    let mut title = one_line(&scan.title, 200);
    if title.is_empty() {
        title = choose_title(&scan.first_prompt, &scan.last_prompt);
        if title.is_empty() {
            title.clone_from(&session_id);
        }
    }
    let size_bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let archived = is_archived(&session_id);

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: path.to_path_buf(),
        cwd,
        updated,
        title,
        first_prompt: scan.first_prompt.clone(),
        last_prompt: scan.last_prompt.clone(),
        started: Some(started),
        branch: String::new(),
        model: scan.model.clone(),
        entrypoint: "desktop".to_string(),
        version: String::new(),
        size_bytes,
        variants: VARIANTS.to_string(),
        archived,
        ref_id: String::new(),
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let mut prompts = Vec::new();
    stream_records(&summary.path, |record| {
        let text = human_prompt(record);
        if text.is_empty() {
            return;
        }
        prompts.push(UserPrompt {
            text,
            timestamp: record_time(record),
        });
    })?;
    Ok(Box::new(prompts.into_iter()))
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut state = LoadState::new(summary);
    stream_records(&summary.path, |record| state.observe(record))?;
    state.finish(summary)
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
    let Ok(mut reader) = open_line_reader(&summary.path, true) else {
        return false;
    };
    let mut buf = vec![0u8; CONTAINS_CHUNK];
    let mut overlap = Vec::new();
    loop {
        let read = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => return false,
        };
        let mut data = Vec::with_capacity(overlap.len() + read);
        data.extend_from_slice(&overlap);
        data.extend_from_slice(&buf[..read]);
        let text = String::from_utf8_lossy(&data);
        let normalized = normalize_text(&text);
        remaining.retain(|token| !normalized.contains(token));
        if remaining.is_empty() {
            return true;
        }
        let start = data.len().saturating_sub(CONTAINS_OVERLAP);
        overlap.clear();
        overlap.extend_from_slice(&data[start..]);
    }
    remaining.is_empty()
}

fn scan_session(path: &Path) -> FmsResult<Arc<SessionScan>> {
    cached_scan(scan_cache_key(path), SCAN_ESTIMATE, || scan_uncached(path))
}

fn scan_uncached(path: &Path) -> FmsResult<SessionScan> {
    let mut reader = open_reader(path)?;
    let mut header: Option<Map<String, Value>> = None;
    let mut header_locked = false;
    let mut first_prompt = String::new();
    let mut last_prompt = String::new();
    let mut title = String::new();
    let mut cwd = String::new();
    let mut model = String::new();
    let mut updated = None;
    let mut last_parsed = false;
    let mut last_stamp = None;

    loop {
        let Some(raw) = read_raw(&mut *reader, path)? else {
            break;
        };
        last_parsed = false;
        last_stamp = None;
        let Some(record) = load_json_object(&raw) else {
            continue;
        };
        last_parsed = true;
        last_stamp = record_time(&record);
        if !header_locked && record.get("type").and_then(Value::as_str) == Some("session") {
            header = Some(record.clone());
            header_locked = true;
        }
        let text = human_prompt(&record);
        if !text.is_empty() {
            let cleaned = block_text(&text, MAX_PROMPT_CHARS);
            if first_prompt.is_empty() {
                first_prompt.clone_from(&cleaned);
            }
            last_prompt = cleaned;
            if let Some(stamp) = record_time(&record) {
                updated = Some(stamp);
            }
        }
        if record.get("type").and_then(Value::as_str) == Some("session/title") {
            let candidate = title_of(&record);
            if !candidate.is_empty() {
                title = candidate;
            }
            if let Some(stamp) = record_time(&record) {
                updated = Some(stamp);
            }
        }
        let next_cwd = cwd_of(&record);
        if !next_cwd.is_empty() {
            cwd = next_cwd;
        }
        let next_model = model_of(&record);
        if !next_model.is_empty() {
            model = next_model;
        }
    }
    if last_parsed {
        if let Some(stamp) = last_stamp {
            updated = Some(stamp);
        }
    }

    Ok(SessionScan {
        header,
        first_prompt,
        last_prompt,
        title,
        cwd,
        model,
        updated,
    })
}

fn session_id_of(header: &Map<String, Value>, path: &Path) -> String {
    match header.get("id").and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => bare_session_id(text),
        _ => store::session_id_for(path),
    }
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn open_reader(path: &Path) -> FmsResult<Box<dyn BufRead + Send>> {
    open_line_reader(path, true)
}

fn read_raw(reader: &mut dyn BufRead, path: &Path) -> FmsResult<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    match reader.read_until(b'\n', &mut buf) {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(buf)),
        Err(err) => Err(FmsError::Parse(format!(
            "cannot decompress {}: {err}",
            path.display()
        ))),
    }
}

fn stream_records(path: &Path, mut visit: impl FnMut(&Map<String, Value>)) -> FmsResult<()> {
    let mut reader = open_reader(path)?;
    loop {
        let Some(raw) = read_raw(&mut *reader, path)? else {
            break;
        };
        if let Some(record) = load_json_object(&raw) {
            visit(&record);
        }
    }
    Ok(())
}

struct LoadState {
    cwd: String,
    model: String,
    first_prompt: String,
    last_prompt: String,
    started: Option<DateTime<Utc>>,
    updated: Option<DateTime<Utc>>,
    compact_summary: String,
    todos: Vec<TodoItem>,
    turn_count: usize,
    exchanges: VecDeque<Exchange>,
    current: Option<Exchange>,
    tool_counts: BTreeMap<String, usize>,
    recent_tools: VecDeque<ToolCall>,
    edited: Vec<(String, usize)>,
}

impl LoadState {
    fn new(summary: &SessionSummary) -> Self {
        Self {
            cwd: summary.cwd.clone(),
            model: summary.model.clone(),
            first_prompt: summary.first_prompt.clone(),
            last_prompt: summary.last_prompt.clone(),
            started: summary.started,
            updated: Some(summary.updated),
            compact_summary: String::new(),
            todos: Vec::new(),
            turn_count: 0,
            exchanges: VecDeque::new(),
            current: None,
            tool_counts: BTreeMap::new(),
            recent_tools: VecDeque::new(),
            edited: Vec::new(),
        }
    }

    fn observe(&mut self, record: &Map<String, Value>) {
        let timestamp = record_time(record);
        if let Some(stamp) = timestamp {
            if self.started.is_none() || stamp < self.started.unwrap() {
                self.started = Some(stamp);
            }
            if self.updated.is_none() || stamp > self.updated.unwrap() {
                self.updated = Some(stamp);
            }
        }

        match record.get("type").and_then(Value::as_str).unwrap_or("") {
            "session" => {
                if let Some(value) = record.get("cwd").and_then(Value::as_str) {
                    let trimmed = value.trim();
                    if !trimmed.is_empty() {
                        self.cwd = trimmed.to_string();
                    }
                }
                if let Some(created) = record.get("createdAt").and_then(parse_timestamp) {
                    self.started = Some(created);
                }
            }
            "working-directory/change" => {
                let value = cwd_of(record);
                if !value.is_empty() {
                    self.cwd = value;
                }
            }
            "request/header" | "model/selection" => {
                let value = model_of(record);
                if !value.is_empty() {
                    self.model = value;
                }
            }
            "user/message" => {
                let text = human_prompt(record);
                if text.is_empty() {
                    return;
                }
                self.append_current();
                let cleaned = block_text(&text, MAX_PROMPT_CHARS);
                self.current = Some(Exchange {
                    user_text: cleaned.clone(),
                    timestamp,
                    assistant_texts: Vec::new(),
                    tools: Vec::new(),
                });
                self.turn_count += 1;
                self.last_prompt.clone_from(&cleaned);
                if self.first_prompt.is_empty() {
                    self.first_prompt = cleaned;
                }
            }
            "assistant/message" => {
                let text = assistant_text(record);
                if text.is_empty() {
                    return;
                }
                self.push_assistant(block_text(&text, MAX_ASSISTANT_CHARS), timestamp, false);
            }
            "assistant/chunk" => {
                let text = chunk_error_text(record);
                if text.is_empty() {
                    return;
                }
                self.push_assistant(block_text(&text, MAX_ASSISTANT_CHARS), timestamp, true);
            }
            "tool/call" => {
                let Some((name, arguments)) = tool_call(record) else {
                    return;
                };
                self.push_tool(name, &arguments, timestamp);
            }
            "todo/write" => {
                if let Some(todos) = todos_from_record(record) {
                    self.todos = todos;
                }
            }
            "compaction/summary" => {
                let text = compaction_text(record);
                if !text.trim().is_empty() {
                    self.compact_summary = block_text(&text, MAX_SUMMARY_CHARS);
                }
            }
            _ => {}
        }
    }

    fn push_assistant(&mut self, text: String, timestamp: Option<DateTime<Utc>>, dedup: bool) {
        let exchange = self.exchange_for(timestamp);
        if dedup
            && exchange
                .assistant_texts
                .last()
                .is_some_and(|last| last == &text)
        {
            return;
        }
        exchange.assistant_texts.push(text);
        trim_front(&mut exchange.assistant_texts, MAX_ASSISTANT_TEXTS);
    }

    fn push_tool(
        &mut self,
        name: String,
        arguments: &Map<String, Value>,
        timestamp: Option<DateTime<Utc>>,
    ) {
        let call = ToolCall {
            name: name.clone(),
            detail: tool_detail(&name, arguments),
            timestamp,
        };
        {
            let exchange = self.exchange_for(timestamp);
            exchange.tools.push(call.clone());
            trim_front(&mut exchange.tools, MAX_TOOLS);
        }
        *self.tool_counts.entry(name.clone()).or_insert(0) += 1;
        if self.recent_tools.len() == MAX_RECENT_TOOLS {
            self.recent_tools.pop_front();
        }
        self.recent_tools.push_back(call);
        if is_edit_tool(&name) {
            let edited = edited_path(arguments, &self.cwd);
            if !edited.is_empty() {
                bump_edit(&mut self.edited, edited);
            }
        }
        if let Some(todos) = todos_from_tool(&name, arguments) {
            self.todos = todos;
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

    fn append_current(&mut self) {
        let Some(current) = self.current.take() else {
            return;
        };
        if current.user_text.is_empty()
            && current.assistant_texts.is_empty()
            && current.tools.is_empty()
        {
            return;
        }
        if self.exchanges.len() == MAX_EXCHANGES {
            self.exchanges.pop_front();
        }
        self.exchanges.push_back(current);
    }

    fn finish(mut self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
        self.append_current();
        if self.first_prompt.is_empty() {
            self.first_prompt.clone_from(&self.last_prompt);
        }
        let mut summary = summary.clone();
        if !self.cwd.is_empty() {
            summary.cwd = self.cwd;
        }
        summary.model = self.model;
        summary.first_prompt = self.first_prompt;
        summary.last_prompt = self.last_prompt;
        summary.started = self.started;
        if let Some(updated) = self.updated {
            summary.updated = updated;
        }
        if summary.title.is_empty() {
            let chosen = choose_title(&summary.first_prompt, &summary.last_prompt);
            if !chosen.is_empty() {
                summary.title = chosen;
            }
        }
        let start = self.edited.len().saturating_sub(MAX_EDITED);
        let edited_files = self.edited[start..]
            .iter()
            .map(|(path, count)| EditedFile {
                path: path.clone(),
                count: *count,
            })
            .collect();
        Ok(SessionDetail {
            summary,
            compact_summary: self.compact_summary,
            todos: self.todos,
            exchanges: self.exchanges.into_iter().collect(),
            edited_files,
            tool_counts: self.tool_counts,
            recent_tools: self.recent_tools.into_iter().collect(),
            turn_count: self.turn_count,
        })
    }
}

fn trim_front<T>(items: &mut Vec<T>, max: usize) {
    if items.len() > max {
        let drop_n = items.len() - max;
        items.drain(0..drop_n);
    }
}

fn bump_edit(edited: &mut Vec<(String, usize)>, path: String) {
    if let Some((_, count)) = edited.iter_mut().find(|(existing, _)| existing == &path) {
        *count += 1;
    } else {
        edited.push((path, 1));
    }
}
