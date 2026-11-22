//! Synthetic ZCode stores. Identifiers, paths, and prompts are invented.

use super::store::{APP_DB_ENV, HOME_ENV};
use super::{store, ZCodeAdapter, NAME};
use crate::harnesses::HarnessAdapter;
use crate::models::{PromptOrder, SessionSummary, TodoItem};
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{list_prompts_with, search_sessions_with, SearchOptions};
use chrono::{TimeZone, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

const SESSION_DESKTOP: &str = "session_c0de0001aaaabbbbcccc111111111111";
const SESSION_CLI: &str = "sess_c0de0002-2222-4b2c-9d2e-222222222222";
const SESSION_ARCHIVED: &str = "sess_c0de0003-3333-4c3d-9e4f-333333333333";
const SESSION_DELETED: &str = "sess_c0de0004-4444-4d4e-8f5a-444444444444";
const SESSION_ARCHIVED_IN_PLACE: &str = "sess_c0de0005-5555-4e5f-9a6b-555555555555";
const SESSION_SUBAGENT: &str = "sess_subagent_agent_c0de0006-6666-4f6a-8b7c-666666666666";
const SESSION_PARENT_ONLY: &str = "sess_c0de0007-7777-4a7b-8c8d-777777777777";
const SESSION_TYPE_ONLY: &str = "sess_c0de0008-8888-4b8c-9d9e-888888888888";
const SESSION_DELETED_COLUMN: &str = "sess_c0de0009-9999-4c9d-8e0f-999999999999";

const PROJECT_ALPHA: &str = "/Users/example/project-alpha";
const PROJECT_GAMMA: &str = "/Users/example/project-gamma";
const PROJECT_BETA: &str = "/Users/example/project-beta";

const PROMPTS: [&str; 5] = [
    "Please refactor the handoff parser so the CLI digest stays bounded.",
    "继续",
    "Also add a compaction summary fallback when summaryMessageId is present.",
    "Run the parser tests and fix the two failures.",
    "别再改了，先记下欠账。",
];

const MAIN_SCHEMA: &str = "
CREATE TABLE session (
    id TEXT PRIMARY KEY,
    parent_id TEXT,
    workspace_id TEXT,
    directory TEXT,
    title TEXT,
    version TEXT,
    time_created INTEGER,
    time_updated INTEGER,
    time_archived INTEGER,
    time_deleted INTEGER,
    task_type TEXT
);
CREATE TABLE message (
    id TEXT PRIMARY KEY,
    session_id TEXT,
    time_created INTEGER,
    time_updated INTEGER,
    sequence INTEGER,
    data TEXT
);
CREATE TABLE part (
    id TEXT PRIMARY KEY,
    message_id TEXT,
    session_id TEXT,
    time_created INTEGER,
    time_updated INTEGER,
    sequence INTEGER,
    data TEXT
);
CREATE TABLE todo (
    session_id TEXT,
    content TEXT,
    status TEXT,
    priority TEXT,
    position INTEGER,
    time_created INTEGER,
    time_updated INTEGER
);
";

const TASKS_SCHEMA: &str = "
CREATE TABLE tasks (
    task_id TEXT PRIMARY KEY,
    title TEXT,
    archived INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0,
    cli_deleted INTEGER NOT NULL DEFAULT 0
);
";

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct RestoreEnv {
    key: &'static str,
    prev: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match self.prev.as_deref() {
            Some(value) => set_env(self.key, value),
            None => unset_env(self.key),
        }
    }
}

fn set_env(key: &str, value: &str) {
    // SAFETY: callers hold `ENV_LOCK`, so tests do not race on these variables.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn with_env<T>(
    home: Option<&Path>,
    app_db: Option<&Path>,
    body: impl FnOnce(&ZCodeAdapter) -> T,
) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let prev_home = std::env::var(HOME_ENV).ok();
    let prev_app = std::env::var(APP_DB_ENV).ok();
    match home {
        Some(path) => set_env(HOME_ENV, &path.to_string_lossy()),
        None => unset_env(HOME_ENV),
    }
    match app_db {
        Some(path) => set_env(APP_DB_ENV, &path.to_string_lossy()),
        None => unset_env(APP_DB_ENV),
    }
    let _restore_home = RestoreEnv {
        key: HOME_ENV,
        prev: prev_home,
    };
    let _restore_app = RestoreEnv {
        key: APP_DB_ENV,
        prev: prev_app,
    };
    body(&ZCodeAdapter)
}

fn stamp(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap()
}

fn ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    stamp(year, month, day, hour, minute).timestamp_millis()
}

fn human(cwd: &str, branch: &str) -> Value {
    let mut data = json!({
        "role": "user",
        "semantics": {
            "origin": "real_user",
            "kind": "user_prompt",
            "uiVisibility": "visible",
            "providerVisibility": "visible",
            "transcriptVisibility": "visible"
        }
    });
    if !cwd.is_empty() {
        data["contextSnapshot"] = json!({
            "envInfo": {"cwd": cwd, "gitBranch": branch, "platform": "darwin"}
        });
    }
    data
}

fn runtime_user(kind: &str) -> Value {
    json!({
        "role": "user",
        "synthetic": true,
        "semantics": {
            "origin": "agent_runtime",
            "kind": kind,
            "uiVisibility": "hidden",
            "providerVisibility": "visible",
            "transcriptVisibility": "hidden"
        }
    })
}

fn assistant(model: &str) -> Value {
    json!({
        "role": "assistant",
        "modelId": model,
        "semantics": {
            "origin": "agent_runtime",
            "kind": "assistant_response",
            "uiVisibility": "visible",
            "providerVisibility": "visible",
            "transcriptVisibility": "visible"
        }
    })
}

fn text_part(value: &str) -> Value {
    json!({"type": "text", "text": value})
}

fn tool_part(name: &str, input: Value) -> Value {
    json!({
        "type": "tool",
        "tool": name,
        "callID": "call_synthetic",
        "state": {"status": "completed", "input": input}
    })
}

struct SessionSeed<'a> {
    id: &'a str,
    directory: &'a str,
    title: &'a str,
    created: i64,
    updated: i64,
    task_type: &'a str,
    parent_id: Option<&'a str>,
    time_archived: Option<i64>,
    time_deleted: Option<i64>,
}

impl<'a> SessionSeed<'a> {
    fn new(id: &'a str, directory: &'a str, title: &'a str, created: i64, updated: i64) -> Self {
        Self {
            id,
            directory,
            title,
            created,
            updated,
            task_type: "interactive",
            parent_id: None,
            time_archived: None,
            time_deleted: None,
        }
    }

    fn task_type(mut self, task_type: &'a str) -> Self {
        self.task_type = task_type;
        self
    }

    fn parent(mut self, parent_id: &'a str) -> Self {
        self.parent_id = Some(parent_id);
        self
    }

    fn archived_at(mut self, when: i64) -> Self {
        self.time_archived = Some(when);
        self
    }

    fn deleted_at(mut self, when: i64) -> Self {
        self.time_deleted = Some(when);
        self
    }
}

struct Fixture {
    conn: Connection,
    sequence: i64,
}

impl Fixture {
    fn open(path: &Path) -> Self {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let conn = Connection::open(path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
        conn.execute_batch(MAIN_SCHEMA).unwrap();
        Self { conn, sequence: 0 }
    }

    fn session(&self, row: SessionSeed<'_>) {
        self.conn
            .execute(
                "INSERT INTO session (id, parent_id, workspace_id, directory, title, version, \
                 time_created, time_updated, time_archived, time_deleted, task_type) \
                 VALUES (?, ?, 'workspace_synthetic', ?, ?, '0.17.0', ?, ?, ?, ?, ?)",
                params![
                    row.id,
                    row.parent_id,
                    row.directory,
                    row.title,
                    row.created,
                    row.updated,
                    row.time_archived,
                    row.time_deleted,
                    row.task_type
                ],
            )
            .unwrap();
    }

    fn message(&mut self, id: &str, session_id: &str, when: i64, data: Value, parts: &[Value]) {
        let mut payload = data;
        if payload.get("time").is_none() {
            payload["time"] = json!({"created": when});
        }
        self.conn
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, sequence, data) \
                 VALUES (?, ?, ?, ?, ?, ?)",
                params![
                    id,
                    session_id,
                    when,
                    when,
                    self.sequence,
                    payload.to_string()
                ],
            )
            .unwrap();
        self.sequence += 1;
        for (index, part) in parts.iter().enumerate() {
            self.conn
                .execute(
                    "INSERT INTO part (id, message_id, session_id, time_created, time_updated, \
                     sequence, data) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    params![
                        format!("{id}_p{index}"),
                        id,
                        session_id,
                        when,
                        when,
                        index as i64,
                        part.to_string()
                    ],
                )
                .unwrap();
        }
    }

    fn todo(&self, session_id: &str, content: &str, status: &str, position: i64) {
        let when = ms(2026, 10, 20, 0, 0);
        self.conn
            .execute(
                "INSERT INTO todo (session_id, content, status, priority, position, \
                 time_created, time_updated) VALUES (?, ?, ?, 'medium', ?, ?, ?)",
                params![session_id, content, status, position, when, when],
            )
            .unwrap();
    }
}

fn db_file(home: &Path) -> PathBuf {
    home.join("cli").join("db").join("db.sqlite")
}

fn tasks_file(home: &Path) -> PathBuf {
    home.join("v2").join("tasks-index.sqlite")
}

fn build_store(home: &Path) {
    let mut fx = Fixture::open(&db_file(home));
    fx.session(SessionSeed::new(
        SESSION_DESKTOP,
        PROJECT_ALPHA,
        "Refactor handoff parser for the CLI",
        ms(2026, 10, 20, 9, 10),
        ms(2026, 10, 20, 10, 40),
    ));
    fx.message(
        "msg_a01",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 9, 10),
        human(PROJECT_ALPHA, "feature/handoff"),
        &[text_part(PROMPTS[0])],
    );
    fx.message(
        "msg_a02",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 9, 11),
        assistant("zcode-synthetic-1"),
        &[
            json!({"type": "reasoning", "text": "Synthetic planning notes."}),
            text_part("I'll start by reading the parser and its tests."),
            tool_part("Read", json!({"file_path": "src/handoff.ts"})),
            tool_part("Write", json!({"file_path": "src/handoff.ts"})),
        ],
    );
    fx.message(
        "msg_a03",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 0),
        runtime_user("todo_reminder"),
        &[text_part(
            "<system-reminder>You have not used the TodoWrite tool recently. Please update your todos.</system-reminder>",
        )],
    );
    fx.message(
        "msg_a04",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 5),
        json!({"role": "user"}),
        &[text_part(PROMPTS[1])],
    );
    fx.message(
        "msg_a05",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 20),
        human("", ""),
        &[
            text_part(PROMPTS[2]),
            json!({"type": "file", "filename": "notes.txt", "url": "file:///Users/example/notes.txt"}),
        ],
    );
    fx.message(
        "msg_a06",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 25),
        json!({
            "role": "user",
            "semantics": {
                "origin": "agent_runtime",
                "kind": "compact_summary",
                "uiVisibility": "hidden",
                "providerVisibility": "visible",
                "transcriptVisibility": "hidden"
            }
        }),
        &[text_part("Handoff parser work summarized.")],
    );
    let mut hidden = human("", "");
    hidden["semantics"]["transcriptVisibility"] = json!("hidden");
    fx.message(
        "msg_a07",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 30),
        hidden,
        &[text_part("This hidden row must not appear.")],
    );
    fx.message(
        "msg_a08",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 31),
        assistant("zcode-synthetic-1"),
        &[
            text_part("Added the fallback."),
            tool_part("Edit", json!({"file_path": "src/handoff.ts"})),
            tool_part("Edit", json!({"file_path": "docs/handoff.md"})),
            tool_part(
                "Bash",
                json!({
                    "command": "python3 -m unittest tests.test_handoff",
                    "description": "Run parser tests"
                }),
            ),
        ],
    );
    fx.message(
        "msg_a09",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 35),
        human("", ""),
        &[text_part(PROMPTS[3])],
    );
    let mut error = assistant("zcode-synthetic-1");
    error["error"] = json!({"name": "APIError", "data": {"message": "exceed quota limit"}});
    fx.message(
        "msg_a10",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 36),
        error,
        &[],
    );
    fx.message(
        "msg_a11",
        SESSION_DESKTOP,
        ms(2026, 10, 20, 10, 40),
        json!({"role": "user"}),
        &[text_part(PROMPTS[4])],
    );
    fx.todo(SESSION_DESKTOP, "Refactor handoff parser", "pending", 0);
    fx.todo(
        SESSION_DESKTOP,
        "Document compaction fallback",
        "in_progress",
        1,
    );
    fx.todo(SESSION_DESKTOP, "Trim digest output", "done", 2);

    fx.session(SessionSeed::new(
        SESSION_CLI,
        PROJECT_GAMMA,
        "",
        ms(2026, 10, 27, 15, 0),
        ms(2026, 10, 27, 15, 30),
    ));
    fx.message(
        "msg_b01",
        SESSION_CLI,
        ms(2026, 10, 27, 15, 0),
        human(PROJECT_GAMMA, "main"),
        &[text_part(
            "Investigate the migration drift in project gamma.",
        )],
    );
    fx.message(
        "msg_b02",
        SESSION_CLI,
        ms(2026, 10, 27, 15, 1),
        assistant("zcode-synthetic-2"),
        &[
            text_part("Checking the migration ledger."),
            text_part("deep-only-needle found in the transcript."),
            tool_part("Edit", json!({"file_path": "src/migrate.ts"})),
        ],
    );
    fx.message(
        "msg_b03",
        SESSION_CLI,
        ms(2026, 10, 27, 15, 20),
        runtime_user("system_reminder"),
        &[text_part("Compaction fallback summary for project gamma.")],
    );
    fx.message(
        "msg_b04",
        SESSION_CLI,
        ms(2026, 10, 27, 15, 21),
        assistant("zcode-synthetic-2"),
        &[
            json!({"type": "compaction", "summaryMessageId": "msg_b03"}),
            text_part("Resuming after compaction."),
        ],
    );
    fx.message(
        "msg_b05",
        SESSION_CLI,
        ms(2026, 10, 27, 15, 30),
        json!({"role": "user"}),
        &[text_part("继续")],
    );

    fx.session(SessionSeed::new(
        SESSION_ARCHIVED,
        PROJECT_BETA,
        "Quota recovery notes",
        ms(2026, 10, 21, 9, 30),
        ms(2026, 10, 21, 10, 5),
    ));
    fx.message(
        "msg_c01",
        SESSION_ARCHIVED,
        ms(2026, 10, 21, 9, 30),
        human(PROJECT_BETA, "main"),
        &[text_part("The archived-needle lives here.")],
    );

    fx.session(SessionSeed::new(
        SESSION_DELETED,
        PROJECT_ALPHA,
        "Deleted scratch session",
        ms(2026, 10, 24, 10, 0),
        ms(2026, 10, 24, 11, 10),
    ));
    fx.message(
        "msg_d01",
        SESSION_DELETED,
        ms(2026, 10, 24, 10, 0),
        human(PROJECT_ALPHA, ""),
        &[text_part("Scratch notes that were deleted.")],
    );

    fx.session(
        SessionSeed::new(
            SESSION_ARCHIVED_IN_PLACE,
            PROJECT_GAMMA,
            "Session archived in place",
            ms(2026, 10, 25, 7, 0),
            ms(2026, 10, 25, 8, 0),
        )
        .archived_at(ms(2026, 10, 25, 9, 0)),
    );
    fx.message(
        "msg_e01",
        SESSION_ARCHIVED_IN_PLACE,
        ms(2026, 10, 25, 7, 0),
        human(PROJECT_GAMMA, ""),
        &[text_part("Archived in place.")],
    );

    fx.session(
        SessionSeed::new(
            SESSION_DELETED_COLUMN,
            PROJECT_BETA,
            "Deleted by session column",
            ms(2026, 10, 22, 8, 0),
            ms(2026, 10, 22, 12, 0),
        )
        .deleted_at(ms(2026, 10, 22, 13, 0)),
    );
    fx.message(
        "msg_g01",
        SESSION_DELETED_COLUMN,
        ms(2026, 10, 22, 8, 0),
        human(PROJECT_BETA, ""),
        &[text_part("Column delete marker.")],
    );

    fx.session(
        SessionSeed::new(
            SESSION_SUBAGENT,
            PROJECT_ALPHA,
            "Subagent child work",
            ms(2026, 10, 26, 11, 0),
            ms(2026, 10, 26, 12, 0),
        )
        .task_type("subagent_child")
        .parent(SESSION_DESKTOP),
    );
    fx.message(
        "msg_f01",
        SESSION_SUBAGENT,
        ms(2026, 10, 26, 11, 0),
        human(PROJECT_ALPHA, ""),
        &[text_part(
            "Subagent should not be listed. subagent-only-needle",
        )],
    );
    fx.session(
        SessionSeed::new(
            SESSION_PARENT_ONLY,
            PROJECT_ALPHA,
            "Parent only child",
            ms(2026, 10, 19, 1, 0),
            ms(2026, 10, 19, 2, 0),
        )
        .parent(SESSION_DESKTOP),
    );
    fx.message(
        "msg_h01",
        SESSION_PARENT_ONLY,
        ms(2026, 10, 19, 1, 0),
        human(PROJECT_ALPHA, ""),
        &[text_part("parent-only-needle")],
    );
    fx.session(
        SessionSeed::new(
            SESSION_TYPE_ONLY,
            PROJECT_ALPHA,
            "Type only child",
            ms(2026, 10, 19, 3, 0),
            ms(2026, 10, 19, 4, 0),
        )
        .task_type("subagent_child"),
    );
    fx.message(
        "msg_i01",
        SESSION_TYPE_ONLY,
        ms(2026, 10, 19, 3, 0),
        human(PROJECT_ALPHA, ""),
        &[text_part("type-only-needle")],
    );
    drop(fx);

    let tasks = tasks_file(home);
    std::fs::create_dir_all(tasks.parent().unwrap()).unwrap();
    let conn = Connection::open(&tasks).unwrap();
    conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
    conn.execute_batch(TASKS_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO tasks (task_id, title, archived, deleted, cli_deleted) VALUES (?, ?, 1, 0, 0)",
        params![SESSION_ARCHIVED, "Quota recovery notes"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO tasks (task_id, title, archived, deleted, cli_deleted) VALUES (?, ?, 0, 0, 1)",
        params![SESSION_DELETED, "Deleted scratch session"],
    )
    .unwrap();
}

fn with_store<T>(body: impl FnOnce(&ZCodeAdapter, &Path) -> T) -> T {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("zcode-home");
    build_store(&home);
    with_env(Some(&home), None, |adapter| body(adapter, &home))
}

fn summaries(adapter: &ZCodeAdapter) -> Vec<SessionSummary> {
    adapter
        .iter_session_paths()
        .unwrap()
        .iter()
        .map(|path| adapter.summarize(path).unwrap())
        .collect()
}

fn by_raw<'a>(items: &'a [SessionSummary], raw_id: &str) -> &'a SessionSummary {
    let display = store::display_id(raw_id);
    items
        .iter()
        .find(|summary| summary.session_id == display)
        .unwrap_or_else(|| panic!("missing session {raw_id}"))
}

fn summary_of(adapter: &ZCodeAdapter, raw_id: &str) -> SessionSummary {
    adapter.summarize(&store::virtual_path(raw_id)).unwrap()
}

fn search(query: &[&str], deep: bool, include_archived: bool) -> Vec<SessionSummary> {
    let adapters = vec![Arc::new(ZCodeAdapter) as Arc<dyn HarnessAdapter>];
    let opts = SearchOptions {
        query: query.iter().map(|item| (*item).to_string()).collect(),
        harness: None,
        cwd: None,
        since: None,
        limit: 0,
        deep,
        include_archived,
        latest: false,
        timeout_secs: 0.0,
    };
    search_sessions_with(&adapters, &opts, None)
        .unwrap()
        .results
}

fn ids_of(items: &[SessionSummary]) -> Vec<String> {
    items.iter().map(|item| item.session_id.clone()).collect()
}

fn sidecar_names(root: &Path) -> Vec<String> {
    let mut names = Vec::new();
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
            let name = path.file_name().unwrap().to_string_lossy();
            if name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal") {
                names.push(path.to_string_lossy().into_owned());
            }
        }
    }
    names.sort();
    names
}

#[test]
fn registry_lists_zcode_as_ready() {
    let adapter = lookup_harness("zcode").unwrap();
    assert_eq!(adapter.name(), "zcode");
    assert_eq!(adapter.aliases(), ["zcode", "z-code", "zai"]);
    assert_eq!(adapter.variants(), "desktop, cli");
    assert_eq!(adapter.store_hint(), "~/.zcode");
    for alias in ["z-code", "zai"] {
        assert_eq!(lookup_harness(alias).unwrap().name(), "zcode");
    }

    let rows = harness_rows();
    let matched: Vec<_> = rows.iter().filter(|row| row["name"] == "zcode").collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "zcode, z-code, zai");
    assert_eq!(matched[0]["variants"], "desktop, cli");
    assert_eq!(matched[0]["store"], "~/.zcode");
    assert!(PLANNED.iter().all(|row| row.name != "zcode"));
    assert_eq!(NAME, "zcode");
}

#[test]
fn home_and_app_db_fall_back_when_unset_or_empty() {
    with_env(None, None, |adapter| {
        set_env(HOME_ENV, "/tmp/fms-zcode-home");
        assert_eq!(adapter.home(), PathBuf::from("/tmp/fms-zcode-home"));
        assert_eq!(
            store::db_path(),
            PathBuf::from("/tmp/fms-zcode-home/cli/db/db.sqlite")
        );
        set_env(HOME_ENV, "");
        set_env(APP_DB_ENV, "");
        let expected = crate::util::home_dir().unwrap().join(".zcode");
        assert_eq!(adapter.home(), expected);
        assert_eq!(
            store::db_path(),
            expected.join("cli").join("db").join("db.sqlite")
        );
        assert!(adapter.session_roots().is_empty());
    });
}

#[test]
fn lists_active_sessions_and_hides_children_and_archive_flags() {
    with_store(|adapter, _home| {
        let active = search(&[], false, false);
        assert_eq!(
            ids_of(&active),
            vec![
                store::display_id(SESSION_CLI),
                store::display_id(SESSION_DESKTOP),
            ]
        );
        assert!(active.iter().all(|item| !item.archived));
        assert_eq!(by_raw(&active, SESSION_CLI).entrypoint, "cli");
        assert_eq!(by_raw(&active, SESSION_DESKTOP).entrypoint, "desktop");
        assert_eq!(by_raw(&active, SESSION_CLI).variants, "cli");
        assert_eq!(by_raw(&active, SESSION_DESKTOP).variants, "desktop");

        let all = search(&[], false, true);
        assert_eq!(
            ids_of(&all),
            vec![
                store::display_id(SESSION_CLI),
                store::display_id(SESSION_ARCHIVED_IN_PLACE),
                store::display_id(SESSION_DELETED),
                store::display_id(SESSION_DELETED_COLUMN),
                store::display_id(SESSION_ARCHIVED),
                store::display_id(SESSION_DESKTOP),
            ]
        );
        for raw_id in [
            SESSION_ARCHIVED,
            SESSION_DELETED,
            SESSION_ARCHIVED_IN_PLACE,
            SESSION_DELETED_COLUMN,
        ] {
            assert!(by_raw(&all, raw_id).archived, "{raw_id}");
        }
        assert!(adapter.find("subagent").unwrap().is_empty());
        assert!(adapter.find("c0de0006").unwrap().is_empty());
        assert!(adapter.find("parent-only").unwrap().is_empty());
        assert!(search(&["subagent-only-needle"], true, true).is_empty());
        assert!(search(&["parent-only-needle"], true, true).is_empty());
        assert!(search(&["type-only-needle"], true, true).is_empty());

        let child = summary_of(adapter, SESSION_SUBAGENT);
        assert_eq!(
            child.first_prompt,
            "Subagent should not be listed. subagent-only-needle"
        );
        assert!(adapter
            .contains(&child, &["subagent-only-needle".to_string()])
            .unwrap());
    });
}

#[test]
fn desktop_digest_covers_prompts_tools_todos_and_compaction() {
    with_store(|adapter, _home| {
        let summary = summary_of(adapter, SESSION_DESKTOP);
        assert_eq!(summary.short_ref(), "zcode:c0de0001");
        assert_eq!(summary.session_id, store::display_id(SESSION_DESKTOP));
        assert_eq!(summary.title, "Refactor handoff parser for the CLI");
        assert_eq!(summary.cwd, PROJECT_ALPHA);
        assert_eq!(summary.branch, "feature/handoff");
        assert_eq!(summary.model, "zcode-synthetic-1");
        assert_eq!(summary.version, "0.17.0");
        assert_eq!(summary.size_bytes, 0);
        assert!(!summary.archived);
        assert_eq!(summary.first_prompt, PROMPTS[0]);
        assert_eq!(summary.last_prompt, PROMPTS[4]);
        assert_eq!(summary.updated, stamp(2026, 10, 20, 10, 40));
        assert_eq!(summary.started, Some(stamp(2026, 10, 20, 9, 10)));
        assert!(summary
            .path
            .to_string_lossy()
            .ends_with(&format!("#{SESSION_DESKTOP}")));

        let prompts: Vec<_> = adapter.iter_prompts(&summary).unwrap().collect();
        assert_eq!(prompts.len(), 5);
        assert_eq!(
            prompts
                .iter()
                .map(|prompt| prompt.text.as_str())
                .collect::<Vec<_>>(),
            PROMPTS
        );
        assert_eq!(prompts[0].timestamp, Some(stamp(2026, 10, 20, 9, 10)));
        assert!(prompts.iter().all(|prompt| {
            !prompt.text.contains("TodoWrite") && !prompt.text.contains("hidden row")
        }));

        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 5);
        assert_eq!(detail.compact_summary, "Handoff parser work summarized.");
        assert_eq!(
            detail.todos,
            vec![
                TodoItem {
                    id: None,
                    subject: "Refactor handoff parser".into(),
                    description: None,
                    status: "pending".into(),
                },
                TodoItem {
                    id: None,
                    subject: "Document compaction fallback".into(),
                    description: None,
                    status: "in_progress".into(),
                },
                TodoItem {
                    id: None,
                    subject: "Trim digest output".into(),
                    description: None,
                    status: "completed".into(),
                },
            ]
        );
        assert_eq!(
            detail
                .edited_files
                .iter()
                .map(|file| (file.path.clone(), file.count))
                .collect::<Vec<_>>(),
            vec![
                (format!("{PROJECT_ALPHA}/src/handoff.ts"), 2),
                (format!("{PROJECT_ALPHA}/docs/handoff.md"), 1),
            ]
        );
        assert_eq!(detail.tool_counts.get("Edit"), Some(&2));
        assert_eq!(detail.tool_counts.get("Read"), Some(&1));
        assert_eq!(detail.tool_counts.get("Write"), Some(&1));
        assert_eq!(detail.tool_counts.get("Bash"), Some(&1));
        assert_eq!(detail.exchanges.len(), 5);
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec!["I'll start by reading the parser and its tests.".to_string()]
        );
        assert_eq!(
            detail.exchanges[0]
                .tools
                .iter()
                .map(|tool| (tool.name.as_str(), tool.detail.as_str()))
                .collect::<Vec<_>>(),
            vec![("Read", "src/handoff.ts"), ("Write", "src/handoff.ts")]
        );
        assert_eq!(detail.exchanges[1].user_text, "继续");
        assert!(detail.exchanges[1].assistant_texts.is_empty());
        assert_eq!(
            detail.exchanges[2].assistant_texts,
            vec!["Added the fallback.".to_string()]
        );
        assert_eq!(
            detail.exchanges[3].assistant_texts,
            vec!["[API error] exceed quota limit".to_string()]
        );
        assert_eq!(detail.exchanges[4].user_text, PROMPTS[4]);
        assert!(detail
            .recent_tools
            .iter()
            .any(|tool| tool.name == "Bash" && tool.detail.contains("unittest")));
    });
}

#[test]
fn cli_title_falls_back_and_compaction_part_points_at_the_summary() {
    with_store(|adapter, _home| {
        let summary = summary_of(adapter, SESSION_CLI);
        assert_eq!(summary.short_ref(), "zcode:c0de0002");
        assert_eq!(
            summary.title,
            "Investigate the migration drift in project gamma."
        );
        assert_eq!(summary.last_prompt, "继续");
        assert_eq!(summary.cwd, PROJECT_GAMMA);
        assert_eq!(summary.branch, "main");
        assert_eq!(summary.model, "zcode-synthetic-2");
        assert_eq!(summary.entrypoint, "cli");
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(
            detail.compact_summary,
            "Compaction fallback summary for project gamma."
        );
        assert_eq!(detail.turn_count, 2);
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec![
                "Checking the migration ledger.".to_string(),
                "deep-only-needle found in the transcript.".to_string(),
                "Resuming after compaction.".to_string(),
            ]
        );
        assert_eq!(detail.edited_files.len(), 1);
        assert_eq!(
            detail.edited_files[0].path,
            format!("{PROJECT_GAMMA}/src/migrate.ts")
        );
        assert!(detail.todos.is_empty());
    });
}

#[test]
fn virtual_path_show_and_prompts_round_trip() {
    with_store(|adapter, home| {
        let summary = summary_of(adapter, SESSION_DESKTOP);
        let source = summary.path.to_string_lossy().into_owned();
        assert!(source.ends_with(&format!("#{}", SESSION_DESKTOP)));
        assert_eq!(store::db_for_path(&summary.path), db_file(home));
        assert!(adapter.owns(&summary.path));
        assert!(adapter.owns(&db_file(home)));
        assert!(adapter.summarize(&db_file(home)).is_err());

        let adapters = vec![Arc::new(ZCodeAdapter) as Arc<dyn HarnessAdapter>];
        let counted =
            list_prompts_with(&adapters, &source, 0, 0, PromptOrder::Oldest, true).unwrap();
        assert_eq!(counted.total, 5);
        assert_eq!(
            counted.summary.session_id,
            store::display_id(SESSION_DESKTOP)
        );

        let page = list_prompts_with(
            &adapters,
            "zcode:c0de0001",
            1,
            2,
            PromptOrder::Oldest,
            false,
        )
        .unwrap();
        assert_eq!(page.total, 5);
        assert_eq!(
            page.prompts
                .iter()
                .map(|(index, prompt)| (*index, prompt.text.as_str()))
                .collect::<Vec<_>>(),
            vec![(2, PROMPTS[1]), (3, PROMPTS[2])]
        );
        let newest =
            list_prompts_with(&adapters, &source, 0, 2, PromptOrder::Newest, false).unwrap();
        assert_eq!(
            newest
                .prompts
                .iter()
                .map(|(index, _)| *index)
                .collect::<Vec<_>>(),
            vec![5, 4]
        );
        let missing =
            list_prompts_with(&adapters, "zcode:c0de0006", 0, 0, PromptOrder::Oldest, true);
        assert!(missing
            .unwrap_err()
            .to_string()
            .contains("no session matched"));
    });
}

#[test]
fn find_accepts_raw_prefixes_and_resume_uses_the_raw_id() {
    with_store(|adapter, _home| {
        let desktop = adapter.find("session_c0de0001").unwrap();
        assert_eq!(desktop.len(), 1);
        assert_eq!(desktop[0].session_id, store::display_id(SESSION_DESKTOP));
        assert_eq!(
            adapter.resume_argv(&desktop[0]).unwrap(),
            vec![
                "zcode".to_string(),
                "--resume".to_string(),
                SESSION_DESKTOP.to_string()
            ]
        );

        let cli = adapter.find("sess_c0de0002").unwrap();
        assert_eq!(cli.len(), 1);
        assert_eq!(
            adapter.resume_argv(&cli[0]).unwrap(),
            vec![
                "zcode".to_string(),
                "--resume".to_string(),
                SESSION_CLI.to_string()
            ]
        );
        assert_eq!(adapter.find("c0de").unwrap().len(), 6);
        assert!(adapter
            .session_id_for(&store::virtual_path(SESSION_CLI))
            .starts_with("c0de0002"));
    });
}

#[test]
fn deep_search_scans_only_the_selected_session() {
    with_store(|adapter, _home| {
        let active = summaries(adapter);
        let desktop = by_raw(&active, SESSION_DESKTOP);
        let cli = by_raw(&active, SESSION_CLI);
        assert!(!adapter
            .contains(desktop, &["deep-only-needle".to_string()])
            .unwrap());
        assert!(adapter
            .contains(cli, &["deep-only-needle".to_string()])
            .unwrap());
        assert!(adapter
            .contains(desktop, &["summarized".to_string()])
            .unwrap());
        assert!(!adapter
            .contains(
                cli,
                &["deep-only-needle".to_string(), "missing-token".to_string()]
            )
            .unwrap());
        assert!(adapter.contains(desktop, &[String::new()]).unwrap());

        assert!(search(&["deep-only-needle"], false, false).is_empty());
        let deep = search(&["deep-only-needle"], true, false);
        assert_eq!(ids_of(&deep), vec![store::display_id(SESSION_CLI)]);
        let summarized = search(&["summarized"], true, false);
        assert_eq!(
            ids_of(&summarized),
            vec![store::display_id(SESSION_DESKTOP)]
        );
        assert!(search(&["archived-needle"], true, false).is_empty());
        let archived = search(&["archived-needle"], true, true);
        assert_eq!(ids_of(&archived), vec![store::display_id(SESSION_ARCHIVED)]);
    });
}

#[test]
fn missing_unreadable_or_older_index_degrades_to_session_columns() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    build_store(&home);
    let tasks = tasks_file(&home);

    with_env(
        Some(&home),
        Some(&tmp.path().join("missing-index.sqlite")),
        |adapter| {
            let items = summaries(adapter);
            assert!(!by_raw(&items, SESSION_ARCHIVED).archived);
            assert!(!by_raw(&items, SESSION_DELETED).archived);
            assert!(by_raw(&items, SESSION_ARCHIVED_IN_PLACE).archived);
            assert!(by_raw(&items, SESSION_DELETED_COLUMN).archived);
        },
    );

    let garbage = tmp.path().join("garbage.sqlite");
    std::fs::write(&garbage, b"this is not a sqlite database").unwrap();
    with_env(Some(&home), Some(&garbage), |adapter| {
        assert!(!summary_of(adapter, SESSION_ARCHIVED).archived);
        assert!(summary_of(adapter, SESSION_ARCHIVED_IN_PLACE).archived);
    });

    let older = tmp.path().join("older-tasks.sqlite");
    {
        let conn = Connection::open(&older).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
        conn.execute_batch("CREATE TABLE tasks (task_id TEXT PRIMARY KEY, title TEXT);")
            .unwrap();
        conn.execute(
            "INSERT INTO tasks (task_id, title) VALUES (?, ?)",
            params![SESSION_ARCHIVED, "Quota recovery notes"],
        )
        .unwrap();
    }
    with_env(Some(&home), Some(&older), |adapter| {
        assert!(!summary_of(adapter, SESSION_ARCHIVED).archived);
        assert!(!summary_of(adapter, SESSION_DELETED).archived);
        assert!(summary_of(adapter, SESSION_DELETED_COLUMN).archived);
    });

    let locked = tmp.path().join("locked-tasks.sqlite");
    std::fs::copy(&tasks, &locked).unwrap();
    let conn = Connection::open(&locked).unwrap();
    conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
    let before = sidecar_names(tmp.path());
    with_env(Some(&home), Some(&locked), |adapter| {
        assert!(
            summary_of(adapter, SESSION_ARCHIVED).archived,
            "a writer lock falls back to immutable read-only and still sees the flag"
        );
        assert!(summary_of(adapter, SESSION_DESKTOP)
            .title
            .contains("handoff"));
    });
    assert_eq!(sidecar_names(tmp.path()), before);
    drop(conn);

    use std::os::unix::fs::PermissionsExt;
    let unreadable = tmp.path().join("unreadable-tasks.sqlite");
    std::fs::copy(&tasks, &unreadable).unwrap();
    let mut perms = std::fs::metadata(&unreadable).unwrap().permissions();
    let original = perms.mode();
    perms.set_mode(0o000);
    std::fs::set_permissions(&unreadable, perms).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_env(Some(&home), Some(&unreadable), |adapter| {
            assert!(!summary_of(adapter, SESSION_ARCHIVED).archived);
            assert!(summary_of(adapter, SESSION_ARCHIVED_IN_PLACE).archived);
        });
    }));
    let mut restored = std::fs::metadata(&unreadable).unwrap().permissions();
    restored.set_mode(original);
    std::fs::set_permissions(&unreadable, restored).unwrap();
    assert!(result.is_ok());
}

#[test]
fn archive_cache_is_keyed_by_database_path() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home_a = tmp.path().join("a");
    let home_b = tmp.path().join("b");
    for home in [&home_a, &home_b] {
        let mut fx = Fixture::open(&db_file(home));
        fx.session(SessionSeed::new(
            SESSION_ARCHIVED,
            PROJECT_BETA,
            "Quota recovery notes",
            ms(2026, 10, 21, 9, 30),
            ms(2026, 10, 21, 10, 5),
        ));
        fx.message(
            "msg_c01",
            SESSION_ARCHIVED,
            ms(2026, 10, 21, 9, 30),
            human(PROJECT_BETA, "main"),
            &[text_part("The archived-needle lives here.")],
        );
        drop(fx);
    }
    let tasks_a = tasks_file(&home_a);
    std::fs::create_dir_all(tasks_a.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&tasks_a).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
        conn.execute_batch(TASKS_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO tasks (task_id, title, archived, deleted, cli_deleted) VALUES (?, ?, 1, 0, 0)",
            params![SESSION_ARCHIVED, "Quota recovery notes"],
        )
        .unwrap();
    }
    let tasks_b = tasks_file(&home_b);
    std::fs::create_dir_all(tasks_b.parent().unwrap()).unwrap();
    std::fs::copy(&tasks_a, &tasks_b).unwrap();
    {
        let conn = Connection::open(&tasks_b).unwrap();
        conn.execute(
            "UPDATE tasks SET archived = 0 WHERE task_id = ?1",
            params![SESSION_ARCHIVED],
        )
        .unwrap();
    }
    let stamp = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for path in [&tasks_a, &tasks_b] {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(stamp)
            .unwrap();
    }
    assert_eq!(
        std::fs::metadata(&tasks_a).unwrap().len(),
        std::fs::metadata(&tasks_b).unwrap().len(),
        "same-size indexes are the case a path-less cache would confuse"
    );

    with_env(Some(&home_a), Some(&tasks_a), |adapter| {
        assert!(summary_of(adapter, SESSION_ARCHIVED).archived);
    });
    with_env(Some(&home_b), Some(&tasks_b), |adapter| {
        assert!(!summary_of(adapter, SESSION_ARCHIVED).archived);
    });
    with_env(Some(&home_a), Some(&tasks_a), |adapter| {
        assert!(summary_of(adapter, SESSION_ARCHIVED).archived);
        assert_eq!(
            summary_of(adapter, SESSION_ARCHIVED).title,
            "Quota recovery notes"
        );
    });
}

#[test]
fn reads_do_not_create_wal_shm_or_journal() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    build_store(&home);
    let before_main = std::fs::read(db_file(&home)).unwrap();
    let before_tasks = std::fs::read(tasks_file(&home)).unwrap();
    let before_sidecars = sidecar_names(&home);
    with_env(Some(&home), None, |adapter| {
        let items = summaries(adapter);
        for summary in &items {
            let _ = adapter.load(summary).unwrap();
            let _ = adapter.iter_prompts(summary).unwrap().count();
            let _ = adapter.contains(summary, &["handoff".to_string()]);
            let _ = adapter.resume_argv(summary);
        }
        let _ = search(&["deep-only-needle"], true, true);
    });
    assert_eq!(std::fs::read(db_file(&home)).unwrap(), before_main);
    assert_eq!(std::fs::read(tasks_file(&home)).unwrap(), before_tasks);
    assert_eq!(sidecar_names(&home), before_sidecars);
    assert!(before_sidecars.is_empty());
}

#[test]
fn prompt_filters_model_fallback_and_joined_text_parts() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let mut fx = Fixture::open(&db_file(&home));
    let raw_id = "sess_c0de0010-aaaa-4b2c-9d2e-aaaaaaaaaaaa";
    fx.session(SessionSeed::new(
        raw_id,
        "",
        "继续",
        ms(2026, 10, 28, 9, 0),
        ms(2026, 10, 28, 9, 30),
    ));
    fx.message(
        "msg_j01",
        raw_id,
        ms(2026, 10, 28, 9, 0),
        json!({
            "role": "user",
            "modelSelection": {"modelId": "fallback-model"},
            "contextSnapshot": {"envInfo": {"cwd": PROJECT_GAMMA, "gitBranch": "topic"}}
        }),
        &[text_part("first line"), text_part("second line")],
    );
    fx.message(
        "msg_j02",
        raw_id,
        ms(2026, 10, 28, 9, 5),
        json!({"role": "user"}),
        &[text_part("/clear")],
    );
    fx.message(
        "msg_j03",
        raw_id,
        ms(2026, 10, 28, 9, 6),
        json!({"role": "user"}),
        &[text_part("/goal ship the digest")],
    );
    fx.message(
        "msg_j04",
        raw_id,
        ms(2026, 10, 28, 9, 7),
        json!({"role": "user"}),
        &[text_part(
            "The TodoWrite tool hasn't been used recently. Please continue.",
        )],
    );
    fx.message(
        "msg_j05",
        raw_id,
        ms(2026, 10, 28, 9, 8),
        json!({"role": "user"}),
        &[text_part("[Image #1]")],
    );
    drop(fx);
    with_env(
        Some(&home),
        Some(&tmp.path().join("no-tasks.sqlite")),
        |adapter| {
            let summary = summary_of(adapter, raw_id);
            assert_eq!(summary.model, "fallback-model");
            assert_eq!(summary.first_prompt, "first line\nsecond line");
            assert_eq!(summary.last_prompt, "/goal ship the digest");
            assert_eq!(summary.title, "/goal ship the digest");
            assert_eq!(summary.cwd, PROJECT_GAMMA);
            assert_eq!(summary.branch, "topic");
            let prompts: Vec<_> = adapter
                .iter_prompts(&summary)
                .unwrap()
                .map(|prompt| prompt.text)
                .collect();
            assert_eq!(
                prompts,
                vec![
                    "first line\nsecond line".to_string(),
                    "/goal ship the digest".to_string()
                ]
            );
        },
    );
}

#[test]
fn empty_store_and_older_main_schema_are_safe() {
    let tmp = tempfile::TempDir::new().unwrap();
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    with_env(Some(&empty), None, |adapter| {
        assert!(adapter.iter_session_paths().unwrap().is_empty());
        assert!(search(&[], true, true).is_empty());
    });

    let home = tmp.path().join("old");
    let path = db_file(&home);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch("PRAGMA journal_mode=DELETE;").unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT PRIMARY KEY, title TEXT);
             INSERT INTO session (id, title) VALUES ('sess_legacyplain', 'Legacy title');",
        )
        .unwrap();
    }
    with_env(Some(&home), None, |adapter| {
        let items = summaries(adapter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].session_id, "legacyplain");
        assert_eq!(items[0].title, "Legacy title");
        assert!(!items[0].archived);
        assert_eq!(items[0].entrypoint, "cli");
    });
}
