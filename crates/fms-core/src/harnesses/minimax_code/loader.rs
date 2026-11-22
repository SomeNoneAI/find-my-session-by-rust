//! Session summaries and bounded digests for MiniMax Code.
//!
//! The runtime database is authoritative for prompts, tools, todos, and the
//! API error. The transcript is read for the compaction summary, and for
//! prompt metadata only when the database has no human prompts. `load` and
//! `iter_prompts` do not fall back to the transcript while that session has
//! message rows. A cron or questionnaire row does not split the open exchange.

use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use super::db::{self, MessageRow};
use super::parser::{self, DbAction};
use super::store;
use super::NAME;
use crate::error::FmsResult;
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{
    block_text, file_contains_all, iter_file_records, iter_head_records, iter_tail_records,
    load_json_object, normalize_text, parse_timestamp, parse_timestamp_num,
};

struct DbView {
    meta: Option<db::SessionMeta>,
    prompts: Vec<String>,
    max_message_ms: Option<i64>,
}

#[derive(Default)]
struct Fields {
    cwd: String,
    title: String,
    model: String,
    started: Option<DateTime<Utc>>,
    updated: Option<DateTime<Utc>>,
    archived: bool,
}

struct Digest {
    cwd: String,
    model: String,
    first_prompt: String,
    last_prompt: String,
    started: Option<DateTime<Utc>>,
    updated: Option<DateTime<Utc>>,
    compact: String,
    todos: Vec<crate::models::TodoItem>,
    exchanges: VecDeque<Exchange>,
    current: Option<Exchange>,
    tool_counts: BTreeMap<String, usize>,
    recent_tools: VecDeque<ToolCall>,
    edited_order: Vec<String>,
    edited_counts: HashMap<String, usize>,
    turn_count: usize,
}

pub(super) fn iter_session_paths() -> FmsResult<Vec<PathBuf>> {
    let root = store::sessions_root();
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    if let Some(paths) = listed_transcripts(&root) {
        if !paths.is_empty() {
            return Ok(paths);
        }
    }
    Ok(store::glob_transcripts(&root))
}

pub(super) fn summarize(path: &Path) -> FmsResult<SessionSummary> {
    let raw_id = store::raw_id(path)?;
    let db = read_db(&raw_id);
    let mut fields = fields_from_db(db.as_ref());
    let (first, last, candidates) = match db.as_ref().filter(|view| !view.prompts.is_empty()) {
        Some(view) => db_prompt_edges(&view.prompts),
        None => jsonl_prompt_edges(path, &mut fields),
    };
    apply_manifest(path, &mut fields);
    apply_file_clock(path, &mut fields);
    let (first_prompt, last_prompt) = mirror_prompts(&first, &last);
    let display_id = store::display_id(&raw_id);
    let title = parser::choose_title(
        &fields.title,
        &candidates,
        &first_prompt,
        &last_prompt,
        &display_id,
    );

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id: display_id,
        path: path.to_path_buf(),
        cwd: fields.cwd,
        updated: fields.updated.unwrap_or_else(Utc::now),
        title,
        first_prompt,
        last_prompt,
        started: fields.started,
        branch: String::new(),
        model: fields.model,
        entrypoint: "cli".to_string(),
        version: String::new(),
        size_bytes: file_size(path),
        variants: "cli".to_string(),
        archived: fields.archived,
        ref_id: String::new(),
    })
}

pub(super) fn load(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let raw_id = store::raw_id(&summary.path)?;
    let mut detail = load_db(&raw_id, summary).unwrap_or_else(|| load_jsonl(summary));
    if detail.compact_summary.is_empty() {
        detail.compact_summary = parser::compaction_from_head(&summary.path);
    }
    Ok(detail)
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let raw_id = store::raw_id(&summary.path)?;
    if let Some(prompts) = db_prompts(&raw_id) {
        return Ok(Box::new(prompts.into_iter()));
    }
    let path = summary.path.clone();
    Ok(Box::new(iter_file_records(&path).filter_map(|record| {
        let message = record.get("message")?.as_object()?;
        let text = parser::jsonl_prompt(message)?;
        Some(UserPrompt {
            text,
            timestamp: parser::jsonl_timestamp(message),
        })
    })))
}

pub(super) fn contains(path: &Path, tokens: &[String]) -> FmsResult<bool> {
    let mut remaining: Vec<String> = tokens
        .iter()
        .map(|token| normalize_text(token))
        .filter(|token| !token.is_empty())
        .collect();
    if remaining.is_empty() {
        return Ok(true);
    }
    let Ok(raw_id) = store::raw_id(path) else {
        return Ok(false);
    };
    if let Some(db_file) = store::db_path() {
        if let Ok(conn) = db::open(&db_file) {
            let _ = db::retain_unmatched(&conn, &raw_id, &mut remaining);
        }
    }
    if remaining.is_empty() {
        return Ok(true);
    }
    if path.is_file() {
        return Ok(file_contains_all(path, &remaining, 4 * 1024 * 1024));
    }
    Ok(false)
}

fn listed_transcripts(root: &Path) -> Option<Vec<PathBuf>> {
    let db_file = store::db_path()?;
    let conn = db::open(&db_file).ok()?;
    db::list_transcripts(&conn, root).ok()
}

fn read_db(raw_id: &str) -> Option<DbView> {
    let db_file = store::db_path()?;
    let conn = db::open(&db_file).ok()?;
    let meta = db::session_meta(&conn, raw_id).ok()?;
    let mut prompts = Vec::new();
    if db::for_each_message(&conn, raw_id, true, |row| {
        let message = load_json_object(row.data_json.as_bytes()).unwrap_or_default();
        if let Some(text) = parser::db_prompt_text(&message, row.source.as_deref()) {
            prompts.push(text);
        }
        true
    })
    .is_err()
    {
        return None;
    }
    let max_message_ms = db::max_message_ms(&conn, raw_id).ok()?;
    Some(DbView {
        meta,
        prompts,
        max_message_ms,
    })
}

fn fields_from_db(view: Option<&DbView>) -> Fields {
    let mut fields = Fields::default();
    let Some(view) = view else {
        return fields;
    };
    if let Some(meta) = &view.meta {
        fields.cwd = preferred_cwd(meta);
        fields.title.clone_from(&meta.title);
        fields.started = ms_to_dt(meta.created_ms);
        fields.updated = ms_to_dt(meta.updated_ms);
        fields.model = db::extra_model(&meta.extra_json);
        fields.archived = meta.archived;
        if fields.started.is_none() {
            fields.started = record_time(&meta.record_json, "createdAtMs");
        }
        if fields.updated.is_none() {
            fields.updated = record_time(&meta.record_json, "updatedAtMs");
        }
    }
    fields.updated = later(fields.updated, ms_to_dt(view.max_message_ms));
    fields
}

fn preferred_cwd(meta: &db::SessionMeta) -> String {
    if !meta.workspace_dir.is_empty() {
        return meta.workspace_dir.clone();
    }
    if !meta.project_workspace_dir.is_empty() {
        return meta.project_workspace_dir.clone();
    }
    db::record_workspace(&meta.record_json).unwrap_or_default()
}

fn record_time(record_json: &str, key: &str) -> Option<DateTime<Utc>> {
    db::record_timestamp(record_json, key)
        .as_ref()
        .and_then(parse_timestamp)
}

fn db_prompt_edges(prompts: &[String]) -> (String, String, Vec<String>) {
    let first = prompts.first().cloned().unwrap_or_default();
    let last = prompts.last().cloned().unwrap_or_default();
    let candidates = prompts.iter().rev().cloned().collect();
    (first, last, candidates)
}

fn jsonl_prompt_edges(path: &Path, fields: &mut Fields) -> (String, String, Vec<String>) {
    if !path.is_file() {
        return (String::new(), String::new(), Vec::new());
    }
    let head = iter_head_records(path, parser::HEAD_BYTES, parser::PROMPT_HEAD_LIMIT);
    let tail = iter_tail_records(path, parser::TAIL_BYTES);
    let head_prompts = parser::jsonl_prompts(&head);
    let tail_prompts = parser::jsonl_prompts(&tail);
    if fields.model.is_empty() {
        fields.model = parser::jsonl_model(&head);
        if fields.model.is_empty() {
            fields.model = parser::jsonl_model(&tail);
        }
    }
    if fields.started.is_none() {
        fields.started = parser::jsonl_started(&head);
    }
    fields.updated = later(fields.updated, parser::jsonl_updated(&tail));

    let mut first = head_prompts
        .first()
        .map(|(text, _)| text.clone())
        .unwrap_or_default();
    let mut last = tail_prompts
        .last()
        .map(|(text, _)| text.clone())
        .unwrap_or_default();
    if first.is_empty() {
        if let Some((text, _)) = tail_prompts.first() {
            first.clone_from(text);
        }
    }
    if last.is_empty() {
        if let Some((text, _)) = head_prompts.last() {
            last.clone_from(text);
        }
    }
    let mut candidates: Vec<String> = tail_prompts
        .iter()
        .rev()
        .map(|(text, _)| text.clone())
        .collect();
    candidates.extend(head_prompts.into_iter().map(|(text, _)| text));
    (first, last, candidates)
}

fn apply_manifest(path: &Path, fields: &mut Fields) {
    let Some(manifest) = store::read_manifest(path) else {
        return;
    };
    if fields.started.is_none() {
        fields.started = manifest.get("createdAtMs").and_then(parse_timestamp);
    }
    fields.updated = later(
        fields.updated,
        manifest.get("updatedAtMs").and_then(parse_timestamp),
    );
}

fn apply_file_clock(path: &Path, fields: &mut Fields) {
    if fields.updated.is_none() {
        fields.updated = file_mtime(path)
            .or(fields.started)
            .or_else(|| Some(Utc::now()));
    }
    if fields.started.is_none() {
        fields.started = fields.updated;
    }
}

fn mirror_prompts(first: &str, last: &str) -> (String, String) {
    let mut first_prompt = if first.is_empty() {
        String::new()
    } else {
        block_text(first, parser::MAX_PROMPT_CHARS)
    };
    let mut last_prompt = if last.is_empty() {
        String::new()
    } else {
        block_text(last, parser::MAX_PROMPT_CHARS)
    };
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }
    (first_prompt, last_prompt)
}

fn load_db(raw_id: &str, summary: &SessionSummary) -> Option<SessionDetail> {
    let db_file = store::db_path()?;
    let conn = db::open(&db_file).ok()?;
    if !db::has_message_rows(&conn, raw_id).ok()? {
        return None;
    }
    let error_text = match db::session_meta(&conn, raw_id) {
        Ok(meta) => meta.map(|row| row.error_text).unwrap_or_default(),
        Err(_) => return None,
    };
    let mut digest = Digest::from_summary(summary);
    let ran = db::for_each_message(&conn, raw_id, false, |row| {
        apply_db_row(&mut digest, &row);
        true
    });
    if !matches!(ran, Ok(true)) {
        return None;
    }
    if !error_text.is_empty() {
        digest.push_text(&format!("[API error] {error_text}"), None);
    }
    Some(digest.into_detail(summary))
}

fn apply_db_row(digest: &mut Digest, row: &MessageRow) {
    let message = load_json_object(row.data_json.as_bytes()).unwrap_or_default();
    let timestamp = ms_to_dt(row.created_ms);
    digest.note_time(timestamp);
    match parser::db_action(&message, row.role.as_deref(), row.source.as_deref()) {
        DbAction::User(text) => {
            let text = block_text(&text, parser::MAX_PROMPT_CHARS);
            if !text.is_empty() {
                digest.start_user(text, timestamp);
            }
        }
        DbAction::Assistant { text, tools } => {
            if let Some(text) = text {
                digest.push_text(&text, timestamp);
            }
            for tool in tools {
                digest.push_tool(tool.name, tool.detail, &tool.arguments, timestamp);
            }
        }
        DbAction::Todos(items) => digest.todos = items,
        DbAction::Ignore => {}
    }
}

fn load_jsonl(summary: &SessionSummary) -> SessionDetail {
    let mut digest = Digest::from_summary(summary);
    for record in iter_file_records(&summary.path) {
        let Some(message) = parser::record_message(&record) else {
            continue;
        };
        let timestamp = parser::jsonl_timestamp(message);
        digest.note_time(timestamp);
        if let Some(text) = parser::compaction_text(message) {
            digest.compact = text;
            continue;
        }
        if message.get("role").and_then(Value::as_str) == Some("user") {
            if let Some(text) = parser::jsonl_prompt(message) {
                digest.start_user(block_text(&text, parser::MAX_PROMPT_CHARS), timestamp);
            }
            continue;
        }
        let Some(assistant) = parser::jsonl_assistant(message) else {
            continue;
        };
        if let Some(model) = assistant.model {
            digest.model = model;
        }
        for text in assistant.texts {
            digest.push_text(&text, timestamp);
        }
        for tool in assistant.tools {
            let name = tool.name.clone();
            digest.push_tool(tool.name, tool.detail, &tool.arguments, timestamp);
            if let Some(todos) = parser::todowrite_todos(&name, &tool.arguments) {
                digest.todos = todos;
            }
        }
    }
    digest.into_detail(summary)
}

fn db_prompts(raw_id: &str) -> Option<Vec<UserPrompt>> {
    let db_file = store::db_path()?;
    let conn = db::open(&db_file).ok()?;
    if !db::has_message_rows(&conn, raw_id).unwrap_or(false) {
        return None;
    }
    let mut prompts = Vec::new();
    let ran = db::for_each_message(&conn, raw_id, true, |row| {
        let message = load_json_object(row.data_json.as_bytes()).unwrap_or_default();
        if let Some(text) = parser::db_prompt_text(&message, row.source.as_deref()) {
            prompts.push(UserPrompt {
                text,
                timestamp: ms_to_dt(row.created_ms),
            });
        }
        true
    });
    match ran {
        Ok(true) => Some(prompts),
        _ => None,
    }
}

impl Digest {
    fn from_summary(summary: &SessionSummary) -> Self {
        Self {
            cwd: summary.cwd.clone(),
            model: summary.model.clone(),
            first_prompt: summary.first_prompt.clone(),
            last_prompt: summary.last_prompt.clone(),
            started: summary.started,
            updated: Some(summary.updated),
            compact: String::new(),
            todos: Vec::new(),
            exchanges: VecDeque::new(),
            current: None,
            tool_counts: BTreeMap::new(),
            recent_tools: VecDeque::new(),
            edited_order: Vec::new(),
            edited_counts: HashMap::new(),
            turn_count: 0,
        }
    }

    fn note_time(&mut self, stamp: Option<DateTime<Utc>>) {
        let Some(stamp) = stamp else {
            return;
        };
        if self.started.map(|current| stamp < current).unwrap_or(true) {
            self.started = Some(stamp);
        }
        if self.updated.map(|current| stamp > current).unwrap_or(true) {
            self.updated = Some(stamp);
        }
    }

    fn start_user(&mut self, text: String, timestamp: Option<DateTime<Utc>>) {
        self.flush();
        self.turn_count += 1;
        self.last_prompt.clone_from(&text);
        if self.first_prompt.is_empty() {
            self.first_prompt.clone_from(&text);
        }
        self.current = Some(Exchange {
            user_text: text,
            timestamp,
            assistant_texts: Vec::new(),
            tools: Vec::new(),
        });
    }

    fn push_text(&mut self, text: &str, timestamp: Option<DateTime<Utc>>) {
        self.ensure_current(timestamp);
        let Some(current) = self.current.as_mut() else {
            return;
        };
        current
            .assistant_texts
            .push(block_text(text, parser::MAX_ASSISTANT_CHARS));
        let extra = current
            .assistant_texts
            .len()
            .saturating_sub(parser::MAX_ASSISTANT_TEXTS);
        if extra > 0 {
            current.assistant_texts.drain(0..extra);
        }
    }

    fn push_tool(
        &mut self,
        name: String,
        detail: String,
        arguments: &Map<String, Value>,
        timestamp: Option<DateTime<Utc>>,
    ) {
        self.ensure_current(timestamp);
        let tool = ToolCall {
            name: name.clone(),
            detail,
            timestamp,
        };
        if let Some(current) = self.current.as_mut() {
            current.tools.push(tool.clone());
            let extra = current
                .tools
                .len()
                .saturating_sub(parser::MAX_TOOLS_PER_EXCHANGE);
            if extra > 0 {
                current.tools.drain(0..extra);
            }
        }
        *self.tool_counts.entry(name.clone()).or_insert(0) += 1;
        self.recent_tools.push_back(tool);
        while self.recent_tools.len() > parser::MAX_RECENT_TOOLS {
            self.recent_tools.pop_front();
        }
        if let Some(path) = parser::edited_path(&name, arguments, &self.cwd) {
            self.note_edit(path);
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

    fn note_edit(&mut self, path: String) {
        if let Some(pos) = self.edited_order.iter().position(|item| item == &path) {
            self.edited_order.remove(pos);
        }
        self.edited_order.push(path.clone());
        *self.edited_counts.entry(path).or_insert(0) += 1;
    }

    fn flush(&mut self) {
        let Some(current) = self.current.take() else {
            return;
        };
        if current.user_text.is_empty()
            && current.assistant_texts.is_empty()
            && current.tools.is_empty()
        {
            return;
        }
        self.exchanges.push_back(current);
        while self.exchanges.len() > parser::MAX_EXCHANGES {
            self.exchanges.pop_front();
        }
    }

    fn into_detail(mut self, summary: &SessionSummary) -> SessionDetail {
        self.flush();
        if self.first_prompt.is_empty() {
            self.first_prompt.clone_from(&self.last_prompt);
        }
        let mut summary = summary.clone();
        if !self.cwd.is_empty() {
            summary.cwd = self.cwd;
        }
        summary.model = self.model;
        summary.first_prompt = self.first_prompt;
        summary.last_prompt = self.last_prompt;
        summary.started = self.started;
        if let Some(updated) = self.updated {
            summary.updated = updated;
        }
        let start = self
            .edited_order
            .len()
            .saturating_sub(parser::MAX_EDITED_FILES);
        let edited_files = self.edited_order[start..]
            .iter()
            .map(|path| EditedFile {
                path: path.clone(),
                count: self.edited_counts.get(path).copied().unwrap_or(0),
            })
            .collect();
        SessionDetail {
            summary,
            compact_summary: self.compact,
            todos: self.todos,
            exchanges: self.exchanges.into_iter().collect(),
            edited_files,
            tool_counts: self.tool_counts,
            recent_tools: self.recent_tools.into_iter().collect(),
            turn_count: self.turn_count,
        }
    }
}

fn later(
    current: Option<DateTime<Utc>>,
    candidate: Option<DateTime<Utc>>,
) -> Option<DateTime<Utc>> {
    match (current, candidate) {
        (None, candidate) => candidate,
        (current, None) => current,
        (Some(current), Some(candidate)) if candidate > current => Some(candidate),
        (Some(current), Some(_)) => Some(current),
    }
}

fn ms_to_dt(ms: Option<i64>) -> Option<DateTime<Utc>> {
    ms.and_then(|value| parse_timestamp_num(value as f64))
}

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn file_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}
