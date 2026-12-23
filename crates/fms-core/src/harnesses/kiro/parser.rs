use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::util::{one_line, parse_timestamp};

pub(super) const COMPACT_PREFIX: &str =
    "[SYSTEM NOTE: This conversation was summarized to fit into the context \
     window. Below is the structured output of that summarization.]";

pub(super) const EDIT_TOOLS: &[&str] = &["fs_write", "str_replace", "delete_file"];

pub(super) const TEXT_KEYS: &[&str] = &[
    "command",
    "path",
    "file_path",
    "description",
    "pattern",
    "prompt",
    "query",
    "url",
];

pub(super) const FILE_KEYS: &[&str] = &["path", "file_path", "target_file"];

fn tag_regexes() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        [
            "system-reminder",
            "task-notification",
            "command-message",
            "command-name",
            "user-prompt-submit-hook",
        ]
        .into_iter()
        .map(|tag| Regex::new(&format!(r"(?s)<{tag}\b[^>]*>.*?</{tag}>")).expect("tag regex"))
        .collect()
    })
}

pub(super) fn payload(record: &Map<String, Value>) -> Option<&Map<String, Value>> {
    record.get("payload").and_then(Value::as_object)
}

pub(super) fn timestamp(record: &Map<String, Value>) -> Option<DateTime<Utc>> {
    record.get("timestamp").and_then(parse_timestamp)
}

pub(super) fn clean_prompt(value: &str) -> String {
    let mut text = value.trim().to_string();
    for re in tag_regexes() {
        text = re.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

pub(super) fn content_str(payload: &Map<String, Value>) -> &str {
    payload.get("content").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn compaction_text(record: &Map<String, Value>) -> String {
    let Some(p) = payload(record) else {
        return String::new();
    };
    let kind = p.get("type").and_then(Value::as_str).unwrap_or("");
    if !matches!(kind, "agent_note" | "user" | "assistant" | "session_start") {
        return String::new();
    }
    let text = content_str(p).trim();
    if text.starts_with(COMPACT_PREFIX) {
        text.to_string()
    } else {
        String::new()
    }
}

pub(super) fn prompt_from_record(record: &Map<String, Value>) -> String {
    let Some(p) = payload(record) else {
        return String::new();
    };
    if p.get("type").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    if !compaction_text(record).is_empty() {
        return String::new();
    }
    clean_prompt(content_str(p))
}

pub(super) fn error_text(payload: &Map<String, Value>) -> String {
    if payload.get("type").and_then(Value::as_str) != Some("session_metadata")
        || payload.get("key").and_then(Value::as_str) != Some("displayError")
    {
        return String::new();
    }
    let Some(val) = payload.get("value") else {
        return String::new();
    };
    if let Value::String(s) = val {
        return one_line(s, 500);
    }
    let Some(obj) = val.as_object() else {
        return String::new();
    };
    let Some(message) = obj.get("message").and_then(Value::as_str) else {
        return String::new();
    };
    let msg_trimmed = message.trim();
    if msg_trimmed.is_empty() {
        return String::new();
    }
    if let Some(err_type) = obj.get("errorType").and_then(Value::as_str) {
        let et = err_type.trim();
        if !et.is_empty() {
            return one_line(&format!("{et}: {msg_trimmed}"), 500);
        }
    }
    one_line(message, 500)
}

pub(super) fn first_string(value: Option<&Value>) -> String {
    let Some(Value::Array(items)) = value else {
        return String::new();
    };
    for item in items {
        if let Some(text) = item.as_str() {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}
