//! Read-only queries against ZCode's shared SQLite store and desktop task index.
//!
//! Top-level sessions are listed from `cli/db/db.sqlite`. Archive and delete
//! flags come from that file's `time_archived` / `time_deleted` columns and
//! from `v2/tasks-index.sqlite`. A missing, unreadable, locked, or older-schema
//! index degrades to "no archive metadata". Deep search reads one session id.

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use super::parser;
use super::store;
use crate::models::TodoItem;
use crate::sqlite_ro::open_readonly;
use crate::util::{load_json_object, normalize_text};

const SESSION_COLUMNS: [&str; 8] = [
    "id",
    "directory",
    "title",
    "version",
    "time_created",
    "time_updated",
    "time_archived",
    "time_deleted",
];
const TASK_FLAGS: [&str; 3] = ["archived", "deleted", "cli_deleted"];
const MAX_TODOS: usize = 400;
const OPEN_TIMEOUT_MS: u64 = 1000;

pub(super) struct SessionMeta {
    pub directory: String,
    pub title: String,
    pub version: String,
    pub created_ms: Option<i64>,
    pub updated_ms: Option<i64>,
    pub time_archived: bool,
    pub time_deleted: bool,
}

pub(super) struct PromptHit {
    pub text: String,
    pub message: Map<String, Value>,
}

struct CacheEntry {
    mtime_ns: u128,
    size: u64,
    ids: HashSet<String>,
}

pub(super) fn open(path: &Path) -> Result<Connection, rusqlite::Error> {
    open_readonly(path, OPEN_TIMEOUT_MS)
}

pub(super) fn list_raw_ids(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let columns = table_columns(conn, "session")?;
    if !columns.contains("id") {
        return Ok(Vec::new());
    }
    let mut clauses = Vec::new();
    if columns.contains("task_type") {
        clauses.push(format!(
            "COALESCE({}, '') != 'subagent_child'",
            quote_ident("task_type")
        ));
    }
    if columns.contains("parent_id") {
        clauses.push(format!("{} IS NULL", quote_ident("parent_id")));
    }
    let order = if columns.contains("time_updated") {
        format!("{} DESC", quote_ident("time_updated"))
    } else {
        quote_ident("id")
    };
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT {} FROM {}{where_sql} ORDER BY {order}",
        quote_ident("id"),
        quote_ident("session"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query([])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        let value: SqlValue = row.get(0)?;
        let id = sql_string(Some(&value));
        if !id.is_empty() {
            ids.push(id);
        }
    }
    Ok(ids)
}

pub(super) fn session_row(
    conn: &Connection,
    raw_id: &str,
) -> Result<Option<SessionMeta>, rusqlite::Error> {
    let columns = table_columns(conn, "session")?;
    let selected: Vec<&str> = SESSION_COLUMNS
        .iter()
        .copied()
        .filter(|column| columns.contains(*column))
        .collect();
    if !selected.contains(&"id") {
        return Ok(None);
    }
    let projection = selected
        .iter()
        .map(|column| quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {projection} FROM {} WHERE {} = ?",
        quote_ident("session"),
        quote_ident("id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut by_name = HashMap::new();
    for (index, name) in selected.iter().enumerate() {
        by_name.insert(*name, row.get::<_, SqlValue>(index)?);
    }
    Ok(Some(SessionMeta {
        directory: sql_string(by_name.get("directory")),
        title: sql_string(by_name.get("title")),
        version: sql_string(by_name.get("version")),
        created_ms: by_name.get("time_created").and_then(sql_i64),
        updated_ms: by_name.get("time_updated").and_then(sql_i64),
        time_archived: is_set(by_name.get("time_archived")),
        time_deleted: is_set(by_name.get("time_deleted")),
    }))
}

pub(super) fn prompt_entries(
    conn: &Connection,
    raw_id: &str,
    descending: bool,
    limit: usize,
) -> Result<Vec<PromptHit>, rusqlite::Error> {
    // A session row can exist before message/part tables do. Missing columns
    // are empty prompts, not a failed summarize.
    if !has_columns(
        conn,
        "message",
        &["id", "data", "session_id", "time_created"],
    )? || !has_columns(conn, "part", &["id", "data", "message_id"])?
    {
        return Ok(Vec::new());
    }
    let order = part_order(conn, descending)?;
    let sql = format!(
        "SELECT m.id, m.data, p.data \
         FROM message m JOIN part p ON p.message_id = m.id \
         WHERE m.session_id = ? \
         AND json_extract(m.data, '$.role') = 'user' \
         AND json_extract(p.data, '$.type') = 'text' \
         ORDER BY {order} LIMIT ?"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id, i64::try_from(limit).unwrap_or(i64::MAX)])?;
    let mut current: Option<PromptGroup> = None;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let id = sql_string(Some(&row.get(0)?));
        let switched = current.as_ref().map(|group| group.id != id).unwrap_or(true);
        if switched {
            flush_prompt(&mut current, descending, &mut entries);
            current = Some(PromptGroup {
                id,
                message: parse_object(&row.get(1)?),
                texts: Vec::new(),
            });
        }
        if let Some(text) = part_text(&row.get(2)?) {
            if !text.is_empty() {
                if let Some(group) = current.as_mut() {
                    group.texts.push(text);
                }
            }
        }
    }
    flush_prompt(&mut current, descending, &mut entries);
    Ok(entries)
}

/// Latest assistant `modelId`, then the earliest `modelSelection.modelId`.
pub(super) fn model_for(conn: &Connection, raw_id: &str) -> Result<String, rusqlite::Error> {
    if !has_columns(conn, "message", &["data", "session_id", "time_created"])? {
        return Ok(String::new());
    }
    let sql = "SELECT \
        (SELECT json_extract(data, '$.modelId') FROM message \
         WHERE session_id = ? AND json_extract(data, '$.role') = 'assistant' \
         AND json_extract(data, '$.modelId') IS NOT NULL \
         ORDER BY time_created DESC LIMIT 1), \
        (SELECT json_extract(data, '$.modelSelection.modelId') FROM message \
         WHERE session_id = ? \
         AND json_extract(data, '$.modelSelection.modelId') IS NOT NULL \
         ORDER BY time_created ASC LIMIT 1)";
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![raw_id, raw_id])?;
    let Some(row) = rows.next()? else {
        return Ok(String::new());
    };
    for index in 0..2 {
        let value: SqlValue = row.get(index)?;
        if let SqlValue::Text(text) = value {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }
    }
    Ok(String::new())
}

pub(super) fn for_each_message<F>(
    conn: &Connection,
    raw_id: &str,
    mut visit: F,
) -> Result<(), rusqlite::Error>
where
    F: FnMut(Option<i64>, Map<String, Value>, Vec<Map<String, Value>>),
{
    let order = part_order(conn, false)?;
    let sql = format!(
        "SELECT m.id, m.time_created, m.data, p.data \
         FROM message m LEFT JOIN part p ON p.message_id = m.id \
         WHERE m.session_id = ? \
         ORDER BY {order}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    let mut current: Option<MessageGroup> = None;
    while let Some(row) = rows.next()? {
        let id = sql_string(Some(&row.get(0)?));
        let switched = current.as_ref().map(|group| group.id != id).unwrap_or(true);
        if switched {
            emit_message(&mut current, &mut visit);
            current = Some(MessageGroup {
                id,
                created_ms: sql_i64(&row.get(1)?),
                message: parse_object(&row.get(2)?),
                parts: Vec::new(),
            });
        }
        if let Some(part) = parse_object_if_present(&row.get(3)?) {
            if let Some(group) = current.as_mut() {
                group.parts.push(part);
            }
        }
    }
    emit_message(&mut current, &mut visit);
    Ok(())
}

pub(super) fn load_todos(
    conn: &Connection,
    raw_id: &str,
) -> Result<Vec<TodoItem>, rusqlite::Error> {
    let columns = table_columns(conn, "todo")?;
    if !columns.contains("content")
        || !columns.contains("status")
        || !columns.contains("session_id")
    {
        return Ok(Vec::new());
    }
    let order = if columns.contains("position") {
        quote_ident("position")
    } else {
        "rowid".to_string()
    };
    let sql = format!(
        "SELECT {}, {} FROM {} WHERE {} = ? ORDER BY {order} ASC",
        quote_ident("content"),
        quote_ident("status"),
        quote_ident("todo"),
        quote_ident("session_id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    let mut raw_rows = Vec::new();
    while let Some(row) = rows.next()? {
        raw_rows.push((
            sql_string(Some(&row.get(0)?)),
            sql_string(Some(&row.get(1)?)),
        ));
    }
    if raw_rows.len() > MAX_TODOS {
        raw_rows.drain(0..raw_rows.len() - MAX_TODOS);
    }
    Ok(raw_rows
        .into_iter()
        .filter_map(|(content, status)| parser::todo_item(&content, &status))
        .collect())
}

pub(super) fn compaction_text(
    conn: &Connection,
    message_id: &str,
) -> Result<String, rusqlite::Error> {
    let sql = "SELECT p.data FROM part p WHERE p.message_id = ? \
         AND json_extract(p.data, '$.type') = 'text' \
         ORDER BY COALESCE(p.sequence, 0) ASC, p.id ASC";
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![message_id])?;
    let mut texts = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(text) = part_text(&row.get(0)?) {
            if !text.is_empty() {
                texts.push(text);
            }
        }
    }
    Ok(texts.join("\n"))
}

/// Ids hidden by the desktop task index. Cached per database path, mtime, and size.
pub(super) fn hidden_ids() -> HashSet<String> {
    let Some(path) = store::app_db_path() else {
        return HashSet::new();
    };
    let Ok(meta) = std::fs::metadata(&path) else {
        return HashSet::new();
    };
    let mtime_ns = mtime_nanos(&meta);
    let size = meta.len();
    {
        let guard = archive_cache()
            .lock()
            .unwrap_or_else(|err| err.into_inner());
        if let Some(entry) = guard.get(&path) {
            if entry.mtime_ns == mtime_ns && entry.size == size {
                return entry.ids.clone();
            }
        }
    }
    let ids = read_hidden_ids(&path);
    let mut guard = archive_cache()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    guard.insert(
        path,
        CacheEntry {
            mtime_ns,
            size,
            ids: ids.clone(),
        },
    );
    ids
}

/// Scan one session's message rows, then its part rows, for every token.
pub(super) fn session_contains(
    conn: &Connection,
    raw_id: &str,
    tokens: &[String],
) -> Result<bool, rusqlite::Error> {
    let mut remaining: Vec<String> = tokens
        .iter()
        .filter(|token| !token.is_empty())
        .map(|token| normalize_text(token))
        .filter(|token| !token.is_empty())
        .collect();
    if remaining.is_empty() {
        return Ok(true);
    }
    for table in ["message", "part"] {
        if scan_table(conn, table, raw_id, &mut remaining)? {
            return Ok(true);
        }
    }
    Ok(remaining.is_empty())
}

fn read_hidden_ids(path: &Path) -> HashSet<String> {
    let Ok(conn) = open(path) else {
        return HashSet::new();
    };
    let Ok(columns) = table_columns(&conn, "tasks") else {
        return HashSet::new();
    };
    let flags: Vec<&str> = TASK_FLAGS
        .into_iter()
        .filter(|column| columns.contains(*column))
        .collect();
    if !columns.contains("task_id") || flags.is_empty() {
        return HashSet::new();
    }
    let where_sql = flags
        .iter()
        .map(|column| format!("{} = 1", quote_ident(column)))
        .collect::<Vec<_>>()
        .join(" OR ");
    let sql = format!(
        "SELECT {} FROM {} WHERE {where_sql}",
        quote_ident("task_id"),
        quote_ident("tasks"),
    );
    let mut stmt = match conn.prepare(&sql) {
        Ok(stmt) => stmt,
        Err(_) => return HashSet::new(),
    };
    let mut rows = match stmt.query([]) {
        Ok(rows) => rows,
        Err(_) => return HashSet::new(),
    };
    let mut ids = HashSet::new();
    loop {
        match rows.next() {
            Ok(Some(row)) => {
                let Ok(value) = row.get::<_, SqlValue>(0) else {
                    continue;
                };
                let id = sql_string(Some(&value));
                if !id.is_empty() {
                    ids.insert(id);
                }
            }
            Ok(None) => break,
            Err(_) => return HashSet::new(),
        }
    }
    ids
}

fn archive_cache() -> &'static Mutex<HashMap<PathBuf, CacheEntry>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CacheEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn scan_table(
    conn: &Connection,
    table: &str,
    raw_id: &str,
    remaining: &mut Vec<String>,
) -> Result<bool, rusqlite::Error> {
    let sql = format!(
        "SELECT {} FROM {} WHERE {} = ?",
        quote_ident("data"),
        quote_ident(table),
        quote_ident("session_id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    while let Some(row) = rows.next()? {
        let value: SqlValue = row.get(0)?;
        let Some(data) = sql_text_opt(&value) else {
            continue;
        };
        let text = normalize_text(&data);
        remaining.retain(|token| !text.contains(token.as_str()));
        if remaining.is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

struct PromptGroup {
    id: String,
    message: Map<String, Value>,
    texts: Vec<String>,
}

struct MessageGroup {
    id: String,
    created_ms: Option<i64>,
    message: Map<String, Value>,
    parts: Vec<Map<String, Value>>,
}

fn flush_prompt(current: &mut Option<PromptGroup>, descending: bool, entries: &mut Vec<PromptHit>) {
    let Some(group) = current.take() else {
        return;
    };
    let mut texts = group.texts;
    if descending {
        texts.reverse();
    }
    let text = texts.join("\n");
    if !parser::is_human_message(&group.message, &text) {
        return;
    }
    entries.push(PromptHit {
        text: parser::clean_prompt(&text),
        message: group.message,
    });
}

fn emit_message<F>(current: &mut Option<MessageGroup>, visit: &mut F)
where
    F: FnMut(Option<i64>, Map<String, Value>, Vec<Map<String, Value>>),
{
    let Some(group) = current.take() else {
        return;
    };
    visit(group.created_ms, group.message, group.parts);
}

fn part_order(conn: &Connection, descending: bool) -> Result<String, rusqlite::Error> {
    let direction = if descending { "DESC" } else { "ASC" };
    let columns = table_columns(conn, "part")?;
    if columns.contains("sequence") {
        Ok(format!(
            "m.time_created {direction}, m.id {direction}, COALESCE(p.sequence, 0) {direction}, p.id {direction}"
        ))
    } else {
        Ok(format!(
            "m.time_created {direction}, m.id {direction}, p.id {direction}"
        ))
    }
}

fn has_columns(conn: &Connection, table: &str, required: &[&str]) -> Result<bool, rusqlite::Error> {
    let columns = table_columns(conn, table)?;
    Ok(required.iter().all(|name| columns.contains(*name)))
}

fn table_columns(conn: &Connection, table: &str) -> Result<HashSet<String>, rusqlite::Error> {
    let sql = format!("PRAGMA table_info({})", quote_ident(table));
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
    let mut names = HashSet::new();
    for name in rows {
        names.insert(name?);
    }
    Ok(names)
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn parse_object(value: &SqlValue) -> Map<String, Value> {
    let Some(text) = sql_text_opt(value) else {
        return Map::new();
    };
    load_json_object(text.as_bytes()).unwrap_or_default()
}

fn parse_object_if_present(value: &SqlValue) -> Option<Map<String, Value>> {
    let text = sql_text_opt(value)?;
    load_json_object(text.as_bytes())
}

fn part_text(value: &SqlValue) -> Option<String> {
    let part = parse_object_if_present(value)?;
    Some(parser::text_part(&part))
}

fn sql_string(value: Option<&SqlValue>) -> String {
    match value {
        Some(SqlValue::Text(text)) => text.clone(),
        Some(SqlValue::Integer(number)) => number.to_string(),
        Some(SqlValue::Real(number)) => number.to_string(),
        _ => String::new(),
    }
}

fn sql_text_opt(value: &SqlValue) -> Option<String> {
    match value {
        SqlValue::Null => None,
        SqlValue::Text(text) => Some(text.clone()),
        SqlValue::Blob(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
        SqlValue::Integer(number) => Some(number.to_string()),
        SqlValue::Real(number) => Some(number.to_string()),
    }
}

fn sql_i64(value: &SqlValue) -> Option<i64> {
    match value {
        SqlValue::Integer(number) => Some(*number),
        SqlValue::Real(number) if number.is_finite() => Some(*number as i64),
        SqlValue::Text(text) => text.parse().ok(),
        _ => None,
    }
}

fn is_set(value: Option<&SqlValue>) -> bool {
    match value {
        None | Some(SqlValue::Null) => false,
        Some(SqlValue::Integer(0)) => false,
        Some(SqlValue::Real(number)) if *number == 0.0 => false,
        Some(SqlValue::Text(text)) if text.is_empty() => false,
        Some(_) => true,
    }
}

fn mtime_nanos(meta: &std::fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}
