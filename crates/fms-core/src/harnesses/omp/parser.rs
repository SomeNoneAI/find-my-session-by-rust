//! Oh My Pi JSONL record parsing.
//!
//! A user message is human-authored only when `attribution` is missing or
//! `user`. Other attributions, `custom` records, and `toolResult` messages
//! are not prompts. `title` / `title_change` supply the title (last wins).
//! `model_change.model` already includes the provider and outranks the bare
//! assistant model.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::{file_path, tool_detail, FILE_KEYS};
use crate::models::TodoItem;
use crate::util::{block_text, one_line, parse_timestamp};

pub(super) const MAX_PROMPT_CHARS: usize = 4_000;
pub(super) const MAX_SUMMARY_CHARS: usize = 20_000;
pub(super) const MAX_ASSISTANT_CHARS: usize = 5_000;

fn system_reminder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<system-reminder(?:\s[^>]*)?>.*?</system-reminder>").unwrap()
    })
}

pub(super) fn clean_prompt(value: &str) -> String {
    system_reminder_re()
        .replace_all(value, "")
        .trim()
        .to_string()
}

pub(super) fn message(record: &Map<String, Value>) -> Option<&Map<String, Value>> {
    if record.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    record.get("message").and_then(Value::as_object)
}

fn content_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    if let Value::String(text) = content {
        return text.clone();
    }
    let Some(blocks) = content.as_array() else {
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
        if let Some(Value::String(text)) = block.get("text") {
            if !text.trim().is_empty() {
                parts.push(text.as_str());
            }
        }
    }
    parts.join("\n")
}

fn accepts_attribution(message: &Map<String, Value>) -> bool {
    match message.get("attribution") {
        Some(Value::String(value)) => {
            let folded = value.trim().to_lowercase();
            folded.is_empty() || folded == "user"
        }
        _ => true,
    }
}

pub(super) fn prompt_from_record(record: &Map<String, Value>) -> String {
    let Some(message) = message(record) else {
        return String::new();
    };
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    if !accepts_attribution(message) {
        return String::new();
    }
    clean_prompt(&content_text(message.get("content")))
}

pub(super) fn assistant_text(record: &Map<String, Value>) -> String {
    let Some(message) = message(record) else {
        return String::new();
    };
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return String::new();
    }
    let text = content_text(message.get("content"));
    let error = message
        .get("errorMessage")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("");
    if error.is_empty() {
        return text;
    }
    if text.is_empty() {
        return error.to_string();
    }
    format!("{text}\n{error}").trim().to_string()
}

pub(super) struct ParsedTool {
    pub name: String,
    pub detail: String,
    pub todos: Vec<TodoItem>,
    pub edited_path: String,
}

pub(super) fn parsed_tools(record: &Map<String, Value>, cwd: &str) -> Vec<ParsedTool> {
    let Some(message) = message(record) else {
        return Vec::new();
    };
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let Some(blocks) = message.get("content").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut tools = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        if block.get("type").and_then(Value::as_str) != Some("toolCall") {
            continue;
        }
        let Some(name) = block.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let folded = name.to_lowercase();
        let arguments = block.get("arguments").and_then(Value::as_object);
        let edited_path = if is_edit_tool(&folded) {
            file_path(arguments, cwd, FILE_KEYS)
        } else {
            String::new()
        };
        let todos = if folded.contains("todo") {
            arguments
                .and_then(|args| args.get("todos"))
                .map(normalize_todos)
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        tools.push(ParsedTool {
            name: name.to_string(),
            detail: tool_detail(arguments, detail_keys(&folded)),
            todos,
            edited_path,
        });
    }
    tools
}

fn is_edit_tool(name: &str) -> bool {
    matches!(
        name,
        "edit" | "write" | "multi_edit" | "apply_patch" | "ast_edit" | "notebook_edit"
    )
}

fn detail_keys(name: &str) -> &'static [&'static str] {
    match name {
        "read" | "write" | "edit" | "ast_edit" => &["path", "file_path"],
        "bash" => &["command"],
        "grep" | "glob" | "find" => &["pattern"],
        "task" | "agent" => &["description", "prompt"],
        _ => &[],
    }
}

pub(super) fn read_header(records: &[Map<String, Value>]) -> Option<&Map<String, Value>> {
    records
        .iter()
        .find(|record| record.get("type").and_then(Value::as_str) == Some("session"))
}

pub(super) fn header_session_id(header: &Map<String, Value>) -> Option<String> {
    let text = header.get("id").and_then(Value::as_str)?.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

pub(super) fn header_cwd(header: &Map<String, Value>) -> String {
    header
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("")
        .to_string()
}

pub(super) fn header_version(header: &Map<String, Value>) -> String {
    header
        .get("version")
        .map(version_text)
        .filter(|text| !text.is_empty())
        .unwrap_or_default()
}

pub(super) fn version_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) if number.is_i64() => number.as_i64().unwrap_or(0).to_string(),
        Value::Number(number) if number.is_u64() => number.as_u64().unwrap_or(0).to_string(),
        Value::Number(number) => match number.as_f64() {
            Some(value) if value.is_finite() && value.fract() == 0.0 => format!("{value:.1}"),
            Some(value) if value.is_finite() => format!("{value}"),
            _ => String::new(),
        },
        _ => String::new(),
    }
}

pub(super) fn title_value(record: &Map<String, Value>) -> Option<String> {
    let value = record.get("title").and_then(Value::as_str)?;
    let text = one_line(value, 200);
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

pub(super) fn title_from(records: &[Map<String, Value>]) -> String {
    let mut title = String::new();
    for record in records {
        if !matches!(
            record.get("type").and_then(Value::as_str),
            Some("title" | "title_change")
        ) {
            continue;
        }
        if let Some(value) = title_value(record) {
            title = value;
        }
    }
    title
}

pub(super) fn model_change_value(record: &Map<String, Value>) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("model_change") {
        return None;
    }
    let value = record.get("model").and_then(Value::as_str)?.trim();
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

pub(super) fn model_from(records: &[Map<String, Value>]) -> String {
    let mut event_model = String::new();
    let mut message_model = String::new();
    for record in records {
        if record.get("type").and_then(Value::as_str) == Some("model_change") {
            if let Some(value) = model_change_value(record) {
                event_model = value;
            }
            continue;
        }
        let Some(message) = message(record) else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(value) = message.get("model").and_then(Value::as_str) else {
            continue;
        };
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            message_model = trimmed.to_string();
        }
    }
    if event_model.is_empty() {
        message_model
    } else {
        event_model
    }
}

pub(super) fn first_prompt(records: &[Map<String, Value>]) -> String {
    for record in records {
        let text = prompt_from_record(record);
        if !text.is_empty() {
            return block_text(&text, MAX_PROMPT_CHARS);
        }
    }
    String::new()
}

pub(super) fn last_prompt(records: &[Map<String, Value>]) -> String {
    for record in records.iter().rev() {
        let text = prompt_from_record(record);
        if !text.is_empty() {
            return block_text(&text, MAX_PROMPT_CHARS);
        }
    }
    String::new()
}

pub(super) fn latest_timestamp(records: &[Map<String, Value>]) -> Option<DateTime<Utc>> {
    let mut latest = None;
    for record in records {
        let Some(timestamp) = record.get("timestamp").and_then(parse_timestamp) else {
            continue;
        };
        if latest.map(|current| timestamp > current).unwrap_or(true) {
            latest = Some(timestamp);
        }
    }
    latest
}

pub(super) fn compaction_summary(record: &Map<String, Value>) -> String {
    if record.get("type").and_then(Value::as_str) != Some("compaction") {
        return String::new();
    }
    let Some(summary) = record.get("summary").and_then(Value::as_str) else {
        return String::new();
    };
    if summary.trim().is_empty() {
        return String::new();
    }
    block_text(summary, MAX_SUMMARY_CHARS)
}

fn normalize_todos(value: &Value) -> Vec<TodoItem> {
    let nested = if let Value::Object(map) = value {
        map.get("todos")
    } else {
        Some(value)
    };
    let Some(items) = nested.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut todos = Vec::new();
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        let subject = one_line(&todo_raw_text(item), 200);
        if subject.is_empty() {
            continue;
        }
        let mut status = match item.get("status") {
            Some(Value::String(text)) => text.clone(),
            Some(Value::Null) | None => String::new(),
            Some(other) => version_text(other),
        };
        if status == "done" {
            status = "completed".to_string();
        }
        todos.push(TodoItem {
            id: None,
            subject,
            description: None,
            status,
        });
    }
    todos
}

fn todo_raw_text(item: &Map<String, Value>) -> String {
    for key in ["content", "subject", "activeForm"] {
        match item.get(key) {
            Some(Value::String(text)) if !text.is_empty() => return text.clone(),
            Some(Value::Bool(false) | Value::Null) | None => continue,
            Some(Value::String(_)) => continue,
            Some(other) => {
                let text = version_text(other);
                if !text.is_empty() {
                    return text;
                }
            }
        }
    }
    String::new()
}
