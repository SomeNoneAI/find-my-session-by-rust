use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::parser::normalize_todos;
use crate::error::FmsResult;
use crate::models::TodoItem;
use crate::util::{expand_tilde, home_dir};

pub(super) const HOME_ENV: &str = "FMS_CLAUDE_HOME";

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".claude"),
    }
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
            let Ok(meta) = std::fs::metadata(&path) else {
                continue;
            };
            if !meta.is_file() || !is_listed_transcript(&path) {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            pending.push((mtime, path));
        }
    }
    pending.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(pending.into_iter().map(|(_, path)| path).collect())
}

pub(super) fn is_listed_transcript(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.ends_with(".jsonl") && !name.starts_with("agent-")
}

pub(super) fn is_subagent_path(path: &Path) -> bool {
    let name_is_agent = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("agent-"));
    let ext_is_jsonl = path.extension().and_then(|ext| ext.to_str()) == Some("jsonl");
    if name_is_agent && ext_is_jsonl {
        return true;
    }
    path.parent().is_some_and(|parent| {
        parent
            .components()
            .any(|component| component.as_os_str() == "subagents")
    })
}

pub(super) fn todos_for(
    home: &Path,
    session_id: &str,
    transcript_todos: Vec<TodoItem>,
) -> Vec<TodoItem> {
    let candidates = todo_candidates(&home.join("todos"), session_id);
    if candidates.is_empty() {
        return transcript_todos;
    }
    let mut newest: Option<(SystemTime, PathBuf)> = None;
    for path in candidates {
        let Ok(meta) = std::fs::metadata(&path) else {
            return transcript_todos;
        };
        let Ok(modified) = meta.modified() else {
            return transcript_todos;
        };
        let replace = match &newest {
            None => true,
            Some((best, _)) => modified > *best,
        };
        if replace {
            newest = Some((modified, path));
        }
    }
    let Some((_, path)) = newest else {
        return transcript_todos;
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return transcript_todos;
    };
    // Invalid UTF-8 is a read failure in Python (`UnicodeDecodeError`), so the
    // transcript TodoWrite list is kept instead of a lossy decode.
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return transcript_todos;
    };
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return transcript_todos;
    };
    normalize_todos(&value)
}

fn todo_candidates(dir: &Path, session_id: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let exact = format!("{session_id}.json");
    let prefix = format!("{session_id}-agent-");
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if path.is_file() && name.ends_with(".json") && (name == exact || name.starts_with(&prefix))
        {
            out.push(path);
        }
    }
    out
}
