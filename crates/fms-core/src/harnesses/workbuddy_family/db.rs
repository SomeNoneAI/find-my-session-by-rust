//! Read-only titles and archive flags from a WorkBuddy application database.
//!
//! A missing, unreadable, locked, or older-schema database degrades to "every
//! session is active" and contributes no title. The row map is cached per
//! database path, modification time, and size, so two editions opened in one
//! process cannot reuse each other's flags.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;

use super::store;
use super::FamilyConfig;
use crate::sqlite_ro::open_readonly;
use crate::util::parse_timestamp_num;
use crate::util::parse_timestamp_str;

const OPEN_TIMEOUT_MS: u64 = 1000;
const WANTED_COLUMNS: &[&str] = &[
    "id",
    "cwd",
    "title",
    "custom_title",
    "status",
    "model",
    "created_at",
    "updated_at",
    "deleted_at",
    "visibility",
];

#[derive(Debug, Clone)]
pub(super) struct SessionMeta {
    pub cwd: String,
    pub title: String,
    pub custom_title: String,
    pub model: String,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    pub archived: bool,
}

struct CacheEntry {
    mtime_ns: u128,
    size: u64,
    rows: HashMap<String, SessionMeta>,
}

fn row_cache() -> &'static Mutex<HashMap<PathBuf, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn session_meta(config: FamilyConfig, session_id: &str) -> Option<SessionMeta> {
    if session_id.is_empty() {
        return None;
    }
    let path = store::db_path(config);
    if !path.is_file() {
        return None;
    }
    let key = std::fs::canonicalize(&path).unwrap_or(path);
    cached_rows(&key).get(session_id).cloned()
}

fn cached_rows(path: &Path) -> HashMap<String, SessionMeta> {
    let Ok(meta) = std::fs::metadata(path) else {
        return HashMap::new();
    };
    let mtime_ns = mtime_nanos(&meta);
    let size = meta.len();

    {
        let guard = row_cache().lock().unwrap_or_else(|err| err.into_inner());
        if let Some(entry) = guard.get(path) {
            if entry.mtime_ns == mtime_ns && entry.size == size {
                return entry.rows.clone();
            }
        }
    }

    let rows = read_rows(path);
    let mut guard = row_cache().lock().unwrap_or_else(|err| err.into_inner());
    guard.insert(
        path.to_path_buf(),
        CacheEntry {
            mtime_ns,
            size,
            rows: rows.clone(),
        },
    );
    rows
}

fn read_rows(path: &Path) -> HashMap<String, SessionMeta> {
    let Ok(conn) = open_readonly(path, OPEN_TIMEOUT_MS) else {
        return HashMap::new();
    };
    let Ok(columns) = table_columns(&conn) else {
        return HashMap::new();
    };
    if !columns.contains("id") {
        return HashMap::new();
    }
    let selected: Vec<&str> = WANTED_COLUMNS
        .iter()
        .copied()
        .filter(|column| columns.contains(*column))
        .collect();
    let sql = format!("SELECT {} FROM sessions", selected.join(", "));
    let mut stmt = match conn.prepare(&sql) {
        Ok(stmt) => stmt,
        Err(_) => return HashMap::new(),
    };
    let mut query = match stmt.query([]) {
        Ok(query) => query,
        Err(_) => return HashMap::new(),
    };

    let mut rows = HashMap::new();
    loop {
        let row = match query.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(_) => return HashMap::new(),
        };
        let mut fields = HashMap::new();
        let mut failed = false;
        for (index, name) in selected.iter().enumerate() {
            match row.get::<_, SqlValue>(index) {
                Ok(value) => {
                    fields.insert(*name, value);
                }
                Err(_) => {
                    failed = true;
                    break;
                }
            }
        }
        if failed {
            continue;
        }
        let Some(id) = fields.get("id").cloned().and_then(session_id_value) else {
            continue;
        };
        rows.insert(id, meta_from_fields(&fields));
    }
    rows
}

fn table_columns(conn: &rusqlite::Connection) -> Result<HashSet<String>, rusqlite::Error> {
    let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
    let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut columns = HashSet::new();
    for name in names {
        columns.insert(name?);
    }
    Ok(columns)
}

fn meta_from_fields(fields: &HashMap<&str, SqlValue>) -> SessionMeta {
    SessionMeta {
        cwd: sql_string(fields.get("cwd")),
        title: sql_string(fields.get("title")),
        custom_title: sql_string(fields.get("custom_title")),
        model: sql_string(fields.get("model")),
        created_at: sql_timestamp(fields.get("created_at")),
        updated_at: sql_timestamp(fields.get("updated_at")),
        archived: is_hidden(fields),
    }
}

fn is_hidden(fields: &HashMap<&str, SqlValue>) -> bool {
    if fields.get("deleted_at").is_some_and(is_positive_number) {
        return true;
    }
    is_archived_text(fields.get("status")) || is_archived_text(fields.get("visibility"))
}

fn is_positive_number(value: &SqlValue) -> bool {
    match value {
        SqlValue::Integer(number) => *number > 0,
        SqlValue::Real(number) => number.is_finite() && *number > 0.0,
        _ => false,
    }
}

fn is_archived_text(value: Option<&SqlValue>) -> bool {
    let Some(SqlValue::Text(text)) = value else {
        return false;
    };
    text.trim().eq_ignore_ascii_case("archived")
}

fn session_id_value(value: SqlValue) -> Option<String> {
    match value {
        SqlValue::Text(text) if !text.is_empty() => Some(text),
        SqlValue::Integer(number) if number != 0 => Some(number.to_string()),
        _ => None,
    }
}

fn sql_string(value: Option<&SqlValue>) -> String {
    match value {
        Some(SqlValue::Text(text)) => text.clone(),
        Some(SqlValue::Integer(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn sql_timestamp(value: Option<&SqlValue>) -> Option<DateTime<Utc>> {
    match value {
        Some(SqlValue::Integer(number)) => parse_timestamp_num(*number as f64),
        Some(SqlValue::Real(number)) => parse_timestamp_num(*number),
        Some(SqlValue::Text(text)) => parse_timestamp_str(text),
        _ => None,
    }
}

fn mtime_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
