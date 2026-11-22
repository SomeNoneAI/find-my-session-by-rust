//! Bounded prompt metadata for `summarize`, and a single pass for `load`.
//!
//! `summarize` reads at most 200 text parts from each end of the session.
//! `load` and `iter_prompts` walk each message once and keep a capped digest.

use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::db::{self, SessionMeta};
use super::parser;
use super::store;
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::is_generic;
use crate::harnesses::opencode::{NAME, VARIANTS};
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UsageSummary, UserPrompt,
};
use crate::util::{block_text, load_json_object, one_line, parse_timestamp_num};

const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
const PROMPT_HEAD_LIMIT: usize = 200;
const PROMPT_TAIL_LIMIT: usize = 200;
const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;

pub(super) fn summarize(path: &Path) -> FmsResult<SessionSummary> {
    let raw_id = store::raw_id(path)?;
    let db_file = store::db_for_path(path);
    if !db_file.is_file() {
        return Err(FmsError::User(format!(
            "opencode store not found: {}",
            db_file.display()
        )));
    }
    let conn = db::open(&db_file).map_err(read_error)?;
    let table = db::session_table_name(&conn)
        .map_err(read_error)?
        .ok_or_else(|| {
            FmsError::User(format!(
                "opencode store has no session table: {}",
                db_file.display()
            ))
        })?;
    let row = db::session_row(&conn, &table, &raw_id)
        .map_err(read_error)?
        .ok_or_else(|| FmsError::User(format!("opencode session not found: {raw_id}")))?;
    let head = db::prompt_entries(&conn, &raw_id, false, PROMPT_HEAD_LIMIT).map_err(read_error)?;
    let tail = db::prompt_entries(&conn, &raw_id, true, PROMPT_TAIL_LIMIT).map_err(read_error)?;
    let model = session_model(row.model_raw.as_deref());
    let model = if model.is_empty() {
        db::model_for(&conn, &raw_id).map_err(read_error)?
    } else {
        model
    };
    drop(conn);

    let mut first_prompt = head
        .first()
        .map(|hit| block_text(&hit.text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    let mut last_prompt = tail
        .first()
        .map(|hit| block_text(&hit.text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }

    let mut started = ms_to_dt(row.created_ms);
    let mut updated = ms_to_dt(row.updated_ms);
    if updated.is_none() {
        updated = file_mtime(&db_file);
    }
    if updated.is_none() {
        updated = Some(Utc::now());
    }
    if started.is_none() {
        started = updated;
    }

    let display_id = store::display_id(&raw_id);
    let title = choose_title(&row, &tail, &head, &first_prompt, &last_prompt, &display_id);

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id: display_id,
        path: path.to_path_buf(),
        cwd: row.directory,
        updated: updated.unwrap_or_else(Utc::now),
        title,
        first_prompt,
        last_prompt,
        started,
        branch: String::new(),
        model,
        entrypoint: String::new(),
        version: row.version,
        size_bytes: 0,
        variants: VARIANTS.to_string(),
        archived: row.archived,
        ref_id: String::new(),
    })
}

pub(super) fn load(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let raw_id = store::raw_id(&summary.path)?;
    let db_file = store::db_for_path(&summary.path);
    if !db_file.is_file() {
        return Ok(empty_detail(summary));
    }
    let conn = match db::open(&db_file) {
        Ok(conn) => conn,
        Err(_) => return Ok(empty_detail(summary)),
    };
    match load_from(&conn, &raw_id, summary) {
        Ok(detail) => Ok(detail),
        Err(_) => Ok(empty_detail(summary)),
    }
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let raw_id = store::raw_id(&summary.path)?;
    let db_file = store::db_for_path(&summary.path);
    if !db_file.is_file() {
        return Ok(Box::new(std::iter::empty()));
    }
    let conn = match db::open(&db_file) {
        Ok(conn) => conn,
        Err(_) => return Ok(Box::new(std::iter::empty())),
    };
    let mut prompts = Vec::new();
    let _ = db::for_each_message(&conn, &raw_id, |created_ms, message, parts| {
        let text = parser::message_text(&parts);
        if !parser::is_human_message(&message, &text) {
            return;
        }
        prompts.push(UserPrompt {
            text: parser::clean_prompt(&text),
            timestamp: ms_to_dt(created_ms),
        });
    });
    Ok(Box::new(prompts.into_iter()))
}

pub(super) fn usage_summary(summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
    let Ok(raw_id) = store::raw_id(&summary.path) else {
        return Ok(None);
    };
    let db_file = store::db_for_path(&summary.path);
    if !db_file.is_file() {
        return Ok(None);
    }
    let Ok(conn) = db::open(&db_file) else {
        return Ok(None);
    };
    match db::usage_for(&conn, &raw_id) {
        Ok(usage) => Ok(usage),
        Err(_) => Ok(None),
    }
}

fn load_from(
    conn: &rusqlite::Connection,
    raw_id: &str,
    summary: &SessionSummary,
) -> Result<SessionDetail, rusqlite::Error> {
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut compact_summary = String::new();
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited_order: Vec<String> = Vec::new();
    let mut edited_counts: HashMap<String, usize> = HashMap::new();
    let cwd = summary.cwd.clone();
    let mut model = summary.model.clone();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut turn_count = 0usize;

    db::for_each_message(conn, raw_id, |created_ms, message, parts| {
        let timestamp = ms_to_dt(created_ms);
        if let Some(stamp) = timestamp {
            if started.map(|current| stamp < current).unwrap_or(true) {
                started = Some(stamp);
            }
            if stamp > updated {
                updated = stamp;
            }
        }

        if parser::is_compaction_message(&message) {
            let text = parser::message_text(&parts);
            if !text.trim().is_empty() {
                compact_summary = block_text(&text, MAX_SUMMARY_CHARS);
            }
            return;
        }

        let role = message.get("role").and_then(Value::as_str);
        if role == Some("user") {
            let text = parser::message_text(&parts);
            if !parser::is_human_message(&message, &text) {
                return;
            }
            append_current(&mut exchanges, &mut current);
            let cleaned = block_text(&parser::clean_prompt(&text), MAX_PROMPT_CHARS);
            current = Some(Exchange {
                user_text: cleaned.clone(),
                timestamp,
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            });
            turn_count += 1;
            last_prompt.clone_from(&cleaned);
            if first_prompt.is_empty() {
                first_prompt.clone_from(&cleaned);
            }
            return;
        }

        if role != Some("assistant") {
            return;
        }

        if let Some(model_id) = message.get("modelID").and_then(Value::as_str) {
            let trimmed = model_id.trim();
            if !trimmed.is_empty() {
                model = trimmed.to_string();
            }
        }

        for part in &parts {
            let part_type = part.get("type").and_then(Value::as_str);
            if part_type == Some("text") {
                let text = parser::text_part(part);
                if text.trim().is_empty() {
                    continue;
                }
                let exchange = current.get_or_insert_with(|| blank_exchange(timestamp));
                push_capped(
                    &mut exchange.assistant_texts,
                    block_text(&text, MAX_ASSISTANT_CHARS),
                    MAX_ASSISTANT_BLOCKS,
                );
                continue;
            }
            if part_type == Some("tool") {
                let name = parser::tool_name(part);
                let input = parser::tool_input(part);
                if parser::is_edit_tool(&name) {
                    note_edited(
                        &mut edited_order,
                        &mut edited_counts,
                        parser::edited_path(input, &cwd),
                    );
                }
                let tool = ToolCall {
                    name: name.clone(),
                    detail: parser::tool_detail_text(input),
                    timestamp,
                };
                let exchange = current.get_or_insert_with(|| blank_exchange(timestamp));
                push_capped(&mut exchange.tools, tool.clone(), MAX_TOOLS_PER_EXCHANGE);
                *tool_counts.entry(name).or_insert(0) += 1;
                push_recent(&mut recent_tools, tool);
                continue;
            }
            if part_type == Some("patch") {
                for file in parser::patch_files(part) {
                    note_edited(&mut edited_order, &mut edited_counts, file);
                }
            }
        }

        let error = parser::error_text(&message);
        if !error.is_empty() {
            let exchange = current.get_or_insert_with(|| blank_exchange(timestamp));
            push_capped(
                &mut exchange.assistant_texts,
                format!("[API error] {error}"),
                MAX_ASSISTANT_BLOCKS,
            );
        }
    })?;

    append_current(&mut exchanges, &mut current);
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }

    let mut summary = summary.clone();
    summary.cwd = if cwd.is_empty() { summary.cwd } else { cwd };
    summary.model = model;
    summary.first_prompt = first_prompt;
    summary.last_prompt = last_prompt;
    summary.started = started;
    summary.updated = updated;

    let start = edited_order.len().saturating_sub(MAX_EDITED_FILES);
    let edited_files = edited_order[start..]
        .iter()
        .map(|path| EditedFile {
            path: path.clone(),
            count: edited_counts.get(path).copied().unwrap_or(1),
        })
        .collect();
    let todos = db::load_todos(conn, raw_id).unwrap_or_default();

    Ok(SessionDetail {
        summary,
        compact_summary,
        todos,
        exchanges: exchanges.into_iter().collect(),
        edited_files,
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    })
}

fn choose_title(
    row: &SessionMeta,
    tail: &[db::PromptHit],
    head: &[db::PromptHit],
    first_prompt: &str,
    last_prompt: &str,
    display_id: &str,
) -> String {
    let mut title = row.title.trim().to_string();
    if title.is_empty() || is_generic(&title) {
        let mut candidates: Vec<&str> = tail.iter().map(|hit| hit.text.as_str()).collect();
        candidates.extend(head.iter().map(|hit| hit.text.as_str()));
        if let Some(chosen) = candidates
            .into_iter()
            .find(|prompt| !prompt.is_empty() && !is_generic(prompt))
        {
            title = one_line(chosen, 100);
        }
    }
    if title.is_empty() {
        let fallback = if !last_prompt.is_empty() {
            last_prompt
        } else {
            first_prompt
        };
        title = one_line(fallback, 100);
    }
    if title.is_empty() {
        title = display_id.to_string();
    }
    title
}

fn session_model(raw: Option<&str>) -> String {
    let Some(raw) = raw.map(str::trim).filter(|text| !text.is_empty()) else {
        return String::new();
    };
    let Some(data) = load_json_object(raw.as_bytes()) else {
        return String::new();
    };
    data.get("id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("")
        .to_string()
}

fn append_current(exchanges: &mut VecDeque<Exchange>, current: &mut Option<Exchange>) {
    let Some(exchange) = current.take() else {
        return;
    };
    if exchange.user_text.is_empty()
        && exchange.assistant_texts.is_empty()
        && exchange.tools.is_empty()
    {
        return;
    }
    if exchanges.len() == MAX_EXCHANGES {
        exchanges.pop_front();
    }
    exchanges.push_back(exchange);
}

fn blank_exchange(timestamp: Option<DateTime<Utc>>) -> Exchange {
    Exchange {
        user_text: String::new(),
        timestamp,
        assistant_texts: Vec::new(),
        tools: Vec::new(),
    }
}

fn push_capped<T>(items: &mut Vec<T>, item: T, max: usize) {
    items.push(item);
    let overflow = items.len().saturating_sub(max);
    if overflow > 0 {
        items.drain(0..overflow);
    }
}

fn push_recent(recent: &mut VecDeque<ToolCall>, tool: ToolCall) {
    if recent.len() == MAX_RECENT_TOOLS {
        recent.pop_front();
    }
    recent.push_back(tool);
}

fn note_edited(order: &mut Vec<String>, counts: &mut HashMap<String, usize>, file: String) {
    if file.is_empty() {
        return;
    }
    if let Some(pos) = order.iter().position(|item| item == &file) {
        order.remove(pos);
    }
    *counts.entry(file.clone()).or_insert(0) += 1;
    order.push(file);
}

fn empty_detail(summary: &SessionSummary) -> SessionDetail {
    SessionDetail {
        summary: summary.clone(),
        compact_summary: String::new(),
        todos: Vec::new(),
        exchanges: Vec::new(),
        edited_files: Vec::new(),
        tool_counts: BTreeMap::new(),
        recent_tools: Vec::new(),
        turn_count: 0,
    }
}

fn ms_to_dt(millis: Option<i64>) -> Option<DateTime<Utc>> {
    millis.and_then(|value| parse_timestamp_num(value as f64))
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn read_error(err: rusqlite::Error) -> FmsError {
    FmsError::User(format!("cannot read opencode store: {err}"))
}
