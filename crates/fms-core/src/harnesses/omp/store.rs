//! Oh My Pi session-store discovery.
//!
//! `PI_CODING_AGENT_SESSION_DIR` wins when it is non-empty. Otherwise sessions
//! live under `<FMS_OMP_HOME>/sessions`, falling back to `~/.omp/agent/sessions`.
//! Only `*.jsonl` files directly inside a workspace directory are sessions.
//! A file under `subagents/`, or whose parent directory has a sibling
//! `<name>.jsonl`, is a subagent transcript and is never listed.

use regex::Regex;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use crate::error::FmsResult;
use crate::util::{expand_tilde, home_dir};

pub(super) const HOME_ENV: &str = "FMS_OMP_HOME";
pub(super) const SESSION_DIR_ENV: &str = "PI_CODING_AGENT_SESSION_DIR";

fn timestamp_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}T[^_]*_").unwrap())
}

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".omp")
            .join("agent"),
    }
}

pub(super) fn sessions_root() -> PathBuf {
    match std::env::var(SESSION_DIR_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_path().join("sessions"),
    }
}

pub(super) fn list_session_paths() -> FmsResult<Vec<PathBuf>> {
    let root = sessions_root();
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let Ok(workspaces) = std::fs::read_dir(&root) else {
        return Ok(Vec::new());
    };
    let mut pending = Vec::new();
    for workspace in workspaces.flatten() {
        let dir = workspace.path();
        if !dir.is_dir() || name_is_hidden(&workspace.file_name()) {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&dir) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if name_is_hidden(&file.file_name()) || !is_jsonl(&path) || !path.is_file() {
                continue;
            }
            if is_subagent_path(&path) {
                continue;
            }
            pending.push((mtime_nanos(&path), path));
        }
    }
    pending.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    Ok(pending.into_iter().map(|(_, path)| path).collect())
}

pub(super) fn session_id_from_path(path: &Path) -> String {
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(prefix) = timestamp_prefix_re().find(&stem) {
        return stem[prefix.end()..].to_string();
    }
    if let Some((_, rest)) = stem.split_once('_') {
        return rest.to_string();
    }
    stem
}

pub(super) fn is_subagent_path(path: &Path) -> bool {
    let components: Vec<_> = path.components().collect();
    if components.len() >= 2 {
        for component in &components[..components.len() - 1] {
            if let Component::Normal(name) = component {
                if *name == "subagents" {
                    return true;
                }
            }
        }
    }
    let Some(parent) = path.parent() else {
        return false;
    };
    let Some(parent_name) = parent.file_name() else {
        return false;
    };
    let Some(grandparent) = parent.parent() else {
        return false;
    };
    grandparent
        .join(format!("{}.jsonl", parent_name.to_string_lossy()))
        .is_file()
}

fn name_is_hidden(name: &std::ffi::OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

fn is_jsonl(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")
}

fn mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
