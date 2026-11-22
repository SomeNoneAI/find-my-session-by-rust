//! DeepSeek store discovery.
//!
//! Sessions live under `~/.dsh/sessions/<encoded-cwd>/session-<id>/`. The group
//! name is opaque. A directory is a session only when its name starts with
//! `session-` and it holds a non-empty transcript. The highest `session.vN`
//! file is authoritative; `session.jsonl.zstd` counts as version 1. Archive
//! membership comes from `storages/workspace.json` and degrades to "all active"
//! when that file is missing or unreadable.

use serde_json::Value;
use std::collections::HashSet;
use std::fs::Metadata;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::parser::bare_session_id;
use crate::util::{expand_tilde, home_dir, load_json_object};

pub(super) const HOME_ENV: &str = "FMS_DEEPSEEK_HOME";

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".dsh"),
    }
}

pub(super) fn session_roots() -> Vec<PathBuf> {
    vec![home_path().join("sessions")]
}

/// Directory name with the `session-` prefix removed. `find` matches this.
pub(super) fn session_id_for(path: &Path) -> String {
    path.parent()
        .and_then(|parent| parent.file_name())
        .map(|name| bare_session_id(&name.to_string_lossy()))
        .unwrap_or_default()
}

pub(super) fn list_session_paths() -> Vec<PathBuf> {
    let root = home_path().join("sessions");
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(groups) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut pending = Vec::new();
    for group in groups.flatten() {
        let group_path = group.path();
        if !group_path.is_dir() {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&group_path) else {
            continue;
        };
        for entry in entries.flatten() {
            let session_dir = entry.path();
            if !session_dir.is_dir() {
                continue;
            }
            let Some(name) = session_dir.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            if !name.starts_with("session-") {
                continue;
            }
            let Some(transcript) = best_transcript(&session_dir) else {
                continue;
            };
            pending.push((mtime_ns(&transcript), transcript));
        }
    }
    pending.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    pending.into_iter().map(|(_, path)| path).collect()
}

/// `global.archivedSessionIds`, compared case-insensitively after stripping
/// `session-`. A missing or damaged file means nothing is archived.
pub(super) fn archived_ids() -> HashSet<String> {
    let path = home_path().join("storages").join("workspace.json");
    let Ok(bytes) = std::fs::read(&path) else {
        return HashSet::new();
    };
    let Some(data) = load_json_object(&bytes) else {
        return HashSet::new();
    };
    let Some(global) = data.get("global").and_then(Value::as_object) else {
        return HashSet::new();
    };
    let Some(values) = global.get("archivedSessionIds").and_then(Value::as_array) else {
        return HashSet::new();
    };
    values
        .iter()
        .filter_map(Value::as_str)
        .map(|value| bare_session_id(value).to_lowercase())
        .collect()
}

pub(super) fn is_archived(session_id: &str) -> bool {
    archived_ids().contains(&session_id.to_lowercase())
}

fn best_transcript(session_dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(u64, u128, PathBuf)> = None;
    for entry in std::fs::read_dir(session_dir).ok()?.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
            continue;
        };
        let Some(version) = transcript_version(name) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.len() == 0 {
            continue;
        }
        let key = (version, mtime_of(&meta));
        let replace = match &best {
            None => true,
            Some((best_version, best_mtime, _)) => key > (*best_version, *best_mtime),
        };
        if replace {
            best = Some((version, key.1, path));
        }
    }
    best.map(|(_, _, path)| path)
}

/// `session.jsonl.zstd` is version 1. `session.vN.jsonl.zstd` is version N.
fn transcript_version(name: &str) -> Option<u64> {
    let rest = name.strip_prefix("session")?.strip_suffix(".jsonl.zstd")?;
    if rest.is_empty() {
        return Some(1);
    }
    let digits = rest.strip_prefix(".v")?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

fn mtime_ns(path: &Path) -> u128 {
    std::fs::metadata(path)
        .map(|meta| mtime_of(&meta))
        .unwrap_or(0)
}

fn mtime_of(meta: &Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
