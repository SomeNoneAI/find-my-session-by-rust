use super::{QoderCNAdapter, APP_DB_ENV, HOME_ENV};
use crate::harnesses::qoder_family::{reset_summarize_bytes, summarize_bytes_read, TAIL_BYTES};
use crate::harnesses::HarnessAdapter;
use crate::models::TodoItem;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{search_sessions_with, SearchOptions};
use serde_json::{json, Value};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

struct EnvGuard {
    home: Option<String>,
    db: Option<String>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        restore(HOME_ENV, self.home.as_deref());
        restore(APP_DB_ENV, self.db.as_deref());
    }
}

fn set_env(key: &str, value: &str) {
    // SAFETY: `edition_env_lock` serializes every test that touches Qoder env vars.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn restore(key: &str, previous: Option<&str>) {
    match previous {
        Some(value) => set_env(key, value),
        None => unset_env(key),
    }
}

fn with_store<T>(home: &Path, app_db: &Path, body: impl FnOnce() -> T) -> T {
    let _lock = crate::harnesses::qoder_family::edition_env_lock();
    let previous = EnvGuard {
        home: std::env::var(HOME_ENV).ok(),
        db: std::env::var(APP_DB_ENV).ok(),
    };
    set_env(HOME_ENV, &home.to_string_lossy());
    set_env(APP_DB_ENV, &app_db.to_string_lossy());
    let value = body();
    drop(previous);
    value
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

fn write_archive_db(path: &Path, rows: &[(&str, i64, Option<i64>)]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE chat_sessions (
            session_id TEXT PRIMARY KEY,
            archived INTEGER NOT NULL DEFAULT 0,
            archived_at INTEGER,
            deleted_at INTEGER
        );",
    )
    .unwrap();
    for (session_id, archived, deleted_at) in rows {
        conn.execute(
            "INSERT INTO chat_sessions (session_id, archived, deleted_at) VALUES (?1, ?2, ?3)",
            rusqlite::params![session_id, archived, deleted_at],
        )
        .unwrap();
    }
}

fn user_record(session_id: &str, text: &str, timestamp: &str) -> Value {
    json!({
        "type": "user",
        "sessionId": session_id,
        "timestamp": timestamp,
        "cwd": "/Users/example/project-alpha",
        "gitBranch": "feature/oauth",
        "entrypoint": "cli",
        "version": "1.2.3",
        "isSidechain": false,
        "humanInput": {"text": text},
        "message": {"role": "user", "content": [{"type": "text", "text": text}]}
    })
}

fn session_path(home: &Path, session_id: &str) -> PathBuf {
    home.join("projects")
        .join("-Users-example-project-alpha")
        .join(format!("{session_id}.jsonl"))
}

fn adapter() -> QoderCNAdapter {
    QoderCNAdapter
}

#[test]
fn registry_lists_qoder_cn_and_international_qoder_ready() {
    assert_eq!(adapter().name(), "qoder-cn");
    assert_eq!(
        adapter().aliases(),
        ["qoder-cn", "qodercn", "qoder_cn", "qcn"]
    );
    assert_eq!(adapter().variants(), "desktop, cli");
    assert_eq!(adapter().store_hint(), "~/.qoder-cn");
    assert_eq!(lookup_harness("qcn").unwrap().name(), "qoder-cn");
    assert_eq!(lookup_harness("qoder").unwrap().name(), "qoder");

    let rows = harness_rows();
    let ready: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "qoder-cn")
        .collect();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["status"], "ready");
    assert_eq!(ready[0]["aliases"], "qoder-cn, qodercn, qoder_cn, qcn");

    let intl: Vec<_> = rows.iter().filter(|row| row["name"] == "qoder").collect();
    assert_eq!(intl.len(), 1);
    assert_eq!(intl[0]["status"], "ready");
    assert_eq!(intl[0]["store"], "~/.qoder");
}

#[test]
fn prompts_skip_wrappers_sidechain_tools_and_compaction() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "a1b2c3d4-1111-4a1b-8c1d-111111111111";
    let path = session_path(tmp.path(), session_id);
    write_jsonl(
        &path,
        &[
            json!({
                "type": "workspace-directories",
                "directories": ["/Users/example/project-alpha"],
                "timestamp": "2026-10-20T09:00:00.000Z"
            }),
            json!({
                "type": "runtime-config",
                "model": "qoder-pro",
                "timestamp": "2026-10-20T09:00:01.000Z"
            }),
            user_record(
                session_id,
                "Add OAuth token refresh to the CLI",
                "2026-10-20T09:00:05.000Z",
            ),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:06.000Z",
                "isSidechain": false,
                "humanInput": {"text": "<system-reminder>\nopened auth.ts\n</system-reminder>"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:07.000Z",
                "isSidechain": false,
                "humanInput": {"text": "<system-reminder>\nnoise\n</system-reminder>\nPlease keep the refresh path"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:08.000Z",
                "isSidechain": true,
                "humanInput": {"text": "Sidechain: summarize the diff"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:09.000Z",
                "message": {"role": "user", "content": [{"type": "tool_result", "content": "ok"}]},
                "toolUseResult": {"type": "text"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:10.000Z",
                "isMeta": true,
                "humanInput": {"text": "Expanded skill body"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:11.000Z",
                "humanInput": {"text": "/compact"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:12.000Z",
                "humanInput": {"text": "[Image #1]"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-20T09:00:13.000Z",
                "isCompactSummary": true,
                "message": {"role": "user", "content": [{"type": "text", "text": "This session is being continued from a previous conversation about tokens."}]}
            }),
            user_record(
                session_id,
                "Also handle PKCE for the desktop login flow",
                "2026-10-20T09:10:00.000Z",
            ),
            json!({
                "type": "last-prompt",
                "lastPrompt": "Also handle PKCE for the desktop login flow"
            }),
        ],
    );

    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let summary = adapter().summarize(&path).unwrap();
        let prompts: Vec<_> = adapter().iter_prompts(&summary).unwrap().collect();
        let texts: Vec<_> = prompts.iter().map(|prompt| prompt.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "Add OAuth token refresh to the CLI",
                "Please keep the refresh path",
                "Also handle PKCE for the desktop login flow",
            ]
        );
        assert_eq!(summary.first_prompt, "Add OAuth token refresh to the CLI");
        assert_eq!(
            summary.last_prompt,
            "Also handle PKCE for the desktop login flow"
        );
        assert_eq!(summary.title, "Also handle PKCE for the desktop login flow");
        assert_eq!(summary.model, "qoder-pro");
        assert_eq!(summary.cwd, "/Users/example/project-alpha");
        assert!(!summary.archived);
    });
}

#[test]
fn load_digest_tracks_edits_tools_todos_and_compaction() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "b2c3d4e5-2222-4b2c-9d2e-222222222222";
    let path = session_path(tmp.path(), session_id);
    write_jsonl(
        &path,
        &[
            json!({
                "type": "workspace-directories",
                "directories": ["/Users/example/project-beta"],
                "timestamp": "2026-10-27T14:00:00.000Z"
            }),
            json!({
                "type": "runtime-config",
                "model": "qoder-lite",
                "timestamp": "2026-10-27T14:00:01.000Z"
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-27T14:00:05.000Z",
                "cwd": "/Users/example/project-beta",
                "gitBranch": "main",
                "entrypoint": "cli",
                "version": "1.2.3",
                "humanInput": {"text": "Add a dark mode toggle to settings"}
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-10-27T14:00:10.000Z",
                "cwd": "/Users/example/project-beta",
                "message": {"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "ignore me"},
                    {"type": "text", "text": "I'll add the toggle next to the existing theme setting."},
                    {"type": "tool_use", "name": "Write", "input": {"file_path": "src/settings/ThemeToggle.tsx"}}
                ]}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-27T14:00:12.000Z",
                "cwd": "/Users/example/project-beta",
                "message": {"role": "user", "content": [{"type": "tool_result", "content": "written"}]},
                "toolUseResult": {"type": "text"}
            }),
            json!({
                "type": "user",
                "timestamp": "2026-10-27T15:00:00.000Z",
                "isCompactSummary": true,
                "message": {"role": "user", "content": [{"type": "text", "text": "This session is being continued from a previous conversation. Remaining work: verify contrast."}]}
            }),
            json!({
                "type": "system",
                "subtype": "compact_boundary",
                "content": "Conversation compacted",
                "timestamp": "2026-10-27T15:00:01.000Z"
            }),
            json!({
                "type": "assistant",
                "timestamp": "2026-10-27T15:00:10.000Z",
                "cwd": "/Users/example/project-beta",
                "message": {"role": "assistant", "content": [
                    {"type": "text", "text": "I'll record the contrast check."},
                    {"type": "tool_use", "name": "Edit", "input": {"file_path": "/Users/example/project-beta/src/settings/ThemeToggle.tsx"}},
                    {"type": "tool_use", "name": "mcp_call", "input": {"toolName": "search", "arguments": {"query": "contrast tokens"}}}
                ]}
            }),
        ],
    );
    let tasks = tmp.path().join("tasks").join(session_id);
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(
        tasks.join("2.json"),
        r#"{"id":"2","subject":"Verify contrast","description":"","status":"pending"}"#,
    )
    .unwrap();
    std::fs::write(
        tasks.join("1.json"),
        r#"{"subject":"Add the theme provider","description":"Create a provider.","status":"completed"}"#,
    )
    .unwrap();
    std::fs::write(
        tasks.join("notes.json"),
        r#"{"subject":"skip me","status":"pending"}"#,
    )
    .unwrap();
    std::fs::write(tasks.join("3.json"), b"\xff{\"subject\":\"broken\"}").unwrap();

    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let summary = adapter().summarize(&path).unwrap();
        let detail = adapter().load(&summary).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert_eq!(detail.summary.model, "qoder-lite");
        assert_eq!(detail.summary.cwd, "/Users/example/project-beta");
        assert!(detail
            .compact_summary
            .contains("This session is being continued"));
        assert!(!detail.compact_summary.contains("Conversation compacted"));
        assert_eq!(detail.exchanges.len(), 1);
        assert_eq!(detail.exchanges[0].assistant_texts.len(), 2);
        assert!(detail.exchanges[0]
            .assistant_texts
            .iter()
            .all(|text| !text.contains("ignore me")));
        assert_eq!(detail.tool_counts.get("Write"), Some(&1));
        assert_eq!(detail.tool_counts.get("Edit"), Some(&1));
        assert_eq!(detail.tool_counts.get("mcp_call"), Some(&1));
        assert_eq!(
            detail.recent_tools.last().map(|call| call.detail.as_str()),
            Some("search contrast tokens")
        );
        assert_eq!(detail.edited_files.len(), 1);
        assert_eq!(
            detail.edited_files[0].path,
            "/Users/example/project-beta/src/settings/ThemeToggle.tsx"
        );
        assert_eq!(detail.edited_files[0].count, 2);

        assert_eq!(detail.todos.len(), 2);
        assert_eq!(detail.todos[0].id.as_deref(), Some("1"));
        assert_eq!(detail.todos[0].subject, "Add the theme provider");
        assert_eq!(detail.todos[0].status, "completed");
        assert_eq!(detail.todos[1].id.as_deref(), Some("2"));
        assert_eq!(detail.todos[1].description.as_deref(), Some(""));
        let value = serde_json::to_value(&detail.todos[1]).unwrap();
        let mut keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
        keys.sort();
        assert_eq!(keys, vec!["description", "id", "status", "subject"]);
    });
}

#[test]
fn empty_subject_todos_are_skipped_and_missing_id_uses_the_filename() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "c3d4e5f6-3333-4c3d-9e4f-333333333333";
    let path = session_path(tmp.path(), session_id);
    write_jsonl(
        &path,
        &[user_record(
            session_id,
            "Ship the todo list",
            "2026-10-20T09:00:05.000Z",
        )],
    );
    let tasks = tmp.path().join("tasks").join(session_id);
    std::fs::create_dir_all(&tasks).unwrap();
    std::fs::write(
        tasks.join("4.json"),
        r#"{"subject":"   ","status":"pending"}"#,
    )
    .unwrap();
    std::fs::write(
        tasks.join("10.json"),
        r#"{"id":"","subject":"Later step","status":"in_progress"}"#,
    )
    .unwrap();
    std::fs::write(tasks.join("2.json"), r#"{"subject":"Earlier step"}"#).unwrap();

    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let summary = adapter().summarize(&path).unwrap();
        let detail = adapter().load(&summary).unwrap();
        assert_eq!(
            detail
                .todos
                .iter()
                .map(|todo| todo.subject.as_str())
                .collect::<Vec<_>>(),
            vec!["Earlier step", "Later step"]
        );
        assert_eq!(detail.todos[0].id.as_deref(), Some("2"));
        assert_eq!(detail.todos[0].description.as_deref(), Some(""));
        assert_eq!(detail.todos[0].status, "");
        assert_eq!(detail.todos[1].id.as_deref(), Some("10"));
        let _typed: &TodoItem = &detail.todos[0];
    });
}

#[test]
fn archive_and_delete_flags_hide_sessions_until_included() {
    let tmp = tempfile::TempDir::new().unwrap();
    let archived_id = "a1b2c3d4-1111-4a1b-8c1d-111111111111";
    let deleted_id = "bbbbbbbb-2222-4b2c-9d2e-222222222222";
    let active_id = "cccccccc-3333-4c3d-9e4f-333333333333";
    for (id, text) in [
        (archived_id, "Archived oauth work"),
        (deleted_id, "Deleted session prompt"),
        (active_id, "Visible dark mode work"),
    ] {
        write_jsonl(
            &session_path(tmp.path(), id),
            &[user_record(id, text, "2026-10-20T09:00:05.000Z")],
        );
    }
    let db_path = tmp.path().join("main.sqlite");
    write_archive_db(
        &db_path,
        &[
            (archived_id, 1, None),
            (deleted_id, 0, Some(1_793_000_000_000)),
            (active_id, 0, None),
        ],
    );
    let before = std::fs::read(&db_path).unwrap();

    with_store(tmp.path(), &db_path, || {
        let archived = adapter()
            .summarize(&session_path(tmp.path(), archived_id))
            .unwrap();
        let deleted = adapter()
            .summarize(&session_path(tmp.path(), deleted_id))
            .unwrap();
        let active = adapter()
            .summarize(&session_path(tmp.path(), active_id))
            .unwrap();
        assert!(archived.archived);
        assert!(deleted.archived);
        assert!(!active.archived);

        let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(QoderCNAdapter)];
        let hidden = search_sessions_with(
            &adapters,
            &SearchOptions {
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(hidden.results.len(), 1);
        assert_eq!(hidden.results[0].session_id, active_id);

        let included = search_sessions_with(
            &adapters,
            &SearchOptions {
                limit: 0,
                include_archived: true,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(included.results.len(), 3);
    });

    assert_eq!(std::fs::read(&db_path).unwrap(), before);
    assert!(!PathBuf::from(format!("{}-wal", db_path.display())).exists());
    assert!(!PathBuf::from(format!("{}-shm", db_path.display())).exists());
}

#[test]
fn missing_corrupt_or_older_schema_database_leaves_every_session_active() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "a1b2c3d4-1111-4a1b-8c1d-111111111111";
    let path = session_path(tmp.path(), session_id);
    write_jsonl(
        &path,
        &[user_record(
            session_id,
            "Still active",
            "2026-10-20T09:00:05.000Z",
        )],
    );

    let missing = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing, || {
        let summary = adapter().summarize(&path).unwrap();
        assert!(!summary.archived);
    });

    let corrupt = tmp.path().join("corrupt.sqlite");
    std::fs::write(&corrupt, b"this is not a sqlite database").unwrap();
    with_store(tmp.path(), &corrupt, || {
        let summary = adapter().summarize(&path).unwrap();
        assert!(!summary.archived);
    });

    let legacy = tmp.path().join("legacy.sqlite");
    let conn = rusqlite::Connection::open(&legacy).unwrap();
    conn.execute("CREATE TABLE settings (key TEXT)", [])
        .unwrap();
    drop(conn);
    with_store(tmp.path(), &legacy, || {
        let summary = adapter().summarize(&path).unwrap();
        assert!(!summary.archived);
    });
}

#[test]
fn summarize_reads_only_a_bounded_slice_of_a_large_transcript() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "a9b8c7d6-1111-4a1b-8c1d-111111111111";
    let path = session_path(tmp.path(), session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut file = BufWriter::new(std::fs::File::create(&path).unwrap());
    let first = user_record(
        session_id,
        "Inspect the large session without loading it all",
        "2026-10-20T09:00:05.000Z",
    );
    writeln!(file, "{}", serde_json::to_string(&first).unwrap()).unwrap();
    writeln!(
        file,
        "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"thinking\",\"thinking\":\"{}\"}}]}}}}",
        "x".repeat(7_000_000)
    )
    .unwrap();
    let last = user_record(
        session_id,
        "Summarize only the current state",
        "2026-10-20T10:00:05.000Z",
    );
    writeln!(file, "{}", serde_json::to_string(&last).unwrap()).unwrap();
    writeln!(
        file,
        "{}",
        serde_json::to_string(&json!({
            "type": "last-prompt",
            "lastPrompt": "Summarize only the current state"
        }))
        .unwrap()
    )
    .unwrap();
    file.flush().unwrap();
    drop(file);

    let size = std::fs::metadata(&path).unwrap().len();
    assert!(size > 6_000_000);
    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        reset_summarize_bytes();
        let summary = adapter().summarize(&path).unwrap();
        let bytes_read = summarize_bytes_read();
        assert_eq!(summary.session_id, session_id);
        assert_eq!(
            summary.first_prompt,
            "Inspect the large session without loading it all"
        );
        assert_eq!(summary.last_prompt, "Summarize only the current state");
        assert!(bytes_read < TAIL_BYTES + 100_000);
        assert!(bytes_read < size / 8);
    });
}

#[test]
fn missing_last_prompt_record_reads_the_extended_tail() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "dddddddd-4444-4d4e-8f5a-444444444444";
    let path = session_path(tmp.path(), session_id);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut file = BufWriter::new(std::fs::File::create(&path).unwrap());
    writeln!(
        file,
        "{}",
        serde_json::to_string(&user_record(
            session_id,
            "Start in the head",
            "2026-10-20T09:00:05.000Z"
        ))
        .unwrap()
    )
    .unwrap();
    writeln!(
        file,
        "{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"thinking\",\"thinking\":\"{}\"}}]}}}}",
        "y".repeat(600_000)
    )
    .unwrap();
    writeln!(
        file,
        "{}",
        serde_json::to_string(&user_record(
            session_id,
            "Finish after the short tail",
            "2026-10-20T10:00:05.000Z"
        ))
        .unwrap()
    )
    .unwrap();
    file.flush().unwrap();
    drop(file);

    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        reset_summarize_bytes();
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.last_prompt, "Finish after the short tail");
        assert!(summarize_bytes_read() > TAIL_BYTES + 200_000);
    });
}

#[test]
fn task_execution_logs_are_not_sessions() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "eeeeeeee-5555-4e5f-9a6b-555555555555";
    let project = tmp
        .path()
        .join("projects")
        .join("-Users-example-project-alpha");
    write_jsonl(
        &project.join(format!("{session_id}.jsonl")),
        &[user_record(
            session_id,
            "Real session",
            "2026-10-20T09:00:05.000Z",
        )],
    );
    let transcript = project.join("transcript");
    std::fs::create_dir_all(&transcript).unwrap();
    write_jsonl(
        &transcript.join("task-11112222333344445555.session.execution.jsonl"),
        &[json!({"type": "progress", "message": "subagent-only-marker"})],
    );
    write_jsonl(
        &project.join("task-9999.session.execution.jsonl"),
        &[json!({"type": "user", "humanInput": {"text": "subagent-only-marker"}})],
    );

    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let paths = adapter().iter_session_paths().unwrap();
        assert_eq!(paths.len(), 1);
        assert!(paths[0].ends_with(format!("{session_id}.jsonl")));

        let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(QoderCNAdapter)];
        let found = search_sessions_with(
            &adapters,
            &SearchOptions {
                query: vec!["subagent-only-marker".into()],
                deep: true,
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert!(found.results.is_empty());
    });
}

#[test]
fn generic_last_prompt_falls_back_to_the_first_prompt() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "ffffffff-6666-4f6a-8b7c-666666666666";
    let path = session_path(tmp.path(), session_id);
    write_jsonl(
        &path,
        &[
            user_record(
                session_id,
                "Fix OAuth token refresh",
                "2026-10-20T09:00:05.000Z",
            ),
            user_record(session_id, "继续", "2026-10-20T09:10:00.000Z"),
            json!({"type": "last-prompt", "lastPrompt": "继续"}),
        ],
    );
    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.title, "Fix OAuth token refresh");
        assert_eq!(summary.last_prompt, "继续");
    });
}

#[test]
fn load_caps_exchanges_tools_and_edited_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "12121212-7777-4121-8121-121212121212";
    let mut records = Vec::new();
    for index in 1..=60 {
        records.push(user_record(
            session_id,
            &format!("Prompt {index}"),
            "2026-10-20T09:00:05.000Z",
        ));
    }
    let mut tools = Vec::new();
    for index in 1..=25 {
        tools.push(json!({
            "type": "tool_use",
            "name": "Read",
            "input": {"file_path": format!("/tmp/read-{index}")}
        }));
    }
    for index in 1..=40 {
        tools.push(json!({
            "type": "tool_use",
            "name": "Write",
            "input": {"file_path": format!("/tmp/edit-{index}")}
        }));
    }
    records.push(json!({
        "type": "assistant",
        "timestamp": "2026-10-20T09:30:00.000Z",
        "cwd": "/Users/example/project-alpha",
        "message": {"role": "assistant", "content": tools}
    }));
    let path = session_path(tmp.path(), session_id);
    write_jsonl(&path, &records);

    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let summary = adapter().summarize(&path).unwrap();
        let detail = adapter().load(&summary).unwrap();
        assert_eq!(detail.exchanges.len(), 50);
        assert_eq!(detail.exchanges[0].user_text, "Prompt 11");
        assert_eq!(detail.exchanges.last().unwrap().tools.len(), 8);
        assert_eq!(
            detail.exchanges.last().unwrap().tools[0].detail,
            "/tmp/edit-33"
        );
        assert_eq!(detail.recent_tools.len(), 20);
        assert_eq!(detail.recent_tools[0].detail, "/tmp/edit-21");
        assert_eq!(detail.edited_files.len(), 30);
        assert_eq!(detail.edited_files[0].path, "/tmp/edit-11");
        assert_eq!(detail.edited_files.last().unwrap().path, "/tmp/edit-40");
    });
}

#[test]
fn summary_truncates_prompts_but_iter_prompts_keeps_the_full_text() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "34343434-8888-4343-8343-343434343434";
    let text = "a".repeat(4_200);
    let path = session_path(tmp.path(), session_id);
    write_jsonl(
        &path,
        &[user_record(session_id, &text, "2026-10-20T09:00:05.000Z")],
    );
    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.first_prompt.chars().count(), 4_000);
        assert!(summary.first_prompt.ends_with('…'));
        let prompts: Vec<_> = adapter().iter_prompts(&summary).unwrap().collect();
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].text, text);
    });
}

#[test]
fn file_mtime_is_used_when_the_tail_has_no_timestamp() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "56565656-9999-4565-8565-565656565656";
    let path = session_path(tmp.path(), session_id);
    write_jsonl(
        &path,
        &[json!({
            "type": "user",
            "humanInput": {"text": "No clock on this record"}
        })],
    );
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_761_000_000))
        .unwrap();
    drop(file);

    let missing_db = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing_db, || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.title, "No clock on this record");
        assert!(summary.started.is_none());
        assert_eq!(summary.updated.timestamp(), 1_761_000_000);
    });
}
