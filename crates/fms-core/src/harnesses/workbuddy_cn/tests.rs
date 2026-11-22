use super::{WorkBuddyCNAdapter, APP_DB_ENV, HOME_ENV};
use crate::harnesses::workbuddy::{
    WorkBuddyAdapter, APP_DB_ENV as INTL_APP_DB_ENV, HOME_ENV as INTL_HOME_ENV,
};
use crate::harnesses::HarnessAdapter;
use crate::registry::{harness_rows, lookup_harness, ready_names, PLANNED};
use crate::service::{resolve_session_with, search_sessions_with, SearchOptions};
use crate::util::home_dir;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

const MAIN: &str = "d0d0c001-aaaa-bbbb-cccc-111111111111";
const ARCHIVED: &str = "d0d0c003-aaaa-bbbb-cccc-333333333333";
const DELETED: &str = "d0d0c004-aaaa-bbbb-cccc-444444444444";
const CLOUD: &str = "d0d0c005-aaaa-bbbb-cccc-555555555555";
const ORPHAN: &str = "d0d0c006-aaaa-bbbb-cccc-666666666666";
const EMPTY: &str = "d0d0c007-aaaa-bbbb-cccc-777777777777";

const CWD_ALPHA: &str = "/Users/example/project-alpha";
const CWD_GAMMA: &str = "/Users/example/project-gamma";
const CWD_BETA: &str = "/Users/example/project-beta";

const PROMPT_FIRST: &str = "Please refactor the handoff digest so the CLI stays bounded.";
const PROMPT_CONTINUE: &str = "继续";
const PROMPT_LAST: &str = "Ship the compact summary fallback.";
const PROMPT_ORPHAN: &str = "Orphan transcript without a row.";
const COMPACT_BODY: &str = "Summary of the conversation so far:\nThe conversation is between an AI agent and a user.\nA previous turn asked to bound the handoff digest.";
const SUMMARY_FALLBACK: &str = "Denormalized initial prompt.";

const REMINDER: &str = "<system-reminder data-role=\"user-context\">\n<user_info>\nOS Version: darwin\n</user_info>\n</system-reminder>";

/// `summarize` keeps at most this many head records. A human prompt past the
/// window is how a trailing `summary` record becomes the first-prompt fallback.
const HEAD_RECORD_CAP: usize = 800;

struct EnvGuard {
    home: Option<String>,
    db: Option<String>,
    intl_home: Option<String>,
    intl_db: Option<String>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        restore(HOME_ENV, self.home.as_deref());
        restore(APP_DB_ENV, self.db.as_deref());
        restore(INTL_HOME_ENV, self.intl_home.as_deref());
        restore(INTL_APP_DB_ENV, self.intl_db.as_deref());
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
        intl_home: std::env::var(INTL_HOME_ENV).ok(),
        intl_db: std::env::var(INTL_APP_DB_ENV).ok(),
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

fn with_both_stores<T>(
    intl_home: &Path,
    intl_db: &Path,
    cn_home: &Path,
    cn_db: &Path,
    body: impl FnOnce() -> T,
) -> T {
    let _lock = env_lock();
    let previous = capture_env();
    set_env(INTL_HOME_ENV, &intl_home.to_string_lossy());
    set_env(INTL_APP_DB_ENV, &intl_db.to_string_lossy());
    set_env(HOME_ENV, &cn_home.to_string_lossy());
    set_env(APP_DB_ENV, &cn_db.to_string_lossy());
    let value = body();
    drop(previous);
    value
}

fn adapter() -> WorkBuddyCNAdapter {
    WorkBuddyCNAdapter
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

fn user_message(session_id: &str, cwd: &str, when: i64, text: &str, local: bool) -> Value {
    let mut record = json!({
        "type": "message",
        "sessionId": session_id,
        "timestamp": when,
        "cwd": cwd,
        "id": format!("msg-{when}"),
        "role": "user",
        "providerData": {"agent": "cli"},
        "content": [{"type": "input_text", "text": text}],
    });
    if local {
        record["__codebuddyLocal"] = json!({"sensitiveUserInputReviewed": true});
    }
    record
}

fn compaction_message(session_id: &str, cwd: &str, when: i64) -> Value {
    let text = format!(
        "<cb_summary>\n{COMPACT_BODY}\n\n<previous_user_message>\n<user_query>{PROMPT_FIRST}</user_query>\n</previous_user_message>\n<previous_user_message>\n<user_query>{PROMPT_CONTINUE}</user_query>\n</previous_user_message>\n</cb_summary>"
    );
    json!({
        "type": "message",
        "sessionId": session_id,
        "timestamp": when,
        "cwd": cwd,
        "id": "compact-1",
        "role": "user",
        "providerData": {
            "agent": "cli",
            "compactType": "pre-message-auto",
            "isCompacted": true,
            "isCompactInternal": true,
            "isSummary": false,
        },
        "content": [{"type": "input_text", "text": text}],
    })
}

fn summary_record(session_id: &str, cwd: &str, when: i64, text: &str) -> Value {
    json!({
        "type": "summary",
        "sessionId": session_id,
        "timestamp": when,
        "cwd": cwd,
        "providerData": {"source": "initial-user-message"},
        "summary": text,
    })
}

struct DbRow<'a> {
    id: &'a str,
    cwd: &'a str,
    title: &'a str,
    status: &'a str,
    model: &'a str,
    created: i64,
    updated: i64,
    deleted_at: Option<i64>,
}

fn write_domestic_db(path: &Path, rows: &[DbRow<'_>]) {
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
            is_playground INTEGER,
            source_mode TEXT
         );",
    )
    .unwrap();
    for row in rows {
        conn.execute(
            "INSERT INTO sessions (
                id, cwd, title, custom_title, status, model, created_at, updated_at,
                deleted_at, is_playground, source_mode
             ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6, ?7, ?8, 0, 'craft')",
            rusqlite::params![
                row.id,
                row.cwd,
                row.title,
                row.status,
                row.model,
                row.created,
                row.updated,
                row.deleted_at,
            ],
        )
        .unwrap();
    }
}

fn write_international_db(path: &Path, rows: &[(&str, &str, &str, Option<&str>)]) {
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
            status TEXT,
            visibility TEXT,
            created_at INTEGER,
            updated_at INTEGER
         );",
    )
    .unwrap();
    for (id, cwd, title, visibility) in rows {
        conn.execute(
            "INSERT INTO sessions (id, cwd, title, status, visibility, created_at, updated_at)
             VALUES (?1, ?2, ?3, 'completed', ?4, 1, 1)",
            rusqlite::params![id, cwd, title, visibility],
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
    let main_created = ms(2026, 10, 20, 9, 10);
    let main_updated = ms(2026, 10, 20, 10, 9);
    let archived_updated = ms(2026, 10, 21, 10, 5);
    let cloud_updated = ms(2026, 10, 23, 9, 30);
    let deleted_updated = ms(2026, 10, 24, 11, 10);
    let orphan_at = ms(2026, 10, 25, 8, 0);

    let main_path = transcript(home, "alpha", MAIN);
    write_jsonl(
        &main_path,
        &[
            user_message(
                MAIN,
                "/tmp/should-not-win",
                main_created,
                &format!("{REMINDER}\n<user_query>{PROMPT_FIRST}</user_query>"),
                true,
            ),
            user_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 0),
                &format!("{REMINDER}\n<user_query>{PROMPT_CONTINUE}</user_query>"),
                false,
            ),
            json!({
                "type": "message",
                "sessionId": MAIN,
                "timestamp": ms(2026, 10, 20, 10, 3),
                "role": "user",
                "providerData": {"agent": "cli", "isMeta": true},
                "content": [{"type": "input_text", "text": "<task-notification>\n<task-id>AB12CD</task-id>\n</task-notification>"}],
            }),
            user_message(MAIN, CWD_ALPHA, ms(2026, 10, 20, 10, 4), REMINDER, false),
            compaction_message(MAIN, CWD_ALPHA, ms(2026, 10, 20, 10, 5)),
            user_message(
                MAIN,
                CWD_ALPHA,
                ms(2026, 10, 20, 10, 6),
                &format!("{REMINDER}\n<user_query>{PROMPT_LAST}</user_query>"),
                true,
            ),
            summary_record(MAIN, CWD_ALPHA, ms(2026, 10, 20, 10, 8), PROMPT_FIRST),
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
            false,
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
            false,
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
            false,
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
            false,
        )],
    );

    let empty = transcript(home, "gamma", EMPTY);
    if let Some(parent) = empty.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&empty, "").unwrap();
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
        (&archived_path, archived_updated),
        (&deleted_path, deleted_updated),
        (&cloud_path, cloud_updated),
        (&orphan_path, orphan_at),
        (&empty, ms(2026, 10, 28, 12, 0)),
    ] {
        set_mtime(path, (stamp / 1000) as u64);
    }

    let db = home.join("workbuddy.db");
    write_domestic_db(
        &db,
        &[
            DbRow {
                id: MAIN,
                cwd: CWD_ALPHA,
                title: "Refactor handoff digest for the CLI",
                status: "completed",
                model: "wb-cn-synthetic-1",
                created: main_created,
                updated: main_updated,
                deleted_at: None,
            },
            DbRow {
                id: ARCHIVED,
                cwd: CWD_BETA,
                title: "Quota recovery notes",
                status: "archived",
                model: "wb-cn-synthetic-1",
                created: ms(2026, 10, 21, 9, 30),
                updated: archived_updated,
                deleted_at: None,
            },
            DbRow {
                id: DELETED,
                cwd: CWD_BETA,
                title: "Deleted scratch session",
                status: "completed",
                model: "wb-cn-synthetic-1",
                created: ms(2026, 10, 24, 10, 0),
                updated: deleted_updated,
                deleted_at: Some(ms(2026, 10, 24, 11, 30)),
            },
            DbRow {
                id: CLOUD,
                cwd: CWD_BETA,
                title: "Cloud transport session",
                status: "completed",
                model: "wb-cn-synthetic-1",
                created: ms(2026, 10, 23, 9, 0),
                updated: cloud_updated,
                deleted_at: Some(-1),
            },
            DbRow {
                id: EMPTY,
                cwd: CWD_GAMMA,
                title: "Empty placeholder",
                status: "completed",
                model: "wb-cn-synthetic-1",
                created: ms(2026, 10, 26, 12, 0),
                updated: ms(2026, 10, 26, 12, 0),
                deleted_at: None,
            },
        ],
    );
    db
}

fn search(home: &Path, db: &Path, include_archived: bool) -> Vec<crate::models::SessionSummary> {
    with_store(home, Some(db), || {
        search_sessions_with(
            &[Arc::new(adapter()) as Arc<dyn HarnessAdapter>],
            &SearchOptions {
                limit: 0,
                include_archived,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap()
        .results
    })
}

fn summary_of(home: &Path, db: &Path, session_id: &str) -> crate::models::SessionSummary {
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

#[test]
fn registry_lists_workbuddy_cn_ready_beside_workbuddy() {
    assert_eq!(adapter().name(), "workbuddy-cn");
    assert_eq!(
        adapter().aliases(),
        ["workbuddy-cn", "workbuddycn", "workbuddy_cn", "wb-cn"]
    );
    assert_eq!(adapter().variants(), "desktop");
    assert_eq!(adapter().store_hint(), "~/.workbuddy");
    assert_eq!(HOME_ENV, "FMS_WORKBUDDY_CN_HOME");
    assert_eq!(APP_DB_ENV, "FMS_WORKBUDDY_CN_APP_DB");

    for alias in ["workbuddy-cn", "workbuddycn", "workbuddy_cn", "wb-cn"] {
        assert_eq!(lookup_harness(alias).unwrap().name(), "workbuddy-cn");
    }
    assert_eq!(lookup_harness("workbuddy").unwrap().name(), "workbuddy");
    assert_eq!(lookup_harness("wb").unwrap().name(), "workbuddy");
    assert!(PLANNED.iter().all(|row| row.name != "workbuddy-cn"));

    let names = ready_names();
    let intl = names.iter().position(|name| *name == "workbuddy").unwrap();
    assert_eq!(names.get(intl + 1).copied(), Some("workbuddy-cn"));

    let rows = harness_rows();
    let ready: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "workbuddy-cn")
        .collect();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["status"], "ready");
    assert_eq!(ready[0]["variants"], "desktop");
    assert_eq!(ready[0]["store"], "~/.workbuddy");
    assert_eq!(
        ready[0]["aliases"],
        "workbuddy-cn, workbuddycn, workbuddy_cn, wb-cn"
    );
}

#[test]
fn home_defaults_to_dot_workbuddy_and_ignores_the_international_env() {
    let _lock = env_lock();
    let previous = capture_env();
    unset_env(HOME_ENV);
    unset_env(APP_DB_ENV);
    unset_env(INTL_HOME_ENV);
    assert_eq!(adapter().home(), home_dir().unwrap().join(".workbuddy"));
    assert_ne!(adapter().home(), home_dir().unwrap().join(".workbuddy-ai"));

    set_env(HOME_ENV, "");
    assert_eq!(adapter().home(), home_dir().unwrap().join(".workbuddy"));

    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("workbuddy-cn-home");
    let intl = tmp.path().join("workbuddy-ai-home");
    set_env(HOME_ENV, &home.to_string_lossy());
    set_env(INTL_HOME_ENV, &intl.to_string_lossy());
    assert_eq!(adapter().home(), home);
    assert_eq!(WorkBuddyAdapter.home(), intl);

    set_env(HOME_ENV, "~/fms-workbuddy-cn-unit");
    assert_eq!(
        adapter().home(),
        home_dir().unwrap().join("fms-workbuddy-cn-unit")
    );
    drop(previous);
}

#[test]
fn app_db_env_overrides_the_database_inside_the_home() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let session_id = "d0d0c010-aaaa-bbbb-cccc-101010101010";
    let path = transcript(&home, "alpha", session_id);
    write_jsonl(
        &path,
        &[user_message(
            session_id,
            CWD_ALPHA,
            ms(2026, 10, 20, 9, 0),
            "<user_query>Please keep the domestic database override.</user_query>",
            true,
        )],
    );
    let home_db = home.join("workbuddy.db");
    let override_db = tmp.path().join("override.db");
    let row = |title: &'static str, status: &'static str| DbRow {
        id: session_id,
        cwd: CWD_ALPHA,
        title,
        status,
        model: "wb-cn-synthetic-1",
        created: ms(2026, 10, 20, 9, 0),
        updated: ms(2026, 10, 20, 9, 5),
        deleted_at: None,
    };
    write_domestic_db(&home_db, &[row("Home database title", "archived")]);
    write_domestic_db(&override_db, &[row("Override database title", "completed")]);

    with_store(&home, Some(&override_db), || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.title, "Override database title");
        assert!(!summary.archived);
    });
    with_store(&home, None, || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.title, "Home database title");
        assert!(summary.archived);
    });
}

#[test]
fn stores_archive_databases_and_refs_stay_isolated() {
    let tmp = tempfile::TempDir::new().unwrap();
    let intl_home = tmp.path().join("intl");
    let cn_home = tmp.path().join("cn");
    let intl_id = "c0de2101-aaaa-bbbb-cccc-111111111111";
    let cn_id = MAIN;
    let intl_path = transcript(&intl_home, "alpha", intl_id);
    let cn_path = transcript(&cn_home, "alpha", cn_id);
    write_jsonl(
        &intl_path,
        &[user_message(
            intl_id,
            CWD_ALPHA,
            ms(2026, 10, 20, 9, 0),
            "<user_query>International handoff notes.</user_query>",
            false,
        )],
    );
    write_jsonl(
        &cn_path,
        &[user_message(
            cn_id,
            CWD_GAMMA,
            ms(2026, 10, 20, 9, 0),
            "<user_query>Domestic handoff notes.</user_query>",
            true,
        )],
    );
    let intl_db = intl_home.join("workbuddy.db");
    let cn_db = cn_home.join("workbuddy.db");
    write_international_db(
        &intl_db,
        &[
            (intl_id, CWD_ALPHA, "International title", None),
            (
                cn_id,
                CWD_GAMMA,
                "Should not label the domestic session",
                Some("Archived"),
            ),
        ],
    );
    write_domestic_db(
        &cn_db,
        &[
            DbRow {
                id: cn_id,
                cwd: CWD_GAMMA,
                title: "Domestic title",
                status: "completed",
                model: "wb-cn-synthetic-1",
                created: ms(2026, 10, 20, 9, 0),
                updated: ms(2026, 10, 20, 9, 5),
                deleted_at: None,
            },
            DbRow {
                id: intl_id,
                cwd: CWD_ALPHA,
                title: "Should not label the international session",
                status: "archived",
                model: "",
                created: ms(2026, 10, 20, 9, 0),
                updated: ms(2026, 10, 20, 9, 5),
                deleted_at: None,
            },
        ],
    );

    with_both_stores(&intl_home, &intl_db, &cn_home, &cn_db, || {
        assert_eq!(WorkBuddyAdapter.home(), intl_home);
        assert_eq!(adapter().home(), cn_home);
        assert_ne!(adapter().home(), WorkBuddyAdapter.home());

        assert_eq!(
            WorkBuddyAdapter.iter_session_paths().unwrap(),
            vec![intl_path.clone()]
        );
        assert_eq!(
            adapter().iter_session_paths().unwrap(),
            vec![cn_path.clone()]
        );
        assert!(WorkBuddyAdapter.owns(&intl_path));
        assert!(!WorkBuddyAdapter.owns(&cn_path));
        assert!(adapter().owns(&cn_path));
        assert!(!adapter().owns(&intl_path));

        let intl = WorkBuddyAdapter.summarize(&intl_path).unwrap();
        let cn_view = adapter().summarize(&intl_path).unwrap();
        assert_eq!(intl.harness, "workbuddy");
        assert_eq!(intl.short_ref(), "workbuddy:c0de2101");
        assert_eq!(intl.title, "International title");
        assert!(!intl.archived);
        assert_eq!(cn_view.harness, "workbuddy-cn");
        assert_eq!(cn_view.short_ref(), "workbuddy-cn:c0de2101");
        assert_eq!(cn_view.title, "Should not label the international session");
        assert!(cn_view.archived);

        let cn = adapter().summarize(&cn_path).unwrap();
        let intl_view = WorkBuddyAdapter.summarize(&cn_path).unwrap();
        assert_eq!(cn.harness, "workbuddy-cn");
        assert_eq!(cn.short_ref(), "workbuddy-cn:d0d0c001");
        assert_eq!(cn.title, "Domestic title");
        assert!(!cn.archived);
        assert_eq!(intl_view.harness, "workbuddy");
        assert!(intl_view.archived);
        assert_eq!(intl_view.title, "Should not label the domestic session");

        let adapters: Vec<Arc<dyn HarnessAdapter>> =
            vec![Arc::new(WorkBuddyAdapter), Arc::new(adapter())];
        let (found, summary) = resolve_session_with("workbuddy:c0de2101", &adapters).unwrap();
        assert_eq!(found.name(), "workbuddy");
        assert_eq!(summary.session_id, intl_id);
        let (found_cn, cn_summary) = resolve_session_with("wb-cn:d0d0c001", &adapters).unwrap();
        assert_eq!(found_cn.name(), "workbuddy-cn");
        assert_eq!(cn_summary.session_id, cn_id);
        let (found_wb, _) = resolve_session_with("wb:c0de2101", &adapters).unwrap();
        assert_eq!(found_wb.name(), "workbuddy");

        let crossed = match resolve_session_with("workbuddy:d0d0c001", &adapters) {
            Err(err) => err,
            Ok(_) => panic!("workbuddy ref must not open the domestic session"),
        };
        assert!(crossed.to_string().contains("no session matched"));
        let crossed_cn = match resolve_session_with("workbuddy-cn:c0de2101", &adapters) {
            Err(err) => err,
            Ok(_) => panic!("workbuddy-cn ref must not open the international session"),
        };
        assert!(crossed_cn.to_string().contains("no session matched"));

        let listed = search_sessions_with(
            &adapters,
            &SearchOptions {
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        let mut refs: Vec<_> = listed.results.iter().map(|item| item.short_ref()).collect();
        refs.sort();
        assert_eq!(
            refs,
            vec![
                "workbuddy-cn:d0d0c001".to_string(),
                "workbuddy:c0de2101".to_string(),
            ]
        );
        assert!(listed.results.iter().all(|item| !item.archived));
    });
}

#[test]
fn lists_orphan_and_skips_zero_byte_placeholder() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);
    let empty = transcript(&home, "gamma", EMPTY);

    let ids: Vec<_> = with_store(&home, Some(&db), || {
        adapter()
            .iter_session_paths()
            .unwrap()
            .into_iter()
            .map(|path| path.file_stem().unwrap().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        ids,
        vec![
            EMPTY.to_string(),
            ORPHAN.to_string(),
            DELETED.to_string(),
            CLOUD.to_string(),
            ARCHIVED.to_string(),
            MAIN.to_string(),
        ]
    );
    assert!(!ids
        .iter()
        .any(|id| id.contains("rollback") || id == "extra"));

    let active = search(&home, &db, false);
    assert_eq!(
        active
            .iter()
            .map(|summary| summary.session_id.as_str())
            .collect::<Vec<_>>(),
        vec![ORPHAN, CLOUD, MAIN]
    );
    assert!(active.iter().all(|summary| !summary.archived));

    let all = search(&home, &db, true);
    let marks: Vec<_> = all
        .iter()
        .map(|summary| (summary.session_id.as_str(), summary.archived))
        .collect();
    assert_eq!(
        marks,
        vec![
            (ORPHAN, false),
            (DELETED, true),
            (CLOUD, false),
            (ARCHIVED, true),
            (MAIN, false),
        ]
    );

    let orphan = summary_of(&home, &db, ORPHAN);
    assert_eq!(orphan.cwd, CWD_GAMMA);
    assert_eq!(orphan.title, PROMPT_ORPHAN);
    assert_eq!(orphan.model, "");
    assert!(!orphan.archived);

    let main = summary_of(&home, &db, MAIN);
    assert_eq!(main.title, "Refactor handoff digest for the CLI");
    assert_eq!(main.cwd, CWD_ALPHA);
    assert_eq!(main.model, "wb-cn-synthetic-1");
    assert_eq!(main.entrypoint, "desktop");
    assert_eq!(main.variants, "desktop");
    assert_eq!(main.branch, "");
    assert_eq!(main.version, "");
    assert!(!main.archived);
    assert_eq!(main.first_prompt, PROMPT_FIRST);
    assert_eq!(main.last_prompt, PROMPT_LAST);
    assert_eq!(iso(main.started).as_deref(), Some("2026-10-20T09:10:00Z"));
    assert_eq!(
        iso(Some(main.updated)).as_deref(),
        Some("2026-10-20T10:09:00Z")
    );
    assert!(summary_of(&home, &db, ARCHIVED).archived);
    assert!(summary_of(&home, &db, DELETED).archived);
    assert!(!summary_of(&home, &db, CLOUD).archived);

    with_store(&home, Some(&db), || {
        let err = adapter().summarize(&empty).unwrap_err();
        assert!(err.to_string().contains("cannot read workbuddy transcript"));
        let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(adapter())];
        let missing = match resolve_session_with("workbuddy-cn:d0d0c007", &adapters) {
            Err(err) => err,
            Ok(_) => panic!("a zero-byte placeholder is not a session"),
        };
        assert!(missing.to_string().contains("no session matched"));
    });
}

#[test]
fn compaction_block_is_not_a_prompt_and_summary_does_not_duplicate_it() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);

    let (prompts, detail) = with_store(&home, Some(&db), || {
        let path = transcript(&home, "alpha", MAIN);
        let summary = adapter().summarize(&path).unwrap();
        let prompts: Vec<_> = adapter()
            .iter_prompts(&summary)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect();
        let detail = adapter().load(&summary).unwrap();
        (prompts, detail)
    });

    assert_eq!(prompts, vec![PROMPT_FIRST, PROMPT_CONTINUE, PROMPT_LAST]);
    assert_eq!(detail.turn_count, 3);
    assert_eq!(
        detail
            .exchanges
            .iter()
            .map(|exchange| exchange.user_text.as_str())
            .collect::<Vec<_>>(),
        vec![PROMPT_FIRST, PROMPT_CONTINUE, PROMPT_LAST]
    );
    assert!(detail.compact_summary.contains(COMPACT_BODY));
    assert!(detail.compact_summary.contains("<previous_user_message>"));
    assert!(detail
        .compact_summary
        .contains(&format!("<user_query>{PROMPT_FIRST}</user_query>")));
    assert!(!detail.compact_summary.contains("<cb_summary>"));
    assert_eq!(detail.summary.first_prompt, PROMPT_FIRST);
    assert_eq!(detail.summary.last_prompt, PROMPT_LAST);
    for text in &prompts {
        assert!(!text.contains("<cb_summary>"));
        assert!(!text.contains("<previous_user_message>"));
        assert!(!text.contains("<system-reminder"));
        assert!(!text.contains("<task-notification>"));
        assert!(!text.contains("<user_query>"));
    }
}

#[test]
fn summary_record_fills_first_prompt_without_replacing_the_last() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let session_id = "d0d0c008-aaaa-bbbb-cccc-888888888888";
    let path = transcript(&home, "alpha", session_id);
    let mut records = Vec::with_capacity(HEAD_RECORD_CAP + 1);
    for index in 0..HEAD_RECORD_CAP - 1 {
        records.push(json!({
            "type": "session-meta",
            "sessionId": session_id,
            "timestamp": index,
            "id": format!("pad-{index}"),
        }));
    }
    records.push(summary_record(
        session_id,
        CWD_ALPHA,
        ms(2026, 10, 20, 9, 0),
        SUMMARY_FALLBACK,
    ));
    records.push(user_message(
        session_id,
        CWD_GAMMA,
        ms(2026, 10, 20, 10, 0),
        &format!("<user_query>{PROMPT_LAST}</user_query>"),
        true,
    ));
    write_jsonl(&path, &records);

    let only = transcript(&home, "gamma", "d0d0c009-aaaa-bbbb-cccc-999999999999");
    write_jsonl(
        &only,
        &[summary_record(
            "d0d0c009-aaaa-bbbb-cccc-999999999999",
            CWD_ALPHA,
            ms(2026, 10, 20, 9, 0),
            SUMMARY_FALLBACK,
        )],
    );

    with_store(&home, None, || {
        let summary = adapter().summarize(&path).unwrap();
        assert_eq!(summary.first_prompt, SUMMARY_FALLBACK);
        assert_eq!(summary.last_prompt, PROMPT_LAST);
        assert_eq!(summary.title, PROMPT_LAST);
        let prompts: Vec<_> = adapter()
            .iter_prompts(&summary)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect();
        assert_eq!(prompts, vec![PROMPT_LAST.to_string()]);
        let detail = adapter().load(&summary).unwrap();
        assert_eq!(detail.summary.first_prompt, SUMMARY_FALLBACK);
        assert_eq!(detail.summary.last_prompt, PROMPT_LAST);
        assert_eq!(detail.turn_count, 1);
        assert_eq!(detail.compact_summary, "");

        let alone = adapter().summarize(&only).unwrap();
        assert_eq!(alone.first_prompt, SUMMARY_FALLBACK);
        assert_eq!(alone.last_prompt, SUMMARY_FALLBACK);
        assert!(adapter().iter_prompts(&alone).unwrap().next().is_none());
        let alone_detail = adapter().load(&alone).unwrap();
        assert_eq!(alone_detail.turn_count, 0);
        assert_eq!(alone_detail.compact_summary, "");
    });
}

#[test]
fn reads_do_not_create_wal_shm_or_journal() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let db = build_home(&home);
    let before_db = std::fs::read(&db).unwrap();
    let main_path = transcript(&home, "alpha", MAIN);
    let before_transcript = std::fs::read(&main_path).unwrap();
    assert!(sidecars(&home).is_empty());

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
