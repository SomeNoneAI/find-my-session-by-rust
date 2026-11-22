//! Read-only metadata and archive flags from `conversation_summaries.db`.
//!
//! A missing, unreadable, or older database contributes no titles and no
//! archive flags. The snapshot is cached by database path and by whether this
//! edition reads `conversations_fts`. Desktop (`archive_source = true`) and
//! the CLI (`false`) can scan in one process without evicting each other.
//! Entries expire when the file's mtime or size changes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use chrono::{DateTime, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::Connection;

use crate::sqlite_ro::open_readonly;
use crate::util::{parse_timestamp_num, parse_timestamp_str};

const OPEN_TIMEOUT_MS: u64 = 1000;
const SUMMARY_TABLE: &str = "conversation_summaries";
const ARCHIVE_TABLE: &str = "conversations_fts";
const WANTED_COLUMNS: &[&str] = &[
    "conversation_id",
    "title",
    "preview",
    "last_modified_time",
    "workspace_uris",
    "nesting_depth",
    "parent_conversation_id",
    "project_id",
];

#[derive(Debug, Clone, Default)]
pub(super) struct SummaryRow {
    pub title: String,
    pub preview: String,
    pub last_modified: Option<DateTime<Utc>>,
    pub workspace_uris: String,
    pub nesting_depth: Option<i64>,
    pub parent_conversation_id: String,
    /// `None` when the column is missing or NULL. An empty string is a migrated
    /// IDE row and is different from a missing column.
    pub project_id: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Snapshot {
    pub rows: HashMap<String, SummaryRow>,
    pub archived: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    archive_source: bool,
}

struct CacheEntry {
    mtime_ns: u128,
    size: u64,
    snapshot: Snapshot,
}

fn cache() -> &'static Mutex<HashMap<CacheKey, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<CacheKey, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(super) fn snapshot(path: &Path, archive_source: bool) -> Snapshot {
    if !path.is_file() {
        return Snapshot::default();
    }
    let Ok(meta) = std::fs::metadata(path) else {
        return Snapshot::default();
    };
    let mtime_ns = mtime_nanos(&meta);
    let size = meta.len();
    let key = CacheKey {
        path: path.to_path_buf(),
        archive_source,
    };
    if let Some(hit) = cached(&key, mtime_ns, size) {
        return hit;
    }
    let fresh = read_snapshot(path, archive_source);
    remember(key, mtime_ns, size, fresh.clone());
    fresh
}

fn cached(key: &CacheKey, mtime_ns: u128, size: u64) -> Option<Snapshot> {
    let guard = cache().lock().unwrap_or_else(|err| err.into_inner());
    let entry = guard.get(key)?;
    if entry.mtime_ns == mtime_ns && entry.size == size {
        Some(entry.snapshot.clone())
    } else {
        None
    }
}

fn remember(key: CacheKey, mtime_ns: u128, size: u64, snapshot: Snapshot) {
    let mut guard = cache().lock().unwrap_or_else(|err| err.into_inner());
    guard.insert(
        key,
        CacheEntry {
            mtime_ns,
            size,
            snapshot,
        },
    );
}

fn read_snapshot(path: &Path, archive_source: bool) -> Snapshot {
    let Ok(conn) = open_readonly(path, OPEN_TIMEOUT_MS) else {
        return Snapshot::default();
    };
    let rows = match read_metadata(&conn) {
        Ok(rows) => rows,
        Err(_) => return Snapshot::default(),
    };
    let archived = if archive_source {
        read_archived(&conn)
    } else {
        HashSet::new()
    };
    Snapshot { rows, archived }
}

fn read_metadata(conn: &Connection) -> Result<HashMap<String, SummaryRow>, rusqlite::Error> {
    let columns = table_columns(conn);
    let selected: Vec<&str> = WANTED_COLUMNS
        .iter()
        .copied()
        .filter(|column| columns.contains(*column))
        .collect();
    if !selected.contains(&"conversation_id") {
        return Ok(HashMap::new());
    }
    let sql = format!("SELECT {} FROM {SUMMARY_TABLE}", selected.join(", "));
    let mut stmt = conn.prepare(&sql)?;
    let mut query = stmt.query([])?;
    let mut rows = HashMap::new();
    while let Some(row) = query.next()? {
        let mut fields = HashMap::new();
        for (index, name) in selected.iter().enumerate() {
            fields.insert(*name, row.get::<_, SqlValue>(index)?);
        }
        let Some(id) = fields.get("conversation_id").and_then(id_value) else {
            continue;
        };
        rows.insert(id, row_from_fields(&fields));
    }
    Ok(rows)
}

fn read_archived(conn: &Connection) -> HashSet<String> {
    if !table_exists(conn, ARCHIVE_TABLE) {
        return HashSet::new();
    }
    let sql = format!(
        "SELECT conversation_id FROM {ARCHIVE_TABLE} \
         GROUP BY conversation_id \
         HAVING MAX(CAST(archived AS INTEGER)) > 0"
    );
    let mut stmt = match conn.prepare(&sql) {
        Ok(stmt) => stmt,
        Err(_) => return HashSet::new(),
    };
    let mut query = match stmt.query([]) {
        Ok(query) => query,
        Err(_) => return HashSet::new(),
    };
    let mut archived = HashSet::new();
    loop {
        let row = match query.next() {
            Ok(Some(row)) => row,
            Ok(None) => break,
            Err(_) => return HashSet::new(),
        };
        let Ok(value) = row.get::<_, SqlValue>(0) else {
            continue;
        };
        if let Some(id) = id_value(&value) {
            archived.insert(id);
        }
    }
    archived
}

fn table_columns(conn: &Connection) -> HashSet<String> {
    let mut stmt = match conn.prepare("PRAGMA table_info(conversation_summaries)") {
        Ok(stmt) => stmt,
        Err(_) => return HashSet::new(),
    };
    let names = match stmt.query_map([], |row| row.get::<_, String>(1)) {
        Ok(names) => names,
        Err(_) => return HashSet::new(),
    };
    let mut columns = HashSet::new();
    for name in names.flatten() {
        columns.insert(name);
    }
    columns
}

fn table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
        rusqlite::params![table],
        |_| Ok(()),
    )
    .is_ok()
}

fn row_from_fields(fields: &HashMap<&str, SqlValue>) -> SummaryRow {
    SummaryRow {
        title: text_field(fields, "title"),
        preview: text_field(fields, "preview"),
        last_modified: timestamp_field(fields.get("last_modified_time")),
        workspace_uris: text_field(fields, "workspace_uris"),
        nesting_depth: match fields.get("nesting_depth") {
            Some(SqlValue::Integer(depth)) => Some(*depth),
            _ => None,
        },
        parent_conversation_id: text_field(fields, "parent_conversation_id"),
        project_id: match fields.get("project_id") {
            Some(SqlValue::Text(text)) => Some(text.clone()),
            _ => None,
        },
    }
}

fn text_field(fields: &HashMap<&str, SqlValue>, key: &str) -> String {
    match fields.get(key) {
        Some(SqlValue::Text(text)) => text.clone(),
        _ => String::new(),
    }
}

fn timestamp_field(value: Option<&SqlValue>) -> Option<DateTime<Utc>> {
    match value {
        Some(SqlValue::Text(text)) => parse_timestamp_str(text),
        Some(SqlValue::Integer(number)) => parse_timestamp_num(*number as f64),
        Some(SqlValue::Real(number)) => parse_timestamp_num(*number),
        _ => None,
    }
}

fn id_value(value: &SqlValue) -> Option<String> {
    match value {
        SqlValue::Text(text) if !text.is_empty() => Some(text.clone()),
        SqlValue::Integer(number) if *number != 0 => Some(number.to_string()),
        _ => None,
    }
}

fn mtime_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
