use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::store;
use super::{CodexAdapter, NAME, VARIANTS};
use crate::cache::{extract_wal_aware_stamp, FileStampCache};
use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::live::{
    is_credential_path, read_file_slice, tail_as_detail_log, truncate_single_line, LivePhase,
    LivePromptOption, LiveScanOptions, LiveSession, LiveSessionMeta, LiveSignal, LiveSignalKind,
};
use crate::sqlite_ro::open_readonly;
use crate::util::parse_timestamp;

const HEAD_BYTES: usize = 128 * 1024;
const TAIL_BYTES: usize = 16 * 1024;
const LIFECYCLE_CHUNK_BYTES: u64 = 512 * 1024;
const MAX_LIFECYCLE_SCAN_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TAIL_LINES: usize = 120;

#[derive(Debug, Clone)]
struct CodexThreadRow {
    id: String,
    title: String,
    name: String,
    cwd: String,
    rollout_path: String,
    source: String,
    thread_source: Option<String>,
    archived: bool,
    updated_at_ms: i64,
    preview: String,
    cli_version: Option<String>,
    originator: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LifecycleKind {
    Started,
    Complete,
    Aborted,
}

#[derive(Debug, Clone)]
pub(super) struct TurnLifecycle {
    pub kind: LifecycleKind,
    pub turn_id: Option<String>,
    pub timestamp_ms: Option<i64>,
}

fn thread_cache() -> &'static FileStampCache<Vec<CodexThreadRow>> {
    static CACHE: OnceLock<FileStampCache<Vec<CodexThreadRow>>> = OnceLock::new();
    CACHE.get_or_init(FileStampCache::with_default_capacity)
}

fn codex_sqlite_path(home: &Path) -> Option<PathBuf> {
    if let Ok(override_dir) = std::env::var("CODEX_SQLITE_HOME") {
        if !override_dir.is_empty() {
            let candidate = PathBuf::from(override_dir).join("state_5.sqlite");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    let primary = home.join("state_5.sqlite");
    if primary.is_file() {
        return Some(primary);
    }
    let nested = home.join("sqlite").join("state_5.sqlite");
    if nested.is_file() {
        return Some(nested);
    }
    None
}

fn query_threads(conn: &Connection, include_archived: bool, limit: usize) -> Vec<CodexThreadRow> {
    let archive_filter = if include_archived {
        ""
    } else {
        "WHERE (archived IS NULL OR archived = 0) "
    };
    let sql_with_originator = format!(
        "SELECT id, IFNULL(title,''), IFNULL(name,''), IFNULL(cwd,''), IFNULL(rollout_path,''), \
         IFNULL(source,''), IFNULL(thread_source,''), COALESCE(archived,0), \
         COALESCE(updated_at_ms,0), substr(IFNULL(preview,''), 1, 512), IFNULL(cli_version,''), \
         IFNULL(originator,'') \
         FROM threads {archive_filter}\
         ORDER BY updated_at_ms DESC, id DESC LIMIT ?1"
    );
    let sql_legacy = format!(
        "SELECT id, IFNULL(title,''), IFNULL(name,''), IFNULL(cwd,''), IFNULL(rollout_path,''), \
         IFNULL(source,''), IFNULL(thread_source,''), COALESCE(archived,0), \
         COALESCE(updated_at_ms,0), substr(IFNULL(preview,''), 1, 512), IFNULL(cli_version,'') \
         FROM threads {archive_filter}\
         ORDER BY updated_at_ms DESC, id DESC LIMIT ?1"
    );

    let (mut stmt, has_originator) = match conn.prepare(&sql_with_originator) {
        Ok(s) => (s, true),
        Err(_) => match conn.prepare(&sql_legacy) {
            Ok(s) => (s, false),
            Err(_) => return Vec::new(),
        },
    };
    let cap = i64::try_from(limit.max(80)).unwrap_or(80);
    let Ok(mapped) = stmt.query_map([cap], |row| {
        let id: String = row.get(0)?;
        let title: String = row.get(1)?;
        let name: String = row.get(2)?;
        let cwd: String = row.get(3)?;
        let rollout_path: String = row.get(4)?;
        let source: String = row.get(5)?;
        let ts_raw: String = row.get(6)?;
        let archived: i64 = row.get(7)?;
        let updated_at_ms: i64 = row.get(8)?;
        let preview: String = row.get(9)?;
        let cli_raw: String = row.get(10)?;
        let originator: String = if has_originator {
            row.get(11)?
        } else {
            String::new()
        };
        Ok(CodexThreadRow {
            id,
            title,
            name,
            cwd,
            rollout_path,
            source,
            thread_source: if ts_raw.is_empty() {
                None
            } else {
                Some(ts_raw)
            },
            archived: archived != 0,
            updated_at_ms,
            preview,
            cli_version: if cli_raw.is_empty() {
                None
            } else {
                Some(cli_raw)
            },
            originator,
        })
    }) else {
        return Vec::new();
    };
    mapped.flatten().collect()
}

fn load_cached_threads(
    db_path: &Path,
    include_archived: bool,
    limit: usize,
) -> Vec<CodexThreadRow> {
    let cache = thread_cache();
    let key = format!("{}:{}:{}", db_path.display(), include_archived, limit);
    let Ok(Some(stamp)) = extract_wal_aware_stamp(db_path) else {
        cache.remove(&key);
        return Vec::new();
    };
    if let Some(hit) = cache.get_if_fresh(&key, &stamp) {
        return hit;
    }
    let Ok(conn) = open_readonly(db_path, 300) else {
        return Vec::new();
    };
    let rows = query_threads(&conn, include_archived, limit);
    cache.insert(key, stamp, rows.clone());
    rows
}

fn is_candidate_row(row: &CodexThreadRow, include_archived: bool) -> bool {
    if !include_archived && row.archived {
        return false;
    }
    let source = row.source.trim().to_lowercase();
    if source.contains("subagent") {
        return false;
    }
    if let Some(ts) = row.thread_source.as_deref() {
        let lower = ts.trim().to_lowercase();
        if !lower.is_empty() && lower != "user" {
            return false;
        }
    }
    true
}

fn trim_ascii(b: &[u8]) -> &[u8] {
    let start = b
        .iter()
        .position(|c| !c.is_ascii_whitespace())
        .unwrap_or(b.len());
    let end = b
        .iter()
        .rposition(|c| !c.is_ascii_whitespace())
        .map(|i| i + 1)
        .unwrap_or(start)
        .max(start);
    b.get(start..end).unwrap_or(&[])
}

fn line_has_lifecycle_keyword(line: &[u8]) -> bool {
    const KEYS: [&[u8]; 3] = [b"task_started", b"task_complete", b"turn_aborted"];
    KEYS.iter().any(|k| line.windows(k.len()).any(|w| w == *k))
}

fn parse_lifecycle_line(line: &[u8]) -> Option<TurnLifecycle> {
    let value: Value = serde_json::from_slice(line).ok()?;
    if value.get("type").and_then(Value::as_str) != Some("event_msg") {
        return None;
    }
    let payload = value.get("payload")?;
    let ptype = payload.get("type").and_then(Value::as_str)?;
    let kind = match ptype {
        "task_started" => LifecycleKind::Started,
        "task_complete" => LifecycleKind::Complete,
        "turn_aborted" => LifecycleKind::Aborted,
        _ => return None,
    };
    let turn_id = payload
        .get("turn_id")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let timestamp_ms = value
        .get("timestamp")
        .and_then(parse_timestamp)
        .map(|dt| dt.timestamp_millis());
    Some(TurnLifecycle {
        kind,
        turn_id,
        timestamp_ms,
    })
}

/// Backward chunked scan for the latest `task_started` / `task_complete` / `turn_aborted` event.
/// Single turns with multi-MB tool output push `task_started` past a fixed tail window.
pub(super) fn read_last_codex_lifecycle(path: &Path) -> Option<TurnLifecycle> {
    if path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("zst"))
        || is_credential_path(path)
    {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }

    let mut end = len;
    let mut scanned = 0u64;
    let mut carry_head: Vec<u8> = Vec::new();
    while end > 0 && scanned < MAX_LIFECYCLE_SCAN_BYTES {
        let start = end.saturating_sub(LIFECYCLE_CHUNK_BYTES);
        let read_len = (end - start) as usize;
        let mut chunk = vec![0u8; read_len];
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut chunk).ok()?;
        scanned += end - start;

        let mut combined = chunk;
        combined.extend_from_slice(&carry_head);
        let segs: Vec<&[u8]> = combined.split(|b| *b == b'\n').collect();
        if start != 0 {
            carry_head = segs.first().map(|s| s.to_vec()).unwrap_or_default();
        }

        for (idx, line) in segs.iter().enumerate().rev() {
            if start != 0 && idx == 0 {
                continue;
            }
            let trimmed = trim_ascii(line);
            if trimmed.is_empty() || trimmed.len() > 4096 || !line_has_lifecycle_keyword(trimmed) {
                continue;
            }
            if let Some(found) = parse_lifecycle_line(trimmed) {
                return Some(found);
            }
        }
        end = start;
    }
    None
}

struct SessionHeadMeta {
    originator: String,
    source: String,
    cwd: String,
    cli_version: Option<String>,
}

fn parse_session_meta_head(raw: &str) -> Option<SessionHeadMeta> {
    for line in raw.lines().take(40) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) != Some("session_meta") {
            continue;
        }
        let payload = obj
            .get("payload")
            .and_then(Value::as_object)
            .unwrap_or(&obj);
        let originator = payload
            .get("originator")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let source = payload
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let cwd = payload
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let cli_version = payload
            .get("cli_version")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        return Some(SessionHeadMeta {
            originator,
            source,
            cwd,
            cli_version,
        });
    }
    None
}

fn is_non_tool_item_type(item_type: &str) -> bool {
    matches!(
        item_type.to_ascii_lowercase().as_str(),
        "agentmessage"
            | "reasoning"
            | "agentreasoning"
            | "plan"
            | "usermessage"
            | "systemmessage"
            | "message"
            | "developermessage"
            | "localshellcall"
    )
}

fn item_tool_name(item: &serde_json::Map<String, Value>) -> Option<String> {
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("");
    let lower = kind.to_ascii_lowercase();
    if lower.contains("commandexecution") {
        if let Some(cmd) = item.get("command").and_then(Value::as_array) {
            if let Some(last) = cmd.last().and_then(Value::as_str) {
                return Some(format!("exec:{}", truncate_single_line(last, 40)));
            }
        }
        return Some("CommandExecution".to_string());
    }
    if lower.contains("filechange") {
        return Some("FileChange".to_string());
    }
    if lower.contains("mcptoolcall") {
        return Some(
            item.get("name")
                .and_then(Value::as_str)
                .unwrap_or("MCP")
                .to_string(),
        );
    }
    if lower.contains("websearch") {
        return Some("WebSearch".to_string());
    }
    if kind.is_empty() {
        None
    } else {
        Some(kind.to_string())
    }
}

struct ParsedRollout {
    signal: LiveSignal,
    unfinished: bool,
    last_event_ms: i64,
    has_pending_approval: bool,
}

fn parse_rollout_tail(raw: &str) -> ParsedRollout {
    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(MAX_TAIL_LINES);
    let mut records = Vec::new();
    for line in &lines[start..] {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            records.push(obj);
        }
    }
    if records.is_empty() {
        return ParsedRollout {
            signal: LiveSignal::default(),
            unfinished: false,
            last_event_ms: 0,
            has_pending_approval: false,
        };
    }

    let mut started_turns = HashSet::new();
    let mut completed_turns = HashSet::new();
    let mut last_complete: Option<(Option<String>, Option<String>)> = None;
    let mut pending_calls: HashMap<String, String> = HashMap::new();
    let mut scanned_pending_tool: Option<String> = None;
    let mut approval: Option<LiveSignal> = None;
    let mut ask_user: Option<LiveSignal> = None;
    let mut last_event_ms = 0i64;

    for rec in &records {
        if let Some(ts) = rec.get("timestamp").and_then(parse_timestamp) {
            let ms = ts.timestamp_millis();
            if ms > last_event_ms {
                last_event_ms = ms;
            }
        }
        let rtype = rec.get("type").and_then(Value::as_str).unwrap_or("");
        let payload = rec.get("payload").and_then(Value::as_object).unwrap_or(rec);

        if rtype == "event_msg" {
            let pt = payload.get("type").and_then(Value::as_str).unwrap_or("");
            if pt == "task_started" {
                let tid = payload
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                if !tid.is_empty() {
                    started_turns.insert(tid);
                }
                approval = None;
                ask_user = None;
            } else if pt == "task_complete" {
                let tid = payload
                    .get("turn_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                approval = None;
                ask_user = None;
                pending_calls.clear();
                scanned_pending_tool = None;
                if !tid.is_empty() {
                    completed_turns.insert(tid.clone());
                }
                let msg = payload
                    .get("last_agent_message")
                    .and_then(Value::as_str)
                    .map(|s| truncate_single_line(s, 160))
                    .filter(|s| !s.is_empty());
                last_complete = Some((if tid.is_empty() { None } else { Some(tid) }, msg));
            } else if pt == "item_completed" {
                if let Some(item) = payload.get("item").and_then(Value::as_object) {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    let lower_type = item_type.to_ascii_lowercase();
                    let status = item
                        .get("status")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    if lower_type.contains("approval")
                        || lower_type.contains("permission")
                        || lower_type.contains("askuser")
                        || lower_type.contains("questionnaire")
                        || lower_type.contains("userinput")
                        || status == "pending_approval"
                        || status == "waiting_for_approval"
                    {
                        let msg = item
                            .get("message")
                            .or_else(|| item.get("reason"))
                            .and_then(Value::as_str)
                            .map(|s| truncate_single_line(s, 120))
                            .unwrap_or_else(|| {
                                format!(
                                    "权限请求：{}",
                                    if item_type.is_empty() {
                                        "approval"
                                    } else {
                                        item_type
                                    }
                                )
                            });
                        approval = Some(LiveSignal {
                            kind: LiveSignalKind::Approval,
                            message: Some(msg),
                            ..Default::default()
                        });
                    } else if !item_type.is_empty()
                        && !is_non_tool_item_type(item_type)
                        && !matches!(status.as_str(), "completed" | "failed" | "")
                    {
                        scanned_pending_tool = item_tool_name(item);
                    }
                }
            }
        } else if rtype == "response_item" {
            let pt = payload.get("type").and_then(Value::as_str).unwrap_or("");
            if pt == "custom_tool_call" || pt == "function_call" {
                let name = payload
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                let call_id = payload
                    .get("call_id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let key = if call_id.is_empty() {
                    format!("name:{name}")
                } else {
                    call_id
                };
                pending_calls.insert(key, name);
            } else if pt == "custom_tool_call_output" || pt == "function_call_output" {
                let call_id = payload.get("call_id").and_then(Value::as_str).unwrap_or("");
                if !call_id.is_empty() {
                    pending_calls.remove(call_id);
                } else if pending_calls.len() == 1 {
                    pending_calls.clear();
                }
            }
            let combined = format!(
                "{}{}",
                pt,
                payload.get("name").and_then(Value::as_str).unwrap_or("")
            )
            .to_ascii_lowercase();
            if combined.contains("ask_user")
                || combined.contains("questionnaire")
                || combined.contains("request_user")
            {
                let question = payload
                    .get("input")
                    .or_else(|| payload.get("question"))
                    .or_else(|| payload.get("prompt"))
                    .and_then(Value::as_str)
                    .map(|s| truncate_single_line(s, 160))
                    .unwrap_or_else(|| "需要你做选择".to_string());
                let mut options = Vec::new();
                if let Some(Value::Array(raw_opts)) = payload.get("options") {
                    for raw_opt in raw_opts {
                        let Some(o) = raw_opt.as_object() else {
                            continue;
                        };
                        if let (Some(id), Some(label)) = (
                            o.get("id").and_then(Value::as_str),
                            o.get("label").and_then(Value::as_str),
                        ) {
                            options.push(LivePromptOption {
                                id: id.to_string(),
                                label: label.to_string(),
                                primary: o.get("primary").and_then(Value::as_bool).unwrap_or(false),
                            });
                        }
                    }
                }
                ask_user = Some(LiveSignal {
                    kind: LiveSignalKind::AskUser,
                    question: Some(question),
                    options,
                    ..Default::default()
                });
            }
        }
    }

    if let Some(sig) = ask_user {
        return ParsedRollout {
            signal: sig,
            unfinished: true,
            last_event_ms,
            has_pending_approval: false,
        };
    }
    if let Some(sig) = approval {
        return ParsedRollout {
            signal: sig,
            unfinished: true,
            last_event_ms,
            has_pending_approval: true,
        };
    }

    let open_turn = started_turns
        .into_iter()
        .find(|id| !completed_turns.contains(id));
    let pending_tool = scanned_pending_tool.or_else(|| pending_calls.into_values().next());
    let unfinished = open_turn.is_some() || pending_tool.is_some();

    if unfinished {
        return ParsedRollout {
            signal: LiveSignal {
                kind: LiveSignalKind::ToolRunning,
                tool_name: pending_tool,
                turn_id: open_turn,
                ..Default::default()
            },
            unfinished: true,
            last_event_ms,
            has_pending_approval: false,
        };
    }

    if let Some((turn_id, summary)) = last_complete {
        return ParsedRollout {
            signal: LiveSignal {
                kind: LiveSignalKind::TurnComplete,
                turn_id,
                summary,
                ..Default::default()
            },
            unfinished: false,
            last_event_ms,
            has_pending_approval: false,
        };
    }

    ParsedRollout {
        signal: LiveSignal::default(),
        unfinished: false,
        last_event_ms,
        has_pending_approval: false,
    }
}

fn apply_lifecycle(mut parsed: ParsedRollout, lifecycle: Option<TurnLifecycle>) -> ParsedRollout {
    let Some(lc) = lifecycle else {
        return parsed;
    };
    if let Some(ts) = lc.timestamp_ms {
        parsed.last_event_ms = parsed.last_event_ms.max(ts);
    }
    match lc.kind {
        LifecycleKind::Started => {
            if matches!(
                parsed.signal.kind,
                LiveSignalKind::Approval | LiveSignalKind::AskUser
            ) {
                parsed.unfinished = true;
                return parsed;
            }
            let tool_name = if parsed.signal.kind == LiveSignalKind::ToolRunning {
                parsed.signal.tool_name
            } else {
                None
            };
            ParsedRollout {
                signal: LiveSignal {
                    kind: LiveSignalKind::ToolRunning,
                    tool_name,
                    turn_id: lc.turn_id,
                    ..Default::default()
                },
                unfinished: true,
                last_event_ms: parsed.last_event_ms,
                has_pending_approval: false,
            }
        }
        LifecycleKind::Complete | LifecycleKind::Aborted => {
            let summary = if parsed.signal.kind == LiveSignalKind::TurnComplete {
                parsed.signal.summary
            } else {
                None
            };
            ParsedRollout {
                signal: LiveSignal {
                    kind: LiveSignalKind::TurnComplete,
                    turn_id: lc.turn_id,
                    summary,
                    ..Default::default()
                },
                unfinished: false,
                last_event_ms: parsed.last_event_ms,
                has_pending_approval: false,
            }
        }
    }
}

fn form_for_codex(originator: &str, source: &str) -> String {
    let orig_lower = originator.trim().to_ascii_lowercase();
    let src_lower = source.trim().to_ascii_lowercase();
    if orig_lower.contains("desktop")
        || orig_lower.contains("ide")
        || orig_lower.starts_with("codex-web")
        || src_lower == "vscode"
    {
        "gui".to_string()
    } else {
        "cli".to_string()
    }
}

pub(super) fn live_scan(
    adapter: &CodexAdapter,
    opts: &LiveScanOptions,
) -> FmsResult<Vec<LiveSession>> {
    let home = adapter.home();
    if !home.is_dir() {
        return Ok(Vec::new());
    }
    let limit = opts.max_sessions_per_harness.max(1);

    let rows: Vec<CodexThreadRow> = if let Some(db_path) = codex_sqlite_path(&home) {
        load_cached_threads(&db_path, opts.include_archived, limit)
            .into_iter()
            .filter(|r| is_candidate_row(r, opts.include_archived))
            .take(limit)
            .collect()
    } else {
        let mut fallback = Vec::new();
        for path in store::list_session_paths()
            .into_iter()
            .take(limit.saturating_mul(2))
        {
            let Ok(summary) = adapter.summarize(&path) else {
                continue;
            };
            if !opts.include_archived && summary.archived {
                continue;
            }
            fallback.push(CodexThreadRow {
                id: summary.session_id,
                title: summary.title,
                name: String::new(),
                cwd: summary.cwd,
                rollout_path: summary.path.to_string_lossy().into_owned(),
                source: summary.entrypoint.clone(),
                thread_source: None,
                archived: summary.archived,
                updated_at_ms: summary.updated.timestamp_millis(),
                preview: summary.last_prompt,
                cli_version: if summary.version.is_empty() {
                    None
                } else {
                    Some(summary.version)
                },
                originator: if summary.entrypoint == "desktop" {
                    "Codex Desktop".to_string()
                } else {
                    summary.entrypoint
                },
            });
            if fallback.len() >= limit {
                break;
            }
        }
        fallback
    };

    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        let rollout = PathBuf::from(&row.rollout_path);
        let is_zst = rollout
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("zst"));

        let mut originator = row.originator.clone();
        let mut source = row.source.clone();
        let mut cwd = row.cwd.clone();
        let mut cli_version = row.cli_version.clone();

        let tail = if !row.rollout_path.is_empty() && !is_zst && rollout.is_file() {
            if originator.is_empty() || cwd.is_empty() {
                let head = read_file_slice(&rollout, HEAD_BYTES, false).unwrap_or_default();
                if let Some(meta) = parse_session_meta_head(&head) {
                    if originator.is_empty() {
                        originator = meta.originator;
                    }
                    if source.is_empty() {
                        source = meta.source;
                    }
                    if cwd.is_empty() {
                        cwd = meta.cwd;
                    }
                    if cli_version.is_none() {
                        cli_version = meta.cli_version;
                    }
                }
            }
            read_file_slice(&rollout, TAIL_BYTES, true).unwrap_or_default()
        } else {
            String::new()
        };

        let lifecycle = if !row.rollout_path.is_empty() && !is_zst && rollout.is_file() {
            read_last_codex_lifecycle(&rollout)
        } else {
            None
        };

        let parsed = apply_lifecycle(parse_rollout_tail(&tail), lifecycle);
        let activity_ms = row.updated_at_ms.max(parsed.last_event_ms);
        let title = {
            let preferred = if !row.name.trim().is_empty() {
                row.name.trim()
            } else if !row.title.trim().is_empty() {
                row.title.trim()
            } else if !row.preview.trim().is_empty() {
                row.preview.trim()
            } else {
                &row.id
            };
            truncate_single_line(preferred, 120)
        };

        let phase = match parsed.signal.kind {
            LiveSignalKind::AskUser => LivePhase::Action,
            LiveSignalKind::Approval => LivePhase::Waiting,
            _ if parsed.unfinished || parsed.signal.kind == LiveSignalKind::ToolRunning => {
                LivePhase::Running
            }
            _ => LivePhase::Done,
        };

        let form = form_for_codex(&originator, &source);
        let entrypoint = if form == "gui" { "desktop" } else { "cli" }.to_string();
        let detail_log = if opts.include_detail_log {
            tail_as_detail_log(&tail, "", opts.detail_log_chars)
        } else {
            String::new()
        };

        sessions.push(LiveSession {
            harness: NAME.to_string(),
            session_id: row.id.clone(),
            ref_id: String::new(),
            path: row.rollout_path,
            cwd,
            title,
            variants: VARIANTS.to_string(),
            entrypoint,
            form,
            updated_at_ms: row.updated_at_ms,
            last_activity_at_ms: activity_ms,
            archived: row.archived,
            unfinished: parsed.unfinished,
            signal: parsed.signal,
            phase,
            has_pending_approval: parsed.has_pending_approval,
            pid: None,
            detail_log,
            resume_argv: Some(vec!["codex".to_string(), "resume".to_string(), row.id]),
            meta: LiveSessionMeta {
                originator: if originator.is_empty() {
                    None
                } else {
                    Some(originator)
                },
                cli_version,
                ..Default::default()
            },
        });
    }

    sessions.sort_by(|a, b| b.last_activity_at_ms.cmp(&a.last_activity_at_ms));
    Ok(sessions)
}
