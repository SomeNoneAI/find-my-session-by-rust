//! Prompt cleaning, transcript and database message parsing, tool paths, and todos.
//!
//! Human prompts drop injected wrappers. `canonicalTextRange` selects the human
//! substring on transcript rows. `done` todos become `completed`. Thinking
//! blocks, tool results, and custom records are ignored.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::{file_path, is_generic, tool_detail};
use crate::models::TodoItem;
use crate::util::{block_text, load_json_object, one_line, parse_timestamp};

pub(super) const MAX_PROMPT_CHARS: usize = 4_000;
pub(super) const MAX_SUMMARY_CHARS: usize = 20_000;
pub(super) const MAX_ASSISTANT_CHARS: usize = 5_000;
pub(super) const PROMPT_HEAD_LIMIT: usize = 200;
pub(super) const MAX_TODOS: usize = 400;
pub(super) const HEAD_BYTES: usize = 2_000_000;
pub(super) const TAIL_BYTES: u64 = 512_000;
pub(super) const COMPACTION_HEAD_RECORDS: usize = 50;
pub(super) const MAX_EXCHANGES: usize = 50;
pub(super) const MAX_TOOLS_PER_EXCHANGE: usize = 8;
pub(super) const MAX_ASSISTANT_TEXTS: usize = 3;
pub(super) const MAX_RECENT_TOOLS: usize = 20;
pub(super) const MAX_EDITED_FILES: usize = 30;

const PROMPT_SKIP_PREFIXES: &[&str] = &[
    "<system-reminder",
    "<task-notification",
    "<user-prompt-submit-hook",
    "<local-command",
    "<questionnaire-response",
];

const SYNTHETIC_MARKERS: &[&str] = &[
    "the todowrite tool hasn't been used recently",
    "this session is being continued from a previous conversation",
];

const PAIRED_TAGS: &[&str] = &[
    "task-notification",
    "command-message",
    "command-name",
    "user-prompt-submit-hook",
];

const TEXT_KEYS: &[&str] = &[
    "file_path",
    "path",
    "command",
    "description",
    "pattern",
    "query",
    "name",
    "task_id",
    "prompt",
    "url",
];

const FILE_KEYS: &[&str] = &[
    "file_path",
    "notebook_path",
    "path",
    "target_file",
    "absolute_path",
];

pub(super) struct ParsedTool {
    pub name: String,
    pub detail: String,
    pub arguments: Map<String, Value>,
}

pub(super) enum DbAction {
    User(String),
    Assistant {
        text: Option<String>,
        tools: Vec<ParsedTool>,
    },
    Todos(Vec<TodoItem>),
    Ignore,
}

pub(super) struct JsonlAssistant {
    pub model: Option<String>,
    pub texts: Vec<String>,
    pub tools: Vec<ParsedTool>,
}

fn reminder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<system-reminder\b[^>]*>.*?</system-reminder>").unwrap())
}

fn slash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/\S+$").unwrap())
}

pub(super) fn clean_prompt(value: &str) -> String {
    let mut text = reminder_re().replace_all(value.trim(), "").into_owned();
    for tag in PAIRED_TAGS {
        text = strip_paired_tag(&text, tag);
    }
    text.trim().to_string()
}

pub(super) fn meaningful_prompt(value: &str) -> bool {
    let text = clean_prompt(value);
    if text.is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    if PROMPT_SKIP_PREFIXES
        .iter()
        .any(|prefix| lower.starts_with(prefix))
    {
        return false;
    }
    if slash_re().is_match(&text) {
        return false;
    }
    !SYNTHETIC_MARKERS
        .iter()
        .any(|marker| lower.contains(marker))
}

pub(super) fn choose_title(
    stored: &str,
    candidates: &[String],
    first_prompt: &str,
    last_prompt: &str,
    display_id: &str,
) -> String {
    let mut title = stored.trim().to_string();
    if title.is_empty() || is_generic(&title) {
        if let Some(chosen) = candidates
            .iter()
            .find(|prompt| !prompt.is_empty() && !is_generic(prompt))
        {
            title = one_line(chosen, 100);
        }
    }
    if title.is_empty() {
        let fallback = if !last_prompt.is_empty() {
            last_prompt
        } else {
            first_prompt
        };
        title = one_line(fallback, 100);
    }
    if title.is_empty() {
        title = display_id.to_string();
    }
    title
}

pub(super) fn db_prompt_text(message: &Map<String, Value>, source: Option<&str>) -> Option<String> {
    if !is_human_message(message, source) {
        return None;
    }
    let text = clean_prompt(
        message
            .get("msg_content")
            .and_then(Value::as_str)
            .unwrap_or(""),
    );
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

pub(super) fn db_action(
    message: &Map<String, Value>,
    column_role: Option<&str>,
    source: Option<&str>,
) -> DbAction {
    let message_role = non_empty_role(message.get("role"));
    let column_role = column_role.filter(|role| !role.is_empty());
    match message_role.or(column_role) {
        Some("user") => db_prompt_text(message, source)
            .map(DbAction::User)
            .unwrap_or(DbAction::Ignore),
        Some("assistant") => assistant_action(message),
        None => todo_event(message)
            .map(DbAction::Todos)
            .unwrap_or(DbAction::Ignore),
        Some(_) => DbAction::Ignore,
    }
}

pub(super) fn jsonl_prompt(message: &Map<String, Value>) -> Option<String> {
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return None;
    }
    let mut text = jsonl_content_text(message);
    if text.trim().is_empty() {
        return None;
    }
    if let Some(slice) = canonical_slice(&text, message.get("canonicalTextRange")) {
        text = slice;
    }
    if !meaningful_prompt(&text) {
        return None;
    }
    let cleaned = clean_prompt(&text);
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

pub(super) fn jsonl_timestamp(message: &Map<String, Value>) -> Option<DateTime<Utc>> {
    message.get("timestamp").and_then(parse_timestamp)
}

pub(super) fn jsonl_prompts(
    records: &[Map<String, Value>],
) -> Vec<(String, Option<DateTime<Utc>>)> {
    let mut prompts = Vec::new();
    for record in records {
        let Some(message) = record_message(record) else {
            continue;
        };
        let Some(text) = jsonl_prompt(message) else {
            continue;
        };
        prompts.push((text, jsonl_timestamp(message)));
    }
    prompts
}

pub(super) fn jsonl_model(records: &[Map<String, Value>]) -> String {
    for record in records {
        let Some(message) = record_message(record) else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if let Some(model) = non_empty_text(message.get("model")) {
            return model;
        }
    }
    String::new()
}

pub(super) fn jsonl_started(records: &[Map<String, Value>]) -> Option<DateTime<Utc>> {
    for record in records {
        let Some(message) = record_message(record) else {
            continue;
        };
        if let Some(stamp) = jsonl_timestamp(message) {
            return Some(stamp);
        }
    }
    None
}

pub(super) fn jsonl_updated(records: &[Map<String, Value>]) -> Option<DateTime<Utc>> {
    for record in records.iter().rev() {
        let Some(message) = record_message(record) else {
            continue;
        };
        if let Some(stamp) = jsonl_timestamp(message) {
            return Some(stamp);
        }
    }
    None
}

pub(super) fn jsonl_assistant(message: &Map<String, Value>) -> Option<JsonlAssistant> {
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let model = non_empty_text(message.get("model"));
    let Some(Value::Array(blocks)) = message.get("content") else {
        return Some(JsonlAssistant {
            model,
            texts: Vec::new(),
            tools: Vec::new(),
        });
    };
    let mut texts = Vec::new();
    let mut tools = Vec::new();
    for block in blocks {
        let Some(block) = block.as_object() else {
            continue;
        };
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(text) = block.get("text").and_then(Value::as_str) {
                    if !text.trim().is_empty() {
                        texts.push(text.to_string());
                    }
                }
            }
            Some("toolCall") => tools.push(parsed_tool(
                block.get("name"),
                tool_arguments(block.get("arguments")),
            )),
            _ => {}
        }
    }
    Some(JsonlAssistant {
        model,
        texts,
        tools,
    })
}

pub(super) fn compaction_text(message: &Map<String, Value>) -> Option<String> {
    if message.get("role").and_then(Value::as_str) != Some("compactionSummary") {
        return None;
    }
    let text = message.get("summary").and_then(Value::as_str)?;
    if text.trim().is_empty() {
        None
    } else {
        Some(block_text(text, MAX_SUMMARY_CHARS))
    }
}

pub(super) fn compaction_from_head(path: &std::path::Path) -> String {
    let mut summary = String::new();
    for record in crate::util::iter_head_records(path, HEAD_BYTES, COMPACTION_HEAD_RECORDS) {
        let Some(message) = record_message(&record) else {
            continue;
        };
        if let Some(text) = compaction_text(message) {
            summary = text;
        }
    }
    summary
}

pub(super) fn record_message(record: &Map<String, Value>) -> Option<&Map<String, Value>> {
    record.get("message").and_then(Value::as_object)
}

pub(super) fn model_from_extra(raw: &str) -> String {
    let Some(extra) = load_json_object(raw.as_bytes()) else {
        return String::new();
    };
    for key in ["effectiveModel", "effectiveModelVariant"] {
        if let Some(model) = non_empty_text(extra.get(key)) {
            return model;
        }
    }
    String::new()
}

pub(super) fn edited_path(name: &str, arguments: &Map<String, Value>, cwd: &str) -> Option<String> {
    if !is_edit_tool(name) {
        return None;
    }
    let path = file_path(Some(arguments), cwd, FILE_KEYS);
    if path.is_empty() {
        None
    } else {
        Some(path)
    }
}

pub(super) fn todowrite_todos(name: &str, arguments: &Map<String, Value>) -> Option<Vec<TodoItem>> {
    if !name.eq_ignore_ascii_case("todowrite") {
        return None;
    }
    normalize_todos(arguments.get("todos"))
}

fn assistant_action(message: &Map<String, Value>) -> DbAction {
    if !assistant_type_ok(message.get("msg_type")) {
        return DbAction::Ignore;
    }
    let text = message
        .get("msg_content")
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(ToString::to_string);
    let tools = match message.get("tool_calls") {
        Some(Value::Array(calls)) => calls
            .iter()
            .filter_map(Value::as_object)
            .map(|call| {
                parsed_tool(
                    call.get("tool_name"),
                    tool_arguments(call.get("tool_call_args")),
                )
            })
            .collect(),
        _ => Vec::new(),
    };
    if text.is_none() && tools.is_empty() {
        DbAction::Ignore
    } else {
        DbAction::Assistant { text, tools }
    }
}

fn is_human_message(message: &Map<String, Value>, source: Option<&str>) -> bool {
    if message.get("role").and_then(Value::as_str) != Some("user") {
        return false;
    }
    if user_type_rejected(message.get("msg_type")) {
        return false;
    }
    let effective = match source {
        Some(value) => Some(value),
        None => message.get("source").and_then(Value::as_str),
    };
    if !is_human_source(effective) {
        return false;
    }
    let Some(text) = message.get("msg_content").and_then(Value::as_str) else {
        return false;
    };
    meaningful_prompt(text)
}

fn is_human_source(value: Option<&str>) -> bool {
    match value.map(str::trim).filter(|text| !text.is_empty()) {
        None => true,
        Some(text) => matches!(text.to_lowercase().as_str(), "api" | "code_review"),
    }
}

fn user_type_rejected(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(value) => json_i64(value) != Some(1),
    }
}

fn assistant_type_ok(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(value) => matches!(json_i64(value), Some(1) | Some(2)),
    }
}

fn todo_event(message: &Map<String, Value>) -> Option<Vec<TodoItem>> {
    if json_i64(message.get("msg_type")?) != Some(3) {
        return None;
    }
    let raw = message.get("msg_content").and_then(Value::as_str)?;
    let event = load_json_object(raw.as_bytes())?;
    if event.get("eventType").and_then(Value::as_str) != Some("todo_updated") {
        return None;
    }
    normalize_todos(event.get("todos"))
}

fn normalize_todos(value: Option<&Value>) -> Option<Vec<TodoItem>> {
    let items = value?.as_array()?;
    let start = items.len().saturating_sub(MAX_TODOS);
    let mut todos = Vec::new();
    for item in &items[start..] {
        let Some(item) = item.as_object() else {
            continue;
        };
        let subject = one_line(&todo_subject(item), 200);
        if subject.is_empty() {
            continue;
        }
        let mut status = todo_status(item.get("status"));
        if status == "done" {
            status = "completed".to_string();
        }
        todos.push(TodoItem {
            id: None,
            description: None,
            subject,
            status,
        });
    }
    Some(todos)
}

fn todo_subject(item: &Map<String, Value>) -> String {
    match item.get("content") {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(Value::String(_)) | None | Some(Value::Null) => item
            .get("subject")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        Some(other) => other.to_string(),
    }
}

fn todo_status(value: Option<&Value>) -> String {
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
        Some(other) => other.to_string(),
    }
}

fn parsed_tool(name: Option<&Value>, arguments: Map<String, Value>) -> ParsedTool {
    let name = match name {
        Some(Value::String(text)) if !text.is_empty() => text.clone(),
        Some(Value::Null) | None => "tool".to_string(),
        Some(other) => {
            let text = other.to_string();
            if text.is_empty() {
                "tool".to_string()
            } else {
                text
            }
        }
    };
    let detail = tool_detail(Some(&arguments), TEXT_KEYS);
    ParsedTool {
        name,
        detail,
        arguments,
    }
}

fn tool_arguments(value: Option<&Value>) -> Map<String, Value> {
    match value {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::String(raw)) if !raw.trim().is_empty() => {
            load_json_object(raw.as_bytes()).unwrap_or_default()
        }
        _ => Map::new(),
    }
}

fn jsonl_content_text(message: &Map<String, Value>) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let mut texts = Vec::new();
            for part in parts {
                let Some(part) = part.as_object() else {
                    continue;
                };
                if part.get("type").and_then(Value::as_str) != Some("text") {
                    continue;
                }
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    texts.push(text);
                }
            }
            texts.join("\n")
        }
        _ => String::new(),
    }
}

fn canonical_slice(text: &str, span: Option<&Value>) -> Option<String> {
    let span = span?.as_object()?;
    let start = json_i64(span.get("startOffset")?)?;
    let end = json_i64(span.get("endOffset")?)?;
    if start < 0 || end < 0 || start >= end {
        return None;
    }
    let start = start as usize;
    let end = end as usize;
    if end > text.chars().count() {
        return None;
    }
    let slice: String = text.chars().skip(start).take(end - start).collect();
    let trimmed = slice.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn json_i64(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => {
            if let Some(int) = number.as_i64() {
                return Some(int);
            }
            if let Some(unsigned) = number.as_u64() {
                return i64::try_from(unsigned).ok();
            }
            let float = number.as_f64()?;
            if float.is_finite() && float.fract() == 0.0 {
                Some(float as i64)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn non_empty_role(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn non_empty_text(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
}

fn is_edit_tool(name: &str) -> bool {
    matches!(
        name.to_lowercase().as_str(),
        "edit" | "write" | "multiedit" | "notebookedit" | "apply_patch"
    )
}

fn strip_paired_tag(text: &str, tag: &str) -> String {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(&open) {
        out.push_str(&rest[..start]);
        let after_open = start + open.len();
        if let Some(end) = rest[after_open..].find(&close) {
            rest = &rest[after_open + end + close.len()..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}
