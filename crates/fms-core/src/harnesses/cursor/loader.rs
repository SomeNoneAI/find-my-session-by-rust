//! Bounded summary plus a single streaming pass for one Cursor transcript.
//!
//! `summarize` reads the whole file when it is at most 2 MiB, and only the head
//! and tail after that. `load` and `iter_prompts` stream every record once.
//! JSON transcripts are one document, so a file over the cap contributes no
//! summary body; `load` still parses that document.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::db;
use super::parser::{
    choose_title, event_from_record, extract_timestamp, extract_user_query, is_edit_tool,
    is_generic_title, is_json_transcript, is_todo_tool, iter_events, normalize_todos,
    read_json_events, strip_think, tool_detail, Event, Role, FILE_KEYS,
};
use super::store::{cwd_for, project_dir_of, session_id_for};
use super::{NAME, VARIANTS};
use crate::error::FmsResult;
use crate::harnesses::common::file_path;
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, TodoItem, ToolCall, UserPrompt,
};
use crate::util::{block_text, iter_file_records, iter_head_records, iter_tail_records, one_line};

pub(super) const SUMMARY_FULL_READ_MAX: u64 = 2_000_000;
pub(super) const SUMMARY_HEAD_RECORDS: usize = 400;
pub(super) const SUMMARY_TAIL_BYTES: u64 = 1_500_000;
const SUMMARY_HEAD_BYTES: usize = 2_000_000;
const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
const MAX_EXCHANGES: usize = 50;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;

struct PromptScan {
    first: String,
    last: String,
    started: Option<DateTime<Utc>>,
}

impl PromptScan {
    fn absorb(&mut self, event: &Event) {
        let Event::Message {
            role: Role::User,
            text,
            ..
        } = event
        else {
            return;
        };
        if self.started.is_none() {
            self.started = extract_timestamp(text);
        }
        let query = extract_user_query(text);
        if query.is_empty() {
            return;
        }
        let bounded = block_text(&query, MAX_PROMPT_CHARS);
        if self.first.is_empty() {
            self.first.clone_from(&bounded);
        }
        self.last = bounded;
    }
}

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    let session_id = session_id_for(path);
    let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
    let mut scan = PromptScan {
        first: String::new(),
        last: String::new(),
        started: None,
    };
    for_each_summary_event(path, size, |event| scan.absorb(event));
    if scan.first.is_empty() {
        scan.first.clone_from(&scan.last);
    }
    if scan.last.is_empty() {
        scan.last.clone_from(&scan.first);
    }

    let row = db::lookup(&session_id);
    let stored_title = row
        .as_ref()
        .map(|row| row.title.clone())
        .unwrap_or_default();
    let branch = row
        .as_ref()
        .map(|row| row.branch.clone())
        .unwrap_or_default();
    let archived = row.as_ref().is_some_and(|row| row.archived);
    let updated = row
        .and_then(|row| row.updated)
        .or_else(|| file_mtime(path))
        .unwrap_or_else(Utc::now);
    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id: session_id.clone(),
        path: path.to_path_buf(),
        cwd: cwd_for(&project_dir_of(path)),
        updated,
        title: title_for(&session_id, &stored_title, &scan.first, &scan.last),
        first_prompt: scan.first,
        last_prompt: scan.last,
        started: Some(scan.started.unwrap_or(updated)),
        branch,
        model: String::new(),
        entrypoint: String::new(),
        version: String::new(),
        size_bytes: size,
        variants: VARIANTS.to_string(),
        archived,
        ref_id: String::new(),
    })
}

fn for_each_summary_event(path: &Path, size: u64, mut absorb: impl FnMut(&Event)) {
    if is_json_transcript(path) {
        if size <= SUMMARY_FULL_READ_MAX {
            for event in read_json_events(path) {
                absorb(&event);
            }
        }
        return;
    }
    if size <= SUMMARY_FULL_READ_MAX {
        for record in iter_file_records(path) {
            if let Some(event) = event_from_record(&record) {
                absorb(&event);
            }
        }
        return;
    }
    let head = iter_head_records(path, SUMMARY_HEAD_BYTES, SUMMARY_HEAD_RECORDS);
    let tail = iter_tail_records(path, SUMMARY_TAIL_BYTES);
    let mut seen = HashSet::new();
    absorb_records(&head, &mut seen, &mut absorb);
    absorb_records(&tail, &mut seen, &mut absorb);
}

fn absorb_records(
    records: &[Map<String, Value>],
    seen: &mut HashSet<String>,
    absorb: &mut impl FnMut(&Event),
) {
    for record in records {
        let key = serde_json::to_string(record).unwrap_or_default();
        if !seen.insert(key) {
            continue;
        }
        if let Some(event) = event_from_record(record) {
            absorb(&event);
        }
    }
}

fn title_for(session_id: &str, stored_title: &str, first: &str, last: &str) -> String {
    let stored = stored_title.trim();
    if !stored.is_empty() && !is_generic_title(stored) {
        return one_line(stored, 120);
    }
    let mut title = choose_title(first, last);
    if title.is_empty() && !stored.is_empty() {
        title = one_line(stored, 120);
    }
    if title.is_empty() {
        title = session_id.to_string();
    }
    title
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let mut digest = Digest::new(&summary);
    for event in iter_events(&summary.path) {
        digest.on_event(event);
    }
    digest.push_current();
    summary.first_prompt.clone_from(&digest.first_prompt);
    summary.last_prompt.clone_from(&digest.last_prompt);
    if summary.title.is_empty() {
        summary.title = choose_title(&summary.first_prompt, &summary.last_prompt);
    }
    Ok(digest.into_detail(summary))
}

struct Digest {
    exchanges: VecDeque<Exchange>,
    current: Option<Exchange>,
    tool_counts: BTreeMap<String, usize>,
    recent_tools: VecDeque<ToolCall>,
    edited_order: Vec<String>,
    edited_counts: HashMap<String, usize>,
    cwd: String,
    compact_summary: String,
    todos: Vec<TodoItem>,
    turn_count: usize,
    first_prompt: String,
    last_prompt: String,
}

impl Digest {
    fn new(summary: &SessionSummary) -> Self {
        Self {
            exchanges: VecDeque::new(),
            current: None,
            tool_counts: BTreeMap::new(),
            recent_tools: VecDeque::new(),
            edited_order: Vec::new(),
            edited_counts: HashMap::new(),
            cwd: summary.cwd.clone(),
            compact_summary: String::new(),
            todos: Vec::new(),
            turn_count: 0,
            first_prompt: summary.first_prompt.clone(),
            last_prompt: summary.last_prompt.clone(),
        }
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Metadata { overview } => {
                if !overview.trim().is_empty() {
                    self.compact_summary = block_text(&overview, MAX_SUMMARY_CHARS);
                }
            }
            Event::TurnEnded { status, error } => self.on_turn_ended(&status, &error),
            Event::Message {
                role: Role::User,
                text,
                ..
            } => self.on_user(&text),
            Event::Message {
                role: Role::Assistant,
                text,
                tools,
            } => self.on_assistant(&text, &tools),
        }
    }

    fn on_turn_ended(&mut self, status: &str, error: &str) {
        if status.to_lowercase() != "error" || error.is_empty() {
            return;
        }
        let text = block_text(&format!("Turn ended: error: {error}"), MAX_ASSISTANT_CHARS);
        self.current
            .get_or_insert_with(empty_exchange)
            .assistant_texts
            .push(text);
    }

    fn on_user(&mut self, raw: &str) {
        let query = extract_user_query(raw);
        if query.is_empty() {
            return;
        }
        self.push_current();
        let cleaned = block_text(&query, MAX_PROMPT_CHARS);
        self.current = Some(Exchange {
            user_text: cleaned.clone(),
            timestamp: extract_timestamp(raw),
            assistant_texts: Vec::new(),
            tools: Vec::new(),
        });
        self.turn_count += 1;
        self.last_prompt.clone_from(&cleaned);
        if self.first_prompt.is_empty() {
            self.first_prompt = cleaned;
        }
    }

    fn on_assistant(&mut self, text: &str, tools: &[(String, Value)]) {
        let stripped = strip_think(text);
        let cleaned = stripped.trim();
        if !cleaned.is_empty() {
            let exchange = self.current.get_or_insert_with(empty_exchange);
            exchange
                .assistant_texts
                .push(block_text(cleaned, MAX_ASSISTANT_CHARS));
            if exchange.assistant_texts.len() > MAX_ASSISTANT_BLOCKS {
                let extra = exchange.assistant_texts.len() - MAX_ASSISTANT_BLOCKS;
                exchange.assistant_texts.drain(0..extra);
            }
        }
        for (name, input) in tools {
            self.push_tool(name, input);
        }
    }

    fn push_tool(&mut self, name: &str, input: &Value) {
        let timestamp = self
            .current
            .as_ref()
            .and_then(|exchange| exchange.timestamp);
        let call = ToolCall {
            name: name.to_string(),
            detail: tool_detail(name, input),
            timestamp,
        };
        {
            let exchange = self.current.get_or_insert_with(empty_exchange);
            exchange.tools.push(call.clone());
            if exchange.tools.len() > MAX_TOOLS_PER_EXCHANGE {
                let extra = exchange.tools.len() - MAX_TOOLS_PER_EXCHANGE;
                exchange.tools.drain(0..extra);
            }
        }
        *self.tool_counts.entry(name.to_string()).or_insert(0) += 1;
        if self.recent_tools.len() == MAX_RECENT_TOOLS {
            self.recent_tools.pop_front();
        }
        self.recent_tools.push_back(call);
        if is_todo_tool(name) {
            if let Some(map) = input.as_object() {
                let raw = map.get("todos").cloned().unwrap_or(Value::Null);
                let candidate = normalize_todos(&raw);
                if !candidate.is_empty() {
                    self.todos = candidate;
                }
            }
        }
        if is_edit_tool(name) {
            let edited = file_path(input.as_object(), &self.cwd, FILE_KEYS);
            if !edited.is_empty() {
                self.bump_edit(&edited);
            }
        }
    }

    fn bump_edit(&mut self, path: &str) {
        if let Some(count) = self.edited_counts.get_mut(path) {
            *count += 1;
            return;
        }
        self.edited_counts.insert(path.to_string(), 1);
        self.edited_order.push(path.to_string());
    }

    fn push_current(&mut self) {
        let Some(exchange) = self.current.take() else {
            return;
        };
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

    fn edited_files(&self) -> Vec<EditedFile> {
        let start = self.edited_order.len().saturating_sub(MAX_EDITED_FILES);
        self.edited_order[start..]
            .iter()
            .map(|path| EditedFile {
                path: path.clone(),
                count: self.edited_counts[path],
            })
            .collect()
    }

    fn into_detail(self, summary: SessionSummary) -> SessionDetail {
        let edited_files = self.edited_files();
        SessionDetail {
            summary,
            compact_summary: self.compact_summary,
            todos: self.todos,
            exchanges: self.exchanges.into_iter().collect(),
            edited_files,
            tool_counts: self.tool_counts,
            recent_tools: self.recent_tools.into_iter().collect(),
            turn_count: self.turn_count,
        }
    }
}

fn empty_exchange() -> Exchange {
    Exchange {
        user_text: String::new(),
        timestamp: None,
        assistant_texts: Vec::new(),
        tools: Vec::new(),
    }
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    Ok(Box::new(PromptIter {
        events: iter_events(&summary.path),
        seen: HashSet::new(),
    }))
}

struct PromptIter {
    events: Box<dyn Iterator<Item = Event>>,
    seen: HashSet<PromptKey>,
}

#[derive(Hash, PartialEq, Eq)]
struct PromptKey {
    secs: Option<i64>,
    nanos: Option<u32>,
    text: String,
}

impl Iterator for PromptIter {
    type Item = UserPrompt;

    fn next(&mut self) -> Option<Self::Item> {
        for event in self.events.by_ref() {
            let Event::Message {
                role: Role::User,
                text: raw,
                ..
            } = event
            else {
                continue;
            };
            let text = extract_user_query(&raw);
            if text.is_empty() {
                continue;
            }
            let timestamp = extract_timestamp(&raw);
            let key = PromptKey {
                secs: timestamp.map(|stamp| stamp.timestamp()),
                nanos: timestamp.map(|stamp| stamp.timestamp_subsec_nanos()),
                text: text.clone(),
            };
            if !self.seen.insert(key) {
                continue;
            }
            return Some(UserPrompt { text, timestamp });
        }
        None
    }
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}
