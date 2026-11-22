use super::loader::{iter_prompts, load_session, summarize_session, usage_summary, HEAD_RECORDS};
use super::store::{HOME_ENV, SESSION_DIR_ENV};
use super::PiAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{doctor_with, search_sessions_with, stats_with, SearchOptions};
use crate::util::{home_dir, to_iso};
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
    // SAFETY: `ENV_LOCK` serializes every test that touches Pi environment variables.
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
    body: impl FnOnce(&PiAdapter) -> T,
) -> T {
    let _lock = ENV_LOCK.lock().unwrap();
    let _shared = crate::harnesses::common::CODING_AGENT_SESSION_DIR_LOCK
        .lock()
        .unwrap();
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
    body(&PiAdapter)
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

const SESSION_MAIN: &str = "a1b2c3d4-1111-4a1b-8c1d-111111111111";
const SESSION_PLAIN: &str = "b2c3d4e5-2222-4b2c-9d2e-222222222222";
const PROJECT_MAIN: &str = "/Users/example/projects/pi-demo";
const PROJECT_PLAIN: &str = "/Users/example/projects/pi-notes";
const TITLE_MAIN: &str = "Pi loader handoff";
const EDIT_PATH: &str = "/Users/example/projects/pi-demo/src/loader.py";
const MODEL_MAIN: &str = "openrouter/free";
const COMPACT_SUMMARY: &str = "Earlier work moved the loader into the adapter layer.";
const STALE_COMPACT: &str = "stale compaction that must not win";
const TOOL_OUTPUT: &str = "PI_TOOL_SENTINEL";
const INJECTED: &str = "PI_INJECTED_SENTINEL";
const TODO_SUBJECT: &str = "Verify prompt paging";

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
            "type": "session",
            "version": 3,
            "id": SESSION_MAIN,
            "timestamp": "2026-10-27T15:30:00.000Z",
            "cwd": PROJECT_MAIN,
        }),
        json!({
            "id": "m1",
            "parentId": null,
            "timestamp": "2026-10-27T15:30:01.000Z",
            "type": "model_change",
            "provider": "openrouter",
            "modelId": "free",
        }),
        message(
            "child-before-parent",
            Some("not-yet-written"),
            "2026-10-27T15:30:02.000Z",
            "user",
            text_content(&["Refactor the session loader"]),
            json!({}),
        ),
        message(
            "a1",
            Some("child-before-parent"),
            "2026-10-27T15:30:03.000Z",
            "assistant",
            json!([
                {"type": "thinking", "thinking": "internal reasoning"},
                {"type": "text", "text": "I will inspect the loader first."},
                {"type": "toolCall", "id": "tc1", "name": "bash", "arguments": {"command": "rg session_loader src"}},
            ]),
            json!({
                "model": MODEL_MAIN,
                "provider": "openrouter",
                "usage": {
                    "input": 120,
                    "output": 40,
                    "cacheRead": 10,
                    "cacheWrite": 0,
                    "totalTokens": 170,
                    "cost": {"total": 0.0012},
                },
                "stopReason": "toolUse",
            }),
        ),
        message(
            "r1",
            Some("a1"),
            "2026-10-27T15:30:04.000Z",
            "toolResult",
            json!([{"type": "text", "text": format!("output {TOOL_OUTPUT}")}]),
            json!({"toolCallId": "tc1", "toolName": "bash", "isError": false}),
        ),
        message(
            "a2",
            Some("r1"),
            "2026-10-27T15:30:05.000Z",
            "assistant",
            json!([
                {"type": "toolCall", "id": "tc2", "name": "edit", "arguments": {"path": EDIT_PATH, "oldText": "a", "newText": "b"}},
            ]),
            json!({"model": MODEL_MAIN, "provider": "openrouter", "stopReason": "toolUse"}),
        ),
        json!({
            "id": "c0",
            "parentId": "a2",
            "timestamp": "2026-10-27T15:30:05.500Z",
            "type": "compaction",
            "summary": STALE_COMPACT,
            "tokensBefore": 10,
        }),
        json!({
            "id": "c1",
            "parentId": "c0",
            "timestamp": "2026-10-27T15:30:06.000Z",
            "type": "compaction",
            "summary": COMPACT_SUMMARY,
            "firstKeptEntryId": "a2",
            "tokensBefore": 50000,
        }),
        json!({
            "id": "cm1",
            "parentId": "c1",
            "timestamp": "2026-10-27T15:30:07.000Z",
            "type": "custom_message",
            "customType": "demo-extension",
            "content": format!("Injected {INJECTED}"),
            "display": true,
        }),
        message(
            "u2",
            Some("cm1"),
            "2026-10-27T15:30:08.000Z",
            "user",
            text_content(&["继续", "<system-reminder>hidden reminder</system-reminder>"]),
            json!({}),
        ),
        message(
            "a3",
            Some("u2"),
            "2026-10-27T15:30:09.000Z",
            "assistant",
            text_content(&["Continuing the refactor."]),
            json!({
                "model": MODEL_MAIN,
                "provider": "openrouter",
                "usage": {
                    "input": 80,
                    "output": 20,
                    "cacheRead": 0,
                    "cacheWrite": 0,
                    "totalTokens": 100,
                    "cost": {"total": 0.0008},
                },
                "stopReason": "stop",
            }),
        ),
        message(
            "u3",
            Some("a3"),
            "2026-10-27T15:30:10.000Z",
            "user",
            text_content(&["Add synthetic paging tests"]),
            json!({}),
        ),
        message(
            "a4",
            Some("u3"),
            "2026-10-27T15:30:11.000Z",
            "assistant",
            json!([{
                "type": "toolCall",
                "id": "tc3",
                "name": "todo",
                "arguments": {
                    "todos": [
                        {"content": TODO_SUBJECT, "status": "in_progress"},
                        {"content": "Run the suite", "status": "pending"},
                    ]
                }
            }]),
            json!({"model": MODEL_MAIN, "provider": "openrouter", "stopReason": "toolUse"}),
        ),
        json!({
            "id": "info1",
            "parentId": "a4",
            "timestamp": "2026-10-27T15:30:12.000Z",
            "type": "session_info",
            "name": TITLE_MAIN,
        }),
        message(
            "a5",
            Some("info1"),
            "2026-10-27T15:30:14.000Z",
            "assistant",
            text_content(&["Rate limited."]),
            json!({
                "model": MODEL_MAIN,
                "provider": "openrouter",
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
            "timestamp": "2026-10-20T09:10:00.000Z",
            "cwd": PROJECT_PLAIN,
        }),
        message(
            "p1",
            None,
            "2026-10-20T09:10:02.000Z",
            "user",
            text_content(&["Draft a small note"]),
            json!({}),
        ),
        message(
            "p2",
            Some("p1"),
            "2026-10-20T09:10:03.000Z",
            "assistant",
            text_content(&["Here is a draft."]),
            json!({"model": MODEL_MAIN, "provider": "openrouter", "stopReason": "stop"}),
        ),
        message(
            "p3",
            Some("p2"),
            "2026-10-20T09:10:04.000Z",
            "user",
            text_content(&["Polish the opening line"]),
            json!({}),
        ),
        message(
            "p4",
            Some("p3"),
            "2026-10-20T09:10:05.000Z",
            "assistant",
            text_content(&["Tightened the opening."]),
            json!({"model": MODEL_MAIN, "provider": "openrouter", "stopReason": "stop"}),
        ),
    ]
}

fn install_store(root: &Path) -> (PathBuf, PathBuf) {
    let main = root.join(format!(
        "sessions/--Users-example-projects-pi-demo--/2026-10-27T15-30-00-000Z_{SESSION_MAIN}.jsonl"
    ));
    let plain = root.join(format!(
        "sessions/--Users-example-projects-pi-notes--/2026-10-20T09-10-00-000Z_{SESSION_PLAIN}.jsonl"
    ));
    write_jsonl(&main, &main_records());
    write_jsonl(&plain, &plain_records());
    let mut partial = std::fs::read_to_string(&plain).unwrap();
    partial.push_str("{\"type\":\"message\",\"id\":\"trunc\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"par");
    std::fs::write(&plain, partial).unwrap();
    set_mtime(&main, 1_800_000_000);
    set_mtime(&plain, 1_700_000_000);

    write_jsonl(
        &root.join("sessions/root-level.jsonl"),
        &[json!({"type": "session", "id": "root", "cwd": "/ignored"})],
    );
    write_jsonl(
        &root.join("sessions/--Users-example-projects-pi-demo--/.hidden.jsonl"),
        &[json!({"type": "session", "id": "hidden", "cwd": "/ignored"})],
    );
    write_jsonl(
        &root.join("sessions/--Users-example-projects-pi-demo--/nested/extra.jsonl"),
        &[json!({"type": "session", "id": "nested", "cwd": "/ignored"})],
    );
    (main, plain)
}

#[test]
fn registry_lists_pi_as_ready() {
    let adapter = lookup_harness("pi").unwrap();
    assert_eq!(adapter.name(), "pi");
    assert_eq!(lookup_harness("pi-cli").unwrap().name(), "pi");
    assert_eq!(lookup_harness("PI").unwrap().name(), "pi");
    assert_eq!(adapter.aliases(), ["pi", "pi-cli"]);
    assert_eq!(adapter.variants(), "cli");
    assert_eq!(adapter.store_hint(), "~/.pi/agent/sessions");

    let rows = harness_rows();
    let matched: Vec<_> = rows.iter().filter(|row| row["name"] == "pi").collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "pi, pi-cli");
    assert_eq!(matched[0]["variants"], "cli");
    assert_eq!(matched[0]["store"], "~/.pi/agent/sessions");
    assert!(rows
        .iter()
        .any(|row| row["name"] == "cline-vscode" && row["status"] == "planned"));
}

#[test]
fn env_priority_and_listing_ignore_nested_and_hidden_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("pi-home");
    let (main, _plain) = install_store(&home);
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
        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths.len(), 2);
        assert_eq!(paths[0], main);
        assert!(paths
            .iter()
            .all(|path| !path.to_string_lossy().contains("hidden")));
        assert!(paths
            .iter()
            .all(|path| !path.to_string_lossy().contains("nested")));
        assert!(paths
            .iter()
            .all(|path| path.file_name().unwrap() != "root-level.jsonl"));
    });
    with_env(Some(home_str), Some(override_str), |adapter| {
        assert_eq!(adapter.session_roots(), vec![override_dir.clone()]);
        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths, vec![override_file.clone()]);
    });
    with_env(Some(home_str), Some(""), |adapter| {
        assert_eq!(adapter.session_roots(), vec![home.join("sessions")]);
        assert_eq!(adapter.iter_session_paths().unwrap().len(), 2);
    });
    with_env(Some(""), Some(""), |adapter| {
        let expected = home_dir().unwrap().join(".pi").join("agent");
        assert_eq!(adapter.home(), expected);
        assert_eq!(adapter.session_roots(), vec![expected.join("sessions")]);
    });
    with_env(Some("~/fms-pi-unit"), None, |adapter| {
        let expected = home_dir().unwrap().join("fms-pi-unit");
        assert_eq!(adapter.home(), expected);
        assert_eq!(adapter.session_roots(), vec![expected.join("sessions")]);
    });
}

#[test]
fn synthetic_store_digest_prompts_usage_and_resume() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("pi-home");
    let (main_path, plain_path) = install_store(&home);

    let main = summarize_session(&main_path).unwrap();
    assert_eq!(main.session_id, SESSION_MAIN);
    assert_eq!(main.cwd, PROJECT_MAIN);
    assert_eq!(main.title, TITLE_MAIN);
    assert_eq!(main.model, MODEL_MAIN);
    assert_eq!(main.version, "3");
    assert!(!main.archived);
    assert_eq!(main.entrypoint, "cli");
    assert_eq!(main.short_ref(), "pi:a1b2c3d4");
    assert_eq!(main.first_prompt, "Refactor the session loader");
    assert_eq!(main.last_prompt, "Add synthetic paging tests");
    assert_eq!(
        to_iso(main.started).as_deref(),
        Some("2026-10-27T15:30:00Z")
    );
    assert_eq!(
        to_iso(Some(main.updated)).as_deref(),
        Some("2026-10-27T15:30:14Z")
    );

    let detail = load_session(&main).unwrap();
    assert_eq!(detail.summary.title, TITLE_MAIN);
    assert_eq!(detail.compact_summary, COMPACT_SUMMARY);
    assert!(!detail.compact_summary.contains(STALE_COMPACT));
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
    assert_eq!(detail.tool_counts.get("bash"), Some(&1));
    assert_eq!(detail.tool_counts.get("edit"), Some(&1));
    assert_eq!(detail.tool_counts.get("todo"), Some(&1));
    assert_eq!(detail.exchanges.len(), 3);
    assert_eq!(detail.exchanges[0].user_text, "Refactor the session loader");
    assert_eq!(
        detail.exchanges[0].assistant_texts,
        vec!["I will inspect the loader first.".to_string()]
    );
    assert!(!detail.exchanges[0].assistant_texts[0].contains("internal reasoning"));
    assert_eq!(
        detail.exchanges[0]
            .tools
            .iter()
            .map(|tool| (tool.name.as_str(), tool.detail.as_str()))
            .collect::<Vec<_>>(),
        vec![("bash", "rg session_loader src"), ("edit", EDIT_PATH)]
    );
    assert_eq!(detail.exchanges[1].user_text, "继续");
    assert_eq!(
        detail.exchanges[2].assistant_texts,
        vec!["Rate limited.\nprovider rate limit exceeded".to_string()]
    );
    assert_eq!(detail.recent_tools.len(), 3);

    let prompts = prompt_texts(&main);
    assert_eq!(
        prompts,
        vec![
            "Refactor the session loader".to_string(),
            "继续".to_string(),
            "Add synthetic paging tests".to_string(),
        ]
    );
    let joined = prompts.join("\n");
    assert!(!joined.contains(TOOL_OUTPUT));
    assert!(!joined.contains(INJECTED));
    assert!(!joined.contains(COMPACT_SUMMARY));
    assert!(!joined.contains("hidden reminder"));
    let listed = iter_prompts(&main).unwrap().collect::<Vec<_>>();
    assert_eq!(
        to_iso(listed[0].timestamp).as_deref(),
        Some("2026-10-27T15:30:02Z")
    );

    let usage = usage_summary(&main).unwrap().unwrap();
    assert_eq!(usage.tokens_input, Some(200));
    assert_eq!(usage.tokens_output, Some(60));
    assert_eq!(usage.tokens_cache_read, Some(10));
    assert_eq!(usage.cost, Some(0.0012 + 0.0008));

    assert_eq!(
        PiAdapter.resume_argv(&main).unwrap(),
        vec![
            "pi".to_string(),
            "--session".to_string(),
            SESSION_MAIN.to_string()
        ]
    );

    let plain = summarize_session(&plain_path).unwrap();
    assert_eq!(plain.session_id, SESSION_PLAIN);
    assert_eq!(plain.title, "Polish the opening line");
    assert_eq!(
        prompt_texts(&plain),
        vec![
            "Draft a small note".to_string(),
            "Polish the opening line".to_string()
        ]
    );
    assert!(usage_summary(&plain).unwrap().is_none());

    let home_str = home.to_str().unwrap();
    with_env(Some(home_str), None, |_adapter| {
        let adapter: Arc<dyn HarnessAdapter> = Arc::new(PiAdapter);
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
            vec!["pi:a1b2c3d4".to_string(), "pi:b2c3d4e5".to_string()]
        );

        let paging = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec!["paging".into()],
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(paging.results.len(), 1);
        assert_eq!(paging.results[0].short_ref(), "pi:a1b2c3d4");

        let by_cwd = search_sessions_with(
            &adapters,
            &SearchOptions {
                cwd: Some(PROJECT_PLAIN.into()),
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(by_cwd.results[0].short_ref(), "pi:b2c3d4e5");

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

        let rows = stats_with(&adapters, None, None, true).unwrap();
        assert_eq!(rows[0]["sessions"], 2);
        assert_eq!(rows[0]["sessions_with_usage"], 1);
        assert_eq!(rows[0]["tokens_input"], 200);
        assert_eq!(rows[0]["tokens_output"], 60);
        assert_eq!(rows[0]["tokens_cache_read"], 10);
        assert_eq!(rows[0]["cost_usd"], json!(0.0012 + 0.0008));
    });
}

#[test]
fn tree_file_order_and_linear_records_keep_human_prompts_only() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("tree.jsonl");
    write_jsonl(
        &path,
        &[
            json!({
                "type": "session",
                "id": "tree-session",
                "timestamp": "2026-04-01T00:00:00Z",
                "cwd": "/work",
                "version": 3,
            }),
            message(
                "child",
                Some("parent"),
                "2026-04-01T00:00:02Z",
                "user",
                text_content(&["child-first"]),
                json!({}),
            ),
            message(
                "parent",
                None,
                "2026-04-01T00:00:03Z",
                "user",
                text_content(&["parent-second"]),
                json!({}),
            ),
            message(
                "parent",
                None,
                "2026-04-01T00:00:04Z",
                "user",
                text_content(&["duplicate-skipped"]),
                json!({}),
            ),
            json!({
                "type": "custom_message",
                "timestamp": "2026-04-01T00:00:05Z",
                "content": "injected side text",
            }),
            message(
                "tool",
                None,
                "2026-04-01T00:00:06Z",
                "toolResult",
                text_content(&["tool output stays out"]),
                json!({}),
            ),
            json!({
                "type": "message",
                "timestamp": "2026-04-01T00:00:07Z",
                "message": {"role": "user", "content": "linear-third", "timestamp": 0},
            }),
            json!({
                "type": "message",
                "timestamp": "2026-04-01T00:00:08Z",
                "message": {"role": "user", "content": "linear-fourth", "timestamp": 0},
            }),
            json!({
                "type": "bashExecution",
                "timestamp": "2026-04-01T00:00:09Z",
                "content": "bash stays out",
            }),
        ],
    );
    let summary = summarize_session(&path).unwrap();
    assert_eq!(
        prompt_texts(&summary),
        vec![
            "child-first".to_string(),
            "parent-second".to_string(),
            "linear-third".to_string(),
            "linear-fourth".to_string(),
        ]
    );
}

#[test]
fn session_id_header_filename_and_generic_titles() {
    assert_eq!(
        PiAdapter.session_id_for(Path::new(
            "/tmp/2026-10-27T15-30-00-000Z_a1b2c3d4-1111-4a1b-8c1d-111111111111.jsonl"
        )),
        "a1b2c3d4-1111-4a1b-8c1d-111111111111"
    );
    assert_eq!(
        PiAdapter.session_id_for(Path::new("/tmp/weird_name_here.jsonl")),
        "name_here"
    );
    assert_eq!(
        PiAdapter.session_id_for(Path::new("/tmp/nosplit.jsonl")),
        "nosplit"
    );

    let tmp = tempfile::tempdir().unwrap();
    let header_wins = tmp.path().join("2026-01-01T00-00-00-000Z_from-file.jsonl");
    write_jsonl(
        &header_wins,
        &[json!({
            "type": "session",
            "id": "from-header",
            "timestamp": "2026-01-01T00:00:00Z",
            "cwd": "/work",
            "version": 3,
        })],
    );
    let summary = summarize_session(&header_wins).unwrap();
    assert_eq!(summary.session_id, "from-header");
    assert_eq!(summary.title, "from-header");
    assert_eq!(
        PiAdapter.resume_argv(&summary).unwrap(),
        vec![
            "pi".to_string(),
            "--session".to_string(),
            "from-header".to_string()
        ]
    );
    assert_eq!(PiAdapter.session_id_for(&header_wins), "from-file");

    let generic = tmp.path().join("generic.jsonl");
    write_jsonl(
        &generic,
        &[
            json!({
                "type": "session",
                "id": "generic-session-id",
                "timestamp": "2026-05-01T00:00:00Z",
                "cwd": "/work",
                "version": 3,
            }),
            message(
                "u",
                None,
                "2026-05-01T00:00:01Z",
                "user",
                text_content(&["Refactor the loader please"]),
                json!({}),
            ),
            json!({
                "type": "session_info",
                "timestamp": "2026-05-01T00:00:02Z",
                "name": "继续",
            }),
        ],
    );
    let generic_summary = summarize_session(&generic).unwrap();
    assert_eq!(generic_summary.title, "Refactor the loader please");
    let generic_detail = load_session(&generic_summary).unwrap();
    assert_eq!(generic_detail.summary.title, "继续");

    let only_generic = tmp.path().join("only-generic.jsonl");
    write_jsonl(
        &only_generic,
        &[
            json!({
                "type": "session",
                "id": "only-generic-id",
                "timestamp": "2026-05-02T00:00:00Z",
                "cwd": "/work",
                "version": 3,
            }),
            message(
                "u",
                None,
                "2026-05-02T00:00:01Z",
                "user",
                text_content(&["继续"]),
                json!({}),
            ),
        ],
    );
    assert_eq!(summarize_session(&only_generic).unwrap().title, "继续");
}

#[test]
fn relative_edits_todos_and_unicode_prompt_limits() {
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
                Value::String(long.clone()),
                json!({}),
            ),
            message(
                "a",
                Some("u"),
                "2026-06-01T00:00:02Z",
                "assistant",
                json!([
                    {"type": "toolCall", "name": "edit", "arguments": {"path": "src/loader.py"}},
                    {"type": "toolCall", "name": "edit", "arguments": {"path": "src/loader.py"}},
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
            ("/Users/example/projects/pi-demo/src/loader.py", 2),
            ("/Users/example/projects/pi-demo/notes.ipynb", 1),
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
        &message(
            "head-user",
            None,
            "2026-01-02T00:00:00Z",
            "user",
            text_content(&["Head prompt about loaders"]),
            json!({}),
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
                "usage": {"input": 10, "output": 1, "cacheRead": 2, "cost": {"total": 0.5}},
            }),
        ),
    );
    let fillers = HEAD_RECORDS - 4;
    for index in 0..fillers {
        write_record(
            &mut file,
            &json!({
                "type": "custom_message",
                "id": format!("pad-{index}"),
                "timestamp": "2026-01-01T00:00:00Z",
                "content": "filler",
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
            json!({}),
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
            "type": "session_info",
            "id": "middle-info",
            "timestamp": "2026-06-01T00:00:03Z",
            "name": "Bounded title",
        }),
    );
    file.write_all(br#"{"type":"custom_message","id":"huge","content":""#)
        .unwrap();
    let chunk = vec![b'x'; 64 * 1024];
    let mut remaining = 1_600_000usize;
    while remaining > 0 {
        let size = remaining.min(chunk.len());
        file.write_all(&chunk[..size]).unwrap();
        remaining -= size;
    }
    file.write_all(b"\"}\n").unwrap();
    write_record(
        &mut file,
        &message(
            "tail-user",
            None,
            "2026-02-01T00:00:00Z",
            "user",
            text_content(&["Tail prompt about paging"]),
            json!({}),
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
            json!({"usage": {"input": true, "cacheWrite": 50}}),
        ),
    );
    writeln!(file, "{{\"type\":").unwrap();
    drop(file);

    let summary = summarize_session(&path).unwrap();
    assert_eq!(summary.first_prompt, "Head prompt about loaders");
    assert_eq!(summary.last_prompt, "Tail prompt about paging");
    assert_eq!(summary.title, "Tail prompt about paging");
    assert_eq!(summary.model, "");
    assert_eq!(
        to_iso(Some(summary.updated)).as_deref(),
        Some("2026-02-01T00:00:01Z")
    );
    assert!(!summary.first_prompt.contains("MIDDLE_SENTINEL"));
    assert!(!summary.last_prompt.contains("MIDDLE_SENTINEL"));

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
    assert_eq!(detail.summary.title, "Bounded title");
    assert_eq!(detail.summary.model, "middle-model");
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
        .contains("cannot read Pi session transcript"));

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
            json!({}),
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
