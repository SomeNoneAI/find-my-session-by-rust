//! Bounded summary, one streaming digest pass, and streaming prompt iteration.
//!
//! `summarize` reads state plus a head/tail slice. `load` prefers the main
//! wire and falls back to the event journal. `iter_prompts` prefers the
//! journal when it contains a human prompt, and does not merge the two files.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use super::parser::{
    accept_prompt, assistant_turn, capped_prompt, edited_file, envelope_of, event_compact_summary,
    event_prompt_hit, extract_text, is_main_agent, meaningful_prompt, non_empty_model,
    origin_is_user, prompt_entrypoint_from_payload, prompt_entrypoint_from_record, todo_update,
    tool_detail_text, tool_use_from_event, wire_compact_summary, wire_prompt_hit, HEAD_BYTES,
    HEAD_RECORDS, TAIL_BYTES,
};
use super::store::{
    self, event_path, file_mtime, index_cwd, is_archived, session_dir_for, wire_path,
};
use super::{NAME, VARIANTS};
use crate::error::FmsResult;
use crate::harnesses::common::{choose_title, is_generic};
use crate::models::{
    EditedFile, Exchange, SessionDetail, SessionSummary, TodoItem, ToolCall, UserPrompt,
};
use crate::util::{iter_file_records, iter_head_records, iter_tail_records, parse_timestamp};

const MAX_EXCHANGES: usize = 50;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;

struct EventHead {
    prompt: String,
    cwd: String,
    started: Option<DateTime<Utc>>,
    entrypoint: String,
}

struct WireHead {
    prompt: String,
    model: String,
    started: Option<DateTime<Utc>>,
    entrypoint: String,
}

fn state_text(state: &Map<String, Value>, key: &str) -> String {
    state
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn first_state_text(state: &Map<String, Value>, keys: &[&str]) -> String {
    for key in keys {
        if let Some(Value::String(text)) = state.get(*key) {
            if !text.is_empty() {
                return text.clone();
            }
        }
    }
    String::new()
}

fn scan_event_head(path: &Path) -> EventHead {
    let mut found = EventHead {
        prompt: String::new(),
        cwd: String::new(),
        started: None,
        entrypoint: String::new(),
    };
    if !path.is_file() {
        return found;
    }
    for record in iter_head_records(path, HEAD_BYTES, HEAD_RECORDS) {
        let Some(envelope) = envelope_of(&record) else {
            continue;
        };
        let Some(payload) = envelope.get("payload").and_then(Value::as_object) else {
            continue;
        };
        if !is_main_agent(payload) {
            continue;
        }
        if found.started.is_none() {
            found.started = payload.get("time").and_then(parse_timestamp);
        }
        let kind = envelope.get("type").and_then(Value::as_str);
        if kind == Some("event.session.created") {
            if let Some(cwd) = payload
                .get("session")
                .and_then(Value::as_object)
                .and_then(|session| session.get("metadata"))
                .and_then(Value::as_object)
                .and_then(|metadata| metadata.get("cwd"))
                .and_then(Value::as_str)
                .filter(|cwd| !cwd.is_empty())
            {
                found.cwd = cwd.to_string();
            }
            continue;
        }
        if kind != Some("prompt.submitted") {
            continue;
        }
        let text = extract_text(payload.get("content"));
        if meaningful_prompt(&text) {
            found.prompt = capped_prompt(&text);
            found.entrypoint = prompt_entrypoint_from_payload(payload).to_string();
            break;
        }
    }
    found
}

fn scan_wire_head(path: &Path) -> WireHead {
    let mut found = WireHead {
        prompt: String::new(),
        model: String::new(),
        started: None,
        entrypoint: String::new(),
    };
    if !path.is_file() {
        return found;
    }
    for record in iter_head_records(path, HEAD_BYTES, HEAD_RECORDS) {
        if found.started.is_none() {
            found.started = record.get("time").and_then(parse_timestamp);
        }
        let kind = record.get("type").and_then(Value::as_str);
        if kind == Some("llm.request") && found.model.is_empty() {
            if let Some(Value::String(model)) = record.get("model") {
                found.model.clone_from(model);
            }
        } else if kind == Some("profile.bind") && found.model.is_empty() {
            if let Some(alias) = non_empty_model(record.get("modelAlias")) {
                found.model = alias;
            }
        }
        if kind != Some("turn.prompt") {
            continue;
        }
        if !origin_is_user(record.get("origin")) {
            continue;
        }
        let text = extract_text(record.get("input"));
        if meaningful_prompt(&text) {
            found.prompt = capped_prompt(&text);
            found.entrypoint = prompt_entrypoint_from_record(&record).to_string();
            break;
        }
    }
    found
}

fn scan_wire_tail(path: &Path) -> (String, String) {
    let mut last_prompt = String::new();
    let mut model = String::new();
    if !path.is_file() {
        return (last_prompt, model);
    }
    for record in iter_tail_records(path, TAIL_BYTES) {
        let kind = record.get("type").and_then(Value::as_str);
        if kind == Some("llm.request") || kind == Some("usage.record") {
            if let Some(candidate) = non_empty_model(record.get("model")) {
                model = candidate;
            }
        }
        if kind != Some("turn.prompt") && kind != Some("turn.steer") {
            continue;
        }
        if !origin_is_user(record.get("origin")) {
            continue;
        }
        let text = extract_text(record.get("input"));
        if meaningful_prompt(&text) {
            last_prompt = capped_prompt(&text);
        }
    }
    (last_prompt, model)
}

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    let resolved = session_dir_for(path);
    // Archive state is read only from the real session directory. A path that
    // is not a session yet still needs a directory name for the id fallback.
    let state = store::read_state(resolved.as_deref());
    let session_dir = resolved
        .as_deref()
        .or_else(|| path.parent())
        .unwrap_or(path);
    let wire = wire_path(session_dir);
    let event = event_path(session_dir);
    let primary = if wire.is_file() {
        wire.clone()
    } else if event.is_file() {
        event.clone()
    } else {
        path.to_path_buf()
    };

    let dir_name = session_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let session_id = if let Some(id) = state
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
    {
        store::strip_session_prefix(id)
    } else if !dir_name.is_empty() {
        store::strip_session_prefix(&dir_name)
    } else {
        store::session_id_for(path)
    };

    let mut cwd = first_state_text(&state, &["cwd", "workDir"]);
    let mut started = state.get("createdAt").and_then(parse_timestamp);
    let mut title = state_text(&state, "title");
    let mut last_prompt = String::new();
    if let Some(raw_last) = state.get("lastPrompt").and_then(Value::as_str) {
        if meaningful_prompt(raw_last) {
            last_prompt = capped_prompt(raw_last);
        }
    }

    let mut first_prompt = String::new();
    let mut entrypoint = String::new();
    let mut wire_started = None;
    let mut model = String::new();

    if event.is_file() {
        let head = scan_event_head(&event);
        first_prompt = head.prompt;
        entrypoint = head.entrypoint;
        if cwd.is_empty() {
            cwd = head.cwd;
        }
        if started.is_none() {
            started = head.started;
        }
    }
    if cwd.is_empty() {
        cwd = index_cwd(&session_id);
    }
    if first_prompt.is_empty() {
        let head = scan_wire_head(&wire);
        first_prompt = head.prompt;
        model = head.model;
        wire_started = head.started;
        if entrypoint.is_empty() {
            entrypoint = head.entrypoint;
        }
    }
    if last_prompt.is_empty() || model.is_empty() {
        let (tail_prompt, tail_model) = scan_wire_tail(&wire);
        if last_prompt.is_empty() {
            last_prompt = tail_prompt;
        }
        if !tail_model.is_empty() {
            model = tail_model;
        }
    }
    if model.is_empty() && wire.is_file() {
        let head = scan_wire_head(&wire);
        model = head.model;
        wire_started = head.started;
    }
    if started.is_none() {
        started = wire_started;
    }
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }
    let updated = state
        .get("updatedAt")
        .and_then(parse_timestamp)
        .unwrap_or_else(|| file_mtime(&primary));
    if title.is_empty() || is_generic(&title) {
        let chosen = choose_title(&first_prompt, &last_prompt);
        title = if chosen.is_empty() {
            session_id.clone()
        } else {
            chosen
        };
    }
    let size_bytes = std::fs::metadata(&primary)
        .map(|meta| meta.len())
        .unwrap_or(0);
    let variants = if entrypoint.is_empty() {
        VARIANTS.to_string()
    } else {
        entrypoint.clone()
    };

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: primary,
        cwd,
        updated,
        title,
        first_prompt,
        last_prompt,
        started,
        branch: String::new(),
        model,
        entrypoint,
        version: String::new(),
        size_bytes,
        variants,
        archived: is_archived(&state),
        ref_id: String::new(),
    })
}

#[derive(Clone, Copy)]
enum PromptKind {
    Event,
    Wire,
}

struct HumanPrompts {
    records: Box<dyn Iterator<Item = Map<String, Value>>>,
    seen: HashSet<String>,
    kind: PromptKind,
}

impl Iterator for HumanPrompts {
    type Item = UserPrompt;

    fn next(&mut self) -> Option<Self::Item> {
        for record in self.records.by_ref() {
            let hit = match self.kind {
                PromptKind::Event => event_prompt_hit(&record),
                PromptKind::Wire => wire_prompt_hit(&record),
            };
            let Some(hit) = hit else {
                continue;
            };
            if let Some(prompt) = accept_prompt(&mut self.seen, hit) {
                return Some(prompt);
            }
        }
        None
    }
}

fn event_envelopes(path: &Path) -> Box<dyn Iterator<Item = Map<String, Value>>> {
    Box::new(iter_file_records(path).filter_map(|record| {
        if record.get("kind").and_then(Value::as_str) == Some("journal_header") {
            return None;
        }
        match record.get("envelope") {
            Some(Value::Object(map)) => Some(map.clone()),
            _ => None,
        }
    }))
}

fn human_prompts(path: &Path, kind: PromptKind) -> HumanPrompts {
    let records = match kind {
        PromptKind::Event => event_envelopes(path),
        PromptKind::Wire => iter_file_records(path),
    };
    HumanPrompts {
        records,
        seen: HashSet::new(),
        kind,
    }
}

#[derive(Clone, Copy)]
enum PromptPhase {
    Events,
    Wire,
    Done,
}

struct PromptSwitch {
    event_path: PathBuf,
    wire_path: PathBuf,
    events: Option<HumanPrompts>,
    wire: Option<HumanPrompts>,
    yielded_event: bool,
    phase: PromptPhase,
}

impl PromptSwitch {
    fn open(event_path: PathBuf, wire_path: PathBuf) -> Self {
        let phase = if event_path.is_file() {
            PromptPhase::Events
        } else {
            PromptPhase::Wire
        };
        Self {
            event_path,
            wire_path,
            events: None,
            wire: None,
            yielded_event: false,
            phase,
        }
    }
}

impl Iterator for PromptSwitch {
    type Item = UserPrompt;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            match self.phase {
                PromptPhase::Done => return None,
                PromptPhase::Events => {
                    if self.events.is_none() {
                        self.events = Some(human_prompts(&self.event_path, PromptKind::Event));
                    }
                    if let Some(prompt) = self.events.as_mut().and_then(Iterator::next) {
                        self.yielded_event = true;
                        return Some(prompt);
                    }
                    self.phase = if self.yielded_event {
                        PromptPhase::Done
                    } else {
                        PromptPhase::Wire
                    };
                }
                PromptPhase::Wire => {
                    if !self.wire_path.is_file() {
                        self.phase = PromptPhase::Done;
                        return None;
                    }
                    if self.wire.is_none() {
                        self.wire = Some(human_prompts(&self.wire_path, PromptKind::Wire));
                    }
                    if let Some(prompt) = self.wire.as_mut().and_then(Iterator::next) {
                        return Some(prompt);
                    }
                    self.phase = PromptPhase::Done;
                }
            }
        }
    }
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let Some(session_dir) = session_dir_for(&summary.path) else {
        return Ok(Box::new(std::iter::empty()));
    };
    Ok(Box::new(PromptSwitch::open(
        event_path(&session_dir),
        wire_path(&session_dir),
    )))
}

struct Digest {
    exchanges: VecDeque<Exchange>,
    current: Option<Exchange>,
    compact_summary: String,
    tool_counts: BTreeMap<String, usize>,
    recent_tools: VecDeque<ToolCall>,
    edited: Vec<(String, usize)>,
    todos: Vec<TodoItem>,
    first_prompt: String,
    last_prompt: String,
    started: Option<DateTime<Utc>>,
    updated: DateTime<Utc>,
    model: String,
    turn_count: usize,
    track_time: bool,
    cwd: String,
}

impl Digest {
    fn from_summary(summary: &SessionSummary, track_time: bool) -> Self {
        Self {
            exchanges: VecDeque::new(),
            current: None,
            compact_summary: String::new(),
            tool_counts: BTreeMap::new(),
            recent_tools: VecDeque::new(),
            edited: Vec::new(),
            todos: Vec::new(),
            first_prompt: summary.first_prompt.clone(),
            last_prompt: summary.last_prompt.clone(),
            started: summary.started,
            updated: summary.updated,
            model: summary.model.clone(),
            turn_count: 0,
            track_time,
            cwd: summary.cwd.clone(),
        }
    }

    fn observe_time(&mut self, timestamp: Option<DateTime<Utc>>) {
        if !self.track_time {
            return;
        }
        let Some(timestamp) = timestamp else {
            return;
        };
        if self
            .started
            .map(|started| timestamp < started)
            .unwrap_or(true)
        {
            self.started = Some(timestamp);
        }
        if timestamp > self.updated {
            self.updated = timestamp;
        }
    }

    fn finish_exchange(&mut self) {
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

    fn push_user(&mut self, raw: &str, timestamp: Option<DateTime<Utc>>) {
        self.finish_exchange();
        let cleaned = capped_prompt(raw);
        self.current = Some(Exchange {
            user_text: cleaned.clone(),
            timestamp,
            assistant_texts: Vec::new(),
            tools: Vec::new(),
        });
        self.turn_count += 1;
        self.last_prompt = cleaned;
        if self.first_prompt.is_empty() {
            self.first_prompt.clone_from(&self.last_prompt);
        }
    }

    fn ensure_current(&mut self, timestamp: Option<DateTime<Utc>>) {
        if self.current.is_none() {
            self.current = Some(Exchange {
                user_text: String::new(),
                timestamp,
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            });
        }
    }

    fn push_assistant_text(&mut self, text: String, timestamp: Option<DateTime<Utc>>) {
        self.ensure_current(timestamp);
        let Some(current) = self.current.as_mut() else {
            return;
        };
        current.assistant_texts.push(text);
        if current.assistant_texts.len() > MAX_ASSISTANT_BLOCKS {
            let extra = current.assistant_texts.len() - MAX_ASSISTANT_BLOCKS;
            current.assistant_texts.drain(0..extra);
        }
    }

    fn push_tool(
        &mut self,
        name: &str,
        args: &Map<String, Value>,
        timestamp: Option<DateTime<Utc>>,
    ) {
        let tool = ToolCall {
            name: name.to_string(),
            detail: tool_detail_text(name, args),
            timestamp,
        };
        self.ensure_current(timestamp);
        if let Some(current) = self.current.as_mut() {
            current.tools.push(tool.clone());
            if current.tools.len() > MAX_TOOLS_PER_EXCHANGE {
                let extra = current.tools.len() - MAX_TOOLS_PER_EXCHANGE;
                current.tools.drain(0..extra);
            }
        }
        *self.tool_counts.entry(name.to_string()).or_insert(0) += 1;
        if self.recent_tools.len() == MAX_RECENT_TOOLS {
            self.recent_tools.pop_front();
        }
        self.recent_tools.push_back(tool);
        let edited = edited_file(name, args, &self.cwd);
        if edited.is_empty() {
            return;
        }
        if let Some((_, count)) = self.edited.iter_mut().find(|(path, _)| path == &edited) {
            *count += 1;
        } else {
            self.edited.push((edited, 1));
        }
    }

    fn into_detail(mut self, mut summary: SessionSummary, from_wire: bool) -> SessionDetail {
        self.finish_exchange();
        if from_wire && self.first_prompt.is_empty() {
            self.first_prompt.clone_from(&self.last_prompt);
        }
        summary.first_prompt = self.first_prompt;
        summary.last_prompt = self.last_prompt;
        if from_wire {
            summary.model = self.model;
            summary.started = self.started;
            summary.updated = self.updated;
            if summary.title.is_empty() {
                let chosen = choose_title(&summary.first_prompt, &summary.last_prompt);
                if !chosen.is_empty() {
                    summary.title = chosen;
                }
            }
        }
        let start = self.edited.len().saturating_sub(MAX_EDITED_FILES);
        let edited_files = self.edited[start..]
            .iter()
            .map(|(path, count)| EditedFile {
                path: path.clone(),
                count: *count,
            })
            .collect();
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

fn load_wire(summary: &SessionSummary, wire: &Path) -> SessionDetail {
    let mut digest = Digest::from_summary(summary, true);
    let mut loop_text_found = false;
    for record in iter_file_records(wire) {
        let timestamp = record.get("time").and_then(parse_timestamp);
        digest.observe_time(timestamp);
        let kind = record.get("type").and_then(Value::as_str);
        if kind == Some("turn.prompt") || kind == Some("turn.steer") {
            if let Some(hit) = wire_prompt_hit(&record) {
                if hit.meaningful {
                    digest.push_user(&hit.text, hit.timestamp);
                }
            }
            continue;
        }
        if kind == Some("context.append_loop_event") {
            if let Some(text) = super::parser::loop_assistant_text(&record) {
                loop_text_found = true;
                digest.push_assistant_text(text, timestamp);
            }
            continue;
        }
        if kind == Some("agent.message.appended") {
            if let Some(turn) = assistant_turn(&record) {
                if !loop_text_found {
                    for text in turn.texts {
                        digest.push_assistant_text(text, timestamp);
                    }
                }
                for tool in turn.tools {
                    digest.push_tool(&tool.name, &tool.args, timestamp);
                }
            }
            continue;
        }
        if let Some(todos) = todo_update(&record) {
            digest.todos = todos;
            continue;
        }
        if let Some(summary_text) = wire_compact_summary(&record) {
            digest.compact_summary = summary_text;
            continue;
        }
        if kind == Some("llm.request") {
            if let Some(model) = non_empty_model(record.get("model")) {
                digest.model = model;
            }
        }
    }
    digest.into_detail(summary.clone(), true)
}

fn load_events(summary: &SessionSummary, event: &Path) -> SessionDetail {
    let mut digest = Digest::from_summary(summary, false);
    for record in iter_file_records(event) {
        if record.get("kind").and_then(Value::as_str) == Some("journal_header") {
            continue;
        }
        let Some(Value::Object(envelope)) = record.get("envelope").cloned() else {
            continue;
        };
        let Some(payload) = envelope.get("payload").and_then(Value::as_object) else {
            continue;
        };
        if !is_main_agent(payload) {
            continue;
        }
        let timestamp = payload.get("time").and_then(parse_timestamp);
        let kind = envelope.get("type").and_then(Value::as_str);
        if kind == Some("prompt.submitted") || kind == Some("turn.steer") {
            if let Some(hit) = event_prompt_hit(&envelope) {
                if hit.meaningful {
                    // Event load keeps duplicate prompt ids; listing does not.
                    digest.push_user(&hit.text, timestamp);
                }
            }
            continue;
        }
        if kind == Some("tool.call.started") {
            let tool = tool_use_from_event(payload);
            digest.push_tool(&tool.name, &tool.args, timestamp);
            continue;
        }
        if kind == Some("compaction.completed") {
            if let Some(text) = event_compact_summary(payload) {
                digest.compact_summary = text;
            }
        }
    }
    digest.into_detail(summary.clone(), false)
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

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    if let Some(session_dir) = session_dir_for(&summary.path) {
        let wire = wire_path(&session_dir);
        if wire.is_file() {
            return Ok(load_wire(summary, &wire));
        }
        let event = event_path(&session_dir);
        if event.is_file() {
            return Ok(load_events(summary, &event));
        }
    }
    Ok(empty_detail(summary))
}
