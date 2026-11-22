//! Home resolution, transcript discovery, and per-session todo files.
//!
//! A transcript with no `sessions` row is still a session. The caller reads
//! `cwd` from the JSONL when the application database has nothing to say.
//! A zero-byte placeholder is still discovered. `summarize` rejects it, so
//! listing, search, and ref resolution skip it.

use std::path::{Path, PathBuf};

use super::parser::parse_todo;
use super::FamilyConfig;
use crate::error::FmsResult;
use crate::models::TodoItem;
use crate::util::{expand_tilde, home_dir};

const DB_FILE_NAME: &str = "workbuddy.db";
const MAX_TODOS: usize = 400;

pub(super) fn home_path(config: FamilyConfig) -> PathBuf {
    if let Ok(value) = std::env::var(config.home_env) {
        if !value.is_empty() {
            return expand_tilde(&value);
        }
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(config.default_home_dir)
}

pub(super) fn db_path(config: FamilyConfig) -> PathBuf {
    if let Ok(value) = std::env::var(config.app_db_env) {
        if !value.is_empty() {
            return expand_tilde(&value);
        }
    }
    home_path(config).join(DB_FILE_NAME)
}

pub(super) fn list_session_paths(home: &Path) -> FmsResult<Vec<PathBuf>> {
    let root = home.join("projects");
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let Ok(projects) = std::fs::read_dir(&root) else {
        return Ok(Vec::new());
    };

    let mut pending = Vec::new();
    for project in projects.flatten() {
        let dir = project.path();
        if !dir.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if !is_session_transcript(&path) {
                continue;
            }
            pending.push((mtime_secs(&path), path));
        }
    }
    pending.sort_by(|left, right| {
        right
            .0
            .total_cmp(&left.0)
            .then_with(|| left.1.cmp(&right.1))
    });
    Ok(pending.into_iter().map(|(_, path)| path).collect())
}

/// Top-level `projects/*/*.jsonl` only. Rollback logs and nested tool-result
/// blobs are not sessions. Zero-byte placeholders stay in the list so `doctor`
/// can report them; `summarize` is what rejects them.
fn is_session_transcript(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.ends_with(".jsonl") && !name.ends_with(".file-rollback.ndjson")
}

pub(super) fn load_todos(home: &Path, session_id: &str) -> Vec<TodoItem> {
    if session_id.is_empty() {
        return Vec::new();
    }
    let dir = home.join("tasks").join(session_id);
    if !dir.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };

    let mut files = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        files.push((mtime_secs(&path), path));
    }
    files.sort_by(|left, right| {
        left.0
            .total_cmp(&right.0)
            .then_with(|| left.1.cmp(&right.1))
    });
    if files.len() > MAX_TODOS {
        let drop_count = files.len() - MAX_TODOS;
        files.drain(0..drop_count);
    }

    let mut todos = Vec::new();
    for (_, path) in files {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        if let Some(item) = parse_todo(&value) {
            todos.push(item);
        }
    }
    todos
}

fn mtime_secs(path: &Path) -> f64 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_secs_f64())
        .unwrap_or(0.0)
}
