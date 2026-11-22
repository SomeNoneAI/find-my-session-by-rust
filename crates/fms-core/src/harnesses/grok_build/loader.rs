//! Bounded summary, single-pass transcript load, and deep search.
//!
//! `iter_prompts` joins chunks that share a `promptIndex` and then cleans the
//! joined text. `load` cleans each chunk first and only joins chunks that both
//! carry the same present index. Those two passes are intentionally different.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use super::parser::{
    compaction_summary, edited_path, is_edit_tool, iter_prompt_events, meta_flag, normalize_todos,
    prompt_from_update, prompt_index, prompts_in, read_jsonl_tail, text_content, tool_detail_text,
    tool_name, update_of, HEAD_BYTES, HEAD_RECORDS, MAX_ASSISTANT_CHARS, MAX_PROMPT_CHARS,
};
use super::store::{self, file_mtime, group_cwd, is_subagent_session, session_dir};
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::{choose_title, is_generic};
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, TodoItem, ToolCall, UserPrompt,
};
use crate::util::{
    block_text, iter_file_records, iter_head_records, normalize_text, one_line, parse_timestamp,
};

const MAX_EXCHANGES: usize = 50;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;
const CONTAINS_CHUNK: usize = 4 * 1024 * 1024;
const CONTAINS_OVERLAP: usize = 512;

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    let Some(dir) = session_dir(path) else {
        return Err(FmsError::User(format!(
            "not a Grok Build session: {}",
            path.display()
        )));
    };
    let updates = dir.join("updates.jsonl");
    if !updates.is_file() {
        return Err(FmsError::User(format!(
            "cannot read Grok Build transcript: {}",
            updates.display()
        )));
    }
    let data = store::load_json_file(&dir.join("summary.json")).unwrap_or_default();
    if is_subagent_session(&dir, &data) {
        return Err(FmsError::User(format!(
            "Grok Build subagent session is not resumable: {}",
            path.display()
        )));
    }

    let info = data.get("info").and_then(Value::as_object);
    let session_id = info
        .and_then(|item| item.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| file_name(&dir));
    let mut cwd = info
        .and_then(|item| item.get("cwd"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if cwd.is_empty() {
        if let Some(group) = dir.parent() {
            cwd = group_cwd(group);
        }
    }

    let started = data.get("created_at").and_then(parse_timestamp);
    let updated = data
        .get("updated_at")
        .and_then(parse_timestamp)
        .or_else(|| data.get("last_active_at").and_then(parse_timestamp))
        .or_else(|| file_mtime(&updates))
        .unwrap_or_else(Utc::now);
    let started = started.unwrap_or(updated);

    let head = iter_head_records(&updates, HEAD_BYTES, HEAD_RECORDS);
    let mut first_prompt = first_bounded_prompt(&head);
    let mut last_prompt = last_bounded_prompt(&updates, &head);
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }

    let mut title = one_line(json_text(&data, "generated_title"), 200);
    if title.is_empty() || is_generic(&title) {
        let summary_text = one_line(json_text(&data, "session_summary"), 200);
        if !summary_text.is_empty() && !is_generic(&summary_text) {
            title = summary_text;
        } else {
            title = choose_title(&first_prompt, &last_prompt);
            if title.is_empty() {
                title.clone_from(&session_id);
            }
        }
    }

    let size_bytes = std::fs::metadata(&updates)
        .map(|meta| meta.len())
        .unwrap_or(0);
    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: updates,
        cwd,
        updated,
        title,
        first_prompt,
        last_prompt,
        started: Some(started),
        branch: json_text(&data, "head_branch").trim().to_string(),
        model: json_text(&data, "current_model_id").trim().to_string(),
        entrypoint: String::new(),
        version: String::new(),
        size_bytes,
        variants: VARIANTS.to_string(),
        archived: false,
        ref_id: String::new(),
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    Ok(Box::new(iter_prompt_events(&summary.path)))
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let cwd = summary.cwd.clone();
    let mut state = LoadState {
        exchanges: VecDeque::new(),
        current: None,
        tool_counts: BTreeMap::new(),
        recent_tools: VecDeque::new(),
        edited: Vec::new(),
        model: summary.model.clone(),
        first_prompt: summary.first_prompt.clone(),
        last_prompt: summary.last_prompt.clone(),
        todos: Vec::new(),
        turn_count: 0,
    };

    for record in iter_file_records(&summary.path) {
        let Some(update) = update_of(&record) else {
            continue;
        };
        if update.is_empty() {
            continue;
        }
        let kind = update.get("sessionUpdate").and_then(Value::as_str);
        match kind {
            Some("user_message_chunk") => state.push_user(&record, update),
            Some("agent_message_chunk") => state.push_assistant(&record, update),
            Some("tool_call") => state.push_tool(&record, update, &cwd),
            Some("plan") => state.todos = normalize_todos(update.get("entries")),
            _ => {}
        }
    }
    state.append_current();

    if state.first_prompt.is_empty() {
        state.first_prompt.clone_from(&state.last_prompt);
    }
    summary.model = state.model;
    summary.first_prompt = state.first_prompt;
    summary.last_prompt = state.last_prompt;

    let start = state.edited.len().saturating_sub(MAX_EDITED_FILES);
    let edited_files = state.edited[start..]
        .iter()
        .map(|(path, count)| EditedFile {
            path: path.clone(),
            count: *count,
        })
        .collect();
    let compact_summary = summary
        .path
        .parent()
        .map(compaction_summary)
        .unwrap_or_default();
    Ok(SessionDetail {
        summary,
        compact_summary,
        todos: state.todos,
        exchanges: state.exchanges.into_iter().collect(),
        edited_files,
        tool_counts: state.tool_counts,
        recent_tools: state.recent_tools.into_iter().collect(),
        turn_count: state.turn_count,
    })
}

pub(super) fn contains_tokens(summary: &SessionSummary, tokens: &[String]) -> bool {
    let mut remaining: HashSet<String> = tokens
        .iter()
        .map(|token| normalize_text(token))
        .filter(|token| !token.is_empty())
        .collect();
    if remaining.is_empty() {
        return true;
    }
    let Some(session_dir) = summary.path.parent() else {
        return false;
    };
    let mut files = vec![summary.path.clone()];
    let chat = session_dir.join("chat_history.jsonl");
    if chat.is_file() {
        files.push(chat);
    }
    files.extend(files_with_extension(&session_dir.join("compaction"), "md"));
    files.extend(files_with_extension(
        &session_dir.join("compaction_checkpoints"),
        "json",
    ));
    for path in files {
        discard_found(&path, &mut remaining);
        if remaining.is_empty() {
            return true;
        }
    }
    false
}

struct OpenExchange {
    exchange: Exchange,
    index: Option<Value>,
}

struct LoadState {
    exchanges: VecDeque<Exchange>,
    current: Option<OpenExchange>,
    tool_counts: BTreeMap<String, usize>,
    recent_tools: VecDeque<ToolCall>,
    edited: Vec<(String, usize)>,
    model: String,
    first_prompt: String,
    last_prompt: String,
    todos: Vec<TodoItem>,
    turn_count: usize,
}

impl LoadState {
    fn push_user(&mut self, record: &Map<String, Value>, update: &Map<String, Value>) {
        let meta = update.get("_meta").and_then(Value::as_object);
        if let Some(item) = meta {
            if let Some(candidate) = item.get("modelId").and_then(Value::as_str) {
                let candidate = candidate.trim();
                if !candidate.is_empty() {
                    self.model = candidate.to_string();
                }
            }
            if meta_flag(Some(item), "hideFromScrollback")
                || meta_flag(Some(item), "syntheticPrompt")
            {
                return;
            }
        }
        let text = prompt_from_update(update);
        if text.is_empty() {
            return;
        }
        let index = prompt_index(meta);
        let cleaned = block_text(&text, MAX_PROMPT_CHARS);
        let joined = if let Some(open) = self.current.as_mut() {
            if index.is_some() && index == open.index {
                let next = if open.exchange.user_text.is_empty() {
                    cleaned.clone()
                } else {
                    format!("{}\n{}", open.exchange.user_text, cleaned)
                };
                open.exchange.user_text.clone_from(&next);
                Some(next)
            } else {
                None
            }
        } else {
            None
        };
        if let Some(joined) = joined {
            self.last_prompt = joined;
            return;
        }
        self.append_current();
        self.current = Some(OpenExchange {
            exchange: Exchange {
                user_text: cleaned.clone(),
                timestamp: record.get("timestamp").and_then(parse_timestamp),
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            },
            index,
        });
        self.turn_count += 1;
        self.last_prompt = cleaned.clone();
        if self.first_prompt.is_empty() {
            self.first_prompt = cleaned;
        }
    }

    fn push_assistant(&mut self, record: &Map<String, Value>, update: &Map<String, Value>) {
        let text = text_content(update.get("content"));
        if text.trim().is_empty() {
            return;
        }
        let timestamp = record.get("timestamp").and_then(parse_timestamp);
        let open = self
            .current
            .get_or_insert_with(|| blank_exchange(timestamp));
        push_capped(
            &mut open.exchange.assistant_texts,
            block_text(&text, MAX_ASSISTANT_CHARS),
            MAX_ASSISTANT_BLOCKS,
        );
    }

    fn push_tool(&mut self, record: &Map<String, Value>, update: &Map<String, Value>, cwd: &str) {
        let Some(title) = update.get("title").and_then(Value::as_str) else {
            return;
        };
        if title.trim().is_empty() {
            return;
        }
        let name = tool_name(title);
        if name.is_empty() {
            return;
        }
        let arguments = update.get("rawInput").and_then(Value::as_object);
        let call = ToolCall {
            name: name.clone(),
            detail: tool_detail_text(&name, arguments),
            timestamp: record.get("timestamp").and_then(parse_timestamp),
        };
        let timestamp = call.timestamp;
        let open = self
            .current
            .get_or_insert_with(|| blank_exchange(timestamp));
        push_capped(
            &mut open.exchange.tools,
            call.clone(),
            MAX_TOOLS_PER_EXCHANGE,
        );
        push_capped_deque(&mut self.recent_tools, call, MAX_RECENT_TOOLS);
        *self.tool_counts.entry(name.clone()).or_default() += 1;
        if name == "todo_write" {
            self.todos = normalize_todos(arguments.and_then(|args| args.get("todos")));
        }
        if is_edit_tool(&name) {
            let path = edited_path(arguments, cwd);
            if !path.is_empty() {
                bump_edit(&mut self.edited, path);
            }
        }
    }

    fn append_current(&mut self) {
        let Some(open) = self.current.take() else {
            return;
        };
        let exchange = open.exchange;
        if exchange.user_text.is_empty()
            && exchange.assistant_texts.is_empty()
            && exchange.tools.is_empty()
        {
            return;
        }
        if self.exchanges.len() == MAX_EXCHANGES {
            self.exchanges.pop_front();
        }
        self.exchanges.push_back(exchange);
    }
}

fn blank_exchange(timestamp: Option<DateTime<Utc>>) -> OpenExchange {
    OpenExchange {
        exchange: Exchange {
            user_text: String::new(),
            timestamp,
            assistant_texts: Vec::new(),
            tools: Vec::new(),
        },
        index: None,
    }
}

fn bump_edit(edited: &mut Vec<(String, usize)>, path: String) {
    if let Some((_, count)) = edited.iter_mut().find(|(item, _)| item == &path) {
        *count += 1;
        return;
    }
    edited.push((path, 1));
}

fn push_capped<T>(items: &mut Vec<T>, value: T, max: usize) {
    if items.len() >= max {
        let overflow = items.len() + 1 - max;
        items.drain(0..overflow);
    }
    items.push(value);
}

fn push_capped_deque<T>(items: &mut VecDeque<T>, value: T, max: usize) {
    if items.len() >= max {
        items.pop_front();
    }
    items.push_back(value);
}

fn first_bounded_prompt(records: &[Map<String, Value>]) -> String {
    prompts_in(records)
        .into_iter()
        .next()
        .map(|prompt| block_text(&prompt.text, MAX_PROMPT_CHARS))
        .unwrap_or_default()
}

fn last_bounded_prompt(path: &Path, head: &[Map<String, Value>]) -> String {
    let tail = prompts_in(&read_jsonl_tail(path));
    if let Some(prompt) = tail.last() {
        if !prompt.text.is_empty() {
            return block_text(&prompt.text, MAX_PROMPT_CHARS);
        }
    }
    prompts_in(head)
        .into_iter()
        .rev()
        .find(|prompt| !prompt.text.is_empty())
        .map(|prompt| block_text(&prompt.text, MAX_PROMPT_CHARS))
        .unwrap_or_default()
}

fn json_text<'a>(data: &'a Map<String, Value>, key: &str) -> &'a str {
    data.get(key).and_then(Value::as_str).unwrap_or("")
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn files_with_extension(dir: &Path, ext: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue;
        }
        if path.extension().and_then(|item| item.to_str()) != Some(ext) {
            continue;
        }
        paths.push(path);
    }
    paths.sort();
    paths
}

fn discard_found(path: &Path, remaining: &mut HashSet<String>) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let mut overlap = Vec::new();
    let mut chunk = vec![0u8; CONTAINS_CHUNK];
    while !remaining.is_empty() {
        let read = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(size) => size,
            Err(_) => return,
        };
        let mut combined = Vec::with_capacity(overlap.len() + read);
        combined.extend_from_slice(&overlap);
        combined.extend_from_slice(&chunk[..read]);
        let text = normalize_text(&String::from_utf8_lossy(&combined));
        remaining.retain(|token| !text.contains(token.as_str()));
        let keep = combined.len().min(CONTAINS_OVERLAP);
        overlap.clear();
        overlap.extend_from_slice(&combined[combined.len() - keep..]);
    }
}
