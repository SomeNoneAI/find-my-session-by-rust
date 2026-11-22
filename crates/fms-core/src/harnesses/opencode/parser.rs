//! Message and part JSON: human prompts, compaction, tools, edits, and todos.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::{file_path, tool_detail};
use crate::models::TodoItem;
use crate::util::one_line;

const SKIP_PREFIXES: [&str; 4] = [
    "<system-reminder>",
    "<task-notification>",
    "<user-prompt-submit-hook>",
    "<local-command",
];

const SYNTHETIC_MARKERS: [&str; 2] = [
    "the todowrite tool hasn't been used recently",
    "this session is being continued from a previous conversation",
];

const WRAPPED_TAGS: [&str; 5] = [
    "system-reminder",
    "task-notification",
    "command-message",
    "command-name",
    "user-prompt-submit-hook",
];

const EDIT_TOOLS: [&str; 6] = [
    "edit",
    "write",
    "multiedit",
    "patch",
    "apply_patch",
    "notebookedit",
];

const TEXT_KEYS: &[&str] = &[
    "filePath",
    "file_path",
    "path",
    "command",
    "description",
    "pattern",
    "prompt",
    "skill",
    "url",
    "query",
];

const FILE_KEYS: &[&str] = &[
    "filePath",
    "file_path",
    "path",
    "target_file",
    "absolute_path",
    "notebook_path",
];

pub(super) fn clean_prompt(value: &str) -> String {
    strip_wrapped_tags(value.trim()).trim().to_string()
}

pub(super) fn is_human_message(message: &Map<String, Value>, text: &str) -> bool {
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    if message.get("synthetic") == Some(&Value::Bool(true)) {
        return false;
    }
    let cleaned = clean_prompt(text);
    if !meaningful_prompt(&cleaned) {
        return false;
    }
    let lowered = cleaned.to_lowercase();
    !SYNTHETIC_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

pub(super) fn text_part(part: &Map<String, Value>) -> String {
    if part.get("type").and_then(Value::as_str) != Some("text") {
        return String::new();
    }
    if part.get("synthetic") == Some(&Value::Bool(true)) {
        return String::new();
    }
    part.get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn message_text(parts: &[Map<String, Value>]) -> String {
    parts
        .iter()
        .map(text_part)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn is_compaction_message(message: &Map<String, Value>) -> bool {
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return false;
    }
    if message.get("summary") == Some(&Value::Bool(true)) {
        return true;
    }
    message.get("agent").and_then(Value::as_str) == Some("compaction")
        || message.get("mode").and_then(Value::as_str) == Some("compaction")
}

pub(super) fn error_text(message: &Map<String, Value>) -> String {
    let Some(error) = message.get("error").and_then(Value::as_object) else {
        return String::new();
    };
    let nested = error
        .get("data")
        .and_then(Value::as_object)
        .and_then(|data| data.get("message"));
    for candidate in [nested, error.get("message"), error.get("name")] {
        if let Some(text) = candidate.and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return one_line(text, 300);
            }
        }
    }
    String::new()
}

pub(super) fn tool_name(part: &Map<String, Value>) -> String {
    match part.get("tool") {
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => "tool".to_string(),
    }
}

pub(super) fn tool_input(part: &Map<String, Value>) -> Option<&Map<String, Value>> {
    part.get("state")?.as_object()?.get("input")?.as_object()
}

pub(super) fn tool_detail_text(input: Option<&Map<String, Value>>) -> String {
    tool_detail(input, TEXT_KEYS)
}

pub(super) fn edited_path(input: Option<&Map<String, Value>>, cwd: &str) -> String {
    file_path(input, cwd, FILE_KEYS)
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    let lowered = name.to_lowercase();
    EDIT_TOOLS.iter().any(|tool| *tool == lowered)
}

pub(super) fn patch_files(part: &Map<String, Value>) -> Vec<String> {
    let Some(Value::Array(files)) = part.get("files") else {
        return Vec::new();
    };
    files
        .iter()
        .filter_map(|file| {
            let Value::String(path) = file else {
                return None;
            };
            let trimmed = path.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        })
        .collect()
}

pub(super) fn todo_item(content: &str, status: &str) -> Option<TodoItem> {
    let subject = one_line(content, 200);
    if subject.is_empty() {
        return None;
    }
    let status = if status == "done" {
        "completed".to_string()
    } else {
        status.to_string()
    };
    Some(TodoItem {
        id: None,
        subject,
        description: None,
        status,
    })
}

fn meaningful_prompt(value: &str) -> bool {
    let text = clean_prompt(value);
    if text.is_empty() {
        return false;
    }
    let lowered = text.to_lowercase();
    if SKIP_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
    {
        return false;
    }
    if slash_command().is_match(&text) {
        return false;
    }
    if text.starts_with("[Image #") && text.chars().count() < 12 {
        return false;
    }
    true
}

fn slash_command() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/\S+$").expect("slash command pattern"))
}

fn strip_wrapped_tags(text: &str) -> String {
    let mut cleaned = text.to_string();
    for tag in WRAPPED_TAGS {
        cleaned = strip_one_tag(&cleaned, tag);
    }
    cleaned
}

/// Remove the first matching `<tag>...</tag>` pair, repeatedly.
/// A tag without its closer is left untouched, matching the Python regex.
fn strip_one_tag(text: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        let after_open = &rest[start + open.len()..];
        let Some(end) = after_open.find(&close) else {
            break;
        };
        result.push_str(&rest[..start]);
        rest = &after_open[end + close.len()..];
    }
    result.push_str(rest);
    result
}
