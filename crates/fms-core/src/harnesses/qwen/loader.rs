//! Bounded summary plus single-pass load for one Qwen Code JSONL log.
//!
//! `summarize` reads the whole file when it is at most 2 MiB, and only the
//! head and tail slices after that. Both prompt deques keep the last 200
//! human turns, matching the Python adapter's `maxlen` deques. `load` and
//! `iter_prompts` stream every line once.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::parser::{
    ai_title_is_usable, assistant_text, clean_prompt, compaction_text, edited_file_paths,
    is_human_prompt, is_ignored_metadata, prompt_text, record_model, tool_calls, MAX_PROMPT_CHARS,
};
use super::store::load_todos;
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::is_generic;
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UsageSummary, UserPrompt,
};
use crate::util::{
    block_text, iter_file_records, iter_head_records, iter_tail_records, one_line, parse_timestamp,
};

pub(super) const SUMMARY_FULL_READ_MAX: u64 = 2_000_000;
pub(super) const SUMMARY_TAIL_BYTES: u64 = 1_500_000;
const SUMMARY_HEAD_BYTES: usize = 2_000_000;
const SUMMARY_HEAD_RECORDS: usize = 400;
const PROMPT_HEAD_LIMIT: usize = 200;
const PROMPT_TAIL_LIMIT: usize = 200;
const MAX_ASSISTANT_CHARS: usize = 5_000;
pub(super) const MAX_EXCHANGES: usize = 50;
pub(super) const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_ASSISTANT_BLOCKS: usize = 3;
pub(super) const MAX_RECENT_TOOLS: usize = 20;

struct Scan {
    session_id: String,
    cwd: String,
    branch: String,
    version: String,
    model: String,
    ai_title: String,
    started: Option<DateTime<Utc>>,
    updated: Option<DateTime<Utc>>,
    head: VecDeque<String>,
    tail: VecDeque<String>,
}

impl Scan {
    fn new(path: &Path) -> Self {
        Self {
            session_id: path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default(),
            cwd: String::new(),
            branch: String::new(),
            version: String::new(),
            model: String::new(),
            ai_title: String::new(),
            started: None,
            updated: None,
            head: VecDeque::new(),
            tail: VecDeque::new(),
        }
    }

    fn absorb(&mut self, record: &Map<String, Value>) {
        if let Some(timestamp) = record.get("timestamp").and_then(parse_timestamp) {
            if self
                .started
                .map(|current| timestamp < current)
                .unwrap_or(true)
            {
                self.started = Some(timestamp);
            }
            if self
                .updated
                .map(|current| timestamp > current)
                .unwrap_or(true)
            {
                self.updated = Some(timestamp);
            }
        }
        assign_first(&mut self.cwd, record.get("cwd"));
        assign_first(&mut self.branch, record.get("gitBranch"));
        assign_first(&mut self.version, record.get("version"));
        if let Some(Value::String(session_id)) = record.get("sessionId") {
            if !session_id.is_empty() {
                self.session_id.clone_from(session_id);
            }
        }
        if self.ai_title.is_empty() {
            if let Some(Value::String(title)) = record.get("aiTitle") {
                let trimmed = title.trim();
                if !trimmed.is_empty() {
                    self.ai_title = trimmed.to_string();
                }
            }
        }
        let model = record_model(record);
        if !model.is_empty() {
            self.model = model;
        }
        if is_human_prompt(record) {
            let text = block_text(&clean_prompt(&prompt_text(record)), MAX_PROMPT_CHARS);
            push_limited(&mut self.head, text.clone(), PROMPT_HEAD_LIMIT);
            push_limited(&mut self.tail, text, PROMPT_TAIL_LIMIT);
        }
    }

    fn finish(self, path: &Path, size: u64) -> SessionSummary {
        let mut first_prompt = self.head.front().cloned().unwrap_or_default();
        let mut last_prompt = self.tail.back().cloned().unwrap_or_default();
        if first_prompt.is_empty() {
            first_prompt.clone_from(&last_prompt);
        }
        if last_prompt.is_empty() {
            last_prompt.clone_from(&first_prompt);
        }
        let title = choose_title(
            &self.ai_title,
            &self.head,
            &self.tail,
            &first_prompt,
            &last_prompt,
            &self.session_id,
        );
        let updated = self
            .updated
            .or_else(|| file_mtime(path))
            .unwrap_or_else(Utc::now);
        let started = self.started.unwrap_or(updated);
        SessionSummary {
            harness: NAME.to_string(),
            session_id: self.session_id,
            path: path.to_path_buf(),
            cwd: self.cwd,
            updated,
            title,
            first_prompt,
            last_prompt,
            started: Some(started),
            branch: self.branch,
            model: self.model,
            entrypoint: "cli".to_string(),
            version: self.version,
            size_bytes: size,
            variants: VARIANTS.to_string(),
            archived: false,
            ref_id: String::new(),
        }
    }
}

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    if !path.is_file() {
        return Err(FmsError::User(format!(
            "qwen session not found: {}",
            path.display()
        )));
    }
    let size = std::fs::metadata(path)
        .map_err(|err| FmsError::Io(err.to_string()))?
        .len();
    let mut scan = Scan::new(path);
    if size <= SUMMARY_FULL_READ_MAX {
        for record in iter_file_records(path) {
            scan.absorb(&record);
        }
    } else {
        // Head and tail windows overlap on files just past the cap. Skip a
        // tail record that was already absorbed from the head so prompt
        // deques are not double-counted.
        let head = iter_head_records(path, SUMMARY_HEAD_BYTES, SUMMARY_HEAD_RECORDS);
        let tail = iter_tail_records(path, SUMMARY_TAIL_BYTES);
        let mut seen = HashSet::new();
        for record in &head {
            seen.insert(record_key(record));
            scan.absorb(record);
        }
        for record in &tail {
            if !seen.insert(record_key(record)) {
                continue;
            }
            scan.absorb(record);
        }
    }
    Ok(scan.finish(path, size))
}

pub(super) fn load_session(home: &Path, summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited_files: Vec<EditedFile> = Vec::new();
    let mut model = summary.model.clone();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut compact_summary = String::new();
    let mut turn_count = 0usize;

    for record in iter_file_records(&summary.path) {
        if let Some(timestamp) = record.get("timestamp").and_then(parse_timestamp) {
            if started.map(|current| timestamp < current).unwrap_or(true) {
                started = Some(timestamp);
            }
            if timestamp > updated {
                updated = timestamp;
            }
        }
        if is_ignored_metadata(&record) {
            continue;
        }
        if is_human_prompt(&record) {
            append_exchange(&mut exchanges, &mut current);
            let cleaned = block_text(&clean_prompt(&prompt_text(&record)), MAX_PROMPT_CHARS);
            let timestamp = record.get("timestamp").and_then(parse_timestamp);
            current = Some(Exchange {
                user_text: cleaned.clone(),
                timestamp,
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            });
            turn_count += 1;
            last_prompt.clone_from(&cleaned);
            if first_prompt.is_empty() {
                first_prompt.clone_from(&cleaned);
            }
            continue;
        }

        // A record that both speaks and calls a tool contributes the call
        // only. The Python adapter `continue`s before assistant text.
        let tools = tool_calls(&record);
        if !tools.is_empty() {
            let timestamp = record.get("timestamp").and_then(parse_timestamp);
            let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
            for tool in tools {
                *tool_counts.entry(tool.name.clone()).or_insert(0) += 1;
                push_capped(&mut exchange.tools, tool.clone(), MAX_TOOLS_PER_EXCHANGE);
                push_capped_deque(&mut recent_tools, tool, MAX_RECENT_TOOLS);
            }
            continue;
        }

        if record.get("type").and_then(Value::as_str) == Some("assistant") {
            let record_model = record_model(&record);
            if !record_model.is_empty() {
                model = record_model;
            }
            let text = assistant_text(&record);
            if !text.trim().is_empty() {
                let timestamp = record.get("timestamp").and_then(parse_timestamp);
                let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
                push_capped(
                    &mut exchange.assistant_texts,
                    block_text(&text, MAX_ASSISTANT_CHARS),
                    MAX_ASSISTANT_BLOCKS,
                );
            }
            continue;
        }

        let compacted = compaction_text(&record);
        if !compacted.is_empty() {
            compact_summary = compacted;
        }
        for path in edited_file_paths(&record) {
            if path.is_empty() {
                continue;
            }
            if let Some(existing) = edited_files.iter_mut().find(|item| item.path == path) {
                existing.count += 1;
            } else {
                edited_files.push(EditedFile { path, count: 1 });
            }
        }
    }
    append_exchange(&mut exchanges, &mut current);

    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    summary.model = model;
    summary.first_prompt = first_prompt;
    summary.last_prompt = last_prompt;
    summary.started = started;
    summary.updated = updated;
    let session_id = summary.session_id.clone();

    Ok(SessionDetail {
        summary,
        compact_summary,
        todos: load_todos(home, &session_id),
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
        inner: iter_file_records(&summary.path),
    }))
}

pub(super) fn usage_summary(summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
    let mut totals = UsageSummary::default();
    for record in iter_file_records(&summary.path) {
        if record.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(meta) = record.get("usageMetadata").and_then(Value::as_object) else {
            continue;
        };
        add_token(&mut totals.tokens_input, meta.get("promptTokenCount"));
        add_token(&mut totals.tokens_output, meta.get("candidatesTokenCount"));
        add_token(
            &mut totals.tokens_cache_read,
            meta.get("cachedContentTokenCount"),
        );
    }
    if totals.is_empty() {
        Ok(None)
    } else {
        Ok(Some(totals))
    }
}

struct PromptIter {
    inner: Box<dyn Iterator<Item = Map<String, Value>>>,
}

impl Iterator for PromptIter {
    type Item = UserPrompt;

    fn next(&mut self) -> Option<Self::Item> {
        for record in self.inner.by_ref() {
            if !is_human_prompt(&record) {
                continue;
            }
            return Some(UserPrompt {
                text: clean_prompt(&prompt_text(&record)),
                timestamp: record.get("timestamp").and_then(parse_timestamp),
            });
        }
        None
    }
}

fn choose_title(
    ai_title: &str,
    head: &VecDeque<String>,
    tail: &VecDeque<String>,
    first_prompt: &str,
    last_prompt: &str,
    session_id: &str,
) -> String {
    let mut title = if ai_title_is_usable(ai_title) {
        one_line(ai_title, 100)
    } else {
        let seed = if !last_prompt.is_empty() {
            last_prompt
        } else {
            first_prompt
        };
        one_line(seed, 100)
    };
    if title.is_empty() || is_generic(&title) {
        let chosen = tail
            .iter()
            .rev()
            .chain(head.iter())
            .find(|prompt| !prompt.is_empty() && !is_generic(prompt));
        title = chosen
            .map(|prompt| one_line(prompt, 100))
            .unwrap_or_default();
        if title.is_empty() {
            title = session_id.chars().take(8).collect();
        }
    }
    title
}

fn assign_first(slot: &mut String, value: Option<&Value>) {
    if !slot.is_empty() {
        return;
    }
    if let Some(Value::String(text)) = value {
        if !text.is_empty() {
            *slot = text.clone();
        }
    }
}

fn push_limited(items: &mut VecDeque<String>, text: String, max: usize) {
    if max == 0 {
        return;
    }
    if items.len() == max {
        items.pop_front();
    }
    items.push_back(text);
}

fn push_capped<T>(items: &mut Vec<T>, value: T, max: usize) {
    items.push(value);
    if items.len() > max {
        let extra = items.len() - max;
        items.drain(0..extra);
    }
}

fn push_capped_deque<T>(items: &mut VecDeque<T>, value: T, max: usize) {
    if items.len() == max {
        items.pop_front();
    }
    items.push_back(value);
}

fn append_exchange(exchanges: &mut VecDeque<Exchange>, current: &mut Option<Exchange>) {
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

fn new_exchange(timestamp: Option<DateTime<Utc>>) -> Exchange {
    Exchange {
        user_text: String::new(),
        timestamp,
        assistant_texts: Vec::new(),
        tools: Vec::new(),
    }
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn record_key(record: &Map<String, Value>) -> String {
    serde_json::to_string(record).unwrap_or_default()
}

fn add_token(slot: &mut Option<u64>, value: Option<&Value>) {
    let Some(Value::Number(number)) = value else {
        return;
    };
    let add = if let Some(value) = number.as_u64() {
        value
    } else if let Some(value) = number.as_i64() {
        if value < 0 {
            return;
        }
        value as u64
    } else if let Some(value) = number.as_f64() {
        if !value.is_finite() || value < 0.0 || value.fract() != 0.0 {
            return;
        }
        value as u64
    } else {
        return;
    };
    *slot = Some(slot.unwrap_or(0).saturating_add(add));
}
