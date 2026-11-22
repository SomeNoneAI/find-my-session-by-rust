//! Bounded summarize plus single-pass `load`, `iter_prompts`, and `contains`.
//!
//! `summarize` reads a head slice (2 MB or 800 records) and a tail slice
//! (512 KB). `load` and `iter_prompts` stream the file once. `contains` scans
//! that same transcript, so a match in one session cannot leak into another.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::Path;

use super::db::{self, SessionMeta};
use super::parser::{
    ai_title, arguments_map, assistant_text, compaction_body, content_text, edited_path,
    initial_summary_prompt, is_compaction, is_edit_tool, prompt_from_record, record_cwd,
    request_model_id, tool_detail_text, tool_name,
};
use super::store;
use super::FamilyConfig;
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::is_generic;
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{
    block_text, file_contains_all, iter_head_records, iter_tail_records, one_line, parse_timestamp,
};

const HEAD_BYTES: usize = 2_000_000;
const HEAD_RECORDS: usize = 800;
const TAIL_BYTES: u64 = 512_000;
const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
const MAX_EXCHANGES: usize = 50;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;
const CONTAINS_CHUNK: usize = 4 * 1024 * 1024;

pub(super) fn summarize(config: FamilyConfig, path: &Path) -> FmsResult<SessionSummary> {
    let meta = std::fs::metadata(path)?;
    let head = iter_head_records(path, HEAD_BYTES, HEAD_RECORDS);
    let tail = iter_tail_records(path, TAIL_BYTES);
    if head.is_empty() && tail.is_empty() {
        return Err(FmsError::Parse(format!(
            "cannot read workbuddy transcript: {}",
            path.display()
        )));
    }

    let head_prompts = prompts_in(&head);
    let tail_prompts = prompts_in(&tail);
    let initial = {
        let from_head = initial_summary_prompt(&head);
        if from_head.is_empty() {
            initial_summary_prompt(&tail)
        } else {
            from_head
        }
    };
    let mut first_prompt = head_prompts
        .first()
        .map(|(text, _)| block_text(text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    let mut last_prompt = tail_prompts
        .last()
        .map(|(text, _)| block_text(text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    if first_prompt.is_empty() {
        let initial_block = block_text(&initial, MAX_PROMPT_CHARS);
        first_prompt = if initial_block.is_empty() {
            last_prompt.clone()
        } else {
            initial_block
        };
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }

    let session_id = session_id_of(path);
    let row = db::session_meta(config, &session_id);
    let (mut cwd, mut model, started_row, updated_row, archived) = match &row {
        Some(row) => (
            row.cwd.clone(),
            row.model.clone(),
            row.created_at,
            row.updated_at,
            row.archived,
        ),
        None => (String::new(), String::new(), None, None, false),
    };

    let mut started_from_head = None;
    for record in &head {
        if cwd.is_empty() {
            let candidate = record_cwd(record);
            if !candidate.is_empty() {
                cwd = candidate;
            }
        }
        if model.is_empty() {
            let candidate = request_model_id(record);
            if !candidate.is_empty() {
                model = candidate;
            }
        }
        if started_from_head.is_none() {
            started_from_head = record.get("timestamp").and_then(parse_timestamp);
        }
        if !cwd.is_empty() && !model.is_empty() && started_from_head.is_some() {
            break;
        }
    }

    let tail_updated = tail
        .iter()
        .rev()
        .find_map(|record| record.get("timestamp").and_then(parse_timestamp));
    let started = started_row.or(started_from_head);
    let updated = updated_row
        .or(tail_updated)
        .unwrap_or_else(|| file_mtime(&meta));
    let started = started.unwrap_or(updated);

    let title = choose_workbuddy_title(
        row.as_ref(),
        &head,
        &head_prompts,
        &tail_prompts,
        &first_prompt,
        &last_prompt,
        &session_id,
    );

    Ok(SessionSummary {
        harness: config.name.to_string(),
        session_id,
        path: path.to_path_buf(),
        cwd,
        updated,
        title,
        first_prompt,
        last_prompt,
        started: Some(started),
        branch: String::new(),
        model,
        entrypoint: "desktop".to_string(),
        version: String::new(),
        size_bytes: meta.len(),
        variants: config.variants.to_string(),
        archived,
        ref_id: String::new(),
    })
}

pub(super) fn load_session(
    config: FamilyConfig,
    summary: &SessionSummary,
) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited = EditedFiles::default();
    let cwd = summary.cwd.clone();
    let mut model = summary.model.clone();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut initial_prompt = String::new();
    let mut compact_summary = String::new();
    let mut turn_count = 0usize;

    for record in crate::util::iter_file_records(&summary.path) {
        let timestamp = record.get("timestamp").and_then(parse_timestamp);
        if let Some(ts) = timestamp {
            if started.map(|current| ts < current).unwrap_or(true) {
                started = Some(ts);
            }
            if ts > updated {
                updated = ts;
            }
        }

        let record_type = record.get("type").and_then(Value::as_str).unwrap_or("");
        if record_type == "summary" {
            if initial_prompt.is_empty() {
                initial_prompt = initial_summary_prompt(std::slice::from_ref(&record));
            }
            continue;
        }

        let content = content_text(&record);
        if record_type == "message" && is_compaction(&record, &content) {
            compact_summary = block_text(&compaction_body(&content), MAX_SUMMARY_CHARS);
            continue;
        }

        if let Some(prompt) = prompt_from_record(&record) {
            flush_exchange(&mut exchanges, current.take());
            let cleaned = block_text(&prompt, MAX_PROMPT_CHARS);
            current = Some(Exchange {
                user_text: cleaned.clone(),
                timestamp,
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            });
            turn_count += 1;
            last_prompt.clone_from(&cleaned);
            if first_prompt.is_empty() {
                first_prompt = cleaned;
            }
            continue;
        }

        let assistant = assistant_text(&record);
        if !assistant.trim().is_empty() {
            if current.is_none() {
                current = Some(empty_exchange(timestamp));
            }
            if let Some(exchange) = current.as_mut() {
                push_capped(
                    &mut exchange.assistant_texts,
                    block_text(&assistant, MAX_ASSISTANT_CHARS),
                    MAX_ASSISTANT_BLOCKS,
                );
            }
            continue;
        }

        if record_type != "function_call" {
            continue;
        }
        let arguments = arguments_map(&record);
        let name = tool_name(&record);
        let tool = ToolCall {
            name: name.clone(),
            detail: tool_detail_text(&arguments),
            timestamp,
        };
        if current.is_none() {
            current = Some(empty_exchange(timestamp));
        }
        if let Some(exchange) = current.as_mut() {
            push_capped(&mut exchange.tools, tool.clone(), MAX_TOOLS_PER_EXCHANGE);
        }
        *tool_counts.entry(name.clone()).or_insert(0) += 1;
        push_recent(&mut recent_tools, tool);
        if is_edit_tool(&name) {
            edited.touch(edited_path(&arguments, &cwd));
        }
        let request_model = request_model_id(&record);
        if !request_model.is_empty() {
            model = request_model;
        }
    }
    flush_exchange(&mut exchanges, current.take());

    if first_prompt.is_empty() {
        let initial_block = block_text(&initial_prompt, MAX_PROMPT_CHARS);
        first_prompt = if initial_block.is_empty() {
            last_prompt.clone()
        } else {
            initial_block
        };
    }
    summary.model = model;
    summary.first_prompt = first_prompt;
    summary.last_prompt = last_prompt;
    summary.started = started;
    summary.updated = updated;
    let todos = store::load_todos(&store::home_path(config), &summary.session_id);

    Ok(SessionDetail {
        summary,
        compact_summary,
        todos,
        exchanges: exchanges.into_iter().collect(),
        edited_files: edited.finish(),
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let records = crate::util::iter_file_records(&summary.path);
    Ok(Box::new(records.filter_map(|record| {
        let text = prompt_from_record(&record)?;
        Some(UserPrompt {
            text,
            timestamp: record.get("timestamp").and_then(parse_timestamp),
        })
    })))
}

pub(super) fn contains(path: &Path, tokens: &[String]) -> bool {
    file_contains_all(path, tokens, CONTAINS_CHUNK)
}

fn prompts_in(records: &[Map<String, Value>]) -> Vec<(String, Option<DateTime<Utc>>)> {
    let mut prompts = Vec::new();
    for record in records {
        if let Some(text) = prompt_from_record(record) {
            prompts.push((text, record.get("timestamp").and_then(parse_timestamp)));
        }
    }
    prompts
}

fn choose_workbuddy_title(
    row: Option<&SessionMeta>,
    head: &[Map<String, Value>],
    head_prompts: &[(String, Option<DateTime<Utc>>)],
    tail_prompts: &[(String, Option<DateTime<Utc>>)],
    first_prompt: &str,
    last_prompt: &str,
    session_id: &str,
) -> String {
    if let Some(row) = row {
        for candidate in [&row.custom_title, &row.title] {
            if !candidate.trim().is_empty() && !is_generic(candidate) {
                return one_line(candidate, 100);
            }
        }
    }
    let generated = ai_title(head);
    if !generated.is_empty() {
        return generated;
    }
    for (text, _) in tail_prompts.iter().rev().chain(head_prompts.iter()) {
        if !text.is_empty() && !is_generic(text) {
            return one_line(text, 100);
        }
    }
    let fallback = if !last_prompt.is_empty() {
        last_prompt
    } else {
        first_prompt
    };
    let lined = one_line(fallback, 100);
    if lined.is_empty() {
        session_id.to_string()
    } else {
        lined
    }
}

fn session_id_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn file_mtime(meta: &std::fs::Metadata) -> DateTime<Utc> {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|duration| {
            DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
        })
        .unwrap_or_else(Utc::now)
}

fn empty_exchange(timestamp: Option<DateTime<Utc>>) -> Exchange {
    Exchange {
        user_text: String::new(),
        timestamp,
        assistant_texts: Vec::new(),
        tools: Vec::new(),
    }
}

fn flush_exchange(exchanges: &mut VecDeque<Exchange>, current: Option<Exchange>) {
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

fn push_capped<T>(items: &mut Vec<T>, item: T, max: usize) {
    items.push(item);
    if items.len() > max {
        let extra = items.len() - max;
        items.drain(0..extra);
    }
}

fn push_recent(recent: &mut VecDeque<ToolCall>, tool: ToolCall) {
    if recent.len() == MAX_RECENT_TOOLS {
        recent.pop_front();
    }
    recent.push_back(tool);
}

#[derive(Default)]
struct EditedFiles {
    order: Vec<String>,
    counts: HashMap<String, usize>,
}

impl EditedFiles {
    fn touch(&mut self, path: String) {
        if path.is_empty() {
            return;
        }
        if let Some(pos) = self.order.iter().position(|item| item == &path) {
            self.order.remove(pos);
        }
        self.order.push(path.clone());
        *self.counts.entry(path).or_insert(0) += 1;
    }

    fn finish(self) -> Vec<EditedFile> {
        let start = self.order.len().saturating_sub(MAX_EDITED_FILES);
        self.order[start..]
            .iter()
            .map(|path| EditedFile {
                path: path.clone(),
                count: self.counts[path],
            })
            .collect()
    }
}
