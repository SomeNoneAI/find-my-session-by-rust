use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use super::store::is_listed_transcript;
use super::{ClaudeCodeAdapter, NAME, VARIANTS};
use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::live::{
    now_unix_ms, read_file_slice, tail_as_detail_log, truncate_single_line, LivePhase,
    LivePromptOption, LiveScanOptions, LiveSession, LiveSessionMeta, LiveSignal, LiveSignalKind,
};
use crate::util::parse_timestamp;

const DEFAULT_TAIL_BYTES: usize = 48 * 1024;
const MAX_TAIL_LINES: usize = 80;

fn permission_text_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)permission|权限|allow this|do you want|approve|批准|允许编辑|Bash\(|Write\(|Edit\(")
            .expect("permission regex")
    })
}

fn ask_tool_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)askuserquestion|ask_user|questionnaire").expect("ask regex"))
}

fn permission_tool_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)permission|ExitPlanMode").expect("perm tool regex"))
}

pub(super) fn encode_cwd(cwd: &str) -> String {
    cwd.chars()
        .map(|c| match c {
            '/' | ':' | '\\' | '.' => '-',
            other => other,
        })
        .collect()
}

fn content_blocks(message: Option<&Value>) -> Vec<&serde_json::Map<String, Value>> {
    let Some(msg) = message.and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(Value::Array(items)) = msg.get("content") else {
        return Vec::new();
    };
    items.iter().filter_map(Value::as_object).collect()
}

fn text_from_message(message: Option<&Value>) -> String {
    let Some(msg) = message.and_then(Value::as_object) else {
        return String::new();
    };
    match msg.get("content") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_object)
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn parse_ask_options(input: Option<&serde_json::Map<String, Value>>) -> Vec<LivePromptOption> {
    let Some(input) = input else {
        return Vec::new();
    };
    let mut options = Vec::new();
    if let Some(Value::Array(questions)) = input.get("questions") {
        for q in questions {
            let Some(opts) = q
                .as_object()
                .and_then(|obj| obj.get("options"))
                .and_then(Value::as_array)
            else {
                continue;
            };
            for opt in opts {
                let Some(o) = opt.as_object() else {
                    continue;
                };
                let idx = options.len() + 1;
                let label = o
                    .get("label")
                    .or_else(|| o.get("title"))
                    .or_else(|| o.get("text"))
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("Option {idx}"));
                let id = o
                    .get("id")
                    .or_else(|| o.get("value"))
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("opt-{idx}"));
                options.push(LivePromptOption {
                    id,
                    label,
                    primary: options.is_empty(),
                });
                if options.len() >= 6 {
                    return options;
                }
            }
        }
    }
    if options.is_empty() {
        if let Some(Value::Array(raw_opts)) = input.get("options") {
            for (i, opt) in raw_opts.iter().enumerate() {
                let Some(o) = opt.as_object() else {
                    continue;
                };
                let idx = i + 1;
                let label = o
                    .get("label")
                    .or_else(|| o.get("title"))
                    .or_else(|| o.get("text"))
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("Option {idx}"));
                let id = o
                    .get("id")
                    .or_else(|| o.get("value"))
                    .and_then(Value::as_str)
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("opt-{idx}"));
                options.push(LivePromptOption {
                    id,
                    label,
                    primary: i == 0,
                });
                if options.len() >= 6 {
                    break;
                }
            }
        }
    }
    options
}

pub(super) struct ParsedTail {
    pub signal: LiveSignal,
    pub unfinished: bool,
    pub phase: LivePhase,
    pub has_pending_approval: bool,
    pub last_activity_ms: i64,
}

pub(super) fn parse_transcript_tail(raw: &str) -> ParsedTail {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(MAX_TAIL_LINES);
    let mut records = Vec::new();
    let mut last_activity_ms = 0i64;
    for line in &lines[start..] {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            if let Some(ts) = obj.get("timestamp").and_then(parse_timestamp) {
                let ms = ts.timestamp_millis();
                if ms > last_activity_ms {
                    last_activity_ms = ms;
                }
            }
            records.push(obj);
        }
    }

    for (idx, rec) in records.iter().enumerate().rev() {
        let rtype = rec.get("type").and_then(Value::as_str).unwrap_or("");
        if rtype == "result" {
            let is_error = rec
                .get("is_error")
                .or_else(|| rec.get("isError"))
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || rec.get("subtype").and_then(Value::as_str) == Some("error");
            let summary = rec
                .get("result")
                .and_then(Value::as_str)
                .map(|s| truncate_single_line(s, 120))
                .filter(|s| !s.is_empty());
            if is_error {
                return ParsedTail {
                    signal: LiveSignal {
                        kind: LiveSignalKind::Error,
                        summary,
                        ..Default::default()
                    },
                    unfinished: true,
                    phase: LivePhase::Halted,
                    has_pending_approval: false,
                    last_activity_ms,
                };
            }
            return ParsedTail {
                signal: LiveSignal {
                    kind: LiveSignalKind::TurnComplete,
                    summary,
                    ..Default::default()
                },
                unfinished: false,
                phase: LivePhase::Done,
                has_pending_approval: false,
                last_activity_ms,
            };
        }

        if rtype == "assistant" {
            let blocks = content_blocks(rec.get("message"));
            let tool_uses: Vec<_> = blocks
                .iter()
                .filter(|b| {
                    b.get("type").and_then(Value::as_str) == Some("tool_use")
                        && b.get("name").and_then(Value::as_str).is_some()
                })
                .collect();
            for tool in tool_uses {
                let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
                let tool_id = tool.get("id").and_then(Value::as_str);
                let answered = records[idx + 1..].iter().any(|later| {
                    if later.get("type").and_then(Value::as_str) != Some("user") {
                        return false;
                    }
                    content_blocks(later.get("message")).iter().any(|b| {
                        b.get("type").and_then(Value::as_str) == Some("tool_result")
                            && tool_id.is_some()
                            && b.get("tool_use_id").and_then(Value::as_str) == tool_id
                    })
                });
                if answered {
                    continue;
                }
                if ask_tool_re().is_match(name) {
                    let input = tool.get("input").and_then(Value::as_object);
                    let question = input
                        .and_then(|i| i.get("question").or_else(|| i.get("prompt")))
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| truncate_single_line(s, 160))
                        .unwrap_or_else(|| {
                            let text = text_from_message(rec.get("message"));
                            if text.is_empty() {
                                "需要你做选择".to_string()
                            } else {
                                truncate_single_line(&text, 160)
                            }
                        });
                    return ParsedTail {
                        signal: LiveSignal {
                            kind: LiveSignalKind::AskUser,
                            question: Some(question),
                            options: parse_ask_options(input),
                            ..Default::default()
                        },
                        unfinished: true,
                        phase: LivePhase::Action,
                        has_pending_approval: false,
                        last_activity_ms,
                    };
                }
                if permission_tool_re().is_match(name) {
                    return ParsedTail {
                        signal: LiveSignal {
                            kind: LiveSignalKind::Approval,
                            tool_name: Some(name.to_string()),
                            message: Some(format!("权限请求：{name}")),
                            ..Default::default()
                        },
                        unfinished: true,
                        phase: LivePhase::Waiting,
                        has_pending_approval: true,
                        last_activity_ms,
                    };
                }
                return ParsedTail {
                    signal: LiveSignal {
                        kind: LiveSignalKind::ToolRunning,
                        tool_name: Some(name.to_string()),
                        ..Default::default()
                    },
                    unfinished: true,
                    phase: LivePhase::Running,
                    has_pending_approval: false,
                    last_activity_ms,
                };
            }

            let text = text_from_message(rec.get("message"));
            if !text.is_empty() {
                if permission_text_re().is_match(&text) {
                    return ParsedTail {
                        signal: LiveSignal {
                            kind: LiveSignalKind::Approval,
                            message: Some(truncate_single_line(&text, 120)),
                            ..Default::default()
                        },
                        unfinished: true,
                        phase: LivePhase::Waiting,
                        has_pending_approval: true,
                        last_activity_ms,
                    };
                }
                return ParsedTail {
                    signal: LiveSignal {
                        kind: LiveSignalKind::AssistantIdle,
                        summary: Some(truncate_single_line(&text, 120)),
                        ..Default::default()
                    },
                    unfinished: false,
                    phase: LivePhase::Done,
                    has_pending_approval: false,
                    last_activity_ms,
                };
            }
        }

        if rtype == "user" {
            let blocks = content_blocks(rec.get("message"));
            let has_tool_result = blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"));
            let text = text_from_message(rec.get("message"));
            if !text.is_empty() && !has_tool_result {
                return ParsedTail {
                    signal: LiveSignal {
                        kind: LiveSignalKind::UserPrompt,
                        summary: Some(truncate_single_line(&text, 120)),
                        ..Default::default()
                    },
                    unfinished: true,
                    phase: LivePhase::Running,
                    has_pending_approval: false,
                    last_activity_ms,
                };
            }
        }
    }

    ParsedTail {
        signal: LiveSignal::default(),
        unfinished: false,
        phase: LivePhase::Unknown,
        has_pending_approval: false,
        last_activity_ms,
    }
}

struct SessionEntryMeta {
    pid: i32,
    session_id: String,
    cwd: String,
    started_ms: i64,
    title: Option<String>,
    version: Option<String>,
}

fn read_pid_sessions(home: &Path) -> Vec<SessionEntryMeta> {
    let dir = home.join("sessions");
    if !dir.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.ends_with(".json") {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
            continue;
        };
        let Some(pid) = obj.get("pid").and_then(Value::as_i64).map(|v| v as i32) else {
            continue;
        };
        if pid <= 0 {
            continue;
        }
        let session_id = obj
            .get("sessionId")
            .or_else(|| obj.get("session_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if session_id.is_empty() || cwd.is_empty() {
            continue;
        }
        let started_ms = obj
            .get("startedAt")
            .and_then(parse_timestamp)
            .map(|d| d.timestamp_millis())
            .unwrap_or_else(now_unix_ms);
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let version = obj
            .get("version")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        out.push(SessionEntryMeta {
            pid,
            session_id,
            cwd,
            started_ms,
            title,
            version,
        });
    }
    out.sort_by(|a, b| b.started_ms.cmp(&a.started_ms));
    out
}

pub(super) fn live_scan(
    adapter: &ClaudeCodeAdapter,
    opts: &LiveScanOptions,
) -> FmsResult<Vec<LiveSession>> {
    let home = adapter.home();
    if !home.is_dir() {
        return Ok(Vec::new());
    }
    let limit = opts.max_sessions_per_harness.max(1);
    let mut sessions = Vec::new();
    let mut seen_ids = HashSet::new();

    for meta in read_pid_sessions(&home) {
        if !seen_ids.insert(meta.session_id.clone()) {
            continue;
        }
        let transcript = home
            .join("projects")
            .join(encode_cwd(&meta.cwd))
            .join(format!("{}.jsonl", meta.session_id));
        let tail = read_file_slice(&transcript, DEFAULT_TAIL_BYTES, true).unwrap_or_default();
        let parsed = parse_transcript_tail(&tail);
        let activity_ms = if parsed.last_activity_ms > 0 {
            parsed.last_activity_ms
        } else {
            meta.started_ms
        };
        let detail_log = if opts.include_detail_log {
            tail_as_detail_log(&tail, "", opts.detail_log_chars)
        } else {
            String::new()
        };
        let title = meta.title.unwrap_or_else(|| {
            if !meta.cwd.is_empty() {
                meta.cwd.clone()
            } else {
                meta.session_id.clone()
            }
        });
        sessions.push(LiveSession {
            harness: NAME.to_string(),
            session_id: meta.session_id.clone(),
            ref_id: String::new(),
            path: transcript.to_string_lossy().into_owned(),
            cwd: meta.cwd,
            title,
            variants: VARIANTS.to_string(),
            entrypoint: "cli".to_string(),
            form: "cli".to_string(),
            updated_at_ms: activity_ms,
            last_activity_at_ms: activity_ms,
            archived: false,
            unfinished: parsed.unfinished,
            signal: parsed.signal,
            phase: parsed.phase,
            has_pending_approval: parsed.has_pending_approval,
            pid: Some(meta.pid),
            detail_log,
            resume_argv: Some(vec![
                "claude".to_string(),
                "--resume".to_string(),
                meta.session_id,
            ]),
            meta: LiveSessionMeta {
                cli_version: meta.version,
                ..Default::default()
            },
        });
        if sessions.len() >= limit {
            return Ok(sessions);
        }
    }

    // Supplement with recent project transcripts that have no active PID file.
    if let Ok(paths) = adapter.iter_session_paths() {
        for path in paths.into_iter().take(limit.saturating_mul(2)) {
            if !is_listed_transcript(&path) {
                continue;
            }
            let Ok(summary) = adapter.summarize(&path) else {
                continue;
            };
            if !seen_ids.insert(summary.session_id.clone()) {
                continue;
            }
            let tail = read_file_slice(&path, 16 * 1024, true).unwrap_or_default();
            let parsed = parse_transcript_tail(&tail);
            let updated_ms = summary.updated.timestamp_millis();
            let (phase, unfinished, signal) = if parsed.signal.kind == LiveSignalKind::Error {
                (LivePhase::Halted, true, parsed.signal)
            } else {
                let summary_text = parsed.signal.summary.or_else(|| {
                    if summary.last_prompt.is_empty() {
                        None
                    } else {
                        Some(truncate_single_line(&summary.last_prompt, 120))
                    }
                });
                (
                    LivePhase::Done,
                    false,
                    LiveSignal {
                        kind: LiveSignalKind::TurnComplete,
                        summary: summary_text,
                        ..Default::default()
                    },
                )
            };
            let detail_log = if opts.include_detail_log && sessions.len() < 24 {
                tail_as_detail_log(&tail, "", opts.detail_log_chars)
            } else {
                String::new()
            };
            let resume_argv = adapter.resume_argv(&summary);
            sessions.push(LiveSession {
                harness: NAME.to_string(),
                session_id: summary.session_id,
                ref_id: summary.ref_id,
                path: summary.path.to_string_lossy().into_owned(),
                cwd: summary.cwd,
                title: summary.title,
                variants: summary.variants,
                entrypoint: summary.entrypoint.clone(),
                form: crate::live::form_label(&summary.entrypoint, NAME),
                updated_at_ms: updated_ms,
                last_activity_at_ms: updated_ms.max(parsed.last_activity_ms),
                archived: false,
                unfinished,
                signal,
                phase,
                has_pending_approval: false,
                pid: None,
                detail_log,
                resume_argv,
                meta: LiveSessionMeta {
                    cli_version: if summary.version.is_empty() {
                        None
                    } else {
                        Some(summary.version)
                    },
                    ..Default::default()
                },
            });
            if sessions.len() >= limit {
                break;
            }
        }
    }

    sessions.sort_by(|a, b| b.last_activity_at_ms.cmp(&a.last_activity_at_ms));
    sessions.truncate(limit);
    Ok(sessions)
}
