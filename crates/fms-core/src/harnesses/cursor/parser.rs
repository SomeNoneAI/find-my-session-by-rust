//! Cursor transcript records, prompts, and tool metadata.
//!
//! A human prompt is only the text inside `<user_query>`. Injected tags and
//! `<summary_request>` blocks are not prompts. The `regex` crate has no
//! backreferences, so `<think>` and `<thinking>` are stripped by two patterns.

use chrono::{DateTime, FixedOffset, NaiveDate, TimeZone, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::path::Path;
use std::sync::OnceLock;

use crate::models::TodoItem;
use crate::util::{iter_file_records, one_line, parse_timestamp_str};

pub(super) const FILE_KEYS: &[&str] = &[
    "file_path",
    "filePath",
    "path",
    "target_file",
    "absolute_path",
    "notebook_path",
    "file",
];

const EDIT_TOOLS: &[&str] = &[
    "edit",
    "edit_file",
    "editfile",
    "write",
    "write_file",
    "writefile",
    "create",
    "create_file",
    "createfile",
    "delete",
    "delete_file",
    "deletefile",
    "multiedit",
    "notebookedit",
    "apply_patch",
    "applypatch",
    "replace_in_file",
];

const TODO_TOOLS: &[&str] = &[
    "todo_write",
    "todowrite",
    "update_todos",
    "update_todo_list",
    "write_todos",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug)]
pub(super) enum Event {
    Message {
        role: Role,
        text: String,
        tools: Vec<(String, Value)>,
    },
    TurnEnded {
        status: String,
        error: String,
    },
    Metadata {
        overview: String,
    },
}

fn user_query_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<user_query>(.*?)</user_query>").unwrap())
}

fn timestamp_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<timestamp>(.*?)</timestamp>").unwrap())
}

fn summary_request_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)<summary_request>").unwrap())
}

fn think_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<think>.*?</think>").unwrap())
}

fn thinking_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?is)<thinking>.*?</thinking>").unwrap())
}

fn cursor_ts_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)^(?:[A-Za-z]+,\s*)?(?P<month>[A-Za-z]+)\s+(?P<day>\d{1,2}),\s*(?P<year>\d{4}),\s*(?P<hour>\d{1,2}):(?P<minute>\d{2})\s*(?P<ampm>[AP]M)(?:\s*\((?:UTC|GMT)(?P<sign>[+-])(?P<offhour>\d{1,2})(?::(?P<offmin>\d{2}))?\))?$",
        )
        .unwrap()
    })
}

fn whitespace_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

fn non_letter_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[\d\W_]+$").unwrap())
}

pub(super) fn is_json_transcript(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("json")
}

pub(super) fn iter_events(path: &Path) -> Box<dyn Iterator<Item = Event>> {
    if is_json_transcript(path) {
        return Box::new(read_json_events(path).into_iter());
    }
    Box::new(iter_file_records(path).filter_map(|record| event_from_record(&record)))
}

pub(super) fn event_from_record(record: &Map<String, Value>) -> Option<Event> {
    match record.get("type").and_then(Value::as_str) {
        Some("turn_ended") => {
            return Some(Event::TurnEnded {
                status: record
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                error: record
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
            });
        }
        Some("metadata") => {
            let overview = record
                .get("metadata")
                .and_then(Value::as_object)
                .and_then(|meta| meta.get("overview"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return Some(Event::Metadata { overview });
        }
        _ => {}
    }
    let role = match record.get("role").and_then(Value::as_str) {
        Some("user") => Role::User,
        Some("assistant") => Role::Assistant,
        _ => return None,
    };
    let message = record.get("message")?.as_object()?;
    let content = message.get("content").unwrap_or(&Value::Null);
    Some(Event::Message {
        role,
        text: content_text(content),
        tools: tool_blocks(content),
    })
}

pub(super) fn read_json_events(path: &Path) -> Vec<Event> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let mut events = Vec::new();
    if let Some(Value::Array(messages)) = data.get("messages") {
        for message in messages {
            let Some(message) = message.as_object() else {
                continue;
            };
            let Some(role) = json_role(message.get("role")) else {
                continue;
            };
            events.push(Event::Message {
                role,
                text: message
                    .get("text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                tools: json_tool_calls(message.get("toolCalls")),
            });
        }
    }
    if let Some(turn) = data.get("turnEnded").and_then(Value::as_object) {
        events.push(Event::TurnEnded {
            status: json_status(turn.get("status")),
            error: turn
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        });
    }
    events
}

fn json_role(value: Option<&Value>) -> Option<Role> {
    match value.and_then(Value::as_str) {
        Some("user") => Some(Role::User),
        Some("assistant") => Some(Role::Assistant),
        _ => None,
    }
}

fn json_tool_calls(value: Option<&Value>) -> Vec<(String, Value)> {
    let Some(Value::Array(calls)) = value else {
        return Vec::new();
    };
    let mut tools = Vec::new();
    for call in calls {
        let Some(call) = call.as_object() else {
            continue;
        };
        let Some(name) = call.get("toolName").and_then(Value::as_str) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let args = call.get("args").cloned().unwrap_or(Value::Null);
        tools.push((name.to_string(), args));
    }
    tools
}

fn json_status(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Number(number)) => {
            if number.as_i64() == Some(0) || number.as_f64() == Some(0.0) {
                String::new()
            } else if let Some(integer) = number.as_i64() {
                integer.to_string()
            } else {
                number.to_string()
            }
        }
        Some(other) => other.to_string(),
    }
}

fn content_text(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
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
                if !text.trim().is_empty() {
                    parts.push(text.to_string());
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

fn tool_blocks(content: &Value) -> Vec<(String, Value)> {
    let Value::Array(blocks) = content else {
        return Vec::new();
    };
    let mut tools = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        if block.get("type").and_then(Value::as_str) != Some("tool_use") {
            continue;
        }
        let Some(name) = block.get("name").and_then(Value::as_str) else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() {
            continue;
        }
        let input = block.get("input").cloned().unwrap_or(Value::Null);
        tools.push((name.to_string(), input));
    }
    tools
}

pub(super) fn extract_user_query(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    let mut blocks = Vec::new();
    for caps in user_query_re().captures_iter(text) {
        let Some(candidate) = caps.get(1).map(|item| item.as_str().trim()) else {
            continue;
        };
        if candidate.is_empty() || summary_request_re().is_match(candidate) {
            continue;
        }
        blocks.push(candidate.to_string());
    }
    blocks.join("\n\n").trim().to_string()
}

pub(super) fn extract_timestamp(text: &str) -> Option<DateTime<Utc>> {
    let caps = timestamp_re().captures(text)?;
    parse_cursor_timestamp(caps.get(1).map(|item| item.as_str()).unwrap_or(""))
}

pub(super) fn parse_cursor_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(parsed) = parse_timestamp_str(text) {
        return Some(parsed);
    }
    let caps = cursor_ts_re().captures(text)?;
    let month = month_number(caps.name("month")?.as_str())?;
    let day: u32 = caps.name("day")?.as_str().parse().ok()?;
    let year: i32 = caps.name("year")?.as_str().parse().ok()?;
    let mut hour: u32 = caps.name("hour")?.as_str().parse().ok()?;
    let minute: u32 = caps.name("minute")?.as_str().parse().ok()?;
    match caps.name("ampm")?.as_str().to_ascii_uppercase().as_str() {
        "PM" if hour != 12 => hour += 12,
        "AM" if hour == 12 => hour = 0,
        _ => {}
    }
    let naive = NaiveDate::from_ymd_opt(year, month, day)?.and_hms_opt(hour, minute, 0)?;
    let Some(sign) = caps.name("sign") else {
        return Some(naive.and_utc());
    };
    let off_hour: i32 = caps
        .name("offhour")
        .and_then(|item| item.as_str().parse().ok())
        .unwrap_or(0);
    let off_min: i32 = caps
        .name("offmin")
        .and_then(|item| item.as_str().parse().ok())
        .unwrap_or(0);
    let mut seconds = off_hour * 3600 + off_min * 60;
    if sign.as_str() == "-" {
        seconds = -seconds;
    }
    let Some(offset) = FixedOffset::east_opt(seconds) else {
        return Some(naive.and_utc());
    };
    offset
        .from_local_datetime(&naive)
        .single()
        .map(|local| local.with_timezone(&Utc))
}

fn month_number(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "jan" => Some(1),
        "feb" => Some(2),
        "mar" => Some(3),
        "apr" => Some(4),
        "may" => Some(5),
        "jun" => Some(6),
        "jul" => Some(7),
        "aug" => Some(8),
        "sep" => Some(9),
        "oct" => Some(10),
        "nov" => Some(11),
        "dec" => Some(12),
        _ => None,
    }
}

pub(super) fn strip_think(text: &str) -> String {
    let without_think = think_re().replace_all(text, "");
    thinking_re().replace_all(&without_think, "").into_owned()
}

pub(super) fn is_generic_prompt(value: &str) -> bool {
    let compact = whitespace_re()
        .replace_all(value, " ")
        .trim()
        .to_lowercase();
    if compact.is_empty() || compact.chars().count() <= 1 {
        return true;
    }
    if non_letter_re().is_match(&compact) {
        return true;
    }
    matches!(
        compact.as_str(),
        "continue"
            | "go on"
            | "keep going"
            | "next"
            | "ok"
            | "okay"
            | "继续"
            | "接着"
            | "继续吧"
            | "好的"
            | "好"
            | "下一步"
            | "?"
            | "？"
    )
}

pub(super) fn is_generic_title(value: &str) -> bool {
    matches!(
        value.trim().to_lowercase().as_str(),
        "general chat"
            | "general chat conversation"
            | "new chat"
            | "new agent"
            | "agent"
            | "chat"
            | "untitled"
            | "untitled chat"
    )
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

pub(super) fn tool_detail(name: &str, input: &Value) -> String {
    let Some(args) = input.as_object() else {
        return String::new();
    };
    for key in detail_keys(&name.to_lowercase()) {
        if let Some(Value::String(value)) = args.get(*key) {
            if !value.trim().is_empty() {
                return one_line(value, 160);
            }
        }
    }
    for value in args.values() {
        if let Value::String(value) = value {
            if !value.trim().is_empty() {
                return one_line(value, 160);
            }
        }
    }
    String::new()
}

fn detail_keys(name: &str) -> &'static [&'static str] {
    match name {
        "shell" | "run_terminal_cmd" | "run_terminal_command" => &["command", "cmd"],
        "read_file" | "read" => &["file_path", "path"],
        "grep" | "glob_file_search" => &["pattern", "query"],
        "file_search" | "semantic_search" | "web_search" => &["query", "pattern"],
        "list_dir" => &["path", "relative_path"],
        _ => &[],
    }
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    let lowered = name.to_lowercase();
    if EDIT_TOOLS.contains(&lowered.as_str()) {
        return true;
    }
    ["edit", "write", "create", "delete"]
        .iter()
        .any(|token| lowered.contains(token))
}

pub(super) fn is_todo_tool(name: &str) -> bool {
    TODO_TOOLS.contains(&name.to_lowercase().as_str())
}

pub(super) fn normalize_todos(value: &Value) -> Vec<TodoItem> {
    let list = match value {
        Value::Object(map) => map.get("todos"),
        other => Some(other),
    };
    let Some(Value::Array(items)) = list else {
        return Vec::new();
    };
    let mut todos = Vec::new();
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        let subject = one_line(&first_todo_text(item), 200);
        if subject.is_empty() {
            continue;
        }
        todos.push(TodoItem {
            id: None,
            subject,
            description: None,
            status: todo_status(item),
        });
    }
    todos
}

fn first_todo_text(item: &Map<String, Value>) -> String {
    for key in ["content", "subject", "title"] {
        if let Some(Value::String(text)) = item.get(key) {
            if !text.is_empty() {
                return text.clone();
            }
        }
    }
    String::new()
}

fn todo_status(item: &Map<String, Value>) -> String {
    match item.get("status").and_then(Value::as_str) {
        Some("done") => "completed".to_string(),
        Some(status) => status.to_string(),
        None => String::new(),
    }
}
