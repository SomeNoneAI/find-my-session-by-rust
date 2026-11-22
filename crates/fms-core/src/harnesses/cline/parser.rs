//! Streaming reader for Cline's pretty-printed transcript objects.
//!
//! The messages file is one JSON document, not JSONL. The reader locates the
//! `"messages"` array and decodes values incrementally so a session is never
//! loaded whole. Prompt text is the inside of `<user_input>`, with injected
//! system lines and compaction summaries rejected.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::OnceLock;

use crate::harnesses::common::file_path;
use crate::util::{block_text, one_line, parse_timestamp, parse_timestamp_str};

pub(super) const HEAD_BYTES: u64 = 1_000_000;
pub(super) const HEAD_RECORDS: usize = 400;
pub(super) const TAIL_BYTES: u64 = 1_000_000;
pub(super) const TAIL_BYTES_EXTENDED: u64 = 4_000_000;
pub(super) const TAIL_BYTES_MAX: u64 = 16_000_000;
const ARRAY_SCAN_BYTES: usize = 8_000_000;
const CHUNK_BYTES: usize = 262_144;
const HEAD_UPDATED_BYTES: usize = 65_536;

pub(super) const MAX_PROMPT_CHARS: usize = 4_000;
pub(super) const MAX_SUMMARY_CHARS: usize = 20_000;
pub(super) const MAX_ASSISTANT_CHARS: usize = 5_000;
pub(super) const MAX_TITLE_CHARS: usize = 200;
pub(super) const MAX_EXCHANGES: usize = 50;
pub(super) const MAX_ASSISTANT_PER_EXCHANGE: usize = 3;
pub(super) const MAX_TOOLS_PER_EXCHANGE: usize = 8;
pub(super) const MAX_RECENT_TOOLS: usize = 20;
pub(super) const MAX_EDITED_FILES: usize = 30;

const INJECTED_PREFIXES: &[&str] = &[
    "[SYSTEM]",
    "System-delivered ",
    "Your previous response was cut off",
];

const NESTED_DETAIL_KEYS: &[&str] = &["path", "url", "query", "prompt", "command"];

fn user_input_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<user_input(?:\s[^>]*)?>(.*?)</user_input>").unwrap())
}

fn user_input_open_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"<user_input(?:\s[^>]*)?>").unwrap())
}

fn head_updated_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""updated_at"\s*:\s*"([^"]+)""#).unwrap())
}

fn ws_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

#[derive(Debug, Default)]
pub(super) struct SessionMeta {
    pub cwd: String,
    pub model: String,
    pub branch: String,
    pub version: String,
    pub source: String,
    pub title: String,
    pub prompt: String,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
}

pub(super) fn load_meta(path: &Path) -> SessionMeta {
    let Ok(bytes) = std::fs::read(path) else {
        return SessionMeta::default();
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return SessionMeta::default();
    };
    let metadata = map.get("metadata").and_then(Value::as_object);
    let origin = metadata
        .and_then(|meta| meta.get("sessionHistoryOrigin"))
        .and_then(Value::as_object);
    let git = metadata
        .and_then(|meta| meta.get("git"))
        .and_then(Value::as_object);
    SessionMeta {
        cwd: json_string(map.get("cwd")),
        model: json_string(map.get("model")),
        branch: git
            .map(|git| json_string(git.get("branch")))
            .unwrap_or_default(),
        version: origin
            .map(|origin| json_string(origin.get("version")))
            .unwrap_or_default(),
        source: json_string(map.get("source")),
        title: metadata
            .map(|meta| json_string(meta.get("title")))
            .unwrap_or_default(),
        prompt: json_string(map.get("prompt")),
        started_at: map.get("started_at").and_then(parse_timestamp),
        ended_at: map.get("ended_at").and_then(parse_timestamp),
    }
}

fn json_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

/// Byte offset just after the `"messages": [` opener, if one exists in the head.
pub(super) fn array_offset(path: &Path) -> Option<u64> {
    let data = read_prefix(path, ARRAY_SCAN_BYTES)?;
    find_messages_array(&data).map(|offset| offset as u64)
}

fn read_prefix(path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 64 * 1024];
    while buf.len() < max_bytes {
        let n = file.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        let room = max_bytes - buf.len();
        buf.extend_from_slice(&tmp[..n.min(room)]);
    }
    Some(buf)
}

fn find_messages_array(data: &[u8]) -> Option<usize> {
    let mut line_start = 0usize;
    while line_start < data.len() {
        let mut cursor = line_start;
        while cursor < data.len() && matches!(data[cursor], b' ' | b'\t') {
            cursor += 1;
        }
        const KEY: &[u8] = b"\"messages\"";
        if data.get(cursor..).is_some_and(|rest| rest.starts_with(KEY)) {
            let mut after = cursor + KEY.len();
            while after < data.len() && matches!(data[after], b' ' | b'\t') {
                after += 1;
            }
            if data.get(after) == Some(&b':') {
                after += 1;
                while after < data.len() && matches!(data[after], b' ' | b'\t') {
                    after += 1;
                }
                if data.get(after) == Some(&b'[') {
                    return Some(after + 1);
                }
            }
        }
        match data[line_start..].iter().position(|byte| *byte == b'\n') {
            Some(rel) => line_start += rel + 1,
            None => break,
        }
    }
    None
}

pub(super) struct MessageIter {
    file: File,
    pending: Vec<u8>,
    buffer: String,
    remaining: Option<u64>,
    eof: bool,
    count: usize,
    max_records: Option<usize>,
    done: bool,
}

impl MessageIter {
    pub(super) fn open(
        path: &Path,
        offset: u64,
        max_bytes: Option<u64>,
        max_records: Option<usize>,
    ) -> Option<Self> {
        let mut file = File::open(path).ok()?;
        file.seek(SeekFrom::Start(offset)).ok()?;
        Some(Self {
            file,
            pending: Vec::new(),
            buffer: String::new(),
            remaining: max_bytes,
            eof: false,
            count: 0,
            max_records,
            done: false,
        })
    }

    fn read_chunk(&mut self) -> Vec<u8> {
        let size = match self.remaining {
            Some(0) => return Vec::new(),
            Some(left) => (left as usize).min(CHUNK_BYTES),
            None => CHUNK_BYTES,
        };
        let mut buf = vec![0u8; size];
        let n = self.file.read(&mut buf).unwrap_or(0);
        buf.truncate(n);
        if let Some(left) = self.remaining.as_mut() {
            *left = left.saturating_sub(n as u64);
        }
        buf
    }

    fn read_more(&mut self) -> bool {
        if self.eof {
            return false;
        }
        let chunk = self.read_chunk();
        if chunk.is_empty() {
            self.eof = true;
            let extra = finish_utf8(&mut self.pending);
            let added = !extra.is_empty();
            self.buffer.push_str(&extra);
            return added;
        }
        self.buffer
            .push_str(&push_utf8(&mut self.pending, &chunk, false));
        true
    }

    fn prepare_value(&mut self) -> bool {
        loop {
            trim_start_in_place(&mut self.buffer);
            if self.buffer.starts_with(',') {
                self.buffer.drain(..1);
                trim_start_in_place(&mut self.buffer);
            }
            if self.buffer.starts_with(']') {
                return false;
            }
            if !self.buffer.is_empty() {
                return true;
            }
            if !self.read_more() {
                return false;
            }
        }
    }
}

impl Iterator for MessageIter {
    type Item = Map<String, Value>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        loop {
            if !self.prepare_value() {
                self.done = true;
                return None;
            }
            match raw_decode(&self.buffer) {
                Some((value, end)) => {
                    if end == 0 || !self.buffer.is_char_boundary(end) {
                        self.done = true;
                        return None;
                    }
                    self.buffer.drain(..end);
                    let Value::Object(map) = value else {
                        continue;
                    };
                    self.count += 1;
                    if self.max_records.is_some_and(|max| self.count >= max) {
                        self.done = true;
                    }
                    return Some(map);
                }
                None => {
                    if !self.read_more() {
                        self.done = true;
                        return None;
                    }
                }
            }
        }
    }
}

fn raw_decode(input: &str) -> Option<(Value, usize)> {
    let mut stream = serde_json::Deserializer::from_str(input).into_iter::<Value>();
    let value = stream.next()?.ok()?;
    let end = stream.byte_offset();
    if end == 0 || end > input.len() || !input.is_char_boundary(end) {
        return None;
    }
    Some((value, end))
}

fn trim_start_in_place(text: &mut String) {
    let trimmed = text.trim_start().len();
    let drop_bytes = text.len() - trimmed;
    if drop_bytes > 0 {
        text.drain(..drop_bytes);
    }
}

fn push_utf8(pending: &mut Vec<u8>, chunk: &[u8], fin: bool) -> String {
    pending.extend_from_slice(chunk);
    let mut out = String::new();
    loop {
        if pending.is_empty() {
            break;
        }
        match std::str::from_utf8(pending) {
            Ok(valid) => {
                out.push_str(valid);
                pending.clear();
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if valid > 0 {
                    out.push_str(std::str::from_utf8(&pending[..valid]).unwrap_or(""));
                }
                match err.error_len() {
                    Some(len) => {
                        out.push('\u{FFFD}');
                        let end = (valid + len).min(pending.len());
                        pending.drain(..end);
                    }
                    None => {
                        pending.drain(..valid);
                        if fin {
                            out.push('\u{FFFD}');
                            pending.clear();
                        }
                        break;
                    }
                }
            }
        }
    }
    out
}

fn finish_utf8(pending: &mut Vec<u8>) -> String {
    push_utf8(pending, &[], true)
}

fn looks_like_message(value: &Map<String, Value>) -> bool {
    let role_ok = matches!(
        value.get("role").and_then(Value::as_str),
        Some("user" | "assistant")
    );
    let content_ok = matches!(value.get("content"), Some(Value::Array(_)));
    role_ok && content_ok
}

/// `{` offsets of pretty-printed message objects inside a tail window.
fn message_start_offsets(data: &[u8]) -> Vec<usize> {
    let mut found = Vec::new();
    let mut line_start = 0usize;
    while line_start < data.len() && found.len() < 32 {
        let mut cursor = line_start;
        let mut spaces = 0usize;
        while cursor < data.len() && data[cursor] == b' ' && spaces < 9 {
            spaces += 1;
            cursor += 1;
        }
        if (2..=8).contains(&spaces) && data.get(cursor) == Some(&b'{') {
            let mut after = cursor + 1;
            while after < data.len() && matches!(data[after], b' ' | b'\t' | b'\r') {
                after += 1;
            }
            if after == data.len() || data.get(after) == Some(&b'\n') {
                found.push(cursor);
            }
        }
        match data[line_start..].iter().position(|byte| *byte == b'\n') {
            Some(rel) => line_start += rel + 1,
            None => break,
        }
    }
    found
}

pub(super) fn tail_messages(path: &Path, window: u64) -> Vec<Map<String, Value>> {
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    if size == 0 {
        return Vec::new();
    }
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
    let mut base = start;
    if start > 0 {
        let Some(newline) = data.iter().position(|byte| *byte == b'\n') else {
            return Vec::new();
        };
        base += newline as u64 + 1;
        data.drain(..=newline);
    }
    for pos in message_start_offsets(&data) {
        let Some(iter) = MessageIter::open(path, base + pos as u64, Some(window), None) else {
            continue;
        };
        let records: Vec<_> = iter.collect();
        if records.first().is_some_and(looks_like_message) {
            return records;
        }
    }
    Vec::new()
}

pub(super) fn head_updated_at(path: &Path) -> Option<DateTime<Utc>> {
    let mut file = File::open(path).ok()?;
    let mut buf = vec![0u8; HEAD_UPDATED_BYTES];
    let n = file.read(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let captured = head_updated_re().captures(&text)?.get(1)?.as_str();
    parse_timestamp_str(captured)
}

pub(super) fn message_time(message: &Map<String, Value>) -> Option<DateTime<Utc>> {
    message.get("ts").and_then(parse_timestamp)
}

pub(super) fn prompt_text(message: &Map<String, Value>) -> String {
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    let Some(Value::Array(blocks)) = message.get("content") else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in blocks {
        let Some(map) = block.as_object() else {
            continue;
        };
        match map.get("type").and_then(Value::as_str) {
            Some("tool_result") => return String::new(),
            Some("text") => {
                if let Some(text) = map.get("text").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        parts.push(text.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    if parts.is_empty() {
        return String::new();
    }
    clean_prompt(&parts.join("\n"))
}

pub(super) fn clean_prompt(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let matched = user_input_re().is_match(value);
    let text = if matched {
        user_input_re()
            .captures_iter(value)
            .filter_map(|cap| cap.get(1).map(|part| part.as_str()))
            .filter(|part| !part.trim().is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    } else if user_input_open_re().is_match(value) || value.contains("</user_input>") {
        user_input_open_re()
            .replace_all(value, "")
            .replace("</user_input>", "")
    } else {
        value.to_string()
    };
    let text = text.trim();
    if text.is_empty()
        || INJECTED_PREFIXES
            .iter()
            .any(|prefix| text.starts_with(prefix))
    {
        return String::new();
    }
    if text.starts_with("Context summary:") {
        return String::new();
    }
    text.to_string()
}

pub(super) fn assistant_text(message: &Map<String, Value>) -> String {
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return String::new();
    }
    let Some(Value::Array(blocks)) = message.get("content") else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in blocks {
        let Some(map) = block.as_object() else {
            continue;
        };
        if map.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        if let Some(text) = map.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                parts.push(text.to_string());
            }
        }
    }
    parts.join("\n")
}

pub(super) fn tool_uses(message: &Map<String, Value>) -> Vec<(String, Value)> {
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(Value::Array(blocks)) = message.get("content") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for block in blocks {
        let Some(map) = block.as_object() else {
            continue;
        };
        if map.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let Some(name) = map.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let input = map.get("input").cloned().unwrap_or(Value::Null);
        found.push((name.to_string(), input));
    }
    found
}

fn detail_keys(name: &str) -> &'static [&'static str] {
    match name {
        "run_commands" => &["commands"],
        "editor" => &["path"],
        "read_files" => &["files"],
        "search_codebase" => &["queries"],
        "fetch_web_content" => &["requests"],
        "skills" => &["skill", "args"],
        "ask_question" => &["question"],
        "team_task" => &["title", "description"],
        "team_spawn_teammate" => &["agentId", "rolePrompt"],
        "team_run_task" => &["agentId", "task"],
        "submit_and_exit" => &["summary"],
        _ => &[],
    }
}

fn detail_from_value(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => match items.first() {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Object(map)) => {
                for key in NESTED_DETAIL_KEYS {
                    if let Some(Value::String(text)) = map.get(*key) {
                        if !text.trim().is_empty() {
                            return text.clone();
                        }
                    }
                }
                String::new()
            }
            _ => String::new(),
        },
        _ => String::new(),
    }
}

pub(super) fn tool_detail(name: &str, input: &Value) -> String {
    let Some(map) = input.as_object() else {
        return String::new();
    };
    for key in detail_keys(name) {
        let text = map.get(*key).map(detail_from_value).unwrap_or_default();
        if !text.trim().is_empty() {
            return one_line(&text, 160);
        }
    }
    for value in map.values() {
        let text = detail_from_value(value);
        if !text.trim().is_empty() {
            return one_line(&text, 160);
        }
    }
    String::new()
}

pub(super) fn edited_path(name: &str, input: &Value, cwd: &str) -> String {
    if name != "editor" {
        return String::new();
    }
    file_path(input.as_object(), cwd, &["path"])
}

/// CLI and desktop sessions do not record a todo file.
pub(super) fn session_todos() -> Vec<crate::models::TodoItem> {
    Vec::new()
}

pub(super) fn compaction_summary(path: &Path) -> String {
    if !path.is_file() {
        return String::new();
    }
    let Some(offset) = array_offset(path) else {
        return String::new();
    };
    let Some(iter) = MessageIter::open(path, offset, Some(HEAD_BYTES), Some(HEAD_RECORDS)) else {
        return String::new();
    };
    for message in iter {
        if message.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(Value::Array(blocks)) = message.get("content") else {
            continue;
        };
        for block in blocks {
            let Some(map) = block.as_object() else {
                continue;
            };
            if map.get("type").and_then(Value::as_str) != Some("text") {
                continue;
            }
            if let Some(text) = map.get("text").and_then(Value::as_str) {
                if text.trim().starts_with("Context summary:") {
                    return block_text(text, MAX_SUMMARY_CHARS);
                }
            }
        }
    }
    String::new()
}

pub(super) fn is_generic_prompt(value: &str) -> bool {
    if crate::harnesses::common::is_generic(value) {
        return true;
    }
    let compact = ws_re().replace_all(value, " ");
    let compact = compact.trim().to_lowercase();
    matches!(compact.as_str(), "hi" | "hello" | "你好")
}

pub(super) fn choose_title(first_prompt: &str, last_prompt: &str) -> String {
    for candidate in [last_prompt, first_prompt] {
        if !candidate.is_empty() && !is_generic_prompt(candidate) {
            return one_line(candidate, 100);
        }
    }
    let fallback = if !last_prompt.is_empty() {
        last_prompt
    } else {
        first_prompt
    };
    one_line(fallback, 100)
}
