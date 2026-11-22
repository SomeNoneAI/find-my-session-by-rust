//! Synthetic CodeArts Agent stores. Identifiers, paths, and prompts are invented.

use super::store::{DB_ENV, HOME_ENV};
use super::{store, CodeArtsAgentAdapter, NAME};
use crate::harnesses::HarnessAdapter;
use crate::models::{PromptOrder, SessionSummary, TodoItem, UserPrompt};
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{search_sessions_with, SearchOptions};
use chrono::{TimeZone, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAIN: &str = "ses_c0de1001aaaabbbbcccc111111111111";
const PLAIN: &str = "ses_c0de1002aaaabbbbcccc222222222222";
const ARCHIVED: &str = "ses_c0de1003aaaabbbbcccc333333333333";
const CHILD: &str = "ses_c0de1004aaaabbbbcccc444444444444";
const SILENT: &str = "ses_c0de1005aaaabbbbcccc555555555555";

const CWD_ALPHA: &str = "/Users/example/project-alpha";
const CWD_GAMMA: &str = "/Users/example/project-gamma";
const CWD_BETA: &str = "/Users/example/project-beta";
const BRANCH: &str = "feature/handoff";
const VERSION: &str = "1.0.0-synthetic";
const MODEL: &str = "codearts-synthetic-1";
const MODEL_PLAIN: &str = "codearts-synthetic-2";
const TITLE_MAIN: &str = "Refactor handoff digest for the CLI";

const PROMPT_0: &str = "Please refactor the handoff digest so the CLI stays bounded.";
const PROMPT_1: &str = "继续";
const PROMPT_2: &str = "Also cover the compaction fallback path.";
const PROMPT_3: &str = "Run the parser tests and fix the failures.";
const PROMPT_4: &str = "别再改了，先记下欠账。";
const PROMPT_PLAIN: &str = "Investigate the migration drift in project gamma.";
const COMPACT: &str = "Handoff parser work summarized.";
const REMINDER: &str = "Always answer in the project language.";
const TODO_NUDGE: &str = "You have not used the TodoWrite tool recently.";
const INJECTED: &str = "runtime-injected-but-looks-human";
const NEEDLE_DEEP: &str = "deep-only-needle";
const NEEDLE_ARCHIVED: &str = "archived-needle";
const NEEDLE_CHILD: &str = "subagent-only-needle";
const NEEDLE_SILENT: &str = "auto-memory-only-needle";
const NEEDLE_CAG: &str = "cag-only-needle";
const FILE_SRC: &str = "/Users/example/project-alpha/src/handoff.ts";
const FILE_DOCS: &str = "docs/handoff.md";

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
    db: Option<&Path>,
    body: impl FnOnce(&CodeArtsAgentAdapter) -> T,
) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let prev_home = std::env::var(HOME_ENV).ok();
    let prev_db = std::env::var(DB_ENV).ok();
    match home {
        Some(path) => set_env(HOME_ENV, &path.to_string_lossy()),
        None => unset_env(HOME_ENV),
    }
    match db {
        Some(path) => set_env(DB_ENV, &path.to_string_lossy()),
        None => unset_env(DB_ENV),
    }
    let _restore_home = RestoreEnv {
        key: HOME_ENV,
        prev: prev_home,
    };
    let _restore_db = RestoreEnv {
        key: DB_ENV,
        prev: prev_db,
    };
    body(&CodeArtsAgentAdapter)
}

fn stamp(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap()
}

fn ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    stamp(year, month, day, hour, minute).timestamp_millis()
}

enum Part {
    Json(Value),
    Bytes(&'static [u8]),
}

struct SessionSeed<'a> {
    raw_id: &'a str,
    directory: &'a str,
    title: &'a str,
    created: i64,
    updated: i64,
    parent: Option<&'a str>,
    archived: Option<i64>,
    workspace: Option<&'a str>,
}

impl<'a> SessionSeed<'a> {
    fn new(
        raw_id: &'a str,
        directory: &'a str,
        title: &'a str,
        created: i64,
        updated: i64,
    ) -> Self {
        Self {
            raw_id,
            directory,
            title,
            created,
            updated,
            parent: None,
            archived: None,
            workspace: None,
        }
    }
}

struct Fixture {
    conn: Connection,
}

impl Fixture {
    fn create(home: &Path) -> Self {
        let db = home.join("codearts-data").join("opencode.db");
        std::fs::create_dir_all(db.parent().unwrap()).unwrap();
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "
            PRAGMA journal_mode=DELETE;
            CREATE TABLE workspace (
                id TEXT PRIMARY KEY,
                branch TEXT
            );
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                parent_id TEXT,
                directory TEXT NOT NULL,
                title TEXT NOT NULL,
                version TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                time_updated INTEGER NOT NULL,
                time_archived INTEGER,
                workspace_id TEXT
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
                position INTEGER NOT NULL
            );
            CREATE TABLE cag_session_extra (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                extra_info TEXT,
                user TEXT
            );
            ",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO workspace (id, branch) VALUES (?, ?)",
            params!["wrk_synthetic", BRANCH],
        )
        .unwrap();
        Self { conn }
    }

    fn session(&self, row: SessionSeed<'_>) {
        self.conn
            .execute(
                "INSERT INTO session (
                    id, parent_id, directory, title, version,
                    time_created, time_updated, time_archived, workspace_id
                ) VALUES (?,?,?,?,?,?,?,?,?)",
                params![
                    row.raw_id,
                    row.parent,
                    row.directory,
                    row.title,
                    VERSION,
                    row.created,
                    row.updated,
                    row.archived,
                    row.workspace
                ],
            )
            .unwrap();
    }

    fn message(
        &self,
        message_id: &str,
        session_id: &str,
        created: i64,
        data: Value,
        parts: &[Part],
    ) {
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
        for (index, part) in parts.iter().enumerate() {
            let part_id = format!("{message_id}_p{index}");
            let raw: Vec<u8> = match part {
                Part::Json(value) => serde_json::to_vec(value).unwrap(),
                Part::Bytes(bytes) => bytes.to_vec(),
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

    fn message_raw(&self, message_id: &str, session_id: &str, created: i64, data: &str) {
        self.conn
            .execute(
                "INSERT INTO message (id, session_id, time_created, time_updated, data)
                 VALUES (?,?,?,?,?)",
                params![message_id, session_id, created, created, data],
            )
            .unwrap();
    }

    fn todo(&self, session_id: &str, content: &str, status: &str, position: i64) {
        self.conn
            .execute(
                "INSERT INTO todo (session_id, content, status, position) VALUES (?,?,?,?)",
                params![session_id, content, status, position],
            )
            .unwrap();
    }
}

fn text(value: &str) -> Part {
    Part::Json(json!({"type": "text", "text": value, "metadata": {"isUserInput": true}}))
}

fn synthetic(value: &str) -> Part {
    Part::Json(json!({"type": "text", "text": value, "synthetic": true}))
}

fn tool(name: &str, input: Value, status: &str) -> Part {
    Part::Json(json!({
        "type": "tool",
        "tool": name,
        "state": {"status": status, "input": input}
    }))
}

fn human(model: &str) -> Value {
    json!({
        "role": "user",
        "agent": "build",
        "model": {"providerID": "synthetic-provider", "modelID": model}
    })
}

fn assistant(model: &str) -> Value {
    json!({
        "role": "assistant",
        "agent": "build",
        "mode": "build",
        "modelID": model,
        "providerID": "synthetic-provider"
    })
}

fn build_store(home: &Path) {
    let fx = Fixture::create(home);
    fx.session(SessionSeed {
        workspace: Some("wrk_synthetic"),
        ..SessionSeed::new(
            MAIN,
            CWD_ALPHA,
            TITLE_MAIN,
            ms(2026, 10, 20, 9, 10),
            ms(2026, 10, 20, 10, 40),
        )
    });
    fx.message(
        "msg_a01",
        MAIN,
        ms(2026, 10, 20, 9, 10),
        human(MODEL),
        &[
            text(PROMPT_0),
            synthetic(&format!("<system-reminder>{REMINDER}</system-reminder>")),
        ],
    );
    fx.message(
        "msg_a02",
        MAIN,
        ms(2026, 10, 20, 9, 11),
        assistant(MODEL),
        &[
            Part::Json(json!({"type": "step-start"})),
            Part::Json(json!({"type": "reasoning", "text": "Synthetic planning notes."})),
            text("I'll start by reading the parser and its tests."),
            tool("read", json!({"filePath": "src/handoff.ts"}), "completed"),
            tool("write", json!({"filePath": FILE_SRC}), "completed"),
            Part::Json(json!({"type": "step-finish", "reason": "tool-calls"})),
        ],
    );
    fx.message(
        "msg_a03",
        MAIN,
        ms(2026, 10, 20, 10, 0),
        json!({"role": "user", "agent": "build"}),
        &[synthetic(&format!(
            "<system-reminder>{TODO_NUDGE}</system-reminder>"
        ))],
    );
    fx.message(
        "msg_a04",
        MAIN,
        ms(2026, 10, 20, 10, 5),
        human(MODEL),
        &[
            text(PROMPT_1),
            synthetic("<system-reminder>reminder</system-reminder>"),
        ],
    );
    fx.message(
        "msg_a05",
        MAIN,
        ms(2026, 10, 20, 10, 20),
        assistant(MODEL),
        &[
            text("Added the fallback."),
            tool("edit", json!({"filePath": FILE_SRC}), "completed"),
            tool("edit", json!({"filePath": FILE_DOCS}), "completed"),
            tool(
                "bash",
                json!({
                    "command": "python3 -m unittest tests.test_handoff",
                    "description": "Run parser tests"
                }),
                "completed",
            ),
        ],
    );
    fx.message(
        "msg_a06",
        MAIN,
        ms(2026, 10, 20, 10, 24),
        human(MODEL),
        &[text(PROMPT_2)],
    );
    fx.message(
        "msg_a07",
        MAIN,
        ms(2026, 10, 20, 10, 25),
        json!({"role": "user", "agent": "build"}),
        &[Part::Json(json!({"type": "compaction", "auto": true}))],
    );
    fx.message(
        "msg_a08",
        MAIN,
        ms(2026, 10, 20, 10, 26),
        json!({
            "role": "assistant",
            "agent": "compaction",
            "mode": "compaction",
            "modelID": MODEL,
            "summary": true
        }),
        &[text(COMPACT)],
    );
    fx.message(
        "msg_a09",
        MAIN,
        ms(2026, 10, 20, 10, 30),
        human(MODEL),
        &[text(PROMPT_3)],
    );
    let mut errored = assistant(MODEL);
    errored["error"] = json!({"name": "APIError", "data": {"message": "exceed quota limit"}});
    fx.message(
        "msg_a10",
        MAIN,
        ms(2026, 10, 20, 10, 36),
        errored,
        &[
            text("Tests pass."),
            tool(
                "bash",
                json!({"command": "pnpm test", "description": "Run tests"}),
                "completed",
            ),
            tool("edit", json!({"filePath": FILE_SRC}), "error"),
        ],
    );
    fx.message(
        "msg_a11",
        MAIN,
        ms(2026, 10, 20, 10, 38),
        json!({"role": "user", "synthetic": true, "agent": "build"}),
        &[text(INJECTED)],
    );
    fx.message(
        "msg_a12",
        MAIN,
        ms(2026, 10, 20, 10, 40),
        human(MODEL),
        &[text(PROMPT_4)],
    );
    fx.todo(MAIN, "Refactor handoff digest", "pending", 0);
    fx.todo(MAIN, "Document compaction fallback", "in_progress", 1);
    fx.todo(MAIN, "Trim digest output", "done", 2);

    fx.session(SessionSeed::new(
        PLAIN,
        CWD_GAMMA,
        "",
        ms(2026, 10, 27, 15, 0),
        ms(2026, 10, 27, 15, 30),
    ));
    fx.message(
        "msg_b01",
        PLAIN,
        ms(2026, 10, 27, 15, 0),
        human(MODEL),
        &[
            text(PROMPT_PLAIN),
            Part::Bytes(&[0xff, 0xfe, b'{', b'n', b'o']),
        ],
    );
    fx.message(
        "msg_b02",
        PLAIN,
        ms(2026, 10, 27, 15, 1),
        assistant(MODEL_PLAIN),
        &[
            text("Checking the migration ledger."),
            text(&format!("{NEEDLE_DEEP} found in the transcript.")),
            tool("edit", json!({"filePath": "src/migrate.ts"}), "completed"),
        ],
    );
    fx.message(
        "msg_b03",
        PLAIN,
        ms(2026, 10, 27, 15, 20),
        json!({"role": "user", "agent": "build"}),
        &[synthetic(
            "Continue if you have next steps, or stop and ask for clarification.",
        )],
    );
    fx.message(
        "msg_b04",
        PLAIN,
        ms(2026, 10, 27, 15, 30),
        human(MODEL),
        &[text(PROMPT_1)],
    );
    fx.message_raw(
        "msg_b05",
        PLAIN,
        ms(2026, 10, 27, 15, 31),
        r#"{"role": "user", "agent":"#,
    );

    fx.session(SessionSeed {
        archived: Some(ms(2026, 10, 22, 8, 0)),
        ..SessionSeed::new(
            ARCHIVED,
            CWD_BETA,
            "Quota recovery notes",
            ms(2026, 10, 21, 9, 30),
            ms(2026, 10, 21, 10, 5),
        )
    });
    fx.message(
        "msg_c01",
        ARCHIVED,
        ms(2026, 10, 21, 9, 30),
        human(MODEL),
        &[text(&format!("The {NEEDLE_ARCHIVED} lives here."))],
    );
    fx.message(
        "msg_c02",
        ARCHIVED,
        ms(2026, 10, 21, 10, 5),
        assistant(MODEL),
        &[text("Archived work.")],
    );

    fx.session(SessionSeed {
        parent: Some(MAIN),
        ..SessionSeed::new(
            CHILD,
            CWD_ALPHA,
            "Subagent child work",
            ms(2026, 10, 28, 11, 0),
            ms(2026, 10, 28, 12, 0),
        )
    });
    fx.message(
        "msg_d01",
        CHILD,
        ms(2026, 10, 28, 11, 0),
        human(MODEL),
        &[text(&format!(
            "Subagent should not be listed. {NEEDLE_CHILD}"
        ))],
    );

    fx.session(SessionSeed {
        parent: Some("ses_silent"),
        ..SessionSeed::new(
            SILENT,
            CWD_ALPHA,
            "Auto-Memory Extraction",
            ms(2026, 10, 29, 8, 0),
            ms(2026, 10, 29, 8, 30),
        )
    });
    fx.message(
        "msg_e01",
        SILENT,
        ms(2026, 10, 29, 8, 0),
        human(MODEL),
        &[text(&format!("Background memory pass. {NEEDLE_SILENT}"))],
    );

    fx.conn
        .execute(
            "INSERT INTO cag_session_extra (id, session_id, extra_info, user) VALUES (?,?,?,?)",
            params![
                MAIN,
                MAIN,
                format!(r#"{{"note":"{NEEDLE_CAG}"}}"#),
                "synthetic-user"
            ],
        )
        .unwrap();
}

fn with_store<T>(body: impl FnOnce(&CodeArtsAgentAdapter, &Path) -> T) -> T {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("codearts-home");
    build_store(&home);
    with_env(Some(&home), None, |adapter| body(adapter, &home))
}

fn summaries(adapter: &CodeArtsAgentAdapter) -> Vec<SessionSummary> {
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
    let adapters = vec![Arc::new(CodeArtsAgentAdapter) as Arc<dyn HarnessAdapter>];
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

fn prompt_records(adapter: &CodeArtsAgentAdapter, summary: &SessionSummary) -> Vec<UserPrompt> {
    adapter.iter_prompts(summary).unwrap().collect()
}

fn ghost_summary(path: &Path) -> SessionSummary {
    SessionSummary {
        harness: NAME.to_string(),
        session_id: "missing".to_string(),
        path: path.to_path_buf(),
        cwd: String::new(),
        updated: stamp(2026, 10, 20, 9, 0),
        title: String::new(),
        first_prompt: String::new(),
        last_prompt: String::new(),
        started: None,
        branch: String::new(),
        model: String::new(),
        entrypoint: String::new(),
        version: String::new(),
        size_bytes: 0,
        variants: String::new(),
        archived: false,
        ref_id: String::new(),
    }
}

#[test]
fn registry_lists_codearts_agent_as_ready() {
    let adapter = lookup_harness("codearts-agent").unwrap();
    assert_eq!(adapter.name(), "codearts-agent");
    assert_eq!(
        adapter.aliases(),
        [
            "codearts-agent",
            "codearts",
            "codeartsdoer",
            "codearts-doer"
        ]
    );
    assert_eq!(adapter.variants(), "desktop");
    assert_eq!(adapter.store_hint(), "~/.codeartsdoer");
    for alias in ["codearts", "codeartsdoer", "codearts-doer"] {
        assert_eq!(lookup_harness(alias).unwrap().name(), "codearts-agent");
    }

    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "codearts-agent")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(
        matched[0]["aliases"],
        "codearts-agent, codearts, codeartsdoer, codearts-doer"
    );
    assert_eq!(matched[0]["variants"], "desktop");
    assert_eq!(matched[0]["store"], "~/.codeartsdoer");
    assert!(PLANNED.iter().all(|row| row.name != "codearts-agent"));
}

#[test]
fn home_and_db_overrides_fall_back_when_unset_or_empty() {
    with_env(None, None, |adapter| {
        set_env(HOME_ENV, "/tmp/fms-codearts-home");
        set_env(DB_ENV, "/tmp/fms-codearts.db");
        assert_eq!(adapter.home(), PathBuf::from("/tmp/fms-codearts-home"));
        assert_eq!(store::db_path(), PathBuf::from("/tmp/fms-codearts.db"));

        set_env(HOME_ENV, "");
        set_env(DB_ENV, "");
        let expected = crate::util::home_dir().unwrap().join(".codeartsdoer");
        assert_eq!(adapter.home(), expected);
        assert_eq!(
            store::db_path(),
            expected.join("codearts-data").join("opencode.db")
        );
    });
}

#[test]
fn database_override_wins_over_the_home_default() {
    let tmp = tempfile::TempDir::new().unwrap();
    let real_home = tmp.path().join("real-home");
    let empty_home = tmp.path().join("empty-home");
    std::fs::create_dir_all(&empty_home).unwrap();
    build_store(&real_home);
    let db = real_home.join("codearts-data").join("opencode.db");
    with_env(Some(&empty_home), Some(&db), |adapter| {
        assert_eq!(adapter.home(), empty_home);
        assert_eq!(store::db_path(), db);
        let items = summaries(adapter);
        assert_eq!(items.len(), 3);
        let listed = items[0].path.to_string_lossy();
        assert!(listed.starts_with(&format!("{}#", db.display())));
        assert_eq!(store::db_for_path(&items[0].path), db);
        assert!(adapter.owns(&db));
        assert!(!empty_home.join("codearts-data").exists());
    });
}

#[test]
fn background_child_sessions_are_excluded() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        let ids: Vec<_> = items.iter().map(|item| item.session_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                PLAIN.trim_start_matches("ses_"),
                ARCHIVED.trim_start_matches("ses_"),
                MAIN.trim_start_matches("ses_"),
            ]
        );
        assert!(items
            .iter()
            .all(|item| item.title != "Auto-Memory Extraction"));
        assert!(items.iter().all(|item| item.title != "Subagent child work"));
        assert!(adapter.session_roots().is_empty());
        assert!(adapter
            .find(CHILD.trim_start_matches("ses_"))
            .unwrap()
            .is_empty());
        assert!(search(&[NEEDLE_CHILD], true, true).is_empty());
        assert!(search(&[NEEDLE_SILENT], true, true).is_empty());
        assert_eq!(search(&[], false, false)[0].session_id, ids[0]);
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
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().all(|item| !item.archived));

        let with_archived = search(&[], false, true);
        assert_eq!(with_archived.len(), 3);
        assert!(with_archived.iter().any(|item| item.archived));
        assert!(search(&[NEEDLE_ARCHIVED], true, false).is_empty());
        let found = search(&[NEEDLE_ARCHIVED], true, true);
        assert_eq!(found.len(), 1);
        assert!(found[0].archived);

        let harness = vec![NAME.to_string()];
        let opened =
            crate::service::load_session(&format!("{NAME}:c0de1003"), Some(&harness)).unwrap();
        assert!(opened.summary.archived);
        assert_eq!(opened.turn_count, 1);
    });
}

#[test]
fn synthetic_parts_and_compaction_stay_out_of_prompts() {
    with_store(|adapter, home| {
        let items = summaries(adapter);
        let main = find_summary(&items, MAIN).clone();
        let prompts = prompt_records(adapter, &main);
        assert_eq!(
            prompts
                .iter()
                .map(|prompt| prompt.text.as_str())
                .collect::<Vec<_>>(),
            vec![PROMPT_0, PROMPT_1, PROMPT_2, PROMPT_3, PROMPT_4]
        );
        assert_eq!(prompts[0].timestamp, Some(stamp(2026, 10, 20, 9, 10)));
        let joined = prompts
            .iter()
            .map(|prompt| prompt.text.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!joined.contains(REMINDER));
        assert!(!joined.contains(TODO_NUDGE));
        assert!(!joined.contains(COMPACT));
        assert!(!joined.contains(INJECTED));

        let plain = find_summary(&items, PLAIN);
        assert_eq!(
            prompt_records(adapter, plain)
                .into_iter()
                .map(|prompt| prompt.text)
                .collect::<Vec<_>>(),
            vec![PROMPT_PLAIN.to_string(), PROMPT_1.to_string()]
        );
        assert_eq!(plain.title, PROMPT_PLAIN);
        assert_eq!(plain.last_prompt, PROMPT_1);
        assert_eq!(plain.updated, stamp(2026, 10, 27, 15, 30));

        let detail = adapter.load(&main).unwrap();
        assert_eq!(detail.turn_count, 5);
        assert_eq!(detail.compact_summary, COMPACT);
        assert_eq!(detail.exchanges.len(), 5);
        assert_eq!(detail.exchanges[0].user_text, PROMPT_0);
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec!["I'll start by reading the parser and its tests."]
        );
        assert_eq!(detail.exchanges[1].user_text, PROMPT_1);
        assert_eq!(detail.exchanges[2].user_text, PROMPT_2);
        assert!(detail.exchanges[2].assistant_texts.is_empty());
        assert_eq!(detail.exchanges[3].user_text, PROMPT_3);
        assert_eq!(
            detail.exchanges[3].assistant_texts,
            vec!["Tests pass.", "[API error] exceed quota limit"]
        );
        assert_eq!(detail.exchanges[4].user_text, PROMPT_4);
        let rendered = format!("{detail:?}{joined}");
        assert!(!rendered.contains(REMINDER));
        assert!(!rendered.contains("Synthetic planning notes"));
        assert!(!rendered.contains(INJECTED));
        assert!(!rendered.contains("synthetic-user"));

        let db = home.join("codearts-data").join("opencode.db");
        let source = format!("{}#{MAIN}", db.display());
        let harness = vec![NAME.to_string()];
        let opened = crate::service::load_session(&source, Some(&harness)).unwrap();
        assert_eq!(opened.summary.session_id, main.session_id);
        assert_eq!(opened.turn_count, 5);
        let listing =
            crate::service::list_prompts(&source, Some(&harness), 0, 0, PromptOrder::Oldest, true)
                .unwrap();
        assert_eq!(listing.total, 5);
        let bare = crate::service::load_session(db.to_str().unwrap(), Some(&harness)).unwrap_err();
        assert!(bare
            .to_string()
            .contains("not a codearts-agent session source"));
        let missing_child =
            crate::service::load_session(&format!("{NAME}:c0de1004"), Some(&harness)).unwrap_err();
        assert!(missing_child.to_string().contains("no session matched"));
    });
}

#[test]
fn show_digest_keeps_branch_tools_edits_and_todos() {
    with_store(|adapter, home| {
        let items = summaries(adapter);
        let main = find_summary(&items, MAIN).clone();
        assert_eq!(main.cwd, CWD_ALPHA);
        assert_eq!(main.branch, BRANCH);
        assert_eq!(main.model, MODEL);
        assert_eq!(main.entrypoint, "desktop");
        assert_eq!(main.variants, "desktop");
        assert_eq!(main.version, VERSION);
        assert_eq!(main.size_bytes, 0);
        assert_eq!(main.first_prompt, PROMPT_0);
        assert_eq!(main.last_prompt, PROMPT_4);
        assert_eq!(
            main.path,
            PathBuf::from(format!(
                "{}#{MAIN}",
                home.join("codearts-data").join("opencode.db").display()
            ))
        );
        assert!(adapter.owns(&main.path));
        assert!(adapter.owns(home.join("codearts-data").join("opencode.db").as_path()));
        assert_eq!(adapter.find("ses_c0de1001").unwrap().len(), 1);
        assert_eq!(adapter.find("session_c0de1001").unwrap().len(), 1);
        assert!(adapter.resume_argv(&main).is_none());

        let plain = find_summary(&items, PLAIN);
        assert_eq!(plain.model, MODEL_PLAIN);
        assert!(plain.branch.is_empty());

        let detail = adapter.load(&main).unwrap();
        assert_eq!(
            detail.todos,
            vec![
                TodoItem {
                    id: None,
                    subject: "Refactor handoff digest".to_string(),
                    description: None,
                    status: "pending".to_string(),
                },
                TodoItem {
                    id: None,
                    subject: "Document compaction fallback".to_string(),
                    description: None,
                    status: "in_progress".to_string(),
                },
                TodoItem {
                    id: None,
                    subject: "Trim digest output".to_string(),
                    description: None,
                    status: "completed".to_string(),
                },
            ]
        );
        let edited: Vec<_> = detail
            .edited_files
            .iter()
            .map(|file| (file.path.as_str(), file.count))
            .collect();
        assert_eq!(
            edited,
            vec![
                (format!("{CWD_ALPHA}/{FILE_DOCS}").as_str(), 1),
                (FILE_SRC, 3),
            ]
        );
        assert_eq!(detail.tool_counts.get("edit"), Some(&3));
        assert_eq!(detail.tool_counts.get("bash"), Some(&2));
        assert_eq!(detail.tool_counts.get("read"), Some(&1));
        assert_eq!(detail.tool_counts.get("write"), Some(&1));
        assert_eq!(
            detail.exchanges[1].tools[2].detail,
            "python3 -m unittest tests.test_handoff"
        );
        assert_eq!(detail.exchanges[1].tools[1].detail, FILE_DOCS);
        let recent: Vec<_> = detail
            .recent_tools
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(
            recent,
            vec!["read", "write", "edit", "edit", "bash", "bash", "edit"]
        );

        let loaded_plain = adapter.load(plain).unwrap();
        assert_eq!(loaded_plain.turn_count, 2);
        assert_eq!(loaded_plain.summary.updated, stamp(2026, 10, 27, 15, 31));
        assert_eq!(
            loaded_plain.summary.started,
            Some(stamp(2026, 10, 27, 15, 0))
        );
        assert_eq!(
            loaded_plain.edited_files[0].path,
            format!("{CWD_GAMMA}/src/migrate.ts")
        );
    });
}

#[test]
fn deep_search_is_scoped_to_one_session_and_skips_identity_tables() {
    with_store(|adapter, _home| {
        let items = summaries(adapter);
        let main = find_summary(&items, MAIN);
        let plain = find_summary(&items, PLAIN);

        assert!(search(&[NEEDLE_DEEP], false, false).is_empty());
        let deep = search(&[NEEDLE_DEEP], true, false);
        assert_eq!(deep.len(), 1);
        assert_eq!(deep[0].session_id, plain.session_id);
        assert!(adapter.contains(plain, &[NEEDLE_DEEP.to_string()]).unwrap());
        assert!(!adapter.contains(main, &[NEEDLE_DEEP.to_string()]).unwrap());
        assert!(adapter.contains(main, &[]).unwrap());
        assert!(search(&[NEEDLE_CAG], true, true).is_empty());
        assert!(!adapter.contains(main, &[NEEDLE_CAG.to_string()]).unwrap());
    });
}

#[test]
fn reading_a_store_does_not_create_wal_or_shm_sidecars() {
    with_store(|adapter, home| {
        let db = home.join("codearts-data").join("opencode.db");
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
fn wal_mode_reads_leave_the_database_and_wal_bytes_unchanged() {
    with_store(|adapter, home| {
        let db = home.join("codearts-data").join("opencode.db");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        writer
            .execute("UPDATE session SET time_updated = time_updated + 1", [])
            .unwrap();
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        assert!(wal.is_file(), "writer should have created a WAL");
        let db_bytes = std::fs::read(&db).unwrap();
        let db_mtime = std::fs::metadata(&db).unwrap().modified().unwrap();
        let wal_bytes = std::fs::read(&wal).unwrap();

        let items = summaries(adapter);
        let main = find_summary(&items, MAIN).clone();
        let _ = adapter.load(&main).unwrap();
        let _ = adapter.iter_prompts(&main).unwrap().count();
        let _ = search(&[NEEDLE_DEEP], true, false);

        assert_eq!(std::fs::read(&db).unwrap(), db_bytes);
        assert_eq!(
            std::fs::metadata(&db).unwrap().modified().unwrap(),
            db_mtime
        );
        assert_eq!(std::fs::read(&wal).unwrap(), wal_bytes);
        drop(writer);
    });
}

#[test]
fn missing_database_degrades_without_creating_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("empty-home");
    std::fs::create_dir_all(&home).unwrap();
    with_env(Some(&home), None, |adapter| {
        assert!(adapter.iter_session_paths().unwrap().is_empty());
        assert!(search(&[], true, true).is_empty());
        let db = home.join("codearts-data").join("opencode.db");
        let ghost = PathBuf::from(format!("{}#ses_missing", db.display()));
        let err = adapter.summarize(&ghost).unwrap_err();
        assert!(err.to_string().contains("store not found"));
        let detail = adapter.load(&ghost_summary(&ghost)).unwrap();
        assert_eq!(detail.turn_count, 0);
        assert!(adapter
            .iter_prompts(&ghost_summary(&ghost))
            .unwrap()
            .next()
            .is_none());
        assert!(!db.exists());
        assert!(!home.join("codearts-data").exists());
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!PathBuf::from(format!("{}{suffix}", db.display())).exists());
        }
    });
}

#[test]
fn older_schema_without_parent_or_archive_columns_still_lists() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("legacy-home");
    let db = home.join("codearts-data").join("opencode.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "
            PRAGMA journal_mode=DELETE;
            CREATE TABLE session (
                id TEXT PRIMARY KEY,
                directory TEXT NOT NULL,
                title TEXT NOT NULL,
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            ",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session (id, directory, title, time_updated) VALUES (?,?,?,?)",
            params![MAIN, CWD_ALPHA, "Legacy title", ms(2026, 10, 20, 9, 0)],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES (?,?,?,?)",
            params![
                "msg_old",
                MAIN,
                ms(2026, 10, 20, 9, 10),
                serde_json::to_string(&human(MODEL)).unwrap()
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO part (id, message_id, session_id, time_created, data) VALUES (?,?,?,?,?)",
            params![
                "msg_old_p0",
                "msg_old",
                MAIN,
                ms(2026, 10, 20, 9, 10),
                serde_json::to_string(&json!({"type": "text", "text": "Legacy prompt"})).unwrap()
            ],
        )
        .unwrap();
    }
    with_env(Some(&home), None, |adapter| {
        let items = summaries(adapter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Legacy title");
        assert!(!items[0].archived);
        assert_eq!(items[0].started, Some(items[0].updated));
        assert_eq!(
            prompt_records(adapter, &items[0])
                .into_iter()
                .map(|prompt| prompt.text)
                .collect::<Vec<_>>(),
            vec!["Legacy prompt".to_string()]
        );
    });
}

#[test]
fn part_sequence_overrides_id_order_when_present() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("sequence-home");
    let db = home.join("codearts-data").join("opencode.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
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
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                sequence INTEGER,
                data TEXT NOT NULL
            );
            ",
        )
        .unwrap();
        let created = ms(2026, 10, 20, 9, 0);
        conn.execute(
            "INSERT INTO session (
                id, parent_id, directory, title, version, time_created, time_updated
            ) VALUES (?,?,?,?,?,?,?)",
            params![
                MAIN,
                None::<&str>,
                CWD_ALPHA,
                "Sequenced",
                VERSION,
                created,
                created
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES (?,?,?,?)",
            params![
                "msg_seq",
                MAIN,
                created,
                serde_json::to_string(&human(MODEL)).unwrap()
            ],
        )
        .unwrap();
        for (part_id, sequence, text_value) in [
            ("z_part", 1_i64, "first-by-sequence"),
            ("a_part", 2_i64, "second-by-sequence"),
        ] {
            conn.execute(
                "INSERT INTO part (
                    id, message_id, session_id, time_created, sequence, data
                ) VALUES (?,?,?,?,?,?)",
                params![
                    part_id,
                    "msg_seq",
                    MAIN,
                    created,
                    sequence,
                    serde_json::to_string(&json!({"type": "text", "text": text_value})).unwrap()
                ],
            )
            .unwrap();
        }
    }
    with_env(Some(&home), None, |adapter| {
        let items = summaries(adapter);
        assert_eq!(items.len(), 1);
        let prompts = prompt_records(adapter, &items[0]);
        assert_eq!(prompts.len(), 1);
        assert_eq!(prompts[0].text, "first-by-sequence\nsecond-by-sequence");
    });
}

#[test]
fn model_prefers_the_latest_assistant_then_the_earliest_user_choice() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("model-home");
    let db = home.join("codearts-data").join("opencode.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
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
                time_updated INTEGER NOT NULL
            );
            CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            CREATE TABLE part (
                id TEXT PRIMARY KEY,
                message_id TEXT NOT NULL,
                session_id TEXT NOT NULL,
                time_created INTEGER NOT NULL,
                data TEXT NOT NULL
            );
            ",
        )
        .unwrap();
        let insert_session = |raw_id: &str, updated: i64| {
            conn.execute(
                "INSERT INTO session (
                    id, parent_id, directory, title, version, time_created, time_updated
                ) VALUES (?,?,?,?,?,?,?)",
                params![
                    raw_id,
                    None::<&str>,
                    CWD_ALPHA,
                    raw_id,
                    VERSION,
                    updated,
                    updated
                ],
            )
            .unwrap();
        };
        let insert_message = |message_id: &str, raw_id: &str, created: i64, data: Value| {
            conn.execute(
                "INSERT INTO message (id, session_id, time_created, data) VALUES (?,?,?,?)",
                params![
                    message_id,
                    raw_id,
                    created,
                    serde_json::to_string(&data).unwrap()
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO part (id, message_id, session_id, time_created, data) VALUES (?,?,?,?,?)",
                params![
                    format!("{message_id}_p0"),
                    message_id,
                    raw_id,
                    created,
                    serde_json::to_string(&json!({"type": "text", "text": "Model probe."})).unwrap()
                ],
            )
            .unwrap();
        };
        insert_session(MAIN, ms(2026, 10, 20, 9, 0));
        insert_message(
            "m1",
            MAIN,
            ms(2026, 10, 20, 9, 1),
            json!({"role": "user", "model": {"modelID": "model-first"}}),
        );
        insert_message(
            "m2",
            MAIN,
            ms(2026, 10, 20, 9, 2),
            json!({"role": "assistant", "modelID": "old-model"}),
        );
        insert_message(
            "m3",
            MAIN,
            ms(2026, 10, 20, 9, 3),
            json!({"role": "assistant", "modelID": "new-model"}),
        );

        insert_session(PLAIN, ms(2026, 10, 20, 10, 0));
        insert_message(
            "p1",
            PLAIN,
            ms(2026, 10, 20, 10, 1),
            json!({"role": "user", "model": {"modelID": "model-first"}}),
        );
        insert_message(
            "p2",
            PLAIN,
            ms(2026, 10, 20, 10, 2),
            json!({"role": "user", "model": {"modelID": "model-later"}}),
        );
        insert_message(
            "p3",
            PLAIN,
            ms(2026, 10, 20, 10, 3),
            json!({"role": "assistant", "agent": "build"}),
        );
    }
    with_env(Some(&home), None, |adapter| {
        let items = summaries(adapter);
        assert_eq!(find_summary(&items, MAIN).model, "new-model");
        assert_eq!(find_summary(&items, PLAIN).model, "model-first");
    });
}
