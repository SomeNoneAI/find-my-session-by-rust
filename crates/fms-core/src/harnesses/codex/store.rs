//! Codex session discovery.
//!
//! Rollouts live under `~/.codex/sessions` and `~/.codex/archived_sessions`.
//! Titles come from `session_index.jsonl`. `history.jsonl` is not a session.

use chrono::{DateTime, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

use crate::util::{expand_tilde, home_dir, load_json_object, parse_timestamp};
use crate::zstd_io::{scan_cache_key, ScanCacheKey};

pub(super) const HOME_ENV: &str = "FMS_CODEX_HOME";

struct ParsedName {
    session_id: String,
    segment_id: String,
    date: String,
    time: String,
}

pub(super) struct RolloutFile {
    pub path: PathBuf,
    pub session_id: String,
    pub segment_id: String,
    pub date: String,
    pub time: String,
    pub mtime_ns: u128,
    pub archived: bool,
}

#[derive(Clone)]
pub(super) struct IndexEntry {
    pub title: String,
    pub updated: Option<DateTime<Utc>>,
}

struct ListingCache {
    home: PathBuf,
    files: Arc<Vec<RolloutFile>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

static LISTING: Mutex<Option<ListingCache>> = Mutex::new(None);
static INDEX: Mutex<Option<(ScanCacheKey, HashMap<String, IndexEntry>)>> = Mutex::new(None);

fn rollout_re() -> &'static Regex {
    static RE: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(concat!(
            r"^rollout-([0-9]{4}-[0-9]{2}-[0-9]{2})T([0-9]{2}-[0-9]{2}-[0-9]{2})-",
            r"([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})",
            r"(?:_([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}))?",
            r"\.jsonl(?:\.zst)?$"
        ))
        .unwrap()
    })
}

pub(super) fn home_path() -> PathBuf {
    match std::env::var(HOME_ENV) {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".codex"),
    }
}

pub(super) fn session_roots() -> Vec<PathBuf> {
    let home = home_path();
    vec![home.join("sessions"), home.join("archived_sessions")]
}

#[cfg(test)]
pub(super) fn clear_listing_cache() {
    *lock(&LISTING) = None;
    *lock(&INDEX) = None;
}

fn parse_rollout_name(name: &str) -> Option<ParsedName> {
    let caps = rollout_re().captures(name)?;
    let session_id = caps.get(3)?.as_str().to_string();
    let segment_id = caps
        .get(4)
        .map(|item| item.as_str().to_string())
        .unwrap_or_else(|| session_id.clone());
    Some(ParsedName {
        session_id,
        segment_id,
        date: caps.get(1)?.as_str().to_string(),
        time: caps.get(2)?.as_str().to_string(),
    })
}

pub(super) fn session_id_for(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|item| item.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(parsed) = parse_rollout_name(&name) {
        return parsed.session_id;
    }
    match name.split_once(".jsonl") {
        Some((head, _)) => head.to_string(),
        None => name,
    }
}

fn mtime_nanos(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|modified| modified.duration_since(UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

pub(super) fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

pub(super) fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn path_is_archived(path: &Path, archived_root: Option<&Path>) -> bool {
    let Some(root) = archived_root else {
        return false;
    };
    let Ok(resolved) = path.canonicalize() else {
        return false;
    };
    resolved.starts_with(root)
}

pub(super) fn is_archived(path: &Path) -> bool {
    let root = home_path().join("archived_sessions").canonicalize().ok();
    path_is_archived(path, root.as_deref())
}

fn is_rollout_name(name: &str) -> bool {
    name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst"))
}

fn discover(home: &Path) -> Vec<RolloutFile> {
    let archived_root = home.join("archived_sessions").canonicalize().ok();
    let mut files = Vec::new();
    for root in [home.join("sessions"), home.join("archived_sessions")] {
        if !root.is_dir() {
            continue;
        }
        for entry in WalkDir::new(&root).into_iter().filter_map(Result::ok) {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path
                .file_name()
                .map(|item| item.to_string_lossy().into_owned())
            else {
                continue;
            };
            if !is_rollout_name(&name) {
                continue;
            }
            let Some(parsed) = parse_rollout_name(&name) else {
                continue;
            };
            files.push(RolloutFile {
                archived: path_is_archived(path, archived_root.as_deref()),
                mtime_ns: mtime_nanos(path),
                path: path.to_path_buf(),
                session_id: parsed.session_id,
                segment_id: parsed.segment_id,
                date: parsed.date,
                time: parsed.time,
            });
        }
    }
    files
}

pub(super) fn rollouts() -> Arc<Vec<RolloutFile>> {
    let home = home_path();
    {
        let guard = lock(&LISTING);
        if let Some(hit) = guard.as_ref() {
            if hit.home == home {
                return hit.files.clone();
            }
        }
    }
    let files = Arc::new(discover(&home));
    let mut guard = lock(&LISTING);
    if let Some(hit) = guard.as_ref() {
        if hit.home == home {
            return hit.files.clone();
        }
    }
    *guard = Some(ListingCache {
        home,
        files: files.clone(),
    });
    files
}

fn rank(file: &RolloutFile) -> (&str, &str, bool) {
    (file.date.as_str(), file.time.as_str(), !file.archived)
}

/// One path per thread. The newest filename stamp wins, and an active file
/// wins a tie against an archived file. Paths are then ordered by mtime.
pub(super) fn list_session_paths() -> Vec<PathBuf> {
    let files = rollouts();
    let mut best: HashMap<String, usize> = HashMap::new();
    for (index, file) in files.iter().enumerate() {
        match best.get(&file.session_id) {
            None => {
                best.insert(file.session_id.clone(), index);
            }
            Some(&previous) if rank(file) > rank(&files[previous]) => {
                best.insert(file.session_id.clone(), index);
            }
            Some(_) => {}
        }
    }
    let mut chosen: Vec<&RolloutFile> = best.values().map(|&index| &files[index]).collect();
    chosen.sort_by(|left, right| right.mtime_ns.cmp(&left.mtime_ns));
    chosen.into_iter().map(|file| file.path.clone()).collect()
}

/// Map a session id or segment id to the rollout file that owns it.
///
/// A root file (no `_segment` suffix) overwrites the session id. A continuation
/// file only fills the session id when no earlier file claimed it, and always
/// owns its own segment id.
pub(super) fn thread_map() -> HashMap<String, PathBuf> {
    let mut map = HashMap::new();
    for file in rollouts().iter() {
        if file.segment_id == file.session_id {
            map.insert(file.session_id.clone(), file.path.clone());
        } else {
            map.entry(file.session_id.clone())
                .or_insert_with(|| file.path.clone());
            map.insert(file.segment_id.clone(), file.path.clone());
        }
    }
    map
}

fn read_index(path: &Path) -> HashMap<String, IndexEntry> {
    let mut entries = HashMap::new();
    let Ok(file) = std::fs::File::open(path) else {
        return entries;
    };
    let reader = std::io::BufReader::new(file);
    for line in std::io::BufRead::split(reader, b'\n') {
        let Ok(raw) = line else {
            break;
        };
        let Some(record) = load_json_object(&raw) else {
            continue;
        };
        let Some(session_id) = record.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(title) = record.get("thread_name").and_then(Value::as_str) else {
            continue;
        };
        let title = title.trim();
        if title.is_empty() {
            continue;
        }
        entries.insert(
            session_id.to_string(),
            IndexEntry {
                title: title.to_string(),
                updated: record.get("updated_at").and_then(parse_timestamp),
            },
        );
    }
    entries
}

pub(super) fn index_entries() -> HashMap<String, IndexEntry> {
    let path = home_path().join("session_index.jsonl");
    let Some(key) = scan_cache_key(&path) else {
        return HashMap::new();
    };
    {
        let guard = lock(&INDEX);
        if let Some((cached_key, entries)) = guard.as_ref() {
            if cached_key == &key {
                return entries.clone();
            }
        }
    }
    let entries = read_index(&path);
    let mut guard = lock(&INDEX);
    *guard = Some((key, entries.clone()));
    entries
}

pub(super) fn meta_payload(record: &Map<String, Value>) -> Option<Map<String, Value>> {
    if record.get("type").and_then(Value::as_str) != Some("session_meta") {
        return None;
    }
    record.get("payload").and_then(Value::as_object).cloned()
}
