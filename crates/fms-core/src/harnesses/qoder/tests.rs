use super::{QoderAdapter, APP_BUNDLE_DIRS, APP_DB_ENV, HOME_ENV};
use crate::harnesses::qoder_cn::{
    QoderCNAdapter, APP_DB_ENV as CN_APP_DB_ENV, HOME_ENV as CN_HOME_ENV,
};
use crate::harnesses::HarnessAdapter;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{resolve_session_with, search_sessions_with, SearchOptions};
use crate::util::home_dir;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

struct EnvGuard {
    home: Option<String>,
    db: Option<String>,
    cn_home: Option<String>,
    cn_db: Option<String>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        restore(HOME_ENV, self.home.as_deref());
        restore(APP_DB_ENV, self.db.as_deref());
        restore(CN_HOME_ENV, self.cn_home.as_deref());
        restore(CN_APP_DB_ENV, self.cn_db.as_deref());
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

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    crate::harnesses::qoder_family::edition_env_lock()
}

fn capture_env() -> EnvGuard {
    EnvGuard {
        home: std::env::var(HOME_ENV).ok(),
        db: std::env::var(APP_DB_ENV).ok(),
        cn_home: std::env::var(CN_HOME_ENV).ok(),
        cn_db: std::env::var(CN_APP_DB_ENV).ok(),
    }
}

fn with_store<T>(home: &Path, app_db: &Path, body: impl FnOnce() -> T) -> T {
    let _lock = env_lock();
    let previous = capture_env();
    set_env(HOME_ENV, &home.to_string_lossy());
    set_env(APP_DB_ENV, &app_db.to_string_lossy());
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
    set_env(HOME_ENV, &intl_home.to_string_lossy());
    set_env(APP_DB_ENV, &intl_db.to_string_lossy());
    set_env(CN_HOME_ENV, &cn_home.to_string_lossy());
    set_env(CN_APP_DB_ENV, &cn_db.to_string_lossy());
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

fn user_record(session_id: &str, text: &str) -> Value {
    json!({
        "type": "user",
        "sessionId": session_id,
        "timestamp": "2026-10-20T09:00:05.000Z",
        "cwd": "/Users/example/project-gamma",
        "gitBranch": "main",
        "entrypoint": "cli",
        "version": "0.4.11",
        "humanInput": {"text": text},
        "message": {"role": "user", "content": [{"type": "text", "text": text}]}
    })
}

fn session_path(home: &Path, session_id: &str) -> PathBuf {
    home.join("projects")
        .join("-Users-example-project-gamma")
        .join(format!("{session_id}.jsonl"))
}

fn adapter() -> QoderAdapter {
    QoderAdapter
}

#[test]
fn registry_lists_international_qoder_ready() {
    assert_eq!(adapter().name(), "qoder");
    assert_eq!(
        adapter().aliases(),
        ["qoder", "qoder-intl", "qoder-global", "qoder-international"]
    );
    assert_eq!(adapter().variants(), "desktop, cli");
    assert_eq!(adapter().store_hint(), "~/.qoder");
    assert_eq!(APP_BUNDLE_DIRS, ["com.qoder.app.stable", "Qoder"]);
    assert_eq!(HOME_ENV, "FMS_QODER_HOME");
    assert_eq!(APP_DB_ENV, "FMS_QODER_APP_DB");

    assert_eq!(lookup_harness("qoder").unwrap().name(), "qoder");
    assert_eq!(lookup_harness("qoder-intl").unwrap().name(), "qoder");
    assert_eq!(lookup_harness("qoder-global").unwrap().name(), "qoder");
    assert_eq!(
        lookup_harness("qoder-international").unwrap().name(),
        "qoder"
    );
    assert_eq!(lookup_harness("qcn").unwrap().name(), "qoder-cn");

    let rows = harness_rows();
    let ready: Vec<_> = rows.iter().filter(|row| row["name"] == "qoder").collect();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0]["status"], "ready");
    assert_eq!(ready[0]["variants"], "desktop, cli");
    assert_eq!(ready[0]["store"], "~/.qoder");
    assert_eq!(
        ready[0]["aliases"],
        "qoder, qoder-intl, qoder-global, qoder-international"
    );
}

#[test]
fn home_defaults_to_dot_qoder_and_respects_env() {
    let _lock = env_lock();
    let previous = capture_env();
    unset_env(HOME_ENV);
    assert_eq!(adapter().home(), home_dir().unwrap().join(".qoder"));

    set_env(HOME_ENV, "");
    assert_eq!(adapter().home(), home_dir().unwrap().join(".qoder"));

    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("qoder-home");
    set_env(HOME_ENV, &home.to_string_lossy());
    assert_eq!(adapter().home(), home);

    set_env(HOME_ENV, "~/fms-qoder-unit");
    assert_eq!(adapter().home(), home_dir().unwrap().join("fms-qoder-unit"));
    drop(previous);
}

#[test]
fn stores_and_refs_stay_isolated_from_qoder_cn() {
    let tmp = tempfile::TempDir::new().unwrap();
    let intl_home = tmp.path().join("intl");
    let cn_home = tmp.path().join("cn");
    let intl_id = "c3d4e5f6-3333-4c3d-9e4f-333333333333";
    let cn_id = "a1b2c3d4-1111-4a1b-8c1d-111111111111";
    let intl_path = session_path(&intl_home, intl_id);
    let cn_path = session_path(&cn_home, cn_id);
    write_jsonl(
        &intl_path,
        &[user_record(intl_id, "Add billing webhook retries")],
    );
    write_jsonl(
        &cn_path,
        &[user_record(cn_id, "Add OAuth token refresh to the CLI")],
    );
    let task_log = intl_home
        .join("projects")
        .join("-Users-example-project-gamma")
        .join("transcript")
        .join("task-11112222333344445555.session.execution.jsonl");
    write_jsonl(
        &task_log,
        &[json!({"type": "progress", "message": "subagent-only-marker"})],
    );

    let intl_db = tmp.path().join("intl-missing.sqlite");
    let cn_db = tmp.path().join("cn-main.sqlite");
    write_archive_db(&cn_db, &[(intl_id, 1, None)]);

    with_both_stores(&intl_home, &intl_db, &cn_home, &cn_db, || {
        assert_eq!(adapter().home(), intl_home);
        assert_eq!(QoderCNAdapter.home(), cn_home);
        assert_ne!(adapter().home(), QoderCNAdapter.home());

        let intl_paths = adapter().iter_session_paths().unwrap();
        assert_eq!(intl_paths.len(), 1);
        assert_eq!(intl_paths[0], intl_path);
        let cn_paths = QoderCNAdapter.iter_session_paths().unwrap();
        assert_eq!(cn_paths, vec![cn_path.clone()]);

        assert!(adapter().owns(&intl_path));
        assert!(!adapter().owns(&cn_path));
        assert!(QoderCNAdapter.owns(&cn_path));
        assert!(!QoderCNAdapter.owns(&intl_path));

        let intl = adapter().summarize(&intl_path).unwrap();
        let cn_view = QoderCNAdapter.summarize(&intl_path).unwrap();
        assert_eq!(intl.harness, "qoder");
        assert_eq!(intl.short_ref(), "qoder:c3d4e5f6");
        assert!(!intl.archived);
        assert_eq!(cn_view.harness, "qoder-cn");
        assert_eq!(cn_view.short_ref(), "qoder-cn:c3d4e5f6");
        assert!(
            cn_view.archived,
            "the CN archive database must not be ignored when the CN adapter reads a file"
        );

        let adapters: Vec<Arc<dyn HarnessAdapter>> =
            vec![Arc::new(QoderAdapter), Arc::new(QoderCNAdapter)];
        let (found, summary) = resolve_session_with("qoder:c3d4e5f6", &adapters).unwrap();
        assert_eq!(found.name(), "qoder");
        assert_eq!(summary.session_id, intl_id);
        let (found_cn, cn_summary) = resolve_session_with("qoder-cn:a1b2c3d4", &adapters).unwrap();
        assert_eq!(found_cn.name(), "qoder-cn");
        assert_eq!(cn_summary.session_id, cn_id);

        let crossed = match resolve_session_with("qoder:a1b2c3d4", &adapters) {
            Err(err) => err,
            Ok(_) => panic!("qoder ref must not open the CN session"),
        };
        assert!(crossed.to_string().contains("no session matched"));
        let crossed_cn = match resolve_session_with("qoder-cn:c3d4e5f6", &adapters) {
            Err(err) => err,
            Ok(_) => panic!("qoder-cn ref must not open the international session"),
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
                "qoder-cn:a1b2c3d4".to_string(),
                "qoder:c3d4e5f6".to_string()
            ]
        );
    });
}

#[test]
fn archive_database_hides_sessions_and_stays_read_only() {
    let tmp = tempfile::TempDir::new().unwrap();
    let archived_id = "c3d4e5f6-3333-4c3d-9e4f-333333333333";
    let deleted_id = "d4e5f6a7-4444-4d4e-8f5a-444444444444";
    let active_id = "e5f6a7b8-5555-4e5f-9a6b-555555555555";
    for (id, text) in [
        (archived_id, "Archived billing work"),
        (deleted_id, "Deleted invoice export"),
        (active_id, "Visible webhook work"),
    ] {
        write_jsonl(&session_path(tmp.path(), id), &[user_record(id, text)]);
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
        assert!(
            adapter()
                .summarize(&session_path(tmp.path(), archived_id))
                .unwrap()
                .archived
        );
        assert!(
            adapter()
                .summarize(&session_path(tmp.path(), deleted_id))
                .unwrap()
                .archived
        );
        assert!(
            !adapter()
                .summarize(&session_path(tmp.path(), active_id))
                .unwrap()
                .archived
        );

        let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(QoderAdapter)];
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
        assert_eq!(hidden.results[0].short_ref(), "qoder:e5f6a7b8");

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
fn cn_archive_database_does_not_hide_international_sessions() {
    let tmp = tempfile::TempDir::new().unwrap();
    let intl_home = tmp.path().join("intl");
    let cn_home = tmp.path().join("cn");
    let session_id = "c3d4e5f6-3333-4c3d-9e4f-333333333333";
    let path = session_path(&intl_home, session_id);
    write_jsonl(
        &path,
        &[user_record(session_id, "Still visible internationally")],
    );
    std::fs::create_dir_all(&cn_home).unwrap();

    let intl_db = tmp.path().join("intl-active.sqlite");
    write_archive_db(&intl_db, &[(session_id, 0, None)]);
    let cn_db = tmp.path().join("cn-archived.sqlite");
    write_archive_db(&cn_db, &[(session_id, 1, None)]);

    with_both_stores(&intl_home, &intl_db, &cn_home, &cn_db, || {
        let summary = adapter().summarize(&path).unwrap();
        assert!(!summary.archived);
        assert_eq!(summary.short_ref(), "qoder:c3d4e5f6");

        let adapters: Vec<Arc<dyn HarnessAdapter>> = vec![Arc::new(QoderAdapter)];
        let found = search_sessions_with(
            &adapters,
            &SearchOptions {
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(found.results.len(), 1);
        assert_eq!(found.results[0].session_id, session_id);
    });
}

#[test]
fn missing_corrupt_or_older_schema_database_leaves_every_session_active() {
    let tmp = tempfile::TempDir::new().unwrap();
    let session_id = "c3d4e5f6-3333-4c3d-9e4f-333333333333";
    let path = session_path(tmp.path(), session_id);
    write_jsonl(&path, &[user_record(session_id, "Still active")]);

    let missing = tmp.path().join("missing-main.sqlite");
    with_store(tmp.path(), &missing, || {
        assert!(!adapter().summarize(&path).unwrap().archived);
    });

    let corrupt = tmp.path().join("corrupt.sqlite");
    std::fs::write(&corrupt, b"this is not a sqlite database").unwrap();
    with_store(tmp.path(), &corrupt, || {
        assert!(!adapter().summarize(&path).unwrap().archived);
    });

    let legacy = tmp.path().join("legacy.sqlite");
    let conn = rusqlite::Connection::open(&legacy).unwrap();
    conn.execute("CREATE TABLE settings (key TEXT)", [])
        .unwrap();
    drop(conn);
    with_store(tmp.path(), &legacy, || {
        assert!(!adapter().summarize(&path).unwrap().archived);
    });
}
