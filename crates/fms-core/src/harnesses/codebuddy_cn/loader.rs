//! Bounded summaries from the session index, and one queue pass for the digest.
//!
//! `load` keeps the first 50 human prompts (4,000 chars each). `iter_prompts`
//! walks every human prompt. Deep search matches inside a single queue item.

use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::db::{self, IndexSession};
use super::parser::{self, QueueItem};
use super::store;
use super::{ENTRYPOINT, NAME, VARIANTS};
use crate::error::{FmsError, FmsResult};
use crate::harnesses::common::is_generic;
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, TodoItem, ToolCall, UserPrompt,
};
use crate::util::{block_text, normalize_text, one_line};

const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_EXCHANGES: usize = 50;
const MAX_TODOS: usize = 400;
const MAX_EDITED_FILES: usize = 30;
const MAX_RECENT_TOOLS: usize = 20;

pub(super) fn session_paths() -> Vec<PathBuf> {
    let db_file = store::sessions_db();
    if !db_file.is_file() {
        return Vec::new();
    }
    let mut entries = db::sessions(&db_file);
    if entries.is_empty() {
        return Vec::new();
    }
    let fallback = file_mtime(&db_file);
    entries.sort_by_key(|entry| std::cmp::Reverse(stamp(entry, fallback)));
    entries
        .into_iter()
        .map(|entry| store::virtual_path(&entry.session_id))
        .collect()
}

pub(super) fn summarize(path: &Path) -> FmsResult<SessionSummary> {
    let session_id = store::session_id_for(path);
    let db_file = store::sessions_db();
    let index = db::sessions(&db_file);
    let entry = index
        .iter()
        .rev()
        .find(|entry| entry.session_id == session_id)
        .ok_or_else(|| FmsError::User(format!("unknown CodeBuddy CN session: {session_id}")))?;
    let files = store::queue_files();
    let items = queue_items(&files, &session_id);
    let prompts: Vec<&str> = items
        .iter()
        .filter(|item| item.is_user && !item.prompt.is_empty())
        .map(|item| item.prompt.as_str())
        .collect();
    let first_prompt = prompts
        .first()
        .map(|text| one_line(text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    let last_prompt = prompts
        .last()
        .map(|text| one_line(text, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    let model = items
        .iter()
        .find_map(|item| {
            if item.model_id.is_empty() {
                None
            } else {
                Some(item.model_id.clone())
            }
        })
        .unwrap_or_default();
    let title = choose_stored_title(entry, &first_prompt, &last_prompt, &session_id);
    let updated = resolve_updated(entry, &items, &db_file);
    let started = entry.created.or(Some(updated));
    let size_bytes = queue_size(&files);
    let archived = store::archived_ids().contains(&session_id);
    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: path.to_path_buf(),
        cwd: entry.cwd.clone(),
        updated,
        title,
        first_prompt,
        last_prompt,
        started,
        branch: String::new(),
        model,
        entrypoint: ENTRYPOINT.to_string(),
        version: String::new(),
        size_bytes,
        variants: VARIANTS.to_string(),
        archived,
        ref_id: String::new(),
    })
}

pub(super) fn load(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let items = queue_items(&store::queue_files(), &summary.session_id);
    let mut exchanges = Vec::new();
    let mut turn_count = 0usize;
    let mut compact_summary = String::new();
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();

    for item in &items {
        if let Some(text) = &item.compaction {
            let cleaned = block_text(text, MAX_SUMMARY_CHARS);
            if !cleaned.is_empty() {
                compact_summary = cleaned;
            }
        }
        for tool in &item.tools {
            *tool_counts.entry(tool.name.clone()).or_insert(0) += 1;
            if recent_tools.len() == MAX_RECENT_TOOLS {
                recent_tools.pop_front();
            }
            recent_tools.push_back(ToolCall {
                name: tool.name.clone(),
                detail: tool.detail.clone(),
                timestamp: item.timestamp,
            });
        }
        if !item.is_user || exchanges.len() >= MAX_EXCHANGES {
            continue;
        }
        turn_count += 1;
        exchanges.push(Exchange {
            user_text: cap_chars(&item.prompt, MAX_PROMPT_CHARS),
            timestamp: item.timestamp,
            assistant_texts: Vec::new(),
            tools: Vec::new(),
        });
    }

    Ok(SessionDetail {
        summary: summary.clone(),
        compact_summary,
        todos: todos_for(&summary.session_id),
        exchanges,
        edited_files: edited_files_for(&summary.session_id),
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let prompts = queue_items(&store::queue_files(), &summary.session_id)
        .into_iter()
        .filter(|item| item.is_user && !item.prompt.is_empty())
        .map(|item| UserPrompt {
            text: item.prompt,
            timestamp: item.timestamp,
        })
        .collect::<Vec<_>>();
    Ok(Box::new(prompts.into_iter()))
}

/// Every token must occur in one queue item. Haystacks are the cleaned prompt,
/// the raw preview, and the item JSON, so a model id still matches.
pub(super) fn contains(summary: &SessionSummary, tokens: &[String]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let needles: Vec<String> = tokens.iter().map(|token| normalize_text(token)).collect();
    for item in queue_items(&store::queue_files(), &summary.session_id) {
        if item_matches(&item, &needles) {
            return true;
        }
    }
    false
}

fn item_matches(item: &QueueItem, needles: &[String]) -> bool {
    let mut haystacks = Vec::new();
    if !item.prompt.is_empty() {
        haystacks.push(normalize_text(&item.prompt));
    }
    if !item.preview.trim().is_empty() {
        haystacks.push(normalize_text(&item.preview));
    }
    haystacks.push(normalize_text(&parser::json_blob(&item.raw)));
    needles.iter().all(|needle| {
        haystacks
            .iter()
            .any(|haystack| haystack.contains(needle.as_str()))
    })
}

fn queue_items(files: &[PathBuf], session_id: &str) -> Vec<QueueItem> {
    let mut items = Vec::new();
    for path in files {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        items.extend(parser::items_in_queue(&bytes, session_id));
    }
    items.sort_by(|left, right| {
        left.order
            .cmp(&right.order)
            .then_with(|| left.created_key.cmp(&right.created_key))
    });
    items
}

fn todos_for(session_id: &str) -> Vec<TodoItem> {
    let path = store::todos_path(session_id);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let mut todos = parser::parse_todos(&bytes);
    todos.truncate(MAX_TODOS);
    todos
}

fn edited_files_for(session_id: &str) -> Vec<EditedFile> {
    let root = store::file_changes_dir(session_id);
    if !root.is_dir() {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for entry in entries.flatten() {
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    let mut edited = parser::edited_files_from_names(&names);
    edited.truncate(MAX_EDITED_FILES);
    edited
}

fn choose_stored_title(
    entry: &IndexSession,
    first_prompt: &str,
    last_prompt: &str,
    session_id: &str,
) -> String {
    if !entry.title.is_empty() && !is_generic(&entry.title) {
        return entry.title.clone();
    }
    let chosen = parser::choose_title(first_prompt, last_prompt);
    if chosen.is_empty() {
        session_id.to_string()
    } else {
        chosen
    }
}

fn resolve_updated(entry: &IndexSession, items: &[QueueItem], db_file: &Path) -> DateTime<Utc> {
    if let Some(updated) = entry.updated.or(entry.created) {
        return updated;
    }
    for item in items.iter().rev() {
        if let Some(timestamp) = item.timestamp {
            return timestamp;
        }
    }
    file_mtime(db_file).unwrap_or_else(Utc::now)
}

fn stamp(entry: &IndexSession, fallback: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    entry.updated.or(entry.created).or(fallback)
}

fn queue_size(files: &[PathBuf]) -> u64 {
    let mut size = 0u64;
    for path in files {
        if let Ok(meta) = std::fs::metadata(path) {
            size = size.saturating_add(meta.len());
        }
    }
    size
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let dur = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(dur.as_secs() as i64, dur.subsec_nanos())
}

fn cap_chars(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    text.chars().take(limit).collect()
}
