//! Codex rollout record parsing.
//!
//! A line becomes a human prompt only after wrapper stripping. Tool output,
//! reasoning, `event_msg` copies, and bare slash commands never do. Compaction
//! summaries, edited paths, and tool details are extracted for `load`.

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::OnceLock;

use crate::harnesses::common::file_path;
use crate::util::{load_json_object, one_line};

const REQUEST_MARKER: &str = "## My request for Codex:";
const BROWSER_COMMENT_MARKER: &str = "\nComment:";

const INJECTED_PREFIXES: &[&str] = &[
    "# agents.md instructions",
    "# browser comments:",
    "# files mentioned by the user:",
    "<environment_context>",
    "<skill>",
    "<turn_aborted>",
    "<recommended_plugins>",
    "<user_instructions>",
    "<system-reminder",
    "<task-notification>",
    "## referenced chatgpt conversation:",
    "the following is the codex agent history",
];

const TOOL_DETAIL_KEYS: &[&str] = &[
    "cmd",
    "file_path",
    "path",
    "task_name",
    "query",
    "description",
];

pub(super) enum ToolArgs {
    Text(String),
    Object(Map<String, Value>),
}

fn browser_context_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<in-app-browser-context\b[^>]*>.*?</in-app-browser-context>").unwrap()
    })
}

fn reminder_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<system-reminder\b[^>]*>.*?</system-reminder>").unwrap())
}

fn prompt_hook_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?s)<user-prompt-submit-hook>.*?</user-prompt-submit-hook>").unwrap()
    })
}

fn environment_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?s)<environment_context>.*?</environment_context>").unwrap())
}

fn slash_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^/\S+$").unwrap())
}

fn patch_file_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?m)^\*\*\* (?:Add|Update|Delete) File: (.+?)\s*$").unwrap())
}

pub(super) fn timestamp_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""timestamp"\s*:\s*"([^"]+)""#).unwrap())
}

pub(super) fn user_role_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""role"\s*:\s*"user""#).unwrap())
}

pub(super) fn turn_context_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""type"\s*:\s*"turn_context""#).unwrap())
}

pub(super) fn json_i64(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_i64)
}

pub(super) fn record_ordinal(record: &Map<String, Value>, fallback: i64) -> i64 {
    json_i64(record.get("ordinal")).unwrap_or(fallback)
}

pub(super) fn is_subagent(meta: &Map<String, Value>) -> bool {
    if meta.get("thread_source").and_then(Value::as_str) == Some("subagent") {
        return true;
    }
    match meta.get("source") {
        Some(Value::Object(source)) => source.contains_key("subagent"),
        _ => false,
    }
}

pub(super) fn branch_of(meta: &Map<String, Value>) -> String {
    meta.get("git")
        .and_then(Value::as_object)
        .and_then(|git| git.get("branch"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn cli_version(meta: &Map<String, Value>) -> String {
    meta.get("cli_version")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub(super) fn entrypoint(meta: &Map<String, Value>) -> String {
    let originator = meta.get("originator").and_then(Value::as_str).unwrap_or("");
    let lowered = originator.to_lowercase();
    if lowered.contains("desktop") {
        return "desktop".to_string();
    }
    if lowered.contains("cli") || lowered.contains("tui") {
        return "cli".to_string();
    }
    if let Some(Value::String(source)) = meta.get("source") {
        let normalized = source.trim().to_lowercase();
        if normalized == "vscode" || lowered.starts_with("codex-web") {
            return "ide".to_string();
        }
        if !normalized.is_empty() {
            return normalized;
        }
    }
    originator.to_string()
}

pub(super) fn content_text(payload: &Map<String, Value>) -> String {
    match payload.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(parts)) => {
            let mut pieces = Vec::new();
            for part in parts {
                let Some(item) = part.as_object() else {
                    continue;
                };
                let Some(text) = item.get("text").and_then(Value::as_str) else {
                    continue;
                };
                if text.trim().is_empty() {
                    continue;
                }
                pieces.push(text);
            }
            pieces.join("\n")
        }
        _ => String::new(),
    }
}

fn user_kinds_allowed(payload: &Map<String, Value>) -> bool {
    let Some(metadata) = payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(Value::as_object)
    else {
        return true;
    };
    let Some(kinds) = metadata.get("content_item_kinds").and_then(Value::as_array) else {
        return true;
    };
    if kinds.is_empty() {
        return true;
    }
    kinds.iter().all(|kind| {
        kind.as_str()
            .is_some_and(|text| text.to_lowercase().starts_with("user."))
    })
}

fn strip_context_blocks(value: &str) -> String {
    let mut text = browser_context_re().replace_all(value, "").into_owned();
    if let Some(index) = text.find("<in-app-browser-context") {
        text.truncate(index);
    }
    text.trim().to_string()
}

fn clean_prompt(value: &str) -> String {
    let text = reminder_re().replace_all(value, "");
    let text = prompt_hook_re().replace_all(&text, "");
    let text = environment_re().replace_all(&text, "");
    text.trim().to_string()
}

fn request_section(value: &str) -> String {
    let Some(index) = value.rfind(REQUEST_MARKER) else {
        return String::new();
    };
    value[index + REQUEST_MARKER.len()..].trim().to_string()
}

fn browser_comment(value: &str) -> String {
    let Some(index) = value.find(BROWSER_COMMENT_MARKER) else {
        return String::new();
    };
    value[index + BROWSER_COMMENT_MARKER.len()..]
        .trim()
        .to_string()
}

fn starts_with_injected(value: &str) -> bool {
    let lowered = value.to_lowercase();
    INJECTED_PREFIXES
        .iter()
        .any(|prefix| lowered.starts_with(prefix))
}

/// Human prompt text, or empty when the record is context, a tool, or a wrapper.
pub(super) fn prompt_from_record(record: &Map<String, Value>) -> String {
    if record.get("type").and_then(Value::as_str) != Some("response_item") {
        return String::new();
    }
    let Some(payload) = record.get("payload").and_then(Value::as_object) else {
        return String::new();
    };
    if payload.get("type").and_then(Value::as_str) != Some("message")
        || payload.get("role").and_then(Value::as_str) != Some("user")
    {
        return String::new();
    }
    if !user_kinds_allowed(payload) {
        return String::new();
    }
    let raw = content_text(payload);
    if raw.trim().is_empty() {
        return String::new();
    }
    let mut text = strip_context_blocks(&raw);
    let request = request_section(&text);
    if !request.is_empty() {
        text = request;
    } else if text
        .trim_start()
        .to_lowercase()
        .starts_with("# browser comments:")
    {
        text = browser_comment(&text);
    }
    if text.trim().is_empty() {
        return String::new();
    }
    text = clean_prompt(&text);
    if text.is_empty() || starts_with_injected(&text) || slash_re().is_match(&text) {
        return String::new();
    }
    text
}

pub(super) fn patch_paths(text: &str) -> Vec<String> {
    patch_file_re()
        .captures_iter(text)
        .filter_map(|caps| caps.get(1).map(|item| item.as_str().trim().to_string()))
        .filter(|path| !path.is_empty())
        .collect()
}

pub(super) fn resolve_edited_path(raw: &str, cwd: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut args = Map::new();
    args.insert("path".into(), Value::String(trimmed.to_string()));
    file_path(Some(&args), cwd, &["path"])
}

pub(super) fn tool_args(payload: &Map<String, Value>) -> ToolArgs {
    match payload.get("type").and_then(Value::as_str) {
        Some("custom_tool_call") => ToolArgs::Text(
            payload
                .get("input")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ),
        Some("function_call") => match payload.get("arguments") {
            Some(Value::String(raw)) => {
                ToolArgs::Object(load_json_object(raw.as_bytes()).unwrap_or_default())
            }
            Some(Value::Object(map)) => ToolArgs::Object(map.clone()),
            _ => ToolArgs::Object(Map::new()),
        },
        _ => ToolArgs::Object(Map::new()),
    }
}

pub(super) fn tool_name(payload: &Map<String, Value>) -> String {
    match payload.get("name") {
        Some(Value::String(name)) if !name.is_empty() => name.clone(),
        Some(Value::Number(number)) => number.to_string(),
        _ => "tool".to_string(),
    }
}

pub(super) fn tool_detail(name: &str, args: &ToolArgs) -> String {
    match args {
        ToolArgs::Object(map) => {
            for key in TOOL_DETAIL_KEYS {
                if let Some(Value::String(value)) = map.get(*key) {
                    if !value.trim().is_empty() {
                        return one_line(value, 160);
                    }
                }
            }
            if let Some(session_id) = map.get("session_id").filter(|value| !value.is_null()) {
                let rendered = match session_id {
                    Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                return format!("session {rendered}");
            }
            String::new()
        }
        ToolArgs::Text(text) => {
            let trimmed = text.trim();
            if trimmed.is_empty() {
                return String::new();
            }
            if name == "apply_patch" {
                let paths = patch_paths(trimmed);
                if !paths.is_empty() {
                    return one_line(&paths.join(", "), 160);
                }
            }
            one_line(trimmed, 160)
        }
    }
}

pub(super) fn compaction_message(record: &Map<String, Value>) -> String {
    record
        .get("payload")
        .and_then(Value::as_object)
        .and_then(|payload| payload.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}
