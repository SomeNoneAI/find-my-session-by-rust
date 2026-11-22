//! Bounded summarize plus single-pass load, prompt iteration, and deep search.
//!
//! `summarize` reads a 400 KB / 600-record head and a 400 KB tail. `load` and
//! `iter_prompts` stream the chosen transcript once. Deep search reads that
//! same transcript, and only falls back to the conversation database when no
//! transcript exists.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::db::{self, SummaryRow};
use super::parser;
use super::store;
use super::FamilyConfig;
use crate::error::FmsResult;
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{
    block_text, iter_file_records, iter_head_records, iter_tail_records, normalize_text,
};

const HEAD_BYTES: usize = 400_000;
const HEAD_RECORDS: usize = 600;
const TAIL_BYTES: u64 = 400_000;
const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;
const SCAN_CHUNK: usize = 4 * 1024 * 1024;
const SCAN_OVERLAP: usize = 512;

pub(super) fn iter_session_paths(config: FamilyConfig) -> FmsResult<Vec<PathBuf>> {
    let root = store::conversations_root(config);
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Ok(Vec::new());
    };
    let snap = db::snapshot(&store::summary_db(config), config.archive_source);
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !is_conversation_db(&path) {
            continue;
        }
        let session_id = session_id_of(&path);
        if let Some(row) = snap.rows.get(&session_id) {
            if parser::is_nested(row.nesting_depth, &row.parent_conversation_id) {
                continue;
            }
        }
        paths.push(path);
    }
    paths.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    Ok(paths)
}

pub(super) fn summarize(config: FamilyConfig, path: &Path) -> FmsResult<SessionSummary> {
    let raw_id = session_id_of(path);
    let snap = db::snapshot(&store::summary_db(config), config.archive_source);
    let row = snap.rows.get(&raw_id);
    let (transcript, label) = match store::transcript_file(config, &raw_id) {
        Some((path, label)) => (Some(path), label),
        None => (None, ""),
    };
    let (head, tail) = match transcript.as_deref() {
        Some(transcript) => (
            iter_head_records(transcript, HEAD_BYTES, HEAD_RECORDS),
            iter_tail_records(transcript, TAIL_BYTES),
        ),
        None => (Vec::new(), Vec::new()),
    };
    let head_prompts = prompt_texts(&head);
    let tail_prompts = prompt_texts(&tail);
    let (first_prompt, last_prompt) = edge_prompts(&head_prompts, &tail_prompts);

    let cwd = row
        .map(|row| parser::workspace_cwd(&row.workspace_uris))
        .unwrap_or_default();
    let started = head.iter().find_map(parser::record_timestamp);
    let updated = updated_at(path, row, &tail);
    let started = started.unwrap_or(updated);
    let title = parser::session_title(
        row.map(|row| row.title.as_str()).unwrap_or(""),
        row.map(|row| row.preview.as_str()).unwrap_or(""),
        &tail_prompts,
        &head_prompts,
        &last_prompt,
        &first_prompt,
        &raw_id,
    );
    let entrypoint = parser::session_entrypoint(
        label,
        row.and_then(|row| row.project_id.as_deref()),
        config.entrypoint_label,
    );
    let size_bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);

    Ok(SessionSummary {
        harness: config.name.to_string(),
        session_id: raw_id.clone(),
        path: path.to_path_buf(),
        cwd,
        updated,
        title,
        first_prompt,
        last_prompt,
        started: Some(started),
        branch: String::new(),
        model: String::new(),
        entrypoint: entrypoint.clone(),
        version: String::new(),
        size_bytes,
        variants: entrypoint,
        archived: snap.archived.contains(&raw_id),
        ref_id: String::new(),
    })
}

pub(super) fn load_session(
    config: FamilyConfig,
    summary: &SessionSummary,
) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let transcript = store::transcript_file(config, &summary.session_id).map(|(path, _)| path);
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited: Vec<(String, usize)> = Vec::new();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut turn_count = 0usize;
    let mut todos = Vec::new();
    let cwd = summary.cwd.clone();

    if let Some(transcript) = transcript {
        for record in iter_file_records(&transcript) {
            if let Some(timestamp) = parser::record_timestamp(&record) {
                if started.map(|current| timestamp < current).unwrap_or(true) {
                    started = Some(timestamp);
                }
                if timestamp > updated {
                    updated = timestamp;
                }
            }
            let prompt = parser::prompt_text(&record);
            if !prompt.is_empty() {
                push_exchange(&mut exchanges, current.take());
                let cleaned = block_text(&prompt, MAX_PROMPT_CHARS);
                let timestamp = parser::record_timestamp(&record);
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
                continue;
            }
            match parser::record_type(&record) {
                "CHECKPOINT" => {
                    if let Some(content) = record.get("content").and_then(Value::as_str) {
                        let parsed = parser::checkpoint_todos(content);
                        if !parsed.is_empty() {
                            todos = parsed;
                        }
                    }
                }
                "PLANNER_RESPONSE" => absorb_planner(
                    &record,
                    &cwd,
                    &mut current,
                    &mut tool_counts,
                    &mut recent_tools,
                    &mut edited,
                ),
                _ => {}
            }
        }
    }
    push_exchange(&mut exchanges, current.take());
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    summary.first_prompt = first_prompt;
    summary.last_prompt = last_prompt;
    summary.started = started;
    summary.updated = updated;

    if edited.len() > MAX_EDITED_FILES {
        let drop_count = edited.len() - MAX_EDITED_FILES;
        edited.drain(0..drop_count);
    }
    let edited_files = edited
        .into_iter()
        .map(|(path, count)| EditedFile { path, count })
        .collect();

    Ok(SessionDetail {
        summary,
        compact_summary: String::new(),
        todos,
        exchanges: exchanges.into_iter().collect(),
        edited_files,
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    })
}

pub(super) fn iter_prompts(
    config: FamilyConfig,
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let Some((path, _)) = store::transcript_file(config, &summary.session_id) else {
        return Ok(Box::new(std::iter::empty()));
    };
    let records = iter_file_records(&path);
    Ok(Box::new(records.filter_map(|record| {
        let text = parser::prompt_text(&record);
        if text.is_empty() {
            return None;
        }
        Some(UserPrompt {
            text,
            timestamp: parser::record_timestamp(&record),
        })
    })))
}

pub(super) fn contains(config: FamilyConfig, summary: &SessionSummary, tokens: &[String]) -> bool {
    let mut remaining: HashSet<String> = tokens
        .iter()
        .map(|token| normalize_text(token))
        .filter(|token| !token.is_empty())
        .collect();
    if remaining.is_empty() {
        return true;
    }
    if let Some((path, _)) = store::transcript_file(config, &summary.session_id) {
        scan_file(&path, &mut remaining);
    } else if summary.path.is_file() {
        scan_file(&summary.path, &mut remaining);
    }
    remaining.is_empty()
}

fn absorb_planner(
    record: &Map<String, Value>,
    cwd: &str,
    current: &mut Option<Exchange>,
    tool_counts: &mut BTreeMap<String, usize>,
    recent_tools: &mut VecDeque<ToolCall>,
    edited: &mut Vec<(String, usize)>,
) {
    let timestamp = parser::record_timestamp(record);
    let text = parser::planner_text(record);
    if !text.is_empty() {
        let exchange = current.get_or_insert_with(|| empty_exchange(timestamp));
        exchange
            .assistant_texts
            .push(block_text(&text, MAX_ASSISTANT_CHARS));
        trim_tail(&mut exchange.assistant_texts, MAX_ASSISTANT_BLOCKS);
    }
    for call in parser::planner_calls(record, cwd) {
        if !call.edited_path.is_empty() {
            bump_edit(edited, &call.edited_path);
        }
        let exchange = current.get_or_insert_with(|| empty_exchange(timestamp));
        let tool = ToolCall {
            name: call.name,
            detail: call.detail,
            timestamp,
        };
        exchange.tools.push(tool.clone());
        trim_tail(&mut exchange.tools, MAX_TOOLS_PER_EXCHANGE);
        *tool_counts.entry(tool.name.clone()).or_insert(0) += 1;
        recent_tools.push_back(tool);
        if recent_tools.len() > MAX_RECENT_TOOLS {
            recent_tools.pop_front();
        }
    }
}

fn bump_edit(edited: &mut Vec<(String, usize)>, path: &str) {
    if let Some(index) = edited.iter().position(|(existing, _)| existing == path) {
        let count = edited[index].1 + 1;
        edited.remove(index);
        edited.push((path.to_string(), count));
    } else {
        edited.push((path.to_string(), 1));
    }
}

fn empty_exchange(timestamp: Option<DateTime<Utc>>) -> Exchange {
    Exchange {
        user_text: String::new(),
        timestamp,
        assistant_texts: Vec::new(),
        tools: Vec::new(),
    }
}

fn push_exchange(exchanges: &mut VecDeque<Exchange>, current: Option<Exchange>) {
    let Some(current) = current else {
        return;
    };
    if current.user_text.is_empty()
        && current.assistant_texts.is_empty()
        && current.tools.is_empty()
    {
        return;
    }
    if exchanges.len() == MAX_EXCHANGES {
        exchanges.pop_front();
    }
    exchanges.push_back(current);
}

fn trim_tail<T>(items: &mut Vec<T>, limit: usize) {
    if items.len() > limit {
        let drop_count = items.len() - limit;
        items.drain(0..drop_count);
    }
}

fn edge_prompts(head: &[String], tail: &[String]) -> (String, String) {
    let mut first = head
        .first()
        .map(|text| block_text(text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    let mut last = tail
        .last()
        .map(|text| block_text(text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    if first.is_empty() {
        if let Some(text) = tail.first() {
            first = block_text(text, MAX_PROMPT_CHARS);
        }
    }
    if last.is_empty() {
        if let Some(text) = head.last() {
            last = block_text(text, MAX_PROMPT_CHARS);
        }
    }
    if first.is_empty() {
        first.clone_from(&last);
    }
    if last.is_empty() {
        last.clone_from(&first);
    }
    (first, last)
}

fn prompt_texts(records: &[Map<String, Value>]) -> Vec<String> {
    records
        .iter()
        .map(parser::prompt_text)
        .filter(|text| !text.is_empty())
        .collect()
}

fn updated_at(path: &Path, row: Option<&SummaryRow>, tail: &[Map<String, Value>]) -> DateTime<Utc> {
    if let Some(timestamp) = row.and_then(|row| row.last_modified) {
        return timestamp;
    }
    for record in tail.iter().rev() {
        if let Some(timestamp) = parser::record_timestamp(record) {
            return timestamp;
        }
    }
    file_mtime(path).unwrap_or_else(Utc::now)
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn is_conversation_db(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with(".db"))
}

fn session_id_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn scan_file(path: &Path, remaining: &mut HashSet<String>) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let mut overlap = Vec::new();
    let mut chunk = vec![0u8; SCAN_CHUNK];
    while !remaining.is_empty() {
        let Ok(read) = file.read(&mut chunk) else {
            return;
        };
        if read == 0 {
            break;
        }
        let mut data = Vec::with_capacity(overlap.len() + read);
        data.extend_from_slice(&overlap);
        data.extend_from_slice(&chunk[..read]);
        let text = normalize_text(&decode_utf8_ignore(&data));
        remaining.retain(|token| !text.contains(token));
        let keep = data.len().min(SCAN_OVERLAP);
        overlap.clear();
        overlap.extend_from_slice(&data[data.len() - keep..]);
    }
}

/// Drop illegal UTF-8 bytes instead of inserting U+FFFD, matching Python's
/// `decode("utf-8", "ignore")`. A token split by a bad byte still matches.
fn decode_utf8_ignore(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    while !rest.is_empty() {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(err) => {
                let good = err.valid_up_to();
                if good > 0 {
                    out.push_str(std::str::from_utf8(&rest[..good]).unwrap_or(""));
                }
                match err.error_len() {
                    Some(len) => rest = &rest[good + len..],
                    None => break,
                }
            }
        }
    }
    out
}
