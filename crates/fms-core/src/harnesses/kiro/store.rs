use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::error::{FmsError, FmsResult};
use crate::util::{expand_tilde, home_dir, load_json_object};

pub(super) const HOME_ENV: &str = "FMS_KIRO_HOME";

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".kiro"),
    }
}

pub(super) fn session_roots() -> Vec<PathBuf> {
    vec![home_path().join("sessions")]
}

pub(super) fn display_id(raw_id: &str) -> String {
    raw_id.strip_prefix("sess_").unwrap_or(raw_id).to_string()
}

pub(super) fn metadata_path(path: &Path) -> FmsResult<PathBuf> {
    let expanded = expand_tilde(&path.to_string_lossy());
    let name = expanded
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if expanded.is_dir() && name.starts_with("sess_") {
        return Ok(expanded.join("session.json"));
    }
    if name == "session.json" || name == "messages.jsonl" {
        if let Some(parent) = expanded.parent() {
            return Ok(parent.join("session.json"));
        }
    }
    Err(FmsError::User(format!(
        "not a Kiro session source: {}",
        path.display()
    )))
}

pub(super) fn session_id_for(path: &Path) -> String {
    let Ok(meta) = metadata_path(path) else {
        return String::new();
    };
    meta.parent()
        .and_then(|p| p.file_name())
        .map(|n| display_id(&n.to_string_lossy()))
        .unwrap_or_default()
}

pub(super) fn read_metadata(path: &Path) -> FmsResult<Map<String, Value>> {
    let bytes = std::fs::read(path).map_err(|_| {
        FmsError::User(format!(
            "cannot read Kiro session metadata: {}",
            path.display()
        ))
    })?;
    load_json_object(&bytes).ok_or_else(|| {
        FmsError::User(format!(
            "cannot read Kiro session metadata: {}",
            path.display()
        ))
    })
}

pub(super) fn list_session_paths() -> Vec<PathBuf> {
    let root = home_path().join("sessions");
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(workspaces) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut pending: Vec<(u128, PathBuf)> = Vec::new();
    for workspace in workspaces.flatten() {
        let ws_path = workspace.path();
        if !ws_path.is_dir() {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(&ws_path) else {
            continue;
        };
        for session in sessions.flatten() {
            let sess_dir = session.path();
            if !sess_dir.is_dir() {
                continue;
            }
            let Some(name) = sess_dir.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("sess_") {
                continue;
            }
            let meta_path = sess_dir.join("session.json");
            if !meta_path.is_file() {
                continue;
            }
            let mtime = std::fs::metadata(&meta_path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            pending.push((mtime, meta_path));
        }
    }
    pending.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    pending.into_iter().map(|(_, p)| p).collect()
}
