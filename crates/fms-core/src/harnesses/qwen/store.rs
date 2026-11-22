//! Qwen Code store discovery.
//!
//! Session logs live under `projects/`. Todos are sidecar files: 0.x writes
//! one `todos/<session-id>.json`, 1.0-preview writes `tasks/<session-id>/<n>.json`.
//! The tasks directory wins when both exist. Per-session state directories
//! (`<session-uuid>/` beside the flat log) are product state and are not read.

use serde_json::Value;
use std::path::{Path, PathBuf};

use super::parser::{normalize_todo_status, todo_subject};
use crate::error::FmsResult;
use crate::models::TodoItem;
use crate::util::{expand_tilde, home_dir};

pub(super) const HOME_ENV: &str = "FMS_QWEN_HOME";
pub(super) const MAX_TODOS: usize = 400;

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".qwen"),
    }
}

pub(super) fn list_session_paths(home: &Path) -> FmsResult<Vec<PathBuf>> {
    let projects = home.join("projects");
    if !projects.is_dir() {
        return Ok(Vec::new());
    }
    let Ok(entries) = std::fs::read_dir(&projects) else {
        return Ok(Vec::new());
    };
    let mut pending = Vec::new();
    for entry in entries.flatten() {
        let project = entry.path();
        if !project.is_dir() {
            continue;
        }
        // 0.x: projects/<encoded-cwd>/chats/<uuid>.jsonl
        collect_jsonl_files(&project.join("chats"), &mut pending);
        // 1.0-preview: projects/<encoded-cwd>/<uuid>.jsonl, skipping the
        // sibling `<uuid>/` state directory (`state.json`, `compression-v2/`).
        collect_jsonl_files(&project, &mut pending);
    }
    pending.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(pending.into_iter().map(|(_, path)| path).collect())
}

fn collect_jsonl_files(dir: &Path, out: &mut Vec<(u128, PathBuf)>) {
    if !dir.is_dir() {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        // Directories include 0.x `chats/` (scanned separately) and 1.0
        // same-name state dirs. Never descend into them.
        if path.is_dir() || !is_jsonl(&path) {
            continue;
        }
        let mtime = std::fs::metadata(&path)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        out.push((mtime, path));
    }
}

fn is_jsonl(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
}

pub(super) fn load_todos(home: &Path, session_id: &str) -> Vec<TodoItem> {
    let tasks_dir = home.join("tasks").join(session_id);
    if tasks_dir.is_dir() {
        return load_task_rows(&tasks_dir);
    }
    load_todo_file(&home.join("todos").join(format!("{session_id}.json")))
}

fn load_todo_file(path: &Path) -> Vec<TodoItem> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(todos) = value.get("todos").and_then(Value::as_array) else {
        return Vec::new();
    };
    let start = todos.len().saturating_sub(MAX_TODOS);
    let mut rows = Vec::new();
    for todo in &todos[start..] {
        let Some(todo) = todo.as_object() else {
            continue;
        };
        let subject = todo_subject(todo.get("content"));
        if subject.is_empty() {
            continue;
        }
        rows.push(TodoItem {
            id: None,
            subject,
            description: None,
            status: normalize_todo_status(todo.get("status")),
        });
    }
    rows
}

fn load_task_rows(tasks_dir: &Path) -> Vec<TodoItem> {
    let Ok(entries) = std::fs::read_dir(tasks_dir) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") || !path.is_file() {
            continue;
        }
        paths.push(path);
    }
    paths.sort_by_key(|path| task_sort_key(path));
    if paths.len() > MAX_TODOS {
        let drop_count = paths.len() - MAX_TODOS;
        paths.drain(0..drop_count);
    }
    let mut rows = Vec::new();
    for path in paths {
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        let Ok(Value::Object(data)) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let subject = todo_subject(data.get("subject"));
        if subject.is_empty() {
            continue;
        }
        let stage = data
            .get("businessInfo")
            .and_then(Value::as_object)
            .and_then(|info| info.get("stage"));
        rows.push(TodoItem {
            id: None,
            subject,
            description: None,
            status: normalize_todo_status(stage),
        });
    }
    rows
}

fn task_sort_key(path: &Path) -> (u8, u128, String) {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("")
        .to_string();
    if !stem.is_empty() && stem.bytes().all(|byte| byte.is_ascii_digit()) {
        let number = stem.parse::<u128>().unwrap_or(u128::MAX);
        (0, number, stem)
    } else {
        (1, 0, stem)
    }
}
