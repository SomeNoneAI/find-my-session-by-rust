//! Synthetic Antigravity CLI stores. Identifiers, paths, and prompts are invented.

use super::{AntigravityCLIAdapter, CONFIG, HOME_ENV};
use crate::harnesses::antigravity::{
    AntigravityAdapter, HOME_ENV as DESKTOP_HOME_ENV, LEGACY_HOME_ENV,
};
use crate::harnesses::antigravity_family::{legacy_home_path, FamilyAdapter, FamilyConfig};
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness, ready_names, PLANNED};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::home_dir;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const MAIN: &str = "c11a2b01-1111-4a1b-8c1d-111111111111";
const FALLBACK: &str = "c11a2b02-2222-4b2c-9d2e-222222222222";
const ORPHAN: &str = "c11a2b03-3333-4c3d-9e4f-333333333333";
const METADATA: &str = "c11a2b04-4444-4d4e-8f5a-444444444444";
const DEEP: &str = "c11a2b05-5555-4e5f-9a6b-555555555555";
const ORPHAN_BRAIN: &str = "c11a2b99-9999-4c9d-9eaf-999999999999";
const DESKTOP_MAIN: &str = "a17e5a01-1111-4a1b-8c1d-111111111111";

const PROJECT: &str = "/Users/example/project-cli";
const PROJECT_DESKTOP: &str = "/Users/example/project-alpha";

const TITLE_MAIN: &str = "Command line rollout";
const TITLE_METADATA: &str = "CLI metadata session";
const PROMPT_MAIN: &str = "Plan the command line rollout. cli-main-needle";
const PROMPT_CONTINUE: &str = "继续";
const PROMPT_LAST: &str = "Verify the rollout checklist.";
const PROMPT_FALLBACK: &str = "Trace the scheduler retry loop.";
const PROMPT_DEEP: &str = "Review the CLI deep marker.";
const PROMPT_DESKTOP: &str = "Please refactor the desktop digest. antigravity-main-needle";

const NEEDLE_DEEP: &str = "cli-deep-only-needle";
const NEEDLE_DB_ONLY: &str = "cli-db-only-needle";
const NEEDLE_DB_DECOY: &str = "cli-db-decoy-needle";
const NEEDLE_SHORT: &str = "short-transcript-decoy-needle";
const NEEDLE_HISTORY: &str = "cli-history-decoy-needle";
const NEEDLE_PROTO: &str = "cli-proto-decoy-needle";
const NEEDLE_ORPHAN_BRAIN: &str = "CLI orphan brain conversation";
const NEEDLE_DESKTOP: &str = "antigravity-main-needle";

const READY_ORDER: &[&str] = &[
    "qoder-cn",
    "qoder",
    "codebuddy-cn",
    "kimi-code",
    "kiro",
    "zcode",
    "codearts-agent",
    "workbuddy",
    "workbuddy-cn",
    "codex",
    "deepseek",
    "claude-code",
    "cline",
    "grok-build",
    "antigravity",
    "antigravity-cli",
    "minimax-code",
    "cursor",
    "pi",
    "omp",
    "opencode",
    "gemini-cli",
    "qwen",
];

struct EnvGuard {
    cli: Option<String>,
    desktop: Option<String>,
    legacy: Option<String>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        restore(HOME_ENV, self.cli.as_deref());
        restore(DESKTOP_HOME_ENV, self.desktop.as_deref());
        restore(LEGACY_HOME_ENV, self.legacy.as_deref());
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
    crate::harnesses::antigravity_family::edition_env_lock()
}

fn capture_env() -> EnvGuard {
    EnvGuard {
        cli: std::env::var(HOME_ENV).ok(),
        desktop: std::env::var(DESKTOP_HOME_ENV).ok(),
        legacy: std::env::var(LEGACY_HOME_ENV).ok(),
    }
}

fn with_cli_home<T>(home: &Path, body: impl FnOnce() -> T) -> T {
    let _lock = env_lock();
    let previous = capture_env();
    set_env(HOME_ENV, &home.to_string_lossy());
    let value = body();
    drop(previous);
    value
}

fn with_both_homes<T>(cli: &Path, desktop: &Path, body: impl FnOnce() -> T) -> T {
    let _lock = env_lock();
    let previous = capture_env();
    set_env(HOME_ENV, &cli.to_string_lossy());
    set_env(DESKTOP_HOME_ENV, &desktop.to_string_lossy());
    unset_env(LEGACY_HOME_ENV);
    let value = body();
    drop(previous);
    value
}

fn adapter() -> AntigravityCLIAdapter {
    AntigravityCLIAdapter
}

fn stamp(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> String {
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:00+00:00")
}

fn iso(stamp: &str) -> DateTime<Utc> {
    crate::util::parse_timestamp_str(stamp).unwrap()
}

fn file_uri(path: &str) -> String {
    serde_json::to_string(&vec![format!("file://{path}")]).unwrap()
}

fn user(text: &str, when: &str) -> Value {
    json!({
        "type": "USER_INPUT",
        "source": "USER_EXPLICIT",
        "created_at": when,
        "content": format!("<USER_REQUEST>{text}</USER_REQUEST>"),
    })
}

fn planner(content: &str, when: &str, calls: Vec<Value>) -> Value {
    let mut record = json!({
        "type": "PLANNER_RESPONSE",
        "source": "MODEL",
        "created_at": when,
        "content": content,
        "thinking": "",
    });
    if !calls.is_empty() {
        record["tool_calls"] = Value::Array(calls);
    }
    record
}

fn tool(name: &str, args: Value) -> Value {
    json!({"name": name, "args": args})
}

fn generic(content: &str, when: &str) -> Value {
    json!({"type": "GENERIC", "created_at": when, "content": content})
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

fn transcript(home: &Path, session_id: &str, records: &[Value]) -> PathBuf {
    let path = home
        .join("brain")
        .join(session_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    write_jsonl(&path, records);
    path
}

fn conversation(home: &Path, session_id: &str, payload: &str) -> PathBuf {
    let path = home.join("conversations").join(format!("{session_id}.db"));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, payload).unwrap();
    path
}

struct Row<'a> {
    id: &'a str,
    title: &'a str,
    preview: &'a str,
    updated: &'a str,
    workspace: &'a str,
    project: &'a str,
}

fn create_summary_db(path: &Path) -> Connection {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "
        PRAGMA journal_mode=DELETE;
        CREATE TABLE conversation_summaries (
            conversation_id TEXT PRIMARY KEY,
            title TEXT,
            preview TEXT,
            last_modified_time TEXT,
            workspace_uris TEXT,
            nesting_depth INTEGER,
            parent_conversation_id TEXT,
            project_id TEXT
        );
        CREATE TABLE conversations_fts (
            conversation_id TEXT,
            archived TEXT
        );
        ",
    )
    .unwrap();
    conn
}

fn insert_summary(conn: &Connection, row: &Row<'_>) {
    conn.execute(
        "INSERT INTO conversation_summaries (
            conversation_id, title, preview, last_modified_time, workspace_uris,
            nesting_depth, parent_conversation_id, project_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, 0, '', ?6)",
        params![
            row.id,
            row.title,
            row.preview,
            row.updated,
            row.workspace,
            row.project
        ],
    )
    .unwrap();
}

fn build_home(root: &Path) -> PathBuf {
    let home = root.join("home");
    let workspace = file_uri(PROJECT);
    let updated_main = stamp(2026, 9, 3, 9, 10);
    let updated_fallback = stamp(2026, 9, 2, 9, 0);
    let updated_orphan = stamp(2026, 9, 4, 9, 0);
    let updated_metadata = stamp(2026, 8, 29, 9, 0);
    let updated_deep = stamp(2026, 8, 30, 9, 0);
    let conn = create_summary_db(&home.join("conversation_summaries.db"));
    let rows = [
        Row {
            id: MAIN,
            title: TITLE_MAIN,
            preview: TITLE_MAIN,
            updated: &updated_main,
            workspace: &workspace,
            project: "synthetic-project",
        },
        Row {
            id: FALLBACK,
            title: "",
            preview: "",
            updated: &updated_fallback,
            workspace: &workspace,
            project: "synthetic-project",
        },
        Row {
            id: ORPHAN,
            title: "CLI orphan summary",
            preview: "CLI orphan summary",
            updated: &updated_orphan,
            workspace: &workspace,
            project: "synthetic-project",
        },
        Row {
            id: METADATA,
            title: TITLE_METADATA,
            preview: TITLE_METADATA,
            updated: &updated_metadata,
            workspace: &workspace,
            project: "synthetic-project",
        },
        Row {
            id: DEEP,
            title: "CLI deep session",
            preview: "CLI deep session",
            updated: &updated_deep,
            workspace: &workspace,
            project: "synthetic-project",
        },
    ];
    for row in &rows {
        insert_summary(&conn, row);
    }
    // Present so a reader that honored archive rows would hide the main session.
    // The CLI adapter leaves `archive_source` off and must ignore this table.
    conn.execute(
        "INSERT INTO conversations_fts (conversation_id, archived) VALUES (?1, '1')",
        params![MAIN],
    )
    .unwrap();
    drop(conn);

    conversation(
        &home,
        MAIN,
        &format!("synthetic CLI conversation {MAIN} {NEEDLE_DB_DECOY}"),
    );
    conversation(
        &home,
        FALLBACK,
        &format!("synthetic CLI conversation {FALLBACK}"),
    );
    conversation(&home, DEEP, &format!("synthetic CLI conversation {DEEP}"));
    conversation(&home, METADATA, &format!("CLI fallback {NEEDLE_DB_ONLY}"));

    let rollout = format!("{PROJECT}/docs/rollout.md");
    transcript(
        &home,
        MAIN,
        &[
            user(PROMPT_MAIN, &stamp(2026, 9, 3, 8, 55)),
            planner(
                "Planning the rollout.",
                &stamp(2026, 9, 3, 8, 56),
                vec![tool(
                    "run_command",
                    json!({"CommandLine": "agy --version", "toolSummary": "Checked the CLI version"}),
                )],
            ),
            user(PROMPT_CONTINUE, &stamp(2026, 9, 3, 9, 0)),
            planner("继续执行。", &stamp(2026, 9, 3, 9, 1), vec![]),
            user(PROMPT_LAST, &stamp(2026, 9, 3, 9, 5)),
            planner(
                "Checklist verified.",
                &stamp(2026, 9, 3, 9, 6),
                vec![tool(
                    "write_to_file",
                    json!({"TargetFile": rollout, "toolSummary": "Wrote the rollout checklist"}),
                )],
            ),
            generic(
                &format!("Rollout trace: {NEEDLE_DEEP}"),
                &stamp(2026, 9, 3, 9, 9),
            ),
        ],
    );
    write_jsonl(
        &home
            .join("brain")
            .join(MAIN)
            .join(".system_generated/logs/transcript.jsonl"),
        &[user(NEEDLE_SHORT, &stamp(2026, 9, 3, 9, 7))],
    );
    transcript(
        &home,
        FALLBACK,
        &[
            user(PROMPT_FALLBACK, &stamp(2026, 9, 2, 8, 55)),
            planner("Retry loop traced.", &stamp(2026, 9, 2, 9, 0), vec![]),
        ],
    );
    transcript(
        &home,
        DEEP,
        &[
            user(PROMPT_DEEP, &stamp(2026, 8, 30, 8, 55)),
            planner("Deep marker found.", &stamp(2026, 8, 30, 9, 0), vec![]),
        ],
    );
    transcript(
        &home,
        ORPHAN_BRAIN,
        &[user(NEEDLE_ORPHAN_BRAIN, &stamp(2026, 9, 4, 10, 0))],
    );
    std::fs::write(
        home.join("history.jsonl"),
        format!("{{\"session\": \"{ORPHAN_BRAIN}\", \"note\": \"{NEEDLE_HISTORY}\"}}\n"),
    )
    .unwrap();
    std::fs::write(
        home.join("jetbox_summaries_proto.pb"),
        format!("synthetic proto {NEEDLE_PROTO}"),
    )
    .unwrap();
    home
}

fn build_desktop(root: &Path) -> PathBuf {
    let home = root.join("desktop");
    let workspace = file_uri(PROJECT_DESKTOP);
    let updated = stamp(2026, 9, 1, 10, 45);
    let conn = create_summary_db(&home.join("conversation_summaries.db"));
    insert_summary(
        &conn,
        &Row {
            id: DESKTOP_MAIN,
            title: "Desktop handoff",
            preview: "Desktop handoff",
            updated: &updated,
            workspace: &workspace,
            project: "synthetic-project",
        },
    );
    drop(conn);
    conversation(&home, DESKTOP_MAIN, "desktop conversation");
    transcript(
        &home,
        DESKTOP_MAIN,
        &[user(PROMPT_DESKTOP, &stamp(2026, 9, 1, 10, 5))],
    );
    home
}

fn listed() -> Vec<SessionSummary> {
    adapter()
        .iter_session_paths()
        .unwrap()
        .into_iter()
        .map(|path| adapter().summarize(&path).unwrap())
        .collect()
}

fn by_id(items: &[SessionSummary], id: &str) -> SessionSummary {
    items
        .iter()
        .find(|item| item.session_id == id)
        .unwrap()
        .clone()
}

fn prompts(summary: &SessionSummary) -> Vec<String> {
    adapter()
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

fn search_ids(query: &[&str], deep: bool, include_archived: bool) -> Vec<String> {
    let adapters = vec![Arc::new(AntigravityCLIAdapter) as Arc<dyn HarnessAdapter>];
    search_with(&adapters, query, deep, include_archived)
        .into_iter()
        .map(|(_harness, id)| id)
        .collect()
}

fn search_with(
    adapters: &[Arc<dyn HarnessAdapter>],
    query: &[&str],
    deep: bool,
    include_archived: bool,
) -> Vec<(String, String)> {
    let opts = SearchOptions {
        query: query.iter().map(|part| (*part).to_string()).collect(),
        deep,
        include_archived,
        limit: 0,
        ..SearchOptions::default()
    };
    search_sessions_with(adapters, &opts, None)
        .unwrap()
        .results
        .into_iter()
        .map(|item| (item.harness, item.session_id))
        .collect()
}

fn file_snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files = Vec::new();
    collect_files(root, root, &mut files);
    files.sort();
    files
}

fn collect_files(dir: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, root, out);
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            out.push((rel, std::fs::read(&path).unwrap()));
        }
    }
}

fn sidecar_names(root: &Path) -> Vec<String> {
    file_snapshot(root)
        .into_iter()
        .map(|(name, _bytes)| name)
        .filter(|name| {
            name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal")
        })
        .collect()
}

#[test]
fn registry_lists_cli_ready_with_agy_and_keeps_the_python_order() {
    assert_eq!(adapter().name(), "antigravity-cli");
    assert_eq!(adapter().aliases(), ["antigravity-cli", "agy"]);
    assert_eq!(adapter().variants(), "cli");
    assert_eq!(adapter().store_hint(), "~/.gemini/antigravity-cli");
    assert_eq!(HOME_ENV, "FMS_ANTIGRAVITY_CLI_HOME");
    assert!(legacy_home_path(CONFIG).is_none());

    assert_eq!(lookup_harness("agy").unwrap().name(), "antigravity-cli");
    assert_eq!(
        lookup_harness("antigravity-cli").unwrap().name(),
        "antigravity-cli"
    );
    assert_eq!(lookup_harness("antigravity").unwrap().name(), "antigravity");
    assert_eq!(ready_names(), READY_ORDER);
    assert_eq!(
        PLANNED.iter().map(|row| row.name).collect::<Vec<_>>(),
        vec!["cline-vscode"]
    );

    let rows = harness_rows();
    let cli: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "antigravity-cli")
        .collect();
    assert_eq!(cli.len(), 1);
    assert_eq!(cli[0]["status"], "ready");
    assert_eq!(cli[0]["variants"], "cli");
    assert_eq!(cli[0]["store"], "~/.gemini/antigravity-cli");
    assert_eq!(cli[0]["aliases"], "antigravity-cli, agy");
    let desktop: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "antigravity")
        .collect();
    assert_eq!(desktop.len(), 1);
    assert_eq!(desktop[0]["status"], "ready");
    assert!(rows
        .iter()
        .any(|row| row["name"] == "cline-vscode" && row["status"] == "planned"));
}

#[test]
fn home_defaults_to_the_cli_directory_and_ignores_the_desktop_override() {
    let _lock = env_lock();
    let previous = capture_env();
    let tmp = tempfile::TempDir::new().unwrap();
    let cli_override = tmp.path().join("cli-override");
    let desktop_override = tmp.path().join("desktop-override");

    unset_env(HOME_ENV);
    unset_env(DESKTOP_HOME_ENV);
    unset_env(LEGACY_HOME_ENV);
    assert_eq!(
        adapter().home(),
        home_dir().unwrap().join(".gemini/antigravity-cli")
    );
    assert_eq!(
        AntigravityAdapter.home(),
        home_dir().unwrap().join(".gemini/antigravity")
    );
    assert!(legacy_home_path(CONFIG).is_none());

    set_env(HOME_ENV, "");
    assert_eq!(
        adapter().home(),
        home_dir().unwrap().join(".gemini/antigravity-cli")
    );

    set_env(HOME_ENV, "~/fms-agy-unit");
    assert_eq!(adapter().home(), home_dir().unwrap().join("fms-agy-unit"));

    set_env(HOME_ENV, &cli_override.to_string_lossy());
    set_env(DESKTOP_HOME_ENV, &desktop_override.to_string_lossy());
    assert_eq!(adapter().home(), cli_override);
    assert_eq!(AntigravityAdapter.home(), desktop_override);
    assert_eq!(
        adapter().session_roots(),
        vec![cli_override.join("conversations")]
    );

    unset_env(HOME_ENV);
    assert_eq!(
        adapter().home(),
        home_dir().unwrap().join(".gemini/antigravity-cli")
    );
    assert_eq!(AntigravityAdapter.home(), desktop_override);
    drop(previous);
}

#[test]
fn lists_newest_first_with_prompt_titles_and_no_archive_state() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = build_home(tmp.path());
    with_cli_home(&home, || {
        let items = listed();
        let ids: Vec<&str> = items.iter().map(|item| item.session_id.as_str()).collect();
        assert_eq!(ids, vec![MAIN, FALLBACK, METADATA, DEEP]);
        for id in [ORPHAN, ORPHAN_BRAIN] {
            assert!(!ids.contains(&id), "{id} must not be listed");
        }
        assert!(items.iter().all(|item| !item.archived));
        assert!(items.iter().all(|item| item.entrypoint == "cli"));
        assert!(items.iter().all(|item| item.variants == "cli"));
        assert!(items.iter().all(|item| item.harness == "antigravity-cli"));

        let main = by_id(&items, MAIN);
        assert_eq!(main.title, TITLE_MAIN);
        assert_eq!(main.cwd, PROJECT);
        assert!(!main.archived);
        assert_eq!(main.updated, iso(&stamp(2026, 9, 3, 9, 10)));
        assert!(main.size_bytes > 0);
        assert_eq!(by_id(&items, FALLBACK).title, PROMPT_FALLBACK);
        assert_eq!(by_id(&items, METADATA).title, TITLE_METADATA);

        // The same database would archive the main session if this edition
        // read `conversations_fts`. The CLI config must not.
        let reading_archive = FamilyAdapter::new(FamilyConfig {
            archive_source: true,
            ..CONFIG
        });
        assert!(reading_archive.summarize(&main.path).unwrap().archived);
        assert!(!adapter().summarize(&main.path).unwrap().archived);
        assert!(reading_archive.summarize(&main.path).unwrap().archived);

        assert_eq!(
            search_ids(&[], false, false),
            vec![
                MAIN.to_string(),
                FALLBACK.to_string(),
                DEEP.to_string(),
                METADATA.to_string()
            ]
        );
        assert_eq!(
            search_ids(&[], false, true),
            vec![
                MAIN.to_string(),
                FALLBACK.to_string(),
                DEEP.to_string(),
                METADATA.to_string()
            ]
        );
        assert_eq!(
            search_ids(&[PROMPT_FALLBACK], false, false),
            vec![FALLBACK.to_string()]
        );
        assert!(adapter().find("c11a2b03").unwrap().is_empty());
        assert!(adapter().find("c11a2b99").unwrap().is_empty());
        assert_eq!(adapter().find("c11a2b02").unwrap().len(), 1);

        let main_db = home.join("conversations").join(format!("{MAIN}.db"));
        assert!(adapter().owns(&main_db));
        assert!(!adapter().owns(&home.join("history.jsonl")));
        assert!(!adapter().owns(&home.join("jetbox_summaries_proto.pb")));
        assert!(!adapter().owns(
            &home
                .join("brain")
                .join(MAIN)
                .join(".system_generated/logs/transcript_full.jsonl")
        ));
        assert!(!adapter().owns(
            &home
                .join("brain")
                .join(ORPHAN_BRAIN)
                .join(".system_generated/logs/transcript_full.jsonl")
        ));
    });
}

#[test]
fn full_transcript_beats_the_short_file_and_digest_keeps_tools_edits_and_prompts() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = build_home(tmp.path());
    assert!(home
        .join("brain")
        .join(MAIN)
        .join(".system_generated/logs/transcript_full.jsonl")
        .is_file());
    assert!(home
        .join("brain")
        .join(MAIN)
        .join(".system_generated/logs/transcript.jsonl")
        .is_file());
    with_cli_home(&home, || {
        let main = by_id(&listed(), MAIN);
        assert_eq!(
            prompts(&main),
            vec![PROMPT_MAIN, PROMPT_CONTINUE, PROMPT_LAST]
        );
        assert!(!adapter()
            .contains(&main, &[NEEDLE_SHORT.to_string()])
            .unwrap());
        assert!(!adapter()
            .contains(&main, &[NEEDLE_DB_DECOY.to_string()])
            .unwrap());
        assert!(adapter()
            .contains(&main, &[NEEDLE_DEEP.to_string()])
            .unwrap());
        assert!(adapter()
            .contains(&main, &["cli-main-needle".to_string()])
            .unwrap());

        let detail = adapter().load(&main).unwrap();
        assert_eq!(detail.summary.entrypoint, "cli");
        assert_eq!(detail.summary.variants, "cli");
        assert_eq!(detail.summary.title, TITLE_MAIN);
        assert_eq!(detail.summary.cwd, PROJECT);
        assert_eq!(detail.summary.first_prompt, PROMPT_MAIN);
        assert_eq!(detail.summary.last_prompt, PROMPT_LAST);
        assert_eq!(detail.summary.started, Some(iso(&stamp(2026, 9, 3, 8, 55))));
        assert_eq!(detail.summary.updated, iso(&stamp(2026, 9, 3, 9, 10)));
        assert_eq!(detail.summary.model, "");
        assert_eq!(detail.summary.branch, "");
        assert_eq!(detail.summary.version, "");
        assert!(!detail.summary.archived);
        assert_eq!(detail.turn_count, 3);
        assert_eq!(detail.compact_summary, "");
        assert!(detail.todos.is_empty());
        assert_eq!(detail.exchanges.len(), 3);
        assert_eq!(detail.exchanges[0].user_text, PROMPT_MAIN);
        assert_eq!(detail.exchanges[0].tools.len(), 1);
        assert_eq!(detail.exchanges[0].tools[0].name, "run_command");
        assert_eq!(
            detail.exchanges[0].tools[0].detail,
            "Checked the CLI version"
        );
        assert_eq!(detail.exchanges[1].user_text, PROMPT_CONTINUE);
        assert_eq!(detail.exchanges[1].assistant_texts, vec!["继续执行。"]);
        assert!(detail.exchanges[1].tools.is_empty());
        assert_eq!(detail.exchanges[2].user_text, PROMPT_LAST);
        assert_eq!(detail.exchanges[2].tools[0].name, "write_to_file");
        assert_eq!(
            detail.exchanges[2].tools[0].detail,
            "Wrote the rollout checklist"
        );
        let rollout = format!("{PROJECT}/docs/rollout.md");
        assert_eq!(
            detail
                .edited_files
                .iter()
                .map(|file| (file.path.as_str(), file.count))
                .collect::<Vec<_>>(),
            vec![(rollout.as_str(), 1)]
        );
        assert_eq!(detail.tool_counts.len(), 2);
        assert_eq!(detail.tool_counts.get("run_command").copied(), Some(1));
        assert_eq!(detail.tool_counts.get("write_to_file").copied(), Some(1));
        assert_eq!(
            detail
                .recent_tools
                .iter()
                .map(|tool| (tool.name.as_str(), tool.detail.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("run_command", "Checked the CLI version"),
                ("write_to_file", "Wrote the rollout checklist"),
            ]
        );
    });
}

#[test]
fn metadata_only_deep_search_reads_the_database_and_ignores_decoys() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = build_home(tmp.path());
    with_cli_home(&home, || {
        let metadata = by_id(&listed(), METADATA);
        assert_eq!(metadata.title, TITLE_METADATA);
        assert_eq!(metadata.cwd, PROJECT);
        assert_eq!(metadata.entrypoint, "cli");
        assert_eq!(metadata.variants, "cli");
        assert_eq!(metadata.first_prompt, "");
        assert_eq!(metadata.last_prompt, "");
        assert!(prompts(&metadata).is_empty());
        let detail = adapter().load(&metadata).unwrap();
        assert_eq!(detail.turn_count, 0);
        assert!(detail.exchanges.is_empty());
        assert!(detail.todos.is_empty());
        assert_eq!(detail.compact_summary, "");
        assert!(adapter()
            .contains(&metadata, &[NEEDLE_DB_ONLY.to_string()])
            .unwrap());

        let before = file_snapshot(&home);
        assert!(search_ids(&[NEEDLE_DEEP], false, false).is_empty());
        assert_eq!(
            search_ids(&[NEEDLE_DEEP], true, false),
            vec![MAIN.to_string()]
        );
        assert!(search_ids(&[NEEDLE_DB_ONLY], false, false).is_empty());
        assert_eq!(
            search_ids(&[NEEDLE_DB_ONLY], true, false),
            vec![METADATA.to_string()]
        );
        assert!(search_ids(&[NEEDLE_DB_DECOY], true, false).is_empty());
        assert!(search_ids(&[NEEDLE_SHORT], true, false).is_empty());
        assert!(search_ids(&[NEEDLE_HISTORY], true, false).is_empty());
        assert!(search_ids(&[NEEDLE_PROTO], true, false).is_empty());
        assert!(search_ids(&[NEEDLE_ORPHAN_BRAIN], true, false).is_empty());
        assert!(search_ids(&["CLI orphan summary"], true, false).is_empty());
        assert!(search_ids(&["cli-main-needle", NEEDLE_DB_ONLY], true, false).is_empty());
        assert_eq!(
            search_ids(&["cli-main-needle", NEEDLE_DEEP], true, false),
            vec![MAIN.to_string()]
        );
        assert_eq!(file_snapshot(&home), before);
        assert!(sidecar_names(&home).is_empty());
    });
}

#[test]
fn cli_store_stays_isolated_from_the_desktop_store() {
    let tmp = tempfile::TempDir::new().unwrap();
    let cli = build_home(tmp.path());
    let desktop = build_desktop(tmp.path());
    with_both_homes(&cli, &desktop, || {
        assert_eq!(adapter().home(), cli);
        assert_eq!(AntigravityAdapter.home(), desktop);
        assert_ne!(adapter().home(), AntigravityAdapter.home());

        let cli_ids: Vec<_> = listed()
            .into_iter()
            .map(|item| item.session_id)
            .collect::<Vec<_>>();
        assert!(!cli_ids.iter().any(|id| id == DESKTOP_MAIN));
        let desktop_ids: Vec<_> = AntigravityAdapter
            .iter_session_paths()
            .unwrap()
            .into_iter()
            .map(|path| AntigravityAdapter.summarize(&path).unwrap().session_id)
            .collect::<Vec<_>>();
        assert_eq!(desktop_ids, vec![DESKTOP_MAIN.to_string()]);
        assert!(!desktop_ids.iter().any(|id| id == MAIN));

        assert!(adapter().find("a17e5a01").unwrap().is_empty());
        assert!(AntigravityAdapter.find("c11a2b01").unwrap().is_empty());
        assert_eq!(adapter().find("c11a2b01").unwrap().len(), 1);
        assert_eq!(AntigravityAdapter.find("a17e5a01").unwrap().len(), 1);

        let both = vec![
            Arc::new(AntigravityCLIAdapter) as Arc<dyn HarnessAdapter>,
            Arc::new(AntigravityAdapter) as Arc<dyn HarnessAdapter>,
        ];
        assert_eq!(
            search_with(&both, &["cli-main-needle"], false, false),
            vec![("antigravity-cli".to_string(), MAIN.to_string())]
        );
        assert_eq!(
            search_with(&both, &[NEEDLE_DESKTOP], false, false),
            vec![("antigravity".to_string(), DESKTOP_MAIN.to_string())]
        );
        assert!(search_with(&both, &[NEEDLE_DEEP], false, false).is_empty());
        assert_eq!(
            search_with(
                &[Arc::new(AntigravityAdapter) as Arc<dyn HarnessAdapter>],
                &[NEEDLE_DEEP],
                true,
                false
            ),
            Vec::<(String, String)>::new()
        );
    });
}

#[test]
fn wal_without_shm_is_read_without_creating_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let id = "c11a2b60-1111-4a1b-8c1d-606060606060";
    let db = home.join("conversation_summaries.db");
    std::fs::create_dir_all(&home).unwrap();
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        conn.execute_batch(
            "
            CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                last_modified_time TEXT,
                workspace_uris TEXT,
                nesting_depth INTEGER,
                parent_conversation_id TEXT,
                project_id TEXT
            );
            ",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries (
                conversation_id, title, preview, last_modified_time, workspace_uris,
                nesting_depth, parent_conversation_id, project_id
            ) VALUES (?1, 'Wal title', 'Wal title', ?2, '[]', 0, '', 'synthetic-project')",
            params![id, stamp(2026, 9, 10, 1, 0)],
        )
        .unwrap();
        conn.execute_batch("PRAGMA wal_checkpoint(FULL);").unwrap();
    }
    let shm = PathBuf::from(format!("{}-shm", db.display()));
    let _ = std::fs::remove_file(&shm);
    conversation(&home, id, "wal conversation");
    let before = file_snapshot(&home);
    with_cli_home(&home, || {
        let items = listed();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Wal title");
        assert_eq!(items[0].entrypoint, "cli");
        assert!(!items[0].archived);
        let _detail = adapter().load(&items[0]).unwrap();
        assert!(adapter().contains(&items[0], &[String::new()]).unwrap());
    });
    assert_eq!(file_snapshot(&home), before);
    assert!(!shm.exists());
}
