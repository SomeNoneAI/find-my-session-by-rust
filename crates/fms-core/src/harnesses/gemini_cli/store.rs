//! Gemini CLI store discovery.
//!
//! Chats live at `tmp/<project>/chats/session-*.jsonl`. The project slug is
//! not an identity. `tmp/<project>/.project_root` is the working directory.
//! `history/`, settings, and account files are not sessions.

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::util::{expand_tilde, home_dir, iter_file_records};

pub(super) const HOME_ENV: &str = "FMS_GEMINI_CLI_HOME";

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".gemini"),
    }
}

pub(super) fn tmp_root() -> PathBuf {
    home_path().join("tmp")
}

pub(super) fn list_session_paths(home: &Path) -> FmsResult<Vec<PathBuf>> {
    let tmp = home.join("tmp");
    if !tmp.is_dir() {
        return Ok(Vec::new());
    }
    let Ok(projects) = std::fs::read_dir(&tmp) else {
        return Ok(Vec::new());
    };
    let mut pending = Vec::new();
    for project in projects.flatten() {
        let project_path = project.path();
        if !project_path.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(project_path.join("chats")) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if !path.is_file() || !is_session_log(&path) {
                continue;
            }
            pending.push((mtime_nanos(&path), path_key(&path), path));
        }
    }
    // Newest mtime first. Equal mtimes keep path order, matching the stable
    // sort in the Python adapter.
    pending.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    Ok(pending.into_iter().map(|(_, _, path)| path).collect())
}

fn is_session_log(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.starts_with("session-") && name.ends_with(".jsonl")
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

/// Trailing segment of `session-<timestamp>-<id>.jsonl`. This is the ref id.
pub(super) fn display_id(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let rest = stem.strip_prefix("session-").unwrap_or(&stem);
    rest.rsplit('-').next().unwrap_or(rest).to_string()
}

/// First header `sessionId`. `find` uses it when the file name's short id
/// does not already match the needle.
pub(super) fn header_session_id(path: &Path) -> String {
    for record in iter_file_records(path) {
        if let Some(value) = record.get("sessionId") {
            return session_id_text(value);
        }
    }
    String::new()
}

fn session_id_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(text) if !text.is_empty() => text.clone(),
        serde_json::Value::Bool(true) => "True".to_string(),
        serde_json::Value::Number(number) if !number.as_f64().is_some_and(|value| value == 0.0) => {
            number.to_string()
        }
        _ => String::new(),
    }
}

/// Authoritative cwd. The tmp directory name is only a slug.
pub(super) fn project_cwd(session_path: &Path) -> String {
    let Some(project) = session_path.parent().and_then(Path::parent) else {
        return String::new();
    };
    let root = project.join(".project_root");
    if !root.is_file() {
        return String::new();
    }
    let Ok(bytes) = std::fs::read(&root) else {
        return String::new();
    };
    String::from_utf8_lossy(&bytes).trim().to_string()
}
