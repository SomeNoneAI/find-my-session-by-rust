use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::sync::OnceLock;

use crate::harnesses::common::{choose_title, is_generic};
use crate::models::TodoItem;
use crate::util::{block_text, one_line, parse_timestamp};

pub(super) const MAX_PROMPT_CHARS: usize = 4_000;

fn exclude_block_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)<(task-notification|command-name|command-message|command-args|local-command-caveat|local-command-stdout|local-command-stderr|bash-input|bash-stdout|bash-stderr)(?:\s[^>]*)?>",
        )
        .unwrap()
    })
}

fn slash_command_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A/[A-Za-z0-9_:.-]+\z").unwrap())
}

fn interrupt_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\A\[Request interrupted by user[^\]]*\]\z").unwrap())
}

fn strip_tag(input: &str, tag: &str) -> String {
    let open_prefix = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut result = String::new();
    let mut rest = input;
    loop {
        let Some(start) = rest.find(&open_prefix) else {
            result.push_str(rest);
            break;
        };
        let after = &rest[start + open_prefix.len()..];
        let boundary_ok = after.starts_with('>') || after.starts_with(char::is_whitespace);
        if !boundary_ok {
            result.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
            continue;
        }
        let Some(gt) = after.find('>') else {
            result.push_str(rest);
            break;
        };
        let content_at = start + open_prefix.len() + gt + 1;
        let Some(rel) = rest[content_at..].find(&close) else {
            result.push_str(rest);
            break;
        };
        result.push_str(&rest[..start]);
        rest = &rest[content_at + rel + close.len()..];
    }
    result
}

fn clean_prompt(value: &str) -> String {
    let without_reminders = strip_tag(value, "system-reminder");
    strip_tag(&without_reminders, "user-prompt-submit-hook")
        .trim()
        .to_string()
}

pub(super) fn prompt_from_text(value: &str) -> String {
    if value.is_empty() || exclude_block_re().is_match(value) {
        return String::new();
    }
    let text = clean_prompt(value);
    if text.is_empty() {
        return String::new();
    }
    let lowered = text.to_lowercase();
    if lowered.starts_with("caveat:")
        || lowered.starts_with("this session is being continued from a previous conversation")
    {
        return String::new();
    }
    if slash_command_re().is_match(&text) || interrupt_re().is_match(&text) {
        return String::new();
    }
    text
}

pub(super) fn json_truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
    }
}

pub(super) fn content_text(content: Option<&Value>) -> (String, bool) {
    let Some(content) = content else {
        return (String::new(), false);
    };
    match content {
        Value::String(text) => (text.clone(), false),
        Value::Array(blocks) => {
            let mut parts = Vec::new();
            let mut has_tool_result = false;
            for block in blocks {
                let Value::Object(block) = block else {
                    continue;
                };
                match block.get("type").and_then(Value::as_str) {
                    Some("tool_result") => has_tool_result = true,
                    Some("text") => {
                        if let Some(text) = block.get("text").and_then(Value::as_str) {
                            if !text.trim().is_empty() {
                                parts.push(text.to_string());
                            }
                        }
                    }
                    _ => {}
                }
            }
            (parts.join("\n"), has_tool_result)
        }
        _ => (String::new(), false),
    }
}

pub(super) fn prompt_from_record(record: &Map<String, Value>) -> String {
    if record.get("type").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    if json_truthy(record.get("isMeta"))
        || json_truthy(record.get("isSidechain"))
        || json_truthy(record.get("isCompactSummary"))
    {
        return String::new();
    }
    if !matches!(record.get("toolUseResult"), None | Some(Value::Null)) {
        return String::new();
    }
    let Some(message) = record.get("message").and_then(Value::as_object) else {
        return String::new();
    };
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return String::new();
    }
    let (content, has_tool_result) = content_text(message.get("content"));
    if has_tool_result {
        return String::new();
    }
    prompt_from_text(&content)
}

pub(super) fn assistant_text(record: &Map<String, Value>) -> String {
    if record.get("type").and_then(Value::as_str) != Some("assistant")
        || json_truthy(record.get("isSidechain"))
    {
        return String::new();
    }
    let Some(message) = record.get("message").and_then(Value::as_object) else {
        return String::new();
    };
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return String::new();
    }
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => {
            let mut parts = Vec::new();
            for block in blocks {
                let Value::Object(block) = block else {
                    continue;
                };
                if block.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        parts.push(text.to_string());
                    }
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

pub(super) fn tool_use_blocks(record: &Map<String, Value>) -> Vec<(String, Value)> {
    if record.get("type").and_then(Value::as_str) != Some("assistant")
        || json_truthy(record.get("isSidechain"))
    {
        return Vec::new();
    }
    let Some(message) = record.get("message").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(Value::Array(blocks)) = message.get("content") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for block in blocks {
        let Value::Object(block) = block else {
            continue;
        };
        let kind = block.get("type").and_then(Value::as_str);
        if kind != Some("tool_use") && kind != Some("server_tool_use") {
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
        out.push((name.to_string(), input));
    }
    out
}

pub(super) fn tool_detail_keys() -> &'static HashMap<&'static str, &'static [&'static str]> {
    static KEYS: OnceLock<HashMap<&'static str, &'static [&'static str]>> = OnceLock::new();
    KEYS.get_or_init(|| {
        HashMap::from([
            ("Bash", &["command"][..]),
            ("Read", &["file_path", "path"][..]),
            ("Write", &["file_path", "path"][..]),
            ("Edit", &["file_path", "path"][..]),
            ("MultiEdit", &["file_path", "path"][..]),
            ("NotebookEdit", &["notebook_path", "path"][..]),
            ("Grep", &["pattern"][..]),
            ("Glob", &["pattern"][..]),
            ("Task", &["description"][..]),
            ("Agent", &["description"][..]),
            ("Skill", &["skill"][..]),
            ("WebFetch", &["url"][..]),
            ("WebSearch", &["query"][..]),
        ])
    })
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    matches!(name, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

pub(super) fn last_string(records: &[Map<String, Value>], key: &str) -> String {
    let mut found = String::new();
    for record in records {
        if let Some(Value::String(value)) = record.get(key) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                found = trimmed.to_string();
            }
        }
    }
    found
}

pub(super) fn meta_or(
    recent: &[Map<String, Value>],
    head: &[Map<String, Value>],
    key: &str,
) -> String {
    let from_recent = last_string(recent, key);
    if from_recent.is_empty() {
        last_string(head, key)
    } else {
        from_recent
    }
}

pub(super) fn latest_timestamp(records: &[Map<String, Value>]) -> Option<DateTime<Utc>> {
    let mut latest = None;
    for record in records {
        if let Some(ts) = record.get("timestamp").and_then(parse_timestamp) {
            if latest.is_none_or(|current| ts > current) {
                latest = Some(ts);
            }
        }
    }
    latest
}

fn ai_title(records: &[Map<String, Value>]) -> String {
    for record in records.iter().rev() {
        if record.get("type").and_then(Value::as_str) != Some("ai-title") {
            continue;
        }
        if let Some(Value::String(value)) = record.get("aiTitle") {
            if !value.trim().is_empty() {
                return one_line(value, 200);
            }
        }
    }
    String::new()
}

pub(super) fn last_prompt_marker(records: &[Map<String, Value>]) -> String {
    for record in records.iter().rev() {
        if record.get("type").and_then(Value::as_str) != Some("last-prompt") {
            continue;
        }
        if let Some(Value::String(value)) = record.get("lastPrompt") {
            if value.trim().is_empty() {
                continue;
            }
            let text = prompt_from_text(value);
            if !text.is_empty() {
                return block_text(&text, MAX_PROMPT_CHARS);
            }
        }
    }
    String::new()
}

pub(super) fn first_prompt_in(records: &[Map<String, Value>]) -> String {
    for record in records {
        let text = prompt_from_record(record);
        if !text.is_empty() {
            return block_text(&text, MAX_PROMPT_CHARS);
        }
    }
    String::new()
}

pub(super) fn last_prompt_in(records: &[Map<String, Value>]) -> String {
    for record in records.iter().rev() {
        let text = prompt_from_record(record);
        if !text.is_empty() {
            return block_text(&text, MAX_PROMPT_CHARS);
        }
    }
    String::new()
}

pub(super) fn model_from(records: &[Map<String, Value>]) -> String {
    let mut model = String::new();
    for record in records {
        if record.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(message) = record.get("message").and_then(Value::as_object) else {
            continue;
        };
        if let Some(Value::String(value)) = message.get("model") {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                model = trimmed.to_string();
            }
        }
    }
    model
}

pub(super) fn title_from(
    recent: &[Map<String, Value>],
    head: &[Map<String, Value>],
    first_prompt: &str,
    last_prompt: &str,
    session_id: &str,
) -> String {
    let mut title = ai_title(recent);
    if title.is_empty() {
        title = ai_title(head);
    }
    if title.is_empty() || is_generic(&title) {
        let chosen = choose_title(first_prompt, last_prompt);
        if chosen.is_empty() {
            session_id.to_string()
        } else {
            chosen
        }
    } else {
        title
    }
}

pub(super) fn assign_if_nonempty(slot: &mut String, value: Option<&Value>) {
    if let Some(Value::String(text)) = value {
        if !text.is_empty() {
            *slot = text.clone();
        }
    }
}

fn py_scalar_truthy(value: Option<&Value>) -> Option<String> {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Some(text.clone()),
        Some(Value::Bool(true)) => Some("True".to_string()),
        Some(Value::Number(number)) if number.as_f64().is_some_and(|n| n != 0.0) => {
            Some(number.to_string())
        }
        _ => None,
    }
}

pub(super) fn normalize_todos(value: &Value) -> Vec<TodoItem> {
    let list = match value {
        Value::Object(map) => match map.get("todos") {
            Some(inner) => inner,
            None => return Vec::new(),
        },
        other => other,
    };
    let Value::Array(items) = list else {
        return Vec::new();
    };
    let mut todos = Vec::new();
    for item in items {
        let Value::Object(obj) = item else {
            continue;
        };
        let raw = ["content", "subject", "activeForm"]
            .into_iter()
            .find_map(|key| py_scalar_truthy(obj.get(key)))
            .unwrap_or_default();
        let subject = one_line(&raw, 200);
        if subject.is_empty() {
            continue;
        }
        let mut status = py_scalar_truthy(obj.get("status")).unwrap_or_default();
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

pub(super) fn todo_from_tool_input(arguments: &Value) -> Vec<TodoItem> {
    let Some(map) = arguments.as_object() else {
        return Vec::new();
    };
    match map.get("todos") {
        Some(value) => normalize_todos(value),
        None => Vec::new(),
    }
}
