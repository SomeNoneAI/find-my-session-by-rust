//! Synthetic OpenCode stores. Identifiers, paths, and prompts are invented.

use super::store::HOME_ENV;
use super::OpenCodeAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{search_sessions_with, SearchOptions};
use chrono::{TimeZone, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAIN: &str = "ses_0adc0001aaaa2222bbbb333333333333";
const PLAIN: &str = "ses_0adc0002aaaa2222bbbb444444444444";
const ARCHIVED: &str = "ses_0adc0003aaaa2222bbbb555555555555";
const CHILD: &str = "ses_0adc0004aaaa2222bbbb666666666666";
const V2_ONLY: &str = "ses_0adc0005aaaa2222bbbb777777777777";
const NO_TITLE: &str = "ses_0adc0006aaaa2222bbbb888888888888";
const V1_ONLY: &str = "ses_0adc0007aaaa2222bbbb999999999999";

const CWD_ALPHA: &str = "/Users/example/project-alpha";
const CWD_GAMMA: &str = "/Users/example/project-gamma";
const MODEL: &str = "synthetic-oc-1";
const VERSION: &str = "2.2.5";
const TITLE_MAIN: &str = "Refactor the handoff digest";
const TITLE_V1_MIRROR: &str = "Legacy mirror title";
const TITLE_PLAIN: &str = "Wire the fallback migration";
const TITLE_V2: &str = "Newest session lives in session_v2";
const TITLE_V1_ONLY: &str = "Legacy only session";
const PROMPT_0: &str = "Please refactor the handoff digest so the CLI stays bounded.";
const PROMPT_1: &str = "Continue with the tests.\nThen update the docs.";
const PROMPT_2: &str = "Summarize the handoff digest limits for the README.";
const PROMPT_PLAIN: &str = "Check the fallback migration notes.";
const PROMPT_NOTITLE: &str = "Draft the migration notes for the digest.";
const COMPACT: &str = "Summary of the bounded digest work so far.";
const NEEDLE_DEEP: &str = "oc-deep-only-needle";
const NEEDLE_CHILD: &str = "oc-subagent-needle";
const NEEDLE_ARCHIVED: &str = "oc-archived-needle";
const NEEDLE_PLAIN: &str = "oc-plain-only-needle";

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

fn with_home<T>(home: &Path, body: impl FnOnce(&OpenCodeAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let prev = std::env::var(HOME_ENV).ok();
    set_env(HOME_ENV, &home.to_string_lossy());
    let _restore = RestoreEnv {
        key: HOME_ENV,
        prev,
    };
    body(&OpenCodeAdapter)
}

fn ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap()
        .timestamp_millis()
}

enum Part {
    Json(Value),
    Raw(&'static str),
}

struct SessionSeed<'a> {
    raw_id: &'a str,
    directory: &'a str,
    title_v2: &'a str,
    title_v1: Option<&'a str>,
    created: i64,
    updated: i64,
    parent: Option<&'a str>,
    model: Option<&'a str>,
    archived: Option<i64>,
    usage: Option<(f64, i64, i64, Option<i64>)>,
    in_v2: bool,
    in_v1: bool,
}

impl<'a> SessionSeed<'a> {
    fn both(
        raw_id: &'a str,
        directory: &'a str,
        title: &'a str,
        created: i64,
        updated: i64,
    ) -> Self {
        Self {
            raw_id,
            directory,
            title_v2: title,
            title_v1: None,
            created,
            updated,
            parent: None,
            model: None,
            archived: None,
            usage: None,
            in_v2: true,
            in_v1: true,
        }
    }
}

struct Fixture {
    conn: Connection,
    message_seq: u32,
    part_seq: u32,
}

impl Fixture {
    fn create(home: &Path) -> Self {
        std::fs::create_dir_all(home).unwrap();
        let conn = Connection::open(home.join("opencode.db")).unwrap();
        conn.execute_batch(
            "
            PRAGMA journal_mode=DELETE;
            CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY,
                parent_id TEXT,
                directory TEXT NOT NULL,
                title TEXT NOT NULL,
                version TEXT NOT NULL,
                model TEXT,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                time_archived INTEGER,
                cost REAL,
                tokens_input INTEGER,
                tokens_output INTEGER,
                tokens_cache_read INTEGER
            );
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                parent_id TEXT,
                directory TEXT NOT NULL,
                title TEXT NOT NULL,
                version TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                time_archived INTEGER
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE todo (
                session_id TEXT NOT NULL,
                content TEXT NOT NULL,
                status TEXT NOT NULL,
                position INTEGER,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL
            );
            ",
        )
        .unwrap();
        Self {
            conn,
            message_seq: 0,
            part_seq: 0,
        }
    }

    fn session(&self, row: SessionSeed<'_>) {
        if row.in_v2 {
            self.conn
                .execute(
                    "INSERT INTO session_v2 (
                        id, parent_id, directory, title, version, model,
                        time_created, time_updated, time_archived,
                        cost, tokens_input, tokens_output, tokens_cache_read
                    ) VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
                    params![
                        row.raw_id,
                        row.parent,
                        row.directory,
                        row.title_v2,
                        VERSION,
                        row.model,
                        row.created,
                        row.updated,
                        row.archived,
                        row.usage.map(|item| item.0),
                        row.usage.map(|item| item.1),
                        row.usage.map(|item| item.2),
                        row.usage.and_then(|item| item.3),
                    ],
                )
                .unwrap();
        }
        if row.in_v1 {
            self.conn
                .execute(
                    "INSERT INTO session (
                        id, parent_id, directory, title, version,
                        time_created, time_updated, time_archived
                    ) VALUES (?,?,?,?,?,?,?,?)",
                    params![
                        row.raw_id,
                        row.parent,
                        row.directory,
                        row.title_v1.unwrap_or(row.title_v2),
                        VERSION,
                        row.created,
                        row.updated,
                        row.archived,
                    ],
                )
                .unwrap();
        }
    }

    fn message(&mut self, session_id: &str, created: i64, data: Value, parts: &[Part]) {
        self.message_seq += 1;
        let message_id = format!("msg_{:04}", self.message_seq);
        self.conn
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data)
                 VALUES (?,?,?,?,?)",
                params![
                    message_id,
                    session_id,
                    created,
                    created,
                    serde_json::to_string(&data).unwrap()
                ],
            )
            .unwrap();
        for part in parts {
            self.part_seq += 1;
            let part_id = format!("prt_{:04}", self.part_seq);
            let raw = match part {
                Part::Json(value) => serde_json::to_string(value).unwrap(),
                Part::Raw(text) => (*text).to_string(),
            };
            self.conn
                .execute(
                    "INSERT INTO part (
                        id, message_id, session_id, time_created, time_updated, data
                    ) VALUES (?,?,?,?,?,?)",
                    params![part_id, message_id, session_id, created, created, raw],
                )
                .unwrap();
        }
    }

    fn todo(&self, session_id: &str, content: &str, status: &str, position: i64) {
        let stamp = ms(2026, 10, 1, 9, 0);
        self.conn
            .execute(
                "INSERT INTO todo (
                    session_id, content, status, position, time_created, time_updated
                ) VALUES (?,?,?,?,?,?)",
                params![session_id, content, status, position, stamp, stamp],
            )
            .unwrap();
    }
}

fn text(value: &str) -> Part {
    Part::Json(json!({"type": "text", "text": value}))
}

fn human() -> Value {
    json!({"role": "user", "agent": "build"})
}

fn assistant() -> Value {
    json!({
        "role": "assistant",
        "agent": "build",
        "modelID": MODEL,
        "providerID": "synthetic",
        "mode": "build"
    })
}

fn model_json() -> String {
    json!({"id": MODEL, "providerID": "synthetic"}).to_string()
}

fn build_store(home: &Path) {
    let mut fx = Fixture::create(home);
    let model = model_json();
    fx.session(SessionSeed {
        title_v1: Some(TITLE_V1_MIRROR),
        model: Some(&model),
        usage: Some((0.42, 1500, 800, Some(200))),
        ..SessionSeed::both(
            MAIN,
            CWD_ALPHA,
            TITLE_MAIN,
            ms(2026, 10, 20, 9, 0),
            ms(2026, 10, 20, 10, 40),
        )
    });
    fx.message(
        MAIN,
        ms(2026, 10, 20, 9, 10),
        human(),
        &[
            Part::Json(json!({
                "type": "text",
                "text": "<system-reminder>Context files follow.</system-reminder>",
                "synthetic": true
            })),
            Part::Json(json!({"type": "file", "filename": "notes.txt"})),
            text(PROMPT_0),
        ],
    );
    fx.message(
        MAIN,
        ms(2026, 10, 20, 9, 12),
        assistant(),
        &[
            Part::Json(json!({"type": "reasoning", "text": "Plan the bounded digest."})),
            Part::Json(json!({"type": "step-start"})),
            text("I'll read the parser first."),
            Part::Json(json!({
                "type": "tool",
                "tool": "read",
                "state": {
                    "status": "completed",
                    "input": {"filePath": format!("{CWD_ALPHA}/src/handoff.py")}
                }
            })),
            Part::Json(json!({
                "type": "tool",
                "tool": "bash",
                "state": {
                    "status": "completed",
                    "input": {"command": "python3 -m unittest tests.test_handoff"},
                    "output": NEEDLE_DEEP
                }
            })),
            Part::Json(json!({
                "type": "patch",
                "files": [format!("{CWD_ALPHA}/src/handoff.py")]
            })),
            Part::Json(json!({"type": "step-finish"})),
        ],
    );
    fx.message(
        MAIN,
        ms(2026, 10, 20, 9, 30),
        human(),
        &[
            text("Continue with the tests."),
            text("Then update the docs."),
        ],
    );
    fx.message(
        MAIN,
        ms(2026, 10, 20, 9, 31),
        assistant(),
        &[
            text("Both are covered now."),
            Part::Json(json!({
                "type": "tool",
                "tool": "edit",
                "state": {
                    "status": "completed",
                    "input": {"filePath": format!("{CWD_ALPHA}/src/digest.py")}
                }
            })),
        ],
    );
    fx.message(MAIN, ms(2026, 10, 20, 9, 40), human(), &[text("/agents ")]);
    fx.message(
        MAIN,
        ms(2026, 10, 20, 9, 41),
        json!({
            "role": "assistant",
            "agent": "build",
            "modelID": MODEL,
            "error": {"data": {"message": "exceed quota limit"}}
        }),
        &[],
    );
    fx.message(MAIN, ms(2026, 10, 20, 9, 50), human(), &[text(PROMPT_2)]);
    fx.message(
        MAIN,
        ms(2026, 10, 20, 10, 0),
        json!({
            "role": "assistant",
            "agent": "compaction",
            "modelID": MODEL,
            "summary": true,
            "mode": "build"
        }),
        &[text(COMPACT)],
    );
    fx.todo(MAIN, "Refactor the digest parser", "done", 0);
    fx.todo(MAIN, "Add prompt paging", "in_progress", 1);
    fx.todo(MAIN, "Update docs", "pending", 2);

    fx.session(SessionSeed::both(
        PLAIN,
        CWD_GAMMA,
        TITLE_PLAIN,
        ms(2026, 10, 21, 10, 0),
        ms(2026, 10, 21, 10, 20),
    ));
    fx.message(
        PLAIN,
        ms(2026, 10, 21, 10, 0),
        human(),
        &[text(PROMPT_PLAIN)],
    );
    fx.message(
        PLAIN,
        ms(2026, 10, 21, 10, 10),
        assistant(),
        &[text(&format!(
            "Fallback migration is wired. {NEEDLE_PLAIN}"
        ))],
    );
    fx.message(
        PLAIN,
        ms(2026, 10, 21, 10, 15),
        human(),
        &[Part::Raw(r#"{"type":"text","text":"truncat"#)],
    );

    fx.session(SessionSeed {
        archived: Some(ms(2026, 10, 6, 8, 0)),
        ..SessionSeed::both(
            ARCHIVED,
            CWD_GAMMA,
            "Archived planning thread",
            ms(2026, 10, 5, 8, 0),
            ms(2026, 10, 5, 8, 30),
        )
    });
    fx.message(
        ARCHIVED,
        ms(2026, 10, 5, 8, 0),
        human(),
        &[text("Archived planning thread about the old parser.")],
    );
    fx.message(
        ARCHIVED,
        ms(2026, 10, 5, 8, 10),
        assistant(),
        &[text(&format!(
            "Old parser plan captured. {NEEDLE_ARCHIVED}"
        ))],
    );

    fx.session(SessionSeed {
        parent: Some(MAIN),
        ..SessionSeed::both(
            CHILD,
            CWD_ALPHA,
            "Explore the handoff module",
            ms(2026, 10, 20, 9, 11),
            ms(2026, 10, 20, 9, 13),
        )
    });
    fx.message(
        CHILD,
        ms(2026, 10, 20, 9, 11),
        human(),
        &[text(&format!(
            "Explore the parser entry points. {NEEDLE_CHILD}"
        ))],
    );

    fx.session(SessionSeed {
        model: Some(&model),
        usage: Some((0.08, 300, 150, None)),
        in_v1: false,
        ..SessionSeed::both(
            V2_ONLY,
            CWD_ALPHA,
            TITLE_V2,
            ms(2026, 10, 27, 18, 0),
            ms(2026, 10, 27, 18, 5),
        )
    });
    fx.message(
        V2_ONLY,
        ms(2026, 10, 27, 18, 0),
        human(),
        &[text("Prompt that only session_v2 knows about.")],
    );

    fx.session(SessionSeed {
        title_v1: Some(""),
        ..SessionSeed::both(
            NO_TITLE,
            CWD_GAMMA,
            "",
            ms(2026, 10, 22, 11, 0),
            ms(2026, 10, 22, 11, 10),
        )
    });
    fx.message(
        NO_TITLE,
        ms(2026, 10, 22, 11, 0),
        human(),
        &[text(PROMPT_NOTITLE)],
    );
    fx.message(
        NO_TITLE,
        ms(2026, 10, 22, 11, 5),
        assistant(),
        &[text("Notes drafted.")],
    );

    fx.session(SessionSeed {
        title_v1: Some(TITLE_V1_ONLY),
        in_v2: false,
        ..SessionSeed::both(
            V1_ONLY,
            CWD_GAMMA,
            TITLE_V1_ONLY,
            ms(2026, 11, 20, 12, 0),
            ms(2026, 11, 20, 12, 30),
        )
    });
    fx.message(
        V1_ONLY,
        ms(2026, 11, 20, 12, 0),
        human(),
        &[text("This row exists only in the legacy session table.")],
    );
}

fn build_legacy_store(home: &Path) {
    std::fs::create_dir_all(home).unwrap();
    let conn = Connection::open(home.join("opencode.db")).unwrap();
    conn.execute_batch(
        "
        PRAGMA journal_mode=DELETE;
        CREATE TABLE session (
            id TEXT PRIMARY KEY,
            parent_id TEXT,
            directory TEXT NOT NULL,
            title TEXT NOT NULL,
            version TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            time_archived INTEGER
        );
        CREATE TABLE message (
            id TEXT PRIMARY KEY,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL
        );
        CREATE TABLE part (
            id TEXT PRIMARY KEY,
            message_id TEXT NOT NULL,
            session_id TEXT NOT NULL,
            time_created INTEGER NOT NULL,
            time_updated INTEGER NOT NULL,
            data TEXT NOT NULL
        );
        ",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session (
            id, parent_id, directory, title, version, time_created, time_updated, time_archived
        ) VALUES (?,?,?,?,?,?,?,?)",
        params![
            MAIN,
            None::<&str>,
            CWD_ALPHA,
            "Legacy session title",
            VERSION,
            ms(2026, 10, 20, 9, 0),
            ms(2026, 10, 20, 10, 0),
            None::<i64>,
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO session (
            id, parent_id, directory, title, version, time_created, time_updated, time_archived
        ) VALUES (?,?,?,?,?,?,?,?)",
        params![
            CHILD,
            MAIN,
            CWD_ALPHA,
            "Legacy child",
            VERSION,
            ms(2026, 10, 20, 9, 11),
            ms(2026, 10, 20, 9, 12),
            None::<i64>,
        ],
    )
    .unwrap();
    let data = serde_json::to_string(&human()).unwrap();
    conn.execute(
        "INSERT INTO message (id, session_id, time_created, time_updated, data) VALUES (?,?,?,?,?)",
        params![
            "msg_0001",
            MAIN,
            ms(2026, 10, 20, 9, 10),
            ms(2026, 10, 20, 9, 10),
            data
        ],
    )
    .unwrap();
    let part = serde_json::to_string(&json!({"type": "text", "text": "Legacy prompt"})).unwrap();
    conn.execute(
        "INSERT INTO part (
            id, message_id, session_id, time_created, time_updated, data
        ) VALUES (?,?,?,?,?,?)",
        params![
            "prt_0001",
            "msg_0001",
            MAIN,
            ms(2026, 10, 20, 9, 10),
            ms(2026, 10, 20, 9, 10),
            part
        ],
    )
    .unwrap();
}

fn with_store<T>(body: impl FnOnce(&OpenCodeAdapter, &Path) -> T) -> T {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("opencode-home");
    build_store(&home);
    with_home(&home, |adapter| body(adapter, &home))
}

fn summaries(adapter: &OpenCodeAdapter) -> Vec<SessionSummary> {
    adapter
        .iter_session_paths()
        .unwrap()
        .iter()
        .map(|path| adapter.summarize(path).unwrap())
        .collect()
}

fn find_summary<'a>(items: &'a [SessionSummary], raw_id: &str) -> &'a SessionSummary {
    let display = raw_id.strip_prefix("ses_").unwrap_or(raw_id);
    items
        .iter()
        .find(|summary| summary.session_id == display)
        .unwrap_or_else(|| panic!("missing session {raw_id}"))
}

fn search(query: &[&str], deep: bool, include_archived: bool) -> Vec<SessionSummary> {
    let adapters = vec![Arc::new(OpenCodeAdapter) as Arc<dyn HarnessAdapter>];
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

fn prompt_texts(adapter: &OpenCodeAdapter, summary: &SessionSummary) -> Vec<String> {
    adapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

#[test]
fn registry_lists_opencode_as_ready() {
    let adapter = lookup_harness("opencode").unwrap();
    assert_eq!(adapter.name(), "opencode");
    assert_eq!(adapter.aliases(), ["opencode"]);
    assert_eq!(adapter.variants(), "cli, tui, ide");
    assert_eq!(adapter.store_hint(), "~/.local/share/opencode");

    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "opencode")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "opencode");
    assert_eq!(matched[0]["variants"], "cli, tui, ide");
    assert_eq!(matched[0]["store"], "~/.local/share/opencode");
}

#[test]
fn home_prefers_override_then_xdg_data_home() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let prev_home = std::env::var(HOME_ENV).ok();
    let prev_xdg = std::env::var("XDG_DATA_HOME").ok();
    let _restore_home = RestoreEnv {
        key: HOME_ENV,
        prev: prev_home,
    };
    let _restore_xdg = RestoreEnv {
        key: "XDG_DATA_HOME",
        prev: prev_xdg,
    };

    set_env(HOME_ENV, "/tmp/fms-opencode-override");
    assert_eq!(
        OpenCodeAdapter.home(),
        PathBuf::from("/tmp/fms-opencode-override")
    );

    set_env(HOME_ENV, "");
    set_env("XDG_DATA_HOME", "/tmp/fms-xdg-data");
    assert_eq!(
        OpenCodeAdapter.home(),
        PathBuf::from("/tmp/fms-xdg-data/opencode")
    );

    unset_env(HOME_ENV);
    unset_env("XDG_DATA_HOME");
    let expected = crate::util::home_dir()
        .unwrap()
        .join(".local")
        .join("share")
        .join("opencode");
    assert_eq!(OpenCodeAdapter.home(), expected);
}

#[test]
fn session_v2_is_authoritative_when_both_tables_exist() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        let ids: Vec<_> = items.iter().map(|item| item.session_id.as_str()).collect();
        assert!(ids.iter().any(|id| id.starts_with("0adc0005")));
        assert!(ids.iter().all(|id| !id.starts_with("0adc0007")));
        assert_eq!(find_summary(&items, MAIN).title, TITLE_MAIN);
        assert_ne!(find_summary(&items, MAIN).title, TITLE_V1_MIRROR);
        assert_eq!(find_summary(&items, V2_ONLY).title, TITLE_V2);
        assert_eq!(find_summary(&items, NO_TITLE).title, PROMPT_NOTITLE);
    });
}

#[test]
fn child_sessions_are_subagent_runs_and_are_not_listed() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        assert!(items
            .iter()
            .all(|item| item.title != "Explore the handoff module"));
        assert!(search(&[NEEDLE_CHILD], true, true).is_empty());
        assert!(adapter.session_roots().is_empty());
    });
}

#[test]
fn archived_sessions_are_hidden_until_include_archived() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        let archived = find_summary(&items, ARCHIVED);
        assert!(archived.archived);
        assert!(!find_summary(&items, MAIN).archived);

        let visible = search(&[], false, false);
        assert!(visible.iter().all(|item| !item.archived));
        assert!(visible
            .iter()
            .all(|item| item.session_id != archived.session_id));

        let with_archived = search(&[], false, true);
        assert!(with_archived.iter().any(|item| item.archived));
        assert!(search(&[NEEDLE_ARCHIVED], true, false).is_empty());
        let found = search(&[NEEDLE_ARCHIVED], true, true);
        assert_eq!(found.len(), 1);
        assert!(found[0].archived);
    });
}

#[test]
fn show_and_prompts_read_the_virtual_source_path() {
    with_store(|adapter, home| {
        let items = summaries(adapter);
        let main = find_summary(&items, MAIN).clone();
        let db = home.join("opencode.db");
        let virtual_path = PathBuf::from(format!("{}#{MAIN}", db.display()));
        assert_eq!(main.path, virtual_path);
        assert!(adapter.owns(&virtual_path));
        assert!(adapter.owns(&db));
        assert!(!adapter.owns(Path::new("/tmp/not-opencode.db")));

        let found = adapter.find("ses_0adc0001").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, main.session_id);
        assert_eq!(adapter.find("session_0adc0001").unwrap().len(), 1);

        let prompts = prompt_texts(adapter, &main);
        assert_eq!(prompts, vec![PROMPT_0, PROMPT_1, PROMPT_2]);
        let plain = find_summary(&items, PLAIN);
        assert_eq!(prompt_texts(adapter, plain), vec![PROMPT_PLAIN.to_string()]);

        let detail = adapter.load(&main).unwrap();
        assert_eq!(detail.summary.cwd, CWD_ALPHA);
        assert_eq!(detail.summary.model, MODEL);
        assert_eq!(detail.summary.version, VERSION);
        assert_eq!(detail.summary.size_bytes, 0);
        assert!(!detail.summary.archived);
        assert_eq!(detail.turn_count, 3);
        assert_eq!(detail.compact_summary, COMPACT);
        assert_eq!(
            detail
                .todos
                .iter()
                .map(|todo| todo.status.as_str())
                .collect::<Vec<_>>(),
            vec!["completed", "in_progress", "pending"]
        );
        assert_eq!(detail.exchanges.len(), 3);
        assert_eq!(detail.exchanges[0].user_text, PROMPT_0);
        assert_eq!(detail.exchanges[1].user_text, PROMPT_1);
        assert!(detail.exchanges[1]
            .assistant_texts
            .iter()
            .any(|text| text == "[API error] exceed quota limit"));
        let edited: Vec<_> = detail
            .edited_files
            .iter()
            .map(|file| (file.path.as_str(), file.count))
            .collect();
        assert_eq!(
            edited,
            vec![
                (format!("{CWD_ALPHA}/src/handoff.py").as_str(), 1),
                (format!("{CWD_ALPHA}/src/digest.py").as_str(), 1),
            ]
        );
        assert_eq!(detail.tool_counts.get("read"), Some(&1));
        assert_eq!(detail.tool_counts.get("bash"), Some(&1));
        assert_eq!(detail.tool_counts.get("edit"), Some(&1));
        assert_eq!(
            detail.exchanges[0].tools[1].detail,
            "python3 -m unittest tests.test_handoff"
        );
        let rendered = format!("{detail:?}");
        assert!(!rendered.contains("system-reminder"));
        assert!(!rendered.contains(NEEDLE_CHILD));
        assert!(!prompts.iter().any(|text| text.contains("notes.txt")));
        assert!(!prompts.iter().any(|text| text.contains("/agents")));
    });
}

#[test]
fn deep_search_cannot_leak_matches_across_sessions() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        let main = find_summary(&items, MAIN);
        let plain = find_summary(&items, PLAIN);

        assert!(search(&[NEEDLE_DEEP], false, false).is_empty());
        let deep = search(&[NEEDLE_DEEP], true, false);
        assert_eq!(deep.len(), 1);
        assert_eq!(deep[0].session_id, main.session_id);

        assert!(adapter.contains(main, &[NEEDLE_DEEP.to_string()]).unwrap());
        assert!(!adapter.contains(plain, &[NEEDLE_DEEP.to_string()]).unwrap());
        assert!(adapter
            .contains(plain, &[NEEDLE_PLAIN.to_string()])
            .unwrap());
        assert!(!adapter.contains(main, &[NEEDLE_PLAIN.to_string()]).unwrap());
        assert!(adapter.contains(main, &[]).unwrap());
    });
}

#[test]
fn usage_summary_reports_only_recorded_cost_and_tokens() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        let main = adapter
            .usage_summary(find_summary(&items, MAIN))
            .unwrap()
            .unwrap();
        assert_eq!(main.tokens_input, Some(1500));
        assert_eq!(main.tokens_output, Some(800));
        assert_eq!(main.tokens_cache_read, Some(200));
        assert_eq!(main.cost, Some(0.42));

        let newest = adapter
            .usage_summary(find_summary(&items, V2_ONLY))
            .unwrap()
            .unwrap();
        assert_eq!(newest.tokens_input, Some(300));
        assert_eq!(newest.tokens_output, Some(150));
        assert_eq!(newest.tokens_cache_read, None);
        assert_eq!(newest.cost, Some(0.08));

        assert!(adapter
            .usage_summary(find_summary(&items, PLAIN))
            .unwrap()
            .is_none());
        assert!(adapter
            .usage_summary(find_summary(&items, NO_TITLE))
            .unwrap()
            .is_none());
    });
}

#[test]
fn resume_reopens_the_raw_database_id() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        let main = find_summary(&items, MAIN);
        assert_ne!(main.session_id, MAIN);
        assert_eq!(
            adapter.resume_argv(main).unwrap(),
            vec![
                "opencode".to_string(),
                "--session".to_string(),
                MAIN.to_string()
            ]
        );
    });
}

#[test]
fn reading_a_store_does_not_create_wal_or_shm_sidecars() {
    with_store(|adapter, home| {
        let db = home.join("opencode.db");
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", db.display()));
            let _ = std::fs::remove_file(&sidecar);
            assert!(!sidecar.exists(), "{}", sidecar.display());
        }
        let before = std::fs::read(&db).unwrap();
        let mtime = std::fs::metadata(&db).unwrap().modified().unwrap();

        let items = summaries(adapter);
        let main = find_summary(&items, MAIN).clone();
        let _ = adapter.load(&main).unwrap();
        let _ = adapter.iter_prompts(&main).unwrap().count();
        let _ = adapter.contains(&main, &[NEEDLE_DEEP.to_string()]).unwrap();
        let _ = adapter.usage_summary(&main).unwrap();
        let _ = search(&[NEEDLE_DEEP], true, true);

        assert_eq!(std::fs::read(&db).unwrap(), before);
        assert_eq!(std::fs::metadata(&db).unwrap().modified().unwrap(), mtime);
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", db.display()));
            assert!(!sidecar.exists(), "{}", sidecar.display());
        }
    });
}

#[test]
fn older_stores_without_session_v2_fall_back_to_session() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("legacy-home");
    build_legacy_store(&home);
    with_home(&home, |adapter| {
        let items = summaries(adapter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Legacy session title");
        assert_eq!(
            prompt_texts(adapter, &items[0]),
            vec!["Legacy prompt".to_string()]
        );
        assert!(items.iter().all(|item| item.title != "Legacy child"));
        assert!(adapter.usage_summary(&items[0]).unwrap().is_none());
    });
}

#[test]
fn missing_database_lists_nothing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("empty-home");
    std::fs::create_dir_all(&home).unwrap();
    with_home(&home, |adapter| {
        assert!(adapter.iter_session_paths().unwrap().is_empty());
        assert!(search(&[], false, true).is_empty());
    });
}

#[test]
fn live_scan_detects_running_tool_in_session_v2() {
    use crate::live::{LivePhase, LiveScanOptions, LiveSignalKind};

    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("oc-home");
    std::fs::create_dir_all(&home).unwrap();
    let db = home.join("opencode.db");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE session_v2 (
                id TEXT PRIMARY KEY,
                parent_id TEXT,
                directory TEXT,
                title TEXT,
                version TEXT,
                time_created INTEGER,
                time_updated INTEGER,
                time_archived INTEGER
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                time_created INTEGER,
                data TEXT
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT,
                session_id TEXT,
                time_created INTEGER,
                data TEXT
            );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_v2 VALUES ('ses_live1', NULL, '/Users/example/oc', 'OpenCode live', '2.3.0', 1766224800000, 1766224900000, NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message VALUES ('msg_1', 'ses_live1', 1766224850000, '{\"role\":\"assistant\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part VALUES ('part_1', 'msg_1', 'ses_live1', 1766224860000, '{\"type\":\"tool\",\"tool\":\"bash\",\"state\":{\"status\":\"running\"}}')",
            [],
        )
        .unwrap();
    }

    with_home(&home, |adapter| {
        let sessions = adapter.live_scan(&LiveScanOptions::default()).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "live1");
        assert_eq!(sessions[0].phase, LivePhase::Running);
        assert_eq!(sessions[0].signal.kind, LiveSignalKind::ToolRunning);
        assert_eq!(sessions[0].signal.tool_name.as_deref(), Some("bash"));
        assert_eq!(
            sessions[0].resume_argv.as_deref(),
            Some(
                &[
                    "opencode".to_string(),
                    "--session".to_string(),
                    "ses_live1".to_string()
                ][..]
            )
        );
    });
}
