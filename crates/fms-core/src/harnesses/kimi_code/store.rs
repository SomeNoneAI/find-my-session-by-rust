//! Kimi Code home, session discovery, archive flag, and surface inference.
//!
//! Desktop and CLI write the same `~/.kimi-code` tree. `state.json` is the
//! only archive authority. `session_index.jsonl` is only a `cwd` fallback.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use crate::util::{expand_tilde, home_dir, load_json_object};

pub(super) const HOME_ENV: &str = "FMS_KIMI_CODE_HOME";

struct IndexCache {
    path: PathBuf,
    mtime_ns: u128,
    size: u64,
    map: HashMap<String, String>,
}

static INDEX_CACHE: Mutex<Option<IndexCache>> = Mutex::new(None);

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".kimi-code"),
    }
}

pub(super) fn session_roots() -> Vec<PathBuf> {
    let home = home_path();
    vec![home.join("sessions"), home.join("server").join("events")]
}

pub(super) fn strip_session_prefix(name: &str) -> String {
    name.strip_prefix("session_").unwrap_or(name).to_string()
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn nth_parent(path: &Path, generations: usize) -> Option<&Path> {
    let mut current = path;
    for _ in 0..generations {
        current = current.parent()?;
    }
    Some(current)
}

pub(super) fn wire_path(session_dir: &Path) -> PathBuf {
    session_dir.join("agents").join("main").join("wire.jsonl")
}

pub(super) fn event_path(session_dir: &Path) -> PathBuf {
    home_path()
        .join("server")
        .join("events")
        .join(format!("{}.jsonl", file_name(session_dir)))
}

/// Directory named `session_*` under `sessions/<workspace>/`, found from a
/// wire, a state file, an event journal, or any nested path.
pub(super) fn session_dir_for(path: &Path) -> Option<PathBuf> {
    let name = file_name(path);
    if path.is_dir() && name.starts_with("session_") {
        return Some(path.to_path_buf());
    }
    if path.file_name().is_some_and(|name| name == "wire.jsonl") {
        if let Some(dir) = nth_parent(path, 3) {
            return Some(dir.to_path_buf());
        }
    }
    if path.file_name().is_some_and(|name| name == "state.json") {
        return path.parent().map(Path::to_path_buf);
    }
    if name.starts_with("session_") && path.extension().is_some_and(|ext| ext == "jsonl") {
        return session_dir_by_name(&name);
    }
    let mut cursor = path.parent();
    while let Some(parent) = cursor {
        if file_name(parent).starts_with("session_") {
            return Some(parent.to_path_buf());
        }
        cursor = parent.parent();
    }
    None
}

fn session_dir_by_name(name: &str) -> Option<PathBuf> {
    let name = name.strip_suffix(".jsonl").unwrap_or(name);
    let root = home_path().join("sessions");
    if !root.is_dir() {
        return None;
    }
    let entries = std::fs::read_dir(&root).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join(name);
        if candidate.is_dir() {
            return Some(candidate);
        }
    }
    None
}

pub(super) fn session_id_for(path: &Path) -> String {
    if path.file_name().is_some_and(|name| name == "wire.jsonl") {
        if let Some(dir) = nth_parent(path, 3) {
            return strip_session_prefix(&file_name(dir));
        }
    }
    if path.file_name().is_some_and(|name| name == "state.json") {
        if let Some(dir) = path.parent() {
            return strip_session_prefix(&file_name(dir));
        }
    }
    let name = file_name(path);
    if name.starts_with("session_") {
        let stem = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or(name);
        return strip_session_prefix(&stem);
    }
    if path.is_dir() {
        return strip_session_prefix(&file_name(path));
    }
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    strip_session_prefix(&stem)
}

pub(super) fn read_state(session_dir: Option<&Path>) -> Map<String, Value> {
    let Some(dir) = session_dir else {
        return Map::new();
    };
    let Ok(bytes) = std::fs::read(dir.join("state.json")) else {
        return Map::new();
    };
    if std::str::from_utf8(&bytes).is_err() {
        return Map::new();
    }
    load_json_object(&bytes).unwrap_or_default()
}

/// Only a JSON boolean `true` archives a session. Missing or unreadable state
/// stays active.
pub(super) fn is_archived(state: &Map<String, Value>) -> bool {
    matches!(state.get("archived"), Some(Value::Bool(true)))
}

pub(super) fn file_mtime(path: &Path) -> DateTime<Utc> {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|dur| DateTime::<Utc>::from_timestamp(dur.as_secs() as i64, dur.subsec_nanos()))
        .unwrap_or(DateTime::<Utc>::UNIX_EPOCH)
}

fn mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_nanos())
        .unwrap_or(0)
}

/// Main transcript only. Subagent `agents/<other>/wire.jsonl` files are not
/// sessions. Prefer the main wire, otherwise `state.json`.
pub(super) fn list_session_paths() -> Vec<PathBuf> {
    let root = home_path().join("sessions");
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(workspaces) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for workspace in workspaces.flatten() {
        let workspace_path = workspace.path();
        if !workspace_path.is_dir() {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(&workspace_path) else {
            continue;
        };
        for session in sessions.flatten() {
            let session_dir = session.path();
            if !session_dir.is_dir() || !file_name(&session_dir).starts_with("session_") {
                continue;
            }
            let wire = wire_path(&session_dir);
            let state_path = session_dir.join("state.json");
            let path = if wire.is_file() {
                wire
            } else if state_path.is_file() {
                state_path
            } else {
                continue;
            };
            let state = read_state(Some(&session_dir));
            let updated = state
                .get("updatedAt")
                .and_then(crate::util::parse_timestamp)
                .unwrap_or_else(|| file_mtime(&path));
            pending.push((updated, mtime_nanos(&path), path));
        }
    }
    pending.sort_by(|left, right| right.0.cmp(&left.0).then(right.1.cmp(&left.1)));
    pending.into_iter().map(|(_, _, path)| path).collect()
}

fn read_index(path: &Path) -> Option<HashMap<String, String>> {
    let bytes = std::fs::read(path).ok()?;
    let text = std::str::from_utf8(&bytes).ok()?;
    let mut map = HashMap::new();
    for line in text.lines() {
        let Some(record) = load_json_object(line.as_bytes()) else {
            continue;
        };
        let Some(session_id) = record.get("sessionId").and_then(Value::as_str) else {
            continue;
        };
        let Some(work_dir) = record.get("workDir").and_then(Value::as_str) else {
            continue;
        };
        map.insert(strip_session_prefix(session_id), work_dir.to_string());
    }
    Some(map)
}

/// Cached by path, mtime, and size for the life of the process.
fn index_map() -> HashMap<String, String> {
    let path = home_path().join("session_index.jsonl");
    let Ok(meta) = std::fs::metadata(&path) else {
        return HashMap::new();
    };
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|dur| dur.as_nanos())
        .unwrap_or(0);
    let size = meta.len();
    {
        let guard = INDEX_CACHE.lock().unwrap_or_else(|err| err.into_inner());
        if let Some(cached) = guard.as_ref() {
            if cached.path == path && cached.mtime_ns == mtime_ns && cached.size == size {
                return cached.map.clone();
            }
        }
    }
    let Some(map) = read_index(&path) else {
        return HashMap::new();
    };
    let mut guard = INDEX_CACHE.lock().unwrap_or_else(|err| err.into_inner());
    *guard = Some(IndexCache {
        path,
        mtime_ns,
        size,
        map: map.clone(),
    });
    map
}

pub(super) fn index_cwd(session_id: &str) -> String {
    index_map()
        .get(&strip_session_prefix(session_id))
        .cloned()
        .unwrap_or_default()
}

/// A `clientMetadata` entry carrying `kimi_code_composer` is desktop.
/// Anything else, including a missing field, is CLI. This is an inference.
pub(super) fn is_desktop_metadata(metadata: Option<&Value>) -> bool {
    let Some(items) = metadata.and_then(Value::as_array) else {
        return false;
    };
    items.iter().any(|item| {
        item.as_object()
            .and_then(|obj| obj.get("kimi_code_composer"))
            .and_then(Value::as_object)
            .is_some()
    })
}

pub(super) fn entrypoint_from_metadata(metadata: Option<&Value>) -> &'static str {
    if is_desktop_metadata(metadata) {
        "desktop"
    } else {
        "cli"
    }
}

pub(super) fn entrypoint_from_origin(origin: &Map<String, Value>) -> &'static str {
    entrypoint_from_metadata(origin.get("clientMetadata"))
}
