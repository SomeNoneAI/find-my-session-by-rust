//! Read-only queries against `opencode.db`.
//!
//! `session_v2` wins over the legacy `session` table when both declare `id`
//! and `directory`. Deep search reads only the `message` and `part` rows of
//! one session id, so a hit cannot leak into another session.

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection};
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::path::Path;

use super::parser;
use crate::models::{TodoItem, UsageSummary};
use crate::sqlite_ro::open_readonly;
use crate::util::{load_json_object, normalize_text};

const SESSION_TABLES: [&str; 2] = ["session_v2", "session"];
const META_COLUMNS: [&str; 7] = [
    "directory",
    "title",
    "version",
    "time_created",
    "time_updated",
    "time_archived",
    "model",
];
const USAGE_COLUMNS: [&str; 4] = ["cost", "tokens_input", "tokens_output", "tokens_cache_read"];
const TOKEN_COLUMNS: [&str; 3] = ["tokens_input", "tokens_output", "tokens_cache_read"];
const MAX_TODOS: usize = 400;

pub(super) struct SessionMeta {
    pub directory: String,
    pub title: String,
    pub version: String,
    pub created_ms: Option<i64>,
    pub updated_ms: Option<i64>,
    pub archived: bool,
    pub model_raw: Option<String>,
}

pub(super) struct PromptHit {
    pub text: String,
}

pub(super) fn open(path: &Path) -> Result<Connection, rusqlite::Error> {
    open_readonly(path, 1000)
}

pub(super) fn session_table_name(conn: &Connection) -> Result<Option<String>, rusqlite::Error> {
    for table in SESSION_TABLES {
        let columns = table_columns(conn, table)?;
        if columns.contains("id") && columns.contains("directory") {
            return Ok(Some(table.to_string()));
        }
    }
    Ok(None)
}

pub(super) fn list_raw_ids(conn: &Connection) -> Result<Vec<String>, rusqlite::Error> {
    let Some(table) = session_table_name(conn)? else {
        return Ok(Vec::new());
    };
    let columns = table_columns(conn, &table)?;
    let order = if columns.contains("time_updated") {
        format!("{} DESC", quote_ident("time_updated"))
    } else {
        quote_ident("id")
    };
    let sql = format!(
        "SELECT {} FROM {} WHERE {} IS NULL ORDER BY {order}",
        quote_ident("id"),
        quote_ident(&table),
        quote_ident("parent_id"),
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
    table: &str,
    raw_id: &str,
) -> Result<Option<SessionMeta>, rusqlite::Error> {
    let columns = table_columns(conn, table)?;
    let selected: Vec<&str> = META_COLUMNS
        .iter()
        .copied()
        .filter(|column| columns.contains(*column))
        .collect();
    if selected.is_empty() {
        return Ok(None);
    }
    let projection = selected
        .iter()
        .map(|column| format!("s.{}", quote_ident(column)))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {projection} FROM {} s WHERE s.{} = ?",
        quote_ident(table),
        quote_ident("id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut values = Vec::with_capacity(selected.len());
    for index in 0..selected.len() {
        values.push(row.get::<_, SqlValue>(index)?);
    }
    let mut by_name = std::collections::HashMap::new();
    for (name, value) in selected.into_iter().zip(values) {
        by_name.insert(name, value);
    }
    Ok(Some(SessionMeta {
        directory: sql_string(by_name.get("directory")),
        title: sql_string(by_name.get("title")),
        version: sql_string(by_name.get("version")),
        created_ms: by_name.get("time_created").and_then(sql_i64),
        updated_ms: by_name.get("time_updated").and_then(sql_i64),
        archived: is_archived(by_name.get("time_archived")),
        model_raw: match by_name.get("model") {
            Some(SqlValue::Text(text)) => Some(text.clone()),
            _ => None,
        },
    }))
}

pub(super) fn prompt_entries(
    conn: &Connection,
    raw_id: &str,
    descending: bool,
    limit: usize,
) -> Result<Vec<PromptHit>, rusqlite::Error> {
    let order = part_order(conn, descending)?;
    let sql = format!(
        "SELECT m.id, m.data, p.data \
         FROM message m JOIN part p ON p.message_id = m.id \
         WHERE m.session_id = ? \
         AND json_valid(m.data) AND json_valid(p.data) \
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

pub(super) fn model_for(conn: &Connection, raw_id: &str) -> Result<String, rusqlite::Error> {
    let sql = "SELECT json_extract(data, '$.modelID') FROM message \
               WHERE session_id = ? AND json_valid(data) \
               AND json_extract(data, '$.role') = 'assistant' \
               AND json_extract(data, '$.modelID') IS NOT NULL \
               ORDER BY time_created DESC LIMIT 1";
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    let Some(row) = rows.next()? else {
        return Ok(String::new());
    };
    let value: SqlValue = row.get(0)?;
    if let SqlValue::Text(text) = value {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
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
    if !columns.contains("content") || !columns.contains("status") {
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
        let content = sql_string(Some(&row.get(0)?));
        let status = sql_string(Some(&row.get(1)?));
        raw_rows.push((content, status));
    }
    if raw_rows.len() > MAX_TODOS {
        raw_rows.drain(0..raw_rows.len() - MAX_TODOS);
    }
    Ok(raw_rows
        .into_iter()
        .filter_map(|(content, status)| parser::todo_item(&content, &status))
        .collect())
}

pub(super) fn usage_for(
    conn: &Connection,
    raw_id: &str,
) -> Result<Option<UsageSummary>, rusqlite::Error> {
    let Some(table) = session_table_name(conn)? else {
        return Ok(None);
    };
    let columns = table_columns(conn, &table)?;
    if !TOKEN_COLUMNS.iter().any(|column| columns.contains(*column)) {
        return Ok(None);
    }
    let selected: Vec<&str> = USAGE_COLUMNS
        .iter()
        .copied()
        .filter(|column| columns.contains(*column))
        .collect();
    if selected.is_empty() {
        return Ok(None);
    }
    let projection = selected
        .iter()
        .map(|column| quote_ident(column))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT {projection} FROM {} WHERE {} = ?",
        quote_ident(&table),
        quote_ident("id"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(params![raw_id])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let mut usage = UsageSummary::default();
    let mut any = false;
    for (index, name) in selected.iter().enumerate() {
        let value: SqlValue = row.get(index)?;
        match *name {
            "cost" => {
                if let Some(cost) = sql_f64(&value) {
                    usage.cost = Some(cost);
                    any = true;
                }
            }
            "tokens_input" => {
                if let Some(tokens) = sql_u64(&value) {
                    usage.tokens_input = Some(tokens);
                    any = true;
                }
            }
            "tokens_output" => {
                if let Some(tokens) = sql_u64(&value) {
                    usage.tokens_output = Some(tokens);
                    any = true;
                }
            }
            "tokens_cache_read" => {
                if let Some(tokens) = sql_u64(&value) {
                    usage.tokens_cache_read = Some(tokens);
                    any = true;
                }
            }
            _ => {}
        }
    }
    if any {
        Ok(Some(usage))
    } else {
        Ok(None)
    }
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
            "m.time_created {direction}, m.id {direction}, p.time_created {direction}, p.id {direction}"
        ))
    }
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

fn sql_u64(value: &SqlValue) -> Option<u64> {
    match value {
        SqlValue::Integer(number) if *number >= 0 => Some(*number as u64),
        _ => None,
    }
}

fn sql_f64(value: &SqlValue) -> Option<f64> {
    match value {
        SqlValue::Real(number) if number.is_finite() => Some(*number),
        SqlValue::Integer(number) => Some(*number as f64),
        _ => None,
    }
}

fn is_archived(value: Option<&SqlValue>) -> bool {
    match value {
        None | Some(SqlValue::Null) => false,
        Some(SqlValue::Integer(0)) => false,
        Some(SqlValue::Real(number)) if *number == 0.0 => false,
        Some(SqlValue::Text(text)) if text.is_empty() => false,
        Some(_) => true,
    }
}
