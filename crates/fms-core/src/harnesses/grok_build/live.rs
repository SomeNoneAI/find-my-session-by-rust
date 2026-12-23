use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use super::store;
use super::{GrokBuildAdapter, NAME, VARIANTS};
use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::live::{
    read_file_slice, tail_as_detail_log, truncate_single_line, LivePhase, LiveScanOptions,
    LiveSession, LiveSessionMeta, LiveSignal, LiveSignalKind,
};
use crate::util::parse_timestamp;

const UPDATES_TAIL_BYTES: usize = 16 * 1024;

fn needs_input_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)needs?\s*input|request_permission|permission|批准|确认|问卷|ask\s*user|awaiting|waiting for (you|input|approval)")
            .expect("needs_input regex")
    })
}

fn file_mtime_ms(path: &Path) -> i64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn json_truthy(val: Option<&Value>) -> bool {
    match val {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}

fn is_fork_or_worktree(summary: &Map<String, Value>) -> bool {
    if json_truthy(summary.get("forked_at"))
        || json_truthy(summary.get("worktree_label"))
        || json_truthy(summary.get("source_workspace_dir"))
        || summary.get("isWorktree").and_then(Value::as_bool) == Some(true)
        || summary.get("is_worktree").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    let kind = summary
        .get("session_kind")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_lowercase();
    kind.contains("fork") || kind.contains("worktree")
}

fn is_headless(summary: &Map<String, Value>) -> bool {
    if summary.get("headless").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    for key in ["mode", "origin", "originator", "session_kind"] {
        if let Some(s) = summary.get(key).and_then(Value::as_str) {
            if s.to_ascii_lowercase().contains("headless") {
                return true;
            }
        }
    }
    false
}

fn is_husk(summary: &Map<String, Value>, updates_tail: &str) -> bool {
    if summary.get("hidden").and_then(Value::as_bool) == Some(true) {
        return true;
    }
    let num_messages = summary
        .get("num_messages")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let num_chat = summary
        .get("num_chat_messages")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let title = summary
        .get("generated_title")
        .or_else(|| summary.get("session_summary"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    num_messages <= 0 && num_chat <= 0 && title.is_empty() && updates_tail.trim().is_empty()
}

fn should_include_summary(
    session_dir: &Path,
    summary: &Map<String, Value>,
    updates_tail: &str,
) -> bool {
    let info_id = summary
        .get("info")
        .and_then(Value::as_object)
        .and_then(|i| i.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if info_id.is_empty() {
        return false;
    }
    if is_husk(summary, updates_tail) || is_headless(summary) {
        return false;
    }
    if store::is_subagent_session(session_dir, summary) {
        return false;
    }
    if let Some(parent) = summary.get("parent_session_id") {
        let non_empty = match parent {
            Value::Null => false,
            Value::String(s) => !s.trim().is_empty(),
            _ => true,
        };
        if non_empty && !is_fork_or_worktree(summary) {
            return false;
        }
    }
    true
}

fn unwrap_session_update(obj: &Map<String, Value>) -> Option<&Map<String, Value>> {
    if obj.get("sessionUpdate").and_then(Value::as_str).is_some() {
        return Some(obj);
    }
    let update = obj
        .get("params")
        .and_then(Value::as_object)
        .and_then(|p| p.get("update"))
        .and_then(Value::as_object)?;
    if update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .is_some()
    {
        Some(update)
    } else {
        None
    }
}

fn text_blob(u: &Map<String, Value>) -> String {
    let mut parts = Vec::new();
    for key in ["title", "message"] {
        if let Some(s) = u.get(key).and_then(Value::as_str) {
            if !s.trim().is_empty() {
                parts.push(s);
            }
        }
    }
    if let Some(text) = u
        .get("content")
        .and_then(Value::as_object)
        .and_then(|c| c.get("text"))
        .and_then(Value::as_str)
    {
        if !text.trim().is_empty() {
            parts.push(text);
        }
    }
    parts.join(" ")
}

fn parse_updates_tail(raw: &str) -> (LiveSignal, bool, i64) {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut last_tool_pending: Option<Option<String>> = None;
    let mut saw_turn_completed = false;
    let mut needs_input: Option<String> = None;
    let mut last_assistant = String::new();
    let mut last_ts_ms = 0i64;

    for line in &lines {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(ts) = obj.get("timestamp").and_then(parse_timestamp) {
            last_ts_ms = last_ts_ms.max(ts.timestamp_millis());
        }
        let Some(u) = unwrap_session_update(&obj) else {
            let t = obj
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            if t.contains("permission")
                || t.contains("needs_input")
                || t.contains("pending_interaction")
            {
                needs_input = Some(text_blob(&obj));
            }
            continue;
        };
        let kind = u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
        let status = u
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        if kind == "tool_call" {
            if matches!(status.as_str(), "pending" | "in_progress" | "" | "running") {
                let tool = u
                    .get("title")
                    .or_else(|| u.get("kind"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                last_tool_pending = Some(tool);
                saw_turn_completed = false;
            } else if matches!(
                status.as_str(),
                "completed" | "done" | "failed" | "cancelled"
            ) {
                last_tool_pending = None;
            }
        } else if kind == "tool_call_update" {
            if matches!(
                status.as_str(),
                "completed" | "done" | "failed" | "cancelled"
            ) {
                last_tool_pending = None;
            } else if matches!(status.as_str(), "pending" | "in_progress" | "running") {
                let tool = u
                    .get("title")
                    .or_else(|| u.get("kind"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                last_tool_pending = Some(tool);
                saw_turn_completed = false;
            }
        } else if kind == "turn_completed" || kind == "TurnCompleted" {
            last_tool_pending = None;
            saw_turn_completed = true;
        } else if kind == "request_permission"
            || kind == "PendingInteraction"
            || kind.to_ascii_lowercase().contains("permission")
            || kind.to_ascii_lowercase().contains("pending_interaction")
            || kind.to_ascii_lowercase().contains("needs_input")
        {
            needs_input = Some(text_blob(u));
        } else if kind == "agent_message_chunk" || kind == "user_message_chunk" {
            let blob = text_blob(u);
            if !blob.is_empty() {
                if needs_input_re().is_match(&blob) {
                    needs_input = Some(blob.clone());
                }
                last_assistant = blob;
            }
        }
    }

    if let Some(tool_name) = last_tool_pending {
        return (
            LiveSignal {
                kind: LiveSignalKind::ToolRunning,
                tool_name,
                ..Default::default()
            },
            true,
            last_ts_ms,
        );
    }
    if let Some(msg) = needs_input {
        return (
            LiveSignal {
                kind: LiveSignalKind::AssistantIdle,
                message: if msg.is_empty() {
                    None
                } else {
                    Some(truncate_single_line(&msg, 120))
                },
                summary: if msg.is_empty() {
                    None
                } else {
                    Some(truncate_single_line(&msg, 120))
                },
                ..Default::default()
            },
            true,
            last_ts_ms,
        );
    }
    if saw_turn_completed || !last_assistant.is_empty() {
        return (
            LiveSignal {
                kind: LiveSignalKind::TurnComplete,
                summary: if last_assistant.is_empty() {
                    None
                } else {
                    Some(truncate_single_line(&last_assistant, 120))
                },
                ..Default::default()
            },
            false,
            last_ts_ms,
        );
    }
    (LiveSignal::default(), !lines.is_empty(), last_ts_ms)
}

fn read_active_pids(home: &Path) -> HashMap<String, i32> {
    let path = home.join("active_sessions.json");
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return HashMap::new();
    };
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw.trim()) else {
        return HashMap::new();
    };
    let mut map = HashMap::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let sid = obj
            .get("session_id")
            .or_else(|| obj.get("sessionId"))
            .or_else(|| obj.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let pid = obj.get("pid").and_then(Value::as_i64).map(|v| v as i32);
        if !sid.is_empty() {
            if let Some(p) = pid {
                map.insert(sid.to_string(), p);
            }
        }
    }
    map
}

pub(super) fn live_scan(
    adapter: &GrokBuildAdapter,
    opts: &LiveScanOptions,
) -> FmsResult<Vec<LiveSession>> {
    let home = adapter.home();
    let sessions_root = home.join("sessions");
    if !sessions_root.is_dir() {
        return Ok(Vec::new());
    }
    let limit = opts.max_sessions_per_harness.max(1);
    let active_pids = read_active_pids(&home);

    struct Candidate {
        mtime_ms: i64,
        dir_id: String,
        group_path: std::path::PathBuf,
        session_dir: std::path::PathBuf,
        summary_path: std::path::PathBuf,
        updates_path: std::path::PathBuf,
    }

    let mut candidates = Vec::new();
    if let Ok(groups) = std::fs::read_dir(&sessions_root) {
        for group in groups.flatten() {
            let group_path = group.path();
            let gname = group.file_name().to_string_lossy().to_string();
            if !group_path.is_dir() || gname.ends_with(".sqlite") || gname.starts_with('.') {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&group_path) else {
                continue;
            };
            for entry in entries.flatten() {
                let sdir = entry.path();
                if !sdir.is_dir() {
                    continue;
                }
                let summary_path = sdir.join("summary.json");
                if !summary_path.is_file() {
                    continue;
                }
                let updates_path = sdir.join("updates.jsonl");
                let mtime_ms = file_mtime_ms(&updates_path).max(file_mtime_ms(&summary_path));
                candidates.push(Candidate {
                    mtime_ms,
                    dir_id: entry.file_name().to_string_lossy().into_owned(),
                    group_path: group_path.clone(),
                    session_dir: sdir,
                    summary_path,
                    updates_path,
                });
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.mtime_ms
            .cmp(&a.mtime_ms)
            .then_with(|| a.dir_id.cmp(&b.dir_id))
    });
    candidates.truncate(limit.saturating_mul(2).max(20));

    let mut sessions = Vec::new();
    for cand in candidates {
        let Some(summary) = store::load_json_file(&cand.summary_path) else {
            continue;
        };
        let updates_tail =
            read_file_slice(&cand.updates_path, UPDATES_TAIL_BYTES, true).unwrap_or_default();
        if !should_include_summary(&cand.session_dir, &summary, &updates_tail) {
            continue;
        }
        let session_id = summary
            .get("info")
            .and_then(Value::as_object)
            .and_then(|i| i.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&cand.dir_id)
            .to_string();
        let cwd = summary
            .get("info")
            .and_then(Value::as_object)
            .and_then(|i| i.get("cwd"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| store::group_cwd(&cand.group_path));
        let title = ["generated_title", "session_summary", "last_turn_summary"]
            .into_iter()
            .find_map(|k| {
                summary
                    .get(k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(|s| truncate_single_line(s, 120))
            .unwrap_or_else(|| session_id.chars().take(8).collect());

        let (signal, unfinished, tail_ts_ms) = parse_updates_tail(&updates_tail);
        let summary_ts_ms = ["last_active_at", "updated_at", "created_at"]
            .into_iter()
            .find_map(|k| summary.get(k).and_then(parse_timestamp))
            .map(|d| d.timestamp_millis())
            .unwrap_or(0);
        let activity_ms = cand.mtime_ms.max(summary_ts_ms).max(tail_ts_ms);
        let pid = active_pids.get(&session_id).copied();

        let phase = match signal.kind {
            LiveSignalKind::ToolRunning => LivePhase::Running,
            _ if unfinished => LivePhase::Waiting,
            _ => LivePhase::Done,
        };
        let detail_log = if opts.include_detail_log {
            let tail_part = tail_as_detail_log(&updates_tail, "(no updates.jsonl)", 3200);
            let full = format!("summary: {}\n\n{}", cand.summary_path.display(), tail_part);
            tail_as_detail_log(&full, "", opts.detail_log_chars)
        } else {
            String::new()
        };
        let model = summary
            .get("current_model_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        sessions.push(LiveSession {
            harness: NAME.to_string(),
            session_id: session_id.clone(),
            ref_id: String::new(),
            path: cand.updates_path.to_string_lossy().into_owned(),
            cwd,
            title,
            variants: VARIANTS.to_string(),
            entrypoint: "cli".to_string(),
            form: "cli".to_string(),
            updated_at_ms: activity_ms,
            last_activity_at_ms: activity_ms,
            archived: false,
            unfinished,
            signal,
            phase,
            has_pending_approval: false,
            pid,
            detail_log,
            resume_argv: Some(vec!["grok".to_string(), "--resume".to_string(), session_id]),
            meta: LiveSessionMeta {
                cli_version: model,
                ..Default::default()
            },
        });
        if sessions.len() >= limit {
            break;
        }
    }

    sessions.sort_by(|a, b| b.last_activity_at_ms.cmp(&a.last_activity_at_ms));
    Ok(sessions)
}
