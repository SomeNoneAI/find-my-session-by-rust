//! Message-queue items, todos, file-change snapshots, and prompt filtering.
//!
//! A human prompt is a `status: sent` item whose text blocks survive wrapper
//! stripping. Image and assistant blocks are context. Compaction and tool calls
//! are read when a queue item carries them; the observed store usually does not.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

use crate::harnesses::common::{is_generic, tool_detail};
use crate::models::{EditedFile, TodoItem};
use crate::util::{one_line, parse_timestamp, parse_timestamp_num};

const TITLE_LIMIT: usize = 120;

pub(super) struct ParsedTool {
    pub name: String,
    pub detail: String,
}

pub(super) struct QueueItem {
    pub order: i64,
    pub created_key: String,
    pub model_id: String,
    pub preview: String,
    pub prompt: String,
    pub is_user: bool,
    pub timestamp: Option<DateTime<Utc>>,
    pub compaction: Option<String>,
    pub tools: Vec<ParsedTool>,
    pub raw: Value,
}

pub(super) fn epoch_ms(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::Number(number) => {
            let millis = number.as_f64()?;
            if millis <= 0.0 || !millis.is_finite() {
                return None;
            }
            // Index and queue clocks are epoch milliseconds. Always divide;
            // do not treat a small number as seconds.
            parse_timestamp_num(millis / 1000.0)
        }
        Value::String(_) => parse_timestamp(value),
        _ => None,
    }
}

pub(super) fn items_in_queue(bytes: &[u8], session_id: &str) -> Vec<QueueItem> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(conversations) = value.get("conversations").and_then(Value::as_object) else {
        return Vec::new();
    };
    let wanted = session_id.to_lowercase();
    let mut items = Vec::new();
    for (conversation_id, conversation) in conversations {
        if conversation_id.to_lowercase() != wanted {
            continue;
        }
        let Some(conversation) = conversation.as_object() else {
            continue;
        };
        let Some(records) = conversation.get("items").and_then(Value::as_array) else {
            continue;
        };
        for record in records {
            let Some(object) = record.as_object() else {
                continue;
            };
            items.push(queue_item(record, object));
        }
    }
    items
}

pub(super) fn parse_todos(bytes: &[u8]) -> Vec<TodoItem> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(records) = value.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut todos = Vec::new();
    for record in records {
        let Some(object) = record.as_object() else {
            continue;
        };
        let Some(content) = object.get("content").and_then(Value::as_str) else {
            continue;
        };
        let subject = content.trim();
        if subject.is_empty() {
            continue;
        }
        let status = object
            .get("status")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|status| !status.is_empty())
            .unwrap_or("pending");
        todos.push(TodoItem {
            id: None,
            subject: subject.to_string(),
            description: None,
            status: status.to_string(),
        });
    }
    todos
}

/// Group `file-changes/<id>/<file>_<hash>.json` names by file stem.
/// Snapshot bodies are never parsed.
pub(super) fn edited_files_from_names(names: &[String]) -> Vec<EditedFile> {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for name in names {
        let stem = match name.rsplit_once('_') {
            Some((stem, _)) => stem,
            None => name.as_str(),
        };
        let trimmed = stem.trim();
        let display = if trimmed.is_empty() {
            name.clone()
        } else {
            trimmed.to_string()
        };
        *counts.entry(display).or_insert(0) += 1;
    }
    counts
        .into_iter()
        .map(|(path, count)| EditedFile { path, count })
        .collect()
}

pub(super) fn choose_title(first: &str, last: &str) -> String {
    if meaningful_prompt(last) {
        return one_line(last, TITLE_LIMIT);
    }
    if meaningful_prompt(first) {
        return one_line(first, TITLE_LIMIT);
    }
    String::new()
}

pub(super) fn json_blob(value: &Value) -> String {
    let mut out = String::new();
    write_json(&mut out, value);
    out
}

fn queue_item(raw: &Value, object: &Map<String, Value>) -> QueueItem {
    let prompt = prompt_text(object);
    QueueItem {
        order: object.get("order").map(order_key).unwrap_or(0),
        created_key: object
            .get("createdAt")
            .map(created_sort_key)
            .unwrap_or_default(),
        model_id: object
            .get("modelId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string(),
        preview: object
            .get("previewText")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        is_user: is_user_item(object, &prompt),
        timestamp: prompt_timestamp(object),
        compaction: compaction_text(object),
        tools: tools_in_item(object),
        prompt,
        raw: raw.clone(),
    }
}

fn prompt_text(object: &Map<String, Value>) -> String {
    let mut parts = Vec::new();
    if let Some(blocks) = object.get("contentBlocks").and_then(Value::as_array) {
        for block in blocks {
            let text = text_block(block);
            if !text.is_empty() {
                parts.push(text);
            }
        }
    }
    if parts.is_empty() {
        if let Some(preview) = object.get("previewText").and_then(Value::as_str) {
            let trimmed = preview.trim();
            if !trimmed.is_empty() {
                parts.push(trimmed.to_string());
            }
        }
    }
    clean_prompt(&parts.join("\n"))
}

fn text_block(block: &Value) -> String {
    let Some(object) = block.as_object() else {
        return String::new();
    };
    if object.get("type").and_then(Value::as_str) != Some("text") {
        return String::new();
    }
    object
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string()
}

fn is_user_item(object: &Map<String, Value>, prompt: &str) -> bool {
    let status = object
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    status == "sent" && !prompt.is_empty()
}

fn prompt_timestamp(object: &Map<String, Value>) -> Option<DateTime<Utc>> {
    for key in ["createdAt", "updatedAt"] {
        if let Some(value) = object.get(key) {
            if let Some(parsed) = epoch_ms(value) {
                return Some(parsed);
            }
        }
    }
    None
}

fn compaction_text(object: &Map<String, Value>) -> Option<String> {
    for key in ["compactSummary", "compactionSummary", "compact_summary"] {
        if let Some(text) = object.get(key).and_then(Value::as_str) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let blocks = object.get("contentBlocks").and_then(Value::as_array)?;
    let mut last = None;
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "compaction" && kind != "compact" {
            continue;
        }
        let text = block
            .get("text")
            .or_else(|| block.get("summary"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            last = Some(trimmed.to_string());
        }
    }
    last
}

fn tools_in_item(object: &Map<String, Value>) -> Vec<ParsedTool> {
    let Some(blocks) = object.get("contentBlocks").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut tools = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        if kind != "tool_use" && kind != "tool_call" && kind != "function_call" {
            continue;
        }
        let name = block
            .get("name")
            .or_else(|| block.get("toolName"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if name.is_empty() {
            continue;
        }
        let detail = match block.get("input").or_else(|| block.get("arguments")) {
            Some(Value::Object(map)) => tool_detail(
                Some(map),
                &[
                    "file_path",
                    "notebook_path",
                    "path",
                    "target_file",
                    "command",
                ],
            ),
            Some(Value::String(text)) => one_line(text, 160),
            _ => String::new(),
        };
        tools.push(ParsedTool {
            name: name.to_string(),
            detail,
        });
    }
    tools
}

fn meaningful_prompt(value: &str) -> bool {
    let text = clean_prompt(value);
    if text.is_empty() || is_generic(&text) {
        return false;
    }
    let lowered = text.to_lowercase();
    !matches!(lowered.as_str(), "continue" | "继续" | "ok")
}

pub(super) fn clean_prompt(value: &str) -> String {
    let mut text = value.trim().to_string();
    for pattern in system_tag_res() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

fn system_tag_res() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        vec![
            Regex::new(r"(?s)<system-reminder\b[^>]*>.*?</system-reminder>").expect("tag regex"),
            Regex::new(r"(?s)<task-notification\b[^>]*>.*?</task-notification>")
                .expect("tag regex"),
        ]
    })
    .as_slice()
}

fn order_key(value: &Value) -> i64 {
    match value {
        Value::Bool(flag) => i64::from(*flag),
        Value::Number(number) => number.as_i64().unwrap_or(0),
        _ => 0,
    }
}

/// Python sorts by `str(createdAt)`, and `0` / `""` are falsy.
fn created_sort_key(value: &Value) -> String {
    match value {
        Value::Null | Value::Bool(false) => String::new(),
        Value::Bool(true) => "True".to_string(),
        Value::Number(number) => {
            if number.as_f64().is_some_and(|millis| millis == 0.0) {
                return String::new();
            }
            if let Some(integer) = number.as_i64() {
                return integer.to_string();
            }
            if let Some(integer) = number.as_u64() {
                return integer.to_string();
            }
            number.to_string()
        }
        Value::String(text) => {
            if text.is_empty() {
                String::new()
            } else {
                text.clone()
            }
        }
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn write_json(out: &mut String, value: &Value) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number.to_string()),
        Value::String(text) => {
            out.push_str(&serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()));
        }
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                write_json(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            for (index, (key, item)) in map.iter().enumerate() {
                if index > 0 {
                    out.push_str(", ");
                }
                out.push_str(&serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string()));
                out.push_str(": ");
                write_json(out, item);
            }
            out.push('}');
        }
    }
}
