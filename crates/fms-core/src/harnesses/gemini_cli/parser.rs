//! Replay and record parsing for Gemini CLI chat logs.
//!
//! A log is three shapes in one file: a header (`sessionId`), `$set`
//! snapshots, and bare messages. A `$set` that carries `messages` replaces
//! the whole list and the seen-id set. A later bare record appends unless
//! its `id` was already seen. Metadata-only `$set` lines change nothing.
//! Injected `<session_context>` / `<environment_context>` text is not a
//! human prompt. Thoughts are ignored. This format has no compaction record
//! and no edited-file list.

use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::hash::Hash;
use std::io::BufRead;
use std::sync::OnceLock;

use crate::harnesses::common::tool_detail;
use crate::models::ToolCall;
use crate::util::{load_json_object, one_line, parse_timestamp};

pub(super) const MAX_PROMPT_CHARS: usize = 4_000;
pub(super) const MAX_ASSISTANT_CHARS: usize = 5_000;

const PROMPT_SKIP_PREFIXES: &[&str] = &["<session_context>", "<environment_context>"];
const TOOL_RESPONSE_KEYS: &[&str] = &["output", "result", "content", "text"];
const MAX_TOOL_RESPONSE_CHARS: usize = 300;

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum IdKey {
    Str(String),
    Bool(bool),
    Int(i64),
    Uint(u64),
    Float(u64),
}

#[derive(Default)]
pub(super) struct Replay {
    pub header: Option<Map<String, Value>>,
    pub messages: Vec<Map<String, Value>>,
}

pub(super) fn replay_reader(mut reader: impl BufRead) -> Replay {
    let mut header = None;
    let mut messages = Vec::new();
    let mut seen = HashSet::new();
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let Some(record) = load_json_object(&buf) else {
                    continue;
                };
                absorb_record(&mut header, &mut messages, &mut seen, record);
            }
        }
    }
    Replay { header, messages }
}

pub(super) fn replay_path(path: &std::path::Path) -> Replay {
    let Ok(file) = std::fs::File::open(path) else {
        return Replay::default();
    };
    replay_reader(std::io::BufReader::new(file))
}

fn absorb_record(
    header: &mut Option<Map<String, Value>>,
    messages: &mut Vec<Map<String, Value>>,
    seen: &mut HashSet<IdKey>,
    record: Map<String, Value>,
) {
    if record.contains_key("sessionId") {
        *header = Some(record);
        return;
    }
    if record.contains_key("$set") {
        if let Some(payload) = record.get("$set").and_then(Value::as_object) {
            if payload.contains_key("messages") {
                messages.clear();
                seen.clear();
                if let Some(items) = payload.get("messages").and_then(Value::as_array) {
                    for item in items {
                        let Some(message) = item.as_object() else {
                            continue;
                        };
                        if let Some(key) = message.get("id").and_then(id_key) {
                            seen.insert(key);
                        }
                        messages.push(message.clone());
                    }
                }
            }
        }
        return;
    }
    if let Some(key) = record.get("id").and_then(id_key) {
        if !seen.insert(key) {
            return;
        }
    }
    messages.push(record);
}

fn id_key(value: &Value) -> Option<IdKey> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(IdKey::Str(text.clone())),
        Value::Bool(flag) => Some(IdKey::Bool(*flag)),
        Value::Number(number) => {
            if let Some(value) = number.as_i64() {
                Some(IdKey::Int(value))
            } else if let Some(value) = number.as_u64() {
                Some(IdKey::Uint(value))
            } else {
                number.as_f64().map(|value| IdKey::Float(value.to_bits()))
            }
        }
        _ => None,
    }
}

fn wrapper_patterns() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        ["system-reminder", "task-notification"]
            .into_iter()
            .map(|tag| Regex::new(&format!(r"(?s)<{tag}>.*?</{tag}>")).unwrap())
            .collect()
    })
}

pub(super) fn clean_prompt(value: &str) -> String {
    let mut text = value.trim().to_string();
    for pattern in wrapper_patterns() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

/// Visible `text` blocks, in order. A plain-string `content` is not text;
/// info and error records use [`plain_content`] for that shape.
pub(super) fn message_text(message: &Map<String, Value>) -> String {
    let Some(blocks) = message.get("content").and_then(Value::as_array) else {
        return String::new();
    };
    let mut texts = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        if let Some(Value::String(text)) = block.get("text") {
            if !text.is_empty() {
                texts.push(text.as_str());
            }
        }
    }
    texts.join("\n")
}

pub(super) fn plain_content(message: &Map<String, Value>) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    }
}

pub(super) fn is_human_prompt(message: &Map<String, Value>) -> bool {
    if message.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    let text = message_text(message);
    if text.is_empty() {
        return false;
    }
    let folded = text.to_lowercase();
    !PROMPT_SKIP_PREFIXES
        .iter()
        .any(|prefix| folded.starts_with(prefix))
}

pub(super) fn model_name(message: &Map<String, Value>) -> String {
    match message.get("model") {
        Some(Value::String(model)) => {
            let trimmed = model.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                trimmed.to_string()
            }
        }
        _ => String::new(),
    }
}

pub(super) fn tool_responses(message: &Map<String, Value>) -> Vec<ToolCall> {
    let Some(blocks) = message.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    let timestamp = message.get("timestamp").and_then(parse_timestamp);
    let mut tools = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        let Some(response) = block.get("functionResponse").and_then(Value::as_object) else {
            continue;
        };
        let name = tool_name(response.get("name"));
        let detail = match response.get("response") {
            Some(Value::Object(payload)) => tool_detail(Some(payload), TOOL_RESPONSE_KEYS),
            Some(Value::String(payload)) if !payload.trim().is_empty() => {
                one_line(payload, MAX_TOOL_RESPONSE_CHARS)
            }
            _ => String::new(),
        };
        tools.push(ToolCall {
            name,
            detail,
            timestamp,
        });
    }
    tools
}

fn tool_name(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Number(number)) if !number.as_f64().is_some_and(|value| value == 0.0) => {
            number.to_string()
        }
        _ => "tool".to_string(),
    }
}

pub(super) fn error_text(message: &Map<String, Value>) -> String {
    let text = plain_content(message);
    if text.trim().is_empty() {
        return String::new();
    }
    let rendered = one_line(&text, 300);
    if rendered.starts_with("[API Error") {
        rendered
    } else {
        format!("[API error] {rendered}")
    }
}

/// Gemini CLI logs observed through 0.49 do not carry a compaction record.
pub(super) fn compaction_text(_message: &Map<String, Value>) -> String {
    String::new()
}

/// Gemini CLI logs observed through 0.49 do not record edited files.
pub(super) fn edited_file_paths(_message: &Map<String, Value>) -> Vec<String> {
    Vec::new()
}
