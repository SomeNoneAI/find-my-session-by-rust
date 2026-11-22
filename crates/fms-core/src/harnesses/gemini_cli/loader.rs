//! Summary, digest, and prompt iteration for one Gemini CLI chat log.
//!
//! `summarize`, `load`, and `iter_prompts` each replay the whole file. A later
//! `$set` snapshot replaces every message that came before it, so a head/tail
//! slice would keep prompts the format has already discarded. The read itself
//! is one line at a time. Exchanges, tools, and assistant blocks stay capped.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, VecDeque};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::parser::{
    clean_prompt, compaction_text, edited_file_paths, error_text, is_human_prompt, message_text,
    model_name, replay_path, replay_reader, tool_responses, MAX_ASSISTANT_CHARS, MAX_PROMPT_CHARS,
};
use super::store::{display_id, project_cwd};
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::is_generic;
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{block_text, one_line, parse_timestamp};

const PROMPT_LIMIT: usize = 200;
const MAX_EXCHANGES: usize = 50;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_RECENT_TOOLS: usize = 20;

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    if !path.is_file() {
        return Err(FmsError::User(format!(
            "gemini-cli session not found: {}",
            path.display()
        )));
    }
    let size = match std::fs::metadata(path) {
        Ok(meta) => meta.len(),
        Err(err) => return Err(FmsError::Io(err.to_string())),
    };
    let file = File::open(path)
        .map_err(|err| FmsError::User(format!("cannot read gemini-cli session: {err}")))?;
    let replay = replay_reader(BufReader::new(file));

    let started = replay
        .header
        .as_ref()
        .and_then(|header| header.get("startTime"))
        .and_then(parse_timestamp);
    let mut updated = replay
        .header
        .as_ref()
        .and_then(|header| header.get("lastUpdated"))
        .and_then(parse_timestamp);
    let mut model = String::new();
    let mut head = VecDeque::new();
    let mut tail = VecDeque::new();
    for message in &replay.messages {
        if let Some(timestamp) = message.get("timestamp").and_then(parse_timestamp) {
            if updated.is_none_or(|current| timestamp > current) {
                updated = Some(timestamp);
            }
        }
        let record_model = model_name(message);
        if !record_model.is_empty() {
            model = record_model;
        }
        if is_human_prompt(message) {
            let text = block_text(&clean_prompt(&message_text(message)), MAX_PROMPT_CHARS);
            push_limited(&mut head, text.clone());
            push_limited(&mut tail, text);
        }
    }

    let mut first_prompt = head.front().cloned().unwrap_or_default();
    let mut last_prompt = tail.back().cloned().unwrap_or_default();
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }
    let session_id = display_id(path);
    let title = choose_title(&head, &tail, &first_prompt, &last_prompt, &session_id);
    let updated = updated
        .or_else(|| file_mtime(path))
        .or(started)
        .unwrap_or_else(Utc::now);
    let started = started.unwrap_or(updated);

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: path.to_path_buf(),
        cwd: project_cwd(path),
        updated,
        title,
        first_prompt,
        last_prompt,
        started: Some(started),
        branch: String::new(),
        model,
        entrypoint: "cli".to_string(),
        version: String::new(),
        size_bytes: size,
        variants: VARIANTS.to_string(),
        archived: false,
        ref_id: String::new(),
    })
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let Ok(file) = File::open(&summary.path) else {
        return Ok(empty_detail(summary));
    };
    let replay = replay_reader(BufReader::new(file));
    Ok(detail_from_replay(summary, &replay.messages))
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let replay = replay_path(&summary.path);
    let prompts = replay.messages.into_iter().filter_map(|message| {
        if !is_human_prompt(&message) {
            return None;
        }
        Some(UserPrompt {
            text: clean_prompt(&message_text(&message)),
            timestamp: message.get("timestamp").and_then(parse_timestamp),
        })
    });
    Ok(Box::new(prompts))
}

fn detail_from_replay(summary: &SessionSummary, messages: &[Map<String, Value>]) -> SessionDetail {
    let mut summary = summary.clone();
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited_files: Vec<EditedFile> = Vec::new();
    let mut model = summary.model.clone();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut compact_summary = String::new();
    let mut turn_count = 0usize;

    for message in messages {
        if let Some(timestamp) = message.get("timestamp").and_then(parse_timestamp) {
            if started.is_none_or(|current| timestamp < current) {
                started = Some(timestamp);
            }
            if timestamp > updated {
                updated = timestamp;
            }
        }
        record_side_state(&mut compact_summary, &mut edited_files, message);

        if message.get("type").and_then(Value::as_str) == Some("info") {
            continue;
        }
        if is_human_prompt(message) {
            append_exchange(&mut exchanges, &mut current);
            let cleaned = block_text(&clean_prompt(&message_text(message)), MAX_PROMPT_CHARS);
            let timestamp = message.get("timestamp").and_then(parse_timestamp);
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

        let tools = tool_responses(message);
        if !tools.is_empty() {
            let timestamp = message.get("timestamp").and_then(parse_timestamp);
            let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
            for tool in tools {
                *tool_counts.entry(tool.name.clone()).or_insert(0) += 1;
                push_capped(&mut exchange.tools, tool.clone(), MAX_TOOLS_PER_EXCHANGE);
                push_capped_deque(&mut recent_tools, tool, MAX_RECENT_TOOLS);
            }
            continue;
        }

        if message.get("type").and_then(Value::as_str) == Some("gemini") {
            let record_model = model_name(message);
            if !record_model.is_empty() {
                model = record_model;
            }
            let text = message_text(message);
            if !text.trim().is_empty() {
                let timestamp = message.get("timestamp").and_then(parse_timestamp);
                let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
                push_capped(
                    &mut exchange.assistant_texts,
                    block_text(&text, MAX_ASSISTANT_CHARS),
                    MAX_ASSISTANT_BLOCKS,
                );
            }
            continue;
        }

        if message.get("type").and_then(Value::as_str) == Some("error") {
            let text = error_text(message);
            if !text.is_empty() {
                let timestamp = message.get("timestamp").and_then(parse_timestamp);
                let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
                push_capped(&mut exchange.assistant_texts, text, MAX_ASSISTANT_BLOCKS);
            }
        }
    }
    append_exchange(&mut exchanges, &mut current);

    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    summary.model = model;
    summary.first_prompt = first_prompt;
    summary.last_prompt = last_prompt;
    summary.started = started;
    summary.updated = updated;

    SessionDetail {
        summary,
        compact_summary,
        todos: Vec::new(),
        exchanges: exchanges.into_iter().collect(),
        edited_files,
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    }
}

fn record_side_state(
    compact_summary: &mut String,
    edited_files: &mut Vec<EditedFile>,
    message: &Map<String, Value>,
) {
    let compacted = compaction_text(message);
    if !compacted.is_empty() {
        *compact_summary = compacted;
    }
    for path in edited_file_paths(message) {
        if path.is_empty() {
            continue;
        }
        if let Some(existing) = edited_files.iter_mut().find(|item| item.path == path) {
            existing.count += 1;
        } else {
            edited_files.push(EditedFile { path, count: 1 });
        }
    }
}

fn choose_title(
    head: &VecDeque<String>,
    tail: &VecDeque<String>,
    first_prompt: &str,
    last_prompt: &str,
    display: &str,
) -> String {
    let seed = if !last_prompt.is_empty() {
        last_prompt
    } else {
        first_prompt
    };
    let mut title = one_line(seed, 100);
    if title.is_empty() || is_generic(&title) {
        let chosen = tail
            .iter()
            .rev()
            .chain(head.iter())
            .find(|prompt| !prompt.is_empty() && !is_generic(prompt));
        title = chosen
            .map(|prompt| one_line(prompt, 100))
            .unwrap_or_default();
        if title.is_empty() {
            title = display.to_string();
        }
    }
    title
}

fn push_limited(items: &mut VecDeque<String>, text: String) {
    if items.len() == PROMPT_LIMIT {
        items.pop_front();
    }
    items.push_back(text);
}

fn push_capped<T>(items: &mut Vec<T>, value: T, max: usize) {
    items.push(value);
    if items.len() > max {
        let extra = items.len() - max;
        items.drain(0..extra);
    }
}

fn push_capped_deque<T>(items: &mut VecDeque<T>, value: T, max: usize) {
    if items.len() == max {
        items.pop_front();
    }
    items.push_back(value);
}

fn append_exchange(exchanges: &mut VecDeque<Exchange>, current: &mut Option<Exchange>) {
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

fn new_exchange(timestamp: Option<DateTime<Utc>>) -> Exchange {
    Exchange {
        user_text: String::new(),
        timestamp,
        assistant_texts: Vec::new(),
        tools: Vec::new(),
    }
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

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}
