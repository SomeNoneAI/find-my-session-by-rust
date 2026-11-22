use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

use crate::models::{Exchange, PromptListing, SessionDetail, SessionSummary};
use crate::util::{abbreviate_path, block_text, format_local, normalize_text, one_line};

pub fn json_dump(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "null".to_string())
}

fn cell(value: &str, limit: usize) -> String {
    let text = one_line(value, limit);
    if text.is_empty() {
        "-".to_string()
    } else {
        text
    }
}

pub fn render_harness_tsv(rows: &[Value]) -> String {
    let mut lines = vec!["harness\tstatus\tvariants\tstore\taliases".to_string()];
    for row in rows {
        let name = row.get("name").and_then(Value::as_str).unwrap_or("");
        let status = row.get("status").and_then(Value::as_str).unwrap_or("");
        let variants = row.get("variants").and_then(Value::as_str).unwrap_or("");
        let store = row.get("store").and_then(Value::as_str).unwrap_or("");
        let aliases = row.get("aliases").and_then(Value::as_str).unwrap_or("");
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}",
            cell(name, 0),
            cell(status, 0),
            cell(variants, 0),
            cell(store, 0),
            cell(aliases, 0)
        ));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn render_search_tsv(results: &[SessionSummary], include_archived: bool) -> String {
    if results.is_empty() {
        return if include_archived {
            "no sessions matched\n".to_string()
        } else {
            "no sessions matched (archived sessions are excluded; retry with --include-archived)\n"
                .to_string()
        };
    }
    let mut lines = vec!["ref\tupdated\tcwd\ttitle\tarchived".to_string()];
    for summary in results {
        lines.push(format!(
            "{}\t{}\t{}\t{}\t{}",
            summary.short_ref(),
            format_local(Some(summary.updated)),
            cell(&abbreviate_path(&summary.cwd), 0),
            cell(&summary.title, 100),
            if summary.archived { "yes" } else { "-" }
        ));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn render_stats_text(rows: &[Value]) -> String {
    let mut lines = vec![
        "harness\tsessions\tusage sessions\tinput tokens\toutput tokens\tcost (USD)".to_string(),
    ];
    for row in rows {
        let harness = row.get("harness").and_then(Value::as_str).unwrap_or("");
        let sessions = row.get("sessions").and_then(Value::as_u64).unwrap_or(0);
        let with_usage = row
            .get("sessions_with_usage")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let (tokens_in, tokens_out, cost) = if with_usage == 0 {
            ("-".to_string(), "-".to_string(), "-".to_string())
        } else {
            let ti = row
                .get("tokens_input")
                .and_then(Value::as_u64)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "None".to_string());
            let to = row
                .get("tokens_output")
                .and_then(Value::as_u64)
                .map(|v| v.to_string())
                .unwrap_or_else(|| "None".to_string());
            let c = row
                .get("cost_usd")
                .and_then(Value::as_f64)
                .map(|v| format!("{v:.4}"))
                .unwrap_or_else(|| "-".to_string());
            (ti, to, c)
        };
        lines.push(format!(
            "{harness}\t{sessions}\t{with_usage}\t{tokens_in}\t{tokens_out}\t{cost}"
        ));
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn render_prompts_markdown(listing: &PromptListing, chars: usize) -> String {
    if listing.count_only {
        return format!("{}\n", listing.total);
    }
    let summary = &listing.summary;
    let mut lines = vec![
        format!("# {} user prompts", summary.short_ref()),
        String::new(),
    ];
    if summary.archived {
        lines.push("- archived: yes".to_string());
        lines.push(String::new());
    }
    lines.push(format!(
        "total: {}, returned: {}, order: {}",
        listing.total,
        listing.prompts.len(),
        listing.order.as_str()
    ));
    lines.push(String::new());

    if listing.prompts.is_empty() {
        lines.push(
            if listing.total > 0 {
                "no prompts in this range"
            } else {
                "no user prompts"
            }
            .to_string(),
        );
        let mut out = lines.join("\n");
        out.push('\n');
        return out;
    }

    for (index, prompt) in &listing.prompts {
        if let Some(ts) = prompt.timestamp {
            lines.push(format!("## {} · {}", index, format_local(Some(ts))));
        } else {
            lines.push(format!("## {index}"));
        }
        lines.push(block_text(&prompt.text, chars));
        lines.push(String::new());
    }

    if listing.has_more {
        lines.push(format!(
            "next: --offset {} --limit {}",
            listing.offset + listing.prompts.len(),
            listing.limit
        ));
    }

    while matches!(lines.last(), Some(s) if s.is_empty()) {
        lines.pop();
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn render_prompts_json(listing: &PromptListing, chars: usize) -> String {
    let mut data = listing.to_json_value();
    if chars > 0 {
        if let Some(arr) = data.get_mut("prompts").and_then(Value::as_array_mut) {
            for item in arr {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    let truncated = block_text(text, chars);
                    item["text"] = Value::String(truncated);
                }
            }
        }
    }
    json_dump(&data)
}

fn time_only(local_formatted: &str) -> &str {
    if local_formatted.len() > 11 {
        &local_formatted[11..]
    } else {
        local_formatted
    }
}

fn exchange_tools(exchange: &Exchange) -> String {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for tool in &exchange.tools {
        *counts.entry(tool.name.as_str()).or_insert(0) += 1;
    }
    let mut ordered: Vec<(&str, usize)> = counts.into_iter().collect();
    ordered.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    ordered
        .into_iter()
        .map(|(name, count)| format!("{name} x{count}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn render_show_markdown(
    detail: &SessionDetail,
    messages: usize,
    chars: usize,
    summary_chars: usize,
    include_todos: bool,
    include_tools: bool,
) -> String {
    let summary = &detail.summary;
    let mut lines = vec![format!("# {}", summary.short_ref()), String::new()];

    let harness_line = if summary.variants.is_empty() {
        summary.harness.clone()
    } else {
        format!("{} ({})", summary.harness, summary.variants)
    };
    lines.push(format!("- harness: {harness_line}"));
    if !summary.cwd.is_empty() {
        lines.push(format!("- cwd: `{}`", summary.cwd));
    }
    if !summary.branch.is_empty() {
        lines.push(format!("- branch: `{}`", summary.branch));
    }
    lines.push(format!(
        "- updated: {}",
        format_local(Some(summary.updated))
    ));
    if summary.archived {
        lines.push("- archived: yes".to_string());
    }
    if summary.started.is_some() {
        lines.push(format!("- started: {}", format_local(summary.started)));
    }
    lines.push(format!("- turns: {}", detail.turn_count));
    if !summary.model.is_empty() {
        lines.push(format!("- model: `{}`", summary.model));
    }
    if !summary.version.is_empty() {
        lines.push(format!("- version: `{}`", summary.version));
    }
    lines.push(format!("- source: `{}`", summary.path.to_string_lossy()));
    lines.push(String::new());

    let first_prompt = block_text(&summary.first_prompt, chars);
    let last_prompt = block_text(&summary.last_prompt, chars);
    if !first_prompt.is_empty() {
        lines.push("## Task".to_string());
        lines.push(first_prompt.clone());
        lines.push(String::new());
    }
    if !last_prompt.is_empty() && normalize_text(&last_prompt) != normalize_text(&first_prompt) {
        lines.push("## Latest request".to_string());
        lines.push(last_prompt);
        lines.push(String::new());
    }

    if summary_chars > 0 && !detail.compact_summary.is_empty() {
        lines.push("## Compact summary (latest compaction)".to_string());
        lines.push(block_text(&detail.compact_summary, summary_chars));
        lines.push(String::new());
    }

    if include_todos && !detail.todos.is_empty() {
        let open_statuses: HashSet<&str> = ["pending", "in_progress", "processing", "blocked"]
            .into_iter()
            .collect();
        let open_todos: Vec<_> = detail
            .todos
            .iter()
            .filter(|t| open_statuses.contains(t.status.as_str()))
            .collect();
        let completed: Vec<_> = detail
            .todos
            .iter()
            .filter(|t| !open_statuses.contains(t.status.as_str()))
            .collect();
        lines.push(format!(
            "## Todos ({} open / {} total)",
            open_todos.len(),
            detail.todos.len()
        ));
        if !open_todos.is_empty() {
            for todo in open_todos.iter().take(8) {
                let status = if todo.status.is_empty() {
                    "open"
                } else {
                    &todo.status
                };
                lines.push(format!("- [{status}] {}", todo.subject));
            }
            if open_todos.len() > 8 {
                lines.push(format!("- ... {} more open", open_todos.len() - 8));
            }
        } else {
            let start = completed.len().saturating_sub(5);
            for todo in &completed[start..] {
                lines.push(format!("- [completed] {}", todo.subject));
            }
        }
        lines.push(String::new());
    }

    if messages > 0 && !detail.exchanges.is_empty() {
        let non_empty: Vec<&Exchange> = detail
            .exchanges
            .iter()
            .filter(|e| {
                !e.user_text.is_empty() || !e.assistant_texts.is_empty() || !e.tools.is_empty()
            })
            .collect();
        let start = non_empty.len().saturating_sub(messages);
        let selected = &non_empty[start..];
        if !selected.is_empty() {
            lines.push("## Recent turns".to_string());
            for exchange in selected {
                if !exchange.user_text.is_empty() {
                    if let Some(ts) = exchange.timestamp {
                        lines.push(format!("**User** {}", format_local(Some(ts))));
                    } else {
                        lines.push("**User**".to_string());
                    }
                    lines.push(block_text(&exchange.user_text, chars));
                    lines.push(String::new());
                }
                if let Some(last_assistant) = exchange.assistant_texts.last() {
                    if let Some(ts) = exchange.timestamp {
                        lines.push(format!("**Assistant** {}", format_local(Some(ts))));
                    } else {
                        lines.push("**Assistant**".to_string());
                    }
                    lines.push(block_text(last_assistant, chars));
                    lines.push(String::new());
                }
                if include_tools && !exchange.tools.is_empty() {
                    let tools = exchange_tools(exchange);
                    if !tools.is_empty() {
                        lines.push(format!("Tools: {tools}"));
                        lines.push(String::new());
                    }
                }
            }
            while matches!(lines.last(), Some(s) if s.is_empty()) {
                lines.pop();
            }
            lines.push(String::new());
        }
    }

    if !detail.edited_files.is_empty() {
        lines.push("## Edited files".to_string());
        let start = detail.edited_files.len().saturating_sub(12);
        for item in &detail.edited_files[start..] {
            let count = item.count.max(1);
            let suffix = if count > 1 {
                format!(" (x{count})")
            } else {
                String::new()
            };
            lines.push(format!("- `{}`{suffix}", abbreviate_path(&item.path)));
        }
        if detail.edited_files.len() > 12 {
            lines.push(format!("- ... {} more", detail.edited_files.len() - 12));
        }
        lines.push(String::new());
    }

    if include_tools && !detail.recent_tools.is_empty() {
        lines.push("## Recent tools".to_string());
        let start = detail.recent_tools.len().saturating_sub(5);
        for tool in &detail.recent_tools[start..] {
            let formatted = format_local(tool.timestamp);
            let when = time_only(&formatted);
            let detail_text = if tool.detail.is_empty() {
                String::new()
            } else {
                format!(": {}", tool.detail)
            };
            lines.push(format!("- {when} {}{detail_text}", tool.name));
        }
        lines.push(String::new());
    }

    while matches!(lines.last(), Some(s) if s.is_empty()) {
        lines.pop();
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

pub fn render_show_json(
    detail: &SessionDetail,
    messages: usize,
    chars: usize,
    summary_chars: usize,
    include_todos: bool,
    include_tools: bool,
) -> String {
    let mut data = detail.to_json_value(messages);
    if !include_todos {
        data["todos"] = Value::Array(Vec::new());
    }
    if !include_tools {
        data["recent_tools"] = Value::Array(Vec::new());
        data["tool_counts"] = Value::Object(serde_json::Map::new());
        if let Some(exchanges) = data.get_mut("exchanges").and_then(Value::as_array_mut) {
            for ex in exchanges {
                ex["tools"] = Value::Array(Vec::new());
            }
        }
    }
    if chars > 0 {
        if let Some(exchanges) = data.get_mut("exchanges").and_then(Value::as_array_mut) {
            for ex in exchanges {
                if let Some(user) = ex.get("user").and_then(Value::as_str) {
                    ex["user"] = Value::String(block_text(user, chars));
                }
                if let Some(assistants) = ex.get_mut("assistant").and_then(Value::as_array_mut) {
                    for text in assistants {
                        if let Some(s) = text.as_str() {
                            *text = Value::String(block_text(s, chars));
                        }
                    }
                }
            }
        }
    }
    let compact = if summary_chars > 0 {
        data.get("compact_summary")
            .and_then(Value::as_str)
            .map(|s| block_text(s, summary_chars))
            .unwrap_or_default()
    } else {
        String::new()
    };
    data["compact_summary"] = Value::String(compact);
    json_dump(&data)
}
