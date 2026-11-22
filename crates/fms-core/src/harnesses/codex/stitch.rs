//! Resume-segment stitching.
//!
//! A resumed Codex thread starts a new rollout. `session_meta.history_base`
//! points at the immediately previous segment, with exclusive ordinal and byte
//! caps. The chain is walked newest to oldest, then reversed so callers read
//! the thread once from the beginning.

use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::PathBuf;

use super::loader::session_meta;
use super::store::thread_map;

pub(super) struct Segment {
    pub path: PathBuf,
    pub ordinal_cap: Option<i64>,
    pub byte_cap: Option<u64>,
}

fn history_caps(meta: &Map<String, Value>) -> Option<(String, Option<i64>, Option<u64>)> {
    let base = meta.get("history_base")?.as_object()?;
    let thread_id = base.get("thread_id")?.as_str()?.to_string();
    let ordinal_cap = base.get("end_ordinal_exclusive").and_then(Value::as_i64);
    let byte_cap = base.get("end_byte_offset").and_then(Value::as_u64);
    let byte_cap = byte_cap.filter(|offset| *offset > 0);
    Some((thread_id, ordinal_cap, byte_cap))
}

pub(super) fn chain(
    start: &std::path::Path,
    start_meta: Option<&Map<String, Value>>,
) -> Vec<Segment> {
    let map = thread_map();
    let mut segments = Vec::new();
    let mut current = Some(start.to_path_buf());
    let mut ordinal_cap = None;
    let mut byte_cap = None;
    let mut use_start_meta = start_meta.is_some();
    let mut visited = HashSet::new();

    while let Some(path) = current.take() {
        if !visited.insert(path.clone()) {
            break;
        }
        segments.push(Segment {
            path: path.clone(),
            ordinal_cap,
            byte_cap,
        });
        let owned;
        let meta = if use_start_meta {
            use_start_meta = false;
            start_meta
        } else {
            owned = session_meta(&path);
            owned.as_ref()
        };
        let Some(meta) = meta else {
            break;
        };
        let Some((thread_id, next_ordinal, next_bytes)) = history_caps(meta) else {
            break;
        };
        let Some(parent) = map.get(&thread_id) else {
            break;
        };
        ordinal_cap = next_ordinal;
        byte_cap = next_bytes;
        current = Some(parent.clone());
    }

    segments.reverse();
    segments
}
