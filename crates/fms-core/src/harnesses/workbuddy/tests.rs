use super::{WorkBuddyAdapter, APP_DB_ENV, HOME_ENV};
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary};
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::home_dir;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

const MAIN: &str = "c0de2101-aaaa-bbbb-cccc-111111111111";
const PLAIN: &str = "c0de2102-aaaa-bbbb-cccc-222222222222";
const ARCHIVED: &str = "c0de2103-aaaa-bbbb-cccc-333333333333";
const DELETED: &str = "c0de2104-aaaa-bbbb-cccc-444444444444";
const CLOUD: &str = "c0de2105-aaaa-bbbb-cccc-555555555555";
const ORPHAN: &str = "c0de2106-aaaa-bbbb-cccc-666666666666";

const CWD_ALPHA: &str = "/Users/example/project-alpha";
const CWD_GAMMA: &str = "/Users/example/project-gamma";
const CWD_BETA: &str = "/Users/example/project-beta";

const PROMPT_MAIN: &str = "Please refactor the handoff digest so the CLI stays bounded.";
const PROMPT_CONTINUE: &str = "继续";
const PROMPT_LAST: &str = "别再改了，先记下欠账。";
const PROMPT_PLAIN: &str = "Investigate the migration drift in project gamma.";
const PROMPT_ORPHAN: &str = "Orphan transcript without a row.";

const REMINDER: &str = "<system-reminder data-role=\"user-context\">\n<user_info>\nOS Version: darwin\n</user_info>\n</system-reminder>";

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
    // SAFETY: `edition_env_lock` serializes every test that touches these variables.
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

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::harnesses::workbuddy_family::edition_env_lock()
}

fn capture_env() -> EnvGuard {
    EnvGuard {
        home: std::env::var(HOME_ENV).ok(),
        db: std::env::var(APP_DB_ENV).ok(),
    }
}

fn with_store<T>(home: &Path, app_db: Option<&Path>, body: impl FnOnce() -> T) -> T {
    let _lock = env_lock();
    let previous = capture_env();
    set_env(HOME_ENV, &home.to_string_lossy());
    match app_db {
        Some(path) => set_env(APP_DB_ENV, &path.to_string_lossy()),
        None => unset_env(APP_DB_ENV),
    }
    let value = body();
    drop(previous);
    value
}

fn adapter() -> WorkBuddyAdapter {
    WorkBuddyAdapter
}

fn ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    chrono::NaiveDate::from_ymd_opt(year, month, day)
        .unwrap()
        .and_hms_opt(hour, minute, 0)
        .unwrap()
        .and_utc()
        .timestamp_millis()
}

fn set_mtime(path: &Path, secs: u64) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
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
    body.push_str("not-json\n");
    std::fs::write(path, body).unwrap();
}

fn user_message(
    session_id: &str,
    cwd: &str,
    when: i64,
    text: &str,
    starts_new: Option<bool>,
) -> Value {
    let mut provider = json!({"agent": "cli"});
    if let Some(flag) = starts_new {
        provider["startsNewUserRequest"] = json!(flag);
    }
    json!({
        "type": "message",
        "sessionId": session_id,
        "timestamp": when,
        "cwd": cwd,
        "id": format!("msg-{when}"),
        "role": "user",
        "providerData": provider,
        "content": [{"type": "input_text", "text": text}],
    })
}

fn assistant_message(session_id: &str, cwd: &str, when: i64, text: &str, model: &str) -> Value {
    json!({
        "type": "message",
        "sessionId": session_id,
        "timestamp": when,
        "cwd": cwd,
        "id": format!("msg-assistant-{when}"),
        "role": "assistant",
        "providerData": {"agent": "cli", "requestModelId": model},
        "content": [{"type": "output_text", "text": text}],
    })
}

fn function_call(session_id: &str, cwd: &str, when: i64, name: &str, arguments: Value) -> Value {
    json!({
        "type": "function_call",
        "sessionId": session_id,
        "timestamp": when,
        "cwd": cwd,
        "id": format!("call-{when}"),
        "name": name,
        "arguments": serde_json::to_string(&arguments).unwrap(),
        "providerData": {"agent": "cli", "requestModelId": "wb-synthetic-1"},
    })
}

struct DbRow<'a> {
    id: &'a str,
    cwd: &'a str,
    title: &'a str,
    custom_title: Option<&'a str>,
    status: &'a str,
    model: &'a str,
    created: i64,
    updated: i64,
    deleted_at: Option<i64>,
    visibility: Option<&'a str>,
}

fn write_db(path: &Path, rows: &[DbRow<'_>]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "PRAGMA journal_mode=DELETE;
         CREATE TABLE sessions (
            id TEXT PRIMARY KEY,
            cwd TEXT,
            title TEXT,
            custom_title TEXT,
            status TEXT,
            model TEXT,
            created_at INTEGER,
            updated_at INTEGER,
            deleted_at INTEGER,
            visibility TEXT
         );",
    )
    .unwrap();
    for row in rows {
        conn.execute(
            "INSERT INTO sessions (id, cwd, title, custom_title, status, model, created_at, updated_at, deleted_at, visibility)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            rusqlite::params![
                row.id,
                row.cwd,
                row.title,
                row.custom_title,
                row.status,
                row.model,
                row.created,
                row.updated,
                row.deleted_at,
                row.visibility,
            ],
        )
        .unwrap();
    }
}

fn transcript(home: &Path, slug: &str, session_id: &str) -> PathBuf {
    home.join("projects")
        .join(slug)
        .join(format!("{session_id}.jsonl"))
}

fn build_home(home: &Path) -> PathBuf {
    std::fs::create_dir_all(home).unwrap();
    let main_created = ms(2026, 10, 20, 9, 9);
    let main_updated = ms(2026, 10, 20, 10, 9);
    let plain_updated = ms(2026, 10, 27, 15, 30);
    let orphan_at = ms(2026, 10, 25, 8, 0);
    let deleted_at = ms(2026, 10, 24, 11, 30);
    let cloud_updated = ms(2026, 10, 23, 9, 30);
    let archived_updated = ms(2026, 10, 21, 10, 5);

    let main_path = transcript(home, "alpha", MAIN);
    write_jsonl(
        &main_path,
        &[
            json!({
                "type": "session-meta",
                "sessionId": MAIN,
                "timestamp": main_created,
                "cwd": "/tmp/should-not-win",
                "id": "meta-1",
            }),
            user_message(
                MAIN,
                "/tmp/should-not-win",
                ms(2026, 10, 20, 9, 10),
                &format!("{REMINDER}\n<user_query>{PROMPT_MAIN}</user_query>"),
                Some(true),
            ),
            assistant_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 11),
                "I'll read the parser first.",
                "wb-synthetic-2",
            ),
            function_call(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 12),
                "Read",
                json!({"file_path": "/Users/example/project-alpha/src/handoff.ts"}),
            ),
            json!({
                "type": "function_call_result",
                "sessionId": MAIN,
                "timestamp": ms(2026, 10, 20, 9, 13),
                "name": "Read",
                "output": {"type": "text", "text": "synthetic output"},
            }),
            function_call(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 14),
                "Edit",
                json!({"file_path": "/Users/example/project-alpha/src/handoff.ts"}),
            ),
            function_call(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 16),
                "Edit",
                json!({"file_path": "docs/handoff.md"}),
            ),
            json!({
                "type": "ai-title",
                "sessionId": MAIN,
                "timestamp": ms(2026, 10, 20, 9, 17),
                "aiTitle": "Generated title that loses to the database",
            }),
            json!({
                "type": "reasoning",
                "sessionId": MAIN,
                "timestamp": ms(2026, 10, 20, 9, 18),
                "rawContent": [{"type": "reasoning_text", "text": "Synthetic reasoning."}],
            }),
            user_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 0),
                PROMPT_CONTINUE,
                Some(true),
            ),
            function_call(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 1),
                "Bash",
                json!({"command": "python3 -m unittest tests.test_handoff", "description": "Run tests"}),
            ),
            user_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 5),
                "<task-notification>\n<task-id>AB12CD</task-id>\n</task-notification>",
                None,
            ),
            user_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 6),
                REMINDER,
                Some(true),
            ),
            user_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 7),
                &format!("{REMINDER}\n<user_query>{PROMPT_LAST}</user_query>"),
                Some(false),
            ),
            assistant_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 8),
                "Understood, stopping here.",
                "wb-synthetic-2",
            ),
            json!({
                "type": "file-history-snapshot",
                "sessionId": MAIN,
                "timestamp": main_updated,
                "snapshot": {"trackedFileBackups": {}},
            }),
        ],
    );

    let plain_path = transcript(home, "gamma", PLAIN);
    write_jsonl(
        &plain_path,
        &[
            user_message(
                PLAIN,
                CWD_GAMMA,
                ms(2026, 10, 27, 15, 0),
                &format!("{REMINDER}\n<user_query>{PROMPT_PLAIN}</user_query>"),
                Some(true),
            ),
            assistant_message(
                PLAIN,
                CWD_GAMMA,
                ms(2026, 10, 27, 15, 1),
                "Checking the ledger. deep-only-needle found here.",
                "wb-synthetic-2",
            ),
            user_message(
                PLAIN,
                CWD_GAMMA,
                plain_updated,
                &format!("{REMINDER}\n<user_query>{PROMPT_CONTINUE}</user_query>"),
                Some(true),
            ),
        ],
    );

    let archived_path = transcript(home, "beta", ARCHIVED);
    write_jsonl(
        &archived_path,
        &[user_message(
            ARCHIVED,
            CWD_BETA,
            ms(2026, 10, 21, 9, 30),
            &format!("{REMINDER}\n<user_query>The archived-needle lives here.</user_query>"),
            Some(true),
        )],
    );
    let deleted_path = transcript(home, "beta", DELETED);
    write_jsonl(
        &deleted_path,
        &[user_message(
            DELETED,
            CWD_BETA,
            ms(2026, 10, 24, 10, 0),
            &format!("{REMINDER}\n<user_query>Deleted scratch notes.</user_query>"),
            Some(true),
        )],
    );
    let cloud_path = transcript(home, "beta", CLOUD);
    write_jsonl(
        &cloud_path,
        &[user_message(
            CLOUD,
            CWD_BETA,
            ms(2026, 10, 23, 9, 0),
            &format!("{REMINDER}\n<user_query>Cloud transport session.</user_query>"),
            Some(true),
        )],
    );
    let orphan_path = transcript(home, "gamma", ORPHAN);
    write_jsonl(
        &orphan_path,
        &[user_message(
            ORPHAN,
            CWD_GAMMA,
            orphan_at,
            &format!("{REMINDER}\n<user_query>{PROMPT_ORPHAN}</user_query>"),
            Some(true),
        )],
    );

    let empty = home
        .join("projects")
        .join("alpha")
        .join("c0de2111-aaaa-bbbb-cccc-bbbbbbbbbbbb.jsonl");
    std::fs::write(&empty, "").unwrap();
    // Newer than every real transcript so discovery order stays deterministic.
    // Listing still omits it: summarize rejects a file with no records.
    set_mtime(&empty, (ms(2026, 10, 28, 12, 0) / 1000) as u64);
    let rollback = home
        .join("projects")
        .join("alpha")
        .join(format!("{MAIN}.file-rollback.ndjson"));
    std::fs::write(&rollback, "{\"type\":\"rollback\"}\n").unwrap();
    let nested = home
        .join("projects")
        .join("alpha")
        .join(MAIN)
        .join("tool-results")
        .join("extra.jsonl");
    if let Some(parent) = nested.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&nested, "{\"type\":\"message\"}\n").unwrap();

    for (path, stamp) in [
        (&main_path, main_updated),
        (&plain_path, plain_updated),
        (&archived_path, archived_updated),
        (&deleted_path, ms(2026, 10, 24, 11, 10)),
        (&cloud_path, cloud_updated),
        (&orphan_path, orphan_at),
    ] {
        set_mtime(path, (stamp / 1000) as u64);
    }

    let tasks = home.join("tasks").join(MAIN);
    std::fs::create_dir_all(&tasks).unwrap();
    let todo_files = [
        (
            "9.json",
            1_700_000_000,
            "Refactor handoff digest",
            "pending",
        ),
        (
            "1.json",
            1_700_000_100,
            "Document compaction fallback",
            "in_progress",
        ),
        ("3.json", 1_700_000_200, "Trim digest output", "done"),
    ];
    for (name, stamp, subject, status) in todo_files {
        let path = tasks.join(name);
        std::fs::write(
            &path,
            serde_json::to_string(&json!({
                "subject": subject,
                "description": "synthetic",
                "status": status,
            }))
            .unwrap(),
        )
        .unwrap();
        set_mtime(&path, stamp);
    }

    let db = home.join("workbuddy.db");
    write_db(
        &db,
        &[
            DbRow {
                id: MAIN,
                cwd: CWD_ALPHA,
                title: "Refactor handoff digest for the CLI",
                custom_title: None,
                status: "completed",
                model: "wb-synthetic-1",
                created: main_created,
                updated: main_updated,
                deleted_at: None,
                visibility: None,
            },
            DbRow {
                id: PLAIN,
                cwd: CWD_GAMMA,
                title: "",
                custom_title: None,
                status: "completed",
                model: "wb-synthetic-1",
                created: ms(2026, 10, 27, 15, 0),
                updated: plain_updated,
                deleted_at: None,
                visibility: None,
            },
            DbRow {
                id: ARCHIVED,
                cwd: CWD_BETA,
                title: "Quota recovery notes",
                custom_title: None,
                status: "archived",
                model: "wb-synthetic-1",
                created: ms(2026, 10, 21, 9, 30),
                updated: archived_updated,
                deleted_at: None,
                visibility: None,
            },
            DbRow {
                id: DELETED,
                cwd: CWD_BETA,
                title: "Deleted scratch session",
                custom_title: None,
                status: "completed",
                model: "wb-synthetic-1",
                created: ms(2026, 10, 24, 10, 0),
                updated: ms(2026, 10, 24, 11, 10),
                deleted_at: Some(deleted_at),
                visibility: None,
            },
            DbRow {
                id: CLOUD,
                cwd: CWD_BETA,
                title: "Cloud transport session",
                custom_title: None,
                status: "completed",
                model: "wb-synthetic-1",
                created: ms(2026, 10, 23, 9, 0),
                updated: cloud_updated,
                deleted_at: Some(-1),
                visibility: None,
            },
        ],
    );
    db
}

fn search(
    home: &Path,
    db: Option<&Path>,
    include_archived: bool,
    deep: bool,
    query: &str,
) -> Vec<SessionSummary> {
    with_store(home, db, || {
        search_sessions_with(
            &[Arc::new(adapter()) as Arc<dyn HarnessAdapter>],
            &SearchOptions {
                query: if query.is_empty() {
                    Vec::new()
                } else {
                    vec![query.to_string()]
                },
                limit: 0,
                deep,
                include_archived,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap()
        .results
    })
}

fn summary_of(home: &Path, db: &Path, session_id: &str) -> SessionSummary {
    with_store(home, Some(db), || {
        let path = adapter()
            .iter_session_paths()
            .unwrap()
            .into_iter()
            .find(|path| path.file_stem().unwrap() == session_id)
            .unwrap();
        adapter().summarize(&path).unwrap()
    })
}

fn detail_of(home: &Path, db: &Path, session_id: &str) -> SessionDetail {
    with_store(home, Some(db), || {
        let summary = {
            let path = adapter()
                .iter_session_paths()
                .unwrap()
                .into_iter()
                .find(|path| path.file_stem().unwrap() == session_id)
                .unwrap();
            adapter().summarize(&path).unwrap()
        };
        adapter().load(&summary).unwrap()
    })
}

fn prompt_texts(home: &Path, db: &Path, session_id: &str) -> Vec<String> {
    with_store(home, Some(db), || {
        let summary = {
            let path = adapter()
                .iter_session_paths()
                .unwrap()
                .into_iter()
                .find(|path| path.file_stem().unwrap() == session_id)
                .unwrap();
            adapter().summarize(&path).unwrap()
        };
        adapter()
            .iter_prompts(&summary)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect()
    })
}

fn iso(value: Option<DateTime<Utc>>) -> Option<String> {
    crate::util::to_iso(value)
}

fn sidecars(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal") {
                found.push(path);
            }
        }
    }
    found
}

/// Domestic `workbuddy-cn` is ready and keeps its own ref namespace.
/// `wb` stays on the international edition; `wb-cn` is the domestic alias.
#[test]
fn registry_lists_workbuddy_ready_and_domestic_cn_ready() {
    assert_eq!(adapter().name(), "workbuddy");
    assert_eq!(adapter().aliases(), ["workbuddy", "workbuddy-ai", "wb"]);
    assert_eq!(adapter().variants(), "desktop");
    assert_eq!(adapter().store_hint(), "~/.workbuddy-ai");
    assert_eq!(HOME_ENV, "FMS_WORKBUDDY_HOME");
    assert_eq!(APP_DB_ENV, "FMS_WORKBUDDY_APP_DB");

    assert_eq!(lookup_harness("workbuddy").unwrap().name(), "workbuddy");
    assert_eq!(lookup_harness("workbuddy-ai").unwrap().name(), "workbuddy");
    assert_eq!(lookup_harness("wb").unwrap().name(), "workbuddy");
    assert_eq!(
        lookup_harness("workbuddy-cn").unwrap().name(),
        "workbuddy-cn"
    );
    assert_eq!(lookup_harness("wb-cn").unwrap().name(), "workbuddy-cn");
    assert!(PLANNED.iter().all(|row| row.name != "workbuddy"));
    assert!(PLANNED.iter().all(|row| row.name != "workbuddy-cn"));

    let rows = harness_rows();
    let ready: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "workbuddy")
        .collect();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["status"], "ready");
    assert_eq!(ready[0]["variants"], "desktop");
    assert_eq!(ready[0]["store"], "~/.workbuddy-ai");
    assert_eq!(ready[0]["aliases"], "workbuddy, workbuddy-ai, wb");
    let cn: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "workbuddy-cn")
        .collect();
    assert_eq!(cn.len(), 1);
    assert_eq!(cn[0]["status"], "ready");
    assert_eq!(cn[0]["variants"], "desktop");
    assert_eq!(cn[0]["store"], "~/.workbuddy");
    assert_eq!(
        cn[0]["aliases"],
        "workbuddy-cn, workbuddycn, workbuddy_cn, wb-cn"
    );
}

#[test]
fn home_defaults_to_dot_workbuddy_ai_and_respects_env() {
    let _lock = env_lock();
    let previous = capture_env();
    unset_env(HOME_ENV);
    unset_env(APP_DB_ENV);
    assert_eq!(adapter().home(), home_dir().unwrap().join(".workbuddy-ai"));

    set_env(HOME_ENV, "");
    assert_eq!(adapter().home(), home_dir().unwrap().join(".workbuddy-ai"));

    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("workbuddy-home");
    set_env(HOME_ENV, &home.to_string_lossy());
    assert_eq!(adapter().home(), home);

    set_env(HOME_ENV, "~/fms-workbuddy-unit");
    assert_eq!(
        adapter().home(),
        home_dir().unwrap().join("fms-workbuddy-unit")
    );
    drop(previous);
}

#[test]
fn lists_active_sessions_and_skips_placeholders() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);

    let paths = with_store(&home, Some(&db), || adapter().iter_session_paths().unwrap());
    let ids: Vec<_> = paths
        .iter()
        .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        ids,
        vec![
            "c0de2111-aaaa-bbbb-cccc-bbbbbbbbbbbb".to_string(),
            PLAIN.to_string(),
            ORPHAN.to_string(),
            DELETED.to_string(),
            CLOUD.to_string(),
            ARCHIVED.to_string(),
            MAIN.to_string(),
        ]
    );
    assert!(paths
        .iter()
        .all(|path| path.extension().unwrap() == "jsonl"));
    assert!(!ids.iter().any(|id| id.contains("rollback")));

    let active = search(&home, Some(&db), false, false, "");
    assert_eq!(
        active
            .iter()
            .map(|summary| summary.session_id.as_str())
            .collect::<Vec<_>>(),
        vec![PLAIN, ORPHAN, CLOUD, MAIN]
    );
    assert!(active.iter().all(|summary| !summary.archived));

    let all = search(&home, Some(&db), true, false, "");
    let marks: Vec<_> = all
        .iter()
        .map(|summary| (summary.session_id.as_str(), summary.archived))
        .collect();
    assert_eq!(
        marks,
        vec![
            (PLAIN, false),
            (ORPHAN, false),
            (DELETED, true),
            (CLOUD, false),
            (ARCHIVED, true),
            (MAIN, false),
        ]
    );
}

#[test]
fn database_titles_archive_flags_and_orphan_cwd() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);

    let main = summary_of(&home, &db, MAIN);
    assert_eq!(main.title, "Refactor handoff digest for the CLI");
    assert_eq!(main.cwd, CWD_ALPHA);
    assert_eq!(main.model, "wb-synthetic-1");
    assert_eq!(main.entrypoint, "desktop");
    assert_eq!(main.variants, "desktop");
    assert_eq!(main.branch, "");
    assert_eq!(main.version, "");
    assert!(!main.archived);
    assert!(main.size_bytes > 0);
    assert_eq!(main.first_prompt, PROMPT_MAIN);
    assert_eq!(main.last_prompt, PROMPT_LAST);
    assert_eq!(iso(main.started).as_deref(), Some("2026-10-20T09:09:00Z"));
    assert_eq!(
        iso(Some(main.updated)).as_deref(),
        Some("2026-10-20T10:09:00Z")
    );

    let plain = summary_of(&home, &db, PLAIN);
    assert_eq!(plain.title, PROMPT_PLAIN);
    assert_eq!(plain.last_prompt, PROMPT_CONTINUE);
    assert_eq!(plain.model, "wb-synthetic-1");
    assert!(!plain.archived);

    let orphan = summary_of(&home, &db, ORPHAN);
    assert_eq!(orphan.cwd, CWD_GAMMA);
    assert_eq!(orphan.title, PROMPT_ORPHAN);
    assert!(!orphan.archived);
    assert_eq!(orphan.model, "");

    assert!(summary_of(&home, &db, ARCHIVED).archived);
    assert!(summary_of(&home, &db, DELETED).archived);
    assert!(!summary_of(&home, &db, CLOUD).archived);
}

#[test]
fn load_digest_extracts_prompts_tools_edits_and_todos() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);
    let detail = detail_of(&home, &db, MAIN);

    assert_eq!(detail.turn_count, 3);
    assert_eq!(detail.compact_summary, "");
    assert_eq!(detail.summary.model, "wb-synthetic-1");
    assert_eq!(
        detail
            .exchanges
            .iter()
            .map(|exchange| exchange.user_text.as_str())
            .collect::<Vec<_>>(),
        vec![PROMPT_MAIN, PROMPT_CONTINUE, PROMPT_LAST]
    );
    assert_eq!(
        detail.exchanges[0].assistant_texts,
        vec!["I'll read the parser first.".to_string()]
    );
    assert_eq!(
        detail.exchanges[0]
            .tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect::<Vec<_>>(),
        vec!["Read", "Edit", "Edit"]
    );
    assert_eq!(
        detail.exchanges[1].tools[0].detail,
        "python3 -m unittest tests.test_handoff"
    );
    assert_eq!(
        detail.edited_files,
        vec![
            crate::models::EditedFile {
                path: "/Users/example/project-alpha/src/handoff.ts".to_string(),
                count: 1,
            },
            crate::models::EditedFile {
                path: "/Users/example/project-alpha/docs/handoff.md".to_string(),
                count: 1,
            },
        ]
    );
    assert_eq!(detail.tool_counts.get("Edit"), Some(&2));
    assert_eq!(detail.tool_counts.get("Read"), Some(&1));
    assert_eq!(detail.tool_counts.get("Bash"), Some(&1));
    assert_eq!(detail.tool_counts.len(), 3);
    assert_eq!(
        detail
            .todos
            .iter()
            .map(|todo| (todo.subject.as_str(), todo.status.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("Refactor handoff digest", "pending"),
            ("Document compaction fallback", "in_progress"),
            ("Trim digest output", "completed"),
        ]
    );
    assert!(detail.todos.iter().all(|todo| todo.id.is_none()));

    let prompts = prompt_texts(&home, &db, MAIN);
    assert_eq!(prompts, vec![PROMPT_MAIN, PROMPT_CONTINUE, PROMPT_LAST]);
    for text in &prompts {
        assert!(!text.contains("<system-reminder"));
        assert!(!text.contains("<task-notification>"));
        assert!(!text.contains("<user_query>"));
    }
}

#[test]
fn user_query_fallback_compaction_and_summary_records() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir_all(home.join("projects").join("alpha")).unwrap();
    let session_id = "c0de2108-aaaa-bbbb-cccc-888888888888";
    let path = transcript(&home, "alpha", session_id);
    write_jsonl(
        &path,
        &[
            json!({
                "type": "summary",
                "sessionId": session_id,
                "timestamp": ms(2026, 10, 20, 9, 0),
                "providerData": {"source": "initial-user-message"},
                "summary": "Denormalized initial prompt.",
            }),
            user_message(
                session_id,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 1),
                "<user_query>First block.</user_query>\n<user_query>Second block.</user_query>",
                Some(false),
            ),
            user_message(
                session_id,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 2),
                "<user_query>Meta hidden.</user_query>",
                Some(true),
            ),
            user_message(
                session_id,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 3),
                "/compact",
                Some(true),
            ),
            json!({
                "type": "message",
                "sessionId": session_id,
                "timestamp": ms(2026, 10, 20, 9, 4),
                "role": "user",
                "providerData": {"compactType": "manual"},
                "content": [{"type": "input_text", "text": "A previous turn asked to bound the digest.\n<cb_summary>Kept summary body.</cb_summary>"}],
            }),
        ],
    );
    let meta = path.with_file_name(format!("{session_id}.jsonl"));
    let _ = meta;
    let record = path.clone();
    let raw = std::fs::read(&record).unwrap();
    let mut patched = raw;
    // Mark the "Meta hidden" record as injected. It is the third JSON object.
    let text = String::from_utf8(patched.split_off(0)).unwrap();
    let text = text.replacen(
        "\"providerData\":{\"agent\":\"cli\",\"startsNewUserRequest\":true}",
        "\"providerData\":{\"agent\":\"cli\",\"startsNewUserRequest\":true,\"isMeta\":true}",
        1,
    );
    std::fs::write(&path, text).unwrap();

    let db = home.join("missing-workbuddy.db");
    with_store(&home, Some(&db), || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.first_prompt, "First block.\nSecond block.");
        assert!(!summary.archived);
        let prompts = adapter()
            .iter_prompts(&summary)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect::<Vec<_>>();
        assert_eq!(prompts, vec!["First block.\nSecond block.".to_string()]);
        let detail = adapter().load(&summary).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert_eq!(detail.compact_summary, "Kept summary body.");
        assert!(!detail.compact_summary.contains("<cb_summary>"));
    });
}

#[test]
fn summary_record_fills_first_prompt_only_when_no_human_prompt_exists() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let path = transcript(&home, "alpha", "c0de2110-aaaa-bbbb-cccc-aaaaaaaaaaaa");
    write_jsonl(
        &path,
        &[json!({
            "type": "summary",
            "sessionId": "c0de2110-aaaa-bbbb-cccc-aaaaaaaaaaaa",
            "timestamp": ms(2026, 10, 20, 9, 0),
            "cwd": CWD_ALPHA,
            "providerData": {"source": "initial-user-message"},
            "summary": "Fallback initial prompt.",
        })],
    );
    with_store(&home, None, || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.first_prompt, "Fallback initial prompt.");
        assert_eq!(summary.last_prompt, "Fallback initial prompt.");
        assert_eq!(summary.cwd, CWD_ALPHA);
        assert!(adapter().iter_prompts(&summary).unwrap().next().is_none());
    });
}

#[test]
fn missing_or_unreadable_database_degrades_to_active() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);
    assert!(summary_of(&home, &db, ARCHIVED).archived);

    std::fs::remove_file(&db).unwrap();
    let active = search(&home, None, false, false, "");
    assert!(active.iter().any(|summary| summary.session_id == ARCHIVED));
    assert!(active.iter().any(|summary| summary.session_id == DELETED));
    assert!(active.iter().all(|summary| !summary.archived));

    std::fs::write(&db, b"this is not a sqlite database").unwrap();
    let again = search(&home, Some(&db), false, false, "");
    assert!(again
        .iter()
        .any(|summary| summary.session_id == ARCHIVED && !summary.archived));
}

#[test]
fn archive_cache_is_keyed_by_database_path() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home_a = tmp.path().join("a");
    let home_b = tmp.path().join("b");
    let session_id = "c0de2120-aaaa-bbbb-cccc-121212121212";
    for home in [&home_a, &home_b] {
        let path = transcript(home, "alpha", session_id);
        write_jsonl(
            &path,
            &[user_message(
                session_id,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 0),
                "<user_query>Please keep the handoff digest bounded.</user_query>",
                Some(true),
            )],
        );
    }
    let db_a = home_a.join("workbuddy.db");
    let db_b = home_b.join("workbuddy.db");
    let row = |status: &'static str, title: &'static str| DbRow {
        id: session_id,
        cwd: CWD_ALPHA,
        title,
        custom_title: None,
        status,
        model: "wb-synthetic-1",
        created: ms(2026, 10, 20, 9, 0),
        updated: ms(2026, 10, 20, 9, 5),
        deleted_at: None,
        visibility: None,
    };
    write_db(&db_a, &[row("archived", "Title-AAA")]);
    std::fs::copy(&db_a, &db_b).unwrap();
    {
        let conn = rusqlite::Connection::open(&db_b).unwrap();
        conn.execute(
            "UPDATE sessions SET status = 'complete', title = 'Title-BBB' WHERE id = ?1",
            [session_id],
        )
        .unwrap();
    }
    let stamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    std::fs::File::options()
        .write(true)
        .open(&db_a)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    std::fs::File::options()
        .write(true)
        .open(&db_b)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    assert_eq!(
        std::fs::metadata(&db_a).unwrap().len(),
        std::fs::metadata(&db_b).unwrap().len(),
        "same-size databases are the case a path-less cache would confuse"
    );

    let left = summary_of(&home_a, &db_a, session_id);
    let right = summary_of(&home_b, &db_b, session_id);
    let left_again = summary_of(&home_a, &db_a, session_id);
    assert!(left.archived);
    assert_eq!(left.title, "Title-AAA");
    assert!(!right.archived);
    assert_eq!(right.title, "Title-BBB");
    assert!(left_again.archived);
    assert_eq!(left_again.title, "Title-AAA");
}

#[test]
fn visibility_archived_and_custom_title_win() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let hidden = "c0de2107-aaaa-bbbb-cccc-777777777777";
    let custom = "c0de2107-aaaa-bbbb-cccc-888888888888";
    let generic = "c0de2107-aaaa-bbbb-cccc-999999999999";
    let generated = "c0de2107-aaaa-bbbb-cccc-aaaaaaaaaa01";
    for (id, text) in [
        (hidden, "Hidden by visibility."),
        (custom, "Please refactor the bounded digest now."),
        (generic, "Please keep a specific database title."),
        (generated, "Please refactor the bounded digest now."),
    ] {
        write_jsonl(
            &transcript(&home, "alpha", id),
            &[user_message(
                id,
                CWD_ALPHA,
                ms(2026, 10, 20, 9, 0),
                &format!("<user_query>{text}</user_query>"),
                Some(false),
            )],
        );
    }
    let generated_path = transcript(&home, "alpha", generated);
    let mut records = std::fs::read_to_string(&generated_path).unwrap();
    records.push_str(
        &serde_json::to_string(&json!({
            "type": "ai-title",
            "sessionId": generated,
            "timestamp": ms(2026, 10, 20, 9, 1),
            "aiTitle": "Generated from the model",
        }))
        .unwrap(),
    );
    records.push('\n');
    std::fs::write(&generated_path, records).unwrap();

    let db = home.join("workbuddy.db");
    write_db(
        &db,
        &[
            DbRow {
                id: hidden,
                cwd: CWD_ALPHA,
                title: "Visible title",
                custom_title: None,
                status: "completed",
                model: "",
                created: ms(2026, 10, 20, 9, 0),
                updated: ms(2026, 10, 20, 9, 5),
                deleted_at: None,
                visibility: Some("Archived"),
            },
            DbRow {
                id: custom,
                cwd: CWD_ALPHA,
                title: "Database title",
                custom_title: Some("Custom handoff title"),
                status: "completed",
                model: "",
                created: ms(2026, 10, 20, 9, 0),
                updated: ms(2026, 10, 20, 10, 0),
                deleted_at: None,
                visibility: None,
            },
            DbRow {
                id: generic,
                cwd: CWD_ALPHA,
                title: "Database title wins",
                custom_title: Some("继续"),
                status: "completed",
                model: "",
                created: ms(2026, 10, 20, 9, 0),
                updated: ms(2026, 10, 20, 11, 0),
                deleted_at: None,
                visibility: None,
            },
            DbRow {
                id: generated,
                cwd: CWD_ALPHA,
                title: "   ",
                custom_title: None,
                status: "completed",
                model: "",
                created: ms(2026, 10, 20, 9, 0),
                updated: ms(2026, 10, 20, 12, 0),
                deleted_at: None,
                visibility: None,
            },
        ],
    );

    assert!(summary_of(&home, &db, hidden).archived);
    assert_eq!(summary_of(&home, &db, custom).title, "Custom handoff title");
    assert_eq!(summary_of(&home, &db, generic).title, "Database title wins");
    assert_eq!(
        summary_of(&home, &db, generated).title,
        "Generated from the model"
    );
}

#[test]
fn contains_scans_only_that_transcript() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);
    let plain = summary_of(&home, &db, PLAIN);
    let main = summary_of(&home, &db, MAIN);

    with_store(&home, Some(&db), || {
        let before = std::fs::read(&db).unwrap();
        assert!(adapter()
            .contains(&plain, &["deep-only-needle".to_string()])
            .unwrap());
        assert!(!adapter()
            .contains(
                &plain,
                &["deep-only-needle".to_string(), "missing-token".to_string()]
            )
            .unwrap());
        assert!(!adapter()
            .contains(&main, &["deep-only-needle".to_string()])
            .unwrap());
        assert_eq!(std::fs::read(&db).unwrap(), before);
        assert!(sidecars(&home).is_empty());
    });

    let deep = search(&home, Some(&db), false, true, "deep-only-needle");
    assert_eq!(deep.len(), 1);
    assert_eq!(deep[0].session_id, PLAIN);
    assert!(search(&home, Some(&db), false, false, "deep-only-needle").is_empty());

    let hidden = search(&home, Some(&db), false, true, "archived-needle");
    assert!(hidden.is_empty());
    let revealed = search(&home, Some(&db), true, true, "archived-needle");
    assert_eq!(revealed.len(), 1);
    assert_eq!(revealed[0].session_id, ARCHIVED);
}

#[test]
fn reads_do_not_create_wal_shm_or_journal() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);
    let before_db = std::fs::read(&db).unwrap();
    let main_path = transcript(&home, "alpha", MAIN);
    let before_transcript = std::fs::read(&main_path).unwrap();

    with_store(&home, Some(&db), || {
        let summary = adapter().summarize(&main_path).unwrap();
        let _detail = adapter().load(&summary).unwrap();
        let _prompts: Vec<_> = adapter().iter_prompts(&summary).unwrap().collect();
        assert!(adapter()
            .contains(&summary, &["handoff".to_string()])
            .unwrap());
        assert!(adapter().owns(&main_path));
        assert!(adapter().resume_argv(&summary).is_none());
    });

    assert_eq!(std::fs::read(&db).unwrap(), before_db);
    assert_eq!(std::fs::read(&main_path).unwrap(), before_transcript);
    assert!(sidecars(&home).is_empty());
}

#[test]
fn empty_store_and_older_schema_are_safe() {
    let tmp = tempfile::TempDir::new().unwrap();
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    with_store(&empty, None, || {
        assert!(adapter().iter_session_paths().unwrap().is_empty());
    });
    assert!(search(&empty, None, true, false, "").is_empty());

    let home = tmp.path().join("old");
    let session_id = "c0de2130-aaaa-bbbb-cccc-303030303030";
    let path = transcript(&home, "alpha", session_id);
    write_jsonl(
        &path,
        &[user_message(
            session_id,
            CWD_GAMMA,
            ms(2026, 10, 20, 9, 0),
            "<user_query>Older schema still lists this session.</user_query>",
            Some(true),
        )],
    );
    let db = home.join("workbuddy.db");
    if let Some(parent) = db.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute_batch(
        "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT);
         INSERT INTO sessions (id, title) VALUES ('c0de2130-aaaa-bbbb-cccc-303030303030', 'Legacy title');",
    )
    .unwrap();
    drop(conn);
    let summary = summary_of(&home, &db, session_id);
    assert_eq!(summary.title, "Legacy title");
    assert!(!summary.archived);
    assert_eq!(summary.cwd, CWD_GAMMA);
}

#[test]
fn unreadable_database_does_not_mark_sessions_archived() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);
    let mut perms = std::fs::metadata(&db).unwrap().permissions();
    let original = {
        use std::os::unix::fs::PermissionsExt;
        let mode = perms.mode();
        perms.set_mode(0o000);
        std::fs::set_permissions(&db, perms).unwrap();
        mode
    };

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let summary = summary_of(&home, &db, ARCHIVED);
        assert!(!summary.archived);
        assert_eq!(summary.title, "The archived-needle lives here.");
    }));

    use std::os::unix::fs::PermissionsExt;
    let mut restored = std::fs::metadata(&db).unwrap().permissions();
    restored.set_mode(original);
    std::fs::set_permissions(&db, restored).unwrap();
    assert!(result.is_ok());
}
