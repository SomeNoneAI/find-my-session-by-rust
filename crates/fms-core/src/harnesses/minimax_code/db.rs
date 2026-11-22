//! Read-only queries against `runtime-state.sqlite`.
//!
//! Listing keeps top-level conversation and task rows. Archive state and API
//! errors come from the session row. Message reads are limited to one session
//! id. Missing columns degrade instead of failing the whole store.

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use super::parser;
use super::store;
use crate::sqlite_ro::open_readonly;
use crate::util::{load_json_object, normalize_text};

const SESSIONS: &str = "local_runtime_sessions";
const MESSAGES: &str = "local_runtime_message_rows";
const OPEN_TIMEOUT_MS: u64 = 1000;

const SESSION_FIELDS: &[&str] = &[
    "session_id",
    "record_json",
    "workspace_dir",
    "project_workspace_dir",
    "title",
    "created_at_ms",
    "updated_at_ms",
    "archived",
    "visibility",
    "status",
    "error_message",
    "error_code",
    "extra_data_json",
];

pub(super) struct SessionMeta {
    pub workspace_dir: String,
    pub project_workspace_dir: String,
    pub title: String,
    pub created_ms: Option<i64>,
    pub updated_ms: Option<i64>,
    pub archived: bool,
    pub error_text: String,
    pub extra_json: String,
    pub record_json: String,
}

pub(super) struct MessageRow {
    pub role: Option<String>,
    pub created_ms: Option<i64>,
    pub data_json: String,
    pub source: Option<String>,
}

pub(super) fn open(path: &Path) -> Result<Connection, rusqlite::Error> {
    let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| {
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        }
    });
    open_readonly(&absolute, OPEN_TIMEOUT_MS)
}

pub(super) fn list_transcripts(
    conn: &Connection,
    sessions_root: &Path,
) -> Result<Vec<PathBuf>, rusqlite::Error> {
    let columns = table_columns(conn, SESSIONS)?;
    if !columns.contains("session_id") || !columns.contains("history_relative_dir") {
        return Ok(Vec::new());
    }
    let mut clauses = Vec::new();
    if columns.contains("parent_session_id") {
        clauses.push(format!("{} IS NULL", quote_ident("parent_session_id")));
    }
    if columns.contains("session_kind") {
        clauses.push(format!(
            "{} IN ('conversation', 'task')",
            quote_ident("session_kind")
        ));
    }
    if columns.contains("visibility") {
        clauses.push(format!(
            "COALESCE({}, 'visible') != 'hidden'",
            quote_ident("visibility")
        ));
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let order_sql = if columns.contains("updated_at_ms") {
        format!(" ORDER BY {} DESC", quote_ident("updated_at_ms"))
    } else {
        String::new()
    };
    let sql = format!(
        "SELECT {} FROM {}{where_sql}{order_sql}",
        quote_ident("history_relative_dir"),
        quote_ident(SESSIONS),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    while let Some(row) = rows.next()? {
        let value: SqlValue = row.get(0)?;
        let Some(relative) = sql_text(&value) else {
            continue;
        };
        let Some(path) = store::transcript_path(sessions_root, &relative) else {
            continue;
        };
        if !path.is_file() || !seen.insert(path.clone()) {
            continue;
        }
        paths.push(path);
    }
    Ok(paths)
}

pub(super) fn session_meta(
    conn: &Connection,
    raw_id: &str,
) -> Result<Option<SessionMeta>, rusqlite::Error> {
    let columns = table_columns(conn, SESSIONS)?;
    if !columns.contains("session_id") {
        return Ok(None);
    }
    let selected: Vec<&str> = SESSION_FIELDS
        .iter()
        .copied()
        .filter(|column| columns.contains(*column))
        .collect();
    let projection = selected
        .iter()
        .map(|column| quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {projection} FROM {} WHERE {} = ?",
        quote_ident(SESSIONS),
        quote_ident("session_id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut by_name = HashMap::new();
    for (index, name) in selected.iter().enumerate() {
        by_name.insert(*name, row.get::<_, SqlValue>(index)?);
    }
    let visibility =
        sql_text(by_name.get("visibility").unwrap_or(&SqlValue::Null)).unwrap_or_default();
    let status = sql_text(by_name.get("status").unwrap_or(&SqlValue::Null)).unwrap_or_default();
    let error_text = if columns.contains("error_message") {
        let message =
            sql_text(by_name.get("error_message").unwrap_or(&SqlValue::Null)).unwrap_or_default();
        let code = if columns.contains("error_code") {
            by_name.get("error_code").and_then(sql_display)
        } else {
            None
        };
        format_api_error(&message, code.as_deref())
    } else {
        String::new()
    };
    Ok(Some(SessionMeta {
        workspace_dir: sql_text(by_name.get("workspace_dir").unwrap_or(&SqlValue::Null))
            .unwrap_or_default(),
        project_workspace_dir: sql_text(
            by_name
                .get("project_workspace_dir")
                .unwrap_or(&SqlValue::Null),
        )
        .unwrap_or_default(),
        title: sql_text(by_name.get("title").unwrap_or(&SqlValue::Null))
            .unwrap_or_default()
            .trim()
            .to_string(),
        created_ms: by_name.get("created_at_ms").and_then(sql_i64),
        updated_ms: by_name.get("updated_at_ms").and_then(sql_i64),
        archived: is_archived(by_name.get("archived"), &visibility, &status),
        error_text,
        extra_json: sql_text(by_name.get("extra_data_json").unwrap_or(&SqlValue::Null))
            .unwrap_or_default(),
        record_json: sql_text(by_name.get("record_json").unwrap_or(&SqlValue::Null))
            .unwrap_or_default(),
    }))
}

pub(super) fn has_message_rows(conn: &Connection, raw_id: &str) -> Result<bool, rusqlite::Error> {
    let columns = table_columns(conn, MESSAGES)?;
    if !columns.contains("session_id") {
        return Ok(false);
    }
    let sql = format!(
        "SELECT 1 FROM {} WHERE {} = ? LIMIT 1",
        quote_ident(MESSAGES),
        quote_ident("session_id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    Ok(rows.next()?.is_some())
}

pub(super) fn max_message_ms(
    conn: &Connection,
    raw_id: &str,
) -> Result<Option<i64>, rusqlite::Error> {
    let columns = table_columns(conn, MESSAGES)?;
    if !columns.contains("session_id") || !columns.contains("created_at_ms") {
        return Ok(None);
    }
    let sql = format!(
        "SELECT MAX({}) FROM {} WHERE {} = ?",
        quote_ident("created_at_ms"),
        quote_ident(MESSAGES),
        quote_ident("session_id"),
    );
    let value: SqlValue = conn.query_row(&sql, params![raw_id], |row| row.get(0))?;
    Ok(sql_i64(&value))
}

/// `Ok(false)` means the message table cannot be read, so the caller should
/// use the transcript. `Ok(true)` means the query ran, even if it returned no rows.
pub(super) fn for_each_message(
    conn: &Connection,
    raw_id: &str,
    user_only: bool,
    mut visit: impl FnMut(MessageRow) -> bool,
) -> Result<bool, rusqlite::Error> {
    let columns = table_columns(conn, MESSAGES)?;
    if !columns.contains("session_id") || !columns.contains("data_json") {
        return Ok(false);
    }
    let mut fields = vec!["data_json"];
    if columns.contains("role") {
        fields.push("role");
    }
    if columns.contains("created_at_ms") {
        fields.push("created_at_ms");
    }
    if columns.contains("source") {
        fields.push("source");
    }
    let projection = fields
        .iter()
        .map(|column| quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let role_filter = if user_only && columns.contains("role") {
        format!(" AND {} = 'user'", quote_ident("role"))
    } else {
        String::new()
    };
    let order_sql = match (columns.contains("created_at_ms"), columns.contains("id")) {
        (true, true) => format!(
            " ORDER BY {} ASC, {} ASC",
            quote_ident("created_at_ms"),
            quote_ident("id")
        ),
        (true, false) => format!(" ORDER BY {} ASC", quote_ident("created_at_ms")),
        (false, true) => format!(" ORDER BY {} ASC", quote_ident("id")),
        (false, false) => String::new(),
    };
    let sql = format!(
        "SELECT {projection} FROM {} WHERE {} = ?{role_filter}{order_sql}",
        quote_ident(MESSAGES),
        quote_ident("session_id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    while let Some(row) = rows.next()? {
        let mut by_name = HashMap::new();
        for (index, name) in fields.iter().enumerate() {
            by_name.insert(*name, row.get::<_, SqlValue>(index)?);
        }
        let Some(data_json) = by_name.get("data_json").and_then(sql_text) else {
            continue;
        };
        let message = MessageRow {
            role: by_name.get("role").and_then(sql_text),
            created_ms: by_name.get("created_at_ms").and_then(sql_i64),
            data_json,
            source: by_name.get("source").and_then(sql_text),
        };
        if !visit(message) {
            break;
        }
    }
    Ok(true)
}

pub(super) fn retain_unmatched(
    conn: &Connection,
    raw_id: &str,
    remaining: &mut Vec<String>,
) -> Result<(), rusqlite::Error> {
    if remaining.is_empty() {
        return Ok(());
    }
    let _ = for_each_message(conn, raw_id, false, |message| {
        let text = normalize_text(&message.data_json);
        remaining.retain(|token| !text.contains(token.as_str()));
        !remaining.is_empty()
    })?;
    Ok(())
}

pub(super) fn record_workspace(record_json: &str) -> Option<String> {
    let record = load_json_object(record_json.as_bytes())?;
    let cwd = record
        .get("workspaceDir")
        .and_then(|value| value.as_str())?;
    if cwd.is_empty() {
        None
    } else {
        Some(cwd.to_string())
    }
}

pub(super) fn record_timestamp(record_json: &str, key: &str) -> Option<serde_json::Value> {
    let record = load_json_object(record_json.as_bytes())?;
    record.get(key).cloned()
}

pub(super) fn extra_model(extra_json: &str) -> String {
    parser::model_from_extra(extra_json)
}

fn format_api_error(message: &str, code: Option<&str>) -> String {
    let message = message.trim();
    let text = match (message.is_empty(), code) {
        (false, Some(code)) => format!("{message} ({code})"),
        (false, None) => message.to_string(),
        (true, Some(code)) => code.to_string(),
        (true, None) => return String::new(),
    };
    crate::util::one_line(&text, 300)
}

fn is_archived(archived: Option<&SqlValue>, visibility: &str, status: &str) -> bool {
    if archived.is_some_and(sql_flag_set) {
        return true;
    }
    [visibility, status].into_iter().any(|value| {
        matches!(
            value.trim().to_lowercase().as_str(),
            "hidden" | "archived" | "deleted"
        )
    })
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, rusqlite::Error> {
    let sql = format!("PRAGMA table_info({})", quote_ident(table));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut names = HashSet::new();
    for name in rows {
        names.insert(name?);
    }
    Ok(names)
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn sql_text(value: &SqlValue) -> Option<String> {
    match value {
        SqlValue::Text(text) => Some(text.clone()),
        SqlValue::Blob(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        SqlValue::Null => None,
        SqlValue::Integer(_) | SqlValue::Real(_) => None,
    }
}

fn sql_display(value: &SqlValue) -> Option<String> {
    match value {
        SqlValue::Null => None,
        SqlValue::Integer(number) => Some(number.to_string()),
        SqlValue::Real(number) => Some(number.to_string()),
        SqlValue::Text(text) => Some(text.clone()),
        SqlValue::Blob(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
    }
}

fn sql_i64(value: &SqlValue) -> Option<i64> {
    match value {
        SqlValue::Integer(number) => Some(*number),
        SqlValue::Real(number) if number.is_finite() && number.fract() == 0.0 => {
            Some(*number as i64)
        }
        SqlValue::Text(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn sql_flag_set(value: &SqlValue) -> bool {
    match value {
        SqlValue::Integer(number) => *number != 0,
        SqlValue::Real(number) => number.is_finite() && *number != 0.0,
        _ => false,
    }
}
