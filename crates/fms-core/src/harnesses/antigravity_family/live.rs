use regex::Regex;
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::db::snapshot as fms_db_snapshot;
use super::{parser, store, FamilyConfig};
use crate::cache::{extract_wal_aware_stamp, FileStampCache};
use crate::error::FmsResult;
use crate::live::{
    read_file_slice, tail_as_detail_log, truncate_single_line, LivePhase, LiveScanOptions,
    LiveSession, LiveSessionMeta, LiveSignal, LiveSignalKind,
};
use crate::sqlite_ro::open_readonly;

const OPEN_TIMEOUT_MS: u64 = 300;
const DEEP_STEP_LIMIT: usize = 24;
const ANNOTATION_BYTES: usize = 16 * 1024;
const TRANSCRIPT_TAIL_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
struct SummaryRecord {
    id: String,
    db_path: PathBuf,
    title: String,
    preview: String,
    cwd: String,
    step_count: i64,
    updated_at_ms: i64,
    run_status: Option<String>,
    not_fully_idle: bool,
    killed: bool,
    nested: bool,
    archived: bool,
    last_step_type: Option<i64>,
    last_step_status: Option<i64>,
    last_step_has_permissions: bool,
    last_step_has_error: bool,
}

#[derive(Debug, Clone)]
struct StepEnrich {
    last_step_type: Option<i64>,
    last_step_status: Option<i64>,
    last_step_has_permissions: bool,
    last_step_has_error: bool,
    step_count: i64,
}

fn summary_live_cache() -> &'static FileStampCache<Vec<SummaryRecord>> {
    static CACHE: OnceLock<FileStampCache<Vec<SummaryRecord>>> = OnceLock::new();
    CACHE.get_or_init(FileStampCache::with_default_capacity)
}

fn step_enrich_cache() -> &'static FileStampCache<Option<StepEnrich>> {
    static CACHE: OnceLock<FileStampCache<Option<StepEnrich>>> = OnceLock::new();
    CACHE.get_or_init(FileStampCache::with_default_capacity)
}

fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return HashSet::new();
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return HashSet::new();
    };
    rows.flatten().collect()
}

fn sql_str(val: Option<&SqlValue>) -> String {
    match val {
        Some(SqlValue::Text(s)) => s.clone(),
        Some(SqlValue::Integer(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn sql_i64(val: Option<&SqlValue>) -> i64 {
    match val {
        Some(SqlValue::Integer(n)) => *n,
        Some(SqlValue::Real(n)) if n.is_finite() => *n as i64,
        Some(SqlValue::Text(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn sql_ts_ms(val: Option<&SqlValue>) -> Option<i64> {
    match val {
        Some(SqlValue::Text(s)) => {
            crate::util::parse_timestamp_str(s).map(|d| d.timestamp_millis())
        }
        Some(SqlValue::Integer(n)) => {
            crate::util::parse_timestamp_num(*n as f64).map(|d| d.timestamp_millis())
        }
        Some(SqlValue::Real(n)) => {
            crate::util::parse_timestamp_num(*n).map(|d| d.timestamp_millis())
        }
        _ => None,
    }
}

fn read_summary_records(
    summary_db: &Path,
    config: FamilyConfig,
    home: &Path,
) -> Vec<SummaryRecord> {
    let key = format!("{}:{}", config.name, summary_db.display());
    let Ok(Some(stamp)) = extract_wal_aware_stamp(summary_db) else {
        summary_live_cache().remove(&key);
        return Vec::new();
    };
    if let Some(hit) = summary_live_cache().get_if_fresh(&key, &stamp) {
        return hit;
    }
    let Ok(conn) = open_readonly(summary_db, OPEN_TIMEOUT_MS) else {
        return Vec::new();
    };

    let fts_snap = fms_db_snapshot(summary_db, config.archive_source);
    let cols = table_columns(&conn, "conversation_summaries");
    if !cols.contains("conversation_id") {
        return Vec::new();
    }
    let wanted = [
        "conversation_id",
        "title",
        "preview",
        "step_count",
        "last_modified_time",
        "workspace_uris",
        "status",
        "not_fully_idle",
        "killed",
        "parent_conversation_id",
        "nesting_depth",
        "app_data_dir",
    ];
    let selected: Vec<&str> = wanted
        .iter()
        .copied()
        .filter(|c| cols.contains(*c))
        .collect();
    let order = if cols.contains("last_modified_time") {
        " ORDER BY last_modified_time DESC LIMIT 200"
    } else {
        " LIMIT 200"
    };
    let sql = format!(
        "SELECT {} FROM conversation_summaries{order}",
        selected.join(", ")
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let Ok(mut query) = stmt.query([]) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    while let Ok(Some(row)) = query.next() {
        let mut map = std::collections::HashMap::new();
        for (i, col) in selected.iter().enumerate() {
            if let Ok(val) = row.get::<_, SqlValue>(i) {
                map.insert(*col, val);
            }
        }
        let id = sql_str(map.get("conversation_id"));
        if id.is_empty() {
            continue;
        }
        if cols.contains("app_data_dir") {
            let app_dir = sql_str(map.get("app_data_dir"));
            if config.name == "antigravity" && !app_dir.is_empty() && app_dir != "antigravity" {
                continue;
            }
            if config.name == "antigravity-cli"
                && !app_dir.is_empty()
                && app_dir != "antigravity-cli"
            {
                continue;
            }
        }
        let parent_id = sql_str(map.get("parent_conversation_id"));
        let depth = sql_i64(map.get("nesting_depth"));
        let nested = parser::is_nested(
            if cols.contains("nesting_depth") {
                Some(depth)
            } else {
                None
            },
            &parent_id,
        );
        let db_path = home.join("conversations").join(format!("{id}.db"));
        let updated_at_ms = sql_ts_ms(map.get("last_modified_time"))
            .or_else(|| {
                extract_wal_aware_stamp(&db_path)
                    .ok()
                    .flatten()
                    .map(|s| s.effective_mtime_ms())
            })
            .unwrap_or(0);
        let status_str = sql_str(map.get("status"));
        let cwd = parser::workspace_cwd(&sql_str(map.get("workspace_uris")));
        let archived = fts_snap.archived.contains(&id);

        out.push(SummaryRecord {
            id,
            db_path,
            title: sql_str(map.get("title")),
            preview: sql_str(map.get("preview")),
            cwd,
            step_count: sql_i64(map.get("step_count")),
            updated_at_ms,
            run_status: if status_str.is_empty() {
                None
            } else {
                Some(status_str)
            },
            not_fully_idle: sql_i64(map.get("not_fully_idle")) != 0,
            killed: sql_i64(map.get("killed")) != 0,
            nested,
            archived,
            last_step_type: None,
            last_step_status: None,
            last_step_has_permissions: false,
            last_step_has_error: false,
        });
    }

    summary_live_cache().insert(key, stamp, out.clone());
    out
}

fn enrich_single_db(db_path: &Path) -> Option<StepEnrich> {
    if !db_path.is_file() {
        return None;
    }
    let stamp = extract_wal_aware_stamp(db_path).ok().flatten()?;
    let key = stamp.path.clone();
    if let Some(hit) = step_enrich_cache().get_if_fresh(&key, &stamp) {
        return hit;
    }
    let conn = open_readonly(db_path, OPEN_TIMEOUT_MS).ok()?;
    let parent_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM parent_references", [], |r| r.get(0))
        .unwrap_or(0);
    if parent_count > 0 {
        step_enrich_cache().insert(key, stamp, None);
        return None;
    }
    let step_sql = "SELECT IFNULL(step_type,-1), IFNULL(status,-1), \
                    length(IFNULL(permissions, X'')), length(IFNULL(error_details, X'')), \
                    (SELECT COUNT(*) FROM steps) \
                    FROM steps ORDER BY idx DESC LIMIT 1";
    let res = match conn.query_row(step_sql, [], |r| {
        let st: i64 = r.get(0)?;
        let ss: i64 = r.get(1)?;
        let perm_len: i64 = r.get(2)?;
        let err_len: i64 = r.get(3)?;
        let count: i64 = r.get(4)?;
        Ok(StepEnrich {
            last_step_type: (st >= 0).then_some(st),
            last_step_status: (ss >= 0).then_some(ss),
            last_step_has_permissions: perm_len > 0,
            last_step_has_error: err_len > 0,
            step_count: count,
        })
    }) {
        Ok(e) => Some(e),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(StepEnrich {
            last_step_type: None,
            last_step_status: None,
            last_step_has_permissions: false,
            last_step_has_error: false,
            step_count: 0,
        }),
        Err(_) => None,
    };
    if res.is_some() {
        step_enrich_cache().insert(key, stamp, res.clone());
    }
    res
}

fn is_toolish_step_type(step_type: Option<i64>) -> bool {
    let Some(st) = step_type else {
        return false;
    };
    // Conversational / bookkeeping step types
    !matches!(st, 14 | 15 | 23 | 90 | 98 | 101)
}

fn tool_name_for_step(step_type: Option<i64>) -> Option<String> {
    let st = step_type?;
    match st {
        5 => Some("RunCommand".to_string()),
        8 => Some("ViewFile".to_string()),
        10 => Some("ListDirectory".to_string()),
        12 => Some("GrepSearch".to_string()),
        18 => Some("CodeAction".to_string()),
        28 => Some("MCP".to_string()),
        99 => Some("Generic".to_string()),
        _ if is_toolish_step_type(Some(st)) => Some(format!("step:{st}")),
        _ => None,
    }
}

fn parse_annotation_title(raw: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"title\s*:\s*"((?:\\.|[^"\\])*)""#).unwrap());
    let caps = re.captures(raw)?;
    let inner = caps.get(1)?.as_str();
    let unescaped = inner
        .replace("\\n", "\n")
        .replace("\\\"", "\"")
        .replace("\\\\", "\\");
    let trimmed = unescaped.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn extract_transcript_text(obj: &serde_json::Map<String, Value>) -> String {
    for key in [
        "text",
        "content",
        "message",
        "user_input",
        "query",
        "response",
    ] {
        if let Some(Value::String(s)) = obj.get(key) {
            if !s.trim().is_empty() {
                return s.clone();
            }
        }
    }
    if let Some(Value::Object(payload)) = obj.get("payload") {
        return extract_transcript_text(payload);
    }
    String::new()
}

fn first_user_input_from_transcript(raw: &str) -> Option<String> {
    for line in raw.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let kind = obj
            .get("kind")
            .or_else(|| obj.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        if kind != "USER_INPUT" && kind != "USER" {
            continue;
        }
        let text = extract_transcript_text(&obj);
        if !text.trim().is_empty() {
            return Some(truncate_single_line(&text, 80));
        }
    }
    None
}

fn parse_transcript_tail_signal(raw: &str) -> Option<(LiveSignal, bool)> {
    static ASK_RE: OnceLock<Regex> = OnceLock::new();
    static PERM_RE: OnceLock<Regex> = OnceLock::new();
    let ask_re = ASK_RE.get_or_init(|| {
        Regex::new(r"(?i)ask.?user|questionnaire|需要你|请选择|which option|choose one|要你做选择")
            .unwrap()
    });
    let perm_re = PERM_RE.get_or_init(|| {
        Regex::new(r"(?i)permission|approval|approve|批准|允许|needs.?user|等待确认|grant").unwrap()
    });

    let lines: Vec<&str> = raw
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(80);
    let mut records = Vec::new();
    for line in &lines[start..] {
        if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
            records.push(obj);
        }
    }
    for rec in records.iter().rev() {
        let kind = rec
            .get("kind")
            .or_else(|| rec.get("type"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let text = extract_transcript_text(rec);
        let blob = format!("{kind} {text}");
        if ask_re.is_match(&blob) {
            let q = if text.trim().is_empty() {
                "需要你做选择".to_string()
            } else {
                truncate_single_line(&text, 160)
            };
            return Some((
                LiveSignal {
                    kind: LiveSignalKind::AskUser,
                    question: Some(q),
                    ..Default::default()
                },
                true,
            ));
        }
        if perm_re.is_match(&blob) {
            let msg = if text.trim().is_empty() {
                "权限请求".to_string()
            } else {
                truncate_single_line(&text, 160)
            };
            return Some((
                LiveSignal {
                    kind: LiveSignalKind::Approval,
                    message: Some(msg),
                    ..Default::default()
                },
                true,
            ));
        }
    }
    None
}

fn short_uuid_label(id: &str) -> String {
    let cleaned: String = id.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if cleaned.len() >= 8 {
        cleaned.chars().take(8).collect()
    } else {
        id.chars().take(8).collect()
    }
}

pub(super) fn live_scan(
    config: FamilyConfig,
    opts: &LiveScanOptions,
) -> FmsResult<Vec<LiveSession>> {
    let home = store::home_path(config);
    if !home.is_dir() {
        return Ok(Vec::new());
    }
    let limit = opts.max_sessions_per_harness.max(1);
    let summary_db = store::summary_db(config);

    let mut rows = if summary_db.is_file() {
        read_summary_records(&summary_db, config, &home)
    } else {
        let conv_dir = store::conversations_root(config);
        let mut fallback = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&conv_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file() || path.extension().and_then(|e| e.to_str()) != Some("db") {
                    continue;
                }
                let id = path
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let updated_at_ms = extract_wal_aware_stamp(&path)
                    .ok()
                    .flatten()
                    .map(|s| s.effective_mtime_ms())
                    .unwrap_or(0);
                fallback.push(SummaryRecord {
                    id,
                    db_path: path,
                    title: String::new(),
                    preview: String::new(),
                    cwd: String::new(),
                    step_count: 0,
                    updated_at_ms,
                    run_status: None,
                    not_fully_idle: false,
                    killed: false,
                    nested: false,
                    archived: false,
                    last_step_type: None,
                    last_step_status: None,
                    last_step_has_permissions: false,
                    last_step_has_error: false,
                });
            }
        }
        fallback
    };

    rows.retain(|r| !r.nested && (opts.include_archived || !r.archived));
    rows.sort_by(|a, b| {
        b.updated_at_ms
            .cmp(&a.updated_at_ms)
            .then_with(|| a.id.cmp(&b.id))
    });
    rows.truncate(limit);

    // Best-effort step enrichment for top 24 sessions
    for row in rows.iter_mut().take(DEEP_STEP_LIMIT) {
        if let Some(enriched) = enrich_single_db(&row.db_path) {
            row.last_step_type = enriched.last_step_type;
            row.last_step_status = enriched.last_step_status;
            row.last_step_has_permissions = enriched.last_step_has_permissions;
            row.last_step_has_error = enriched.last_step_has_error;
            if enriched.step_count > 0 {
                row.step_count = enriched.step_count;
            }
        }
    }

    let mut sessions = Vec::with_capacity(rows.len());
    for row in rows {
        let summary_confirms_idle =
            !row.not_fully_idle && row.run_status.as_deref() == Some("CASCADE_RUN_STATUS_IDLE");
        let skip_text_reads = summary_confirms_idle && !row.title.trim().is_empty();

        let (annotation_text, transcript_tail) = if skip_text_reads {
            (String::new(), String::new())
        } else {
            let anno_path = home.join("annotations").join(format!("{}.pbtxt", row.id));
            let anno = read_file_slice(&anno_path, ANNOTATION_BYTES, false).unwrap_or_default();
            let transcript = store::transcript_file(config, &row.id)
                .map(|(p, _)| read_file_slice(&p, TRANSCRIPT_TAIL_BYTES, true).unwrap_or_default())
                .unwrap_or_default();
            (anno, transcript)
        };

        let title = if !row.title.trim().is_empty() {
            truncate_single_line(&row.title, 120)
        } else if let Some(t) = parse_annotation_title(&annotation_text) {
            truncate_single_line(&t, 120)
        } else if let Some(t) = first_user_input_from_transcript(&transcript_tail) {
            t
        } else {
            short_uuid_label(&row.id)
        };

        // Determine signal from steps or summary fallback
        let (mut signal, mut unfinished) = if row.last_step_has_permissions {
            (
                LiveSignal {
                    kind: LiveSignalKind::Approval,
                    message: Some(String::new()),
                    ..Default::default()
                },
                true,
            )
        } else if row.last_step_has_error || matches!(row.last_step_status, Some(4) | Some(5)) {
            (
                LiveSignal {
                    kind: LiveSignalKind::Error,
                    ..Default::default()
                },
                true,
            )
        } else if row.last_step_type.is_none() && row.last_step_status.is_none() {
            if row.killed {
                (
                    LiveSignal {
                        kind: LiveSignalKind::Error,
                        ..Default::default()
                    },
                    true,
                )
            } else if row.not_fully_idle {
                (
                    LiveSignal {
                        kind: LiveSignalKind::ToolRunning,
                        ..Default::default()
                    },
                    true,
                )
            } else if row.run_status.as_deref() == Some("CASCADE_RUN_STATUS_IDLE") {
                (
                    LiveSignal {
                        kind: LiveSignalKind::TurnComplete,
                        summary: if row.preview.trim().is_empty() {
                            None
                        } else {
                            Some(truncate_single_line(&row.preview, 120))
                        },
                        ..Default::default()
                    },
                    false,
                )
            } else {
                (LiveSignal::default(), false)
            }
        } else {
            let pending = matches!(row.last_step_status, None | Some(1));
            let toolish = is_toolish_step_type(row.last_step_type);
            if (pending && (toolish || matches!(row.last_step_type, Some(14) | Some(15))))
                || (toolish && row.last_step_status != Some(3))
            {
                (
                    LiveSignal {
                        kind: LiveSignalKind::ToolRunning,
                        tool_name: tool_name_for_step(row.last_step_type),
                        ..Default::default()
                    },
                    true,
                )
            } else if row.last_step_status == Some(3) {
                (
                    LiveSignal {
                        kind: LiveSignalKind::TurnComplete,
                        summary: if row.preview.trim().is_empty() {
                            None
                        } else {
                            Some(truncate_single_line(&row.preview, 120))
                        },
                        ..Default::default()
                    },
                    false,
                )
            } else {
                (LiveSignal::default(), false)
            }
        };

        let active_tool_in_flight = signal.kind == LiveSignalKind::ToolRunning
            && signal
                .tool_name
                .as_deref()
                .is_some_and(|n| !n.trim().is_empty());
        if !active_tool_in_flight && !summary_confirms_idle {
            if let Some((tx_sig, tx_unfinished)) = parse_transcript_tail_signal(&transcript_tail) {
                signal = tx_sig;
                unfinished = tx_unfinished;
            }
        }

        let has_pending_approval = signal.kind == LiveSignalKind::Approval;
        let phase = match signal.kind {
            LiveSignalKind::AskUser => LivePhase::Action,
            LiveSignalKind::Approval => LivePhase::Waiting,
            LiveSignalKind::Error => LivePhase::Halted,
            LiveSignalKind::ToolRunning => LivePhase::Running,
            _ if unfinished => LivePhase::Running,
            _ => LivePhase::Done,
        };

        let detail_log = if opts.include_detail_log {
            let tail_part = tail_as_detail_log(&transcript_tail, "（无 transcript 尾部）", 3200);
            let step_type_s = row
                .last_step_type
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into());
            let step_status_s = row
                .last_step_status
                .map(|v| v.to_string())
                .unwrap_or_else(|| "null".into());
            let full = format!(
                "db: {}\n\nsteps: count={} lastType={} lastStatus={}\n\n{}",
                row.db_path.display(),
                row.step_count,
                step_type_s,
                step_status_s,
                tail_part
            );
            tail_as_detail_log(&full, "", opts.detail_log_chars)
        } else {
            String::new()
        };

        let form = if config.name == "antigravity-cli" {
            "cli"
        } else {
            "gui"
        }
        .to_string();

        sessions.push(LiveSession {
            harness: config.name.to_string(),
            session_id: row.id,
            ref_id: String::new(),
            path: row.db_path.to_string_lossy().into_owned(),
            cwd: row.cwd,
            title,
            variants: config.variants.to_string(),
            entrypoint: config.entrypoint_label.to_string(),
            form,
            updated_at_ms: row.updated_at_ms,
            last_activity_at_ms: row.updated_at_ms,
            archived: row.archived,
            unfinished,
            signal,
            phase,
            has_pending_approval,
            pid: None,
            detail_log,
            resume_argv: None,
            meta: LiveSessionMeta {
                run_status: row.run_status,
                not_fully_idle: row.not_fully_idle,
                killed: row.killed,
                originator: None,
                cli_version: None,
            },
        });
    }

    Ok(sessions)
}
