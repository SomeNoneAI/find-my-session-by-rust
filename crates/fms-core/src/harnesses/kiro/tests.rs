use super::store::HOME_ENV;
use super::KiroAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::PromptOrder;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{list_prompts_with, search_sessions_with, SearchOptions};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, Mutex};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const SESSION_MAIN: &str = "e71a0001-1111-4a1b-8c1d-111111111111";
const SESSION_PLAIN: &str = "e71a0002-2222-4b2c-9d2e-222222222222";
const SESSION_META: &str = "e71a0003-3333-4c3d-9e4f-333333333333";

struct RestoreEnv(Option<String>);

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match &self.0 {
            Some(v) => unsafe { std::env::set_var(HOME_ENV, v) },
            None => unsafe { std::env::remove_var(HOME_ENV) },
        }
    }
}

fn with_home<T>(home: &Path, f: impl FnOnce(&KiroAdapter) -> T) -> T {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let prev = std::env::var(HOME_ENV).ok();
    unsafe { std::env::set_var(HOME_ENV, home.to_string_lossy().as_ref()) };
    let _restore = RestoreEnv(prev);
    f(&KiroAdapter)
}

fn write_kiro_session(
    home: &Path,
    workspace: &str,
    id: &str,
    title: &str,
    cwd: &str,
    records: Option<&[Value]>,
) {
    let dir = home
        .join("sessions")
        .join(workspace)
        .join(format!("sess_{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    let meta = json!({
        "schemaVersion": "1.0.0",
        "id": format!("sess_{id}"),
        "title": title,
        "workspacePaths": [cwd],
        "createdAt": "2026-10-20T09:00:00Z",
        "lastModifiedAt": "2026-10-27T15:30:00Z",
        "modelId": "kiro-synthetic-1",
    });
    std::fs::write(dir.join("session.json"), meta.to_string()).unwrap();
    if let Some(lines) = records {
        let mut body = String::new();
        for l in lines {
            body.push_str(&l.to_string());
            body.push('\n');
        }
        std::fs::write(dir.join("messages.jsonl"), body).unwrap();
    }
}

#[test]
fn registry_lists_kiro_as_ready() {
    let adapter = lookup_harness("kiro-desktop").unwrap();
    assert_eq!(adapter.name(), "kiro");
    assert_eq!(adapter.variants(), "desktop");
    assert_eq!(adapter.store_hint(), "~/.kiro/sessions");
    let rows = harness_rows();
    assert!(rows
        .iter()
        .any(|r| r["name"] == "kiro" && r["status"] == "ready"));
}

#[test]
fn lists_summarizes_loads_and_pages_prompts() {
    let dir = tempfile::tempdir().unwrap();
    write_kiro_session(
        dir.path(),
        "ws-alpha",
        SESSION_MAIN,
        "Inspect synthetic Kiro",
        "/Users/example/project-alpha",
        Some(&[
            json!({
                "id": "1",
                "timestamp": "2026-10-20T09:01:00Z",
                "payload": {
                    "type": "user",
                    "content": "<system-reminder>ctx</system-reminder>\nFirst prompt"
                }
            }),
            json!({
                "id": "2",
                "timestamp": "2026-10-20T09:01:02Z",
                "payload": {
                    "type": "assistant",
                    "operationType": "Reasoning",
                    "content": "hidden-reasoning-needle"
                }
            }),
            json!({
                "id": "3",
                "timestamp": "2026-10-20T09:01:03Z",
                "payload": {
                    "type": "assistant",
                    "operationType": "Say",
                    "content": "Visible response"
                }
            }),
            json!({
                "id": "4",
                "timestamp": "2026-10-20T09:02:00Z",
                "payload": {
                    "type": "tool_call",
                    "toolName": "fs_write",
                    "args": { "path": "docs/kiro.md" }
                }
            }),
            json!({
                "id": "5",
                "timestamp": "2026-10-20T09:02:01Z",
                "payload": {
                    "type": "tool_result",
                    "content": "deep-only-tool-needle"
                }
            }),
            json!({
                "id": "6",
                "timestamp": "2026-10-20T09:03:00Z",
                "payload": {
                    "type": "agent_note",
                    "content": "[SYSTEM NOTE: This conversation was summarized to fit into the context window. Below is the structured output of that summarization.]\nSummary body"
                }
            }),
            json!({
                "id": "7",
                "timestamp": "2026-10-20T09:04:00Z",
                "payload": {
                    "type": "user",
                    "content": "Second prompt"
                }
            }),
            json!({
                "id": "8",
                "timestamp": "2026-10-20T09:05:00Z",
                "payload": {
                    "type": "session_metadata",
                    "key": "displayError",
                    "value": { "errorType": "QUOTA", "message": "quota exceeded" }
                }
            }),
        ]),
    );
    write_kiro_session(
        dir.path(),
        "ws-beta",
        SESSION_PLAIN,
        "继续",
        "/Users/example/project-beta",
        Some(&[json!({
            "id": "1",
            "timestamp": 1792790000000i64,
            "payload": { "type": "user", "content": "Plain session prompt" }
        })]),
    );
    write_kiro_session(
        dir.path(),
        "ws-beta",
        SESSION_META,
        "Metadata only",
        "/Users/example/project-beta",
        None,
    );

    with_home(dir.path(), |adapter| {
        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths.len(), 3);

        let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(KiroAdapter)];
        let deep = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec!["deep-only-tool-needle".into()],
                deep: true,
                limit: 0,
                ..Default::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(deep.results.len(), 1);
        assert_eq!(deep.results[0].session_id, SESSION_MAIN);

        let found = adapter.find("e71a0001").unwrap();
        assert_eq!(found.len(), 1);
        let summary = &found[0];
        assert_eq!(summary.title, "Inspect synthetic Kiro");
        assert_eq!(summary.first_prompt, "First prompt");
        assert_eq!(summary.last_prompt, "Second prompt");
        assert!(adapter.resume_argv(summary).is_none());

        let detail = adapter.load(summary).unwrap();
        assert_eq!(detail.turn_count, 2);
        assert!(detail.compact_summary.contains("Summary body"));
        assert_eq!(detail.edited_files.len(), 1);
        assert_eq!(
            detail.edited_files[0].path,
            "/Users/example/project-alpha/docs/kiro.md"
        );
        assert!(detail
            .exchanges
            .iter()
            .flat_map(|e| e.assistant_texts.iter())
            .any(|t| t.contains("[API error] QUOTA: quota exceeded")));
        assert!(detail
            .exchanges
            .iter()
            .flat_map(|e| e.assistant_texts.iter())
            .all(|t| !t.contains("hidden-reasoning-needle")));

        let page = list_prompts_with(&adapters, "kiro:e71a0001", 0, 1, PromptOrder::Newest, false)
            .unwrap();
        assert_eq!(page.total, 2);
        assert_eq!(page.prompts[0].0, 2);
        assert_eq!(page.prompts[0].1.text, "Second prompt");

        // Generic title falls back to prompt
        let plain = adapter.find("sess_e71a0002").unwrap();
        assert_eq!(plain[0].title, "Plain session prompt");
    });
}
