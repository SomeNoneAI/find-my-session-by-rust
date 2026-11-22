//! Cline session discovery.
//!
//! The desktop app and the CLI share `~/.cline/data/sessions/<id>/`. Only
//! `<id>/<id>.messages.json` is a session. A sibling `<agent>__<id>.messages.json`
//! is a team or subagent transcript and is never listed. `data/db` is not opened.

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::util::{expand_tilde, home_dir};

pub(super) const HOME_ENV: &str = "FMS_CLINE_HOME";
pub(super) const MESSAGES_SUFFIX: &str = ".messages.json";
pub(super) const COMPACTION_SUFFIX: &str = ".compaction.json";

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".cline"),
    }
}

pub(super) fn sessions_root() -> PathBuf {
    home_path().join("data").join("sessions")
}

/// Canonical transcript paths, newest messages file first.
///
/// A directory is a session only when `<dir>/<dir>.messages.json` exists.
/// Team logs stored beside that file use a different stem and are ignored.
pub(super) fn list_session_paths() -> FmsResult<Vec<PathBuf>> {
    let root = sessions_root();
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok(Vec::new());
    };
    let mut pending = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let messages = dir.join(format!("{}{MESSAGES_SUFFIX}", name.to_string_lossy()));
        if !messages.is_file() {
            continue;
        }
        let stamp = mtime_nanos(&messages);
        let key = messages.to_string_lossy().into_owned();
        pending.push((stamp, key, messages));
    }
    pending.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    Ok(pending.into_iter().map(|(_, _, path)| path).collect())
}

fn mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

pub(super) fn session_id_for(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    for suffix in [MESSAGES_SUFFIX, COMPACTION_SUFFIX] {
        if let Some(stripped) = name.strip_suffix(suffix) {
            return stripped.to_string();
        }
    }
    if let Some(stripped) = name.strip_suffix(".json") {
        return stripped.to_string();
    }
    name
}

/// Short ref. Prefer the trailing `_suffix` when it is at least 4 characters.
pub(super) fn ref_id(session_id: &str) -> String {
    if let Some((_, tail)) = session_id.rsplit_once('_') {
        if tail != session_id && tail.chars().count() >= 4 {
            return tail.to_string();
        }
    }
    last_chars(session_id, 8)
}

fn last_chars(value: &str, count: usize) -> String {
    let total = value.chars().count();
    value.chars().skip(total.saturating_sub(count)).collect()
}

/// Prefix lookup keys: raw id, suffix ref, and the id with `session_` removed.
pub(super) fn id_keys(session_id: &str) -> Vec<String> {
    let mut keys = vec![session_id.to_string(), ref_id(session_id)];
    if let Some(stripped) = session_id.strip_prefix("session_") {
        keys.push(stripped.to_string());
    }
    keys
}

pub(super) fn messages_path(path: &Path) -> PathBuf {
    let path = expand_tilde(&path.to_string_lossy());
    if path.is_dir() {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        return path.join(format!("{name}{MESSAGES_SUFFIX}"));
    }
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if name.ends_with(MESSAGES_SUFFIX) {
        return path;
    }
    let session_id = session_id_for(&path);
    path.parent()
        .unwrap_or_else(|| Path::new(""))
        .join(format!("{session_id}{MESSAGES_SUFFIX}"))
}

pub(super) fn compaction_path(messages: &Path) -> PathBuf {
    sibling(messages, COMPACTION_SUFFIX)
}

pub(super) fn meta_path(messages: &Path) -> PathBuf {
    sibling(messages, ".json")
}

fn sibling(messages: &Path, suffix: &str) -> PathBuf {
    let session_id = session_id_for(messages);
    messages
        .parent()
        .unwrap_or_else(|| Path::new(""))
        .join(format!("{session_id}{suffix}"))
}
