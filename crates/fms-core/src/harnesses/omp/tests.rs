use super::loader::{iter_prompts, load_session, summarize_session, usage_summary, HEAD_RECORDS};
use super::store::{HOME_ENV, SESSION_DIR_ENV};
use super::OmpAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{doctor_with, search_sessions_with, stats_with, SearchOptions};
use crate::util::{home_dir, to_iso};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct RestoreEnv {
    home: Option<String>,
    session_dir: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        restore_env(HOME_ENV, &self.home);
        restore_env(SESSION_DIR_ENV, &self.session_dir);
    }
}

fn set_env_var(key: &str, value: &str) {
    // SAFETY: callers hold both env locks, so tests do not race on these variables.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env_var(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn restore_env(key: &str, prev: &Option<String>) {
    match prev {
        Some(value) => set_env_var(key, value),
        None => unset_env_var(key),
    }
}

fn with_env<T>(
    home: Option<&str>,
    session_dir: Option<&str>,
    body: impl FnOnce(&OmpAdapter) -> T,
) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let _shared = crate::harnesses::common::CODING_AGENT_SESSION_DIR_LOCK
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    let prev = RestoreEnv {
        home: std::env::var(HOME_ENV).ok(),
        session_dir: std::env::var(SESSION_DIR_ENV).ok(),
    };
    match home {
        Some(value) => set_env_var(HOME_ENV, value),
        None => unset_env_var(HOME_ENV),
    }
    match session_dir {
        Some(value) => set_env_var(SESSION_DIR_ENV, value),
        None => unset_env_var(SESSION_DIR_ENV),
    }
    let _restore = prev;
    body(&OmpAdapter)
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

fn prompt_texts(summary: &SessionSummary) -> Vec<String> {
    iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

fn empty_summary(path: &Path) -> SessionSummary {
    SessionSummary {
        harness: "omp".to_string(),
        session_id: "manual".to_string(),
        path: path.to_path_buf(),
        cwd: String::new(),
        updated: DateTime::<Utc>::from_timestamp(0, 0).unwrap(),
        title: String::new(),
        first_prompt: String::new(),
        last_prompt: String::new(),
        started: None,
        branch: String::new(),
        model: String::new(),
        entrypoint: "cli".to_string(),
        version: String::new(),
        size_bytes: 0,
        variants: "cli".to_string(),
        archived: false,
        ref_id: String::new(),
    }
}

const SESSION_MAIN: &str = "a1b2c3d4-1111-4a1b-8c1d-111111111111";
const SESSION_PLAIN: &str = "b2c3d4e5-2222-4b2c-9d2e-222222222222";
const SESSION_SUBAGENT: &str = "d4e5f6a7-4444-4d4e-8f5a-444444444444";
const PROJECT_MAIN: &str = "/Users/example/projects/omp-demo";
const PROJECT_PLAIN: &str = "/Users/example/projects/omp-notes";
const TITLE_AUTO: &str = "Initial omp title";
const TITLE_MANUAL: &str = "omp adapter handoff";
const EDIT_PATH: &str = "/Users/example/projects/omp-demo/src/adapter.py";
const MODEL_MAIN: &str = "anthropic/claude-opus-4-8";
const MODEL_BARE: &str = "claude-opus-4-8";
const COMPACT_SUMMARY: &str = "The omp schema was mapped before the adapter was written.";
const TOOL_OUTPUT: &str = "OMP_TOOL_SENTINEL";
const INJECTED: &str = "OMP_INJECTED_SENTINEL";
const CUSTOM_NEEDLE: &str = "OMP_CUSTOM_SENTINEL";
const SUBAGENT_PROMPT: &str = "Investigate the failing fixture";
const TODO_SUBJECT: &str = "Verify omp prompt paging";
const MAIN_STEM: &str = "2026-10-27T16-30-00-000Z_a1b2c3d4-1111-4a1b-8c1d-111111111111";
const PLAIN_STEM: &str = "2026-10-20T10-10-00-000Z_b2c3d4e5-2222-4b2c-9d2e-222222222222";

fn parent_value(parent: Option<&str>) -> Value {
    match parent {
        Some(id) => Value::String(id.to_string()),
        None => Value::Null,
    }
}

fn text_content(texts: &[&str]) -> Value {
    Value::Array(
        texts
            .iter()
            .map(|text| json!({"type": "text", "text": text}))
            .collect(),
    )
}

fn message(
    id: &str,
    parent: Option<&str>,
    timestamp: &str,
    role: &str,
    content: Value,
    extra: Value,
) -> Value {
    let mut body = serde_json::Map::new();
    body.insert("role".into(), json!(role));
    body.insert("content".into(), content);
    body.insert("timestamp".into(), json!(0));
    if let Value::Object(extra) = extra {
        body.extend(extra);
    }
    json!({
        "id": id,
        "parentId": parent_value(parent),
        "timestamp": timestamp,
        "type": "message",
        "message": Value::Object(body),
    })
}

fn main_records() -> Vec<Value> {
    vec![
        json!({
            "type": "title",
            "title": TITLE_AUTO,
            "source": "auto",
            "updatedAt": "2026-10-27T16:30:01.000Z",
        }),
        json!({
            "type": "session",
            "version": 3,
            "id": SESSION_MAIN,
            "timestamp": "2026-10-27T16:30:00.000Z",
            "cwd": PROJECT_MAIN,
        }),
        json!({
            "id": "m1",
            "parentId": null,
            "timestamp": "2026-10-27T16:30:01.000Z",
            "type": "model_change",
            "model": MODEL_MAIN,
        }),
        json!({
            "id": "cwd1",
            "parentId": "m1",
            "timestamp": "2026-10-27T16:30:02.000Z",
            "type": "custom",
            "customType": "date-cwd-reminder",
            "data": {"cwd": PROJECT_MAIN, "note": CUSTOM_NEEDLE},
        }),
        message(
            "u1",
            Some("cwd1"),
            "2026-10-27T16:30:03.000Z",
            "user",
            text_content(&["Wire the omp adapter"]),
            json!({"attribution": "user"}),
        ),
        message(
            "a1",
            Some("u1"),
            "2026-10-27T16:30:04.000Z",
            "assistant",
            json!([
                {"type": "thinking", "thinking": "plan", "thinkingSignature": "sig"},
                {"type": "text", "text": "I will write the parser."},
                {"type": "toolCall", "id": "tc1", "name": "write", "arguments": {"path": EDIT_PATH, "content": "pass"}},
            ]),
            json!({
                "model": MODEL_BARE,
                "provider": "anthropic",
                "usage": {
                    "input": 150,
                    "output": 30,
                    "cacheRead": 20,
                    "cacheWrite": 0,
                    "totalTokens": 200,
                    "cost": {"total": 0.0025},
                },
                "stopReason": "toolUse",
            }),
        ),
        message(
            "r1",
            Some("a1"),
            "2026-10-27T16:30:05.000Z",
            "toolResult",
            json!([{"type": "text", "text": format!("output {TOOL_OUTPUT}")}]),
            json!({"toolCallId": "tc1", "toolName": "write", "isError": false}),
        ),
        json!({
            "id": "c1",
            "parentId": "r1",
            "timestamp": "2026-10-27T16:30:06.000Z",
            "type": "compaction",
            "summary": COMPACT_SUMMARY,
            "tokensBefore": 60000,
        }),
        json!({
            "id": "sp1",
            "parentId": "c1",
            "timestamp": "2026-10-27T16:30:07.000Z",
            "type": "custom",
            "customType": "system-prompt-digest",
            "data": {"tokens": 10},
        }),
        message(
            "u2",
            Some("sp1"),
            "2026-10-27T16:30:08.000Z",
            "user",
            text_content(&["继续"]),
            json!({"attribution": "user"}),
        ),
        message(
            "meta1",
            Some("u2"),
            "2026-10-27T16:30:09.000Z",
            "user",
            text_content(&[INJECTED]),
            json!({"attribution": "system"}),
        ),
        message(
            "a2",
            Some("meta1"),
            "2026-10-27T16:30:10.000Z",
            "assistant",
            text_content(&["Continuing the adapter work."]),
            json!({
                "model": MODEL_BARE,
                "provider": "anthropic",
                "usage": {
                    "input": 90,
                    "output": 20,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "totalTokens": 110,
                    "cost": {"total": 0.0013},
                },
                "stopReason": "stop",
            }),
        ),
        message(
            "u3",
            Some("a2"),
            "2026-10-27T16:30:11.000Z",
            "user",
            text_content(&["Check the title fallback"]),
            json!({"attribution": "user"}),
        ),
        message(
            "a3",
            Some("u3"),
            "2026-10-27T16:30:12.000Z",
            "assistant",
            json!([{
                "type": "toolCall",
                "id": "tc2",
                "name": "todo",
                "arguments": {
                    "todos": [
                        {"content": TODO_SUBJECT, "status": "in_progress"},
                        {"content": "Run the suite", "status": "pending"},
                    ]
                },
            }]),
            json!({"model": MODEL_BARE, "provider": "anthropic", "stopReason": "toolUse"}),
        ),
        json!({
            "type": "title_change",
            "title": TITLE_MANUAL,
            "source": "manual",
            "updatedAt": "2026-10-27T16:30:13.000Z",
            "timestamp": "2026-10-27T16:30:13.000Z",
        }),
        message(
            "a4",
            Some("a3"),
            "2026-10-27T16:30:14.000Z",
            "assistant",
            text_content(&["Rate limited."]),
            json!({
                "model": MODEL_BARE,
                "provider": "anthropic",
                "errorMessage": "provider rate limit exceeded",
                "stopReason": "error",
            }),
        ),
    ]
}

fn plain_records() -> Vec<Value> {
    vec![
        json!({
            "type": "session",
            "version": 3,
            "id": SESSION_PLAIN,
            "timestamp": "2026-10-20T10:10:00.000Z",
            "cwd": PROJECT_PLAIN,
        }),
        message(
            "p1",
            None,
            "2026-10-20T10:10:02.000Z",
            "user",
            text_content(&["Sketch the notes layout"]),
            json!({"attribution": "user"}),
        ),
        message(
            "p2",
            Some("p1"),
            "2026-10-20T10:10:03.000Z",
            "assistant",
            text_content(&["Here is a layout."]),
            json!({"model": MODEL_BARE, "provider": "anthropic", "stopReason": "stop"}),
        ),
        message(
            "p3",
            Some("p2"),
            "2026-10-20T10:10:04.000Z",
            "user",
            text_content(&["Tighten the wording"]),
            json!({"attribution": "user"}),
        ),
        message(
            "p4",
            Some("p3"),
            "2026-10-20T10:10:05.000Z",
            "assistant",
            text_content(&["Shortened the copy."]),
            json!({"model": MODEL_BARE, "provider": "anthropic", "stopReason": "stop"}),
        ),
    ]
}

fn subagent_records() -> Vec<Value> {
    vec![
        json!({
            "type": "session",
            "version": 3,
            "id": SESSION_SUBAGENT,
            "timestamp": "2026-10-27T16:31:00.000Z",
            "cwd": PROJECT_MAIN,
        }),
        message(
            "s1",
            None,
            "2026-10-27T16:31:01.000Z",
            "user",
            text_content(&[SUBAGENT_PROMPT]),
            json!({"attribution": "user"}),
        ),
        message(
            "s2",
            Some("s1"),
            "2026-10-27T16:31:02.000Z",
            "assistant",
            text_content(&["Fixture reviewed."]),
            json!({"model": MODEL_BARE, "provider": "anthropic", "stopReason": "stop"}),
        ),
    ]
}

struct StorePaths {
    main: PathBuf,
    plain: PathBuf,
    subagent: PathBuf,
}

fn install_store(root: &Path) -> StorePaths {
    let workspace = root.join("sessions/--Users-example-projects-omp-demo--");
    let main = workspace.join(format!("{MAIN_STEM}.jsonl"));
    let plain = root
        .join("sessions/--Users-example-projects-omp-notes--")
        .join(format!("{PLAIN_STEM}.jsonl"));
    let subagent = workspace.join(MAIN_STEM).join("reviewer.jsonl");
    write_jsonl(&main, &main_records());
    write_jsonl(&plain, &plain_records());
    let mut partial = std::fs::read_to_string(&plain).unwrap();
    partial.push_str(
        "{\"type\":\"message\",\"id\":\"trunc\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"par",
    );
    std::fs::write(&plain, partial).unwrap();
    write_jsonl(&subagent, &subagent_records());
    std::fs::write(workspace.join(format!("{MAIN_STEM}.jsonl.lock.os")), "").unwrap();
    std::fs::write(root.join("history.db"), b"not a session").unwrap();
    write_jsonl(
        &root.join("sessions/root-level.jsonl"),
        &[json!({"type": "session", "id": "root", "cwd": "/ignored"})],
    );
    write_jsonl(
        &workspace.join(".hidden.jsonl"),
        &[json!({"type": "session", "id": "hidden", "cwd": "/ignored"})],
    );
    write_jsonl(
        &root.join("sessions/subagents/secret.jsonl"),
        &[json!({"type": "session", "id": "secret", "cwd": "/ignored"})],
    );
    write_jsonl(
        &root.join("sessions/nested-parent.jsonl"),
        &[json!({"type": "session", "id": "nested-parent"})],
    );
    write_jsonl(
        &root.join("sessions/nested-parent/child.jsonl"),
        &[json!({"type": "session", "id": "child", "cwd": "/ignored"})],
    );
    set_mtime(&main, 1_800_000_000);
    set_mtime(&plain, 1_700_000_000);
    StorePaths {
        main,
        plain,
        subagent,
    }
}

#[test]
fn registry_lists_omp_as_ready() {
    let adapter = lookup_harness("omp").unwrap();
    assert_eq!(adapter.name(), "omp");
    assert_eq!(lookup_harness("oh-my-pi").unwrap().name(), "omp");
    assert_eq!(lookup_harness("OMP").unwrap().name(), "omp");
    assert_eq!(adapter.aliases(), ["omp", "oh-my-pi"]);
    assert_eq!(adapter.variants(), "cli");
    assert_eq!(adapter.store_hint(), "~/.omp/agent/sessions");

    let rows = harness_rows();
    let matched: Vec<_> = rows.iter().filter(|row| row["name"] == "omp").collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "omp, oh-my-pi");
    assert_eq!(matched[0]["variants"], "cli");
    assert_eq!(matched[0]["store"], "~/.omp/agent/sessions");
}

#[test]
fn env_priority_skips_subagents_locks_and_hidden_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("omp-home");
    let paths = install_store(&home);
    let override_dir = tmp.path().join("override-sessions");
    let override_file = override_dir.join("workspace/override.jsonl");
    write_jsonl(
        &override_file,
        &[json!({
            "type": "session",
            "id": "override-id",
            "timestamp": "2026-03-01T00:00:00Z",
            "cwd": "/override",
            "version": 3,
        })],
    );

    let home_str = home.to_str().unwrap();
    let override_str = override_dir.to_str().unwrap();
    with_env(Some(home_str), None, |adapter| {
        assert_eq!(adapter.home(), home);
        assert_eq!(adapter.session_roots(), vec![home.join("sessions")]);
        let listed = adapter.iter_session_paths().unwrap();
        assert_eq!(listed, vec![paths.main.clone(), paths.plain.clone()]);
    });
    with_env(Some(home_str), Some(override_str), |adapter| {
        assert_eq!(adapter.session_roots(), vec![override_dir.clone()]);
        assert_eq!(
            adapter.iter_session_paths().unwrap(),
            vec![override_file.clone()]
        );
    });
    with_env(Some(home_str), Some(""), |adapter| {
        assert_eq!(adapter.session_roots(), vec![home.join("sessions")]);
        assert_eq!(adapter.iter_session_paths().unwrap().len(), 2);
    });
    with_env(Some(""), Some(""), |adapter| {
        let expected = home_dir().unwrap().join(".omp").join("agent");
        assert_eq!(adapter.home(), expected);
        assert_eq!(adapter.session_roots(), vec![expected.join("sessions")]);
    });
    with_env(Some("~/fms-omp-unit"), None, |adapter| {
        let expected = home_dir().unwrap().join("fms-omp-unit");
        assert_eq!(adapter.home(), expected);
        assert_eq!(adapter.session_roots(), vec![expected.join("sessions")]);
    });

    let err = summarize_session(&paths.subagent).unwrap_err();
    assert!(err
        .to_string()
        .contains("Oh My Pi subagent transcript is not a resumable session"));
    assert!(prompt_texts(&empty_summary(&paths.subagent)).is_empty());
    let subagents_dir = home.join("sessions/subagents/secret.jsonl");
    assert!(summarize_session(&subagents_dir)
        .unwrap_err()
        .to_string()
        .contains("subagent"));
}

#[test]
fn synthetic_store_covers_title_attribution_usage_and_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("omp-home");
    let paths = install_store(&home);

    let main = summarize_session(&paths.main).unwrap();
    assert_eq!(main.session_id, SESSION_MAIN);
    assert_eq!(main.cwd, PROJECT_MAIN);
    assert_eq!(main.title, TITLE_MANUAL);
    assert_ne!(main.title, TITLE_AUTO);
    assert_eq!(main.model, MODEL_MAIN);
    assert_eq!(main.version, "3");
    assert!(!main.archived);
    assert_eq!(main.entrypoint, "cli");
    assert_eq!(main.short_ref(), "omp:a1b2c3d4");
    assert_eq!(main.first_prompt, "Wire the omp adapter");
    assert_eq!(main.last_prompt, "Check the title fallback");
    assert_eq!(
        to_iso(main.started).as_deref(),
        Some("2026-10-27T16:30:00Z")
    );
    assert_eq!(
        to_iso(Some(main.updated)).as_deref(),
        Some("2026-10-27T16:30:14Z")
    );

    let detail = load_session(&main).unwrap();
    assert_eq!(detail.summary.title, TITLE_MANUAL);
    assert_eq!(detail.summary.model, MODEL_MAIN);
    assert_eq!(detail.compact_summary, COMPACT_SUMMARY);
    assert_eq!(detail.turn_count, 3);
    assert_eq!(
        detail
            .todos
            .iter()
            .map(|todo| (todo.subject.as_str(), todo.status.as_str()))
            .collect::<Vec<_>>(),
        vec![(TODO_SUBJECT, "in_progress"), ("Run the suite", "pending")]
    );
    assert!(detail.todos.iter().all(|todo| todo.id.is_none()));
    assert_eq!(detail.edited_files.len(), 1);
    assert_eq!(detail.edited_files[0].path, EDIT_PATH);
    assert_eq!(detail.edited_files[0].count, 1);
    assert_eq!(detail.tool_counts.get("write"), Some(&1));
    assert_eq!(detail.tool_counts.get("todo"), Some(&1));
    assert_eq!(detail.exchanges.len(), 3);
    assert_eq!(detail.exchanges[0].user_text, "Wire the omp adapter");
    assert_eq!(
        detail.exchanges[0].assistant_texts,
        vec!["I will write the parser.".to_string()]
    );
    assert!(!detail.exchanges[0].assistant_texts[0].contains("plan"));
    assert_eq!(
        detail.exchanges[0]
            .tools
            .iter()
            .map(|tool| (tool.name.as_str(), tool.detail.as_str()))
            .collect::<Vec<_>>(),
        vec![("write", EDIT_PATH)]
    );
    assert_eq!(detail.exchanges[1].user_text, "继续");
    assert_eq!(
        detail.exchanges[1].assistant_texts,
        vec!["Continuing the adapter work.".to_string()]
    );
    assert_eq!(
        detail.exchanges[2].assistant_texts,
        vec!["Rate limited.\nprovider rate limit exceeded".to_string()]
    );
    assert_eq!(
        detail
            .recent_tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["write", "todo"]
    );

    let prompts = prompt_texts(&main);
    assert_eq!(
        prompts,
        vec![
            "Wire the omp adapter".to_string(),
            "继续".to_string(),
            "Check the title fallback".to_string(),
        ]
    );
    let joined = prompts.join("\n");
    assert!(!joined.contains(TOOL_OUTPUT));
    assert!(!joined.contains(INJECTED));
    assert!(!joined.contains(CUSTOM_NEEDLE));
    assert!(!joined.contains(COMPACT_SUMMARY));
    assert!(!joined.contains(SUBAGENT_PROMPT));

    let usage = usage_summary(&main).unwrap().unwrap();
    assert_eq!(usage.tokens_input, Some(240));
    assert_eq!(usage.tokens_output, Some(50));
    assert_eq!(usage.tokens_cache_read, Some(20));
    assert_eq!(usage.cost, Some(0.0025 + 0.0013));

    assert_eq!(
        OmpAdapter.resume_argv(&main).unwrap(),
        vec![
            "omp".to_string(),
            "--resume".to_string(),
            SESSION_MAIN.to_string()
        ]
    );

    let plain = summarize_session(&paths.plain).unwrap();
    assert_eq!(plain.session_id, SESSION_PLAIN);
    assert_eq!(plain.model, MODEL_BARE);
    assert_eq!(plain.title, "Tighten the wording");
    assert_eq!(
        prompt_texts(&plain),
        vec![
            "Sketch the notes layout".to_string(),
            "Tighten the wording".to_string()
        ]
    );
    assert!(usage_summary(&plain).unwrap().is_none());

    let home_str = home.to_str().unwrap();
    with_env(Some(home_str), None, |_adapter| {
        let adapter: Arc<dyn HarnessAdapter> = Arc::new(OmpAdapter);
        let adapters = [adapter.clone()];
        let doc = doctor_with(&adapters, false);
        assert_eq!(doc["stores"][0]["candidates"], 2);
        assert_eq!(doc["stores"][0]["readable"], 2);
        assert_eq!(doc["stores"][0]["skipped"], 0);

        let all = search_sessions_with(
            &adapters,
            &SearchOptions {
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(
            all.results
                .iter()
                .map(|item| item.short_ref())
                .collect::<Vec<_>>(),
            vec!["omp:a1b2c3d4".to_string(), "omp:b2c3d4e5".to_string()]
        );
        let archived = search_sessions_with(
            &adapters,
            &SearchOptions {
                limit: 0,
                include_archived: true,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(archived.results.len(), 2);

        let shallow = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec![TOOL_OUTPUT.into()],
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert!(shallow.results.is_empty());
        let deep = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec![TOOL_OUTPUT.into()],
                limit: 0,
                deep: true,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(deep.results.len(), 1);
        assert_eq!(deep.results[0].short_ref(), "omp:a1b2c3d4");

        let subagent = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec![SUBAGENT_PROMPT.into()],
                limit: 0,
                deep: true,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert!(subagent.results.is_empty());

        let rows = stats_with(&adapters, None, None, true).unwrap();
        assert_eq!(rows[0]["sessions"], 2);
        assert_eq!(rows[0]["sessions_with_usage"], 1);
        assert_eq!(rows[0]["tokens_input"], 240);
        assert_eq!(rows[0]["tokens_output"], 50);
        assert_eq!(rows[0]["tokens_cache_read"], 20);
        assert_eq!(rows[0]["cost_usd"], json!(0.0025 + 0.0013));
    });

    let empty = tmp.path().join("empty-omp-home");
    std::fs::create_dir_all(&empty).unwrap();
    with_env(Some(empty.to_str().unwrap()), None, |_adapter| {
        let adapter: Arc<dyn HarnessAdapter> = Arc::new(OmpAdapter);
        let doc = doctor_with(std::slice::from_ref(&adapter), false);
        assert_eq!(doc["stores"][0]["candidates"], 0);
        assert_eq!(doc["stores"][0]["readable"], 0);
    });
}

#[test]
fn attribution_filter_keeps_user_and_drops_custom() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("attribution.jsonl");
    write_jsonl(
        &path,
        &[
            json!({
                "type": "session",
                "id": "attr-session",
                "timestamp": "2026-04-01T00:00:00Z",
                "cwd": "/work",
                "version": 3,
            }),
            message(
                "u-user",
                None,
                "2026-04-01T00:00:01Z",
                "user",
                text_content(&["keep user"]),
                json!({"attribution": "user"}),
            ),
            message(
                "u-missing",
                None,
                "2026-04-01T00:00:02Z",
                "user",
                text_content(&["keep missing"]),
                json!({}),
            ),
            message(
                "u-case",
                None,
                "2026-04-01T00:00:03Z",
                "user",
                text_content(&["keep spaced"]),
                json!({"attribution": " User "}),
            ),
            message(
                "u-blank",
                None,
                "2026-04-01T00:00:04Z",
                "user",
                text_content(&["keep blank"]),
                json!({"attribution": ""}),
            ),
            message(
                "u-system",
                None,
                "2026-04-01T00:00:05Z",
                "user",
                text_content(&["drop system"]),
                json!({"attribution": "system"}),
            ),
            message(
                "u-custom",
                None,
                "2026-04-01T00:00:06Z",
                "user",
                text_content(&["drop custom attribution"]),
                json!({"attribution": "custom"}),
            ),
            json!({
                "type": "custom",
                "timestamp": "2026-04-01T00:00:07Z",
                "customType": "date-cwd-reminder",
                "data": {"text": "drop custom record"},
            }),
            message(
                "tool",
                None,
                "2026-04-01T00:00:08Z",
                "toolResult",
                text_content(&["drop tool result"]),
                json!({}),
            ),
            message(
                "u-reminder",
                None,
                "2026-04-01T00:00:09Z",
                "user",
                text_content(&["Before <system-reminder>hidden</system-reminder> after"]),
                json!({"attribution": "user"}),
            ),
            message(
                "dup",
                None,
                "2026-04-01T00:00:10Z",
                "user",
                text_content(&["first duplicate"]),
                json!({"attribution": "user"}),
            ),
            message(
                "dup",
                None,
                "2026-04-01T00:00:11Z",
                "user",
                text_content(&["second duplicate"]),
                json!({"attribution": "user"}),
            ),
        ],
    );
    let summary = summarize_session(&path).unwrap();
    assert_eq!(
        prompt_texts(&summary),
        vec![
            "keep user".to_string(),
            "keep missing".to_string(),
            "keep spaced".to_string(),
            "keep blank".to_string(),
            "Before  after".to_string(),
            "first duplicate".to_string(),
        ]
    );
}

#[test]
fn title_change_wins_and_generic_title_falls_back_only_while_summarizing() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("generic-title.jsonl");
    write_jsonl(
        &path,
        &[
            json!({
                "type": "session",
                "id": "generic-session",
                "timestamp": "2026-05-01T00:00:00Z",
                "cwd": "/work",
                "version": 3,
            }),
            json!({
                "type": "title",
                "timestamp": "2026-05-01T00:00:01Z",
                "title": "Early specific title",
            }),
            message(
                "u",
                None,
                "2026-05-01T00:00:02Z",
                "user",
                text_content(&["Real work on the parser"]),
                json!({"attribution": "user"}),
            ),
            json!({
                "type": "title_change",
                "timestamp": "2026-05-01T00:00:03Z",
                "title": "继续",
            }),
        ],
    );
    let summary = summarize_session(&path).unwrap();
    assert_eq!(summary.title, "Real work on the parser");
    let detail = load_session(&summary).unwrap();
    assert_eq!(detail.summary.title, "继续");

    let missing = tmp.path().join("2026-01-01T00-00-00-000Z_from-file.jsonl");
    write_jsonl(
        &missing,
        &[json!({
            "type": "session",
            "timestamp": "2026-01-01T00:00:00Z",
            "cwd": "/work",
            "version": 3,
        })],
    );
    let fallback = summarize_session(&missing).unwrap();
    assert_eq!(fallback.session_id, "from-file");
    assert_eq!(fallback.title, "from-file");
    assert_eq!(
        OmpAdapter.session_id_for(Path::new(
            "/tmp/2026-10-27T16-30-00-000Z_a1b2c3d4-1111-4a1b-8c1d-111111111111.jsonl"
        )),
        SESSION_MAIN
    );
    assert_eq!(
        OmpAdapter.session_id_for(Path::new("/tmp/weird_name_here.jsonl")),
        "name_here"
    );
    assert_eq!(
        OmpAdapter.resume_argv(&fallback).unwrap(),
        vec![
            "omp".to_string(),
            "--resume".to_string(),
            "from-file".to_string()
        ]
    );
}

#[test]
fn zero_usage_is_kept_and_bool_tokens_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("usage.jsonl");
    write_jsonl(
        &path,
        &[
            json!({
                "type": "session",
                "id": "usage-session",
                "timestamp": "2026-08-01T00:00:00Z",
                "cwd": "/work",
                "version": 3,
            }),
            message(
                "a",
                None,
                "2026-08-01T00:00:01Z",
                "assistant",
                text_content(&["done"]),
                json!({
                    "usage": {
                        "input": 0,
                        "output": false,
                        "cacheRead": 0,
                        "cacheWrite": 9,
                        "cost": {"total": 0},
                    },
                }),
            ),
        ],
    );
    let summary = summarize_session(&path).unwrap();
    let usage = usage_summary(&summary).unwrap().unwrap();
    assert_eq!(usage.tokens_input, Some(0));
    assert_eq!(usage.tokens_output, None);
    assert_eq!(usage.tokens_cache_read, Some(0));
    assert_eq!(usage.cost, Some(0.0));
}

#[test]
fn relative_edits_and_unicode_prompts_stay_char_bounded() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("edits.jsonl");
    let long = "测".repeat(4_500);
    write_jsonl(
        &path,
        &[
            json!({
                "type": "session",
                "id": "edit-session",
                "timestamp": "2026-06-01T00:00:00Z",
                "cwd": PROJECT_MAIN,
                "version": 3,
            }),
            message(
                "u",
                None,
                "2026-06-01T00:00:01Z",
                "user",
                Value::String(long),
                json!({"attribution": "user"}),
            ),
            message(
                "a",
                Some("u"),
                "2026-06-01T00:00:02Z",
                "assistant",
                json!([
                    {"type": "toolCall", "name": "edit", "arguments": {"path": "src/adapter.py"}},
                    {"type": "toolCall", "name": "edit", "arguments": {"path": "src/adapter.py"}},
                    {"type": "toolCall", "name": "notebook_edit", "arguments": {"notebook_path": "notes.ipynb"}},
                    {"type": "toolCall", "name": "TodoWrite", "arguments": {"todos": [
                        {"content": "Ship the notes", "status": "done"},
                        {"subject": "Skip blanks", "status": "pending"},
                    ]}},
                    {"type": "toolCall", "name": "TodoWrite", "arguments": {"todos": []}},
                ]),
                json!({}),
            ),
        ],
    );
    let summary = summarize_session(&path).unwrap();
    assert_eq!(prompt_texts(&summary)[0].chars().count(), 4_500);
    assert_eq!(summary.first_prompt.chars().count(), 4_000);
    assert!(summary.first_prompt.ends_with('…'));
    assert!(summary.first_prompt.starts_with('测'));

    let detail = load_session(&summary).unwrap();
    assert_eq!(
        detail
            .edited_files
            .iter()
            .map(|file| (file.path.as_str(), file.count))
            .collect::<Vec<_>>(),
        vec![
            ("/Users/example/projects/omp-demo/src/adapter.py", 2),
            ("/Users/example/projects/omp-demo/notes.ipynb", 1),
        ]
    );
    assert_eq!(
        detail
            .todos
            .iter()
            .map(|todo| (todo.subject.as_str(), todo.status.as_str()))
            .collect::<Vec<_>>(),
        vec![("Ship the notes", "completed"), ("Skip blanks", "pending")]
    );
    assert_eq!(detail.exchanges[0].user_text.chars().count(), 4_000);
}

#[test]
fn large_file_summary_stays_in_head_and_tail_while_load_streams() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("large.jsonl");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut file = std::fs::File::create(&path).unwrap();
    let write_record = |file: &mut std::fs::File, record: &Value| {
        writeln!(file, "{}", serde_json::to_string(record).unwrap()).unwrap();
    };
    write_record(
        &mut file,
        &json!({
            "type": "session",
            "id": "bounded-session",
            "version": 1,
            "timestamp": "2026-01-01T00:00:00Z",
            "cwd": "/Users/example/bounded",
        }),
    );
    write_record(
        &mut file,
        &json!({
            "type": "title",
            "timestamp": "2026-01-01T00:00:01Z",
            "title": "Head title",
        }),
    );
    write_record(
        &mut file,
        &json!({
            "type": "model_change",
            "timestamp": "2026-01-01T00:00:02Z",
            "model": "provider/head",
        }),
    );
    write_record(
        &mut file,
        &message(
            "head-user",
            None,
            "2026-01-02T00:00:00Z",
            "user",
            text_content(&["Head prompt about loaders"]),
            json!({"attribution": "user"}),
        ),
    );
    file.write_all(b"\xff\xfe not-json\n").unwrap();
    write_record(
        &mut file,
        &message(
            "head-assistant",
            Some("head-user"),
            "2026-01-02T00:00:01Z",
            "assistant",
            text_content(&["head reply"]),
            json!({
                "model": "head-assistant-model",
                "usage": {"input": 10, "output": 1, "cacheRead": 2, "cost": {"total": 0.5}},
            }),
        ),
    );
    let fillers = HEAD_RECORDS - 6;
    for index in 0..fillers {
        write_record(
            &mut file,
            &json!({
                "type": "custom",
                "id": format!("pad-{index}"),
                "timestamp": "2026-01-01T00:00:00Z",
                "customType": "pad",
                "data": {"text": "filler"},
            }),
        );
    }
    write_record(
        &mut file,
        &message(
            "middle-user",
            None,
            "2026-06-01T00:00:00Z",
            "user",
            text_content(&["MIDDLE_SENTINEL"]),
            json!({"attribution": "user"}),
        ),
    );
    write_record(
        &mut file,
        &message(
            "middle-assistant",
            Some("middle-user"),
            "2026-06-01T00:00:01Z",
            "assistant",
            text_content(&["middle reply"]),
            json!({
                "model": "middle-model",
                "usage": {"input": 7, "output": 3, "cacheRead": 4, "cacheWrite": 99, "cost": {"total": 0.25}},
            }),
        ),
    );
    write_record(
        &mut file,
        &json!({
            "type": "compaction",
            "id": "middle-compact",
            "timestamp": "2026-06-01T00:00:02Z",
            "summary": "MIDDLE_COMPACTION",
        }),
    );
    write_record(
        &mut file,
        &json!({
            "type": "title_change",
            "id": "middle-title",
            "timestamp": "2026-06-01T00:00:03Z",
            "title": "Middle title",
        }),
    );
    file.write_all(br#"{"type":"custom","id":"huge","data":{"text":""#)
        .unwrap();
    let chunk = vec![b'x'; 64 * 1024];
    let mut remaining = 1_600_000usize;
    while remaining > 0 {
        let size = remaining.min(chunk.len());
        file.write_all(&chunk[..size]).unwrap();
        remaining -= size;
    }
    file.write_all(b"\"}}\n").unwrap();
    write_record(
        &mut file,
        &message(
            "tail-user",
            None,
            "2026-02-01T00:00:00Z",
            "user",
            text_content(&["Tail prompt about paging"]),
            json!({"attribution": "user"}),
        ),
    );
    write_record(
        &mut file,
        &message(
            "tail-assistant",
            Some("tail-user"),
            "2026-02-01T00:00:01Z",
            "assistant",
            text_content(&["tail reply"]),
            json!({"model": "tail-bare", "usage": {"input": true, "cacheWrite": 50}}),
        ),
    );
    write_record(
        &mut file,
        &json!({
            "type": "title_change",
            "timestamp": "2026-02-01T00:00:02Z",
            "title": "Tail title",
        }),
    );
    writeln!(file, "{{\"type\":").unwrap();
    drop(file);

    let summary = summarize_session(&path).unwrap();
    assert_eq!(summary.first_prompt, "Head prompt about loaders");
    assert_eq!(summary.last_prompt, "Tail prompt about paging");
    assert_eq!(summary.title, "Tail title");
    assert_eq!(summary.model, "tail-bare");
    assert_eq!(
        to_iso(Some(summary.updated)).as_deref(),
        Some("2026-02-01T00:00:02Z")
    );
    assert!(!summary.first_prompt.contains("MIDDLE_SENTINEL"));
    assert!(!summary.last_prompt.contains("MIDDLE_SENTINEL"));
    assert!(!summary.title.contains("Middle"));

    let prompts = prompt_texts(&summary);
    assert_eq!(
        prompts,
        vec![
            "Head prompt about loaders".to_string(),
            "MIDDLE_SENTINEL".to_string(),
            "Tail prompt about paging".to_string(),
        ]
    );
    assert!(!prompts
        .iter()
        .any(|text| text.contains("MIDDLE_COMPACTION")));

    let detail = load_session(&summary).unwrap();
    assert_eq!(detail.summary.title, "Tail title");
    assert_eq!(detail.summary.model, "provider/head");
    assert_eq!(detail.compact_summary, "MIDDLE_COMPACTION");
    assert_eq!(
        to_iso(Some(detail.summary.updated)).as_deref(),
        Some("2026-06-01T00:00:03Z")
    );

    let usage = usage_summary(&summary).unwrap().unwrap();
    assert_eq!(usage.tokens_input, Some(17));
    assert_eq!(usage.tokens_output, Some(4));
    assert_eq!(usage.tokens_cache_read, Some(6));
    assert_eq!(usage.cost, Some(0.75));

    let only_bad = tmp.path().join("only-bad.jsonl");
    std::fs::write(&only_bad, b"\xff\xfe\n{\"type\":").unwrap();
    let err = summarize_session(&only_bad).unwrap_err();
    assert!(err
        .to_string()
        .contains("cannot read Oh My Pi session transcript"));

    let recovered = tmp.path().join("recovered.jsonl");
    let mut recovered_bytes = b"\xff\xfe\n".to_vec();
    recovered_bytes.extend(
        serde_json::to_string(&json!({
            "type": "session",
            "id": "recovered",
            "timestamp": "2026-07-01T00:00:00Z",
            "cwd": "/work",
            "version": 3,
        }))
        .unwrap()
        .bytes(),
    );
    recovered_bytes.extend(b"\n");
    recovered_bytes.extend(
        serde_json::to_string(&message(
            "u",
            None,
            "2026-07-01T00:01:00Z",
            "user",
            text_content(&["recovered prompt"]),
            json!({"attribution": "user"}),
        ))
        .unwrap()
        .bytes(),
    );
    recovered_bytes.extend(b"\n{\"type\":\"message\"");
    std::fs::write(&recovered, recovered_bytes).unwrap();
    let recovered_summary = summarize_session(&recovered).unwrap();
    assert_eq!(
        prompt_texts(&recovered_summary),
        vec!["recovered prompt".to_string()]
    );
    assert_eq!(
        to_iso(recovered_summary.started).as_deref(),
        Some("2026-07-01T00:00:00Z")
    );
}
