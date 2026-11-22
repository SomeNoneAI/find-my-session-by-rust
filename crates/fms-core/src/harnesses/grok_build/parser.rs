//! ACP `updates.jsonl` records, prompt cleanup, and compaction checkpoints.
//!
//! Every line is one JSON object. The adapter reads `params.update` and
//! ignores the method name. A partial last line, a non-object, or invalid
//! JSON is skipped. Human prompts come only from text `user_message_chunk`
//! records; image blocks, hidden chunks, and synthetic chunks are not prompts.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use super::store;
use crate::harnesses::common::{file_path, tool_detail};
use crate::models::{TodoItem, UserPrompt};
use crate::util::{block_text, load_json_object, one_line, parse_timestamp};

pub(super) const HEAD_BYTES: usize = 2_000_000;
pub(super) const HEAD_RECORDS: usize = 400;
pub(super) const TAIL_BYTES: usize = 1_500_000;
pub(super) const MAX_TAIL_BYTES: usize = 16_000_000;
pub(super) const MAX_PROMPT_CHARS: usize = 4_000;
pub(super) const MAX_SUMMARY_CHARS: usize = 20_000;
pub(super) const MAX_ASSISTANT_CHARS: usize = 5_000;
const MAX_CHECKPOINT_BYTES: u64 = 4_000_000;

const CONTINUATION_PREFIX: &str = "This session is being continued from a previous conversation";
const EDIT_TOOLS: &[&str] = &["search_replace", "write"];
const EDIT_FILE_KEYS: &[&str] = &["file_path", "target_file", "path"];

pub(super) fn update_of(record: &Map<String, Value>) -> Option<&Map<String, Value>> {
    record
        .get("params")
        .and_then(Value::as_object)
        .and_then(|params| params.get("update"))
        .and_then(Value::as_object)
}

pub(super) fn text_content(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    match content {
        Value::String(text) => text.clone(),
        Value::Object(block) => text_block(block),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            for block in blocks {
                let Some(block) = block.as_object() else {
                    continue;
                };
                let text = text_block(block);
                if !text.trim().is_empty() {
                    parts.push(text);
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn text_block(block: &Map<String, Value>) -> String {
    if block.get("type").and_then(Value::as_str) != Some("text") {
        return String::new();
    }
    block
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn prompt_from_text(value: &str) -> String {
    if value.is_empty() || exclude_block_re().is_match(value) {
        return String::new();
    }
    let cleaned = strip_blocks(value);
    let text = cleaned.trim();
    if text.is_empty()
        || text.to_lowercase().starts_with("caveat:")
        || text.starts_with(CONTINUATION_PREFIX)
        || slash_command_re().is_match(text)
        || interrupt_re().is_match(text)
    {
        return String::new();
    }
    text.to_string()
}

pub(super) fn prompt_from_update(update: &Map<String, Value>) -> String {
    if update.get("sessionUpdate").and_then(Value::as_str) != Some("user_message_chunk") {
        return String::new();
    }
    let meta = update.get("_meta").and_then(Value::as_object);
    if meta_flag(meta, "hideFromScrollback") || meta_flag(meta, "syntheticPrompt") {
        return String::new();
    }
    prompt_from_text(&text_content(update.get("content")))
}

/// Join same-`promptIndex` chunks first, then clean once.
/// A missing index joins with another missing index. Hidden, synthetic, and
/// empty chunks do not end the open prompt. Any other update does.
pub(super) fn prompts_in(records: &[Map<String, Value>]) -> Vec<UserPrompt> {
    let mut assembler = PromptAssembler::default();
    let mut prompts = Vec::new();
    for record in records {
        if let Some(prompt) = assembler.push(record) {
            prompts.push(prompt);
        }
    }
    if let Some(prompt) = assembler.finish() {
        prompts.push(prompt);
    }
    prompts
}

pub(super) fn iter_prompt_events(path: &Path) -> PromptFileIter {
    PromptFileIter::open(path)
}

pub(super) fn read_jsonl_tail(path: &Path) -> Vec<Map<String, Value>> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let size = meta.len();
    if size == 0 {
        return Vec::new();
    }
    let mut window = (TAIL_BYTES as u64).min(size);
    loop {
        let start = size.saturating_sub(window);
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
        let records = records_from_tail(&data, start > 0);
        if !records.is_empty() || start == 0 || window >= MAX_TAIL_BYTES as u64 {
            return records;
        }
        window = window
            .saturating_mul(2)
            .min(MAX_TAIL_BYTES as u64)
            .min(size);
    }
}

pub(super) fn tool_name(title: &str) -> String {
    title.trim().trim_end_matches(':').trim().to_string()
}

pub(super) fn tool_detail_text(name: &str, arguments: Option<&Map<String, Value>>) -> String {
    tool_detail(arguments, detail_keys(name))
}

pub(super) fn edited_path(arguments: Option<&Map<String, Value>>, cwd: &str) -> String {
    file_path(arguments, cwd, EDIT_FILE_KEYS)
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS.contains(&name)
}

pub(super) fn normalize_todos(value: Option<&Value>) -> Vec<TodoItem> {
    let Some(value) = value else {
        return Vec::new();
    };
    let list = if let Some(object) = value.as_object() {
        match first_truthy(object, &["todos", "entries"]) {
            Some(chosen) => chosen,
            None => return Vec::new(),
        }
    } else {
        value
    };
    let Some(items) = list.as_array() else {
        return Vec::new();
    };
    let mut todos = Vec::new();
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        let subject = todo_subject(item);
        if subject.is_empty() {
            continue;
        }
        todos.push(TodoItem {
            id: None,
            subject,
            description: None,
            status: todo_status(item),
        });
    }
    todos
}

/// Newest five checkpoint files, then the highest `(prompt index, mtime)`.
/// Segment markdown is not the summary.
pub(super) fn compaction_summary(session_dir: &Path) -> String {
    let folder = session_dir.join("compaction_checkpoints");
    if !folder.is_dir() {
        return String::new();
    }
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return String::new();
    };
    let mut candidates = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || !path.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let nanos = mtime_ns(&path);
        candidates.push((nanos, path));
    }
    candidates.sort_by(|left, right| right.0.cmp(&left.0));
    candidates.truncate(5);

    let mut best_key: Option<(i64, u128)> = None;
    let mut best = String::new();
    for (nanos, path) in candidates {
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() > MAX_CHECKPOINT_BYTES {
            continue;
        }
        let Some(data) = store::load_json_file(&path) else {
            continue;
        };
        let index = data
            .get("prompt_index_at_compaction")
            .and_then(Value::as_i64)
            .unwrap_or(-1);
        let Some(text) = first_continuation(&data) else {
            continue;
        };
        let key = (index, nanos);
        let wins = match best_key {
            None => true,
            Some(current) => key > current,
        };
        if wins {
            best_key = Some(key);
            best = text;
        }
    }
    best
}

fn first_continuation(data: &Map<String, Value>) -> Option<String> {
    let history = data.get("compacted_history")?.as_array()?;
    for item in history {
        let Some(item) = item.as_object() else {
            continue;
        };
        let text = text_content(item.get("content"));
        if text.trim_start().starts_with(CONTINUATION_PREFIX) {
            return Some(block_text(&text, MAX_SUMMARY_CHARS));
        }
    }
    None
}

fn records_from_tail(data: &[u8], drop_first: bool) -> Vec<Map<String, Value>> {
    let mut lines: Vec<&[u8]> = data.split(|byte| *byte == b'\n').collect();
    if drop_first && !lines.is_empty() {
        lines.remove(0);
    }
    if lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let mut records = Vec::new();
    for raw in lines {
        if raw.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }
        if let Some(record) = load_json_object(raw) {
            records.push(record);
        }
    }
    records
}

fn mtime_ns(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

#[derive(Default)]
struct PromptAssembler {
    parts: Vec<String>,
    stamp: Option<DateTime<Utc>>,
    key: Option<Value>,
    pending: bool,
}

impl PromptAssembler {
    fn push(&mut self, record: &Map<String, Value>) -> Option<UserPrompt> {
        let update = update_of(record)?;
        // An empty update is not a new event, so it must not split a prompt.
        if update.is_empty() {
            return None;
        }
        if update.get("sessionUpdate").and_then(Value::as_str) == Some("user_message_chunk") {
            let meta = update.get("_meta").and_then(Value::as_object);
            if meta_flag(meta, "hideFromScrollback") || meta_flag(meta, "syntheticPrompt") {
                return None;
            }
            let text = text_content(update.get("content"));
            if text.trim().is_empty() {
                return None;
            }
            let next_key = prompt_index(meta);
            if self.pending && self.key == next_key {
                self.parts.push(text);
                return None;
            }
            let flushed = if self.pending { self.flush() } else { None };
            self.parts.clear();
            self.parts.push(text);
            self.stamp = record.get("timestamp").and_then(parse_timestamp);
            self.key = next_key;
            self.pending = true;
            return flushed;
        }
        if self.pending {
            return self.flush();
        }
        None
    }

    fn finish(&mut self) -> Option<UserPrompt> {
        if self.pending {
            self.flush()
        } else {
            None
        }
    }

    fn flush(&mut self) -> Option<UserPrompt> {
        let joined = std::mem::take(&mut self.parts).join("\n");
        let stamp = self.stamp.take();
        self.key = None;
        self.pending = false;
        let text = prompt_from_text(&joined);
        if text.is_empty() {
            None
        } else {
            Some(UserPrompt {
                text,
                timestamp: stamp,
            })
        }
    }
}

pub(super) struct PromptFileIter {
    reader: Option<BufReader<File>>,
    buf: Vec<u8>,
    assembler: PromptAssembler,
    done: bool,
}

impl PromptFileIter {
    fn open(path: &Path) -> Self {
        match File::open(path) {
            Ok(file) => Self {
                reader: Some(BufReader::new(file)),
                buf: Vec::new(),
                assembler: PromptAssembler::default(),
                done: false,
            },
            Err(_) => Self {
                reader: None,
                buf: Vec::new(),
                assembler: PromptAssembler::default(),
                done: true,
            },
        }
    }
}

impl Iterator for PromptFileIter {
    type Item = UserPrompt;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let reader = self.reader.as_mut()?;
        loop {
            self.buf.clear();
            match reader.read_until(b'\n', &mut self.buf) {
                Ok(0) | Err(_) => {
                    self.done = true;
                    return self.assembler.finish();
                }
                Ok(_) => {
                    if let Some(record) = load_json_object(&self.buf) {
                        if let Some(prompt) = self.assembler.push(&record) {
                            return Some(prompt);
                        }
                    }
                }
            }
        }
    }
}

pub(super) fn prompt_index(meta: Option<&Map<String, Value>>) -> Option<Value> {
    let value = meta?.get("promptIndex")?;
    if value.is_null() {
        None
    } else {
        Some(value.clone())
    }
}

pub(super) fn meta_flag(meta: Option<&Map<String, Value>>, key: &str) -> bool {
    meta.and_then(|item| item.get(key)).is_some_and(is_truthy)
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number_truthy(number),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn number_truthy(number: &serde_json::Number) -> bool {
    if let Some(value) = number.as_i64() {
        return value != 0;
    }
    if let Some(value) = number.as_u64() {
        return value != 0;
    }
    number.as_f64().is_some_and(|value| value != 0.0)
}

fn first_truthy<'a>(object: &'a Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter()
        .filter_map(|key| object.get(*key))
        .find(|value| is_truthy(value))
}

fn todo_subject(item: &Map<String, Value>) -> String {
    for key in ["content", "subject"] {
        if let Some(Value::String(text)) = item.get(key) {
            if text.is_empty() {
                continue;
            }
            return one_line(text, 200);
        }
    }
    String::new()
}

fn todo_status(item: &Map<String, Value>) -> String {
    let status = match item.get("status") {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        _ => String::new(),
    };
    if status == "done" {
        "completed".to_string()
    } else {
        status
    }
}

fn detail_keys(name: &str) -> &'static [&'static str] {
    match name {
        "read_file" => &["target_file", "file_path", "path"],
        "write" => &["file_path", "path"],
        "search_replace" => &["file_path", "path"],
        "run_terminal_command" | "monitor" => &["command"],
        "grep" => &["pattern"],
        "list_dir" => &["target_directory", "path"],
        "spawn_subagent" => &["description"],
        "memory_search" | "search_tool" => &["query"],
        "web_fetch" => &["url"],
        "image_gen" | "scheduler_create" => &["prompt"],
        "scheduler_delete" => &["id"],
        _ => &[],
    }
}

fn strip_blocks(value: &str) -> String {
    let mut text = system_reminder_re().replace_all(value, "").into_owned();
    text = hook_re().replace_all(&text, "").into_owned();
    text
}

fn system_reminder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<system-reminder(?:\s[^>]*)?>.*?</system-reminder>")
            .expect("system reminder regex")
    })
}

fn hook_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<user-prompt-submit-hook(?:\s[^>]*)?>.*?</user-prompt-submit-hook>")
            .expect("prompt hook regex")
    })
}

fn exclude_block_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)<(task-notification|command-name|command-message|command-args|local-command-caveat|local-command-stdout|local-command-stderr|bash-input|bash-stdout|bash-stderr)(?:\s[^>]*)?>",
        )
        .expect("exclude block regex")
    })
}

fn slash_command_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/[A-Za-z0-9_:.-]+$").expect("slash command regex"))
}

fn interrupt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^\[Request interrupted by user[^\]]*\]$").expect("interrupt regex")
    })
}
