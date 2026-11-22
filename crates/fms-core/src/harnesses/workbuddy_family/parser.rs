//! JSONL record parsing for WorkBuddy transcripts and todo files.
//!
//! Human prompts are the inner text of `<user_query>`, with an older-build
//! fallback when `startsNewUserRequest` is set. Compaction, tool calls, edited
//! paths, and todo objects stay here so the loader can stream a line without
//! deciding what it means.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::{file_path, tool_detail};
use crate::models::TodoItem;
use crate::util::one_line;

const PROMPT_SKIP_PREFIXES: &[&str] = &[
    "<system-reminder",
    "<task-notification>",
    "<user-prompt-submit-hook>",
    "<local-command",
];

const TEXT_KEYS: &[&str] = &[
    "file_path",
    "filePath",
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
    "file_path",
    "filePath",
    "notebook_path",
    "path",
    "target_file",
];

const EDIT_TOOLS: &[&str] = &["edit", "write", "multiedit", "notebookedit", "apply_patch"];

fn user_query_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<user_query>(.*?)</user_query>").expect("workbuddy user_query")
    })
}

fn cb_summary_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<cb_summary>(.*?)</cb_summary>").expect("workbuddy summary"))
}

fn reminder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<system-reminder\b[^>]*>.*?</system-reminder>")
            .expect("workbuddy reminder")
    })
}

fn tag_res() -> &'static [Regex] {
    static RES: OnceLock<Vec<Regex>> = OnceLock::new();
    RES.get_or_init(|| {
        ["task-notification", "command-message", "command-name"]
            .into_iter()
            .map(|tag| {
                Regex::new(&format!(r"(?s)<{tag}>.*?</{tag}>")).expect("workbuddy tag cleaner")
            })
            .collect()
    })
    .as_slice()
}

fn slash_command_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/\S+$").expect("workbuddy slash command"))
}

fn provider_data(record: &Map<String, Value>) -> Option<&Map<String, Value>> {
    match record.get("providerData") {
        Some(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn provider_flag_true(record: &Map<String, Value>, key: &str) -> bool {
    matches!(
        provider_data(record).and_then(|provider| provider.get(key)),
        Some(Value::Bool(true))
    )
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

fn part_text(part: &Value) -> String {
    let Some(part) = part.as_object() else {
        return String::new();
    };
    let kind = part.get("type").and_then(Value::as_str).unwrap_or("");
    if kind != "input_text" && kind != "output_text" && kind != "text" {
        return String::new();
    }
    part.get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn content_text(record: &Map<String, Value>) -> String {
    let Some(Value::Array(parts)) = record.get("content") else {
        return String::new();
    };
    parts
        .iter()
        .map(part_text)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn is_compaction(record: &Map<String, Value>, text: &str) -> bool {
    let provider = provider_data(record);
    json_truthy(provider.and_then(|map| map.get("isSummary")))
        || json_truthy(provider.and_then(|map| map.get("isCompacted")))
        || json_truthy(provider.and_then(|map| map.get("compactType")))
        || text.contains("<cb_summary>")
}

pub(super) fn compaction_body(text: &str) -> String {
    match cb_summary_re().captures(text) {
        Some(caps) => caps
            .get(1)
            .map(|inner| inner.as_str().trim().to_string())
            .unwrap_or_default(),
        None => text.trim().to_string(),
    }
}

fn strip_reminders(value: &str) -> String {
    reminder_re().replace_all(value, "").trim().to_string()
}

fn clean_prompt(value: &str) -> String {
    let mut text = strip_reminders(value.trim());
    for pattern in tag_res() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

fn meaningful_prompt(value: &str) -> bool {
    let text = clean_prompt(value);
    if text.is_empty() {
        return false;
    }
    let folded = text.to_lowercase();
    if PROMPT_SKIP_PREFIXES
        .iter()
        .any(|prefix| folded.starts_with(prefix))
    {
        return false;
    }
    !slash_command_re().is_match(&text)
}

pub(super) fn prompt_from_record(record: &Map<String, Value>) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("message") {
        return None;
    }
    if record.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    if provider_flag_true(record, "isMeta") {
        return None;
    }
    let text = content_text(record);
    if text.is_empty() || is_compaction(record, &text) {
        return None;
    }
    let queries: Vec<String> = user_query_re()
        .captures_iter(&text)
        .filter_map(|caps| {
            let inner = caps.get(1)?.as_str().trim();
            if inner.is_empty() {
                None
            } else {
                Some(inner.to_string())
            }
        })
        .collect();
    if !queries.is_empty() {
        let cleaned = clean_prompt(&queries.join("\n"));
        if cleaned.is_empty() {
            return None;
        }
        return Some(cleaned);
    }
    if provider_flag_true(record, "startsNewUserRequest") {
        let candidate = strip_reminders(&text);
        if meaningful_prompt(&candidate) {
            let cleaned = clean_prompt(&candidate);
            if !cleaned.is_empty() {
                return Some(cleaned);
            }
        }
    }
    None
}

pub(super) fn initial_summary_prompt(records: &[Map<String, Value>]) -> String {
    for record in records {
        if record.get("type").and_then(Value::as_str) != Some("summary") {
            continue;
        }
        let source = provider_data(record)
            .and_then(|provider| provider.get("source"))
            .and_then(Value::as_str);
        if source != Some("initial-user-message") {
            continue;
        }
        if let Some(value) = record.get("summary").and_then(Value::as_str) {
            let text = clean_prompt(value);
            if !text.is_empty() {
                return text;
            }
        }
    }
    String::new()
}

pub(super) fn ai_title(records: &[Map<String, Value>]) -> String {
    for record in records {
        if record.get("type").and_then(Value::as_str) != Some("ai-title") {
            continue;
        }
        if let Some(value) = record.get("aiTitle").and_then(Value::as_str) {
            let trimmed = value.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

pub(super) fn assistant_text(record: &Map<String, Value>) -> String {
    if record.get("type").and_then(Value::as_str) != Some("message") {
        return String::new();
    }
    if record.get("role").and_then(Value::as_str) != Some("assistant") {
        return String::new();
    }
    content_text(record)
}

pub(super) fn arguments_map(record: &Map<String, Value>) -> Map<String, Value> {
    match record.get("arguments") {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::String(raw)) if !raw.trim().is_empty() => {
            crate::util::load_json_object(raw.as_bytes()).unwrap_or_default()
        }
        _ => Map::new(),
    }
}

pub(super) fn tool_name(record: &Map<String, Value>) -> String {
    match record.get("name") {
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => "tool".to_string(),
    }
}

pub(super) fn tool_detail_text(arguments: &Map<String, Value>) -> String {
    tool_detail(Some(arguments), TEXT_KEYS)
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    let folded = name.to_lowercase();
    EDIT_TOOLS.contains(&folded.as_str())
}

pub(super) fn edited_path(arguments: &Map<String, Value>, cwd: &str) -> String {
    file_path(Some(arguments), cwd, FILE_KEYS)
}

pub(super) fn request_model_id(record: &Map<String, Value>) -> String {
    let Some(value) = provider_data(record).and_then(|provider| provider.get("requestModelId"))
    else {
        return String::new();
    };
    match value {
        Value::String(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                trimmed.to_string()
            }
        }
        _ => String::new(),
    }
}

pub(super) fn record_cwd(record: &Map<String, Value>) -> String {
    match record.get("cwd") {
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                trimmed.to_string()
            }
        }
        _ => String::new(),
    }
}

pub(super) fn parse_todo(value: &Value) -> Option<TodoItem> {
    let obj = value.as_object()?;
    let raw =
        nonempty_string(obj.get("subject")).or_else(|| nonempty_string(obj.get("content")))?;
    let subject = one_line(raw, 200);
    if subject.is_empty() {
        return None;
    }
    let mut status = match obj.get("status") {
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    };
    if status == "done" {
        status = "completed".to_string();
    }
    Some(TodoItem {
        id: None,
        subject,
        description: None,
        status,
    })
}

fn nonempty_string(value: Option<&Value>) -> Option<&str> {
    match value {
        Some(Value::String(text)) if !text.is_empty() => Some(text.as_str()),
        _ => None,
    }
}
