//! Kimi event-journal and wire-transcript record parsing.
//!
//! Human prompts are `prompt.submitted` / user `turn.steer` in the journal,
//! and user `turn.prompt` / `turn.steer` in the main wire. Subagent records,
//! steered skill bodies, spliced context, tool results, and reminder-only
//! text are not prompts.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use super::store::{entrypoint_from_metadata, entrypoint_from_origin};
use crate::harnesses::common::{file_path, tool_detail_for};
use crate::models::{TodoItem, UserPrompt};
use crate::util::{block_text, one_line, parse_timestamp};

pub(super) const HEAD_BYTES: usize = 1_000_000;
pub(super) const HEAD_RECORDS: usize = 300;
pub(super) const TAIL_BYTES: u64 = 256_000;
pub(super) const MAX_PROMPT_CHARS: usize = 4_000;
pub(super) const MAX_SUMMARY_CHARS: usize = 20_000;
pub(super) const MAX_ASSISTANT_CHARS: usize = 5_000;

const PROMPT_SKIP_PREFIXES: &[&str] = &[
    "<system-reminder>",
    "<task-notification>",
    "<notification",
    "<user-prompt-submit-hook>",
    "<local-command",
];

const EDIT_PATH_KEYS: &[&str] = &["path", "file_path", "notebook_path", "target_file"];

const EDIT_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit", "apply_patch"];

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
        .map(|tag| Regex::new(&format!(r"(?s)<{tag}>.*?</{tag}>")).expect("tag regex"))
        .collect()
    })
}

fn slash_command_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/\S+$").expect("slash regex"))
}

fn tool_keys() -> &'static HashMap<&'static str, &'static [&'static str]> {
    static KEYS: OnceLock<HashMap<&'static str, &'static [&'static str]>> = OnceLock::new();
    KEYS.get_or_init(|| {
        HashMap::from([
            ("Bash", &["command"][..]),
            ("Read", &["path"][..]),
            ("Write", &["path"][..]),
            ("Edit", &["path"][..]),
            ("Grep", &["pattern", "path"][..]),
            ("Glob", &["pattern", "path"][..]),
            ("Skill", &["skill"][..]),
            ("NotifyUser", &["title", "message"][..]),
            ("TaskOutput", &["task_id"][..]),
            ("ReadMediaFile", &["path"][..]),
        ])
    })
}

pub(super) fn clean_prompt(value: &str) -> String {
    let mut text = value.trim().to_string();
    for pattern in tag_regexes() {
        text = pattern.replace_all(&text, "").into_owned();
    }
    text.trim().to_string()
}

pub(super) fn meaningful_prompt(value: &str) -> bool {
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
    if slash_command_re().is_match(&text) {
        return false;
    }
    if text.starts_with("[Image #") && text.chars().count() < 12 {
        return false;
    }
    true
}

pub(super) fn extract_text(content: Option<&Value>) -> String {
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
                let Some(text) = block.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if !text.trim().is_empty() {
                    parts.push(text);
                }
            }
            parts.join("\n")
        }
        _ => String::new(),
    }
}

pub(super) fn is_main_agent(payload: &Map<String, Value>) -> bool {
    match payload.get("agentId") {
        None | Some(Value::Null) => true,
        Some(Value::String(agent_id)) => agent_id.is_empty() || agent_id == "main",
        Some(Value::Bool(false)) => true,
        Some(Value::Number(number)) => number.as_f64() == Some(0.0),
        Some(Value::Array(items)) if items.is_empty() => true,
        Some(Value::Object(map)) if map.is_empty() => true,
        _ => false,
    }
}

pub(super) fn origin_is_user(origin: Option<&Value>) -> bool {
    origin
        .and_then(Value::as_object)
        .and_then(|map| map.get("kind"))
        .and_then(Value::as_str)
        == Some("user")
}

fn json_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

fn record_id(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(text) if !text.is_empty() => Some(format!("s:{text}")),
        Value::Number(number) if number.as_f64() != Some(0.0) => Some(format!("n:{number}")),
        Value::Bool(true) => Some("b:true".to_string()),
        _ => None,
    }
}

fn first_record_id(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| record_id(map.get(*key)))
}

pub(super) struct PromptHit {
    pub id: Option<String>,
    pub text: String,
    pub meaningful: bool,
    pub timestamp: Option<DateTime<Utc>>,
}

fn prompt_hit(id: Option<String>, raw: String, timestamp: Option<DateTime<Utc>>) -> PromptHit {
    let meaningful = meaningful_prompt(&raw);
    PromptHit {
        id,
        text: clean_prompt(&raw),
        meaningful,
        timestamp,
    }
}

pub(super) fn event_prompt_hit(envelope: &Map<String, Value>) -> Option<PromptHit> {
    let kind = envelope.get("type").and_then(Value::as_str)?;
    let payload = envelope.get("payload").and_then(Value::as_object)?;
    if !is_main_agent(payload) {
        return None;
    }
    let (id, raw) = match kind {
        "prompt.submitted" => (
            first_record_id(payload, &["promptId", "userMessageId"]),
            extract_text(payload.get("content")),
        ),
        "turn.steer" => {
            if !origin_is_user(payload.get("origin")) {
                return None;
            }
            (
                first_record_id(payload, &["messageId"]),
                extract_text(payload.get("input")),
            )
        }
        _ => return None,
    };
    Some(prompt_hit(
        id,
        raw,
        payload.get("time").and_then(parse_timestamp),
    ))
}

pub(super) fn wire_prompt_hit(record: &Map<String, Value>) -> Option<PromptHit> {
    let kind = record.get("type").and_then(Value::as_str)?;
    let id_keys: &[&str] = match kind {
        "turn.prompt" => &["promptId"],
        "turn.steer" => &["messageId"],
        _ => return None,
    };
    if !origin_is_user(record.get("origin")) {
        return None;
    }
    Some(prompt_hit(
        first_record_id(record, id_keys),
        extract_text(record.get("input")),
        record.get("time").and_then(parse_timestamp),
    ))
}

/// Duplicate ids are dropped only after a meaningful prompt used that id.
pub(super) fn accept_prompt(seen: &mut HashSet<String>, hit: PromptHit) -> Option<UserPrompt> {
    if let Some(id) = &hit.id {
        if seen.contains(id) {
            return None;
        }
    }
    if !hit.meaningful {
        return None;
    }
    if let Some(id) = hit.id {
        seen.insert(id);
    }
    Some(UserPrompt {
        text: hit.text,
        timestamp: hit.timestamp,
    })
}

pub(super) fn capped_prompt(text: &str) -> String {
    block_text(&clean_prompt(text), MAX_PROMPT_CHARS)
}

pub(super) struct ToolUse {
    pub name: String,
    pub args: Map<String, Value>,
}

fn tool_name(value: Option<&Value>) -> String {
    value
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("tool")
        .to_string()
}

pub(super) fn parse_tool_args(raw: Option<&Value>) -> Map<String, Value> {
    match raw {
        Some(Value::Object(map)) => map.clone(),
        Some(Value::String(text)) => serde_json::from_str::<Value>(text)
            .ok()
            .and_then(|value| match value {
                Value::Object(map) => Some(map),
                _ => None,
            })
            .unwrap_or_default(),
        _ => Map::new(),
    }
}

pub(super) fn tool_use_from_call(call: &Map<String, Value>) -> ToolUse {
    ToolUse {
        name: tool_name(call.get("name")),
        args: parse_tool_args(call.get("arguments")),
    }
}

/// Event tool args stay as objects. A string is not parsed here.
pub(super) fn tool_use_from_event(payload: &Map<String, Value>) -> ToolUse {
    let args = match payload.get("args") {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    ToolUse {
        name: tool_name(payload.get("name")),
        args,
    }
}

pub(super) fn is_edit_tool(name: &str) -> bool {
    EDIT_TOOLS.contains(&name)
}

pub(super) fn tool_detail_text(name: &str, args: &Map<String, Value>) -> String {
    tool_detail_for(name, Some(args), tool_keys())
}

pub(super) fn edited_file(name: &str, args: &Map<String, Value>, cwd: &str) -> String {
    if !is_edit_tool(name) {
        return String::new();
    }
    file_path(Some(args), cwd, EDIT_PATH_KEYS)
}

pub(super) struct AssistantTurn {
    pub texts: Vec<String>,
    pub tools: Vec<ToolUse>,
}

pub(super) fn loop_assistant_text(record: &Map<String, Value>) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("context.append_loop_event") {
        return None;
    }
    let event = record.get("event").and_then(Value::as_object)?;
    if event.get("type").and_then(Value::as_str) != Some("content.part") {
        return None;
    }
    let part = event.get("part").and_then(Value::as_object)?;
    if part.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    let text = part.get("text").and_then(Value::as_str)?;
    if text.trim().is_empty() {
        return None;
    }
    Some(block_text(text, MAX_ASSISTANT_CHARS))
}

pub(super) fn assistant_turn(record: &Map<String, Value>) -> Option<AssistantTurn> {
    if record.get("type").and_then(Value::as_str) != Some("agent.message.appended") {
        return None;
    }
    let message = record.get("message").and_then(Value::as_object)?;
    let body = message.get("message").and_then(Value::as_object)?;
    if body.get("role").and_then(Value::as_str) != Some("assistant") {
        return None;
    }
    let mut texts = Vec::new();
    if let Some(Value::Array(blocks)) = body.get("content") {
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
            if text.trim().is_empty() {
                continue;
            }
            texts.push(block_text(text, MAX_ASSISTANT_CHARS));
        }
    }
    let mut tools = Vec::new();
    if let Some(Value::Array(calls)) = body.get("toolCalls") {
        for call in calls {
            let Some(call) = call.as_object() else {
                continue;
            };
            tools.push(tool_use_from_call(call));
        }
    }
    Some(AssistantTurn { texts, tools })
}

fn compact_text(primary: Option<&Value>, fallback: Option<&Value>) -> Option<String> {
    let chosen = match primary {
        Some(Value::String(text)) if !text.is_empty() => Some(text.as_str()),
        Some(value) if json_truthy(value) => None,
        _ => fallback.and_then(Value::as_str),
    }?;
    if chosen.trim().is_empty() {
        return None;
    }
    Some(block_text(chosen, MAX_SUMMARY_CHARS))
}

pub(super) fn wire_compact_summary(record: &Map<String, Value>) -> Option<String> {
    if record.get("type").and_then(Value::as_str) != Some("context.apply_compaction") {
        return None;
    }
    compact_text(record.get("summary"), record.get("contextSummary"))
}

pub(super) fn event_compact_summary(payload: &Map<String, Value>) -> Option<String> {
    let summary = payload
        .get("result")
        .and_then(Value::as_object)
        .and_then(|result| result.get("summary"));
    match summary {
        Some(Value::String(text)) if !text.trim().is_empty() => {
            Some(block_text(text, MAX_SUMMARY_CHARS))
        }
        _ => None,
    }
}

/// `None` means this record does not replace the todo list. An empty list does.
pub(super) fn todo_update(record: &Map<String, Value>) -> Option<Vec<TodoItem>> {
    if record.get("type").and_then(Value::as_str) != Some("tools.update_store") {
        return None;
    }
    if record.get("key").and_then(Value::as_str) != Some("todo") {
        return None;
    }
    let value = record.get("value")?;
    if !value.is_array() {
        return None;
    }
    Some(normalize_todos(value))
}

pub(super) fn normalize_todos(value: &Value) -> Vec<TodoItem> {
    let Some(items) = value.as_array() else {
        return Vec::new();
    };
    let mut todos = Vec::new();
    for item in items {
        let Some(item) = item.as_object() else {
            continue;
        };
        let raw = item
            .get("title")
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .or_else(|| item.get("subject").and_then(Value::as_str))
            .unwrap_or("");
        let subject = one_line(raw, 200);
        if subject.is_empty() {
            continue;
        }
        let mut status = item
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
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

pub(super) fn prompt_entrypoint_from_payload(payload: &Map<String, Value>) -> &'static str {
    entrypoint_from_metadata(payload.get("clientMetadata"))
}

pub(super) fn prompt_entrypoint_from_record(record: &Map<String, Value>) -> &'static str {
    record
        .get("origin")
        .and_then(Value::as_object)
        .map(entrypoint_from_origin)
        .unwrap_or("cli")
}

pub(super) fn non_empty_model(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(super) fn envelope_of(record: &Map<String, Value>) -> Option<&Map<String, Value>> {
    if record.get("kind").and_then(Value::as_str) == Some("journal_header") {
        return None;
    }
    record.get("envelope").and_then(Value::as_object)
}
