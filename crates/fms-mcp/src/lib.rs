//! Model Context Protocol (MCP) stdio server for find-my-session.
//!
//! Speaks newline-delimited JSON-RPC 2.0 on stdin/stdout and exposes the
//! 7 read-only fms tools.

use serde_json::{json, Map, Value};
use std::io::{self, BufRead, Write};

use fms_core::error::FmsError;
use fms_core::limits::{
    LATEST_LIMIT_DEFAULT, SEARCH_LIMIT_DEFAULT, SHOW_CHARS_DEFAULT, SHOW_MESSAGES_DEFAULT,
    SHOW_SUMMARY_CHARS_DEFAULT,
};
use fms_core::models::PromptOrder;
use fms_core::registry::harness_rows;
use fms_core::render::{json_dump, render_prompts_json, render_show_json};
use fms_core::service::{
    doctor, list_prompts, load_session, search_sessions, stats, SearchOptions,
};
use fms_core::VERSION;

pub const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2024-11-05"];
pub const LATEST_PROTOCOL_VERSION: &str = SUPPORTED_PROTOCOL_VERSIONS[0];

pub fn tool_definitions() -> Value {
    json!([
        {
            "name": "harnesses",
            "description": "List supported and planned coding-agent harnesses with their variants, store locations, and aliases.",
            "inputSchema": {"type": "object", "properties": {}}
        },
        {
            "name": "search_sessions",
            "description": "Search sessions across coding-agent stores by fuzzy keywords or metadata filters. Returns session summaries with refs, titles, cwd, and timestamps — never transcript content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Fuzzy keywords; every keyword must match."
                    },
                    "harness": {
                        "type": "string",
                        "description": "Restrict to one harness name or alias."
                    },
                    "cwd": {"type": "string", "description": "Working-directory filter."},
                    "since": {
                        "type": "string",
                        "description": "Only sessions updated since this time (7d, 24h, 2026-10-01)."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Max results; 0 means no limit (default 10)."
                    },
                    "deep": {
                        "type": "boolean",
                        "description": "Also scan full transcripts (slower)."
                    },
                    "include_archived": {"type": "boolean"}
                }
            }
        },
        {
            "name": "latest_session",
            "description": "Return the most recent matching session summary.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "harness": {"type": "string"},
                    "cwd": {"type": "string"},
                    "since": {"type": "string"}
                }
            }
        },
        {
            "name": "show_session",
            "description": "Low-token handoff digest for one session: task, latest request, compaction summary, todos, recent turns, and tools.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ref": {
                        "type": "string",
                        "description": "Session ref (harness:prefix) or transcript path."
                    },
                    "messages": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Recent user/assistant turns to include (default 2)."
                    },
                    "chars": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Max characters per message block (default 600, 0 means unlimited)."
                    }
                },
                "required": ["ref"]
            }
        },
        {
            "name": "session_prompts",
            "description": "List every human-authored prompt in one session, with count and paging; excludes tool results, sidechains, and injected content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "ref": {"type": "string"},
                    "limit": {"type": "integer", "minimum": 0},
                    "offset": {"type": "integer", "minimum": 0},
                    "order": {"type": "string", "enum": ["oldest", "newest"]},
                    "chars": {"type": "integer", "minimum": 0}
                },
                "required": ["ref"]
            }
        },
        {
            "name": "usage_stats",
            "description": "Per-harness token and cost totals from the usage data the harness apps themselves record; null totals mean not recorded.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "harness": {"type": "string"},
                    "cwd": {"type": "string"},
                    "since": {"type": "string"},
                    "include_archived": {"type": "boolean"}
                }
            }
        },
        {
            "name": "doctor",
            "description": "Diagnose store readability per harness without reading session content: candidate/readable/skipped counts and sanitized issues.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "harness": {"type": "string"},
                    "fingerprint": {
                        "type": "boolean",
                        "description": "Add the content-free shape summary per store."
                    }
                }
            }
        }
    ])
}

fn text_result(text: String) -> Value {
    json!({"content": [{"type": "text", "text": text}]})
}

fn error_result(message: String) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

fn error_response(request_id: Value, code: i64, message: impl Into<String>) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "error": {"code": code, "message": message.into()},
    })
}

fn harness_arg(args: &Map<String, Value>) -> Option<Vec<String>> {
    args.get("harness")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| vec![s.to_string()])
}

fn string_arg(args: &Map<String, Value>, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn usize_arg(args: &Map<String, Value>, key: &str) -> Option<usize> {
    args.get(key).and_then(Value::as_u64).map(|v| v as usize)
}

fn bool_arg(args: &Map<String, Value>, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

enum ToolCallOutcome {
    Ok(Value),
    UnknownTool,
}

fn call_tool(name: &str, args: &Map<String, Value>) -> ToolCallOutcome {
    let result: Result<String, FmsError> = match name {
        "harnesses" => Ok(json_dump(&Value::Array(harness_rows()))),
        "search_sessions" => {
            let query = args
                .get("query")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let opts = SearchOptions {
                query,
                harness: harness_arg(args),
                cwd: string_arg(args, "cwd"),
                since: string_arg(args, "since"),
                limit: usize_arg(args, "limit").unwrap_or(SEARCH_LIMIT_DEFAULT),
                deep: bool_arg(args, "deep"),
                include_archived: bool_arg(args, "include_archived"),
                latest: false,
                timeout_secs: 0.0,
            };
            search_sessions(&opts, None).map(|out| {
                let arr: Vec<Value> = out.results.iter().map(|s| s.to_json_value()).collect();
                json_dump(&Value::Array(arr))
            })
        }
        "latest_session" => {
            let opts = SearchOptions {
                query: Vec::new(),
                harness: harness_arg(args),
                cwd: string_arg(args, "cwd"),
                since: string_arg(args, "since"),
                limit: LATEST_LIMIT_DEFAULT,
                deep: false,
                include_archived: false,
                latest: true,
                timeout_secs: 0.0,
            };
            search_sessions(&opts, None).map(|out| {
                let val = out
                    .results
                    .first()
                    .map(|s| s.to_json_value())
                    .unwrap_or(Value::Null);
                json_dump(&val)
            })
        }
        "show_session" => match string_arg(args, "ref") {
            None => Err(FmsError::User("missing required argument: ref".to_string())),
            Some(ref_str) => {
                let h = harness_arg(args);
                let messages = usize_arg(args, "messages").unwrap_or(SHOW_MESSAGES_DEFAULT);
                let chars = usize_arg(args, "chars").unwrap_or(SHOW_CHARS_DEFAULT);
                load_session(&ref_str, h.as_deref()).map(|detail| {
                    render_show_json(
                        &detail,
                        messages,
                        chars,
                        SHOW_SUMMARY_CHARS_DEFAULT,
                        true,
                        true,
                    )
                })
            }
        },
        "session_prompts" => match string_arg(args, "ref") {
            None => Err(FmsError::User("missing required argument: ref".to_string())),
            Some(ref_str) => {
                let h = harness_arg(args);
                let offset = usize_arg(args, "offset").unwrap_or(0);
                let limit = usize_arg(args, "limit").unwrap_or(0);
                let chars = usize_arg(args, "chars").unwrap_or(0);
                let order = match string_arg(args, "order").as_deref() {
                    Some("newest") => PromptOrder::Newest,
                    _ => PromptOrder::Oldest,
                };
                list_prompts(&ref_str, h.as_deref(), offset, limit, order, false)
                    .map(|listing| render_prompts_json(&listing, chars))
            }
        },
        "usage_stats" => {
            let h = harness_arg(args);
            let cwd = string_arg(args, "cwd");
            let since = string_arg(args, "since");
            let include_archived = bool_arg(args, "include_archived");
            stats(
                h.as_deref(),
                cwd.as_deref(),
                since.as_deref(),
                include_archived,
            )
            .map(|rows| json_dump(&Value::Array(rows)))
        }
        "doctor" => {
            let h = harness_arg(args);
            let fp = bool_arg(args, "fingerprint");
            doctor(h.as_deref(), fp).map(|payload| json_dump(&payload))
        }
        _ => return ToolCallOutcome::UnknownTool,
    };

    match result {
        Ok(text) => ToolCallOutcome::Ok(text_result(text)),
        Err(err) => ToolCallOutcome::Ok(error_result(err.to_string())),
    }
}

pub fn handle_message(message: Value) -> Option<Value> {
    let Some(obj) = message.as_object() else {
        return Some(error_response(Value::Null, -32600, "Invalid request"));
    };

    let request_id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        return request_id.map(|id| error_response(id, -32600, "Invalid request"));
    };

    let empty_params = Map::new();
    let params = obj
        .get("params")
        .and_then(Value::as_object)
        .unwrap_or(&empty_params);

    match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("");
            let negotiated = if SUPPORTED_PROTOCOL_VERSIONS.contains(&requested) {
                requested
            } else {
                LATEST_PROTOCOL_VERSION
            };
            Some(json!({
                "jsonrpc": "2.0",
                "id": request_id.unwrap_or(Value::Null),
                "result": {
                    "protocolVersion": negotiated,
                    "capabilities": {"tools": {}},
                    "serverInfo": {
                        "name": "find-my-session",
                        "version": VERSION,
                    }
                }
            }))
        }
        "ping" => Some(json!({
            "jsonrpc": "2.0",
            "id": request_id.unwrap_or(Value::Null),
            "result": {}
        })),
        "tools/list" => Some(json!({
            "jsonrpc": "2.0",
            "id": request_id.unwrap_or(Value::Null),
            "result": {"tools": tool_definitions()}
        })),
        "tools/call" => {
            let tool_name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let empty_args = Map::new();
            let arguments = params
                .get("arguments")
                .and_then(Value::as_object)
                .unwrap_or(&empty_args);
            let id = request_id.unwrap_or(Value::Null);
            match call_tool(tool_name, arguments) {
                ToolCallOutcome::Ok(res) => Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": res
                })),
                ToolCallOutcome::UnknownTool => Some(error_response(
                    id,
                    -32602,
                    format!("Unknown tool: {tool_name}"),
                )),
            }
        }
        _ => request_id.map(|id| error_response(id, -32601, format!("Method not found: {method}"))),
    }
}

pub fn serve<R: BufRead, W: Write>(reader: R, mut writer: W) -> io::Result<()> {
    for line_res in reader.lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<Value>(trimmed) {
            Ok(msg) => handle_message(msg),
            Err(_) => Some(error_response(Value::Null, -32700, "Parse error")),
        };
        if let Some(resp) = response {
            writeln!(writer, "{}", serde_json::to_string(&resp).unwrap())?;
            writer.flush()?;
        }
    }
    Ok(())
}

pub fn serve_stdio() -> io::Result<()> {
    let stdin = io::stdin();
    let stdout = io::stdout();
    serve(stdin.lock(), stdout.lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn negotiates_protocol_version_and_lists_seven_tools() {
        let init = handle_message(json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2024-11-05"}
        }))
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2024-11-05");

        let fallback = handle_message(json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "initialize",
            "params": {"protocolVersion": "1999-01-01"}
        }))
        .unwrap();
        assert_eq!(
            fallback["result"]["protocolVersion"],
            LATEST_PROTOCOL_VERSION
        );

        let list = handle_message(json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/list"
        }))
        .unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 7);
    }

    #[test]
    fn notifications_return_none_and_unknown_tool_returns_32602() {
        assert!(handle_message(json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized"
        }))
        .is_none());

        let err = handle_message(json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "nonexistent", "arguments": {}}
        }))
        .unwrap();
        assert_eq!(err["error"]["code"], -32602);
    }
}
