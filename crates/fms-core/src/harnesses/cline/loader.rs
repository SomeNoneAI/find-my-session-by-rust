//! Bounded summary, digest, and prompt iteration for one Cline session.
//!
//! `summarize` reads a 1 MB / 400-message head and a tail that grows from 1 MB
//! to 16 MB until a human prompt is found. `load` and `iter_prompts` stream
//! the messages array once. Deep search reads both the transcript and the
//! compaction snapshot.

use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::parser::{
    array_offset, assistant_text, choose_title, clean_prompt, compaction_summary, edited_path,
    head_updated_at, is_generic_prompt, load_meta, message_time, prompt_text, session_todos,
    tail_messages, tool_detail, tool_uses, MessageIter, HEAD_BYTES, HEAD_RECORDS,
    MAX_ASSISTANT_CHARS, MAX_ASSISTANT_PER_EXCHANGE, MAX_EDITED_FILES, MAX_EXCHANGES,
    MAX_PROMPT_CHARS, MAX_RECENT_TOOLS, MAX_TITLE_CHARS, MAX_TOOLS_PER_EXCHANGE, TAIL_BYTES,
    TAIL_BYTES_EXTENDED, TAIL_BYTES_MAX,
};
use super::store::{self, session_id_for};
use super::{NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{block_text, normalize_text, one_line};

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    let (messages, offset) = prepare(path)?;
    let meta = load_meta(&store::meta_path(&messages));

    let mut first_prompt = String::new();
    let mut first_time = None;
    if let Some(iter) = MessageIter::open(&messages, offset, Some(HEAD_BYTES), Some(HEAD_RECORDS)) {
        for message in iter {
            if first_time.is_none() {
                first_time = message_time(&message);
            }
            let text = prompt_text(&message);
            if !text.is_empty() {
                first_prompt = block_text(&text, MAX_PROMPT_CHARS);
                break;
            }
        }
    }

    let mut last_prompt = String::new();
    let mut last_time = None;
    let tail = tail_messages(&messages, TAIL_BYTES);
    for message in tail.iter().rev() {
        if last_time.is_none() {
            last_time = message_time(message);
        }
        let text = prompt_text(message);
        if !text.is_empty() {
            last_prompt = block_text(&text, MAX_PROMPT_CHARS);
            break;
        }
    }
    for window in [TAIL_BYTES_EXTENDED, TAIL_BYTES_MAX] {
        if !last_prompt.is_empty() {
            break;
        }
        for message in tail_messages(&messages, window).iter().rev() {
            let text = prompt_text(message);
            if !text.is_empty() {
                last_prompt = block_text(&text, MAX_PROMPT_CHARS);
                break;
            }
        }
    }

    if first_prompt.is_empty() {
        first_prompt = block_text(&clean_prompt(&meta.prompt), MAX_PROMPT_CHARS);
    }
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }

    let session_id = session_id_for(&messages);
    let ref_id = store::ref_id(&session_id);
    let mut title = one_line(&meta.title, MAX_TITLE_CHARS);
    if title.is_empty() || is_generic_prompt(&title) {
        let chosen = choose_title(&first_prompt, &last_prompt);
        if !chosen.is_empty() {
            title = chosen;
        }
    }
    if title.is_empty() {
        title.clone_from(&session_id);
    }

    let started = meta.started_at.or(first_time);
    let updated = meta
        .ended_at
        .or_else(|| head_updated_at(&messages))
        .or(last_time)
        .or_else(|| file_mtime(&messages))
        .unwrap_or_else(Utc::now);
    let started = started.unwrap_or(updated);
    let size_bytes = std::fs::metadata(&messages)
        .map(|meta| meta.len())
        .unwrap_or(0);

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: messages,
        cwd: meta.cwd,
        updated,
        title,
        first_prompt,
        last_prompt,
        started: Some(started),
        branch: meta.branch,
        model: meta.model,
        entrypoint: meta.source,
        version: meta.version,
        size_bytes,
        variants: VARIANTS.to_string(),
        archived: false,
        ref_id,
    })
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let (messages, offset) = prepare(&summary.path)?;
    let mut summary = summary.clone();
    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited: Vec<(String, usize)> = Vec::new();
    let cwd = summary.cwd.clone();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut turn_count = 0usize;

    let iter = MessageIter::open(&messages, offset, None, None);
    if let Some(iter) = iter {
        for message in iter {
            let timestamp = message_time(&message);
            let role = message.get("role").and_then(|value| value.as_str());
            if role == Some("user") {
                let text = prompt_text(&message);
                if text.is_empty() {
                    continue;
                }
                push_exchange(&mut exchanges, current.take());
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
                continue;
            }
            if role != Some("assistant") {
                continue;
            }
            let text = assistant_text(&message);
            if !text.is_empty() {
                let exchange = current.get_or_insert_with(|| Exchange {
                    user_text: String::new(),
                    timestamp,
                    assistant_texts: Vec::new(),
                    tools: Vec::new(),
                });
                exchange
                    .assistant_texts
                    .push(block_text(&text, MAX_ASSISTANT_CHARS));
                trim_front(&mut exchange.assistant_texts, MAX_ASSISTANT_PER_EXCHANGE);
            }
            for (name, input) in tool_uses(&message) {
                let call = ToolCall {
                    name: name.clone(),
                    detail: tool_detail(&name, &input),
                    timestamp,
                };
                let exchange = current.get_or_insert_with(|| Exchange {
                    user_text: String::new(),
                    timestamp,
                    assistant_texts: Vec::new(),
                    tools: Vec::new(),
                });
                exchange.tools.push(call.clone());
                trim_front(&mut exchange.tools, MAX_TOOLS_PER_EXCHANGE);
                *tool_counts.entry(name.clone()).or_insert(0) += 1;
                push_capped(&mut recent_tools, call, MAX_RECENT_TOOLS);
                let edited_file = edited_path(&name, &input, &cwd);
                if !edited_file.is_empty() {
                    remember_edit(&mut edited, edited_file);
                }
            }
        }
    }
    push_exchange(&mut exchanges, current.take());

    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    summary.first_prompt = first_prompt;
    summary.last_prompt = last_prompt;
    if summary.title.is_empty() {
        let chosen = choose_title(&summary.first_prompt, &summary.last_prompt);
        if !chosen.is_empty() {
            summary.title = chosen;
        }
    }

    let start = edited.len().saturating_sub(MAX_EDITED_FILES);
    let edited_files = edited[start..]
        .iter()
        .map(|(path, count)| EditedFile {
            path: path.clone(),
            count: *count,
        })
        .collect();

    Ok(SessionDetail {
        summary,
        compact_summary: compaction_summary(&store::compaction_path(&messages)),
        todos: session_todos(),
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
    let (messages, offset) = prepare(&summary.path)?;
    let Some(iter) = MessageIter::open(&messages, offset, None, None) else {
        return Ok(Box::new(std::iter::empty()));
    };
    Ok(Box::new(iter.filter_map(|message| {
        let text = prompt_text(&message);
        if text.is_empty() {
            None
        } else {
            Some(UserPrompt {
                text,
                timestamp: message_time(&message),
            })
        }
    })))
}

/// Every token must occur in the transcript or the compaction snapshot.
pub(super) fn contains_tokens(summary: &SessionSummary, tokens: &[String]) -> bool {
    let mut remaining: HashSet<String> = tokens
        .iter()
        .map(|token| normalize_text(token))
        .filter(|token| !token.is_empty())
        .collect();
    if remaining.is_empty() {
        return true;
    }
    let mut files = vec![summary.path.clone()];
    let compaction = store::compaction_path(&summary.path);
    if compaction.is_file() {
        files.push(compaction);
    }
    for path in files {
        consume_tokens(&path, &mut remaining);
        if remaining.is_empty() {
            return true;
        }
    }
    remaining.is_empty()
}

fn prepare(path: &Path) -> FmsResult<(std::path::PathBuf, u64)> {
    let messages = store::messages_path(path);
    let offset = validate_messages(&messages)?;
    Ok((messages, offset))
}

fn validate_messages(messages: &Path) -> FmsResult<u64> {
    if !messages.is_file() {
        return Err(invalid_transcript(messages));
    }
    let session_id = session_id_for(messages);
    let parent_name = messages
        .parent()
        .and_then(|parent| parent.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if parent_name != session_id {
        return Err(FmsError::User(format!(
            "Cline subagent transcript is not a resumable session: {}",
            messages.display()
        )));
    }
    array_offset(messages).ok_or_else(|| invalid_transcript(messages))
}

fn invalid_transcript(path: &Path) -> FmsError {
    FmsError::User(format!("cannot read Cline transcript: {}", path.display()))
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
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

fn trim_front<T>(items: &mut Vec<T>, max: usize) {
    let extra = items.len().saturating_sub(max);
    if extra > 0 {
        items.drain(..extra);
    }
}

fn push_capped<T>(items: &mut VecDeque<T>, item: T, max: usize) {
    if items.len() == max {
        items.pop_front();
    }
    items.push_back(item);
}

fn remember_edit(edited: &mut Vec<(String, usize)>, path: String) {
    if let Some((_, count)) = edited.iter_mut().find(|(existing, _)| existing == &path) {
        *count += 1;
        return;
    }
    edited.push((path, 1));
}

fn consume_tokens(path: &Path, remaining: &mut HashSet<String>) {
    let Ok(mut file) = File::open(path) else {
        return;
    };
    let mut overlap = Vec::new();
    let mut chunk = vec![0u8; 4 * 1024 * 1024];
    while !remaining.is_empty() {
        let Ok(n) = file.read(&mut chunk) else {
            return;
        };
        if n == 0 {
            break;
        }
        let mut combined = Vec::with_capacity(overlap.len() + n);
        combined.extend_from_slice(&overlap);
        combined.extend_from_slice(&chunk[..n]);
        let text = normalize_text(&String::from_utf8_lossy(&combined));
        remaining.retain(|token| !text.contains(token.as_str()));
        let keep = combined.len().min(512);
        overlap.clear();
        overlap.extend_from_slice(&combined[combined.len() - keep..]);
    }
}
