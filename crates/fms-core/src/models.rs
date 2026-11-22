use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::util::to_iso;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub name: String,
    pub detail: String,
    pub timestamp: Option<DateTime<Utc>>,
}

impl ToolCall {
    pub fn to_json_value(&self) -> Value {
        json!({
            "name": self.name,
            "detail": self.detail,
            "timestamp": to_iso(self.timestamp),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exchange {
    pub user_text: String,
    pub timestamp: Option<DateTime<Utc>>,
    pub assistant_texts: Vec<String>,
    pub tools: Vec<ToolCall>,
}

impl Exchange {
    pub fn to_json_value(&self) -> Value {
        json!({
            "user": self.user_text,
            "timestamp": to_iso(self.timestamp),
            "assistant": self.assistant_texts,
            "tools": self.tools.iter().map(ToolCall::to_json_value).collect::<Vec<_>>(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TodoItem {
    /// `None` omits the key (e.g. Claude Code only records `subject` and `status`);
    /// `Some("")` keeps the key with an empty string (e.g. Qoder stores empty descriptions).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EditedFile {
    pub path: String,
    pub count: usize,
}

#[derive(Debug, Clone)]
pub struct SessionSummary {
    pub harness: String,
    pub session_id: String,
    pub path: PathBuf,
    pub cwd: String,
    pub updated: DateTime<Utc>,
    pub title: String,
    pub first_prompt: String,
    pub last_prompt: String,
    pub started: Option<DateTime<Utc>>,
    pub branch: String,
    pub model: String,
    pub entrypoint: String,
    pub version: String,
    pub size_bytes: u64,
    pub variants: String,
    pub archived: bool,
    pub ref_id: String,
}

impl SessionSummary {
    pub fn short_ref(&self) -> String {
        let base = if self.ref_id.is_empty() {
            self.session_id.as_str()
        } else {
            self.ref_id.as_str()
        };
        let prefix: String = base.chars().take(8).collect();
        format!("{}:{}", self.harness, prefix)
    }

    pub fn to_json_value(&self) -> Value {
        json!({
            "ref": self.short_ref(),
            "harness": self.harness,
            "session_id": self.session_id,
            "path": self.path.to_string_lossy(),
            "cwd": self.cwd,
            "title": self.title,
            "first_prompt": self.first_prompt,
            "last_prompt": self.last_prompt,
            "started": to_iso(self.started),
            "updated": to_iso(Some(self.updated)),
            "branch": self.branch,
            "model": self.model,
            "entrypoint": self.entrypoint,
            "version": self.version,
            "size_bytes": self.size_bytes,
            "variants": self.variants,
            "archived": self.archived,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserPrompt {
    pub text: String,
    pub timestamp: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptOrder {
    Oldest,
    Newest,
}

impl PromptOrder {
    pub fn as_str(&self) -> &'static str {
        match self {
            PromptOrder::Oldest => "oldest",
            PromptOrder::Newest => "newest",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PromptListing {
    pub summary: SessionSummary,
    pub prompts: Vec<(usize, UserPrompt)>,
    pub total: usize,
    pub offset: usize,
    pub limit: usize,
    pub order: PromptOrder,
    pub has_more: bool,
    pub count_only: bool,
}

impl PromptListing {
    pub fn to_json_value(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("ref".into(), json!(self.summary.short_ref()));
        map.insert("harness".into(), json!(self.summary.harness));
        map.insert("session_id".into(), json!(self.summary.session_id));
        map.insert("path".into(), json!(self.summary.path.to_string_lossy()));
        map.insert("cwd".into(), json!(self.summary.cwd));
        map.insert("archived".into(), json!(self.summary.archived));
        map.insert("total".into(), json!(self.total));

        if !self.count_only {
            map.insert("offset".into(), json!(self.offset));
            map.insert("limit".into(), json!(self.limit));
            map.insert("order".into(), json!(self.order.as_str()));
            map.insert("returned".into(), json!(self.prompts.len()));
            map.insert("has_more".into(), json!(self.has_more));
            let items: Vec<Value> = self
                .prompts
                .iter()
                .map(|(index, prompt)| {
                    json!({
                        "index": index,
                        "timestamp": to_iso(prompt.timestamp),
                        "text": prompt.text,
                    })
                })
                .collect();
            map.insert("prompts".into(), Value::Array(items));
        }

        Value::Object(map)
    }
}

#[derive(Debug, Clone)]
pub struct SessionDetail {
    pub summary: SessionSummary,
    pub compact_summary: String,
    pub todos: Vec<TodoItem>,
    pub exchanges: Vec<Exchange>,
    pub edited_files: Vec<EditedFile>,
    pub tool_counts: BTreeMap<String, usize>,
    pub recent_tools: Vec<ToolCall>,
    pub turn_count: usize,
}

impl SessionDetail {
    pub fn to_json_value(&self, max_exchanges: usize) -> Value {
        let exchanges_slice: &[Exchange] = if max_exchanges == 0 {
            &[]
        } else if self.exchanges.len() > max_exchanges {
            &self.exchanges[self.exchanges.len() - max_exchanges..]
        } else {
            &self.exchanges
        };

        let recent_start = self.recent_tools.len().saturating_sub(5);
        let recent_slice = &self.recent_tools[recent_start..];

        let mut base = match self.summary.to_json_value() {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        base.insert("compact_summary".into(), json!(self.compact_summary));
        base.insert("todos".into(), json!(self.todos));
        base.insert("turn_count".into(), json!(self.turn_count));
        base.insert(
            "exchanges".into(),
            Value::Array(
                exchanges_slice
                    .iter()
                    .map(Exchange::to_json_value)
                    .collect(),
            ),
        );
        base.insert("edited_files".into(), json!(self.edited_files));
        base.insert("tool_counts".into(), json!(self.tool_counts));
        base.insert(
            "recent_tools".into(),
            Value::Array(recent_slice.iter().map(ToolCall::to_json_value).collect()),
        );
        Value::Object(base)
    }
}

#[derive(Debug, Clone, Default)]
pub struct UsageSummary {
    pub tokens_input: Option<u64>,
    pub tokens_output: Option<u64>,
    pub tokens_cache_read: Option<u64>,
    pub cost: Option<f64>,
}

impl UsageSummary {
    pub fn is_empty(&self) -> bool {
        self.tokens_input.is_none()
            && self.tokens_output.is_none()
            && self.tokens_cache_read.is_none()
            && self.cost.is_none()
    }
}
