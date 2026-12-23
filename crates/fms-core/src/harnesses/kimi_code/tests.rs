use super::store::HOME_ENV;
use super::KimiCodeAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionSummary, TodoItem};
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::to_iso;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const DESKTOP_ID: &str = "e5f6a7b8-5555-4e5f-9a6b-555555555555";
const CLI_ID: &str = "a7b8c9d0-7777-4a7b-9c8d-777777777777";
const ARCHIVED_ID: &str = "f6a7b8c9-6666-4f6a-8b7c-666666666666";
const CWD_ALPHA: &str = "/Users/example/project-alpha";
const CWD_GAMMA: &str = "/Users/example/project-gamma";

struct RestoreEnv {
    home: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match &self.home {
            Some(value) => set_env(HOME_ENV, value),
            None => unset_env(HOME_ENV),
        }
    }
}

fn set_env(key: &str, value: &str) {
    // SAFETY: `ENV_LOCK` serializes every test that reads or writes the Kimi home.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn lock_home<T>(home: &Path, body: impl FnOnce(&KimiCodeAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let previous = std::env::var(HOME_ENV).ok();
    set_env(HOME_ENV, &home.to_string_lossy());
    let _restore = RestoreEnv { home: previous };
    body(&KimiCodeAdapter)
}

fn write_text(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn write_lines(path: &Path, lines: &[Value]) {
    let mut body = String::new();
    for line in lines {
        body.push_str(&line.to_string());
        body.push('\n');
    }
    write_text(path, &body);
}

fn session_dir(home: &Path, workspace: &str, id: &str) -> PathBuf {
    home.join("sessions")
        .join(workspace)
        .join(format!("session_{id}"))
}

fn wire_path(dir: &Path) -> PathBuf {
    dir.join("agents").join("main").join("wire.jsonl")
}

fn event_path(home: &Path, id: &str) -> PathBuf {
    home.join("server")
        .join("events")
        .join(format!("session_{id}.jsonl"))
}

fn set_mtime(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn user_origin(desktop: bool) -> Value {
    if desktop {
        json!({
            "kind": "user",
            "clientMetadata": [{"kimi_code_composer": {"version": 1}}],
        })
    } else {
        json!({"kind": "user", "clientMetadata": null})
    }
}

fn text_input(text: &str) -> Value {
    json!([{"type": "text", "text": text}])
}

fn wire_prompt(time: &str, id: &str, text: &str, desktop: bool) -> Value {
    json!({
        "type": "turn.prompt",
        "time": time,
        "promptId": id,
        "origin": user_origin(desktop),
        "input": text_input(text),
    })
}

fn event_record(kind: &str, payload: Value) -> Value {
    json!({
        "kind": "event",
        "envelope": {"type": kind, "payload": payload},
    })
}

fn prompt_texts(summary: &SessionSummary) -> Vec<String> {
    KimiCodeAdapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

fn search(query: &[&str], deep: bool, include_archived: bool) -> Vec<SessionSummary> {
    let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(KimiCodeAdapter)];
    let opts = SearchOptions {
        query: query.iter().map(|part| (*part).to_string()).collect(),
        deep,
        include_archived,
        limit: 0,
        ..SearchOptions::default()
    };
    search_sessions_with(&adapters, &opts, None)
        .unwrap()
        .results
}

fn refs(rows: &[SessionSummary]) -> Vec<String> {
    rows.iter().map(SessionSummary::short_ref).collect()
}

fn write_shared_home(home: &Path) {
    let desktop = session_dir(home, "wd-alpha", DESKTOP_ID);
    write_text(
        &desktop.join("state.json"),
        &json!({
            "id": format!("session_{DESKTOP_ID}"),
            "title": "Refactor handoff parser",
            "archived": false,
            "cwd": CWD_ALPHA,
            "createdAt": "2026-10-26T09:00:00.000Z",
            "updatedAt": "2026-10-26T09:10:00.000Z",
            "lastPrompt": "STATE LAST PROMPT stays on the summary",
            "version": "0.43.0",
        })
        .to_string(),
    );
    write_lines(
        &wire_path(&desktop),
        &[
            json!({"type": "metadata", "created_at": "2026-10-26T09:00:00.000Z"}),
            json!({
                "type": "profile.bind",
                "time": "2026-10-26T08:30:00.000Z",
                "modelAlias": "head-alias",
            }),
            wire_prompt(
                "2026-10-26T09:00:05.000Z",
                "p-wire-1",
                "WIRE FIRST prompt is different",
                true,
            ),
            json!({
                "type": "agent.message.appended",
                "time": "2026-10-26T09:00:10.000Z",
                "message": {"message": {
                    "role": "assistant",
                    "content": [
                        {"type": "think", "text": "hidden reasoning"},
                        {"type": "text", "text": "Started by inspecting the parser. main-wire-needle"},
                    ],
                    "toolCalls": [
                        {"name": "Read", "arguments": {"path": "src/handoff.ts"}},
                        {"name": "Edit", "arguments": {"path": "src/handoff.ts"}},
                    ],
                }},
            }),
            json!({
                "type": "agent.message.appended",
                "time": "2026-10-26T09:00:12.000Z",
                "message": {"message": {
                    "role": "user",
                    "content": [{"type": "text", "text": "File contents: secret"}],
                    "toolCalls": [],
                }},
            }),
            json!({
                "type": "turn.steer",
                "time": "2026-10-26T09:02:00.000Z",
                "messageId": "m-wire",
                "origin": user_origin(true),
                "input": text_input("WIRE LAST PROMPT is different"),
            }),
            json!({
                "type": "context.apply_compaction",
                "time": "2026-10-26T09:05:00.000Z",
                "summary": "Handoff parser work summarized.",
                "contextSummary": "Longer context summary that must lose.",
            }),
            json!({
                "type": "llm.request",
                "time": "2026-10-26T09:05:01.000Z",
                "model": "kimi-k2",
            }),
            json!({
                "type": "tools.update_store",
                "time": "2026-10-26T09:05:02.000Z",
                "key": "todo",
                "value": [
                    {"title": "Extract token budget helper", "status": "in_progress"},
                    {"subject": "Fallback subject", "status": "done"},
                    {"title": "   ", "subject": "blank title must not win", "status": "pending"},
                ],
            }),
        ],
    );
    write_lines(
        &desktop.join("agents").join("reviewer").join("wire.jsonl"),
        &[
            wire_prompt(
                "2026-10-26T09:06:00.000Z",
                "p-review",
                "Review the parser changes",
                false,
            ),
            json!({
                "type": "agent.message.appended",
                "message": {"message": {
                    "role": "assistant",
                    "content": [{"type": "text", "text": "reviewer-only-marker"}],
                }},
            }),
        ],
    );
    let long_prompt = "L".repeat(4500);
    let mut events = vec![
        json!({
            "kind": "journal_header",
            "envelope": {"type": "prompt.submitted", "payload": {
                "agentId": "main",
                "content": text_input("header must not count as a prompt"),
            }},
        }),
        event_record(
            "event.session.created",
            json!({
                "agentId": "main",
                "session": {"metadata": {"cwd": "/wrong/event-cwd"}},
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-e1",
                "time": "2026-10-26T09:00:05.000Z",
                "content": text_input("EVENT FIRST prompt for the journal"),
                "clientMetadata": [{"kimi_code_composer": {"version": 1}}],
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-e2",
                "time": "2026-10-26T09:01:00.000Z",
                "content": text_input("Also list every edited file"),
                "clientMetadata": [{"kimi_code_composer": {"version": 1}}],
            }),
        ),
        event_record(
            "turn.steer",
            json!({
                "agentId": "main",
                "messageId": "m-e1",
                "time": "2026-10-26T09:02:00.000Z",
                "origin": {"kind": "user"},
                "input": text_input("Keep the output under two pages"),
            }),
        ),
        event_record(
            "prompt.steered",
            json!({
                "agentId": "main",
                "content": text_input("Expanded skill body with hidden instructions"),
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-hidden",
                "content": text_input("<system-reminder>only hidden context</system-reminder>"),
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "agent-1",
                "promptId": "p-sub",
                "content": text_input("Review the parser changes"),
            }),
        ),
        event_record(
            "turn.steer",
            json!({
                "agentId": "main",
                "messageId": "m-skill",
                "origin": {"kind": "skill_activation"},
                "input": text_input("skill activation body"),
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-slash",
                "content": text_input("/compact"),
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-image",
                "content": text_input("[Image #1]"),
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-local",
                "content": text_input("<local-command>status</local-command>"),
            }),
        ),
        event_record(
            "context.spliced",
            json!({
                "agentId": "main",
                "messages": [{"content": text_input("event-only-needle")}],
            }),
        ),
        event_record(
            "compaction.completed",
            json!({
                "agentId": "main",
                "result": {"summary": "Handoff parser event summary."},
            }),
        ),
        event_record(
            "tool.call.started",
            json!({
                "agentId": "main",
                "name": "Edit",
                "args": {"path": "src/handoff.ts"},
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-e1",
                "time": "2026-10-26T09:06:30.000Z",
                "content": text_input("EVENT FIRST prompt for the journal"),
                "clientMetadata": [{"kimi_code_composer": {"version": 1}}],
            }),
        ),
        event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-long",
                "content": text_input(&long_prompt),
                "clientMetadata": [{"kimi_code_composer": {"version": 1}}],
            }),
        ),
    ];
    events.push(json!("not-json"));
    let mut body = String::new();
    for line in &events {
        if let Some(text) = line.as_str() {
            body.push_str(text);
        } else {
            body.push_str(&line.to_string());
        }
        body.push('\n');
    }
    body.push_str("{\"type\":\"turn.prompt\",\"origin\":");
    write_text(&event_path(home, DESKTOP_ID), &body);

    let cli = session_dir(home, "wd-gamma", CLI_ID);
    write_text(
        &cli.join("state.json"),
        &json!({
            "title": "Wire fallback migration",
            "createdAt": "2026-10-24T08:00:00.000Z",
            "updatedAt": "2026-10-24T08:05:00.000Z",
        })
        .to_string(),
    );
    write_lines(
        &wire_path(&cli),
        &[
            wire_prompt(
                "2026-10-24T08:00:05.000Z",
                "p-g1",
                "Migration checklist for legacy sessions",
                false,
            ),
            json!({
                "type": "turn.prompt",
                "time": "2026-10-24T08:01:00.000Z",
                "promptId": "p-task",
                "origin": {"kind": "task"},
                "input": text_input("task-generated prompt"),
            }),
            json!({
                "type": "turn.steer",
                "messageId": "m-skill",
                "origin": {"kind": "skill_activation"},
                "input": text_input("skill activation body"),
            }),
            json!({
                "type": "llm.request",
                "time": "2026-10-24T08:05:00.000Z",
                "model": "kimi-for-coding",
            }),
        ],
    );

    let archived = session_dir(home, "wd-beta", ARCHIVED_ID);
    write_text(
        &archived.join("state.json"),
        &json!({
            "id": format!("session_{ARCHIVED_ID}"),
            "title": "Archived invoice export",
            "archived": true,
            "workDir": "/Users/example/project-beta",
            "createdAt": "2026-10-22T12:00:00.000Z",
            "updatedAt": "2026-10-22T12:20:00.000Z",
            "lastPrompt": "Include a totals row",
        })
        .to_string(),
    );
    write_lines(
        &event_path(home, ARCHIVED_ID),
        &[event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "p-f1",
                "time": "2026-10-22T12:01:00.000Z",
                "content": text_input("Export invoices as CSV"),
                "clientMetadata": null,
            }),
        )],
    );
    write_lines(
        &wire_path(&archived),
        &[wire_prompt(
            "2026-10-22T12:01:00.000Z",
            "p-f1",
            "Export invoices as CSV",
            false,
        )],
    );

    write_text(
        &home.join("session_index.jsonl"),
        &format!(
            "{}\n{}\n{}\n",
            json!({"sessionId": format!("session_{CLI_ID}"), "workDir": "/wrong/first"}),
            json!({"sessionId": CLI_ID, "workDir": CWD_GAMMA}),
            json!({"sessionId": format!("session_{DESKTOP_ID}"), "workDir": "/wrong/desktop"}),
        ),
    );

    let skipped = home.join("sessions").join("wd-alpha").join("notes.txt");
    write_text(&skipped, "not a session");
    let empty = session_dir(home, "wd-alpha", "empty-0000-0000-0000-000000000000");
    std::fs::create_dir_all(&empty).unwrap();
}

#[test]
fn registry_lists_kimi_code_as_ready() {
    let adapter = lookup_harness("kimi").unwrap();
    assert_eq!(adapter.name(), "kimi-code");
    assert_eq!(
        lookup_harness("KIMI-CODE-DESKTOP").unwrap().name(),
        "kimi-code"
    );
    assert_eq!(
        adapter.aliases(),
        ["kimi-code", "kimi", "kimi-code-cli", "kimi-code-desktop"]
    );
    assert_eq!(adapter.variants(), "desktop, cli");
    assert_eq!(adapter.store_hint(), "~/.kimi-code");
    assert!(PLANNED.iter().all(|planned| planned.name != "kimi-code"));

    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "kimi-code")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["variants"], "desktop, cli");
    assert_eq!(matched[0]["store"], "~/.kimi-code");
    assert_eq!(
        matched[0]["aliases"],
        "kimi-code, kimi, kimi-code-cli, kimi-code-desktop"
    );
}

#[test]
fn home_override_and_session_roots() {
    let dir = tempfile::tempdir().unwrap();
    lock_home(dir.path(), |adapter| {
        assert_eq!(adapter.home(), dir.path());
        let roots = adapter.session_roots();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0], dir.path().join("sessions"));
        assert_eq!(roots[1], dir.path().join("server").join("events"));
    });
}

#[test]
fn lists_main_wires_newest_first_and_skips_subagents() {
    let dir = tempfile::tempdir().unwrap();
    write_shared_home(dir.path());
    lock_home(dir.path(), |adapter| {
        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths.len(), 3);
        assert!(paths.iter().all(|path| path.ends_with("wire.jsonl")));
        assert!(paths
            .iter()
            .all(|path| !path.to_string_lossy().contains("reviewer")));
        let ids: Vec<_> = paths
            .iter()
            .map(|path| adapter.session_id_for(path))
            .collect();
        assert_eq!(ids, vec![DESKTOP_ID, CLI_ID, ARCHIVED_ID]);

        let active = search(&[], false, false);
        assert_eq!(
            refs(&active),
            vec![
                format!("kimi-code:{}", &DESKTOP_ID[..8]),
                format!("kimi-code:{}", &CLI_ID[..8]),
            ]
        );
        let archived = search(&["invoice"], false, false);
        assert!(archived.is_empty());
        let with_archived = search(&["invoice"], false, true);
        assert_eq!(refs(&with_archived), vec!["kimi-code:f6a7b8c9".to_string()]);
        assert!(with_archived[0].archived);
        assert_eq!(with_archived[0].variants, "cli");
        assert_eq!(with_archived[0].entrypoint, "cli");
        assert_eq!(with_archived[0].cwd, "/Users/example/project-beta");
    });
}

#[test]
fn equal_updated_time_breaks_ties_by_mtime() {
    let dir = tempfile::tempdir().unwrap();
    for (id, secs) in [
        ("aaaabbbb-0000-4000-8000-000000000001", 10),
        ("bbbbcccc-0000-4000-8000-000000000002", 99),
    ] {
        let session = session_dir(dir.path(), "wd", id);
        write_text(
            &session.join("state.json"),
            &json!({"updatedAt": "2026-10-20T00:00:00.000Z", "title": id}).to_string(),
        );
        write_lines(
            &wire_path(&session),
            &[wire_prompt(
                "2026-10-20T00:00:00.000Z",
                "p",
                "Same updated time",
                false,
            )],
        );
        set_mtime(&wire_path(&session), secs);
    }
    lock_home(dir.path(), |adapter| {
        let ids: Vec<_> = adapter
            .iter_session_paths()
            .unwrap()
            .iter()
            .map(|path| adapter.session_id_for(path))
            .collect();
        assert_eq!(
            ids,
            vec![
                "bbbbcccc-0000-4000-8000-000000000002",
                "aaaabbbb-0000-4000-8000-000000000001",
            ]
        );
    });
}

#[test]
fn desktop_summary_prefers_events_and_load_prefers_wire() {
    let dir = tempfile::tempdir().unwrap();
    write_shared_home(dir.path());
    lock_home(dir.path(), |adapter| {
        let summary = adapter
            .find("SESSION_e5f6a7b8")
            .unwrap()
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(summary.session_id, DESKTOP_ID);
        assert_eq!(summary.short_ref(), "kimi-code:e5f6a7b8");
        assert_eq!(summary.cwd, CWD_ALPHA);
        assert_eq!(summary.title, "Refactor handoff parser");
        assert_eq!(summary.first_prompt, "EVENT FIRST prompt for the journal");
        assert_eq!(
            summary.last_prompt,
            "STATE LAST PROMPT stays on the summary"
        );
        assert_eq!(summary.model, "kimi-k2");
        assert_eq!(summary.entrypoint, "desktop");
        assert_eq!(summary.variants, "desktop");
        assert!(summary.version.is_empty());
        assert!(summary.branch.is_empty());
        assert!(!summary.archived);
        assert_eq!(
            to_iso(summary.started).as_deref(),
            Some("2026-10-26T09:00:00Z")
        );
        assert_eq!(
            to_iso(Some(summary.updated)).as_deref(),
            Some("2026-10-26T09:10:00Z")
        );
        assert!(summary.path.ends_with("agents/main/wire.jsonl"));
        assert_eq!(
            summary.size_bytes,
            std::fs::metadata(&summary.path).unwrap().len()
        );

        let prompts = prompt_texts(&summary);
        assert_eq!(
            prompts[..3],
            [
                "EVENT FIRST prompt for the journal",
                "Also list every edited file",
                "Keep the output under two pages",
            ]
        );
        assert_eq!(prompts.len(), 4);
        assert_eq!(prompts[3].chars().count(), 4500);
        assert!(prompts.iter().all(|text| !text.contains("WIRE FIRST")));
        assert!(prompts.iter().all(|text| !text.contains("Expanded skill")));
        assert!(prompts.iter().all(|text| !text.contains("only hidden")));
        assert!(prompts
            .iter()
            .all(|text| !text.contains("Review the parser")));
        assert!(prompts
            .iter()
            .all(|text| !text.contains("skill activation")));
        assert!(prompts.iter().all(|text| text != "/compact"));
        assert!(prompts.iter().all(|text| text != "[Image #1]"));
        assert!(prompts.iter().all(|text| !text.contains("header must not")));

        let capped = adapter.summarize(&summary.path).unwrap();
        assert_eq!(
            capped.first_prompt.chars().count(),
            "EVENT FIRST prompt for the journal".chars().count()
        );
        let long_summary = {
            let long_dir = session_dir(
                dir.path(),
                "wd-long",
                "cccccccc-0000-4000-8000-0000000000cc",
            );
            write_text(
                &long_dir.join("state.json"),
                &json!({"title": "Long"}).to_string(),
            );
            let text = "L".repeat(4500);
            write_lines(
                &wire_path(&long_dir),
                &[wire_prompt(
                    "2026-10-01T00:00:00.000Z",
                    "p-long",
                    &text,
                    false,
                )],
            );
            adapter.summarize(&wire_path(&long_dir)).unwrap()
        };
        assert_eq!(long_summary.first_prompt.chars().count(), 4000);
        assert!(long_summary.first_prompt.ends_with('…'));
        assert_eq!(prompt_texts(&long_summary)[0].chars().count(), 4500);

        assert_eq!(
            adapter.resume_argv(&summary).unwrap(),
            vec![
                "kimi".to_string(),
                "--session".to_string(),
                DESKTOP_ID.to_string()
            ]
        );
        assert_eq!(adapter.find("session_E5F6A7B8-5555").unwrap().len(), 1);
        assert!(adapter.find("no-such-session").unwrap().is_empty());

        let detail = adapter.load(&summary).unwrap();
        assert_eq!(
            detail.summary.first_prompt,
            "EVENT FIRST prompt for the journal"
        );
        assert_eq!(detail.summary.last_prompt, "WIRE LAST PROMPT is different");
        assert_eq!(detail.summary.model, "kimi-k2");
        assert_eq!(
            to_iso(detail.summary.started).as_deref(),
            Some("2026-10-26T08:30:00Z")
        );
        assert_eq!(
            to_iso(Some(detail.summary.updated)).as_deref(),
            Some("2026-10-26T09:10:00Z")
        );
        assert_eq!(detail.turn_count, 2);
        assert_eq!(
            detail
                .exchanges
                .iter()
                .map(|row| row.user_text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "WIRE FIRST prompt is different",
                "WIRE LAST PROMPT is different"
            ]
        );
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec!["Started by inspecting the parser. main-wire-needle"]
        );
        assert!(detail
            .exchanges
            .iter()
            .all(|row| row.user_text != "File contents: secret"));
        assert_eq!(detail.compact_summary, "Handoff parser work summarized.");
        assert_eq!(
            detail.todos,
            vec![
                TodoItem {
                    id: None,
                    subject: "Extract token budget helper".into(),
                    description: None,
                    status: "in_progress".into(),
                },
                TodoItem {
                    id: None,
                    subject: "Fallback subject".into(),
                    description: None,
                    status: "completed".into(),
                },
            ]
        );
        assert_eq!(detail.edited_files.len(), 1);
        assert_eq!(
            detail.edited_files[0].path,
            format!("{CWD_ALPHA}/src/handoff.ts")
        );
        assert_eq!(detail.edited_files[0].count, 1);
        assert_eq!(detail.tool_counts.get("Edit"), Some(&1));
        assert_eq!(detail.tool_counts.get("Read"), Some(&1));
        assert!(detail
            .recent_tools
            .iter()
            .any(|tool| tool.detail.contains("src/handoff.ts")));

        assert!(search(&["main-wire-needle"], false, false).is_empty());
        assert_eq!(
            refs(&search(&["main-wire-needle"], true, false)),
            vec!["kimi-code:e5f6a7b8".to_string()]
        );
        assert!(search(&["event-only-needle"], true, false).is_empty());
        assert!(search(&["reviewer-only-marker"], true, false).is_empty());
        assert!(adapter.owns(&summary.path));
        assert!(adapter.owns(&event_path(dir.path(), DESKTOP_ID)));
        assert!(!adapter.owns(&dir.path().join("session_index.jsonl")));

        std::fs::remove_file(&summary.path).unwrap();
        let listed = adapter.iter_session_paths().unwrap();
        let state_listed = listed
            .iter()
            .find(|path| adapter.session_id_for(path) == DESKTOP_ID)
            .unwrap();
        assert!(state_listed.ends_with("state.json"));
        let event_summary = adapter.summarize(state_listed).unwrap();
        assert_eq!(event_summary.path, event_path(dir.path(), DESKTOP_ID));
        assert!(event_summary.model.is_empty());
        let event_detail = adapter.load(&event_summary).unwrap();
        assert_eq!(event_detail.turn_count, 5);
        assert_eq!(prompt_texts(&event_summary).len(), 4);
        assert_eq!(
            event_detail.compact_summary,
            "Handoff parser event summary."
        );
        assert!(event_detail.todos.is_empty());
        assert_eq!(
            event_detail.edited_files[0].path,
            format!("{CWD_ALPHA}/src/handoff.ts")
        );
        assert_eq!(event_detail.summary.model, event_summary.model);
        assert_eq!(event_detail.summary.started, event_summary.started);
        assert_eq!(event_detail.summary.title, event_summary.title);
    });
}

#[test]
fn cli_session_uses_index_cwd_and_tail_model() {
    let dir = tempfile::tempdir().unwrap();
    write_shared_home(dir.path());
    lock_home(dir.path(), |adapter| {
        let summary = adapter.find(CLI_ID).unwrap().into_iter().next().unwrap();
        assert_eq!(summary.entrypoint, "cli");
        assert_eq!(summary.variants, "cli");
        assert_eq!(summary.cwd, CWD_GAMMA);
        assert_eq!(summary.model, "kimi-for-coding");
        assert_eq!(
            summary.first_prompt,
            "Migration checklist for legacy sessions"
        );
        assert_eq!(summary.last_prompt, summary.first_prompt);
        assert_eq!(summary.title, "Wire fallback migration");
        assert_eq!(
            prompt_texts(&summary),
            vec!["Migration checklist for legacy sessions".to_string()]
        );
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert!(detail.exchanges[0].user_text != "task-generated prompt");
    });
}

#[test]
fn find_matches_directory_id_not_state_id() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "dir-id-aaaa");
    write_text(
        &session.join("state.json"),
        &json!({
            "id": "session_state-id-bbbb",
            "title": "Divergent ids",
            "cwd": "/tmp/diverge",
        })
        .to_string(),
    );
    write_lines(
        &wire_path(&session),
        &[wire_prompt(
            "2026-10-02T00:00:00.000Z",
            "p",
            "Divergent prompt text",
            false,
        )],
    );
    lock_home(dir.path(), |adapter| {
        assert_eq!(adapter.session_id_for(&wire_path(&session)), "dir-id-aaaa");
        assert!(adapter.find("session_DIR-id-aaaa").unwrap().len() == 1);
        assert!(adapter.find("state-id-bbbb").unwrap().is_empty());
        let summary = adapter.summarize(&wire_path(&session)).unwrap();
        assert_eq!(summary.session_id, "state-id-bbbb");
        assert_eq!(
            adapter.resume_argv(&summary).unwrap(),
            vec![
                "kimi".to_string(),
                "--session".to_string(),
                "state-id-bbbb".to_string()
            ]
        );
    });
}

#[test]
fn non_bool_archive_flag_stays_active() {
    let dir = tempfile::tempdir().unwrap();
    for (id, archived) in [
        ("11111111-0000-4000-8000-000000000011", json!(1)),
        ("22222222-0000-4000-8000-000000000022", json!("true")),
    ] {
        let session = session_dir(dir.path(), "wd", id);
        write_text(
            &session.join("state.json"),
            &json!({
                "title": id,
                "archived": archived,
                "updatedAt": "2026-10-03T00:00:00.000Z",
            })
            .to_string(),
        );
        write_lines(
            &wire_path(&session),
            &[wire_prompt(
                "2026-10-03T00:00:00.000Z",
                "p",
                "Still active",
                false,
            )],
        );
    }
    lock_home(dir.path(), |_adapter| {
        let rows = search(&[], false, false);
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|row| !row.archived));
    });
}

#[test]
fn missing_prompt_keeps_both_variants() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "33333333-0000-4000-8000-000000000033");
    write_text(
        &session.join("state.json"),
        &json!({"title": ""}).to_string(),
    );
    write_lines(
        &wire_path(&session),
        &[wire_prompt("2026-10-04T00:00:00.000Z", "p", "/help", true)],
    );
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&wire_path(&session)).unwrap();
        assert!(summary.entrypoint.is_empty());
        assert_eq!(summary.variants, "desktop, cli");
        assert!(summary.first_prompt.is_empty());
        assert_eq!(summary.title, "33333333-0000-4000-8000-000000000033");
        assert!(prompt_texts(&summary).is_empty());
    });
}

#[test]
fn work_dir_beats_index_and_corrupt_index_is_not_cached() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "44444444-0000-4000-8000-000000000044");
    write_text(
        &session.join("state.json"),
        &json!({"workDir": "/from/state", "title": "Indexed"}).to_string(),
    );
    write_lines(
        &wire_path(&session),
        &[wire_prompt(
            "2026-10-05T00:00:00.000Z",
            "p",
            "Use the state workDir",
            false,
        )],
    );
    write_text(
        &dir.path().join("session_index.jsonl"),
        &format!(
            "{}\n",
            json!({"sessionId": "44444444-0000-4000-8000-000000000044", "workDir": "/from/index"})
        ),
    );
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&wire_path(&session)).unwrap();
        assert_eq!(summary.cwd, "/from/state");
    });

    let bare = session_dir(dir.path(), "wd", "55555555-0000-4000-8000-000000000055");
    write_text(
        &bare.join("state.json"),
        &json!({"title": "Bare"}).to_string(),
    );
    write_lines(
        &wire_path(&bare),
        &[wire_prompt(
            "2026-10-05T00:00:01.000Z",
            "p",
            "Need the index cwd",
            false,
        )],
    );
    std::fs::write(dir.path().join("session_index.jsonl"), [0xff, 0xfe]).unwrap();
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&wire_path(&bare)).unwrap();
        assert!(summary.cwd.is_empty());
        write_text(
            &dir.path().join("session_index.jsonl"),
            &format!(
                "{}\n{}\n",
                json!({"sessionId": "55555555-0000-4000-8000-000000000055", "workDir": "/stale"}),
                json!({"sessionId": "session_55555555-0000-4000-8000-000000000055", "workDir": "/from/refreshed-index"}),
            ),
        );
        let refreshed = adapter.summarize(&wire_path(&bare)).unwrap();
        assert_eq!(refreshed.cwd, "/from/refreshed-index");
    });
}

#[test]
fn event_journal_supplies_prompts_only_when_it_has_one() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "66666666-0000-4000-8000-000000000066");
    write_text(
        &session.join("state.json"),
        &json!({"title": "Switch"}).to_string(),
    );
    write_lines(
        &wire_path(&session),
        &[wire_prompt(
            "2026-10-06T00:00:00.000Z",
            "p-wire",
            "wire fallback prompt",
            false,
        )],
    );
    write_lines(
        &event_path(dir.path(), "66666666-0000-4000-8000-000000000066"),
        &[event_record(
            "prompt.submitted",
            json!({
                "agentId": "main",
                "promptId": "",
                "content": text_input("/only"),
            }),
        )],
    );
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&wire_path(&session)).unwrap();
        assert_eq!(
            prompt_texts(&summary),
            vec!["wire fallback prompt".to_string()]
        );
        write_lines(
            &event_path(dir.path(), "66666666-0000-4000-8000-000000000066"),
            &[event_record(
                "prompt.submitted",
                json!({
                    "agentId": "main",
                    "promptId": "p-event",
                    "content": text_input("<system-reminder>note</system-reminder> event prompt wins"),
                }),
            )],
        );
        assert_eq!(
            prompt_texts(&summary),
            vec!["event prompt wins".to_string()]
        );
    });
}

#[test]
fn compaction_todos_and_edited_file_order_follow_the_wire() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "77777777-0000-4000-8000-000000000077");
    write_text(
        &session.join("state.json"),
        &json!({"cwd": "/repo", "title": "Edges"}).to_string(),
    );
    let mut calls = Vec::new();
    for index in 0..31 {
        calls.push(json!({"name": "Edit", "arguments": {"path": format!("p{index:02}")}}));
    }
    calls.push(json!({"name": "Edit", "arguments": {"path": "p00"}}));
    calls.push(json!({"name": "Edit", "arguments": {"path": "/tmp/abs.ts"}}));
    calls.push(json!({"name": "Bash", "arguments": "{\"command\": \"echo hi\"}"}));
    write_lines(
        &wire_path(&session),
        &[
            json!({
                "type": "context.apply_compaction",
                "summary": "kept summary",
                "contextSummary": "unused",
            }),
            json!({
                "type": "context.apply_compaction",
                "summary": "   ",
                "contextSummary": "blocked fallback",
            }),
            json!({
                "type": "tools.update_store",
                "key": "todo",
                "value": [{"title": "One task", "status": "pending"}],
            }),
            json!({
                "type": "tools.update_store",
                "key": "todo",
                "value": {"title": "not a list"},
            }),
            json!({
                "type": "agent.message.appended",
                "message": {"message": {"role": "assistant", "content": [], "toolCalls": calls}},
            }),
        ],
    );
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&wire_path(&session)).unwrap();
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.compact_summary, "kept summary");
        assert_eq!(detail.todos.len(), 1);
        assert_eq!(detail.tool_counts.get("Edit"), Some(&33));
        assert_eq!(detail.tool_counts.get("Bash"), Some(&1));
        assert!(detail
            .recent_tools
            .iter()
            .any(|tool| tool.detail == "echo hi"));
        let paths: Vec<_> = detail
            .edited_files
            .iter()
            .map(|row| row.path.as_str())
            .collect();
        assert_eq!(paths.len(), 30);
        assert!(!paths.contains(&"/repo/p00"));
        assert!(!paths.contains(&"/repo/p01"));
        assert_eq!(paths[0], "/repo/p02");
        assert_eq!(paths[paths.len() - 2], "/repo/p30");
        assert_eq!(*paths.last().unwrap(), "/tmp/abs.ts");
    });

    let cleared = session_dir(dir.path(), "wd", "88888888-0000-4000-8000-000000000088");
    write_text(
        &cleared.join("state.json"),
        &json!({"title": "Clear"}).to_string(),
    );
    write_lines(
        &wire_path(&cleared),
        &[
            json!({"type": "context.apply_compaction", "summary": "", "contextSummary": "from context"}),
            json!({"type": "context.apply_compaction", "summary": {"text": "nope"}, "contextSummary": "blocked object"}),
            json!({
                "type": "tools.update_store",
                "key": "todo",
                "value": [{"title": "Gone", "status": "pending"}],
            }),
            json!({"type": "tools.update_store", "key": "todo", "value": []}),
            wire_prompt("2026-10-07T00:00:00.000Z", "p", "Clear the todos", false),
        ],
    );
    lock_home(dir.path(), |adapter| {
        let detail = adapter
            .load(&adapter.summarize(&wire_path(&cleared)).unwrap())
            .unwrap();
        assert_eq!(detail.compact_summary, "from context");
        assert!(detail.todos.is_empty());
    });
}

#[test]
fn bounded_scan_ignores_the_middle_of_a_large_wire() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "99999999-0000-4000-8000-000000000099");
    write_text(
        &session.join("state.json"),
        &json!({"title": "Bounded", "createdAt": "2026-10-08T00:00:00.000Z"}).to_string(),
    );
    let path = wire_path(&session);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut body = String::new();
    body.push_str(&json!({"type": "profile.bind", "modelAlias": " head-alias "}).to_string());
    body.push('\n');
    body.push_str(
        &wire_prompt(
            "2026-10-08T00:00:01.000Z",
            "p-head",
            "HEAD PROMPT stays visible in the summary",
            false,
        )
        .to_string(),
    );
    body.push('\n');
    let pad = json!({"type": "metadata", "pad": "x".repeat(200)}).to_string();
    while body.len() < 1_100_000 {
        body.push_str(&pad);
        body.push('\n');
    }
    body.push_str(&json!({"type": "llm.request", "model": "middle-model"}).to_string());
    body.push('\n');
    body.push_str(
        &wire_prompt(
            "2026-10-08T00:00:02.000Z",
            "p-middle",
            "MIDDLE SENTINEL must stay out of view",
            false,
        )
        .to_string(),
    );
    body.push('\n');
    let tail_at = body.len();
    while body.len() < tail_at + 300_000 {
        body.push_str(&pad);
        body.push('\n');
    }
    body.push_str(
        &wire_prompt(
            "2026-10-08T00:00:03.000Z",
            "p-tail",
            "TAIL PROMPT is the latest request",
            false,
        )
        .to_string(),
    );
    body.push('\n');
    body.push_str("{this is not json\n");
    std::fs::write(&path, body).unwrap();

    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(
            summary.first_prompt,
            "HEAD PROMPT stays visible in the summary"
        );
        assert_eq!(summary.last_prompt, "TAIL PROMPT is the latest request");
        assert_eq!(summary.model, "head-alias");
        assert!(!summary.first_prompt.contains("MIDDLE"));
        assert!(!summary.last_prompt.contains("MIDDLE"));
        assert_ne!(summary.model, "middle-model");
    });
}

#[test]
fn corrupt_state_and_bad_wire_bytes_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "aaaaaaaa-0000-4000-8000-0000000000aa");
    std::fs::create_dir_all(&session).unwrap();
    std::fs::write(session.join("state.json"), [0xff, 0xfe, b'{', b'}']).unwrap();
    let mut body = Vec::new();
    body.extend_from_slice(b"\xff\xfe{\"type\":\"nope\"}\n");
    body.extend_from_slice(b"{not-json}\n");
    let good = wire_prompt(
        "2026-10-09T00:00:00.000Z",
        "p",
        "Recovered from a bad line",
        false,
    )
    .to_string();
    body.extend_from_slice(good.as_bytes());
    body.push(b'\n');
    body.extend_from_slice(b"{\"type\":\"turn.prompt\",\"origin\":");
    let wire = wire_path(&session);
    std::fs::create_dir_all(wire.parent().unwrap()).unwrap();
    std::fs::write(&wire, body).unwrap();
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&wire_path(&session)).unwrap();
        assert!(!summary.archived);
        assert_eq!(summary.first_prompt, "Recovered from a bad line");
        assert_eq!(
            prompt_texts(&summary),
            vec!["Recovered from a bad line".to_string()]
        );
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 1);
    });
}

#[test]
fn loop_assistant_text_is_extracted_and_deduped_against_legacy() {
    let dir = tempfile::tempdir().unwrap();
    let session = session_dir(dir.path(), "wd", "bbbbbbbb-0000-4000-8000-0000000000bb");
    write_text(
        &session.join("state.json"),
        &json!({"title": "Loop assistant events"}).to_string(),
    );
    write_lines(
        &wire_path(&session),
        &[
            wire_prompt("2026-12-07T08:00:00Z", "p-1", "Check loop text", false),
            json!({
                "type": "context.append_loop_event",
                "time": "2026-12-07T08:00:01Z",
                "event": {
                    "type": "content.part",
                    "part": { "type": "text", "text": "Loop answer" }
                }
            }),
            json!({
                "type": "context.append_loop_event",
                "time": "2026-12-07T08:00:02Z",
                "event": {
                    "type": "content.part",
                    "part": { "type": "think", "text": "Hidden thought" }
                }
            }),
            json!({
                "type": "agent.message.appended",
                "time": "2026-12-07T08:00:03Z",
                "message": { "message": {
                    "role": "assistant",
                    "content": [{ "type": "text", "text": "Legacy duplicate" }],
                    "toolCalls": [{ "name": "Read", "arguments": { "path": "src/lib.rs" } }]
                }}
            }),
        ],
    );
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&wire_path(&session)).unwrap();
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.exchanges.len(), 1);
        assert_eq!(detail.exchanges[0].assistant_texts, vec!["Loop answer"]);
        assert_eq!(detail.tool_counts.get("Read"), Some(&1));
    });
}

#[test]
fn live_scan_checks_wire_substance_and_prefers_wire_timestamp() {
    use crate::live::{LivePhase, LiveScanOptions, LiveSignalKind};

    let dir = tempfile::TempDir::new().unwrap();
    let sid_live = "cccccccc-0000-4000-8000-0000000000cc";
    let sid_empty = "dddddddd-0000-4000-8000-0000000000dd";

    let live_dir = session_dir(dir.path(), "wd-1", sid_live);
    write_text(
        &live_dir.join("state.json"),
        &json!({
            "title": "Kimi live task",
            "updatedAt": "2026-01-01T00:00:00Z",
            "clientKind": "desktop",
            "cwd": "/Users/example/kimi-proj"
        })
        .to_string(),
    );
    write_lines(
        &wire_path(&live_dir),
        &[
            wire_prompt("2026-12-20T10:00:00Z", "p1", "Run build", true),
            json!({
                "type": "context.append_loop_event",
                "time": "2026-12-20T10:05:00Z",
                "event": { "type": "tool.call", "toolCallId": "tc1", "name": "Bash" }
            }),
        ],
    );

    // Non-substantive metadata-only wire must be skipped
    let empty_dir = session_dir(dir.path(), "wd-1", sid_empty);
    write_text(
        &empty_dir.join("state.json"),
        &json!({"title": "Empty"}).to_string(),
    );
    write_lines(&wire_path(&empty_dir), &[json!({"type": "metadata"})]);

    lock_home(dir.path(), |adapter| {
        let sessions = adapter.live_scan(&LiveScanOptions::default()).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, sid_live);
        assert_eq!(sessions[0].form, "gui");
        assert_eq!(sessions[0].phase, LivePhase::Running);
        assert_eq!(sessions[0].signal.kind, LiveSignalKind::ToolRunning);
        // Wire timestamp (2026-12-20) beats stale state.updatedAt (2026-01-01)
        assert!(sessions[0].last_activity_at_ms > 1_780_000_000_000);
    });
}
