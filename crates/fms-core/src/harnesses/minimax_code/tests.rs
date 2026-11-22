use super::store::{self, APP_DB_ENV, HOME_ENV};
use super::MiniMaxCodeAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::to_iso;
use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const RAW_FOLDER: &str = "mvs_c0de4001-1111-4a1b-8c1d-111111111111";
const FOLDER_B64: &str = "bXZzX2MwZGU0MDAxLTExMTEtNGExYi04YzFkLTExMTExMTExMTExMQ";
const DISPLAY_FOLDER: &str = "c0de4001-1111-4a1b-8c1d-111111111111";
const CWD_ALPHA: &str = "/Users/example/project-alpha";
const CWD_GAMMA: &str = "/Users/example/project-gamma";
const PROMPT_MAIN: &str = "Refactor handoff parser for the CLI";
const PROMPT_CONTINUE: &str = "继续";
const PROMPT_LAST: &str = "别再改了，先记下欠账。";
const PROMPT_REVIEW: &str = "Review the parser";
const DEEP: &str = "deep-only-needle";
const COMPACT: &str = "Handoff parser work summarized. compaction-only-needle";
const JSONL_ONLY: &str = "jsonl-only prompt should stay out of the database listing";
const PLAIN_PROMPT: &str = "Investigate migration drift";
const PLAIN_NEEDLE: &str = "plain-only-needle";
const MODEL_FLASH: &str = "minimax/MiniMax-M3.1-Flash";
const MODEL_M2: &str = "minimax/MiniMax-M2";

struct RestoreEnv {
    home: Option<String>,
    app_db: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        restore(HOME_ENV, self.home.as_deref());
        restore(APP_DB_ENV, self.app_db.as_deref());
    }
}

fn set_env(key: &str, value: &str) {
    // SAFETY: callers hold `ENV_LOCK`, so tests do not race on these variables.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn restore(key: &str, value: Option<&str>) {
    match value {
        Some(value) => set_env(key, value),
        None => unset_env(key),
    }
}

fn with_env<T>(
    home: &Path,
    app_db: Option<&Path>,
    body: impl FnOnce(&MiniMaxCodeAdapter) -> T,
) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let prev_home = std::env::var(HOME_ENV).ok();
    let prev_app = std::env::var(APP_DB_ENV).ok();
    set_env(HOME_ENV, &home.to_string_lossy());
    match app_db {
        Some(path) => set_env(APP_DB_ENV, &path.to_string_lossy()),
        None => unset_env(APP_DB_ENV),
    }
    let _restore = RestoreEnv {
        home: prev_home,
        app_db: prev_app,
    };
    body(&MiniMaxCodeAdapter)
}

fn stamp(year: i32, month: u32, day: u32, hour: u32, minute: u32, sec: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, sec)
        .unwrap()
}

fn ms(year: i32, month: u32, day: u32, hour: u32, minute: u32, sec: u32) -> i64 {
    stamp(year, month, day, hour, minute, sec).timestamp_millis()
}

fn iso(year: i32, month: u32, day: u32, hour: u32, minute: u32, sec: u32) -> String {
    to_iso(Some(stamp(year, month, day, hour, minute, sec))).unwrap()
}

fn db_file(home: &Path) -> PathBuf {
    home.join("sqlite").join("runtime-state.sqlite")
}

fn transcript(home: &Path, relative: &str) -> PathBuf {
    home.join("sessions").join(relative).join("messages.jsonl")
}

struct Spec {
    raw_id: String,
    relative: String,
    title: String,
    cwd: String,
    project_cwd: String,
    created: Option<i64>,
    updated: Option<i64>,
    archived: i64,
    visibility: String,
    status: String,
    kind: String,
    parent: Option<String>,
    error: Option<String>,
    error_code: Option<i64>,
    extra: String,
    record: String,
    manifest: bool,
    jsonl: Vec<u8>,
}

fn spec(raw_id: &str, relative: &str) -> Spec {
    Spec {
        raw_id: raw_id.to_string(),
        relative: relative.to_string(),
        title: String::new(),
        cwd: String::new(),
        project_cwd: String::new(),
        created: None,
        updated: None,
        archived: 0,
        visibility: "visible".to_string(),
        status: "started".to_string(),
        kind: "conversation".to_string(),
        parent: None,
        error: None,
        error_code: None,
        extra: "{}".to_string(),
        record: "{}".to_string(),
        manifest: true,
        jsonl: Vec::new(),
    }
}

fn open_writer(home: &Path) -> Connection {
    let path = db_file(home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(&path).unwrap();
    conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
    conn.execute_batch(
        "CREATE TABLE local_runtime_sessions (
            session_id TEXT PRIMARY KEY,
            record_json TEXT,
            workspace_dir TEXT,
            project_workspace_dir TEXT,
            title TEXT,
            created_at_ms INTEGER,
            updated_at_ms INTEGER,
            archived INTEGER,
            visibility TEXT,
            status TEXT,
            session_kind TEXT,
            parent_session_id TEXT,
            error_message TEXT,
            error_code INTEGER,
            extra_data_json TEXT,
            history_relative_dir TEXT
        );
        CREATE TABLE local_runtime_message_rows (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            session_id TEXT NOT NULL,
            role TEXT,
            created_at_ms INTEGER,
            data_json TEXT NOT NULL,
            source TEXT
        );",
    )
    .unwrap();
    conn
}

fn add_session(conn: &Connection, home: &Path, spec: &Spec) -> PathBuf {
    conn.execute(
        "INSERT INTO local_runtime_sessions (
            session_id, record_json, workspace_dir, project_workspace_dir, title,
            created_at_ms, updated_at_ms, archived, visibility, status, session_kind,
            parent_session_id, error_message, error_code, extra_data_json, history_relative_dir
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
        params![
            spec.raw_id,
            spec.record,
            spec.cwd,
            spec.project_cwd,
            spec.title,
            spec.created,
            spec.updated,
            spec.archived,
            spec.visibility,
            spec.status,
            spec.kind,
            spec.parent,
            spec.error,
            spec.error_code,
            spec.extra,
            spec.relative,
        ],
    )
    .unwrap();
    let path = transcript(home, &spec.relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &spec.jsonl).unwrap();
    if spec.manifest {
        let manifest = json!({
            "sessionId": spec.raw_id,
            "createdAtMs": spec.created,
            "updatedAtMs": spec.updated,
        });
        std::fs::write(
            path.parent().unwrap().join("manifest.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
    }
    path
}

fn add_message(
    conn: &Connection,
    raw_id: &str,
    role: Option<&str>,
    when: Option<i64>,
    data: &Value,
    source: Option<&str>,
) {
    conn.execute(
        "INSERT INTO local_runtime_message_rows (session_id, role, created_at_ms, data_json, source)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![raw_id, role, when, serde_json::to_string(data).unwrap(), source],
    )
    .unwrap();
}

fn user_message(text: &str) -> Value {
    json!({"role": "user", "msg_type": 1, "msg_content": text})
}

fn tool_call(name: &str, args: Value) -> Value {
    json!({
        "tool_name": name,
        "tool_call_args": serde_json::to_string(&args).unwrap(),
    })
}

fn assistant_message(text: &str, msg_type: i64, tools: Vec<Value>) -> Value {
    json!({
        "role": "assistant",
        "msg_type": msg_type,
        "msg_content": text,
        "tool_calls": tools,
    })
}

fn todo_message(todos: Value) -> Value {
    json!({
        "msg_type": 3,
        "msg_content": serde_json::to_string(&json!({
            "eventType": "todo_updated",
            "todos": todos,
        })).unwrap(),
    })
}

fn jsonl_bytes(records: &[Value]) -> Vec<u8> {
    let mut out = Vec::new();
    for record in records {
        serde_json::to_writer(&mut out, &json!({"message": record})).unwrap();
        out.push(b'\n');
    }
    out
}

fn extra(model: &str) -> String {
    serde_json::to_string(&json!({"effectiveModel": model})).unwrap()
}

fn build_store(home: &Path) -> HashMap<String, PathBuf> {
    let conn = open_writer(home);
    let mut paths = HashMap::new();
    let created = ms(2026, 10, 27, 14, 0, 0);
    let mut main = spec("mvs_main", "2026/10/27/main");
    main.title = "Stored title stays".to_string();
    main.cwd = CWD_ALPHA.to_string();
    main.created = Some(created);
    main.updated = Some(ms(2026, 10, 27, 14, 15, 0));
    main.extra = extra(MODEL_FLASH);
    main.record = serde_json::to_string(&json!({
        "visibility": "hidden",
        "archived": true,
        "status": "archived",
        "workspaceDir": "/should-not-win",
        "createdAtMs": created,
    }))
    .unwrap();
    let reminder = "<system-reminder>\nsecret\n</system-reminder>\n\n";
    let wrapped = format!("{reminder}{JSONL_ONLY}");
    main.jsonl = jsonl_bytes(&[
        json!({
            "role": "compactionSummary",
            "summary": COMPACT,
            "timestamp": ms(2026, 10, 27, 15, 20, 0),
        }),
        json!({
            "role": "user",
            "content": [{"type": "text", "text": wrapped}],
            "canonicalTextRange": {
                "startOffset": reminder.chars().count() as i64,
                "endOffset": wrapped.chars().count() as i64,
            },
            "timestamp": ms(2026, 10, 27, 15, 30, 0),
        }),
    ]);
    paths.insert("main".to_string(), add_session(&conn, home, &main));
    add_message(
        &conn,
        "mvs_main",
        Some("user"),
        Some(created),
        &user_message(PROMPT_MAIN),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("assistant"),
        Some(ms(2026, 10, 27, 14, 1, 0)),
        &assistant_message(
            "I'll start.",
            2,
            vec![tool_call("read", json!({"path": "src/handoff.ts"}))],
        ),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        None,
        Some(ms(2026, 10, 27, 14, 2, 0)),
        &todo_message(json!([{"content": "Old task", "status": "pending"}])),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("user"),
        Some(ms(2026, 10, 27, 14, 3, 0)),
        &user_message(PROMPT_CONTINUE),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("assistant"),
        Some(ms(2026, 10, 27, 14, 4, 0)),
        &assistant_message(
            "Editing the parser.",
            2,
            vec![tool_call("edit", json!({"file_path": "src/handoff.ts"}))],
        ),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("user"),
        Some(ms(2026, 10, 27, 14, 5, 0)),
        &user_message("cron delivery should not be a prompt"),
        Some("cron"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("assistant"),
        Some(ms(2026, 10, 27, 14, 6, 0)),
        &assistant_message(
            "Adding docs.",
            2,
            vec![
                tool_call(
                    "edit",
                    json!({"file_path": format!("{CWD_ALPHA}/src/handoff.ts")}),
                ),
                tool_call("write", json!({"path": "docs/handoff.md"})),
            ],
        ),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("user"),
        Some(ms(2026, 10, 27, 14, 7, 0)),
        &user_message("questionnaire answer"),
        Some("questionnaire"),
    );
    add_message(
        &conn,
        "mvs_main",
        None,
        Some(ms(2026, 10, 27, 14, 10, 0)),
        &todo_message(json!([{"content": "Refactor", "status": "done"}])),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("assistant"),
        Some(ms(2026, 10, 27, 14, 11, 0)),
        &json!({"role": "assistant", "kind": "message_snapshot"}),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("user"),
        Some(ms(2026, 10, 27, 16, 0, 0)),
        &user_message(PROMPT_LAST),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_main",
        Some("assistant"),
        Some(ms(2026, 10, 27, 16, 0, 30)),
        &assistant_message(DEEP, 1, Vec::new()),
        Some("api"),
    );

    let mut plain = spec("mvs_plain", "2026/10/27/plain");
    plain.title = "Investigate migration drift".to_string();
    plain.cwd = CWD_GAMMA.to_string();
    plain.created = Some(ms(2026, 10, 27, 15, 0, 0));
    plain.updated = Some(ms(2026, 10, 27, 15, 0, 0));
    plain.extra = extra(MODEL_M2);
    plain.error = Some("exceed quota limit".to_string());
    plain.error_code = Some(429);
    paths.insert("plain".to_string(), add_session(&conn, home, &plain));
    add_message(
        &conn,
        "mvs_plain",
        Some("user"),
        Some(ms(2026, 10, 27, 15, 0, 0)),
        &user_message(PLAIN_PROMPT),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_plain",
        Some("assistant"),
        Some(ms(2026, 10, 27, 15, 30, 0)),
        &assistant_message(PLAIN_NEEDLE, 2, Vec::new()),
        Some("api"),
    );

    paths.insert(
        "arch".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_arch",
            "2026/10/21/arch",
            "Quota recovery",
            ms(2026, 10, 21, 10, 5, 0),
            |spec| {
                spec.archived = 1;
            },
        ),
    );
    paths.insert(
        "hide".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_hide",
            "2026/10/24/hide",
            "Hidden scratch",
            ms(2026, 10, 24, 10, 0, 0),
            |spec| {
                spec.visibility = "hidden".to_string();
            },
        ),
    );
    paths.insert(
        "del".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_del",
            "2026/10/21/del",
            "Deleted status",
            ms(2026, 10, 21, 9, 0, 0),
            |spec| {
                spec.status = "deleted".to_string();
            },
        ),
    );
    paths.insert(
        "child".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_child",
            "2026/10/26/child",
            "Subagent child",
            ms(2026, 10, 26, 11, 5, 0),
            |spec| {
                spec.kind = "task".to_string();
                spec.parent = Some("mvs_main".to_string());
            },
        ),
    );
    paths.insert(
        "peek".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_peek",
            "2026/10/23/peek",
            "Peek session",
            ms(2026, 10, 23, 12, 0, 0),
            |spec| {
                spec.kind = "peek".to_string();
            },
        ),
    );
    paths.insert(
        "cron".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_cron",
            "2026/10/22/cron",
            "Cron session",
            ms(2026, 10, 22, 13, 0, 0),
            |spec| {
                spec.kind = "cron".to_string();
            },
        ),
    );
    paths.insert(
        "task".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_task",
            "2026/10/25/task",
            "Top level task",
            ms(2026, 10, 25, 12, 0, 0),
            |spec| {
                spec.kind = "task".to_string();
            },
        ),
    );
    paths.insert(
        "empty".to_string(),
        simple_session(
            &conn,
            home,
            "mvs_empty",
            "2026/10/22/empty",
            "Empty synthetic session",
            ms(2026, 10, 22, 8, 0, 0),
            |spec| {
                spec.extra = extra(MODEL_FLASH);
                spec.cwd = "/Users/example/project-empty".to_string();
            },
        ),
    );

    let mut review = spec("mvs_review", "2026/10/26/review");
    review.title = "Code review notes".to_string();
    review.project_cwd = CWD_GAMMA.to_string();
    review.created = Some(ms(2026, 10, 26, 11, 0, 0));
    review.updated = Some(ms(2026, 10, 26, 11, 0, 0));
    paths.insert("review".to_string(), add_session(&conn, home, &review));
    add_message(
        &conn,
        "mvs_review",
        Some("user"),
        Some(ms(2026, 10, 26, 11, 0, 0)),
        &user_message(PROMPT_REVIEW),
        Some("code_review"),
    );
    add_message(
        &conn,
        "mvs_review",
        Some("user"),
        Some(ms(2026, 10, 26, 11, 1, 0)),
        &user_message("cron delivery"),
        Some("cron"),
    );
    add_message(
        &conn,
        "mvs_review",
        Some("user"),
        Some(ms(2026, 10, 26, 11, 2, 0)),
        &json!({"role": "user", "msg_type": 1.0, "msg_content": "Float type counts"}),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_review",
        Some("user"),
        Some(ms(2026, 10, 26, 11, 3, 0)),
        &json!({"role": "user", "msg_type": 2, "msg_content": "typed out"}),
        Some("api"),
    );

    let mut generic = spec("mvs_generic", "2026/10/20/generic");
    generic.title = "ok".to_string();
    generic.created = Some(ms(2026, 10, 20, 10, 0, 0));
    generic.updated = Some(ms(2026, 10, 20, 10, 0, 0));
    paths.insert("generic".to_string(), add_session(&conn, home, &generic));
    add_message(
        &conn,
        "mvs_generic",
        Some("user"),
        Some(ms(2026, 10, 20, 10, 0, 0)),
        &user_message(PROMPT_CONTINUE),
        Some("api"),
    );
    add_message(
        &conn,
        "mvs_generic",
        Some("user"),
        Some(ms(2026, 10, 20, 10, 5, 0)),
        &user_message("Refactor the parser"),
        Some("api"),
    );

    let mut only_ok = spec("mvs_onlyok", "2026/10/20/onlyok");
    only_ok.title = "ok".to_string();
    only_ok.created = Some(ms(2026, 10, 20, 9, 0, 0));
    only_ok.updated = Some(ms(2026, 10, 20, 9, 0, 0));
    paths.insert("onlyok".to_string(), add_session(&conn, home, &only_ok));
    add_message(
        &conn,
        "mvs_onlyok",
        Some("user"),
        Some(ms(2026, 10, 20, 9, 0, 0)),
        &user_message(PROMPT_CONTINUE),
        Some("api"),
    );

    let record_created = ms(2026, 10, 19, 8, 0, 0);
    let mut record = spec("mvs_record", "2026/10/19/record");
    record.title = "From record".to_string();
    record.updated = Some(ms(2026, 10, 19, 9, 0, 0));
    record.record = serde_json::to_string(&json!({
        "workspaceDir": "/from/record",
        "createdAtMs": record_created,
    }))
    .unwrap();
    paths.insert("record".to_string(), add_session(&conn, home, &record));

    let mut folder = spec(
        RAW_FOLDER,
        &format!("2026/10/18/14-00-00-000-session_{FOLDER_B64}"),
    );
    folder.title = "Folder id".to_string();
    folder.manifest = false;
    folder.created = Some(ms(2026, 10, 18, 8, 0, 0));
    folder.updated = Some(ms(2026, 10, 18, 8, 0, 0));
    folder.jsonl = jsonl_bytes(&[json!({
        "role": "user",
        "content": [{"type": "text", "text": "decoded from the folder"}],
        "timestamp": ms(2026, 10, 18, 8, 0, 0),
    })]);
    paths.insert("folder".to_string(), add_session(&conn, home, &folder));

    let mut cron_only = spec("mvs_crononly", "2026/10/27/crononly");
    cron_only.title = "Cron only title".to_string();
    cron_only.created = Some(ms(2026, 10, 27, 11, 0, 0));
    cron_only.updated = Some(ms(2026, 10, 27, 11, 0, 0));
    cron_only.jsonl = jsonl_bytes(&[json!({
        "role": "user",
        "content": [{"type": "text", "text": "jsonl fallback should not run"}],
        "timestamp": ms(2026, 10, 27, 12, 0, 0),
    })]);
    paths.insert("crononly".to_string(), add_session(&conn, home, &cron_only));
    add_message(
        &conn,
        "mvs_crononly",
        Some("user"),
        Some(ms(2026, 10, 27, 12, 0, 0)),
        &user_message("cron delivery"),
        Some("cron"),
    );

    let outside = home.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("messages.jsonl"), b"{}\n").unwrap();
    conn.execute(
        "INSERT INTO local_runtime_sessions (session_id, title, updated_at_ms, history_relative_dir)
         VALUES (?1, ?2, ?3, ?4)",
        params!["mvs_escape", "Escaped", ms(2026, 10, 17, 8, 0, 0), "../outside"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO local_runtime_sessions (session_id, title, updated_at_ms, history_relative_dir)
         VALUES (?1, ?2, ?3, ?4)",
        params!["mvs_abs", "Absolute", ms(2026, 10, 17, 7, 0, 0), "/tmp/minimax-not-ours"],
    )
    .unwrap();

    let orphan = transcript(home, "2026/10/20/orphan");
    std::fs::create_dir_all(orphan.parent().unwrap()).unwrap();
    std::fs::write(&orphan, b"{}\n").unwrap();
    std::fs::write(
        orphan.parent().unwrap().join("manifest.json"),
        serde_json::to_vec(&json!({"sessionId": "mvs_orphan"})).unwrap(),
    )
    .unwrap();
    paths.insert("orphan".to_string(), orphan);
    drop(conn);
    clear_sidecars(&db_file(home));
    paths
}

fn simple_session(
    conn: &Connection,
    home: &Path,
    raw_id: &str,
    relative: &str,
    title: &str,
    when: i64,
    edit: impl FnOnce(&mut Spec),
) -> PathBuf {
    let mut spec = spec(raw_id, relative);
    spec.title = title.to_string();
    spec.created = Some(when);
    spec.updated = Some(when);
    edit(&mut spec);
    add_session(conn, home, &spec)
}

fn clear_sidecars(db: &Path) {
    for suffix in ["-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(sidecar(db, suffix));
    }
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

fn listed_ids(adapter: &MiniMaxCodeAdapter) -> Vec<String> {
    adapter
        .iter_session_paths()
        .unwrap()
        .into_iter()
        .map(|path| adapter.session_id_for(&path))
        .collect()
}

fn summary_for(adapter: &MiniMaxCodeAdapter, path: &Path) -> SessionSummary {
    adapter.summarize(path).unwrap()
}

fn prompt_texts(adapter: &MiniMaxCodeAdapter, summary: &SessionSummary) -> Vec<String> {
    adapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

fn set_mtime(path: &Path, secs: u64) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn registry_lists_minimax_code_ready_and_leaves_the_other_harnesses_planned() {
    assert!(PLANNED.iter().all(|row| row.name != "minimax-code"));
    assert!(PLANNED.iter().all(|row| row.name != "antigravity"));
    assert!(PLANNED.iter().all(|row| row.name != "antigravity-cli"));
    assert!(PLANNED.iter().any(|row| row.name == "cline-vscode"));
    let row = harness_rows()
        .into_iter()
        .find(|row| row["name"] == "minimax-code")
        .unwrap();
    assert_eq!(row["status"], "ready");
    assert_eq!(row["variants"], "cli");
    assert_eq!(row["store"], "~/.minimax/v2");
    assert_eq!(row["aliases"], "minimax-code, minimax, mcode");
    assert_eq!(lookup_harness("mcode").unwrap().name(), "minimax-code");
    assert_eq!(lookup_harness("minimax").unwrap().name(), "minimax-code");
}

#[test]
fn folder_suffix_decodes_the_raw_session_id_and_rejects_unsafe_paths() {
    assert_eq!(
        store::decode_folder_id(&format!("14-00-00-000-session_{FOLDER_B64}")).as_deref(),
        Some(RAW_FOLDER)
    );
    assert_eq!(store::display_id(RAW_FOLDER), DISPLAY_FOLDER);
    assert_eq!(store::display_id("plain"), "plain");
    assert!(store::decode_folder_id("no-marker").is_none());
    assert!(store::decode_folder_id("14-00-00-000-session_!!!").is_none());

    let root = Path::new("/tmp/minimax-sessions");
    assert!(store::transcript_path(root, "../outside").is_none());
    assert!(store::transcript_path(root, "/tmp/minimax-not-ours").is_none());
    assert!(store::transcript_path(root, "").is_none());
    assert!(store::transcript_path(root, "   ").is_none());
    assert_eq!(
        store::transcript_path(root, "2026/./10/27/folder").unwrap(),
        root.join("2026/10/27/folder/messages.jsonl")
    );
}

#[test]
fn database_lists_top_level_sessions_and_keeps_archive_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let paths = build_store(dir.path());
    with_env(dir.path(), None, |adapter| {
        assert_eq!(adapter.home(), dir.path());
        assert_eq!(adapter.session_roots(), vec![dir.path().join("sessions")]);
        assert_eq!(adapter.variants(), "cli");
        assert_eq!(adapter.aliases(), &["minimax-code", "minimax", "mcode"][..]);

        let ids = listed_ids(adapter);
        for present in [
            "main",
            "plain",
            "empty",
            "task",
            "arch",
            "del",
            "review",
            "generic",
            "onlyok",
            "record",
            DISPLAY_FOLDER,
        ] {
            assert!(ids.iter().any(|id| id == present), "missing {present}");
        }
        for absent in ["hide", "child", "peek", "cron", "orphan", "escape", "abs"] {
            assert!(ids.iter().all(|id| id != absent), "listed {absent}");
        }
        assert!(adapter
            .iter_session_paths()
            .unwrap()
            .iter()
            .all(|path| !path.to_string_lossy().contains("outside")));

        let main = summary_for(adapter, &paths["main"]);
        assert_eq!(main.session_id, "main");
        assert_eq!(main.title, "Stored title stays");
        assert_eq!(main.cwd, CWD_ALPHA);
        assert_eq!(main.model, MODEL_FLASH);
        assert!(!main.archived);
        assert_eq!(main.entrypoint, "cli");
        assert_eq!(main.variants, "cli");
        assert!(main.branch.is_empty());
        assert!(main.version.is_empty());
        assert!(main.ref_id.is_empty());
        assert_eq!(
            to_iso(main.started).as_deref(),
            Some(iso(2026, 10, 27, 14, 0, 0).as_str())
        );
        assert_eq!(
            to_iso(Some(main.updated)).as_deref(),
            Some(iso(2026, 10, 27, 16, 0, 30).as_str())
        );
        assert_eq!(main.first_prompt, PROMPT_MAIN);
        assert_eq!(main.last_prompt, PROMPT_LAST);
        assert_eq!(
            main.size_bytes,
            std::fs::metadata(&paths["main"]).unwrap().len()
        );
        assert!(adapter.resume_argv(&main).is_none());

        assert!(summary_for(adapter, &paths["arch"]).archived);
        assert!(summary_for(adapter, &paths["del"]).archived);
        assert!(summary_for(adapter, &paths["hide"]).archived);
        assert!(!summary_for(adapter, &paths["empty"]).archived);
        assert_eq!(
            summary_for(adapter, &paths["empty"]).title,
            "Empty synthetic session"
        );
        assert_eq!(summary_for(adapter, &paths["empty"]).model, MODEL_FLASH);
        assert_eq!(summary_for(adapter, &paths["empty"]).size_bytes, 0);
        assert_eq!(
            summary_for(adapter, &paths["empty"]).cwd,
            "/Users/example/project-empty"
        );
        assert_eq!(summary_for(adapter, &paths["review"]).cwd, CWD_GAMMA);
        assert_eq!(summary_for(adapter, &paths["record"]).cwd, "/from/record");
        assert_eq!(
            to_iso(summary_for(adapter, &paths["record"]).started).as_deref(),
            Some(iso(2026, 10, 19, 8, 0, 0).as_str())
        );
        assert_eq!(
            summary_for(adapter, &paths["generic"]).title,
            "Refactor the parser"
        );
        assert_eq!(summary_for(adapter, &paths["onlyok"]).title, "ok");
        assert_eq!(adapter.session_id_for(&paths["folder"]), DISPLAY_FOLDER);

        assert!(adapter.owns(&paths["main"]));
        assert!(!adapter.owns(&paths["main"].parent().unwrap().join("manifest.json")));
        assert!(!adapter.owns(&dir.path().join("outside/messages.jsonl")));

        let found = adapter.find("MVS_c0de4001").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, DISPLAY_FOLDER);
        let found_main = adapter.find("mvs_main").unwrap();
        assert_eq!(found_main.len(), 1);
        assert_eq!(found_main[0].session_id, "main");
        assert!(adapter.find("no-such-session").unwrap().is_empty());

        let active = search_sessions_with(
            &[Arc::new(MiniMaxCodeAdapter)],
            &SearchOptions {
                harness: Some(vec!["minimax-code".to_string()]),
                limit: 0,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        let active_ids: Vec<_> = active
            .results
            .iter()
            .map(|item| item.session_id.as_str())
            .collect();
        assert_eq!(active_ids[0], "main");
        assert!(!active_ids.contains(&"arch"));
        assert!(!active_ids.contains(&"del"));
        assert!(!active_ids.contains(&"hide"));
        let with_archived = search_sessions_with(
            &[Arc::new(MiniMaxCodeAdapter)],
            &SearchOptions {
                harness: Some(vec!["mcode".to_string()]),
                limit: 0,
                include_archived: true,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        let archived_ids: Vec<_> = with_archived
            .results
            .iter()
            .map(|item| item.session_id.as_str())
            .collect();
        assert!(archived_ids.contains(&"arch"));
        assert!(archived_ids.contains(&"del"));
        assert!(!archived_ids.contains(&"hide"));
    });
}

#[test]
fn database_digest_merges_tools_todos_api_error_and_transcript_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let paths = build_store(dir.path());
    with_env(dir.path(), None, |adapter| {
        let main = summary_for(adapter, &paths["main"]);
        let prompts = prompt_texts(adapter, &main);
        assert_eq!(prompts, vec![PROMPT_MAIN, PROMPT_CONTINUE, PROMPT_LAST]);
        let detail = adapter.load(&main).unwrap();
        assert_eq!(detail.compact_summary, COMPACT);
        assert_eq!(detail.turn_count, 3);
        assert_eq!(detail.todos.len(), 1);
        assert_eq!(detail.todos[0].subject, "Refactor");
        assert_eq!(detail.todos[0].status, "completed");
        assert!(detail.todos[0].id.is_none());
        assert_eq!(
            detail
                .exchanges
                .iter()
                .map(|item| item.user_text.as_str())
                .collect::<Vec<_>>(),
            vec![PROMPT_MAIN, PROMPT_CONTINUE, PROMPT_LAST]
        );
        assert_eq!(detail.exchanges[0].assistant_texts, vec!["I'll start."]);
        assert_eq!(
            detail.exchanges[1].assistant_texts,
            vec!["Editing the parser.", "Adding docs."]
        );
        assert_eq!(detail.exchanges[2].assistant_texts, vec![DEEP]);
        assert_eq!(
            detail
                .recent_tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec!["read", "edit", "edit", "write"]
        );
        assert_eq!(detail.recent_tools[0].detail, "src/handoff.ts");
        assert_eq!(detail.tool_counts.get("read"), Some(&1));
        assert_eq!(detail.tool_counts.get("edit"), Some(&2));
        assert_eq!(detail.tool_counts.get("write"), Some(&1));
        assert_eq!(detail.edited_files.len(), 2);
        assert_eq!(
            detail.edited_files[0].path,
            format!("{CWD_ALPHA}/src/handoff.ts")
        );
        assert_eq!(detail.edited_files[0].count, 2);
        assert_eq!(
            detail.edited_files[1].path,
            format!("{CWD_ALPHA}/docs/handoff.md")
        );
        assert_eq!(detail.edited_files[1].count, 1);
        assert!(adapter.contains(&main, &[DEEP.to_string()]).unwrap());
        assert!(adapter.contains(&main, &[COMPACT.to_string()]).unwrap());
        assert!(adapter.contains(&main, &[]).unwrap());
        assert!(!adapter
            .contains(&main, &[PLAIN_NEEDLE.to_string()])
            .unwrap());

        let plain = summary_for(adapter, &paths["plain"]);
        let plain_detail = adapter.load(&plain).unwrap();
        assert_eq!(plain_detail.turn_count, 1);
        assert_eq!(
            plain_detail.exchanges[0].assistant_texts,
            vec!["plain-only-needle", "[API error] exceed quota limit (429)"]
        );
        assert!(plain_detail.compact_summary.is_empty());
        assert!(adapter
            .contains(&plain, &[PLAIN_NEEDLE.to_string()])
            .unwrap());
        assert!(!adapter.contains(&plain, &[DEEP.to_string()]).unwrap());
        assert!(!adapter.contains(&plain, &[COMPACT.to_string()]).unwrap());

        let review = summary_for(adapter, &paths["review"]);
        assert_eq!(
            prompt_texts(adapter, &review),
            vec![PROMPT_REVIEW, "Float type counts"]
        );

        let cron_only = summary_for(adapter, &paths["crononly"]);
        assert!(prompt_texts(adapter, &cron_only).is_empty());
        assert_eq!(cron_only.first_prompt, "jsonl fallback should not run");
        let cron_detail = adapter.load(&cron_only).unwrap();
        assert_eq!(cron_detail.turn_count, 0);
        assert!(cron_detail.exchanges.is_empty());
        assert_eq!(
            cron_detail.summary.first_prompt,
            "jsonl fallback should not run"
        );
    });
}

#[test]
fn read_only_open_does_not_write_the_database_or_its_sidecars() {
    let dir = tempfile::tempdir().unwrap();
    let paths = build_store(dir.path());
    let db = db_file(dir.path());
    clear_sidecars(&db);
    let before = std::fs::read(&db).unwrap();
    with_env(dir.path(), None, |adapter| {
        let main = summary_for(adapter, &paths["main"]);
        let _ = adapter.load(&main).unwrap();
        let _ = prompt_texts(adapter, &main);
        assert!(adapter.contains(&main, &[DEEP.to_string()]).unwrap());
        let _ = adapter.iter_session_paths().unwrap();
    });
    assert_eq!(std::fs::read(&db).unwrap(), before);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sidecar(&db, suffix).exists(), "{suffix}");
    }
}

#[test]
fn missing_corrupt_and_old_databases_fall_back_to_transcripts() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let newer = transcript(home, "2026/10/27/newer");
    let older = transcript(home, "2026/10/26/older");
    let prefix = "<system-reminder>\nhidden\n</system-reminder>\n\n";
    let prompt = "Please refactor";
    let wrapped = format!("{prefix}{prompt}\n\nkeep-me-not");
    let start = prefix.chars().count() as i64;
    let end = start + prompt.chars().count() as i64;
    std::fs::create_dir_all(newer.parent().unwrap()).unwrap();
    std::fs::create_dir_all(older.parent().unwrap()).unwrap();
    std::fs::write(
        newer.parent().unwrap().join("manifest.json"),
        serde_json::to_vec(
            &json!({"sessionId": "mvs_newer", "createdAtMs": ms(2026, 10, 26, 1, 0, 0)}),
        )
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        older.parent().unwrap().join("manifest.json"),
        serde_json::to_vec(&json!({"sessionId": "mvs_older"})).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &newer,
        jsonl_bytes(&[
            json!({"role": "compactionSummary", "summary": COMPACT, "timestamp": ms(2026, 10, 27, 15, 20, 0)}),
            json!({
                "role": "assistant",
                "model": MODEL_FLASH,
                "content": [
                    {"type": "thinking", "thinking": "secret"},
                    {"type": "text", "text": "Resuming."},
                    {"type": "toolCall", "name": "read", "arguments": {"path": "src/handoff.ts"}}
                ],
                "timestamp": ms(2026, 10, 27, 15, 21, 0),
            }),
            json!({"role": "user", "content": " /review ", "timestamp": ms(2026, 10, 27, 15, 22, 0)}),
            json!({
                "role": "user",
                "content": [{"type": "text", "text": wrapped}],
                "canonicalTextRange": {"startOffset": start, "endOffset": end},
                "timestamp": ms(2026, 10, 27, 15, 30, 0),
            }),
            json!({
                "role": "assistant",
                "model": MODEL_FLASH,
                "content": [
                    {"type": "toolCall", "name": "todowrite", "arguments": {"todos": [{"content": "Trim digest output", "status": "done"}]}}
                ],
                "timestamp": ms(2026, 10, 27, 16, 0, 30),
            }),
        ]),
    )
    .unwrap();
    std::fs::write(
        &older,
        jsonl_bytes(&[json!({
            "role": "user",
            "content": [{"type": "text", "text": "older prompt"}],
            "timestamp": ms(2026, 10, 26, 9, 0, 0),
        })]),
    )
    .unwrap();
    set_mtime(&newer, 2_000);
    set_mtime(&older, 1_000);

    with_env(home, None, |adapter| {
        assert!(!db_file(home).exists());
        let ids = listed_ids(adapter);
        assert_eq!(ids, vec!["newer".to_string(), "older".to_string()]);
        let summary = summary_for(adapter, &newer);
        assert!(!summary.archived);
        assert_eq!(summary.model, MODEL_FLASH);
        assert_eq!(summary.title, "Please refactor");
        assert_eq!(summary.first_prompt, "Please refactor");
        assert_eq!(
            to_iso(summary.started).as_deref(),
            Some(iso(2026, 10, 27, 15, 20, 0).as_str())
        );
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.compact_summary, COMPACT);
        assert_eq!(detail.turn_count, 1);
        assert_eq!(detail.exchanges.len(), 2);
        assert!(detail.exchanges[0].user_text.is_empty());
        assert_eq!(detail.exchanges[0].assistant_texts, vec!["Resuming."]);
        assert_eq!(detail.exchanges[0].tools[0].name, "read");
        assert_eq!(detail.exchanges[1].user_text, "Please refactor");
        assert!(!detail.exchanges[1].user_text.contains("keep-me-not"));
        assert_eq!(detail.todos.len(), 1);
        assert_eq!(detail.todos[0].subject, "Trim digest output");
        assert_eq!(detail.todos[0].status, "completed");
        assert_eq!(detail.tool_counts.get("read"), Some(&1));
        assert_eq!(detail.tool_counts.get("todowrite"), Some(&1));
        assert_eq!(
            prompt_texts(adapter, &summary),
            vec!["Please refactor".to_string()]
        );
        assert!(!db_file(home).exists());
    });

    let corrupt = db_file(home);
    std::fs::create_dir_all(corrupt.parent().unwrap()).unwrap();
    std::fs::write(&corrupt, b"this is not sqlite").unwrap();
    let before = std::fs::read(&corrupt).unwrap();
    with_env(home, None, |adapter| {
        assert_eq!(
            listed_ids(adapter),
            vec!["newer".to_string(), "older".to_string()]
        );
        assert!(!summary_for(adapter, &newer).archived);
        let _ = adapter.load(&summary_for(adapter, &newer)).unwrap();
    });
    assert_eq!(std::fs::read(&corrupt).unwrap(), before);
    for suffix in ["-wal", "-shm", "-journal"] {
        assert!(!sidecar(&corrupt, suffix).exists(), "{suffix}");
    }

    let missing = home.join("missing.sqlite");
    with_env(home, Some(&missing), |adapter| {
        assert_eq!(listed_ids(adapter)[0], "newer");
    });
}

#[test]
fn old_and_partial_schemas_do_not_invent_archive_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let path = transcript(home, "2026/10/27/legacy");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path.parent().unwrap().join("manifest.json"),
        serde_json::to_vec(&json!({"sessionId": "mvs_legacy"})).unwrap(),
    )
    .unwrap();
    std::fs::write(
        &path,
        jsonl_bytes(&[json!({
            "role": "user",
            "content": [{"type": "text", "text": "legacy prompt"}],
            "timestamp": ms(2026, 10, 27, 9, 0, 0),
        })]),
    )
    .unwrap();
    let db = db_file(home);
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
    conn.execute_batch(
        "CREATE TABLE local_runtime_sessions (note TEXT);
         CREATE TABLE local_runtime_message_rows (note TEXT);",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO local_runtime_sessions (note) VALUES ('old')",
        [],
    )
    .unwrap();
    drop(conn);
    with_env(home, None, |adapter| {
        assert_eq!(listed_ids(adapter), vec!["legacy".to_string()]);
        let summary = summary_for(adapter, &path);
        assert!(!summary.archived);
        assert_eq!(summary.title, "legacy prompt");
        assert_eq!(
            prompt_texts(adapter, &summary),
            vec!["legacy prompt".to_string()]
        );
    });

    let partial = tempfile::tempdir().unwrap();
    let home = partial.path();
    let kept = transcript(home, "2026/10/27/kept");
    let also = transcript(home, "2026/10/26/also");
    for (path, raw, text) in [
        (&kept, "mvs_kept", "kept prompt"),
        (&also, "mvs_also", "also prompt"),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            path,
            jsonl_bytes(&[json!({
                "role": "user",
                "content": [{"type": "text", "text": text}],
                "timestamp": ms(2026, 10, 27, 8, 0, 0),
            })]),
        )
        .unwrap();
        std::fs::write(
            path.parent().unwrap().join("manifest.json"),
            serde_json::to_vec(&json!({"sessionId": raw})).unwrap(),
        )
        .unwrap();
    }
    let db = db_file(home);
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
    conn.execute_batch(
        "CREATE TABLE local_runtime_sessions (
            session_id TEXT,
            history_relative_dir TEXT,
            updated_at_ms INTEGER,
            title TEXT
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO local_runtime_sessions (session_id, history_relative_dir, updated_at_ms, title) VALUES (?1, ?2, ?3, ?4)",
        params!["mvs_kept", "2026/10/27/kept", ms(2026, 10, 27, 12, 0, 0), "Kept title"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO local_runtime_sessions (session_id, history_relative_dir, updated_at_ms, title) VALUES (?1, ?2, ?3, ?4)",
        params!["mvs_also", "2026/10/26/also", ms(2026, 10, 26, 12, 0, 0), "Also title"],
    )
    .unwrap();
    drop(conn);
    clear_sidecars(&db);
    with_env(home, None, |adapter| {
        assert_eq!(
            listed_ids(adapter),
            vec!["kept".to_string(), "also".to_string()]
        );
        let summary = summary_for(adapter, &kept);
        assert!(!summary.archived);
        assert_eq!(summary.title, "Kept title");
        assert_eq!(summary.first_prompt, "kept prompt");
    });
}
