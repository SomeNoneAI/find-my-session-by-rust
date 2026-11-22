//! Grok Build session discovery.
//!
//! Sessions live under `~/.grok/sessions/<cwd-group>/<session-id>/`. A group
//! name is the working directory, URL-encoded, or a short slug plus a `.cwd`
//! file when that encoded name would be too long. Empty placeholders and
//! subagent children are not sessions.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::UNIX_EPOCH;

use crate::util::{expand_tilde, home_dir, load_json_object};

pub(super) const HOME_ENV: &str = "FMS_GROK_HOME";

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".grok"),
    }
}

pub(super) fn sessions_root() -> PathBuf {
    home_path().join("sessions")
}

pub(super) fn load_json_file(path: &Path) -> Option<Map<String, Value>> {
    let bytes = std::fs::read(path).ok()?;
    load_json_object(&bytes)
}

pub(super) fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

/// Directory name, not `summary.json`'s `info.id`. `find` prefixes use this.
pub(super) fn session_id_for(path: &Path) -> String {
    if let Some(dir) = session_dir(path) {
        return file_name(&dir);
    }
    strip_hash(path)
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// A session directory is exactly `sessions/<group>/<id>` and holds
/// `summary.json` or `updates.jsonl`. Group notes and nested checkpoint
/// files are not sessions.
pub(super) fn session_dir(path: &Path) -> Option<PathBuf> {
    let base = strip_hash(path);
    let candidate = if base.is_dir() {
        base
    } else {
        base.parent()?.to_path_buf()
    };
    let root = sessions_root().canonicalize().ok()?;
    let resolved = candidate.canonicalize().ok()?;
    let relative = resolved.strip_prefix(&root).ok()?;
    if relative.components().count() != 2 {
        return None;
    }
    if candidate.join("summary.json").is_file() || candidate.join("updates.jsonl").is_file() {
        Some(candidate)
    } else {
        None
    }
}

pub(super) fn is_subagent_kind(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| text.trim().to_lowercase().starts_with("subagent"))
}

/// Kind and a sibling `subagents/<id>/` marker each hide a child on their own.
/// A fork (`parent_session_id` without a subagent kind) stays visible.
pub(super) fn is_subagent_session(session_dir: &Path, data: &Map<String, Value>) -> bool {
    if is_subagent_kind(data.get("session_kind")) {
        return true;
    }
    has_subagent_parent(session_dir)
}

pub(super) fn list_session_paths() -> Vec<PathBuf> {
    let root = sessions_root();
    if !root.is_dir() {
        return Vec::new();
    }
    let hidden = subagent_ids(&root);
    let mut pending = Vec::new();
    let Ok(groups) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    for group in groups.flatten() {
        let group_path = group.path();
        if !group_path.is_dir() {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(&group_path) else {
            continue;
        };
        for session in sessions.flatten() {
            let session_path = session.path();
            if !session_path.is_dir() {
                continue;
            }
            let name = file_name(&session_path);
            if hidden.contains(&name) {
                continue;
            }
            let updates = session_path.join("updates.jsonl");
            let summary = session_path.join("summary.json");
            if !updates.is_file() || !summary.is_file() {
                continue;
            }
            let Ok(meta) = std::fs::metadata(&updates) else {
                continue;
            };
            if meta.len() == 0 {
                continue;
            }
            let mtime = meta
                .modified()
                .ok()
                .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            pending.push((mtime, updates));
        }
    }
    pending.sort_by(|left, right| right.0.cmp(&left.0));

    let mut paths = Vec::new();
    for (_, updates) in pending {
        let Some(summary_path) = updates.parent().map(|dir| dir.join("summary.json")) else {
            continue;
        };
        let Some(data) = load_json_file(&summary_path) else {
            continue;
        };
        if is_subagent_kind(data.get("session_kind")) {
            continue;
        }
        paths.push(updates);
    }
    paths
}

/// `summary.json` cwd, then the group's `.cwd`, then a decoded absolute group name.
pub(super) fn group_cwd(group: &Path) -> String {
    let marker = group.join(".cwd");
    if marker.is_file() {
        if let Ok(bytes) = std::fs::read(&marker) {
            let text = String::from_utf8_lossy(&bytes).trim().to_string();
            if !text.is_empty() {
                return text;
            }
        }
    }
    let decoded = percent_decode(&file_name(group));
    if absolute_path_re().is_match(&decoded) {
        decoded
    } else {
        String::new()
    }
}

fn subagent_ids(root: &Path) -> HashSet<String> {
    let mut ids = HashSet::new();
    let Ok(groups) = std::fs::read_dir(root) else {
        return ids;
    };
    for group in groups.flatten() {
        if !group.path().is_dir() {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(group.path()) else {
            continue;
        };
        for session in sessions.flatten() {
            let subagents = session.path().join("subagents");
            if !subagents.is_dir() {
                continue;
            }
            let Ok(children) = std::fs::read_dir(&subagents) else {
                continue;
            };
            for child in children.flatten() {
                if child.path().is_dir() {
                    ids.insert(file_name(&child.path()));
                }
            }
        }
    }
    ids
}

fn has_subagent_parent(session_dir: &Path) -> bool {
    let Some(group) = session_dir.parent() else {
        return false;
    };
    let name = file_name(session_dir);
    if name.is_empty() {
        return false;
    }
    let Ok(siblings) = std::fs::read_dir(group) else {
        return false;
    };
    for sibling in siblings.flatten() {
        if sibling.file_name() == session_dir.file_name().unwrap_or_default() {
            continue;
        }
        let path = sibling.path();
        if path.is_dir() && path.join("subagents").join(&name).is_dir() {
            return true;
        }
    }
    false
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn strip_hash(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some((head, _)) = text.split_once('#') {
        expand_tilde(head)
    } else {
        path.to_path_buf()
    }
}

fn absolute_path_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:/|[A-Za-z]:[\\/])").expect("absolute path regex"))
}

/// `urllib.parse.unquote`: `%HH` bytes, `+` left alone, bad escapes kept.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_digit(bytes[index + 1]), hex_digit(bytes[index + 2]))
            {
                out.push((hi << 4) | lo);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}
