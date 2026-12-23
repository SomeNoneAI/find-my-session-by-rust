use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use super::store::{self, is_archived, read_state, strip_session_prefix, wire_path};
use super::{KimiCodeAdapter, NAME, VARIANTS};
use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::live::{
    is_credential_path, read_file_slice, tail_as_detail_log, truncate_single_line, LivePhase,
    LiveScanOptions, LiveSession, LiveSessionMeta, LiveSignal, LiveSignalKind,
};
use crate::util::parse_timestamp;

const WIRE_TAIL_BYTES: usize = 16 * 1024;

fn perm_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)permission|批准|确认|危险|需要你|ask\s*user|awaiting approval")
            .expect("kimi perm regex")
    })
}

fn ask_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)(选哪个|选一|是否继续|是否确认|which option|confirm which|请选择|要不要)")
            .expect("kimi ask regex")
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

pub(super) fn wire_line_substantive(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
        return false;
    };
    let ty = obj.get("type").and_then(Value::as_str).unwrap_or("");
    if ty == "turn.prompt" || ty.starts_with("content.") || ty == "assistant.message" {
        return true;
    }
    if ty == "context.append_loop_event" {
        if let Some(et) = obj
            .get("event")
            .and_then(Value::as_object)
            .and_then(|e| e.get("type"))
            .and_then(Value::as_str)
        {
            if et == "tool.call" || et == "tool.result" || et.starts_with("content.") {
                return true;
            }
        }
    }
    false
}

/// Stream `wire.jsonl` with early exit on the first substantive conversation event.
pub(super) fn scan_wire_substance(path: &Path) -> bool {
    if is_credential_path(path) || !path.is_file() {
        return false;
    }
    let Ok(file) = File::open(path) else {
        return false;
    };
    let reader = BufReader::new(file);
    for line in reader.lines().map_while(Result::ok) {
        if wire_line_substantive(&line) {
            return true;
        }
    }
    false
}

struct WireTailParsed {
    signal: LiveSignal,
    unfinished: bool,
    last_event_ms: i64,
    has_pending_approval: bool,
}

fn parse_wire_tail(raw: &str) -> WireTailParsed {
    let mut open_tools: HashMap<String, Option<String>> = HashMap::new();
    let mut last_content = String::new();
    let mut last_event_ms = 0i64;
    let mut event_permission: Option<String> = None;
    let mut text_permission: Option<(String, usize)> = None;
    let mut text_ask: Option<(String, usize)> = None;
    let mut saw_prompt = false;

    for (line_idx, line) in raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .enumerate()
    {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(ts) = obj.get("time").and_then(parse_timestamp) {
            last_event_ms = last_event_ms.max(ts.timestamp_millis());
        }
        let top_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if top_type == "turn.prompt" {
            saw_prompt = true;
            continue;
        }
        if top_type == "permission.request" || top_type == "permission.ask" {
            let name = obj.get("name").and_then(Value::as_str).unwrap_or("tool");
            event_permission = Some(format!("需要批准：{name}"));
            continue;
        }

        let (et, payload) = if top_type == "context.append_loop_event" {
            if let Some(ev) = obj.get("event").and_then(Value::as_object) {
                (ev.get("type").and_then(Value::as_str).unwrap_or(""), ev)
            } else {
                (top_type, &obj)
            }
        } else {
            (top_type, &obj)
        };

        if et == "tool.call" {
            let id = payload
                .get("toolCallId")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("anon-{}", open_tools.len()));
            let name = payload
                .get("name")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            open_tools.insert(id, name);
        } else if et == "tool.result" {
            if let Some(id) = payload
                .get("toolCallId")
                .or_else(|| payload.get("id"))
                .and_then(Value::as_str)
            {
                if !id.is_empty() {
                    open_tools.remove(id);
                }
            }
        } else if et == "content.part" || et.starts_with("content.") {
            let part = payload
                .get("part")
                .and_then(Value::as_object)
                .unwrap_or(payload);
            let text = part
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !text.is_empty() {
                last_content = text.to_string();
                if perm_re().is_match(text) {
                    text_permission = Some((text.to_string(), line_idx));
                } else if text_permission
                    .as_ref()
                    .is_some_and(|(_, idx)| line_idx > *idx)
                {
                    text_permission = None;
                }
                let ends_q = text.ends_with('?') || text.ends_with('？');
                if ends_q && ask_re().is_match(text) {
                    text_ask = Some((text.to_string(), line_idx));
                } else if text_ask.as_ref().is_some_and(|(_, idx)| line_idx > *idx) {
                    text_ask = None;
                }
            }
        }
    }

    if !open_tools.is_empty() {
        let tool_name = open_tools.into_values().next().flatten();
        return WireTailParsed {
            signal: LiveSignal {
                kind: LiveSignalKind::ToolRunning,
                tool_name,
                ..Default::default()
            },
            unfinished: true,
            last_event_ms,
            has_pending_approval: false,
        };
    }

    if let Some((q, _)) = text_ask {
        return WireTailParsed {
            signal: LiveSignal {
                kind: LiveSignalKind::AskUser,
                question: Some(truncate_single_line(&q, 160)),
                ..Default::default()
            },
            unfinished: true,
            last_event_ms,
            has_pending_approval: false,
        };
    }

    if let Some(msg) = event_permission.or_else(|| text_permission.map(|(m, _)| m)) {
        return WireTailParsed {
            signal: LiveSignal {
                kind: LiveSignalKind::Approval,
                message: Some(truncate_single_line(&msg, 120)),
                ..Default::default()
            },
            unfinished: true,
            last_event_ms,
            has_pending_approval: true,
        };
    }

    if !last_content.is_empty() || saw_prompt {
        return WireTailParsed {
            signal: LiveSignal {
                kind: LiveSignalKind::TurnComplete,
                summary: if last_content.is_empty() {
                    None
                } else {
                    Some(truncate_single_line(&last_content, 120))
                },
                ..Default::default()
            },
            unfinished: false,
            last_event_ms,
            has_pending_approval: false,
        };
    }

    WireTailParsed {
        signal: LiveSignal::default(),
        unfinished: false,
        last_event_ms,
        has_pending_approval: false,
    }
}

struct Candidate {
    session_id: String,
    session_dir: PathBuf,
    wire_path: PathBuf,
    index_cwd: String,
    index_title: String,
    index_client_kind: Option<String>,
    state: Map<String, Value>,
    mtime_ms: i64,
    archived: bool,
}

fn read_index_entries(home: &Path) -> HashMap<String, (PathBuf, String, String, Option<String>)> {
    let mut map = HashMap::new();
    let index_path = home.join("session_index.jsonl");
    let Ok(raw) = std::fs::read_to_string(&index_path) else {
        return map;
    };
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let raw_sid = obj
            .get("sessionId")
            .or_else(|| obj.get("session_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let raw_dir = obj
            .get("sessionDir")
            .or_else(|| obj.get("session_dir"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if raw_sid.is_empty() || raw_dir.is_empty() {
            continue;
        }
        let dir = {
            let p = PathBuf::from(raw_dir);
            if p.is_absolute() {
                p
            } else {
                home.join(raw_dir)
            }
        };
        if !dir.is_dir() {
            continue;
        }
        let sid = strip_session_prefix(raw_sid);
        let cwd = obj
            .get("workDir")
            .or_else(|| obj.get("cwd"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let client_kind = obj
            .get("clientKind")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        map.insert(sid, (dir, cwd, title, client_kind));
    }
    map
}

pub(super) fn live_scan(
    adapter: &KimiCodeAdapter,
    opts: &LiveScanOptions,
) -> FmsResult<Vec<LiveSession>> {
    let home = adapter.home();
    if !home.is_dir() {
        return Ok(Vec::new());
    }
    let limit = opts.max_sessions_per_harness.max(1);
    let mut candidates = Vec::new();
    let mut seen = HashSet::new();

    for (sid, (dir, index_cwd, index_title, index_client_kind)) in read_index_entries(&home) {
        let dir_str = dir.to_string_lossy().to_string();
        if dir_str.contains("/agents/agent-") || dir_str.contains("\\agents\\agent-") {
            continue;
        }
        let wire = wire_path(&dir);
        if !wire.is_file() {
            continue;
        }
        seen.insert(sid.clone());
        let state = read_state(Some(&dir));
        let archived = is_archived(&state);
        if !opts.include_archived && archived {
            continue;
        }
        let mtime_ms = file_mtime_ms(&wire).max(file_mtime_ms(&dir.join("state.json")));
        candidates.push(Candidate {
            session_id: sid,
            session_dir: dir,
            wire_path: wire,
            index_cwd,
            index_title,
            index_client_kind,
            state,
            mtime_ms,
            archived,
        });
    }

    // Supplement with wire-only directories
    let sessions_root = home.join("sessions");
    if let Ok(workspaces) = std::fs::read_dir(&sessions_root) {
        for ws in workspaces.flatten() {
            let ws_path = ws.path();
            if !ws_path.is_dir() {
                continue;
            }
            let Ok(dirs) = std::fs::read_dir(&ws_path) else {
                continue;
            };
            for entry in dirs.flatten() {
                let sdir = entry.path();
                if !sdir.is_dir() {
                    continue;
                }
                let dir_name = entry.file_name().to_string_lossy().to_string();
                if !dir_name.starts_with("session_") {
                    continue;
                }
                let sid = strip_session_prefix(&dir_name);
                if !seen.insert(sid.clone()) {
                    continue;
                }
                let wire = wire_path(&sdir);
                if !wire.is_file() {
                    continue;
                }
                let state = read_state(Some(&sdir));
                let archived = is_archived(&state);
                if !opts.include_archived && archived {
                    continue;
                }
                let mtime_ms = file_mtime_ms(&wire).max(file_mtime_ms(&sdir.join("state.json")));
                candidates.push(Candidate {
                    session_id: sid,
                    session_dir: sdir,
                    wire_path: wire,
                    index_cwd: String::new(),
                    index_title: String::new(),
                    index_client_kind: None,
                    state,
                    mtime_ms,
                    archived,
                });
            }
        }
    }

    candidates.sort_by(|a, b| {
        b.mtime_ms
            .cmp(&a.mtime_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    candidates.truncate(limit.saturating_mul(2).max(20));

    let mut sessions = Vec::new();
    for cand in candidates {
        if !scan_wire_substance(&cand.wire_path) {
            continue;
        }
        let wire_tail = read_file_slice(&cand.wire_path, WIRE_TAIL_BYTES, true).unwrap_or_default();
        let parsed = parse_wire_tail(&wire_tail);

        let cwd = ["cwd", "workDir"]
            .into_iter()
            .find_map(|k| {
                cand.state
                    .get(k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                if !cand.index_cwd.is_empty() {
                    cand.index_cwd.clone()
                } else {
                    store::index_cwd(&cand.session_id)
                }
            });

        let title = cand
            .state
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                if cand.index_title.trim().is_empty() {
                    None
                } else {
                    Some(cand.index_title.trim().to_string())
                }
            })
            .or_else(|| {
                cand.state
                    .get("lastPrompt")
                    .and_then(Value::as_str)
                    .map(|s| truncate_single_line(s, 80))
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_else(|| cand.session_id.chars().take(8).collect());

        let state_ts_ms = cand
            .state
            .get("updatedAt")
            .or_else(|| cand.state.get("createdAt"))
            .and_then(parse_timestamp)
            .map(|d| d.timestamp_millis())
            .unwrap_or(0);
        let activity_ms = if parsed.last_event_ms > 0 {
            parsed.last_event_ms
        } else if cand.mtime_ms > 0 {
            cand.mtime_ms
        } else {
            state_ts_ms
        };

        let client_kind = cand
            .state
            .get("clientKind")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .or(cand.index_client_kind);
        let form = if client_kind.as_deref() == Some("desktop") {
            "gui"
        } else {
            "cli"
        }
        .to_string();
        let entrypoint = if form == "gui" { "desktop" } else { "cli" }.to_string();

        let phase = match parsed.signal.kind {
            LiveSignalKind::AskUser => LivePhase::Action,
            LiveSignalKind::Approval => LivePhase::Waiting,
            LiveSignalKind::ToolRunning => LivePhase::Running,
            _ if parsed.unfinished => LivePhase::Running,
            _ => LivePhase::Done,
        };
        let detail_log = if opts.include_detail_log {
            let tail_part = tail_as_detail_log(&wire_tail, "(no wire.jsonl)", 3200);
            let full = format!(
                "sessionDir: {}\n\n{}",
                cand.session_dir.display(),
                tail_part
            );
            tail_as_detail_log(&full, "", opts.detail_log_chars)
        } else {
            String::new()
        };

        sessions.push(LiveSession {
            harness: NAME.to_string(),
            session_id: cand.session_id.clone(),
            ref_id: String::new(),
            path: cand.wire_path.to_string_lossy().into_owned(),
            cwd,
            title: truncate_single_line(&title, 120),
            variants: VARIANTS.to_string(),
            entrypoint,
            form,
            updated_at_ms: activity_ms,
            last_activity_at_ms: activity_ms,
            archived: cand.archived,
            unfinished: parsed.unfinished,
            signal: parsed.signal,
            phase,
            has_pending_approval: parsed.has_pending_approval,
            pid: None,
            detail_log,
            resume_argv: Some(vec![
                "kimi".to_string(),
                "--session".to_string(),
                cand.session_id,
            ]),
            meta: LiveSessionMeta {
                cli_version: cand
                    .state
                    .get("version")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                ..Default::default()
            },
        });
        if sessions.len() >= limit {
            break;
        }
    }

    sessions.sort_by(|a, b| {
        b.last_activity_at_ms
            .cmp(&a.last_activity_at_ms)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    Ok(sessions)
}
