//! MiniMax Code home, runtime database path, and dated session directories.
//!
//! Session ids prefer `manifest.json`. The folder suffix is unpadded base64url
//! of the raw `mvs_` id. `history_relative_dir` is joined under `sessions/`
//! and cannot escape that root.

use serde_json::{Map, Value};
use std::path::{Component, Path, PathBuf};
use walkdir::WalkDir;

use crate::error::{FmsError, FmsResult};
use crate::util::{expand_tilde, home_dir, load_json_object};

pub(super) const HOME_ENV: &str = "FMS_MINIMAX_CODE_HOME";
pub(super) const APP_DB_ENV: &str = "FMS_MINIMAX_CODE_APP_DB";

const DB_FILE: &str = "runtime-state.sqlite";
const TRANSCRIPT: &str = "messages.jsonl";
const FOLDER_MARKER: &str = "-session_";

pub(super) fn home_path() -> PathBuf {
    if let Ok(value) = std::env::var(HOME_ENV) {
        if !value.is_empty() {
            return expand_tilde(&value);
        }
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".minimax")
        .join("v2")
}

pub(super) fn sessions_root() -> PathBuf {
    home_path().join("sessions")
}

pub(super) fn session_roots() -> Vec<PathBuf> {
    vec![sessions_root()]
}

/// Override wins even when the file is missing, so a bad path does not fall
/// through to the database inside the home directory.
pub(super) fn db_path() -> Option<PathBuf> {
    if let Ok(value) = std::env::var(APP_DB_ENV) {
        if !value.is_empty() {
            let path = expand_tilde(&value);
            return path.is_file().then_some(path);
        }
    }
    let candidate = home_path().join("sqlite").join(DB_FILE);
    candidate.is_file().then_some(candidate)
}

pub(super) fn owns(path: &Path) -> bool {
    if path.file_name().and_then(|name| name.to_str()) != Some(TRANSCRIPT) {
        return false;
    }
    let Ok(resolved) = std::fs::canonicalize(path) else {
        return false;
    };
    for root in session_roots() {
        if let Ok(root) = std::fs::canonicalize(&root) {
            if resolved.starts_with(&root) {
                return true;
            }
        }
    }
    false
}

pub(super) fn raw_id(path: &Path) -> FmsResult<String> {
    if let Some(id) = manifest_session_id(path) {
        return Ok(id);
    }
    let folder = path
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(id) = decode_folder_id(&folder) {
        return Ok(id);
    }
    Err(FmsError::Parse(format!(
        "cannot determine minimax-code session id: {}",
        path.display()
    )))
}

pub(super) fn display_id(raw_id: &str) -> String {
    raw_id.strip_prefix("mvs_").unwrap_or(raw_id).to_string()
}

pub(super) fn decode_folder_id(folder: &str) -> Option<String> {
    let index = folder.rfind(FOLDER_MARKER)?;
    let encoded = &folder[index + FOLDER_MARKER.len()..];
    if encoded.is_empty() {
        return None;
    }
    for urlsafe in [true, false] {
        let Some(text) = decode_b64_utf8(encoded, urlsafe) else {
            continue;
        };
        if text.starts_with("mvs_") {
            return Some(text);
        }
    }
    None
}

pub(super) fn read_manifest(transcript: &Path) -> Option<Map<String, Value>> {
    let path = transcript.parent()?.join("manifest.json");
    let bytes = std::fs::read(path).ok()?;
    load_json_object(&bytes)
}

/// Join `history_relative_dir` under the sessions root. Absolute paths and
/// `..` components are rejected so a database row cannot point outside the store.
pub(super) fn transcript_path(sessions_root: &Path, relative: &str) -> Option<PathBuf> {
    if relative.trim().is_empty() {
        return None;
    }
    let relative_path = Path::new(relative);
    if relative_path.is_absolute() {
        return None;
    }
    let mut joined = sessions_root.to_path_buf();
    for component in relative_path.components() {
        match component {
            Component::Normal(part) => joined.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if !joined.starts_with(sessions_root) {
        return None;
    }
    Some(joined.join(TRANSCRIPT))
}

pub(super) fn glob_transcripts(root: &Path) -> Vec<PathBuf> {
    if !root.is_dir() {
        return Vec::new();
    }
    let mut paths = Vec::new();
    for entry in WalkDir::new(root).into_iter().filter_map(Result::ok) {
        if entry.file_type().is_file() && entry.file_name() == TRANSCRIPT {
            paths.push(entry.into_path());
        }
    }
    paths.sort_by(|left, right| {
        mtime_ns(right)
            .cmp(&mtime_ns(left))
            .then_with(|| left.cmp(right))
    });
    paths
}

fn manifest_session_id(transcript: &Path) -> Option<String> {
    let manifest = read_manifest(transcript)?;
    let id = manifest.get("sessionId")?.as_str()?.trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn mtime_ns(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn decode_b64_utf8(encoded: &str, urlsafe: bool) -> Option<String> {
    let mut padded = encoded.as_bytes().to_vec();
    while !padded.len().is_multiple_of(4) {
        padded.push(b'=');
    }
    let bytes = decode_b64(&padded, urlsafe)?;
    String::from_utf8(bytes).ok()
}

fn decode_b64(input: &[u8], urlsafe: bool) -> Option<Vec<u8>> {
    let mut output = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for &byte in input {
        if byte == b'=' {
            break;
        }
        let value = b64_value(byte, urlsafe)?;
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1u32 << bits) - 1;
        }
    }
    Some(output)
}

fn b64_value(byte: u8, urlsafe: bool) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' if !urlsafe => Some(62),
        b'/' if !urlsafe => Some(63),
        b'-' if urlsafe => Some(62),
        b'_' if urlsafe => Some(63),
        _ => None,
    }
}
