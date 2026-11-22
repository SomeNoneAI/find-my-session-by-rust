use super::loader::{
    iter_prompts, load_session, summarize_session, usage_summary, MAX_EXCHANGES,
    MAX_TOOLS_PER_EXCHANGE, SUMMARY_FULL_READ_MAX,
};
use super::store::{self, HOME_ENV, MAX_TODOS};
use super::QwenAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::{home_dir, to_iso};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct RestoreEnv {
    prev: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match self.prev.as_deref() {
            Some(value) => set_env_var(HOME_ENV, value),
            None => unset_env_var(HOME_ENV),
        }
    }
}

fn set_env_var(key: &str, value: &str) {
    // SAFETY: `ENV_LOCK` serializes every test that touches `FMS_QWEN_HOME`.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env_var(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn with_env<T>(value: Option<&str>, body: impl FnOnce(&QwenAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap();
    let prev = std::env::var(HOME_ENV).ok();
    match value {
        Some(value) => set_env_var(HOME_ENV, value),
        None => unset_env_var(HOME_ENV),
    }
    let _restore = RestoreEnv { prev };
    body(&QwenAdapter)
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

fn iso(value: Option<DateTime<Utc>>) -> Option<String> {
    to_iso(value)
}

const MAIN: &str = "aaaaaaaa-1111-4a1b-8c1d-111111111111";
const MINI: &str = "bbbbbbbb-2222-4b2c-9d2e-222222222222";
const BETA: &str = "cccccccc-3333-4c3d-9e4f-333333333333";
const GAMMA: &str = "dddddddd-4444-4d4e-8f4a-444444444444";
const ALPHA: &str = "/Users/example/project-alpha";
const BETA_CWD: &str = "/Users/example/project-beta";
const GAMMA_CWD: &str = "/Users/example/project-gamma";

fn v0_user(session: &str, text: &str, ts: &str, cwd: &str, branch: &str) -> Value {
    json!({
        "type": "user",
        "sessionId": session,
        "timestamp": ts,
        "cwd": cwd,
        "gitBranch": branch,
        "version": "0.8.2",
        "message": {"role": "user", "parts": [{"text": text}]}
    })
}

fn install_reference(home: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    let main = home.join(format!(
        "projects/-Users-example-project-alpha/chats/{MAIN}.jsonl"
    ));
    let mini = home.join(format!(
        "projects/-Users-example-project-alpha/chats/{MINI}.jsonl"
    ));
    let beta = home.join(format!(
        "projects/-Users-example-project-beta/chats/{BETA}.jsonl"
    ));
    let gamma = home.join(format!(
        "projects/-Users-example-project-gamma/{GAMMA}.jsonl"
    ));

    write_jsonl(
        &main,
        &[
            v0_user(
                MAIN,
                "Refactor the handoff digest so the CLI stays bounded.",
                "2026-10-20T09:10:00.000Z",
                ALPHA,
                "main",
            ),
            json!({
                "type": "assistant",
                "sessionId": MAIN,
                "timestamp": "2026-10-20T09:12:00.000Z",
                "cwd": ALPHA,
                "gitBranch": "main",
                "version": "0.8.2",
                "model": "synthetic-qwen-1",
                "usageMetadata": {
                    "promptTokenCount": 1500,
                    "candidatesTokenCount": 800,
                    "cachedContentTokenCount": 200
                },
                "message": {
                    "role": "model",
                    "parts": [
                        {"text": "I'll read the parser first."},
                        {"functionCall": {
                            "id": "call_1",
                            "name": "read_file",
                            "args": {"absolute_path": "/Users/example/project-alpha/src/handoff.py"}
                        }}
                    ]
                }
            }),
            json!({
                "type": "tool_result",
                "sessionId": MAIN,
                "timestamp": "2026-10-20T09:13:00.000Z",
                "message": {
                    "role": "user",
                    "parts": [{"functionResponse": {
                        "id": "call_1",
                        "name": "read_file",
                        "response": {"output": "parser module contents"}
                    }}]
                },
                "toolCallResult": {
                    "callId": "call_1",
                    "resultDisplay": "qwen-deep-only-needle",
                    "status": "success"
                }
            }),
            json!({
                "type": "assistant",
                "sessionId": MAIN,
                "timestamp": "2026-10-20T09:14:00.000Z",
                "model": "synthetic-qwen-1",
                "message": {"role": "model", "parts": [{"text": "Done. The digest is bounded."}]}
            }),
            json!({
                "type": "system",
                "subtype": "ui_telemetry",
                "sessionId": MAIN,
                "timestamp": "2026-10-20T09:14:30.000Z",
                "systemPayload": {"elapsed": 1}
            }),
            v0_user(
                MAIN,
                "Also cover the compaction fallback path.",
                "2026-10-20T09:15:00.000Z",
                ALPHA,
                "main",
            ),
            json!({
                "type": "assistant",
                "sessionId": MAIN,
                "timestamp": "2026-10-20T09:16:00.000Z",
                "model": "synthetic-qwen-1",
                "message": {"role": "model", "parts": [{"text": "Fallback covered."}]}
            }),
            v0_user(
                MAIN,
                "Run the parser tests and fix the failures.",
                "2026-10-20T09:17:00.000Z",
                ALPHA,
                "main",
            ),
        ],
    );
    let mut main_file = std::fs::OpenOptions::new()
        .append(true)
        .open(&main)
        .unwrap();
    write!(main_file, "{{\"uuid\":\"u4\",\"partial\":").unwrap();

    write_jsonl(
        &mini,
        &[v0_user(
            MINI,
            "继续",
            "2026-10-20T09:30:00.000Z",
            ALPHA,
            "main",
        )],
    );
    write_jsonl(
        &beta,
        &[
            v0_user(
                BETA,
                "Draft the migration notes for the digest.",
                "2026-10-22T11:30:00.000Z",
                BETA_CWD,
                "feature/migration",
            ),
            json!({
                "type": "assistant",
                "sessionId": BETA,
                "timestamp": "2026-10-22T11:31:00.000Z",
                "cwd": BETA_CWD,
                "gitBranch": "feature/migration",
                "version": "0.8.2",
                "model": "synthetic-qwen-2",
                "message": {"role": "model", "parts": [{"text": "Draft ready for review."}]}
            }),
        ],
    );
    write_jsonl(
        &gamma,
        &[
            json!({
                "type": "workspace-directories",
                "sessionId": GAMMA,
                "directories": [GAMMA_CWD]
            }),
            json!({
                "type": "runtime-config",
                "sessionId": GAMMA,
                "model": "synthetic-qwen-2",
                "timestamp": 1_794_304_740_000_i64
            }),
            json!({
                "type": "user",
                "timestamp": "2026-11-10T10:00:00.000Z",
                "sessionId": GAMMA,
                "cwd": GAMMA_CWD,
                "gitBranch": "main",
                "version": "1.0.0-preview",
                "origin": {"kind": "human"},
                "humanInput": {"text": "Review the gamma rollout plan.", "mode": "prompt"},
                "message": {"role": "user", "content": "Review the gamma rollout plan."}
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-11-10T10:01:00.000Z",
                "sessionId": GAMMA,
                "cwd": GAMMA_CWD,
                "version": "1.0.0-preview",
                "message": {
                    "role": "assistant",
                    "model": "synthetic-qwen-2",
                    "content": [{
                        "type": "tool_use",
                        "id": "call_1",
                        "name": "Bash",
                        "input": {"command": "ls gamma/", "description": "List gamma directory"}
                    }]
                }
            }),
            json!({
                "type": "user",
                "timestamp": "2026-11-10T10:02:00.000Z",
                "sessionId": GAMMA,
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": "call_1",
                        "content": "gamma plan files listed"
                    }]
                }
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-11-10T10:03:00.000Z",
                "sessionId": GAMMA,
                "message": {
                    "role": "assistant",
                    "model": "synthetic-qwen-2",
                    "content": [{"type": "text", "text": "The gamma plan covers rollout, monitoring, and rollback."}]
                }
            }),
            json!({
                "type": "user",
                "timestamp": "2026-11-10T10:05:00.000Z",
                "sessionId": GAMMA,
                "cwd": GAMMA_CWD,
                "gitBranch": "main",
                "version": "1.0.0-preview",
                "origin": {"kind": "human"},
                "humanInput": {"text": "Ship the gamma rollout.", "mode": "prompt"},
                "message": {"role": "user", "content": "ignored when humanInput is set"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-11-10T10:05:30.000Z",
                "sessionId": GAMMA,
                "isMeta": true,
                "message": {
                    "role": "user",
                    "content": "<local-command-caveat>Caveat: synthetic local command output, never a real prompt.</local-command-caveat>"
                }
            }),
            json!({
                "type": "attachment",
                "sessionId": GAMMA,
                "attachment": {"content": "synthetic skill reference attached for context"}
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-11-10T10:06:00.000Z",
                "sessionId": GAMMA,
                "cwd": GAMMA_CWD,
                "version": "1.0.0-preview",
                "gitBranch": "main",
                "isApiErrorMessage": true,
                "displayErrorCode": "network_failure",
                "errorFallbackMessage": "Synthetic provider error: socket closed",
                "message": {"role": "assistant", "model": "<synthetic>", "content": []}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-11-10T10:06:30.000Z",
                "sessionId": GAMMA,
                "origin": {"kind": "human"},
                "humanInput": {
                    "text": "<command-message>status</command-message>\n<command-name>/status</command-name>",
                    "mode": "prompt"
                },
                "message": {
                    "role": "user",
                    "content": "<command-message>status</command-message>\n<command-name>/status</command-name>"
                }
            }),
            json!({"type": "ai-title", "sessionId": GAMMA, "aiTitle": "Gamma rollout review"}),
            json!({
                "type": "last-prompt",
                "sessionId": GAMMA,
                "lastPrompt": "not-the-real-last-prompt"
            }),
            json!({
                "type": "worktree-state",
                "sessionId": GAMMA,
                "state": "synthetic"
            }),
            json!({
                "type": "active-leaf",
                "sessionId": GAMMA,
                "timestamp": 1_794_305_220_000_i64
            }),
        ],
    );
    let mut gamma_file = std::fs::OpenOptions::new()
        .append(true)
        .open(&gamma)
        .unwrap();
    write!(gamma_file, "trailing partial").unwrap();

    let state = home.join(format!("projects/-Users-example-project-gamma/{GAMMA}"));
    std::fs::create_dir_all(state.join("compression-v2")).unwrap();
    std::fs::write(state.join("state.json"), "{\"opaque\":true}").unwrap();
    std::fs::write(
        state.join("nested.jsonl"),
        "{\"type\":\"user\",\"message\":{\"parts\":[{\"text\":\"hidden state log\"}]}}\n",
    )
    .unwrap();
    std::fs::write(home.join("settings.json"), "{\"model\":\"secret\"}").unwrap();
    std::fs::write(home.join("oauth_creds.json"), "{\"token\":\"synthetic\"}").unwrap();
    std::fs::create_dir_all(home.join("logs")).unwrap();
    std::fs::write(home.join("logs/qwen.log"), "log line\n").unwrap();
    std::fs::create_dir_all(home.join("skills")).unwrap();
    std::fs::write(home.join("skills/demo.md"), "skill\n").unwrap();
    std::fs::write(
        home.join("projects/not-a-session.jsonl"),
        "{\"type\":\"user\"}\n",
    )
    .unwrap();

    std::fs::create_dir_all(home.join("todos")).unwrap();
    std::fs::write(
        home.join(format!("todos/{MAIN}.json")),
        serde_json::to_string(&json!({
            "sessionId": MAIN,
            "todos": [
                {"id": "1", "content": "Refactor the digest parser", "status": "completed"},
                {"id": "2", "content": "Add prompt paging", "status": "in_progress"},
                {"id": "3", "content": "Update docs", "status": "pending"}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    let tasks = home.join(format!("tasks/{GAMMA}"));
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(
        tasks.join("1.json"),
        serde_json::to_string(&json!({
            "subject": "Audit the gamma rollout plan",
            "description": "Check rollout, monitoring, and rollback steps.",
            "businessInfo": {"stage": "processing"}
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        tasks.join("2.json"),
        serde_json::to_string(&json!({
            "subject": "Ship the gamma rollout",
            "businessInfo": {"stage": "done"}
        }))
        .unwrap(),
    )
    .unwrap();
    // A 0.x todo for the same id must lose to the tasks directory.
    std::fs::write(
        home.join(format!("todos/{GAMMA}.json")),
        serde_json::to_string(&json!({
            "todos": [{"content": "stale v0 todo", "status": "pending"}]
        }))
        .unwrap(),
    )
    .unwrap();

    // Listing follows mtime. Search follows record timestamps, so gamma stays
    // newest even when its file mtime is the oldest.
    set_mtime(&gamma, 1_000);
    set_mtime(&main, 5_000);
    set_mtime(&mini, 4_000);
    set_mtime(&beta, 3_000);
    (main, gamma)
}

fn prompt_texts(summary: &SessionSummary) -> Vec<String> {
    iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

#[test]
fn registry_lists_qwen_as_ready() {
    let adapter = lookup_harness("qwen").unwrap();
    assert_eq!(adapter.name(), "qwen");
    assert_eq!(lookup_harness("QWEN").unwrap().name(), "qwen");
    assert_eq!(adapter.aliases(), ["qwen"]);
    assert_eq!(adapter.variants(), "cli");
    assert_eq!(adapter.store_hint(), "~/.qwen");

    let rows = harness_rows();
    let matched: Vec<_> = rows.iter().filter(|row| row["name"] == "qwen").collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "qwen");
    assert_eq!(matched[0]["variants"], "cli");
    assert_eq!(matched[0]["store"], "~/.qwen");
    assert!(rows
        .iter()
        .all(|row| row["name"] != "qwen" || row["status"] == "ready"));
}

#[test]
fn home_respects_override_tilde_and_empty_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("qwen-home");
    with_env(Some(home.to_str().unwrap()), |adapter| {
        assert_eq!(adapter.home(), home);
    });
    with_env(Some("~/fms-qwen-unit"), |adapter| {
        let expected = home_dir().unwrap().join("fms-qwen-unit");
        assert_eq!(adapter.home(), expected);
    });
    with_env(Some(""), |adapter| {
        assert_eq!(adapter.home(), home_dir().unwrap().join(".qwen"));
    });
    with_env(None, |adapter| {
        assert_eq!(adapter.home(), home_dir().unwrap().join(".qwen"));
    });
}

#[test]
fn lists_v0_chats_and_v1_flat_logs_and_skips_state_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("qwen-home");
    install_reference(&home);

    let paths = store::list_session_paths(&home).unwrap();
    let names: Vec<_> = paths
        .iter()
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        vec![
            MAIN.to_string(),
            MINI.to_string(),
            BETA.to_string(),
            GAMMA.to_string()
        ]
    );
    assert!(paths
        .iter()
        .all(|path| path.extension().unwrap() == "jsonl"));
    assert!(paths.iter().all(|path| !path
        .components()
        .any(|component| component.as_os_str() == GAMMA)));
}

#[test]
fn reference_digest_matches_both_layouts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("qwen-home");
    let (main_path, gamma_path) = install_reference(&home);

    let listed = with_env(Some(home.to_str().unwrap()), |adapter| {
        let mut opts = SearchOptions {
            limit: 0,
            ..SearchOptions::default()
        };
        let found = search_sessions_with(&[Arc::new(QwenAdapter)], &opts, None)
            .unwrap()
            .results;
        let refs: Vec<_> = found.iter().map(|summary| summary.short_ref()).collect();
        assert_eq!(
            refs,
            vec![
                format!("qwen:{}", &GAMMA[..8]),
                format!("qwen:{}", &BETA[..8]),
                format!("qwen:{}", &MINI[..8]),
                format!("qwen:{}", &MAIN[..8]),
            ]
        );

        opts.query = vec!["qwen-deep-only-needle".to_string()];
        opts.deep = false;
        let shallow = search_sessions_with(&[Arc::new(QwenAdapter)], &opts, None)
            .unwrap()
            .results;
        assert!(shallow.is_empty());
        opts.deep = true;
        let deep = search_sessions_with(&[Arc::new(QwenAdapter)], &opts, None)
            .unwrap()
            .results;
        assert_eq!(deep.len(), 1);
        assert_eq!(deep[0].session_id, MAIN);
        let _ = adapter.name();
        found
    });

    let main = listed
        .iter()
        .find(|summary| summary.session_id == MAIN)
        .unwrap();
    assert_eq!(main.cwd, ALPHA);
    assert_eq!(main.branch, "main");
    assert_eq!(main.version, "0.8.2");
    assert_eq!(main.model, "synthetic-qwen-1");
    assert_eq!(main.entrypoint, "cli");
    assert_eq!(main.variants, "cli");
    assert!(!main.archived);
    assert!(main.size_bytes > 0);
    assert_eq!(main.title, "Run the parser tests and fix the failures.");
    assert_eq!(
        main.first_prompt,
        "Refactor the handoff digest so the CLI stays bounded."
    );
    assert_eq!(
        main.last_prompt,
        "Run the parser tests and fix the failures."
    );
    assert_eq!(iso(main.started).as_deref(), Some("2026-10-20T09:10:00Z"));
    assert_eq!(
        iso(Some(main.updated)).as_deref(),
        Some("2026-10-20T09:17:00Z")
    );
    assert_eq!(main.path, main_path);

    let mini = listed
        .iter()
        .find(|summary| summary.session_id == MINI)
        .unwrap();
    assert_eq!(mini.title, "bbbbbbbb");
    assert_eq!(mini.model, "");
    assert_eq!(mini.first_prompt, "继续");

    let beta = listed
        .iter()
        .find(|summary| summary.session_id == BETA)
        .unwrap();
    assert_eq!(beta.branch, "feature/migration");
    assert_eq!(beta.model, "synthetic-qwen-2");
    assert_eq!(beta.title, "Draft the migration notes for the digest.");

    let gamma = listed
        .iter()
        .find(|summary| summary.session_id == GAMMA)
        .unwrap();
    assert_eq!(gamma.title, "Gamma rollout review");
    assert_eq!(gamma.cwd, GAMMA_CWD);
    assert_eq!(gamma.branch, "main");
    assert_eq!(gamma.version, "1.0.0-preview");
    assert_eq!(gamma.model, "synthetic-qwen-2");
    assert_eq!(gamma.first_prompt, "Review the gamma rollout plan.");
    assert_eq!(gamma.last_prompt, "Ship the gamma rollout.");
    assert_ne!(gamma.last_prompt, "not-the-real-last-prompt");
    assert_eq!(iso(gamma.started).as_deref(), Some("2026-11-10T09:59:00Z"));
    assert_eq!(
        iso(Some(gamma.updated)).as_deref(),
        Some("2026-11-10T10:07:00Z")
    );
    assert_eq!(gamma.path, gamma_path);

    let main_detail = load_session(&home, main).unwrap();
    assert_eq!(main_detail.turn_count, 3);
    assert_eq!(main_detail.compact_summary, "");
    assert!(main_detail.edited_files.is_empty());
    assert_eq!(
        main_detail
            .todos
            .iter()
            .map(|todo| todo.status.as_str())
            .collect::<Vec<_>>(),
        vec!["completed", "in_progress", "pending"]
    );
    assert_eq!(main_detail.todos[1].subject, "Add prompt paging");
    assert!(main_detail.todos.iter().all(|todo| todo.id.is_none()));
    assert_eq!(main_detail.tool_counts.get("read_file"), Some(&1));
    assert_eq!(main_detail.exchanges.len(), 3);
    assert_eq!(
        main_detail.exchanges[0].tools[0].detail,
        "/Users/example/project-alpha/src/handoff.py"
    );
    assert_eq!(
        main_detail.exchanges[0].assistant_texts,
        vec!["Done. The digest is bounded.".to_string()]
    );
    assert!(main_detail.exchanges.iter().all(|exchange| {
        !exchange
            .assistant_texts
            .iter()
            .any(|text| text.contains("I'll read the parser first."))
    }));
    let main_prompts = prompt_texts(main);
    assert_eq!(
        main_prompts,
        vec![
            "Refactor the handoff digest so the CLI stays bounded.".to_string(),
            "Also cover the compaction fallback path.".to_string(),
            "Run the parser tests and fix the failures.".to_string(),
        ]
    );
    let joined = main_prompts.join("\n");
    assert!(!joined.contains("qwen-deep-only-needle"));
    assert!(!joined.contains("parser module contents"));
    assert!(!joined.contains("ui_telemetry"));

    let usage = usage_summary(main).unwrap().unwrap();
    assert_eq!(usage.tokens_input, Some(1500));
    assert_eq!(usage.tokens_output, Some(800));
    assert_eq!(usage.tokens_cache_read, Some(200));
    assert!(usage.cost.is_none());

    let gamma_detail = load_session(&home, gamma).unwrap();
    assert_eq!(gamma_detail.turn_count, 2);
    assert_eq!(gamma_detail.summary.model, "synthetic-qwen-2");
    assert_eq!(gamma_detail.compact_summary, "");
    assert!(gamma_detail.edited_files.is_empty());
    assert_eq!(
        gamma_detail
            .todos
            .iter()
            .map(|todo| (todo.subject.as_str(), todo.status.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("Audit the gamma rollout plan", "in_progress"),
            ("Ship the gamma rollout", "completed"),
        ]
    );
    assert!(gamma_detail
        .todos
        .iter()
        .all(|todo| todo.subject != "stale v0 todo"));
    assert_eq!(gamma_detail.tool_counts.get("Bash"), Some(&1));
    assert_eq!(gamma_detail.exchanges[0].tools[0].detail, "ls gamma/");
    assert_eq!(
        gamma_detail.exchanges[0].assistant_texts,
        vec!["The gamma plan covers rollout, monitoring, and rollback.".to_string()]
    );
    assert_eq!(
        gamma_detail.exchanges[1].assistant_texts,
        vec!["Synthetic provider error: socket closed".to_string()]
    );
    assert_eq!(
        iso(gamma_detail.exchanges[0].tools[0].timestamp).as_deref(),
        Some("2026-11-10T10:01:00Z")
    );
    let gamma_prompts = prompt_texts(gamma);
    assert_eq!(
        gamma_prompts,
        vec![
            "Review the gamma rollout plan.".to_string(),
            "Ship the gamma rollout.".to_string(),
        ]
    );
    let gamma_joined = gamma_prompts.join("\n");
    assert!(!gamma_joined.contains("gamma plan files listed"));
    assert!(!gamma_joined.contains("synthetic local command output"));
    assert!(!gamma_joined.contains("synthetic skill reference"));
    assert!(!gamma_joined.contains("/status"));
    assert!(!gamma_joined.contains("hidden state log"));
    assert!(usage_summary(gamma).unwrap().is_none());

    assert_eq!(
        QwenAdapter.resume_argv(gamma).unwrap(),
        vec![
            "qwen".to_string(),
            "--resume".to_string(),
            GAMMA.to_string()
        ]
    );
}

#[test]
fn prompts_skip_injected_context_sidechain_and_non_human_origin() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("filters.jsonl");
    write_jsonl(
        &path,
        &[
            json!({
                "type": "user",
                "timestamp": "2026-05-01T00:00:00Z",
                "sessionId": "sess-filter",
                "cwd": "/first",
                "gitBranch": "first-branch",
                "version": "0.1",
                "message": {"role": "user", "parts": [{"text": "<session_context>\nsecret context"}]}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-05-01T00:01:00Z",
                "cwd": "/second",
                "gitBranch": "second-branch",
                "version": "9.9",
                "message": {"role": "user", "parts": [{"text": "<LOCAL-COMMAND-CAVEAT>output"}]}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-05-01T00:02:00Z",
                "message": {"role": "user", "parts": [{
                    "text": "<system-reminder>hidden</system-reminder>\nPlease refactor the digest"
                }]}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-05-01T00:03:00Z",
                "origin": {"kind": "human"},
                "isSidechain": true,
                "humanInput": {"text": "sidechain prompt", "mode": "prompt"},
                "message": {"role": "user", "content": "sidechain prompt"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-05-01T00:04:00Z",
                "origin": {"kind": "tool"},
                "humanInput": {"text": "tool origin is not a prompt", "mode": "prompt"},
                "message": {"role": "user", "content": "tool origin is not a prompt"}
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-05-01T00:05:00Z",
                "isSidechain": true,
                "model": "<placeholder>",
                "message": {
                    "role": "assistant",
                    "model": "side-model",
                    "content": [{"type": "text", "text": "sidechain assistant still counts"}]
                }
            }),
            json!({
                "type": "system",
                "subtype": "ui_telemetry",
                "timestamp": "2026-05-01T00:06:00Z",
                "message": {"role": "user", "parts": [{"text": "telemetry must not be a prompt"}]}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-05-01T00:07:00Z",
                "message": {"role": "user", "content": [{"type": "tool_result", "content": "tool body"}]}
            }),
        ],
    );
    let summary = summarize_session(&path).unwrap();
    assert_eq!(summary.cwd, "/first");
    assert_eq!(summary.branch, "first-branch");
    assert_eq!(summary.version, "0.1");
    assert_eq!(summary.model, "side-model");
    assert_eq!(
        prompt_texts(&summary),
        vec!["Please refactor the digest".to_string()]
    );
    let detail = load_session(tmp.path(), &summary).unwrap();
    assert_eq!(detail.turn_count, 1);
    assert_eq!(
        detail.exchanges[0].assistant_texts,
        vec!["sidechain assistant still counts".to_string()]
    );
    assert!(detail.edited_files.is_empty());
    assert_eq!(detail.compact_summary, "");
}

#[test]
fn titles_prefer_ai_title_then_a_non_generic_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let preferred = tmp.path().join("preferred.jsonl");
    write_jsonl(
        &preferred,
        &[
            v0_user(
                MAIN,
                "Ship the gamma rollout.",
                "2026-06-01T00:00:00Z",
                ALPHA,
                "main",
            ),
            json!({"type": "ai-title", "aiTitle": "  Gamma rollout review  "}),
            json!({"type": "ai-title", "aiTitle": "later title loses"}),
        ],
    );
    let summary = summarize_session(&preferred).unwrap();
    assert_eq!(summary.title, "Gamma rollout review");

    let generic_title = tmp.path().join("generic-title.jsonl");
    write_jsonl(
        &generic_title,
        &[
            json!({"type": "ai-title", "aiTitle": "ok"}),
            v0_user(MAIN, "继续", "2026-06-01T00:01:00Z", ALPHA, "main"),
            v0_user(
                MAIN,
                "Fix the parser",
                "2026-06-01T00:02:00Z",
                ALPHA,
                "main",
            ),
            v0_user(MAIN, "继续", "2026-06-01T00:03:00Z", ALPHA, "main"),
        ],
    );
    let summary = summarize_session(&generic_title).unwrap();
    assert_eq!(summary.title, "Fix the parser");
    assert_eq!(summary.last_prompt, "继续");
    assert_eq!(summary.first_prompt, "继续");

    let only_generic = tmp.path().join(format!("{MINI}.jsonl"));
    write_jsonl(
        &only_generic,
        &[v0_user(MINI, "继续", "2026-06-01T00:04:00Z", ALPHA, "main")],
    );
    let summary = summarize_session(&only_generic).unwrap();
    assert_eq!(summary.title, "bbbbbbbb");

    let wide = tmp.path().join("wide.jsonl");
    let long = "字".repeat(120);
    write_jsonl(
        &wide,
        &[v0_user(
            "wide-session",
            &long,
            "2026-06-01T00:05:00Z",
            ALPHA,
            "main",
        )],
    );
    let summary = summarize_session(&wide).unwrap();
    assert_eq!(summary.first_prompt.chars().count(), 120);
    assert_eq!(summary.title.chars().count(), 100);
    assert!(summary.title.ends_with('…'));
    assert!(summary.title.chars().all(|ch| ch == '字' || ch == '…'));
}

#[test]
fn prompt_deques_keep_the_last_two_hundred() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("many.jsonl");
    let mut records = Vec::new();
    for index in 0..=200 {
        records.push(v0_user(
            "many-session",
            &format!("p-{index:03}"),
            "2026-07-01T00:00:00Z",
            "/proj",
            "main",
        ));
    }
    write_jsonl(&path, &records);
    let summary = summarize_session(&path).unwrap();
    // Both deques are maxlen 200, so the oldest prompt falls off once the
    // 201st human turn arrives. `p-000` is gone; `p-001` becomes first.
    assert_eq!(summary.first_prompt, "p-001");
    assert_eq!(summary.last_prompt, "p-200");
    assert_eq!(summary.title, "p-200");
    let prompts = prompt_texts(&summary);
    assert_eq!(prompts.len(), 201);
    assert_eq!(prompts[0], "p-000");
    assert_eq!(prompts[200], "p-200");
}

#[test]
fn todos_cover_v0_list_v1_tasks_and_the_tasks_directory_wins() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let session = "todo-session";
    std::fs::create_dir_all(home.join("todos")).unwrap();
    let mut todos = Vec::new();
    todos.push(json!("not-an-object"));
    todos.push(json!({"content": "   ", "status": "pending"}));
    for index in 0..=MAX_TODOS {
        todos.push(json!({
            "content": format!("item-{index}"),
            "status": if index == 1 { "DONE" } else { "pending" }
        }));
    }
    std::fs::write(
        home.join(format!("todos/{session}.json")),
        serde_json::to_string(&json!({"todos": todos})).unwrap(),
    )
    .unwrap();
    let rows = store::load_todos(&home, session);
    assert_eq!(rows.len(), MAX_TODOS);
    assert_eq!(rows[0].subject, "item-1");
    assert_eq!(rows[0].status, "completed");
    assert_eq!(rows.last().unwrap().subject, format!("item-{MAX_TODOS}"));
    assert!(rows.iter().all(|todo| todo.subject != "item-0"));

    let tasks_id = "tasks-session";
    let tasks = home.join(format!("tasks/{tasks_id}"));
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(
        home.join(format!("todos/{tasks_id}.json")),
        serde_json::to_string(&json!({
            "todos": [{"content": "stale v0 todo", "status": "pending"}]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        tasks.join("10.json"),
        r#"{"subject":"Later task","businessInfo":{"stage":"pending"}}"#,
    )
    .unwrap();
    std::fs::write(
        tasks.join("2.json"),
        r#"{"subject":"Ship it","businessInfo":{"stage":"done"}}"#,
    )
    .unwrap();
    std::fs::write(
        tasks.join("1.json"),
        r#"{"subject":"Audit plan","businessInfo":{"stage":"Processing"}}"#,
    )
    .unwrap();
    std::fs::write(tasks.join("3.json"), "{not-json").unwrap();
    std::fs::write(tasks.join("notes.txt"), "ignore me").unwrap();
    std::fs::write(tasks.join("4.json"), r#"{"subject":"   "}"#).unwrap();
    let rows = store::load_todos(&home, tasks_id);
    assert_eq!(
        rows.iter()
            .map(|todo| (todo.subject.as_str(), todo.status.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("Audit plan", "in_progress"),
            ("Ship it", "completed"),
            ("Later task", "pending"),
        ]
    );

    let empty_id = "empty-tasks";
    std::fs::create_dir_all(home.join(format!("tasks/{empty_id}"))).unwrap();
    std::fs::write(
        home.join(format!("todos/{empty_id}.json")),
        r#"{"todos":[{"content":"should not surface","status":"pending"}]}"#,
    )
    .unwrap();
    assert!(store::load_todos(&home, empty_id).is_empty());

    std::fs::write(home.join("todos/broken.json"), "{partial").unwrap();
    assert!(store::load_todos(&home, "broken").is_empty());
}

#[test]
fn usage_summary_sums_only_assistant_usage_metadata() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("usage.jsonl");
    write_jsonl(
        &path,
        &[
            json!({
                "type": "user",
                "timestamp": "2026-08-01T00:00:00Z",
                "sessionId": "usage-session",
                "usageMetadata": {"promptTokenCount": 99_999},
                "message": {"role": "user", "parts": [{"text": "Count the real usage."}]}
            }),
            json!({
                "type": "assistant",
                "usageMetadata": {
                    "promptTokenCount": 1500,
                    "candidatesTokenCount": 800,
                    "cachedContentTokenCount": 200
                },
                "message": {"role": "model", "parts": [{"text": "ok"}]}
            }),
            json!({
                "type": "system",
                "subtype": "ui_telemetry",
                "usageMetadata": {"promptTokenCount": 50}
            }),
            json!({
                "type": "assistant",
                "usageMetadata": {
                    "promptTokenCount": true,
                    "candidatesTokenCount": 10.0,
                    "cachedContentTokenCount": false,
                    "ignored": "nope"
                },
                "message": {"role": "model", "parts": [{"text": "more"}]}
            }),
            json!({
                "type": "assistant",
                "usageMetadata": {"promptTokenCount": -5, "candidatesTokenCount": "12"}
            }),
        ],
    );
    let summary = summarize_session(&path).unwrap();
    let usage = usage_summary(&summary).unwrap().unwrap();
    assert_eq!(usage.tokens_input, Some(1500));
    assert_eq!(usage.tokens_output, Some(810));
    assert_eq!(usage.tokens_cache_read, Some(200));
    assert!(usage.cost.is_none());

    let empty = tmp.path().join("no-usage.jsonl");
    write_jsonl(
        &empty,
        &[v0_user(
            BETA,
            "No usage block here.",
            "2026-08-01T00:01:00Z",
            BETA_CWD,
            "main",
        )],
    );
    let summary = summarize_session(&empty).unwrap();
    assert!(usage_summary(&summary).unwrap().is_none());
}

#[test]
fn resume_argv_uses_the_recorded_session_id() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("file-stem.jsonl");
    write_jsonl(
        &path,
        &[json!({
            "type": "user",
            "sessionId": "recorded-session-id",
            "timestamp": "2026-08-02T00:00:00Z",
            "message": {"role": "user", "parts": [{"text": "Resume this session."}]}
        })],
    );
    let summary = summarize_session(&path).unwrap();
    assert_eq!(summary.session_id, "recorded-session-id");
    assert_eq!(
        QwenAdapter.resume_argv(&summary).unwrap(),
        vec![
            "qwen".to_string(),
            "--resume".to_string(),
            "recorded-session-id".to_string()
        ]
    );
}

#[test]
fn corrupt_lines_and_invalid_utf8_keep_neighbor_prompts() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("corrupt.jsonl");
    let mut bytes = Vec::new();
    bytes.extend(
        br#"{"type":"user","timestamp":"2026-09-01T00:00:00Z","sessionId":"sess-utf8","cwd":"/proj","message":{"role":"user","parts":[{"text":"Keep the first prompt"}]}}"#,
    );
    bytes.push(b'\n');
    bytes.extend(b"\xff\xfe not json\n");
    bytes.extend(br#"{"uuid":"u4","partial":"#);
    bytes.push(b'\n');
    bytes.extend(
        br#"{"type":"user","timestamp":"2026-09-01T00:02:00Z","sessionId":"sess-utf8","message":{"role":"user","parts":[{"text":"Keep the second prompt"}]}}"#,
    );
    bytes.push(b'\n');
    std::fs::write(&path, bytes).unwrap();

    let summary = summarize_session(&path).unwrap();
    assert_eq!(summary.session_id, "sess-utf8");
    assert_eq!(summary.first_prompt, "Keep the first prompt");
    assert_eq!(summary.last_prompt, "Keep the second prompt");
    assert_eq!(
        prompt_texts(&summary),
        vec![
            "Keep the first prompt".to_string(),
            "Keep the second prompt".to_string()
        ]
    );
    let detail = load_session(tmp.path(), &summary).unwrap();
    assert_eq!(detail.turn_count, 2);
    assert_eq!(
        iso(detail.summary.started).as_deref(),
        Some("2026-09-01T00:00:00Z")
    );
    assert_eq!(
        iso(Some(detail.summary.updated)).as_deref(),
        Some("2026-09-01T00:02:00Z")
    );
}

#[test]
fn large_file_summary_reads_the_ends_and_load_streams() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("large.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    writeln!(
        file,
        "{}",
        serde_json::to_string(&json!({
            "type": "user",
            "timestamp": "2026-09-02T00:00:00Z",
            "sessionId": "large-session",
            "cwd": "/large",
            "gitBranch": "main",
            "version": "1.2.3",
            "message": {"role": "user", "parts": [{"text": "Head prompt stays visible"}]}
        }))
        .unwrap()
    )
    .unwrap();
    let chunk = vec![b'x'; 64 * 1024];
    let mut written = 0usize;
    while written < SUMMARY_FULL_READ_MAX as usize + 128 {
        file.write_all(&chunk).unwrap();
        written += chunk.len();
    }
    writeln!(file).unwrap();
    writeln!(file, "{{\"broken\":").unwrap();
    writeln!(
        file,
        "{}",
        serde_json::to_string(&json!({
            "type": "user",
            "timestamp": "2026-09-02T03:00:00Z",
            "sessionId": "large-session",
            "message": {"role": "user", "parts": [{"text": "Tail prompt stays visible"}]}
        }))
        .unwrap()
    )
    .unwrap();
    writeln!(
        file,
        "{}",
        serde_json::to_string(&json!({
            "type": "ai-title",
            "aiTitle": "Bounded tail title",
            "model": "tail-model"
        }))
        .unwrap()
    )
    .unwrap();
    write!(file, "{{\"partial\":").unwrap();
    file.sync_all().unwrap();
    drop(file);

    let summary = summarize_session(&path).unwrap();
    assert!(summary.size_bytes > SUMMARY_FULL_READ_MAX);
    assert_eq!(summary.first_prompt, "Head prompt stays visible");
    assert_eq!(summary.last_prompt, "Tail prompt stays visible");
    assert_eq!(summary.title, "Bounded tail title");
    assert_eq!(summary.cwd, "/large");
    assert_eq!(summary.version, "1.2.3");
    assert_eq!(summary.session_id, "large-session");

    let prompts = prompt_texts(&summary);
    assert_eq!(
        prompts,
        vec![
            "Head prompt stays visible".to_string(),
            "Tail prompt stays visible".to_string()
        ]
    );
    let detail = load_session(tmp.path(), &summary).unwrap();
    assert_eq!(detail.turn_count, 2);
    assert_eq!(detail.exchanges.len(), 2);
    assert!(detail.edited_files.is_empty());
}

#[test]
fn load_caps_exchanges_tools_and_assistant_texts() {
    let tmp = tempfile::tempdir().unwrap();

    let tools_path = tmp.path().join("tools.jsonl");
    let mut records = vec![v0_user(
        "tool-session",
        "Start the tool cap.",
        "2026-09-03T00:00:00Z",
        "/proj",
        "main",
    )];
    for index in 0..MAX_TOOLS_PER_EXCHANGE + 1 {
        records.push(json!({
            "type": "assistant",
            "timestamp": "2026-09-03T00:01:00Z",
            "message": {
                "role": "model",
                "parts": [{"functionCall": {
                    "name": "read_file",
                    "args": {"command": format!("call-{index}")}
                }}]
            }
        }));
    }
    write_jsonl(&tools_path, &records);
    let summary = summarize_session(&tools_path).unwrap();
    let detail = load_session(tmp.path(), &summary).unwrap();
    assert_eq!(detail.exchanges[0].tools.len(), MAX_TOOLS_PER_EXCHANGE);
    assert_eq!(detail.exchanges[0].tools[0].detail, "call-1");
    assert_eq!(
        detail.exchanges[0].tools.last().unwrap().detail,
        format!("call-{}", MAX_TOOLS_PER_EXCHANGE)
    );
    assert_eq!(
        detail.tool_counts.get("read_file"),
        Some(&(MAX_TOOLS_PER_EXCHANGE + 1))
    );
    assert!(detail.exchanges[0].assistant_texts.is_empty());

    let text_path = tmp.path().join("texts.jsonl");
    let mut records = vec![v0_user(
        "text-session",
        "Start the text cap.",
        "2026-09-03T01:00:00Z",
        "/proj",
        "main",
    )];
    for index in 0..4 {
        records.push(json!({
            "type": "assistant",
            "message": {"role": "model", "parts": [{"text": format!("reply-{index}")}]}
        }));
    }
    write_jsonl(&text_path, &records);
    let summary = summarize_session(&text_path).unwrap();
    let detail = load_session(tmp.path(), &summary).unwrap();
    assert_eq!(
        detail.exchanges[0].assistant_texts,
        vec![
            "reply-1".to_string(),
            "reply-2".to_string(),
            "reply-3".to_string()
        ]
    );

    let turns_path = tmp.path().join("turns.jsonl");
    let records: Vec<_> = (0..=MAX_EXCHANGES)
        .map(|index| {
            v0_user(
                "turn-session",
                &format!("turn-{index:02}"),
                "2026-09-03T02:00:00Z",
                "/proj",
                "main",
            )
        })
        .collect();
    write_jsonl(&turns_path, &records);
    let summary = summarize_session(&turns_path).unwrap();
    let detail = load_session(tmp.path(), &summary).unwrap();
    assert_eq!(detail.turn_count, MAX_EXCHANGES + 1);
    assert_eq!(detail.exchanges.len(), MAX_EXCHANGES);
    assert_eq!(detail.exchanges[0].user_text, "turn-01");
    assert_eq!(
        detail.exchanges.last().unwrap().user_text,
        format!("turn-{MAX_EXCHANGES:02}")
    );
}

#[test]
fn missing_session_errors_and_empty_file_uses_mtime() {
    let tmp = tempfile::tempdir().unwrap();
    let missing = summarize_session(&tmp.path().join("missing.jsonl")).unwrap_err();
    assert!(missing.to_string().contains("qwen session not found"));

    let empty = tmp.path().join("abcd1234-rest.jsonl");
    std::fs::write(&empty, b"").unwrap();
    set_mtime(&empty, 1_700_000_000);
    let summary = summarize_session(&empty).unwrap();
    assert_eq!(summary.title, "abcd1234");
    assert_eq!(summary.session_id, "abcd1234-rest");
    assert_eq!(summary.first_prompt, "");
    assert_eq!(summary.entrypoint, "cli");
    let expected = DateTime::<Utc>::from_timestamp(1_700_000_000, 0);
    assert_eq!(iso(Some(summary.updated)), iso(expected));
    assert_eq!(iso(summary.started), iso(expected));
    assert!(iter_prompts(&summary).unwrap().next().is_none());
    assert!(usage_summary(&summary).unwrap().is_none());

    assert!(store::list_session_paths(&tmp.path().join("absent"))
        .unwrap()
        .is_empty());
}
