use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::parser::{
    assign_if_nonempty, assistant_text, content_text, first_prompt_in, is_edit_tool, json_truthy,
    last_prompt_in, last_prompt_marker, last_string, latest_timestamp, meta_or, model_from,
    prompt_from_record, title_from, todo_from_tool_input, tool_detail_keys, tool_use_blocks,
    MAX_PROMPT_CHARS,
};
use super::store::{is_subagent_path, todos_for};
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::{choose_title, file_path, tool_detail_for, FILE_KEYS};
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, TodoItem, ToolCall, UsageSummary,
    UserPrompt,
};
use crate::util::{
    block_text, iter_file_records, iter_head_records, iter_tail_records, parse_timestamp,
};

const HEAD_BYTES: usize = 2_000_000;
const HEAD_RECORDS: usize = 400;
const TAIL_BYTES: u64 = 1_500_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
pub(super) const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_BLOCKS: usize = 3;
pub(super) const MAX_TOOLS_PER_EXCHANGE: usize = 8;
pub(super) const MAX_RECENT_TOOLS: usize = 20;
pub(super) const MAX_EDITED_FILES: usize = 30;

pub(super) fn summarize_transcript(path: &Path) -> FmsResult<SessionSummary> {
    if is_subagent_path(path) {
        return Err(FmsError::User(format!(
            "Claude Code subagent transcript is not a resumable session: {}",
            path.display()
        )));
    }
    let head = iter_head_records(path, HEAD_BYTES, HEAD_RECORDS);
    if head.is_empty() {
        return Err(FmsError::User(format!(
            "cannot read Claude Code transcript: {}",
            path.display()
        )));
    }
    let tail = iter_tail_records(path, TAIL_BYTES);
    let recent: &[Map<String, Value>] = if tail.is_empty() { &head } else { &tail };

    let mut session_id = last_string(&head, "sessionId");
    if session_id.is_empty() {
        session_id = last_string(recent, "sessionId");
    }
    if session_id.is_empty() {
        session_id = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
    }

    let mut started = head
        .first()
        .and_then(|record| record.get("timestamp"))
        .and_then(parse_timestamp);
    if started.is_none() {
        for record in &head {
            if let Some(ts) = record.get("timestamp").and_then(parse_timestamp) {
                started = Some(ts);
                break;
            }
        }
    }
    let updated = latest_timestamp(recent)
        .or_else(|| latest_timestamp(&head))
        .or_else(|| file_mtime(path))
        .unwrap_or_else(Utc::now);
    let started = started.unwrap_or(updated);

    let mut first_prompt = first_prompt_in(&head);
    let mut last_prompt = last_prompt_in(recent);
    if last_prompt.is_empty() {
        last_prompt = last_prompt_marker(recent);
    }
    if last_prompt.is_empty() {
        last_prompt = last_prompt_in(&head);
    }
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }

    let title = title_from(recent, &head, &first_prompt, &last_prompt, &session_id);
    let cwd = meta_or(recent, &head, "cwd");
    let branch = meta_or(recent, &head, "gitBranch");
    let version = meta_or(recent, &head, "version");
    let entrypoint = meta_or(recent, &head, "entrypoint");
    let model = {
        let from_recent = model_from(recent);
        if from_recent.is_empty() {
            model_from(&head)
        } else {
            from_recent
        }
    };
    let size_bytes = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: path.to_path_buf(),
        cwd,
        updated,
        title,
        first_prompt,
        last_prompt,
        started: Some(started),
        branch,
        model,
        entrypoint,
        version,
        size_bytes,
        variants: VARIANTS.to_string(),
        archived: false,
        ref_id: String::new(),
    })
}

pub(super) fn load_session(home: &Path, summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited_order: Vec<String> = Vec::new();
    let mut edited_counts: HashMap<String, usize> = HashMap::new();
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
        let timestamp = record.get("timestamp").and_then(parse_timestamp);
        if let Some(ts) = timestamp {
            if started.map(|current| ts < current).unwrap_or(true) {
                started = Some(ts);
            }
            if ts > updated {
                updated = ts;
            }
        }
        assign_if_nonempty(&mut cwd, record.get("cwd"));
        assign_if_nonempty(&mut summary.branch, record.get("gitBranch"));
        assign_if_nonempty(&mut summary.version, record.get("version"));
        assign_if_nonempty(&mut summary.entrypoint, record.get("entrypoint"));

        match record.get("type").and_then(Value::as_str) {
            Some("summary") => {
                if let Some(Value::String(candidate)) = record.get("summary") {
                    if !candidate.trim().is_empty() {
                        compact_summary = block_text(candidate, MAX_SUMMARY_CHARS);
                    }
                }
                continue;
            }
            Some("system") => continue,
            Some("assistant") => {
                if let Some(message) = record.get("message").and_then(Value::as_object) {
                    if let Some(Value::String(candidate)) = message.get("model") {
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
                for (name, arguments) in tool_use_blocks(&record) {
                    let call = ToolCall {
                        name: name.clone(),
                        detail: tool_detail_for(&name, arguments.as_object(), tool_detail_keys()),
                        timestamp,
                    };
                    let exchange = current.get_or_insert_with(|| new_exchange(timestamp));
                    push_capped(&mut exchange.tools, call.clone(), MAX_TOOLS_PER_EXCHANGE);
                    *tool_counts.entry(name.clone()).or_insert(0) += 1;
                    if recent_tools.len() == MAX_RECENT_TOOLS {
                        recent_tools.pop_front();
                    }
                    recent_tools.push_back(call);
                    if name == "TodoWrite" {
                        transcript_todos = todo_from_tool_input(&arguments);
                    }
                    if is_edit_tool(&name) {
                        let path_value = file_path(arguments.as_object(), &cwd, FILE_KEYS);
                        if !path_value.is_empty() {
                            if let Some(count) = edited_counts.get_mut(&path_value) {
                                *count += 1;
                            } else {
                                edited_order.push(path_value.clone());
                                edited_counts.insert(path_value, 1);
                            }
                        }
                    }
                }
                continue;
            }
            Some("user") => {}
            _ => continue,
        }

        if json_truthy(record.get("isCompactSummary")) {
            let content = match record.get("message").and_then(Value::as_object) {
                Some(message) => content_text(message.get("content")).0,
                None => String::new(),
            };
            if !content.trim().is_empty() {
                compact_summary = block_text(&content, MAX_SUMMARY_CHARS);
            }
            continue;
        }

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
    append_exchange(&mut exchanges, &mut current);

    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    summary.cwd = cwd;
    summary.model = model;
    summary.first_prompt = first_prompt.clone();
    summary.last_prompt.clone_from(&last_prompt);
    summary.started = started;
    summary.updated = updated;
    if summary.title.is_empty() {
        let chosen = choose_title(&first_prompt, &last_prompt);
        if !chosen.is_empty() {
            summary.title = chosen;
        }
    }

    let start = edited_order.len().saturating_sub(MAX_EDITED_FILES);
    let edited_files = edited_order[start..]
        .iter()
        .map(|path| EditedFile {
            path: path.clone(),
            count: edited_counts.get(path).copied().unwrap_or(1),
        })
        .collect();
    let todos = todos_for(home, &summary.session_id, transcript_todos);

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
        if record.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(message) = record.get("message").and_then(Value::as_object) else {
            continue;
        };
        let Some(usage) = message.get("usage").and_then(Value::as_object) else {
            continue;
        };
        add_token(&mut totals.tokens_input, usage.get("input_tokens"));
        add_token(&mut totals.tokens_output, usage.get("output_tokens"));
        add_token(
            &mut totals.tokens_cache_read,
            usage.get("cache_read_input_tokens"),
        );
    }
    if totals.is_empty() {
        Ok(None)
    } else {
        Ok(Some(totals))
    }
}

#[derive(Hash, Eq, PartialEq)]
enum DedupKey {
    Uuid(String),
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
            let key = match record.get("uuid").and_then(Value::as_str) {
                Some(uuid) => DedupKey::Uuid(uuid.to_string()),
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
