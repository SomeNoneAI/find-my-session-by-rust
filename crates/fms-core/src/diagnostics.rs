//! Sanitized diagnostics for session-store readability (Rust-native environment).

use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::error::FmsError;
use crate::util::{home_dir, one_line};
use crate::VERSION;

pub const CATEGORY_DECODER_MISSING: &str = "decoder-missing";
pub const CATEGORY_UNREADABLE: &str = "unreadable";
pub const CATEGORY_PARSE_ERROR: &str = "parse-error";
pub const CATEGORY_UNKNOWN: &str = "unknown";

pub fn hint_for(reason: &str, detail: &str) -> &'static str {
    if reason == CATEGORY_DECODER_MISSING {
        let hint = "pure-Rust zstd decoder error";
        if !detail.to_lowercase().contains(&hint.to_lowercase()) {
            return hint;
        }
    }
    ""
}

pub fn classify(err: &FmsError) -> &'static str {
    let text = err.to_string().to_lowercase();
    if matches!(err, FmsError::DecoderMissing(_)) || text.contains("decoder unavailable") {
        return CATEGORY_DECODER_MISSING;
    }
    if text.contains("decompress") || text.contains("zstandard data") {
        return CATEGORY_PARSE_ERROR;
    }
    match err {
        FmsError::Io(_) => CATEGORY_UNREADABLE,
        FmsError::Parse(_) => CATEGORY_PARSE_ERROR,
        FmsError::User(_) => CATEGORY_PARSE_ERROR,
        FmsError::DecoderMissing(_) => CATEGORY_DECODER_MISSING,
    }
}

pub fn sanitize_detail(err: &FmsError, path: Option<&Path>) -> String {
    let mut text = err.to_string();
    if let Some(p) = path {
        let full = p.to_string_lossy();
        text = text.replace(full.as_ref(), "<session>");
        if let Some(parent) = p.parent() {
            let parent_str = parent.to_string_lossy();
            if !parent_str.is_empty() {
                text = text.replace(parent_str.as_ref(), "<session-dir>");
            }
        }
    }
    one_line(&text, 160)
}

pub fn store_home(path: &Path) -> String {
    let Some(home) = home_dir() else {
        return "<custom>".to_string();
    };
    let Ok(rel) = path.strip_prefix(&home) else {
        return "<custom>".to_string();
    };
    if rel.as_os_str().is_empty() {
        return "~".to_string();
    }
    let posix = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    format!("~/{posix}")
}

#[derive(Debug, Clone)]
pub struct SkippedEntry {
    pub harness: String,
    pub reason: String,
    pub detail: String,
    pub path: Option<PathBuf>,
}

#[derive(Debug, Default)]
struct ScanReportInner {
    candidates: usize,
    readable: usize,
    skipped: Vec<SkippedEntry>,
}

/// Thread-safe scan counters and sanitized skip details.
#[derive(Debug, Default)]
pub struct ScanReport {
    inner: Mutex<ScanReportInner>,
}

impl ScanReport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_candidates(&self, n: usize) {
        self.inner.lock().unwrap().candidates += n;
    }

    pub fn note_readable(&self) {
        self.inner.lock().unwrap().readable += 1;
    }

    pub fn record(&self, harness: &str, err: &FmsError, path: Option<&Path>) {
        let entry = SkippedEntry {
            harness: harness.to_string(),
            reason: classify(err).to_string(),
            detail: sanitize_detail(err, path),
            path: path.map(Path::to_path_buf),
        };
        self.inner.lock().unwrap().skipped.push(entry);
    }

    pub fn note_store_error(&self, harness: &str) {
        let entry = SkippedEntry {
            harness: harness.to_string(),
            reason: CATEGORY_UNREADABLE.to_string(),
            detail: "cannot enumerate session store".to_string(),
            path: None,
        };
        self.inner.lock().unwrap().skipped.push(entry);
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let guard = self.inner.lock().unwrap();
        (guard.candidates, guard.readable, guard.skipped.len())
    }

    pub fn has_skipped(&self) -> bool {
        !self.inner.lock().unwrap().skipped.is_empty()
    }

    pub fn skipped_len(&self) -> usize {
        self.inner.lock().unwrap().skipped.len()
    }

    pub fn grouped(&self) -> Vec<(String, String, usize, String, Vec<PathBuf>)> {
        let guard = self.inner.lock().unwrap();
        let mut order: Vec<(String, String)> = Vec::new();
        let mut groups: BTreeMap<(String, String), (usize, String, Vec<PathBuf>)> = BTreeMap::new();
        for entry in &guard.skipped {
            let key = (entry.harness.clone(), entry.reason.clone());
            if !groups.contains_key(&key) {
                order.push(key.clone());
            }
            let slot = groups
                .entry(key)
                .or_insert_with(|| (0, entry.detail.clone(), Vec::new()));
            slot.0 += 1;
            if let Some(p) = &entry.path {
                slot.2.push(p.clone());
            }
        }
        order
            .into_iter()
            .filter_map(|key| {
                groups
                    .remove(&key)
                    .map(|(count, detail, paths)| (key.0, key.1, count, detail, paths))
            })
            .collect()
    }

    pub fn issue_dicts(&self) -> Vec<Value> {
        let guard = self.inner.lock().unwrap();
        let mut order: Vec<(String, String)> = Vec::new();
        let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
        for entry in &guard.skipped {
            let key = (entry.reason.clone(), entry.detail.clone());
            if !counts.contains_key(&key) {
                order.push(key.clone());
            }
            *counts.entry(key).or_insert(0) += 1;
        }
        order
            .into_iter()
            .map(|(reason, detail)| {
                let count = counts[&(reason.clone(), detail.clone())];
                let hint = hint_for(&reason, &detail);
                let mut obj = serde_json::Map::new();
                obj.insert("reason".into(), json!(reason));
                obj.insert("count".into(), json!(count));
                obj.insert("detail".into(), json!(detail));
                if !hint.is_empty() {
                    obj.insert("hint".into(), json!(hint));
                }
                Value::Object(obj)
            })
            .collect()
    }
}

pub fn zstd_status() -> Value {
    json!({
        "available": true,
        "native": true,
        "backend": "ruzstd",
        "hint": "",
    })
}

pub fn environment() -> Value {
    json!({
        "fms": VERSION,
        "runtime": format!("rust {}", env!("FMS_RUSTC_VERSION")),
        "platform": format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        "zstd": zstd_status(),
    })
}

fn render_fingerprint_lines(fingerprint: &Value, indent: &str) -> Vec<String> {
    let Some(kinds) = fingerprint.get("kinds").and_then(Value::as_object) else {
        return Vec::new();
    };
    if kinds.is_empty() {
        return Vec::new();
    }

    let summary_parts: Vec<String> = kinds
        .iter()
        .map(|(name, entry)| {
            let files = entry.get("files").and_then(Value::as_u64).unwrap_or(0);
            format!("{name} x{files}")
        })
        .collect();
    let mut lines = vec![format!("{indent}fingerprint: {}", summary_parts.join(", "))];
    let inner = format!("{indent}  ");

    for (name, entry) in kinds {
        if let Some(tables) = entry.get("tables").and_then(Value::as_array) {
            let records = entry.get("records").and_then(Value::as_u64).unwrap_or(0);
            lines.push(format!("{inner}{name}: {records} rows; tables:"));
            for table in tables.iter().take(8) {
                let tname = table.get("name").and_then(Value::as_str).unwrap_or("?");
                let trows = table.get("rows").and_then(Value::as_u64).unwrap_or(0);
                let cols = table
                    .get("columns")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .map(|c| {
                                let cname = c.get("name").and_then(Value::as_str).unwrap_or("");
                                let ctype = c.get("type").and_then(Value::as_str).unwrap_or("");
                                let ctype = if ctype.is_empty() { "?" } else { ctype };
                                format!("{cname} {ctype}").trim().to_string()
                            })
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                lines.push(format!("{inner}  {tname}: {trows} rows ({cols})"));
            }
            if entry
                .get("truncated_tables")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                lines.push(format!("{inner}  … more tables"));
            }
            continue;
        }
        let Some(fields) = entry.get("fields").and_then(Value::as_object) else {
            continue;
        };
        let records = entry.get("records").and_then(Value::as_u64).unwrap_or(0);
        let unparsed = entry
            .get("records_unparsed")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let mut header = format!("{inner}{name}: {records} records sampled");
        if unparsed > 0 {
            header.push_str(&format!(", {unparsed} unparsed"));
        }
        header.push_str("; fields:");
        lines.push(header);

        for (shown, (field_name, types_val)) in fields.iter().enumerate() {
            if shown >= 8 {
                lines.push(format!("{inner}  … more field names"));
                break;
            }
            let rendered = types_val
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(t, c)| format!("{t} x{}", c.as_u64().unwrap_or(0)))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            lines.push(format!("{inner}  {field_name}: {rendered}"));
        }
        if fields.is_empty() {
            lines.push(format!("{inner}  (no top-level JSON objects)"));
        } else if entry
            .get("truncated_fields")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            if let Some(last) = lines.last_mut() {
                last.push_str(" …");
            }
        }
    }
    lines
}

pub fn render_doctor_text(payload: &Value) -> String {
    let mut lines = vec![
        format!(
            "fms {}",
            payload.get("fms").and_then(Value::as_str).unwrap_or("?")
        ),
        format!(
            "runtime: {}",
            payload
                .get("runtime")
                .and_then(Value::as_str)
                .unwrap_or("?")
        ),
        format!(
            "platform: {}",
            payload
                .get("platform")
                .and_then(Value::as_str)
                .unwrap_or("?")
        ),
    ];

    if let Some(zstd) = payload.get("zstd").and_then(Value::as_object) {
        if zstd
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            let backend = zstd
                .get("backend")
                .and_then(Value::as_str)
                .unwrap_or("native");
            lines.push(format!("zstd: available (native/{backend})"));
        } else {
            let hint = zstd
                .get("hint")
                .and_then(Value::as_str)
                .unwrap_or("no decoder found");
            lines.push(format!("zstd: missing ({hint})"));
        }
    }

    if let Some(stores) = payload.get("stores").and_then(Value::as_array) {
        for store in stores {
            lines.push(String::new());
            let present = store
                .get("present")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let state = if present { "present" } else { "not found" };
            let harness = store.get("harness").and_then(Value::as_str).unwrap_or("?");
            let store_hint = store.get("store").and_then(Value::as_str).unwrap_or("?");
            lines.push(format!("{harness} ({store_hint}) [{state}]"));
            lines.push(format!(
                "  candidates: {}, readable: {}, skipped: {}",
                store.get("candidates").and_then(Value::as_u64).unwrap_or(0),
                store.get("readable").and_then(Value::as_u64).unwrap_or(0),
                store.get("skipped").and_then(Value::as_u64).unwrap_or(0),
            ));
            if let Some(issues) = store.get("issues").and_then(Value::as_array) {
                for issue in issues {
                    let reason = issue.get("reason").and_then(Value::as_str).unwrap_or("?");
                    let count = issue.get("count").and_then(Value::as_u64).unwrap_or(0);
                    let detail = issue.get("detail").and_then(Value::as_str).unwrap_or("");
                    let mut line = format!("  - {reason} x{count}: {detail}");
                    if let Some(hint) = issue.get("hint").and_then(Value::as_str) {
                        if !hint.is_empty() {
                            line.push_str(&format!(" — {hint}"));
                        }
                    }
                    lines.push(line);
                }
            }
            if let Some(fp) = store.get("fingerprint") {
                lines.extend(render_fingerprint_lines(fp, "  "));
            }
        }
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}
