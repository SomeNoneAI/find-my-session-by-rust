//! Record parsing for Qwen Code JSONL.
//!
//! 0.x messages use Gemini-style `parts` (`text`, `functionCall`). 1.0-preview
//! messages use Anthropic-style `content` (a string, or blocks of `text` /
//! `tool_use` / `tool_result`). Human turns are `user` records. 1.0 requires
//! `origin.kind == "human"` when `origin` is present; 0.x has no origin and
//! is accepted when the text parts are non-empty. Metadata records and
//! `ui_telemetry` never become prompts.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::{is_generic, tool_detail};
use crate::models::ToolCall;
use crate::util::{one_line, parse_timestamp};

pub(super) const MAX_PROMPT_CHARS: usize = 4_000;

const PROMPT_SKIP_PREFIXES: &[&str] = &[
    "<session_context>",
    "<environment_context>",
    "<memory>",
    "<local-command-caveat>",
];

const TEXT_KEYS: &[&str] = &[
    "filePath",
    "file_path",
    "path",
    "absolute_path",
    "command",
    "description",
    "pattern",
    "prompt",
    "url",
    "query",
];

fn wrapper_res() -> &'static [Regex] {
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
        .map(|tag| Regex::new(&format!(r"(?s)<{tag}>.*?</{tag}>")).unwrap())
        .collect()
    })
}

pub(super) fn clean_prompt(value: &str) -> String {
    let mut text = value.trim().to_string();
    for pattern in wrapper_res() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

pub(super) fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|number| number != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

fn parts(message: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    message
        .get("parts")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_object)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

fn blocks(message: &Map<String, Value>) -> Vec<&Map<String, Value>> {
    message
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_object)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default()
}

pub(super) fn message_text(message: Option<&Value>) -> String {
    let Some(Value::Object(message)) = message else {
        return String::new();
    };
    if let Some(Value::String(content)) = message.get("content") {
        return content.clone();
    }
    let mut texts = Vec::new();
    for block in blocks(message) {
        if block.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        if let Some(text) = block.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                texts.push(text.to_string());
            }
        }
    }
    if !texts.is_empty() {
        return texts.join("\n");
    }
    texts.clear();
    for part in parts(message) {
        if let Some(text) = part.get("text").and_then(Value::as_str) {
            if !text.is_empty() {
                texts.push(text.to_string());
            }
        }
    }
    texts.join("\n")
}

pub(super) fn prompt_text(record: &Map<String, Value>) -> String {
    if let Some(Value::Object(human)) = record.get("humanInput") {
        if let Some(text) = human.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return text.to_string();
            }
        }
    }
    message_text(record.get("message"))
}

fn has_skip_prefix(text: &str) -> bool {
    let lowered = text.to_lowercase();
    PROMPT_SKIP_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
}

pub(super) fn is_human_prompt(record: &Map<String, Value>) -> bool {
    if record.get("type").and_then(Value::as_str) != Some("user") {
        return false;
    }
    // Sidechain drops the human turn only. Assistant output on a sidechain
    // record is still part of the digest, matching the Python adapter.
    if json_truthy(record.get("isSidechain")) {
        return false;
    }
    if let Some(Value::Object(origin)) = record.get("origin") {
        if origin.get("kind").and_then(Value::as_str) != Some("human") {
            return false;
        }
    }
    let text = clean_prompt(&prompt_text(record));
    if text.is_empty() || has_skip_prefix(&text) {
        return false;
    }
    true
}

fn name_or_tool(value: Option<&Value>) -> String {
    match value.and_then(Value::as_str) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => "tool".to_string(),
    }
}

pub(super) fn tool_calls(record: &Map<String, Value>) -> Vec<ToolCall> {
    let Some(Value::Object(message)) = record.get("message") else {
        return Vec::new();
    };
    let timestamp = record.get("timestamp").and_then(parse_timestamp);
    let mut calls = Vec::new();
    for block in blocks(message) {
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        calls.push(ToolCall {
            name: name_or_tool(block.get("name")),
            detail: tool_detail(block.get("input").and_then(Value::as_object), TEXT_KEYS),
            timestamp,
        });
    }
    for part in parts(message) {
        let Some(call) = part.get("functionCall").and_then(Value::as_object) else {
            continue;
        };
        calls.push(ToolCall {
            name: name_or_tool(call.get("name")),
            detail: tool_detail(call.get("args").and_then(Value::as_object), TEXT_KEYS),
            timestamp,
        });
    }
    calls
}

pub(super) fn usable_model(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    !(trimmed.starts_with('<') && trimmed.ends_with('>'))
}

pub(super) fn record_model(record: &Map<String, Value>) -> String {
    let direct = record.get("model").and_then(Value::as_str).unwrap_or("");
    if usable_model(direct) {
        return direct.trim().to_string();
    }
    let nested = record
        .get("message")
        .and_then(Value::as_object)
        .and_then(|message| message.get("model"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if usable_model(nested) {
        nested.trim().to_string()
    } else {
        String::new()
    }
}

pub(super) fn assistant_text(record: &Map<String, Value>) -> String {
    let text = message_text(record.get("message"));
    if text.trim().is_empty() && json_truthy(record.get("isApiErrorMessage")) {
        return match record.get("errorFallbackMessage") {
            Some(Value::String(fallback)) => fallback.clone(),
            _ => String::new(),
        };
    }
    text
}

/// 1.0 metadata and 0.x `system` / `ui_telemetry` records carry no digest text.
pub(super) fn is_ignored_metadata(record: &Map<String, Value>) -> bool {
    let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
    if matches!(
        kind,
        "system"
            | "active-leaf"
            | "attachment"
            | "workspace-directories"
            | "runtime-config"
            | "ai-title"
            | "last-prompt"
            | "worktree-state"
    ) {
        return true;
    }
    record.get("subtype").and_then(Value::as_str) == Some("ui_telemetry")
}

/// Neither observed layout records a compaction summary. Tool chatter that
/// mentions compaction stays ordinary assistant text.
pub(super) fn compaction_text(_record: &Map<String, Value>) -> String {
    String::new()
}

/// Neither observed layout records edited files. A `read_file` or `Bash`
/// call names a path, but that path is a tool detail, not an edit.
pub(super) fn edited_file_paths(_record: &Map<String, Value>) -> Vec<String> {
    Vec::new()
}

pub(super) fn normalize_todo_status(value: Option<&Value>) -> String {
    let raw = value.and_then(Value::as_str).unwrap_or("");
    let status = raw.trim().to_lowercase();
    match status.as_str() {
        "done" => "completed".to_string(),
        "processing" => "in_progress".to_string(),
        _ => status,
    }
}

pub(super) fn todo_subject(value: Option<&Value>) -> String {
    match value.and_then(Value::as_str) {
        Some(text) => one_line(text, 200),
        None => String::new(),
    }
}

pub(super) fn ai_title_is_usable(title: &str) -> bool {
    !title.is_empty() && !is_generic(title)
}
