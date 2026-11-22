//! Bounded summary and single-pass load for one Oh My Pi session file.
//!
//! `summarize` reads a head slice (2 MiB or 400 lines) and a tail slice
//! (1.5 MiB). `load`, `iter_prompts`, and `usage_summary` each stream the
//! file once and skip corrupt lines. Subagent transcripts are not sessions.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::parser::{
    assistant_text, compaction_summary, first_prompt, header_cwd, header_session_id,
    header_version, last_prompt, latest_timestamp, message, model_change_value, model_from,
    parsed_tools, prompt_from_record, read_header, title_from, title_value, MAX_ASSISTANT_CHARS,
    MAX_PROMPT_CHARS,
};
use super::store::{is_subagent_path, session_id_from_path};
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::{choose_title, is_generic};
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, TodoItem, ToolCall, UsageSummary,
    UserPrompt,
};
use crate::util::{
    block_text, iter_file_records, iter_head_records, iter_tail_records, parse_timestamp,
};

pub(super) const HEAD_BYTES: usize = 2_000_000;
pub(super) const HEAD_RECORDS: usize = 400;
pub(super) const TAIL_BYTES: u64 = 1_500_000;
const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    if is_subagent_path(path) {
        return Err(FmsError::User(format!(
            "Oh My Pi subagent transcript is not a resumable session: {}",
            path.display()
        )));
    }
    let head = iter_head_records(path, HEAD_BYTES, HEAD_RECORDS);
    if head.is_empty() {
        return Err(FmsError::User(format!(
            "cannot read Oh My Pi session transcript: {}",
            path.display()
        )));
    }
    let tail = iter_tail_records(path, TAIL_BYTES);
    let recent: &[Map<String, Value>] = if tail.is_empty() { &head } else { &tail };

    let header = read_header(&head);
    let session_id = header
        .and_then(header_session_id)
        .unwrap_or_else(|| session_id_from_path(path));
    let mut started = header
        .and_then(|record| record.get("timestamp").and_then(parse_timestamp))
        .or_else(|| {
            head.iter()
                .find_map(|record| record.get("timestamp").and_then(parse_timestamp))
        });
    let mut updated = latest_timestamp(recent).or_else(|| latest_timestamp(&head));

    let mut first = first_prompt(&head);
    let mut last = last_prompt(recent);
    if last.is_empty() {
        last = last_prompt(&head);
    }
    if first.is_empty() {
        first.clone_from(&last);
    }
    if last.is_empty() {
        last.clone_from(&first);
    }

    let mut title = title_from(recent);
    if title.is_empty() {
        title = title_from(&head);
    }
    if title.is_empty() || is_generic(&title) {
        title = choose_title(&first, &last);
        if title.is_empty() {
            title.clone_from(&session_id);
        }
    }

    let cwd = header.map(header_cwd).unwrap_or_default();
    let version = header.map(header_version).unwrap_or_default();
    let recent_model = model_from(recent);
    let model = if recent_model.is_empty() {
        model_from(&head)
    } else {
        recent_model
    };

    if updated.is_none() {
        updated = file_mtime(path);
    }
    let updated = updated.unwrap_or_else(Utc::now);
    if started.is_none() {
        started = Some(updated);
    }
    let size_bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: path.to_path_buf(),
        cwd,
        updated,
        title,
        first_prompt: first,
        last_prompt: last,
        started,
        branch: String::new(),
        model,
        entrypoint: "cli".to_string(),
        version,
        size_bytes,
        variants: VARIANTS.to_string(),
        archived: false,
        ref_id: String::new(),
    })
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited: Vec<EditedFile> = Vec::new();
    let mut cwd = summary.cwd.clone();
    let mut model = summary.model.clone();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut compact_summary = String::new();
    let mut transcript_todos: Vec<TodoItem> = Vec::new();
    let mut turn_count = 0usize;

    for record in iter_file_records(&summary.path) {
        if let Some(timestamp) = record.get("timestamp").and_then(parse_timestamp) {
            if started.map(|current| timestamp < current).unwrap_or(true) {
                started = Some(timestamp);
            }
            if timestamp > updated {
                updated = timestamp;
            }
        }

        match record.get("type").and_then(Value::as_str) {
            Some("session") => {
                let header_cwd = header_cwd(&record);
                if !header_cwd.is_empty() {
                    cwd = header_cwd;
                }
                let version = header_version(&record);
                if !version.is_empty() {
                    summary.version = version;
                }
                continue;
            }
            Some("title" | "title_change") => {
                if let Some(title) = title_value(&record) {
                    summary.title = title;
                }
                continue;
            }
            Some("model_change") => {
                if let Some(candidate) = model_change_value(&record) {
                    model = candidate;
                }
                continue;
            }
            Some("compaction") => {
                let summary_text = compaction_summary(&record);
                if !summary_text.is_empty() {
                    compact_summary = summary_text;
                }
                continue;
            }
            _ => {}
        }

        let Some(message) = message(&record) else {
            continue;
        };
        let timestamp = record.get("timestamp").and_then(parse_timestamp);
        match message.get("role").and_then(Value::as_str) {
            Some("assistant") => {
                if model.is_empty() {
                    if let Some(candidate) = message.get("model").and_then(Value::as_str) {
                        let trimmed = candidate.trim();
                        if !trimmed.is_empty() {
                            model = trimmed.to_string();
                        }
                    }
                }
                let text = assistant_text(&record);
                if !text.is_empty() {
                    let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
                    push_capped(
                        &mut exchange.assistant_texts,
                        block_text(&text, MAX_ASSISTANT_CHARS),
                        MAX_ASSISTANT_BLOCKS,
                    );
                }
                for hit in parsed_tools(&record, &cwd) {
                    let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
                    *tool_counts.entry(hit.name.clone()).or_insert(0) += 1;
                    if !hit.todos.is_empty() {
                        transcript_todos = hit.todos;
                    }
                    if !hit.edited_path.is_empty() {
                        note_edit(&mut edited, hit.edited_path);
                    }
                    let call = ToolCall {
                        name: hit.name,
                        detail: hit.detail,
                        timestamp,
                    };
                    push_capped(&mut exchange.tools, call.clone(), MAX_TOOLS_PER_EXCHANGE);
                    push_capped_deque(&mut recent_tools, call, MAX_RECENT_TOOLS);
                }
            }
            Some("user") => {
                let text = prompt_from_record(&record);
                if text.is_empty() {
                    continue;
                }
                append_exchange(&mut exchanges, &mut current);
                let cleaned = block_text(&text, MAX_PROMPT_CHARS);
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
            }
            _ => {}
        }
    }
    append_exchange(&mut exchanges, &mut current);

    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if !cwd.is_empty() {
        summary.cwd = cwd;
    }
    summary.model = model;
    summary.first_prompt = first_prompt.clone();
    summary.last_prompt = last_prompt;
    summary.started = started;
    summary.updated = updated;
    if summary.title.is_empty() {
        let chosen = choose_title(&first_prompt, &summary.last_prompt);
        if !chosen.is_empty() {
            summary.title = chosen;
        }
    }
    if edited.len() > MAX_EDITED_FILES {
        let extra = edited.len() - MAX_EDITED_FILES;
        edited.drain(0..extra);
    }

    Ok(SessionDetail {
        summary,
        compact_summary,
        todos: transcript_todos,
        exchanges: exchanges.into_iter().collect(),
        edited_files: edited,
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    if is_subagent_path(&summary.path) {
        return Ok(Box::new(std::iter::empty()));
    }
    Ok(Box::new(PromptIter {
        inner: iter_file_records(&summary.path),
        seen: HashSet::new(),
        position: 0,
    }))
}

pub(super) fn usage_summary(summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
    let mut totals = UsageSummary::default();
    for record in iter_file_records(&summary.path) {
        let Some(message) = message(&record) else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(usage) = message.get("usage").and_then(Value::as_object) else {
            continue;
        };
        add_token(&mut totals.tokens_input, usage.get("input"));
        add_token(&mut totals.tokens_output, usage.get("output"));
        add_token(&mut totals.tokens_cache_read, usage.get("cacheRead"));
        if let Some(cost) = usage.get("cost").and_then(Value::as_object) {
            add_cost(&mut totals.cost, cost.get("total"));
        }
    }
    if totals.is_empty() {
        Ok(None)
    } else {
        Ok(Some(totals))
    }
}

#[derive(Hash, Eq, PartialEq)]
enum DedupKey {
    Id(String),
    Pos(usize),
}

struct PromptIter {
    inner: Box<dyn Iterator<Item = Map<String, Value>>>,
    seen: HashSet<DedupKey>,
    position: usize,
}

impl Iterator for PromptIter {
    type Item = UserPrompt;

    fn next(&mut self) -> Option<Self::Item> {
        for record in self.inner.by_ref() {
            let position = self.position;
            self.position += 1;
            let key = match record.get("id").and_then(Value::as_str) {
                Some(id) => DedupKey::Id(id.to_string()),
                None => DedupKey::Pos(position),
            };
            if self.seen.contains(&key) {
                continue;
            }
            let text = prompt_from_record(&record);
            if text.is_empty() {
                continue;
            }
            self.seen.insert(key);
            return Some(UserPrompt {
                text,
                timestamp: record.get("timestamp").and_then(parse_timestamp),
            });
        }
        None
    }
}

fn note_edit(edited: &mut Vec<EditedFile>, path: String) {
    if let Some(existing) = edited.iter_mut().find(|item| item.path == path) {
        existing.count += 1;
    } else {
        edited.push(EditedFile { path, count: 1 });
    }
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

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn add_token(slot: &mut Option<u64>, value: Option<&Value>) {
    let Some(Value::Number(number)) = value else {
        return;
    };
    let add = if let Some(value) = number.as_u64() {
        value
    } else if let Some(value) = number.as_i64() {
        if value < 0 {
            return;
        }
        value as u64
    } else if let Some(value) = number.as_f64() {
        if !value.is_finite() || value < 0.0 || value.fract() != 0.0 {
            return;
        }
        value as u64
    } else {
        return;
    };
    *slot = Some(slot.unwrap_or(0).saturating_add(add));
}

fn add_cost(slot: &mut Option<f64>, value: Option<&Value>) {
    let Some(Value::Number(number)) = value else {
        return;
    };
    let Some(amount) = number.as_f64() else {
        return;
    };
    if !amount.is_finite() {
        return;
    }
    *slot = Some(slot.unwrap_or(0.0) + amount);
}
