//! Read-only session index for `codebuddy-sessions.vscdb`.
//!
//! One `ItemTable` row per `session:<id>`. A missing, locked, or corrupt
//! database yields no sessions. Successful reads are cached by database path
//! and invalidated when the file size or modification time changes.

use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use super::parser;
use crate::sqlite_ro::open_readonly;

#[derive(Clone)]
pub(super) struct IndexSession {
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub created: Option<DateTime<Utc>>,
    pub updated: Option<DateTime<Utc>>,
}

struct CacheEntry {
    mtime_ns: u128,
    size: u64,
    sessions: Vec<IndexSession>,
}

pub(super) fn sessions(db_path: &Path) -> Vec<IndexSession> {
    if !db_path.is_file() {
        return Vec::new();
    }
    let before = file_stamp(db_path);
    if let Some(stamp) = before {
        if let Some(hit) = cache_get(db_path, stamp) {
            return hit;
        }
    }
    let Ok(conn) = open_readonly(db_path, 1000) else {
        return Vec::new();
    };
    let Ok(rows) = query_sessions(&conn) else {
        return Vec::new();
    };
    let after = file_stamp(db_path);
    if before.is_some() && before == after {
        if let Some(stamp) = after {
            cache_put(db_path, stamp, &rows);
        }
    }
    rows
}

fn query_sessions(conn: &Connection) -> Result<Vec<IndexSession>, rusqlite::Error> {
    let mut stmt = conn.prepare("SELECT key, value FROM ItemTable WHERE key LIKE 'session:%'")?;
    let mut rows = stmt.query([])?;
    let mut sessions = Vec::new();
    while let Some(row) = rows.next()? {
        let key = match row.get::<_, SqlValue>(0) {
            Ok(value) => sql_text(&value),
            Err(_) => continue,
        };
        let Some(key) = key else {
            continue;
        };
        let raw = match row.get::<_, SqlValue>(1) {
            Ok(value) => value,
            Err(_) => continue,
        };
        if let Some(session) = parse_row(&key, &raw) {
            sessions.push(session);
        }
    }
    Ok(sessions)
}

fn parse_row(key: &str, raw: &SqlValue) -> Option<IndexSession> {
    let text = sql_text(raw)?;
    let value: Value = serde_json::from_str(&text).ok()?;
    let record = value.as_object()?;
    let mut session_id = record
        .get("conversationId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    if session_id.is_empty() {
        session_id = key
            .split_once(':')
            .map(|(_, rest)| rest.trim().to_lowercase())
            .unwrap_or_default();
    }
    if session_id.is_empty() {
        return None;
    }
    Some(IndexSession {
        session_id,
        cwd: record
            .get("cwd")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        title: record
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        created: record.get("createdAt").and_then(parser::epoch_ms),
        updated: record.get("updatedAt").and_then(parser::epoch_ms),
    })
}

fn sql_text(value: &SqlValue) -> Option<String> {
    match value {
        SqlValue::Text(text) => Some(text.clone()),
        SqlValue::Blob(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    }
}

fn file_stamp(path: &Path) -> Option<(u128, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    let mtime_ns = dur.as_secs() as u128 * 1_000_000_000 + u128::from(dur.subsec_nanos());
    Some((mtime_ns, meta.len()))
}

fn cache() -> &'static Mutex<HashMap<PathBuf, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn cache_get(path: &Path, stamp: (u128, u64)) -> Option<Vec<IndexSession>> {
    let guard = cache().lock().unwrap_or_else(|err| err.into_inner());
    let entry = guard.get(path)?;
    if entry.mtime_ns == stamp.0 && entry.size == stamp.1 {
        Some(entry.sessions.clone())
    } else {
        None
    }
}

fn cache_put(path: &Path, stamp: (u128, u64), sessions: &[IndexSession]) {
    let mut guard = cache().lock().unwrap_or_else(|err| err.into_inner());
    guard.insert(
        path.to_path_buf(),
        CacheEntry {
            mtime_ns: stamp.0,
            size: stamp.1,
            sessions: sessions.to_vec(),
        },
    );
}
