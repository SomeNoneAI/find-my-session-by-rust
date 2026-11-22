//! Read-only archive flags from the Qoder desktop SQLite database.
//!
//! A missing, unreadable, locked, or older-schema database degrades to
//! "every session is active". The archive set is cached per process by
//! database path, modification time, and size. This module never writes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::types::Value as SqlValue;

use super::FamilyConfig;
use crate::sqlite_ro::open_readonly;
use crate::util::{expand_tilde, home_dir};

const ARCHIVE_QUERY: &str =
    "SELECT session_id FROM chat_sessions WHERE archived = 1 OR deleted_at IS NOT NULL";
const OPEN_TIMEOUT_MS: u64 = 1000;

struct CacheEntry {
    mtime_ns: u128,
    size: u64,
    ids: HashSet<String>,
}

fn archive_cache() -> &'static Mutex<HashMap<PathBuf, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn is_archived(config: FamilyConfig, session_id: &str) -> bool {
    if session_id.is_empty() {
        return false;
    }
    archived_ids(config).contains(session_id)
}

fn archived_ids(config: FamilyConfig) -> HashSet<String> {
    let Some(path) = app_db_path(config) else {
        return HashSet::new();
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return HashSet::new();
    };
    let mtime_ns = mtime_nanos(&meta);
    let size = meta.len();

    {
        let guard = archive_cache()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(entry) = guard.get(&path) {
            if entry.mtime_ns == mtime_ns && entry.size == size {
                return entry.ids.clone();
            }
        }
    }

    let ids = read_archived_ids(&path);
    let mut guard = archive_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    guard.insert(
        path,
        CacheEntry {
            mtime_ns,
            size,
            ids: ids.clone(),
        },
    );
    ids
}

fn app_db_path(config: FamilyConfig) -> Option<PathBuf> {
    if let Ok(value) = std::env::var(config.app_db_env) {
        if !value.is_empty() {
            let path = expand_tilde(&value);
            return path.is_file().then_some(path);
        }
    }
    for directory in app_support_dirs() {
        for name in config.app_bundle_dirs {
            let candidate = directory.join(name).join("main.sqlite");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn app_support_dirs() -> Vec<PathBuf> {
    let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        return vec![home.join("Library").join("Application Support")];
    }
    if cfg!(target_os = "windows") {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.is_empty() {
                return vec![PathBuf::from(appdata)];
            }
        }
        return vec![home.join("AppData").join("Roaming")];
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return vec![PathBuf::from(xdg)];
        }
    }
    vec![home.join(".config")]
}

fn read_archived_ids(path: &Path) -> HashSet<String> {
    let Ok(conn) = open_readonly(path, OPEN_TIMEOUT_MS) else {
        return HashSet::new();
    };
    let mut stmt = match conn.prepare(ARCHIVE_QUERY) {
        Ok(stmt) => stmt,
        Err(_) => return HashSet::new(),
    };
    let rows = match stmt.query_map([], |row| row.get::<_, SqlValue>(0)) {
        Ok(rows) => rows,
        Err(_) => return HashSet::new(),
    };
    let mut ids = HashSet::new();
    for row in rows {
        let Ok(value) = row else {
            continue;
        };
        if let Some(id) = sqlite_id(value) {
            ids.insert(id);
        }
    }
    ids
}

fn sqlite_id(value: SqlValue) -> Option<String> {
    match value {
        SqlValue::Null | SqlValue::Blob(_) => None,
        SqlValue::Text(text) => {
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        }
        SqlValue::Integer(number) => {
            if number == 0 {
                None
            } else {
                Some(number.to_string())
            }
        }
        SqlValue::Real(number) => {
            if number == 0.0 {
                None
            } else {
                Some(number.to_string())
            }
        }
    }
}

fn mtime_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
