//! JSONL record parsing for Qoder transcripts and todo files.
//!
//! Prompt filtering, compaction text, tool-call details, edited paths, and
//! todo objects stay here so the loader can stream records without re-deciding
//! what a line means.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::file_path;
use crate::models::TodoItem;
use crate::util::one_line;

const PROMPT_SKIP_PREFIXES: &[&str] = &[
    "<system-reminder>",
    "<task-notification>",
    "<user-prompt-submit-hook>",
    "<local-command",
];

const CONTINUATION_PREFIXES: &[&str] = &[
    "this session is being continued from a previous conversation",
    "the conversation is being continued",
];

const TEXT_KEYS: &[&str] = &[
    "description",
    "command",
    "query",
    "file_path",
    "path",
    "pattern",
    "prompt",
    "subject",
    "skill",
    "url",
];

const FILE_KEYS: &[&str] = &[
    "file_path",
    "notebook_path",
    "path",
    "target_file",
    "absolute_path",
];

const EDIT_TOOLS: &[&str] = &[
    "Edit",
    "Write",
    "MultiEdit",
    "NotebookEdit",
    "apply_patch",
    "StrReplace",
];

fn clean_res() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        [
            r"(?s)<system-reminder>.*?</system-reminder>",
            r"(?s)<task-notification>.*?</task-notification>",
            r"(?s)<command-message>.*?</command-message>",
            r"(?s)<command-name>.*?</command-name>",
            r"(?s)<user-prompt-submit-hook>.*?</user-prompt-submit-hook>",
        ]
        .into_iter()
        .map(|pattern| Regex::new(pattern).expect("qoder prompt cleaner"))
        .collect()
    })
    .as_slice()
}

fn slash_command_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A/\S+\z").expect("slash command"))
}

pub(super) fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

pub(super) fn record_text(record: &Map<String, Value>) -> String {
    match record.get("humanInput") {
        Some(Value::Object(human)) => {
            if let Some(text) = human.get("text").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    return text.to_string();
                }
            }
        }
        Some(Value::String(human)) if !human.trim().is_empty() => {
            return human.clone();
        }
        _ => {}
    }
    record
        .get("message")
        .and_then(Value::as_object)
        .map(|message| extract_text(message.get("content")))
        .unwrap_or_default()
}

pub(super) fn compact_summary_text(record: &Map<String, Value>) -> String {
    if let Some(message) = record.get("message").and_then(Value::as_object) {
        let text = extract_text(message.get("content"));
        if !text.trim().is_empty() {
            return text;
        }
    }
    record
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn meaningful_prompt(value: &str) -> Option<String> {
    let text = clean_prompt(value);
    if text.is_empty() {
        return None;
    }
    let lowered = text.to_lowercase();
    if PROMPT_SKIP_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
    {
        return None;
    }
    if CONTINUATION_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
    {
        return None;
    }
    if slash_command_re().is_match(&text) {
        return None;
    }
    if text.starts_with("[Image #") && text.chars().count() < 12 {
        return None;
    }
    Some(text)
}

pub(super) fn is_tool_result(record: &Map<String, Value>) -> bool {
    if record.contains_key("toolUseResult") {
        return true;
    }
    let Some(content) = record
        .get("message")
        .and_then(Value::as_object)
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
    else {
        return false;
    };
    if content.is_empty() {
        return false;
    }
    content.iter().all(|block| {
        block
            .as_object()
            .and_then(|block| block.get("type"))
            .and_then(Value::as_str)
            == Some("tool_result")
    })
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS.contains(&name)
}

pub(super) fn tool_detail(name: &str, input: Option<&Value>) -> String {
    let Some(map) = input.and_then(Value::as_object) else {
        return String::new();
    };
    if name == "mcp_call" {
        return mcp_detail(map);
    }
    for key in TEXT_KEYS {
        if let Some(Value::String(value)) = map.get(*key) {
            if !value.trim().is_empty() {
                return one_line(value, 160);
            }
        }
    }
    for value in map.values() {
        if let Value::String(value) = value {
            if !value.trim().is_empty() {
                return one_line(value, 160);
            }
        }
    }
    String::new()
}

pub(super) fn edited_path(input: Option<&Value>, cwd: &str) -> String {
    file_path(input.and_then(Value::as_object), cwd, FILE_KEYS)
}

/// Todo objects always keep `id`, `subject`, `description`, and `status`.
/// An empty description is `Some("")` so the JSON key is preserved.
pub(super) fn parse_todo_value(value: &Value, stem: &str) -> Option<TodoItem> {
    let object = value.as_object()?;
    let subject = one_line(&python_str(object.get("subject")), 200);
    if subject.is_empty() {
        return None;
    }
    Some(TodoItem {
        id: Some(todo_id(object.get("id"), stem)),
        subject,
        description: Some(one_line(&python_str(object.get("description")), 500)),
        status: status_string(object.get("status")),
    })
}

fn extract_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for block in blocks {
                let Some(block) = block.as_object() else {
                    continue;
                };
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        parts.push(text);
                    }
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn clean_prompt(value: &str) -> String {
    let mut text = value.trim().to_string();
    for pattern in clean_res() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

fn mcp_detail(input: &Map<String, Value>) -> String {
    let mut parts = Vec::new();
    if let Some(tool_name) = input.get("toolName").and_then(Value::as_str) {
        let trimmed = tool_name.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    }
    if let Some(arguments) = input.get("arguments").and_then(Value::as_object) {
        for key in ["query", "path", "url", "command", "toolName"] {
            if let Some(Value::String(value)) = arguments.get(key) {
                if !value.trim().is_empty() {
                    parts.push(one_line(value, 100));
                    break;
                }
            }
        }
    }
    one_line(&parts.join(" "), 160)
}

/// `str(value)` for todo text fields. `None` becomes an empty string.
fn python_str(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(flag)) => {
            if *flag {
                "True".to_string()
            } else {
                "False".to_string()
            }
        }
        Some(Value::Number(number)) => number_string(number),
        Some(Value::Array(_)) | Some(Value::Object(_)) => String::new(),
    }
}

fn todo_id(value: Option<&Value>, stem: &str) -> String {
    match value {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Number(number)) if !number.as_f64().is_some_and(|value| value == 0.0) => {
            number_string(number)
        }
        _ => stem.to_string(),
    }
}

fn status_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Number(number)) if !number.as_f64().is_some_and(|value| value == 0.0) => {
            number_string(number)
        }
        _ => String::new(),
    }
}

fn number_string(number: &serde_json::Number) -> String {
    if let Some(integer) = number.as_i64() {
        integer.to_string()
    } else if let Some(unsigned) = number.as_u64() {
        unsigned.to_string()
    } else {
        number.to_string()
    }
}

pub(super) fn loose_model(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Number(number)) if !number.as_f64().is_some_and(|value| value == 0.0) => {
            number_string(number)
        }
        _ => String::new(),
    }
}
