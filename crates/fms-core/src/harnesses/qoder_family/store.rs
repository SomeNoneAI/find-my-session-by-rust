//! Home resolution, session discovery, and todo-file location.
//!
//! Session transcripts live at `projects/<encoded-cwd>/<session-id>.jsonl`.
//! Independent task execution logs (`task-*.session.execution.jsonl`, usually
//! under a nested `transcript/` directory) are not resumable sessions.

use std::path::{Path, PathBuf};

use super::parser::parse_todo_value;
use super::FamilyConfig;
use crate::error::FmsResult;
use crate::models::TodoItem;
use crate::util::{expand_tilde, home_dir};

const MAX_TODO_FILES: usize = 400;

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
            pending.push((mtime_nanos(&path), path));
        }
    }
    pending.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    Ok(pending.into_iter().map(|(_, path)| path).collect())
}

/// Top-level `projects/*/*.jsonl` only. Nested `transcript/` task logs are
/// never visited, and a task log dropped directly in the project directory
/// is rejected by name as well.
fn is_session_transcript(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.ends_with(".jsonl") && !is_task_execution_log(name)
}

fn is_task_execution_log(name: &str) -> bool {
    name.starts_with("task-") && name.ends_with(".session.execution.jsonl")
}

pub(super) fn load_todos(home: &Path, session_id: &str) -> Vec<TodoItem> {
    let dir = home.join("tasks").join(session_id);
    if session_id.is_empty() || !dir.is_dir() {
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
        let Some(index) = numeric_stem(&path) else {
            continue;
        };
        files.push((index, path));
    }
    files.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    if files.len() > MAX_TODO_FILES {
        files.drain(0..files.len() - MAX_TODO_FILES);
    }

    let mut todos = Vec::new();
    for (_, path) in files {
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        // Python `read_text(encoding="utf-8")` skips the file on invalid UTF-8.
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        if let Some(item) = parse_todo_value(&value, stem) {
            todos.push(item);
        }
    }
    todos
}

fn numeric_stem(path: &Path) -> Option<u64> {
    let stem = path.file_stem()?.to_str()?;
    if stem.is_empty() || !stem.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

fn mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
