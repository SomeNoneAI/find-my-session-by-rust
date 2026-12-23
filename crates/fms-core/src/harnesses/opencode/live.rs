use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::OnceLock;

use super::db::{open, session_table_name};
use super::store::{db_path, display_id, virtual_path};
use super::{NAME, VARIANTS};
use crate::cache::{extract_wal_aware_stamp, FileStampCache};
use crate::error::FmsResult;
use crate::live::{
    tail_as_detail_log, truncate_single_line, LivePhase, LiveScanOptions, LiveSession,
    LiveSessionMeta, LiveSignal, LiveSignalKind,
};
use crate::util::load_json_object;

const RECENT_MESSAGE_INSPECT_LIMIT: usize = 24;

#[derive(Debug, Clone)]
struct OpenCodeRow {
    raw_id: String,
    directory: String,
    title: String,
    version: String,
    updated_ms: i64,
    archived: bool,
}

fn row_cache() -> &'static FileStampCache<Vec<OpenCodeRow>> {
    static CACHE: OnceLock<FileStampCache<Vec<OpenCodeRow>>> = OnceLock::new();
    CACHE.get_or_init(FileStampCache::with_default_capacity)
}

fn sql_string(val: &SqlValue) -> String {
    match val {
        SqlValue::Text(s) => s.clone(),
        SqlValue::Integer(n) => n.to_string(),
        SqlValue::Real(n) => n.to_string(),
        _ => String::new(),
    }
}

fn sql_i64(val: &SqlValue) -> i64 {
    match val {
        SqlValue::Integer(n) => *n,
        SqlValue::Real(n) if n.is_finite() => *n as i64,
        SqlValue::Text(s) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn sql_archived(val: &SqlValue) -> bool {
    match val {
        SqlValue::Null => false,
        SqlValue::Integer(0) => false,
        SqlValue::Real(n) if *n == 0.0 => false,
        SqlValue::Text(s) if s.is_empty() => false,
        _ => true,
    }
}

fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let sql = format!("PRAGMA table_info(\"{}\")", table.replace('"', "\"\""));
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return HashSet::new();
    };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) else {
        return HashSet::new();
    };
    rows.flatten().collect()
}

fn query_recent_rows(conn: &Connection, include_archived: bool, limit: usize) -> Vec<OpenCodeRow> {
    let Ok(Some(table)) = session_table_name(conn) else {
        return Vec::new();
    };
    let cols = table_columns(conn, &table);
    let has_archived = cols.contains("time_archived");
    let has_updated = cols.contains("time_updated");
    let has_version = cols.contains("version");
    let has_title = cols.contains("title");

    let archive_clause = if !include_archived && has_archived {
        " AND time_archived IS NULL"
    } else {
        ""
    };
    let order = if has_updated {
        "time_updated DESC"
    } else {
        "id DESC"
    };
    let title_sel = if has_title { "IFNULL(title,'')" } else { "''" };
    let ver_sel = if has_version {
        "IFNULL(version,'')"
    } else {
        "''"
    };
    let upd_sel = if has_updated {
        "COALESCE(time_updated,0)"
    } else {
        "0"
    };
    let arch_sel = if has_archived {
        "time_archived"
    } else {
        "NULL"
    };

    let sql = format!(
        "SELECT id, IFNULL(directory,''), {title_sel}, {ver_sel}, {upd_sel}, {arch_sel} \
         FROM \"{}\" WHERE parent_id IS NULL{archive_clause} ORDER BY {order} LIMIT ?1",
        table.replace('"', "\"\"")
    );
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return Vec::new();
    };
    let cap = i64::try_from(limit.max(1)).unwrap_or(80);
    let Ok(mapped) = stmt.query_map(params![cap], |r| {
        let id_val: SqlValue = r.get(0)?;
        let dir_val: SqlValue = r.get(1)?;
        let title_val: SqlValue = r.get(2)?;
        let ver_val: SqlValue = r.get(3)?;
        let upd_val: SqlValue = r.get(4)?;
        let arch_val: SqlValue = r.get(5)?;
        Ok(OpenCodeRow {
            raw_id: sql_string(&id_val),
            directory: sql_string(&dir_val),
            title: sql_string(&title_val),
            version: sql_string(&ver_val),
            updated_ms: sql_i64(&upd_val),
            archived: sql_archived(&arch_val),
        })
    }) else {
        return Vec::new();
    };
    mapped.flatten().filter(|r| !r.raw_id.is_empty()).collect()
}

fn inspect_latest_session_signal(
    conn: &Connection,
    raw_id: &str,
    include_detail: bool,
    detail_chars: usize,
) -> (LiveSignal, bool, LivePhase, String) {
    let sql = "SELECT id, data FROM message WHERE session_id = ?1 ORDER BY time_created DESC, id DESC LIMIT 1";
    let Ok((msg_id, msg_data_raw)) = conn.query_row(sql, params![raw_id], |r| {
        let id: SqlValue = r.get(0)?;
        let data: SqlValue = r.get(1)?;
        Ok((sql_string(&id), sql_string(&data)))
    }) else {
        return (LiveSignal::default(), false, LivePhase::Done, String::new());
    };

    let msg_obj = load_json_object(msg_data_raw.as_bytes()).unwrap_or_default();
    let role = msg_obj
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    // Check latest parts for that message
    let mut parts_text = Vec::new();
    let mut running_tool: Option<String> = None;
    let mut ask_question: Option<String> = None;
    if let Ok(mut stmt) = conn.prepare(
        "SELECT data FROM part WHERE session_id = ?1 AND message_id = ?2 ORDER BY time_created ASC, id ASC",
    ) {
        if let Ok(rows) = stmt.query_map(params![raw_id, msg_id], |r| r.get::<_, SqlValue>(0)) {
            for val in rows.flatten() {
                let raw = sql_string(&val);
                let Some(part) = load_json_object(raw.as_bytes()) else {
                    continue;
                };
                let ptype = part.get("type").and_then(Value::as_str).unwrap_or("");
                if ptype == "tool" {
                    let tool_name = part
                        .get("tool")
                        .or_else(|| part.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or("tool")
                        .to_string();
                    let status = part
                        .get("state")
                        .and_then(Value::as_object)
                        .and_then(|s| s.get("status"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if matches!(status, "pending" | "running") {
                        if tool_name.eq_ignore_ascii_case("question") {
                            ask_question = Some("需要你回答问题".to_string());
                        } else {
                            running_tool = Some(tool_name);
                        }
                    } else if matches!(status, "completed" | "error") {
                        running_tool = None;
                    }
                } else if ptype == "text" {
                    if let Some(t) = part.get("text").and_then(Value::as_str) {
                        if !t.trim().is_empty() {
                            parts_text.push(t.trim().to_string());
                        }
                    }
                }
            }
        }
    }

    let detail_log = if include_detail {
        let joined = parts_text.join("\n");
        tail_as_detail_log(&joined, "", detail_chars)
    } else {
        String::new()
    };

    if let Some(q) = ask_question {
        return (
            LiveSignal {
                kind: LiveSignalKind::AskUser,
                question: Some(q),
                ..Default::default()
            },
            true,
            LivePhase::Action,
            detail_log,
        );
    }

    if let Some(tool_name) = running_tool {
        return (
            LiveSignal {
                kind: LiveSignalKind::ToolRunning,
                tool_name: Some(tool_name),
                ..Default::default()
            },
            true,
            LivePhase::Running,
            detail_log,
        );
    }

    let completed = msg_obj
        .get("time")
        .and_then(Value::as_object)
        .and_then(|t| t.get("completed"))
        .is_some_and(|v| !v.is_null());

    if role == "user" {
        let summary = parts_text.last().map(|s| truncate_single_line(s, 120));
        return (
            LiveSignal {
                kind: LiveSignalKind::UserPrompt,
                summary,
                ..Default::default()
            },
            true,
            LivePhase::Running,
            detail_log,
        );
    }

    if role == "assistant" && !completed {
        let summary = parts_text.last().map(|s| truncate_single_line(s, 120));
        return (
            LiveSignal {
                kind: LiveSignalKind::AssistantIdle,
                summary,
                ..Default::default()
            },
            false,
            LivePhase::Done,
            detail_log,
        );
    }

    let summary = parts_text.last().map(|s| truncate_single_line(s, 120));
    (
        LiveSignal {
            kind: LiveSignalKind::TurnComplete,
            summary,
            ..Default::default()
        },
        false,
        LivePhase::Done,
        detail_log,
    )
}

fn load_cached_rows(db_file: &Path, include_archived: bool, limit: usize) -> Vec<OpenCodeRow> {
    let key = format!("{}:{}:{}", db_file.display(), include_archived, limit);
    let Ok(Some(stamp)) = extract_wal_aware_stamp(db_file) else {
        row_cache().remove(&key);
        return Vec::new();
    };
    if let Some(hit) = row_cache().get_if_fresh(&key, &stamp) {
        return hit;
    }
    let Ok(conn) = open(db_file) else {
        return Vec::new();
    };
    let rows = query_recent_rows(&conn, include_archived, limit);
    row_cache().insert(key, stamp, rows.clone());
    rows
}

pub(super) fn live_scan(opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
    let db_file = db_path();
    if !db_file.is_file() {
        return Ok(Vec::new());
    }
    let limit = opts.max_sessions_per_harness.max(1);
    let rows = load_cached_rows(&db_file, opts.include_archived, limit);
    let conn = open(&db_file).ok();

    let mut sessions = Vec::with_capacity(rows.len());
    for (idx, row) in rows.into_iter().enumerate() {
        let session_id = display_id(&row.raw_id);
        let (signal, unfinished, phase, detail_log) = if idx < RECENT_MESSAGE_INSPECT_LIMIT {
            if let Some(c) = conn.as_ref() {
                inspect_latest_session_signal(
                    c,
                    &row.raw_id,
                    opts.include_detail_log,
                    opts.detail_log_chars,
                )
            } else {
                (LiveSignal::default(), false, LivePhase::Done, String::new())
            }
        } else {
            (LiveSignal::default(), false, LivePhase::Done, String::new())
        };

        let title = if row.title.trim().is_empty() {
            session_id.chars().take(8).collect()
        } else {
            truncate_single_line(&row.title, 120)
        };
        let vpath = virtual_path(&row.raw_id);

        sessions.push(LiveSession {
            harness: NAME.to_string(),
            session_id,
            ref_id: String::new(),
            path: vpath.to_string_lossy().into_owned(),
            cwd: row.directory,
            title,
            variants: VARIANTS.to_string(),
            entrypoint: "cli".to_string(),
            form: "cli".to_string(),
            updated_at_ms: row.updated_ms,
            last_activity_at_ms: row.updated_ms,
            archived: row.archived,
            unfinished,
            signal,
            phase,
            has_pending_approval: false,
            pid: None,
            detail_log,
            resume_argv: Some(vec![
                "opencode".to_string(),
                "--session".to_string(),
                row.raw_id,
            ]),
            meta: LiveSessionMeta {
                cli_version: if row.version.is_empty() {
                    None
                } else {
                    Some(row.version)
                },
                ..Default::default()
            },
        });
    }

    Ok(sessions)
}
