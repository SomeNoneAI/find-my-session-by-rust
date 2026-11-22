//! CodeBuddy CN home, virtual source paths, and sidecar locations.
//!
//! `FMS_CODEBUDDY_CN_HOME` replaces the desktop data directory. Message queues,
//! todos, and file-change snapshots live under the coding-copilot extension.
//! Archive ids live in Electron Local Storage leveldb logs, not in the index.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::util::{expand_tilde, home_dir};

pub(super) const HOME_ENV: &str = "FMS_CODEBUDDY_CN_HOME";
const APP_DIR_NAME: &str = "CodeBuddy CN";
const EXTENSION_DIR: &str = "tencent-cloud.coding-copilot";
const SESSIONS_DB_NAME: &str = "codebuddy-sessions.vscdb";
const ARCHIVE_KEY: &[u8] = b"genie-archived-session-ids";

pub(super) fn home_path() -> PathBuf {
    env_path(HOME_ENV).unwrap_or_else(default_home)
}

pub(super) fn sessions_db() -> PathBuf {
    home_path().join(SESSIONS_DB_NAME)
}

pub(super) fn extension_root() -> PathBuf {
    home_path()
        .join("User")
        .join("globalStorage")
        .join(EXTENSION_DIR)
}

pub(super) fn session_roots() -> Vec<PathBuf> {
    vec![extension_root()]
}

pub(super) fn queue_dir() -> PathBuf {
    extension_root().join("message-queue")
}

pub(super) fn todos_path(session_id: &str) -> PathBuf {
    extension_root()
        .join("todos")
        .join(format!("{session_id}.json"))
}

pub(super) fn file_changes_dir(session_id: &str) -> PathBuf {
    extension_root().join("file-changes").join(session_id)
}

/// `<db>#<session id>`. The `#` is not a path separator, so the whole string is one name.
pub(super) fn virtual_path(session_id: &str) -> PathBuf {
    let db = sessions_db();
    PathBuf::from(format!("{}#{session_id}", db.display()))
}

pub(super) fn session_id_for(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some((_, id)) = name.rsplit_once('#') {
        return id.trim().to_lowercase();
    }
    if let Some(rest) = name.strip_prefix("session:") {
        return rest.trim().to_lowercase();
    }
    path.file_stem()
        .map(|stem| stem.to_string_lossy().trim().to_lowercase())
        .unwrap_or_default()
}

/// A virtual source names this index database. Any other path under the home
/// belongs to the store, including queue files passed in directly.
pub(super) fn owns(path: &Path) -> bool {
    let text = path.to_string_lossy();
    if let Some((base, _)) = text.split_once('#') {
        let base = expand_tilde(base);
        return match (
            std::fs::canonicalize(&base),
            std::fs::canonicalize(sessions_db()),
        ) {
            (Ok(resolved), Ok(db)) => resolved == db,
            _ => false,
        };
    }
    path.starts_with(home_path())
}

pub(super) fn queue_files() -> Vec<PathBuf> {
    let dir = queue_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || !name.ends_with(".json") {
            continue;
        }
        let path = entry.path();
        if path.is_file() {
            files.push(path);
        }
    }
    files.sort();
    files
}

/// Newest `genie-archived-session-ids` record across the leveldb logs.
/// A missing or unreadable store means every session stays active.
pub(super) fn archived_ids() -> HashSet<String> {
    let leveldb = home_path().join("Local Storage").join("leveldb");
    let Ok(entries) = std::fs::read_dir(&leveldb) else {
        return HashSet::new();
    };
    let mut logs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || !name.ends_with(".log") {
            continue;
        }
        let mtime = path
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .map(|time| {
                time.duration_since(std::time::UNIX_EPOCH)
                    .map(|dur| dur.as_nanos())
                    .unwrap_or(0)
            });
        let Some(mtime) = mtime else {
            return HashSet::new();
        };
        logs.push((mtime, path));
    }
    logs.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));

    let mut latest: Option<Vec<String>> = None;
    for (_, path) in logs {
        let Ok(data) = std::fs::read(&path) else {
            continue;
        };
        if let Some(ids) = last_archive_record(&data) {
            latest = Some(ids);
        }
    }
    latest.unwrap_or_default().into_iter().collect()
}

fn last_archive_record(data: &[u8]) -> Option<Vec<String>> {
    let mut latest = None;
    let mut index = 0;
    while index + ARCHIVE_KEY.len() + 2 <= data.len() {
        if &data[index..index + ARCHIVE_KEY.len()] != ARCHIVE_KEY {
            index += 1;
            continue;
        }
        let size_byte = data[index + ARCHIVE_KEY.len()];
        let separator = data[index + ARCHIVE_KEY.len() + 1];
        // Python's `.` does not match a newline, and the length counts the 0x01 byte.
        if size_byte == b'\n' || size_byte == 0 || separator != 0x01 {
            index += 1;
            continue;
        }
        let start = index + ARCHIVE_KEY.len() + 2;
        let end = start.saturating_add(size_byte as usize - 1).min(data.len());
        if let Some(ids) = parse_id_list(&data[start..end]) {
            latest = Some(ids);
        }
        index = start;
    }
    latest
}

fn parse_id_list(chunk: &[u8]) -> Option<Vec<String>> {
    let text = std::str::from_utf8(chunk).ok()?;
    let value: Value = serde_json::from_str(text).ok()?;
    let items = value.as_array()?;
    Some(
        items
            .iter()
            .filter_map(|item| {
                let text = item.as_str()?.trim();
                if text.is_empty() {
                    None
                } else {
                    Some(text.to_lowercase())
                }
            })
            .collect(),
    )
}

fn default_home() -> PathBuf {
    let home = home_dir().unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        return home
            .join("Library")
            .join("Application Support")
            .join(APP_DIR_NAME);
    }
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"));
        return base.join(APP_DIR_NAME);
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    base.join(APP_DIR_NAME)
}

fn env_path(key: &str) -> Option<PathBuf> {
    match std::env::var(key) {
        Ok(value) if !value.is_empty() => Some(expand_tilde(&value)),
        _ => None,
    }
}
