//! DeepSeek event-log records.
//!
//! A human prompt is `user/message` whose `source.kind` is `user`. The same
//! record type carries injected context (`agent-instructions`, `runtime-context`,
//! `tool-jobs`, and anything else) and those never become prompts. Spliced
//! inbox records are a separate type and are ignored, so the later real
//! `user/message` is counted once.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};

use crate::harnesses::common::file_path;
use crate::models::TodoItem;
use crate::util::{load_json_object, one_line, parse_timestamp};

pub(super) const MAX_PROMPT_CHARS: usize = 4_000;
pub(super) const MAX_SUMMARY_CHARS: usize = 20_000;
pub(super) const MAX_ASSISTANT_CHARS: usize = 5_000;

pub(super) fn bare_session_id(value: &str) -> String {
    let text = value.trim();
    let folded = text.to_lowercase();
    if folded.starts_with("session-") {
        return text.chars().skip("session-".chars().count()).collect();
    }
    text.to_string()
}

pub(super) fn record_time(record: &Map<String, Value>) -> Option<DateTime<Utc>> {
    record.get("time").and_then(parse_timestamp)
}

pub(super) fn is_delegated(header: &Map<String, Value>) -> bool {
    header
        .get("delegationDepth")
        .and_then(Value::as_i64)
        .is_some_and(|depth| depth > 0)
}

pub(super) fn header_cwd(header: &Map<String, Value>) -> String {
    string_field(header, "cwd")
}

pub(super) fn human_prompt(record: &Map<String, Value>) -> String {
    if kind(record) != "user/message" {
        return String::new();
    }
    let Some(data) = data_of(record) else {
        return String::new();
    };
    let Some(source) = data.get("source").and_then(Value::as_object) else {
        return String::new();
    };
    if source.get("kind").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    content_text(data.get("content")).trim().to_string()
}

pub(super) fn assistant_text(record: &Map<String, Value>) -> String {
    if kind(record) != "assistant/message" {
        return String::new();
    }
    let Some(data) = data_of(record) else {
        return String::new();
    };
    let Some(message) = data.get("message").and_then(Value::as_object) else {
        return String::new();
    };
    content_text(message.get("content")).trim().to_string()
}

/// `assistant/chunk` contributes text only for `reason.kind == "error"`.
pub(super) fn chunk_error_text(record: &Map<String, Value>) -> String {
    if kind(record) != "assistant/chunk" {
        return String::new();
    }
    let Some(data) = data_of(record) else {
        return String::new();
    };
    let Some(chunk) = data.get("chunk").and_then(Value::as_object) else {
        return String::new();
    };
    let Some(reason) = chunk.get("reason").and_then(Value::as_object) else {
        return String::new();
    };
    if reason.get("kind").and_then(Value::as_str) != Some("error") {
        return String::new();
    }
    let Some(failure) = reason.get("failure").and_then(Value::as_object) else {
        return String::new();
    };
    let Some(message) = failure.get("message").and_then(Value::as_str) else {
        return String::new();
    };
    message.trim().to_string()
}

pub(super) fn model_of(record: &Map<String, Value>) -> String {
    let Some(data) = data_of(record) else {
        return String::new();
    };
    let model = match kind(record) {
        "request/header" => data
            .get("header")
            .and_then(Value::as_object)
            .and_then(|header| header.get("config"))
            .and_then(Value::as_object)
            .and_then(|config| config.get("model")),
        "model/selection" => data.get("model"),
        _ => None,
    };
    match model {
        Some(Value::String(text)) => text.trim().to_string(),
        _ => String::new(),
    }
}

pub(super) fn cwd_of(record: &Map<String, Value>) -> String {
    if kind(record) != "working-directory/change" {
        return String::new();
    }
    data_of(record)
        .map(|data| string_field(data, "cwd"))
        .unwrap_or_default()
}

pub(super) fn title_of(record: &Map<String, Value>) -> String {
    if kind(record) != "session/title" {
        return String::new();
    }
    data_of(record)
        .map(|data| string_field(data, "title"))
        .unwrap_or_default()
}

pub(super) fn compaction_text(record: &Map<String, Value>) -> String {
    if kind(record) != "compaction/summary" {
        return String::new();
    }
    let Some(data) = data_of(record) else {
        return String::new();
    };
    let summary = content_text(data.get("summary"));
    if !summary.is_empty() {
        return summary;
    }
    content_text(data.get("rawOutput"))
}

pub(super) fn tool_call(record: &Map<String, Value>) -> Option<(String, Map<String, Value>)> {
    if kind(record) != "tool/call" {
        return None;
    }
    let data = data_of(record)?;
    let name = match data.get("name") {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        _ => "tool".to_string(),
    };
    let arguments = match data.get("arguments") {
        Some(Value::String(text)) => load_json_object(text.as_bytes()).unwrap_or_default(),
        _ => Map::new(),
    };
    Some((name, arguments))
}

pub(super) fn tool_detail(name: &str, arguments: &Map<String, Value>) -> String {
    for key in detail_keys(name) {
        if let Some(text) = detail_value(arguments.get(*key)) {
            return text;
        }
    }
    for value in arguments.values() {
        if let Value::String(text) = value {
            if !text.trim().is_empty() {
                return one_line(text, 160);
            }
        }
    }
    String::new()
}

pub(super) fn edited_path(arguments: &Map<String, Value>, cwd: &str) -> String {
    let Some(raw) = arguments.get("file_path").and_then(Value::as_str) else {
        return String::new();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut wrapper = Map::new();
    wrapper.insert("path".to_string(), Value::String(trimmed.to_string()));
    file_path(Some(&wrapper), cwd, &["path"])
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    name == "edit" || name == "write"
}

pub(super) fn todos_from_tool(name: &str, arguments: &Map<String, Value>) -> Option<Vec<TodoItem>> {
    if name != "todo_write" {
        return None;
    }
    Some(normalize_todos(arguments.get("todos")))
}

pub(super) fn todos_from_record(record: &Map<String, Value>) -> Option<Vec<TodoItem>> {
    if kind(record) != "todo/write" {
        return None;
    }
    let items = data_of(record).and_then(|data| data.get("todos"));
    Some(normalize_todos(items))
}

fn normalize_todos(value: Option<&Value>) -> Vec<TodoItem> {
    let Some(items) = value.and_then(Value::as_array) else {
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
            status: todo_status(item.get("status")),
        });
    }
    todos
}

fn todo_subject(item: &Map<String, Value>) -> String {
    let raw = match item.get("content") {
        Some(Value::String(text)) if !text.is_empty() => text.as_str(),
        _ => match item.get("subject") {
            Some(Value::String(text)) => text.as_str(),
            _ => "",
        },
    };
    one_line(raw, 200)
}

fn todo_status(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        _ => String::new(),
    }
}

fn detail_keys(name: &str) -> &'static [&'static str] {
    match name {
        "bash" => &["command"],
        "read" | "edit" | "write" | "read_image" => &["file_path"],
        "grep" | "glob" => &["pattern"],
        "web_fetch" => &["url"],
        "skill" => &["name"],
        "subagent" => &["description"],
        "send_message" => &["agent_id"],
        "job_output" | "job_kill" => &["job_id"],
        "present" => &["files"],
        _ => &[],
    }
}

fn detail_value(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.trim().is_empty() => Some(one_line(text, 160)),
        Value::Array(items) => {
            let parts: Vec<&str> = items
                .iter()
                .filter_map(Value::as_str)
                .filter(|item| !item.trim().is_empty())
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(one_line(&parts.join(", "), 160))
            }
        }
        _ => None,
    }
}

fn content_text(content: Option<&Value>) -> String {
    let Some(blocks) = content.and_then(Value::as_array) else {
        return String::new();
    };
    let mut parts = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = block.get("text").and_then(Value::as_str) else {
            continue;
        };
        if text.trim().is_empty() {
            continue;
        }
        parts.push(text);
    }
    parts.join("\n")
}

fn data_of(record: &Map<String, Value>) -> Option<&Map<String, Value>> {
    record.get("data").and_then(Value::as_object)
}

fn kind(record: &Map<String, Value>) -> &str {
    record.get("type").and_then(Value::as_str).unwrap_or("")
}

fn string_field(record: &Map<String, Value>, key: &str) -> String {
    match record.get(key) {
        Some(Value::String(text)) => text.trim().to_string(),
        _ => String::new(),
    }
}
