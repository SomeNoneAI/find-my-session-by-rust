//! Read-only desktop conversation index.
//!
//! `conversation-search.db` supplies the title, git branch, update time, and
//! archive flag. A missing, locked, unreadable, or older-schema database
//! degrades to "every session is active". Rows are cached per database path,
//! mtime, and size. This module never writes, so it does not create WAL or SHM
//! sidecars.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;

use super::store::app_db_path;
use crate::sqlite_ro::open_readonly;
use crate::util::{parse_timestamp_num, parse_timestamp_str};

const INDEX_SQL: &str = "SELECT id, title, branches, updated_at, is_archived FROM conversations";
const OPEN_TIMEOUT_MS: u64 = 2000;

#[derive(Clone, Debug)]
pub(super) struct IndexRow {
    pub title: String,
    pub branch: String,
    pub updated: Option<DateTime<Utc>>,
    pub archived: bool,
}

struct CacheEntry {
    mtime_ns: u128,
    size: u64,
    rows: Arc<HashMap<String, IndexRow>>,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn lookup(session_id: &str) -> Option<IndexRow> {
    if session_id.is_empty() {
        return None;
    }
    index_rows().get(session_id).cloned()
}

fn index_rows() -> Arc<HashMap<String, IndexRow>> {
    let path = app_db_path();
    let Ok(meta) = std::fs::metadata(&path) else {
        return Arc::new(HashMap::new());
    };
    let mtime_ns = mtime_nanos(&meta);
    let size = meta.len();
    let mut guard = cache().lock().unwrap_or_else(|err| err.into_inner());
    if let Some(entry) = guard.get(&path) {
        if entry.mtime_ns == mtime_ns && entry.size == size {
            return Arc::clone(&entry.rows);
        }
    }
    // Hold the lock across the read so parallel summarizes share one query.
    // Any failure after a successful stat caches an empty map: sessions stay active.
    let rows = Arc::new(read_rows(&path));
    guard.insert(
        path.clone(),
        CacheEntry {
            mtime_ns,
            size,
            rows: Arc::clone(&rows),
        },
    );
    rows
}

fn read_rows(path: &Path) -> HashMap<String, IndexRow> {
    let Ok(conn) = open_readonly(path, OPEN_TIMEOUT_MS) else {
        return HashMap::new();
    };
    let mut stmt = match conn.prepare(INDEX_SQL) {
        Ok(stmt) => stmt,
        Err(_) => return HashMap::new(),
    };
    let mut query = match stmt.query([]) {
        Ok(query) => query,
        Err(_) => return HashMap::new(),
    };
    let mut rows = HashMap::new();
    loop {
        let next = match query.next() {
            Ok(row) => row,
            Err(_) => return HashMap::new(),
        };
        let Some(row) = next else {
            break;
        };
        let Ok(id_value) = row.get::<_, SqlValue>(0) else {
            return HashMap::new();
        };
        let id = sql_id(&id_value);
        if id.is_empty() {
            continue;
        }
        let title = row
            .get::<_, SqlValue>(1)
            .map(|value| sql_text(&value))
            .unwrap_or_default();
        let branch = row
            .get::<_, SqlValue>(2)
            .map(|value| branch_from_sql(&value))
            .unwrap_or_default();
        let updated = row
            .get::<_, SqlValue>(3)
            .ok()
            .and_then(|value| sql_timestamp(&value));
        let archived = row
            .get::<_, SqlValue>(4)
            .is_ok_and(|value| sql_archived(&value));
        rows.insert(
            id,
            IndexRow {
                title,
                branch,
                updated,
                archived,
            },
        );
    }
    rows
}

fn sql_id(value: &SqlValue) -> String {
    match value {
        SqlValue::Text(text) => text.clone(),
        SqlValue::Integer(number) => number.to_string(),
        SqlValue::Real(number) => {
            if number.fract() == 0.0 {
                format!("{}", *number as i64)
            } else {
                number.to_string()
            }
        }
        SqlValue::Null | SqlValue::Blob(_) => String::new(),
    }
}

fn sql_text(value: &SqlValue) -> String {
    match value {
        SqlValue::Text(text) => text.clone(),
        _ => String::new(),
    }
}

fn sql_timestamp(value: &SqlValue) -> Option<DateTime<Utc>> {
    match value {
        SqlValue::Integer(number) => parse_timestamp_num(*number as f64),
        SqlValue::Real(number) => parse_timestamp_num(*number),
        SqlValue::Text(text) => parse_timestamp_str(text),
        SqlValue::Null | SqlValue::Blob(_) => None,
    }
}

/// Mirrors Python `bool(value)`. Non-empty text is archived, including `"0"`.
fn sql_archived(value: &SqlValue) -> bool {
    match value {
        SqlValue::Null => false,
        SqlValue::Integer(number) => *number != 0,
        SqlValue::Real(number) => *number != 0.0,
        SqlValue::Text(text) => !text.is_empty(),
        SqlValue::Blob(bytes) => !bytes.is_empty(),
    }
}

fn branch_from_sql(value: &SqlValue) -> String {
    match value {
        SqlValue::Text(text) => branch_from_text(text),
        _ => String::new(),
    }
}

fn branch_from_text(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return String::new();
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Array(items)) => first_branch_string(&items),
        Ok(serde_json::Value::String(nested)) => branch_from_text(&nested),
        Ok(_) => String::new(),
        Err(_) => text.to_string(),
    }
}

fn first_branch_string(items: &[serde_json::Value]) -> String {
    for item in items {
        if let serde_json::Value::String(text) = item {
            let text = text.trim();
            if !text.is_empty() {
                return text.to_string();
            }
        }
    }
    String::new()
}

fn mtime_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
