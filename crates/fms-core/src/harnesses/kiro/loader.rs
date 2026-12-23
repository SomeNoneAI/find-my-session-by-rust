use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::parser::{
    compaction_text, content_str, error_text, first_string, payload, prompt_from_record, timestamp,
    EDIT_TOOLS, FILE_KEYS, TEXT_KEYS,
};
use super::store::{display_id, metadata_path, read_metadata};
use super::{NAME, VARIANTS};
use crate::error::FmsResult;
use crate::harnesses::common::{choose_title, file_path, is_generic, tool_detail};
use crate::models::{EditedFile, Exchange, SessionDetail, SessionSummary, ToolCall, UserPrompt};
use crate::util::{
    block_text, iter_file_records, iter_head_records, iter_tail_records, normalize_text, one_line,
    parse_timestamp,
};

const HEAD_BYTES: usize = 2_000_000;
const HEAD_RECORDS: usize = 400;
const TAIL_BYTES: u64 = 1_500_000;
const TAIL_BYTES_EXTENDED: u64 = 4_000_000;
const MAX_PROMPT_CHARS: usize = 4_000;
const MAX_SUMMARY_CHARS: usize = 20_000;
const MAX_ASSISTANT_CHARS: usize = 5_000;
const MAX_EXCHANGES: usize = 50;
const MAX_TOOLS_PER_EXCHANGE: usize = 8;
const MAX_ASSISTANT_BLOCKS: usize = 3;
const MAX_RECENT_TOOLS: usize = 20;
const MAX_EDITED_FILES: usize = 30;

fn file_mtime(path: &Path) -> Option<DateTime<Utc>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let duration = modified.duration_since(UNIX_EPOCH).ok()?;
    DateTime::<Utc>::from_timestamp(duration.as_secs() as i64, duration.subsec_nanos())
}

fn meta_str(metadata: &serde_json::Map<String, Value>, key: &str) -> String {
    match metadata.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(true)) => "True".to_string(),
        Some(Value::Bool(false)) => "False".to_string(),
        _ => String::new(),
    }
}

pub(super) fn summarize_session(path: &Path) -> FmsResult<SessionSummary> {
    let meta_path = metadata_path(path)?;
    let metadata = read_metadata(&meta_path)?;
    let messages = meta_path
        .parent()
        .map(|p| p.join("messages.jsonl"))
        .unwrap_or_else(|| meta_path.with_file_name("messages.jsonl"));

    let head = iter_head_records(&messages, HEAD_BYTES, HEAD_RECORDS);
    let mut tail = iter_tail_records(&messages, TAIL_BYTES);

    let head_prompts: Vec<String> = head
        .iter()
        .map(prompt_from_record)
        .filter(|t| !t.is_empty())
        .collect();
    let mut tail_prompts: Vec<String> = tail
        .iter()
        .map(prompt_from_record)
        .filter(|t| !t.is_empty())
        .collect();

    if tail_prompts.is_empty() && messages.is_file() {
        tail = iter_tail_records(&messages, TAIL_BYTES_EXTENDED);
        tail_prompts = tail
            .iter()
            .map(prompt_from_record)
            .filter(|t| !t.is_empty())
            .collect();
    }

    let mut first_prompt = head_prompts
        .first()
        .map(|t| block_text(t, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    let mut last_prompt = tail_prompts
        .last()
        .map(|t| block_text(t, MAX_PROMPT_CHARS))
        .unwrap_or_default();
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    if last_prompt.is_empty() {
        last_prompt.clone_from(&first_prompt);
    }

    let mut title = one_line(&meta_str(&metadata, "title"), 100);
    if title.is_empty() || is_generic(&title) {
        title = choose_title(&first_prompt, &last_prompt);
    }
    let raw_id = meta_path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let session_id = display_id(&raw_id);
    if title.is_empty() {
        title.clone_from(&session_id);
    }

    let mut started = metadata.get("createdAt").and_then(parse_timestamp);
    let mut updated = metadata.get("lastModifiedAt").and_then(parse_timestamp);
    if started.is_none() {
        started = head.iter().find_map(timestamp);
    }
    if updated.is_none() {
        updated = tail.iter().rev().find_map(timestamp);
    }
    if updated.is_none() {
        let source = if messages.is_file() {
            &messages
        } else {
            &meta_path
        };
        updated = file_mtime(source).or(started).or_else(|| Some(Utc::now()));
    }
    let updated = updated.unwrap_or_else(Utc::now);
    let started = started.unwrap_or(updated);

    let cwd = {
        let wp = first_string(metadata.get("workspacePaths"));
        if wp.is_empty() {
            first_string(metadata.get("rootPaths"))
        } else {
            wp
        }
    };
    let size_bytes = std::fs::metadata(&messages).map(|m| m.len()).unwrap_or(0);

    Ok(SessionSummary {
        harness: NAME.to_string(),
        session_id,
        path: meta_path,
        cwd,
        updated,
        title,
        first_prompt,
        last_prompt,
        started: Some(started),
        branch: String::new(),
        model: meta_str(&metadata, "modelId"),
        entrypoint: "desktop".to_string(),
        version: meta_str(&metadata, "schemaVersion"),
        size_bytes,
        variants: VARIANTS.to_string(),
        archived: false,
        ref_id: String::new(),
    })
}

pub(super) fn iter_prompts(
    summary: &SessionSummary,
) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
    let messages = summary
        .path
        .parent()
        .map(|p| p.join("messages.jsonl"))
        .unwrap_or_else(|| summary.path.with_file_name("messages.jsonl"));
    Ok(Box::new(iter_file_records(&messages).filter_map(
        |record| {
            let text = prompt_from_record(&record);
            if text.is_empty() {
                None
            } else {
                Some(UserPrompt {
                    text,
                    timestamp: timestamp(&record),
                })
            }
        },
    )))
}

pub(super) fn load_session(summary: &SessionSummary) -> FmsResult<SessionDetail> {
    let mut summary = summary.clone();
    let messages = summary
        .path
        .parent()
        .map(|p| p.join("messages.jsonl"))
        .unwrap_or_else(|| summary.path.with_file_name("messages.jsonl"));

    let mut exchanges: VecDeque<Exchange> = VecDeque::new();
    let mut current: Option<Exchange> = None;
    let mut compact_summary = String::new();
    let mut tool_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut recent_tools: VecDeque<ToolCall> = VecDeque::new();
    let mut edited_order: Vec<String> = Vec::new();
    let mut edited_counts: HashMap<String, usize> = HashMap::new();
    let mut first_prompt = summary.first_prompt.clone();
    let mut last_prompt = summary.last_prompt.clone();
    let mut started = summary.started;
    let mut updated = summary.updated;
    let mut turn_count = 0usize;

    let push_exchange = |exchanges: &mut VecDeque<Exchange>, current: &mut Option<Exchange>| {
        if let Some(ex) = current.take() {
            if !ex.user_text.is_empty() || !ex.assistant_texts.is_empty() || !ex.tools.is_empty() {
                if exchanges.len() == MAX_EXCHANGES {
                    exchanges.pop_front();
                }
                exchanges.push_back(ex);
            }
        }
    };

    for record in iter_file_records(&messages) {
        let ts = timestamp(&record);
        if let Some(t) = ts {
            if started.map(|s| t < s).unwrap_or(true) {
                started = Some(t);
            }
            if t > updated {
                updated = t;
            }
        }

        let compact = compaction_text(&record);
        if !compact.is_empty() {
            compact_summary = block_text(&compact, MAX_SUMMARY_CHARS);
            continue;
        }

        let prompt = prompt_from_record(&record);
        if !prompt.is_empty() {
            push_exchange(&mut exchanges, &mut current);
            let cleaned = block_text(&prompt, MAX_PROMPT_CHARS);
            current = Some(Exchange {
                user_text: cleaned.clone(),
                timestamp: ts,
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

        let Some(p) = payload(&record) else {
            continue;
        };
        let payload_type = p.get("type").and_then(Value::as_str).unwrap_or("");

        if payload_type == "assistant" {
            if p.get("operationType").and_then(Value::as_str) == Some("Reasoning") {
                continue;
            }
            let text = content_str(p).trim();
            if !text.is_empty() {
                let ex = current.get_or_insert_with(|| Exchange {
                    user_text: String::new(),
                    timestamp: ts,
                    assistant_texts: Vec::new(),
                    tools: Vec::new(),
                });
                ex.assistant_texts
                    .push(block_text(text, MAX_ASSISTANT_CHARS));
                if ex.assistant_texts.len() > MAX_ASSISTANT_BLOCKS {
                    let extra = ex.assistant_texts.len() - MAX_ASSISTANT_BLOCKS;
                    ex.assistant_texts.drain(0..extra);
                }
            }
            continue;
        }

        if payload_type == "tool_call" {
            let name = p
                .get("toolName")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("tool")
                .to_string();
            let args = p.get("args").and_then(Value::as_object);
            let call = ToolCall {
                name: name.clone(),
                detail: tool_detail(args, TEXT_KEYS),
                timestamp: ts,
            };
            let ex = current.get_or_insert_with(|| Exchange {
                user_text: String::new(),
                timestamp: ts,
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            });
            ex.tools.push(call.clone());
            if ex.tools.len() > MAX_TOOLS_PER_EXCHANGE {
                let extra = ex.tools.len() - MAX_TOOLS_PER_EXCHANGE;
                ex.tools.drain(0..extra);
            }
            *tool_counts.entry(name.clone()).or_insert(0) += 1;
            if recent_tools.len() == MAX_RECENT_TOOLS {
                recent_tools.pop_front();
            }
            recent_tools.push_back(call);
            if EDIT_TOOLS.contains(&name.as_str()) {
                let ep = file_path(args, &summary.cwd, FILE_KEYS);
                if !ep.is_empty() {
                    if let Some(count) = edited_counts.get_mut(&ep) {
                        *count += 1;
                    } else {
                        edited_order.push(ep.clone());
                        edited_counts.insert(ep, 1);
                    }
                }
            }
            continue;
        }

        let err = error_text(p);
        if !err.is_empty() {
            let ex = current.get_or_insert_with(|| Exchange {
                user_text: String::new(),
                timestamp: ts,
                assistant_texts: Vec::new(),
                tools: Vec::new(),
            });
            ex.assistant_texts.push(format!("[API error] {err}"));
            if ex.assistant_texts.len() > MAX_ASSISTANT_BLOCKS {
                let extra = ex.assistant_texts.len() - MAX_ASSISTANT_BLOCKS;
                ex.assistant_texts.drain(0..extra);
            }
        }
    }

    push_exchange(&mut exchanges, &mut current);
    if first_prompt.is_empty() {
        first_prompt.clone_from(&last_prompt);
    }
    summary.first_prompt = first_prompt;
    summary.last_prompt = last_prompt;
    summary.started = started;
    summary.updated = updated;

    let start = edited_order.len().saturating_sub(MAX_EDITED_FILES);
    let edited_files = edited_order[start..]
        .iter()
        .map(|p| EditedFile {
            path: p.clone(),
            count: edited_counts.get(p).copied().unwrap_or(1),
        })
        .collect();

    Ok(SessionDetail {
        summary,
        compact_summary,
        todos: Vec::new(),
        exchanges: exchanges.into_iter().collect(),
        edited_files,
        tool_counts,
        recent_tools: recent_tools.into_iter().collect(),
        turn_count,
    })
}

pub(super) fn contains_tokens(summary: &SessionSummary, tokens: &[String]) -> bool {
    let mut remaining: HashSet<String> = tokens
        .iter()
        .map(|t| normalize_text(t))
        .filter(|t| !t.is_empty())
        .collect();
    if remaining.is_empty() {
        return true;
    }
    let messages = summary
        .path
        .parent()
        .map(|p| p.join("messages.jsonl"))
        .unwrap_or_else(|| summary.path.with_file_name("messages.jsonl"));

    for path in [&summary.path, &messages] {
        let Ok(mut file) = File::open(path) else {
            continue;
        };
        let mut overlap: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; 4 * 1024 * 1024];
        while !remaining.is_empty() {
            let Ok(n) = file.read(&mut chunk) else {
                break;
            };
            if n == 0 {
                break;
            }
            let mut combined = Vec::with_capacity(overlap.len() + n);
            combined.extend_from_slice(&overlap);
            combined.extend_from_slice(&chunk[..n]);
            let text = normalize_text(&String::from_utf8_lossy(&combined));
            remaining.retain(|tok| !text.contains(tok.as_str()));
            let keep = combined.len().min(512);
            overlap.clear();
            overlap.extend_from_slice(&combined[combined.len() - keep..]);
        }
        if remaining.is_empty() {
            return true;
        }
    }
    remaining.is_empty()
}
