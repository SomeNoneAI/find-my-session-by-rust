use super::loader::{MAX_EDITED_FILES, MAX_EXCHANGES, MAX_RECENT_TOOLS, MAX_TOOLS_PER_EXCHANGE};
use super::parser::{prompt_from_record, prompt_from_text};
use super::store::HOME_ENV;
use super::ClaudeCodeAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::{home_dir, to_iso};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct RestoreEnv {
    key: &'static str,
    prev: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match self.prev.as_deref() {
            Some(value) => set_env_var(self.key, value),
            None => unset_env_var(self.key),
        }
    }
}

fn set_env_var(key: &str, value: &str) {
    // SAFETY: `ENV_LOCK` serializes all tests touching FMS_CLAUDE_HOME.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env_var(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn with_env<T>(value: Option<&str>, body: impl FnOnce(&ClaudeCodeAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap();
    let prev = std::env::var(HOME_ENV).ok();
    match value {
        Some(value) => set_env_var(HOME_ENV, value),
        None => unset_env_var(HOME_ENV),
    }
    let _restore = RestoreEnv {
        key: HOME_ENV,
        prev,
    };
    body(&ClaudeCodeAdapter)
}

fn write_jsonl(path: &Path, records: &[Value]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut body = String::new();
    for record in records {
        body.push_str(&serde_json::to_string(record).unwrap());
        body.push('\n');
    }
    std::fs::write(path, body).unwrap();
}

fn set_mtime(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn user_line(text: &str, ts: &str, uuid: &str) -> Value {
    json!({
        "type": "user",
        "uuid": uuid,
        "timestamp": ts,
        "sessionId": "sess-1111-aaaa",
        "cwd": "/proj",
        "gitBranch": "main",
        "version": "0.0.1",
        "entrypoint": "cli",
        "message": {"role": "user", "content": text}
    })
}

fn iso(value: Option<DateTime<Utc>>) -> Option<String> {
    to_iso(value)
}

#[test]
fn registry_lists_claude_code_as_ready() {
    let adapter = lookup_harness("claude").unwrap();
    assert_eq!(adapter.name(), "claude-code");
    assert_eq!(lookup_harness("claude-code").unwrap().name(), "claude-code");
    assert_eq!(adapter.aliases(), ["claude", "claude-code"]);
    assert_eq!(adapter.variants(), "cli, ide");
    assert_eq!(adapter.store_hint(), "~/.claude");

    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "claude-code")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "claude, claude-code");
    assert_eq!(matched[0]["variants"], "cli, ide");
    assert_eq!(matched[0]["store"], "~/.claude");

    let Err(err) = lookup_harness("cline-vscode") else {
        panic!("cline-vscode should stay planned");
    };
    let planned = err.to_string();
    assert!(planned.contains("planned but not implemented"));
    assert!(planned.contains("claude-code"));
}

#[test]
fn home_respects_override_tilde_and_empty_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("claude-home");
    with_env(Some(home.to_str().unwrap()), |adapter| {
        assert_eq!(adapter.home(), home);
    });
    with_env(Some("~/fms-claude-unit"), |adapter| {
        let expected = home_dir().unwrap().join("fms-claude-unit");
        assert_eq!(adapter.home(), expected);
    });
    with_env(Some(""), |adapter| {
        assert_eq!(adapter.home(), home_dir().unwrap().join(".claude"));
    });
    with_env(None, |adapter| {
        assert_eq!(adapter.home(), home_dir().unwrap().join(".claude"));
    });
}

#[test]
fn lists_project_transcripts_and_skips_agents_index_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let newer = home.join("projects/slug-new/sess-new.jsonl");
    let older = home.join("projects/slug-old/sess-old.jsonl");
    write_jsonl(&newer, &[user_line("newer", "2026-05-02T00:00:00Z", "n")]);
    write_jsonl(&older, &[user_line("older", "2026-05-01T00:00:00Z", "o")]);
    write_jsonl(
        &home.join("projects/slug-new/agent-decoy.jsonl"),
        &[user_line("decoy", "2026-05-03T00:00:00Z", "d")],
    );
    write_jsonl(
        &home.join("projects/slug-new/sess-new/subagents/agent-sub.jsonl"),
        &[user_line("sub", "2026-05-03T00:00:00Z", "s")],
    );
    let notes = home.join("projects/subagents/notes.jsonl");
    write_jsonl(
        &notes,
        &[user_line("shallow subagent", "2026-05-03T00:00:00Z", "h")],
    );
    std::fs::write(
        home.join("projects/slug-new/sessions-index.json"),
        "{\"entries\":[{\"firstPrompt\":\"Stale index title\"}]}",
    )
    .unwrap();
    write_jsonl(
        &home.join("history.jsonl"),
        &[json!({"display": "history prompt", "sessionId": "sess-new"})],
    );
    set_mtime(&newer, 3_000);
    set_mtime(&older, 1_000);
    set_mtime(&notes, 500);

    with_env(Some(home.to_str().unwrap()), |adapter| {
        let paths = adapter.iter_session_paths().unwrap();
        let names: Vec<_> = paths
            .iter()
            .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec![
                "sess-new".to_string(),
                "sess-old".to_string(),
                "notes".to_string()
            ]
        );
        assert!(!names.iter().any(|name| name.starts_with("agent-")));
        assert!(!names.iter().any(|name| name.contains("history")));

        let err = match adapter.summarize(&home.join("projects/slug-new/agent-decoy.jsonl")) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("agent transcripts are not sessions"),
        };
        assert!(err.contains("not a resumable session"));
        let shallow = match adapter.summarize(&home.join("projects/subagents/notes.jsonl")) {
            Err(err) => err.to_string(),
            Ok(_) => panic!("a parent named subagents is not a session"),
        };
        assert!(shallow.contains("not a resumable session"));

        let mut summary = adapter.summarize(&newer).unwrap();
        summary.path = home.join("projects/slug-new/sess-new/subagents/agent-sub.jsonl");
        assert_eq!(adapter.iter_prompts(&summary).unwrap().count(), 0);
    });
}

#[test]
fn summarize_uses_titles_markers_and_trimmed_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("sess.jsonl");
    write_jsonl(
        &path,
        &[
            json!({"type":"attachment","timestamp":"not-a-date","cwd":" /proj/alpha ","sessionId":"old-id"}),
            user_line("Please refactor the digest", "2026-04-01T00:00:00Z", "u1"),
            json!({
                "type": "assistant",
                "timestamp": "2026-04-01T00:02:00Z",
                "message": {"role": "assistant", "model": "  old-model  ", "content": "ok"}
            }),
            json!({"type":"ai-title","aiTitle":"Real title","timestamp":"2026-04-01T00:03:00Z"}),
            json!({"type":"ai-title","aiTitle":"   ","timestamp":"2026-04-01T00:04:00Z"}),
            json!({"type":"ai-title","aiTitle":"hi","timestamp":"2026-04-01T00:05:00Z"}),
            json!({
                "type": "user",
                "timestamp": "2026-04-01T00:06:00Z",
                "sessionId": "new-id",
                "cwd": " /proj/beta ",
                "gitBranch": "feature",
                "version": " 9 ",
                "entrypoint": "claude-vscode",
                "message": {"role": "user", "content": [{"type": "tool_result", "content": "nope"}]}
            }),
            json!({"type":"last-prompt","lastPrompt":"/review"}),
            json!({"type":"last-prompt","lastPrompt":"Check the layout"}),
        ],
    );
    let summary = ClaudeCodeAdapter.summarize(&path).unwrap();
    assert_eq!(summary.session_id, "new-id");
    assert_eq!(summary.title, "hi");
    assert_eq!(summary.first_prompt, "Please refactor the digest");
    assert_eq!(summary.last_prompt, "Please refactor the digest");
    assert_eq!(summary.cwd, "/proj/beta");
    assert_eq!(summary.branch, "feature");
    assert_eq!(summary.version, "9");
    assert_eq!(summary.entrypoint, "claude-vscode");
    assert_eq!(summary.model, "old-model");
    assert_eq!(
        iso(summary.started).as_deref(),
        Some("2026-04-01T00:00:00Z")
    );
    assert_eq!(
        iso(Some(summary.updated)).as_deref(),
        Some("2026-04-01T00:06:00Z")
    );
    assert!(!summary.archived);
    assert_eq!(summary.variants, "cli, ide");
    assert!(summary.size_bytes > 0);
    let argv = ClaudeCodeAdapter.resume_argv(&summary).unwrap();
    assert_eq!(argv, vec!["claude", "--resume", "new-id"]);

    let detail = with_env(Some(tmp.path().to_str().unwrap()), |adapter| {
        adapter.load(&summary).unwrap()
    });
    assert_eq!(detail.summary.cwd, " /proj/beta ");
    assert_eq!(detail.summary.version, " 9 ");
    assert_eq!(detail.turn_count, 1);
}

#[test]
fn generic_title_falls_back_and_long_cjk_prompt_is_cut_on_chars() {
    let tmp = tempfile::tempdir().unwrap();
    let generic = tmp.path().join("generic.jsonl");
    write_jsonl(
        &generic,
        &[
            json!({"type":"ai-title","aiTitle":"继续"}),
            user_line("继续", "2026-04-02T00:00:00Z", "g1"),
            user_line("Draft the migration notes", "2026-04-02T00:01:00Z", "g2"),
        ],
    );
    let summary = ClaudeCodeAdapter.summarize(&generic).unwrap();
    assert_eq!(summary.title, "Draft the migration notes");
    assert_eq!(summary.last_prompt, "Draft the migration notes");
    assert_eq!(summary.first_prompt, "继续");

    let long = "字".repeat(120);
    let wide = tmp.path().join("wide.jsonl");
    write_jsonl(&wide, &[user_line(&long, "2026-04-02T01:00:00Z", "w")]);
    let summary = ClaudeCodeAdapter.summarize(&wide).unwrap();
    assert_eq!(summary.first_prompt.chars().count(), 120);
    assert_eq!(summary.title.chars().count(), 100);
    assert!(summary.title.ends_with('…'));
    assert!(summary.title.chars().all(|ch| ch == '字' || ch == '…'));
}

#[test]
fn unreadable_transcripts_fail_and_marker_fills_a_promptless_file() {
    let tmp = tempfile::tempdir().unwrap();
    let empty = tmp.path().join("empty.jsonl");
    std::fs::write(&empty, "").unwrap();
    let err = match ClaudeCodeAdapter.summarize(&empty) {
        Err(err) => err.to_string(),
        Ok(_) => panic!("an empty transcript should fail"),
    };
    assert!(err.contains("cannot read Claude Code transcript"));

    let garbage = tmp.path().join("bad.jsonl");
    std::fs::write(&garbage, "not-json\n[1, 2]\n").unwrap();
    assert!(ClaudeCodeAdapter.summarize(&garbage).is_err());

    let marked = tmp.path().join("marked.jsonl");
    write_jsonl(
        &marked,
        &[
            json!({
                "type": "user",
                "timestamp": "2026-04-03T00:00:00Z",
                "sessionId": "marked-id",
                "message": {"role": "user", "content": [{"type": "tool_result", "content": "x"}]}
            }),
            json!({"type":"last-prompt","lastPrompt":"Recovered from the marker"}),
        ],
    );
    let summary = ClaudeCodeAdapter.summarize(&marked).unwrap();
    assert_eq!(summary.first_prompt, "Recovered from the marker");
    assert_eq!(summary.last_prompt, "Recovered from the marker");
    assert_eq!(summary.title, "Recovered from the marker");
    assert_eq!(ClaudeCodeAdapter.iter_prompts(&summary).unwrap().count(), 0);
}

#[test]
fn prompt_filters_drop_injected_text_and_truthy_flags() {
    assert_eq!(
        prompt_from_text("<system-reminder>\nsecret\n</system-reminder>\nPlease refactor"),
        "Please refactor"
    );
    assert_eq!(
        prompt_from_text(
            "<system-reminder>a</system-reminder> keep <system-reminder>b</system-reminder>"
        ),
        "keep"
    );
    assert_eq!(
        prompt_from_text("<user-prompt-submit-hook>hook</user-prompt-submit-hook>\nNext"),
        "Next"
    );
    assert_eq!(
        prompt_from_text(
            "<system-reminder><task-notification></task-notification></system-reminder> hello"
        ),
        ""
    );
    assert_eq!(
        prompt_from_text("<TASK-NOTIFICATION>done</TASK-NOTIFICATION>"),
        ""
    );
    assert_eq!(prompt_from_text("<bash-input>git status</bash-input>"), "");
    assert_eq!(prompt_from_text("Caveat: local command output"), "");
    assert_eq!(prompt_from_text("A caveat: kept"), "A caveat: kept");
    assert_eq!(
        prompt_from_text(
            "This session is being continued from a previous conversation with more text"
        ),
        ""
    );
    assert_eq!(
        prompt_from_text("Hello. This session is being continued from a previous conversation"),
        "Hello. This session is being continued from a previous conversation"
    );
    assert_eq!(prompt_from_text("/review"), "");
    assert_eq!(prompt_from_text("please /review"), "please /review");
    assert_eq!(
        prompt_from_text("[Request interrupted by user for tool use]"),
        ""
    );
    assert_eq!(
        prompt_from_text("see [Request interrupted by user]"),
        "see [Request interrupted by user]"
    );

    let kept = prompt_from_record(
        &json!({
            "type": "user",
            "message": {"role": "user", "content": [
                {"type": "image", "source": {"type": "base64", "data": "AAAA"}},
                {"type": "text", "text": "  Inspect the screenshot  "}
            ]}
        })
        .as_object()
        .unwrap()
        .clone(),
    );
    assert_eq!(kept, "Inspect the screenshot");

    let cases = [
        json!({"type":"assistant","message":{"role":"assistant","content":"nope"}}),
        json!({"type":"user","isMeta":true,"message":{"role":"user","content":"meta"}}),
        json!({"type":"user","isSidechain":"false","message":{"role":"user","content":"string flag"}}),
        json!({"type":"user","isSidechain":false,"isMeta":0,"message":{"role":"user","content":"zero is false"}}),
        json!({"type":"user","toolUseResult":false,"message":{"role":"user","content":"false result"}}),
        json!({"type":"user","toolUseResult":null,"message":{"role":"user","content":"null result"}}),
        json!({"type":"user","message":{"role":"assistant","content":"wrong role"}}),
        json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","content":"x"},{"type":"text","text":"also"}]}}),
    ];
    let texts: Vec<_> = cases
        .iter()
        .map(|value| prompt_from_record(value.as_object().unwrap()))
        .collect();
    assert_eq!(texts[0], "");
    assert_eq!(texts[1], "");
    assert_eq!(texts[2], "");
    assert_eq!(texts[3], "zero is false");
    assert_eq!(texts[4], "");
    assert_eq!(texts[5], "null result");
    assert_eq!(texts[6], "");
    assert_eq!(texts[7], "");
}

#[test]
fn iter_prompts_dedups_by_uuid_while_load_counts_each_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("dup.jsonl");
    write_jsonl(
        &path,
        &[
            user_line("/review", "2026-06-01T00:00:00Z", "same"),
            user_line("kept after slash twin", "2026-06-01T00:01:00Z", "same"),
            user_line("once", "2026-06-01T00:02:00Z", "dup"),
            user_line("twice", "2026-06-01T00:03:00Z", "dup"),
        ],
    );
    let summary = ClaudeCodeAdapter.summarize(&path).unwrap();
    let prompts: Vec<_> = ClaudeCodeAdapter
        .iter_prompts(&summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect();
    assert_eq!(
        prompts,
        vec!["kept after slash twin".to_string(), "once".to_string()]
    );

    let detail = with_env(Some(tmp.path().to_str().unwrap()), |adapter| {
        adapter.load(&summary).unwrap()
    });
    assert_eq!(detail.turn_count, 3);
    assert_eq!(detail.summary.last_prompt, "twice");
}

#[test]
fn load_todos_prefer_the_newest_file_and_fall_back_on_corrupt_input() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let session_id = "todo-session";
    let path = home.join(format!("projects/slug/{session_id}.jsonl"));
    write_jsonl(
        &path,
        &[
            user_line("Do the work", "2026-07-01T00:00:00Z", "u"),
            json!({
                "type": "assistant",
                "timestamp": "2026-07-01T00:01:00Z",
                "sessionId": session_id,
                "cwd": "/proj",
                "message": {
                    "role": "assistant",
                    "model": "m",
                    "content": [{
                        "type": "tool_use",
                        "name": "TodoWrite",
                        "input": {"todos": [{"content": "from transcript", "status": "pending"}]}
                    }]
                }
            }),
        ],
    );
    with_env(Some(home.to_str().unwrap()), |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        let id = summary.session_id.clone();
        let todos_dir = home.join("todos");
        std::fs::create_dir_all(&todos_dir).unwrap();
        let older = todos_dir.join(format!("{id}-agent-old.json"));
        let newer = todos_dir.join(format!("{id}-agent-new.json"));
        std::fs::write(
            &older,
            serde_json::to_string(&json!([{"content":"old","status":"pending"}])).unwrap(),
        )
        .unwrap();
        std::fs::write(
            &newer,
            serde_json::to_string(&json!({
                "todos": [
                    {"content": "Ship it", "status": "done"},
                    {"content": "", "activeForm": "Updating docs", "status": "in_progress"},
                    {"subject": "From subject", "status": "pending"},
                    "skip-me",
                    {"content": "   ", "status": "pending"}
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        set_mtime(&older, 1_000);
        set_mtime(&newer, 2_000);
        let detail = adapter.load(&summary).unwrap();
        let rendered = detail
            .todos
            .iter()
            .map(|todo| format!("{}:{}", todo.subject, todo.status))
            .collect::<Vec<_>>();
        assert_eq!(
            rendered,
            vec![
                "Ship it:completed".to_string(),
                "Updating docs:in_progress".to_string(),
                "From subject:pending".to_string(),
            ]
        );
        let todo_json = serde_json::to_value(&detail.todos).unwrap();
        assert!(todo_json[0].get("id").is_none());
        assert!(todo_json[0].get("description").is_none());
        assert_eq!(todo_json[0]["subject"], "Ship it");

        std::fs::write(&newer, b"\xff\xfe not utf-8").unwrap();
        let fallback = adapter.load(&summary).unwrap();
        assert_eq!(fallback.todos[0].subject, "from transcript");

        std::fs::write(&newer, "not-json").unwrap();
        let fallback = adapter.load(&summary).unwrap();
        assert_eq!(fallback.todos[0].subject, "from transcript");

        std::fs::write(&newer, "[]").unwrap();
        let empty = adapter.load(&summary).unwrap();
        assert!(empty.todos.is_empty());
    });
}

#[test]
fn compaction_keeps_the_latest_summary_and_skips_it_as_a_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let path = home.join("projects/slug/compact.jsonl");
    let compact_text = "<system-reminder>secret</system-reminder>\nKept summary";
    write_jsonl(
        &path,
        &[
            user_line("Plan the migration.", "2026-08-01T00:00:00Z", "c1"),
            json!({"type":"summary","summary":"early summary"}),
            json!({"type":"system","subtype":"compact_boundary","summary":"ignored system","timestamp":"2026-08-01T00:01:00Z"}),
            json!({
                "type": "user",
                "isCompactSummary": true,
                "timestamp": "2026-08-01T00:02:00Z",
                "uuid": "c2",
                "message": {"role": "user", "content": compact_text}
            }),
            user_line("Continue after compaction.", "2026-08-01T00:03:00Z", "c3"),
        ],
    );
    with_env(Some(home.to_str().unwrap()), |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.compact_summary, compact_text);
        assert_eq!(detail.turn_count, 2);
        let prompts: Vec<_> = adapter
            .iter_prompts(&summary)
            .unwrap()
            .map(|p| p.text)
            .collect();
        assert_eq!(
            prompts,
            vec![
                "Plan the migration.".to_string(),
                "Continue after compaction.".to_string()
            ]
        );
    });

    let reversed = home.join("projects/slug/reversed.jsonl");
    write_jsonl(
        &reversed,
        &[
            user_line("Plan.", "2026-08-02T00:00:00Z", "r1"),
            json!({
                "type": "user",
                "isCompactSummary": true,
                "uuid": "r2",
                "message": {"role": "user", "content": "user summary"}
            }),
            json!({"type":"summary","summary":"record summary wins"}),
        ],
    );
    with_env(Some(home.to_str().unwrap()), |adapter| {
        let summary = adapter.summarize(&reversed).unwrap();
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.compact_summary, "record summary wins");
        assert_eq!(detail.turn_count, 1);
    });
}

#[test]
fn load_bounds_exchanges_tools_and_edited_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let path = home.join("projects/slug/caps.jsonl");
    let mut tools = Vec::new();
    for index in 0..31 {
        tools.push(json!({
            "type": "tool_use",
            "name": "Write",
            "input": {"file_path": format!("/files/{index}"), "content": "x"}
        }));
    }
    tools.push(json!({
        "type": "tool_use",
        "name": "Edit",
        "input": {"path": "src/main.rs"}
    }));
    tools.push(json!({
        "type": "tool_use",
        "name": "Edit",
        "input": {"path": "../outside.txt"}
    }));
    tools.push(json!({
        "type": "server_tool_use",
        "name": " WebSearch ",
        "input": {"query": "handoff"}
    }));
    let mut records = vec![
        json!({
            "type": "user",
            "uuid": "cap-user",
            "timestamp": "2026-09-01T00:00:00Z",
            "sessionId": "caps",
            "cwd": "/proj/",
            "message": {"role": "user", "content": "Edit things"}
        }),
        json!({
            "type": "assistant",
            "timestamp": "2026-09-01T00:01:00Z",
            "isSidechain": true,
            "message": {"role": "assistant", "model": "side-model", "content": "hidden"}
        }),
    ];
    for text in ["a", "b", "c", "d"] {
        records.push(json!({
            "type": "assistant",
            "timestamp": "2026-09-01T00:02:00Z",
            "message": {"role": "assistant", "model": "main-model", "content": text}
        }));
    }
    records.push(json!({
        "type": "assistant",
        "timestamp": "2026-09-01T00:03:00Z",
        "message": {"role": "assistant", "model": "main-model", "content": tools}
    }));

    write_jsonl(&path, &records);
    with_env(Some(home.to_str().unwrap()), |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.summary.model, "main-model");
        assert_eq!(detail.exchanges.len(), 1);
        assert_eq!(detail.exchanges[0].assistant_texts, vec!["b", "c", "d"]);
        assert_eq!(detail.exchanges[0].tools.len(), MAX_TOOLS_PER_EXCHANGE);
        assert_eq!(detail.tool_counts.get("Write"), Some(&31));
        assert_eq!(detail.tool_counts.get("Edit"), Some(&2));
        assert_eq!(detail.tool_counts.get("WebSearch"), Some(&1));
        assert_eq!(detail.recent_tools.len(), MAX_RECENT_TOOLS);
        assert_eq!(detail.recent_tools.last().unwrap().name, "WebSearch");
        assert_eq!(detail.recent_tools.last().unwrap().detail, "handoff");
        assert_eq!(detail.edited_files.len(), MAX_EDITED_FILES);
        assert_eq!(detail.edited_files[0].path, "/files/3");
        assert!(detail
            .edited_files
            .iter()
            .any(|file| file.path == "/proj/src/main.rs"));
        assert!(detail
            .edited_files
            .iter()
            .any(|file| file.path == "/proj/../outside.txt"));
        assert!(!detail.exchanges[0]
            .assistant_texts
            .iter()
            .any(|text| text == "hidden"));
    });

    let many = home.join("projects/slug/many.jsonl");
    let prompts: Vec<_> = (0..51)
        .map(|index| {
            user_line(
                &format!("Prompt number {index}"),
                "2026-09-02T00:00:00Z",
                &format!("p{index}"),
            )
        })
        .collect();
    write_jsonl(&many, &prompts);
    with_env(Some(home.to_str().unwrap()), |adapter| {
        let summary = adapter.summarize(&many).unwrap();
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 51);
        assert_eq!(detail.exchanges.len(), MAX_EXCHANGES);
        assert_eq!(detail.exchanges[0].user_text, "Prompt number 1");
        assert_eq!(
            detail.exchanges.last().unwrap().user_text,
            "Prompt number 50"
        );
        assert_eq!(detail.summary.first_prompt, "Prompt number 0");
        assert_eq!(detail.summary.last_prompt, "Prompt number 50");
    });
}

#[test]
fn usage_summary_sums_assistant_tokens_including_sidechain() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("usage.jsonl");
    write_jsonl(
        &path,
        &[
            user_line("hi", "2026-10-01T00:00:00Z", "u"),
            json!({
                "type": "user",
                "message": {"role": "user", "content": "no", "usage": {"input_tokens": 999}}
            }),
            json!({
                "type": "assistant",
                "message": {"role": "assistant", "content": "a", "usage": {
                    "input_tokens": 1200, "output_tokens": 300, "cache_read_input_tokens": 400
                }}
            }),
            json!("not-an-object"),
            json!({
                "type": "assistant",
                "isSidechain": true,
                "message": {"role": "assistant", "content": "side", "usage": {
                    "input_tokens": 5, "output_tokens": 6, "cache_read_input_tokens": 7
                }}
            }),
            json!({
                "type": "assistant",
                "message": {"role": "assistant", "content": "b", "usage": {
                    "input_tokens": true, "output_tokens": 8, "cache_creation_input_tokens": 50
                }}
            }),
        ],
    );
    let summary = ClaudeCodeAdapter.summarize(&path).unwrap();
    let usage = ClaudeCodeAdapter.usage_summary(&summary).unwrap().unwrap();
    assert_eq!(usage.tokens_input, Some(1205));
    assert_eq!(usage.tokens_output, Some(314));
    assert_eq!(usage.tokens_cache_read, Some(407));
    assert!(usage.cost.is_none());

    summary_path_missing(&summary);
}

fn summary_path_missing(summary: &SessionSummary) {
    let mut missing = summary.clone();
    missing.path = summary.path.with_file_name("missing.jsonl");
    assert!(ClaudeCodeAdapter.usage_summary(&missing).unwrap().is_none());
}

#[test]
fn corrupt_utf8_lines_are_skipped_and_deep_search_ignores_side_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let path = home.join("projects/slug/messy.jsonl");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut bytes = Vec::new();
    bytes.extend(
        serde_json::to_string(&user_line("first prompt", "2026-11-01T00:00:00Z", "a"))
            .unwrap()
            .into_bytes(),
    );
    bytes.extend(b"\n\xff\xfe broken line\n[1,2,3]\n");
    bytes.extend(
        serde_json::to_string(&user_line("second prompt", "2026-11-01T00:01:00Z", "b"))
            .unwrap()
            .into_bytes(),
    );
    bytes.push(b'\n');
    bytes.extend(
        serde_json::to_string(&json!({
            "type": "assistant",
            "timestamp": "2026-11-01T00:02:00Z",
            "message": {"role": "assistant", "content": "deep-only-needle lives here"}
        }))
        .unwrap()
        .into_bytes(),
    );
    bytes.push(b'\n');
    std::fs::write(&path, bytes).unwrap();
    write_jsonl(
        &home.join("projects/slug/sess/subagents/agent-sub.jsonl"),
        &[user_line("subagent-needle", "2026-11-01T00:03:00Z", "s")],
    );
    std::fs::create_dir_all(home.join("projects/slug")).unwrap();
    std::fs::write(
        home.join("projects/slug/sessions-index.json"),
        "{\"firstPrompt\":\"stale-index-needle\"}",
    )
    .unwrap();
    std::fs::write(home.join("history.jsonl"), "history-needle\n").unwrap();

    let summary = ClaudeCodeAdapter.summarize(&path).unwrap();
    let prompts: Vec<_> = ClaudeCodeAdapter
        .iter_prompts(&summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect();
    assert_eq!(
        prompts,
        vec!["first prompt".to_string(), "second prompt".to_string()]
    );

    with_env(Some(home.to_str().unwrap()), |_adapter| {
        let adapters = vec![Arc::new(ClaudeCodeAdapter) as Arc<dyn HarnessAdapter>];
        let plain = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec!["deep-only-needle".into()],
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert!(plain.results.is_empty());

        let deep = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec!["deep-only-needle".into()],
                limit: 0,
                deep: true,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(deep.results.len(), 1);

        for needle in ["subagent-needle", "stale-index-needle", "history-needle"] {
            let missed = search_sessions_with(
                &adapters,
                &SearchOptions {
                    query: vec![needle.into()],
                    limit: 0,
                    deep: true,
                    include_archived: true,
                    ..SearchOptions::default()
                },
                None,
            )
            .unwrap();
            assert!(missed.results.is_empty(), "{needle}");
        }
    });
}

#[test]
fn live_scan_detects_unanswered_and_answered_ask_user() {
    use crate::live::{LivePhase, LiveScanOptions, LiveSignalKind};

    let tmp = tempfile::TempDir::new().unwrap();
    let cwd = "/Users/example/demo";
    let encoded = super::live::encode_cwd(cwd);
    let proj_dir = tmp.path().join("projects").join(&encoded);

    // Session 1: unanswered AskUserQuestion
    let sid_ask = "11111111-1111-4111-8111-111111111111";
    write_jsonl(
        &proj_dir.join(format!("{sid_ask}.jsonl")),
        &[json!({
            "type": "assistant",
            "timestamp": "2026-12-20T10:00:00Z",
            "message": {
                "role": "assistant",
                "content": [{
                    "type": "tool_use",
                    "id": "tu_ask_1",
                    "name": "AskUserQuestion",
                    "input": {
                        "question": "Pick deployment mode",
                        "options": [
                            {"id": "a", "label": "Canary"},
                            {"id": "b", "label": "Full"}
                        ]
                    }
                }]
            }
        })],
    );
    std::fs::create_dir_all(tmp.path().join("sessions")).unwrap();
    std::fs::write(
        tmp.path().join("sessions").join("1001.json"),
        json!({
            "pid": 1001,
            "sessionId": sid_ask,
            "cwd": cwd,
            "startedAt": 1766224800000i64,
            "title": "Ask session"
        })
        .to_string(),
    )
    .unwrap();

    // Session 2: AskUserQuestion already answered by tool_result -> AssistantIdle / Done
    let sid_done = "22222222-2222-4222-8222-222222222222";
    write_jsonl(
        &proj_dir.join(format!("{sid_done}.jsonl")),
        &[
            json!({
                "type": "assistant",
                "timestamp": "2026-12-20T09:50:00Z",
                "message": {
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "id": "tu_ask_2",
                        "name": "AskUserQuestion",
                        "input": {"question": "Which branch?"}
                    }]
                }
            }),
            json!({
                "type": "user",
                "timestamp": "2026-12-20T09:51:00Z",
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "tu_ask_2",
                        "content": "main"
                    }]
                }
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-12-20T09:52:00Z",
                "message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "Finished merging to main."}]
                }
            }),
        ],
    );
    std::fs::write(
        tmp.path().join("sessions").join("1002.json"),
        json!({
            "pid": 1002,
            "sessionId": sid_done,
            "cwd": cwd,
            "startedAt": 1766224200000i64,
            "title": "Done session"
        })
        .to_string(),
    )
    .unwrap();

    with_env(Some(tmp.path().to_str().unwrap()), |adapter| {
        let sessions = adapter.live_scan(&LiveScanOptions::default()).unwrap();
        let ask = sessions.iter().find(|s| s.session_id == sid_ask).unwrap();
        assert_eq!(ask.phase, LivePhase::Action);
        assert_eq!(ask.signal.kind, LiveSignalKind::AskUser);
        assert_eq!(ask.signal.options.len(), 2);
        assert_eq!(ask.pid, Some(1001));

        let done = sessions.iter().find(|s| s.session_id == sid_done).unwrap();
        assert_eq!(done.phase, LivePhase::Done);
        assert_eq!(done.signal.kind, LiveSignalKind::AssistantIdle);
        assert!(!done.unfinished);
    });
}
