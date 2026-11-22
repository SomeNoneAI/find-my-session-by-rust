//! Transcript record parsing for Antigravity brain JSONL files.
//!
//! Human prompts are `USER_INPUT` records whose source is empty or
//! `USER_EXPLICIT`. Planner text and tool calls come from `PLANNER_RESPONSE`.
//! Checkbox lines in the newest `CHECKPOINT` become todos.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::{file_path, is_generic, tool_detail};
use crate::models::TodoItem;
use crate::util::{one_line, parse_timestamp};

const EDIT_TOOLS: &[&str] = &[
    "write_to_file",
    "write_file",
    "replace_file_content",
    "edit_file",
];
const FILE_KEYS: &[&str] = &["TargetFile", "Path", "AbsolutePath", "file_path", "path"];
const DETAIL_KEYS: &[&str] = &[
    "toolSummary",
    "toolAction",
    "Description",
    "description",
    "CommandLine",
    "Command",
    "Query",
    "query",
    "SearchPath",
    "DirectoryPath",
    "Url",
    "Prompt",
    "name",
];
const INJECTED_TAGS: &[&str] = &["ADDITIONAL_METADATA", "USER_SETTINGS_CHANGE", "SKILL"];
const MAX_TODOS: usize = 400;

pub(super) struct PlannerCall {
    pub name: String,
    pub detail: String,
    pub edited_path: String,
}

pub(super) fn prompt_text(record: &Map<String, Value>) -> String {
    if record_type(record) != "USER_INPUT" {
        return String::new();
    }
    if !is_human_source(record.get("source")) {
        return String::new();
    }
    let Some(content) = record.get("content").and_then(Value::as_str) else {
        return String::new();
    };
    if content.trim().is_empty() {
        return String::new();
    }
    let extracted = user_request_re()
        .captures(content)
        .and_then(|caps| caps.get(1))
        .map(|group| group.as_str())
        .unwrap_or(content);
    clean_prompt(extracted)
}

pub(super) fn record_timestamp(
    record: &Map<String, Value>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    record.get("created_at").and_then(parse_timestamp)
}

pub(super) fn record_type(record: &Map<String, Value>) -> &str {
    record.get("type").and_then(Value::as_str).unwrap_or("")
}

pub(super) fn planner_text(record: &Map<String, Value>) -> String {
    match record.get("content").and_then(Value::as_str) {
        Some(text) if !text.trim().is_empty() => text.to_string(),
        _ => String::new(),
    }
}

pub(super) fn planner_calls(record: &Map<String, Value>, cwd: &str) -> Vec<PlannerCall> {
    let Some(Value::Array(calls)) = record.get("tool_calls") else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    for call in calls {
        let Value::Object(map) = call else {
            continue;
        };
        let name = tool_name(map);
        let args = match map.get("args") {
            Some(Value::Object(args)) => Some(args),
            _ => None,
        };
        let edited_path = if is_edit_tool(&name) {
            file_path(args, cwd, FILE_KEYS)
        } else {
            String::new()
        };
        parsed.push(PlannerCall {
            name,
            detail: tool_detail(args, DETAIL_KEYS),
            edited_path,
        });
    }
    parsed
}

pub(super) fn checkpoint_todos(content: &str) -> Vec<TodoItem> {
    let mut todos = Vec::new();
    for line in content.lines() {
        let Some(caps) = checkbox_re().captures(line) else {
            continue;
        };
        let subject = one_line(caps.get(2).map(|m| m.as_str()).unwrap_or(""), 200);
        if subject.is_empty() {
            continue;
        }
        let mark = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let status = if mark.eq_ignore_ascii_case("x") {
            "completed"
        } else {
            "pending"
        };
        todos.push(TodoItem {
            id: None,
            subject,
            description: None,
            status: status.to_string(),
        });
        if todos.len() >= MAX_TODOS {
            break;
        }
    }
    todos
}

pub(super) fn workspace_cwd(raw: &str) -> String {
    workspace_paths(raw).into_iter().next().unwrap_or_default()
}

pub(super) fn is_nested(nesting_depth: Option<i64>, parent: &str) -> bool {
    if nesting_depth.is_some_and(|depth| depth > 0) {
        return true;
    }
    !parent.trim().is_empty()
}

/// Title precedence: summary title, newest non-generic prompt, preview, then
/// the latest prompt text, then the session id.
pub(super) fn session_title(
    meta_title: &str,
    preview: &str,
    tail_prompts: &[String],
    head_prompts: &[String],
    last_prompt: &str,
    first_prompt: &str,
    raw_id: &str,
) -> String {
    if !meta_title.trim().is_empty() && !is_generic(meta_title) {
        return one_line(meta_title, 100);
    }
    for prompt in tail_prompts.iter().rev().chain(head_prompts.iter()) {
        if !prompt.is_empty() && !is_generic(prompt) {
            return one_line(prompt, 100);
        }
    }
    if !preview.trim().is_empty() {
        return one_line(preview, 100);
    }
    let fallback = if !last_prompt.is_empty() {
        last_prompt
    } else {
        first_prompt
    };
    let line = one_line(fallback, 100);
    if line.is_empty() {
        raw_id.to_string()
    } else {
        line
    }
}

/// A transcript label wins. Otherwise an empty `project_id` marks a migrated
/// IDE row. Each summary stores that label in `variants` as well.
pub(super) fn session_entrypoint(
    label: &str,
    project_id: Option<&str>,
    default_label: &str,
) -> String {
    if !label.is_empty() {
        return label.to_string();
    }
    if project_id.is_some_and(|project| project.trim().is_empty()) {
        return "ide".to_string();
    }
    default_label.to_string()
}

fn is_human_source(source: Option<&Value>) -> bool {
    !matches!(
        source,
        Some(Value::String(value)) if !value.is_empty() && value != "USER_EXPLICIT"
    )
}

fn clean_prompt(value: &str) -> String {
    let mut text = value.to_string();
    for pattern in injected_patterns() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

fn tool_name(call: &Map<String, Value>) -> String {
    match call.get("name").and_then(Value::as_str) {
        Some(name) if !name.is_empty() => name.to_string(),
        _ => "tool".to_string(),
    }
}

fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS
        .iter()
        .any(|tool| tool.eq_ignore_ascii_case(name))
}

fn workspace_paths(raw: &str) -> Vec<String> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else {
            continue;
        };
        if let Some(path) = workspace_item(text) {
            paths.push(path);
        }
    }
    paths
}

fn workspace_item(item: &str) -> Option<String> {
    if item.trim().is_empty() {
        return None;
    }
    if let Some(rest) = file_url_rest(item) {
        let path = if rest.starts_with('/') {
            rest
        } else {
            match rest.find('/') {
                Some(index) => &rest[index..],
                None => "",
            }
        };
        let path = strip_query_fragment(path);
        let decoded = percent_decode(path);
        let normalized = strip_windows_drive_prefix(&decoded);
        if normalized.is_empty() {
            None
        } else {
            Some(normalized.to_string())
        }
    } else {
        Some(item.to_string())
    }
}

fn file_url_rest(item: &str) -> Option<&str> {
    let index = item.find("://")?;
    if !item[..index].eq_ignore_ascii_case("file") {
        return None;
    }
    Some(&item[index + 3..])
}

fn strip_query_fragment(path: &str) -> &str {
    let end = path.find(['?', '#']).unwrap_or(path.len());
    &path[..end]
}

fn strip_windows_drive_prefix(path: &str) -> &str {
    let bytes = path.as_bytes();
    if bytes.len() >= 4
        && bytes[0] == b'/'
        && bytes[1].is_ascii_alphabetic()
        && bytes[2] == b':'
        && bytes[3] == b'/'
    {
        &path[1..]
    } else {
        path
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let Ok(value) = u8::from_str_radix(
                std::str::from_utf8(&bytes[index + 1..index + 3]).unwrap_or(""),
                16,
            ) {
                decoded.push(value);
                index += 3;
                continue;
            }
        }
        decoded.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn user_request_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<USER_REQUEST>(.*?)</USER_REQUEST>").unwrap())
}

fn checkbox_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*[-*+]\s*\[([ xX])\]\s*(.+?)\s*$").unwrap())
}

fn injected_patterns() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        INJECTED_TAGS
            .iter()
            .map(|tag| Regex::new(&format!(r"(?is)<{tag}>.*?</{tag}>")).unwrap())
            .collect()
    })
}
