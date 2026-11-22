//! Cursor transcript discovery and workspace-folder recovery.
//!
//! Sessions are `projects/<encoded-cwd>/agent-transcripts/<id>/<id>.jsonl` (or
//! `.json`). The directory name is a lossy encoding, so the real cwd comes from
//! `workspaceStorage/<hash>/workspace.json`. `subagents/` and anything outside
//! `agent-transcripts/` are not sessions.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use serde_json::Value;

use crate::util::{expand_tilde, home_dir, load_json_object};

pub(super) const HOME_ENV: &str = "FMS_CURSOR_HOME";
pub(super) const APP_DB_ENV: &str = "FMS_CURSOR_APP_DB";
pub(super) const WORKSPACE_ENV: &str = "FMS_CURSOR_WORKSPACE_STORAGE";

struct WorkspaceCacheEntry {
    mtime_ns: u128,
    size: u64,
    mapping: std::sync::Arc<HashMap<String, String>>,
}

fn workspace_cache() -> &'static Mutex<HashMap<PathBuf, WorkspaceCacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, WorkspaceCacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn env_path(key: &str) -> Option<PathBuf> {
    match std::env::var(key) {
        Ok(value) if !value.is_empty() => Some(expand_tilde(&value)),
        _ => None,
    }
}

fn home_or_dot() -> PathBuf {
    home_dir().unwrap_or_else(|| PathBuf::from("."))
}

pub(super) fn home_path() -> PathBuf {
    env_path(HOME_ENV).unwrap_or_else(|| home_or_dot().join(".cursor"))
}

pub(super) fn session_roots() -> Vec<PathBuf> {
    vec![home_path().join("projects")]
}

/// Desktop `User` directory. An app-db override points at the database file, so
/// its grandparent is `User` (`.../User/globalStorage/conversation-search.db`).
pub(super) fn user_dir() -> PathBuf {
    if let Some(db) = env_path(APP_DB_ENV) {
        return parent_parent(&db);
    }
    platform_user_dir()
}

fn parent_parent(path: &Path) -> PathBuf {
    path.parent()
        .and_then(Path::parent)
        .unwrap_or_else(|| path.parent().unwrap_or(path))
        .to_path_buf()
}

fn platform_user_dir() -> PathBuf {
    if cfg!(windows) {
        let base = match std::env::var("APPDATA") {
            Ok(value) if !value.is_empty() => PathBuf::from(value),
            _ => home_or_dot().join("AppData").join("Roaming"),
        };
        return base.join("Cursor").join("User");
    }
    if cfg!(target_os = "macos") {
        return home_or_dot()
            .join("Library")
            .join("Application Support")
            .join("Cursor")
            .join("User");
    }
    let base = match std::env::var("XDG_CONFIG_HOME") {
        Ok(value) if !value.is_empty() => PathBuf::from(value),
        _ => home_or_dot().join(".config"),
    };
    base.join("Cursor").join("User")
}

pub(super) fn app_db_path() -> PathBuf {
    env_path(APP_DB_ENV).unwrap_or_else(|| {
        user_dir()
            .join("globalStorage")
            .join("conversation-search.db")
    })
}

pub(super) fn workspace_storage() -> PathBuf {
    env_path(WORKSPACE_ENV).unwrap_or_else(|| user_dir().join("workspaceStorage"))
}

pub(super) fn session_id_for(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(super) fn encode_project_dir(cwd: &str) -> String {
    let mut encoded = String::with_capacity(cwd.len());
    let mut prev_dash = false;
    for ch in cwd.chars() {
        if ch.is_ascii_alphanumeric() {
            encoded.push(ch);
            prev_dash = false;
        } else if !prev_dash {
            encoded.push('-');
            prev_dash = true;
        }
    }
    encoded.trim_matches('-').to_string()
}

pub(super) fn project_dir_of(path: &Path) -> String {
    let Some(transcripts) = path.parent().and_then(Path::parent) else {
        return String::new();
    };
    if transcripts.file_name() != Some(std::ffi::OsStr::new("agent-transcripts")) {
        return String::new();
    }
    transcripts
        .parent()
        .and_then(|dir| dir.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub(super) fn cwd_for(project_dir: &str) -> String {
    if project_dir.is_empty() {
        return String::new();
    }
    workspace_map()
        .get(project_dir)
        .cloned()
        .unwrap_or_default()
}

fn workspace_map() -> std::sync::Arc<HashMap<String, String>> {
    let root = workspace_storage();
    let Ok(meta) = std::fs::metadata(&root) else {
        return std::sync::Arc::new(HashMap::new());
    };
    let mtime_ns = mtime_nanos_of(&meta);
    let size = meta.len();
    let mut guard = workspace_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    if let Some(entry) = guard.get(&root) {
        if entry.mtime_ns == mtime_ns && entry.size == size {
            return std::sync::Arc::clone(&entry.mapping);
        }
    }
    let mapping = std::sync::Arc::new(read_workspace_map(&root));
    guard.insert(
        root,
        WorkspaceCacheEntry {
            mtime_ns,
            size,
            mapping: std::sync::Arc::clone(&mapping),
        },
    );
    mapping
}

fn read_workspace_map(root: &Path) -> HashMap<String, String> {
    let mut entries = match std::fs::read_dir(root) {
        Ok(read) => read
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect(),
        Err(_) => Vec::new(),
    };
    entries.sort();
    let mut mapping = HashMap::new();
    for entry in entries {
        let Ok(bytes) = std::fs::read(entry.join("workspace.json")) else {
            continue;
        };
        let Some(data) = load_json_object(&bytes) else {
            continue;
        };
        for key in ["folder", "workspace"] {
            let Some(Value::String(raw)) = data.get(key) else {
                continue;
            };
            if raw.trim().is_empty() {
                continue;
            }
            let path = uri_to_path(raw);
            if path.is_empty() {
                continue;
            }
            mapping.entry(encode_project_dir(&path)).or_insert(path);
        }
    }
    mapping
}

pub(super) fn uri_to_path(raw: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    let Some(rest) = text.strip_prefix("file://") else {
        if text.contains("://") {
            return String::new();
        }
        return text.to_string();
    };
    let rest = strip_query_fragment(rest);
    if let Some(stripped) = rest.strip_prefix('/') {
        return percent_decode(&format!("/{stripped}"));
    }
    let (host, path) = match rest.split_once('/') {
        Some((host, rest)) => (host, format!("/{rest}")),
        None => (rest, String::new()),
    };
    let path = percent_decode(&path);
    if !host.is_empty() && host != "localhost" {
        format!("//{host}{path}")
    } else {
        path
    }
}

fn strip_query_fragment(text: &str) -> &str {
    match text.find(['?', '#']) {
        Some(index) => &text[..index],
        None => text,
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(high), Some(low)) =
                (hex_value(bytes[index + 1]), hex_value(bytes[index + 2]))
            {
                out.push((high << 4) | low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(super) fn list_session_paths() -> Vec<PathBuf> {
    let root = home_path().join("projects");
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(projects) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for project in projects.flatten() {
        let project_dir = project.path();
        if !project_dir.is_dir() {
            continue;
        }
        collect_transcripts(&project_dir.join("agent-transcripts"), &mut pending);
    }
    pending.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| right.1.cmp(&left.1)));
    pending.into_iter().map(|(_, _, path)| path).collect()
}

fn collect_transcripts(transcripts: &Path, pending: &mut Vec<(u128, String, PathBuf)>) {
    if !transcripts.is_dir() {
        return;
    }
    let Ok(sessions) = std::fs::read_dir(transcripts) else {
        return;
    };
    for session in sessions.flatten() {
        let session_dir = session.path();
        if !session_dir.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&session_dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if !path.is_file() || !is_transcript(&path) || is_subagent_path(&path, transcripts) {
                continue;
            }
            let key = path.to_string_lossy().into_owned();
            pending.push((mtime_nanos(&path), key, path));
        }
    }
}

fn is_transcript(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|ext| ext.to_str()),
        Some("json" | "jsonl")
    )
}

pub(super) fn is_subagent_path(path: &Path, transcripts: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(transcripts) else {
        return false;
    };
    let parts: Vec<_> = relative.components().collect();
    if parts.len() < 2 {
        return false;
    }
    parts[..parts.len() - 1]
        .iter()
        .any(|component| matches!(component, Component::Normal(name) if *name == "subagents"))
}

fn mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .ok()
        .map(|meta| mtime_nanos_of(&meta))
        .unwrap_or(0)
}

fn mtime_nanos_of(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
