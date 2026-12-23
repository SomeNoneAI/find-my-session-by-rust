//! Synthetic Antigravity stores. Identifiers, paths, and prompts are invented.

use super::{AntigravityAdapter, CONFIG, HOME_ENV, LEGACY_HOME_ENV};
use crate::harnesses::antigravity_family::{legacy_home_path, FamilyAdapter, FamilyConfig};
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary};
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::home_dir;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

const MAIN: &str = "a17e5a01-1111-4a1b-8c1d-111111111111";
const ARCHIVED: &str = "a17e5a02-2222-4b2c-9d2e-222222222222";
const NESTED: &str = "a17e5a03-3333-4c3d-9e4f-333333333333";
const MIGRATED: &str = "a17e5a04-4444-4d4e-8f5a-444444444444";
const ORPHAN: &str = "a17e5a05-5555-4e5f-9a6b-555555555555";
const METADATA: &str = "a17e5a06-6666-4f6a-8b7c-666666666666";
const DEEP: &str = "a17e5a07-7777-4a7b-9c8d-777777777777";
const IDE_ONLY: &str = "a17e5a08-8888-4b8c-8d9e-888888888888";
const ORPHAN_BRAIN: &str = "a17e5a09-9999-4c9d-9eaf-999999999999";
const PROMPT_TITLE: &str = "a17e5a10-aaaa-4a1b-8c1d-aaaaaaaaaaaa";
const PREVIEW_TITLE: &str = "a17e5a11-bbbb-4b2c-9d2e-bbbbbbbbbbbb";
const WINDOWS: &str = "a17e5a12-cccc-4c3d-9e4f-cccccccccccc";
const SOURCES: &str = "a17e5a13-dddd-4d4e-8f5a-dddddddddddd";
const PARENT_ONLY: &str = "a17e5a16-eeee-4e5f-9a6b-eeeeeeeeeeee";

const PROJECT_ALPHA: &str = "/Users/example/project-alpha";
const PROJECT_LEGACY: &str = "/Users/example/project-legacy";
const PROJECT_DEEP: &str = "/Users/example/project-deep";
const PROJECT_ARCHIVE: &str = "/Users/example/project-archive";

const TITLE_MAIN: &str = "Antigravity handoff digest";
const PROMPT_MAIN: &str =
    "Please refactor the Antigravity digest so the CLI stays bounded. antigravity-main-needle";
const PROMPT_TIGHTEN: &str = "Tighten the digest tests.";
const PROMPT_LAST: &str =
    "Please summarize the handoff digest and keep the output short enough for the CLI.";
const PROMPT_MIGRATED: &str = "Review the legacy IDE migration.";
const NEEDLE_DEEP: &str = "antigravity-deep-only-needle";
const NEEDLE_DB_ONLY: &str = "antigravity-db-only-needle";
const NEEDLE_DB_DECOY: &str = "antigravity-db-decoy-needle";
const NEEDLE_ARCHIVED: &str = "antigravity-archived-needle";
const NEEDLE_SUBAGENT: &str = "antigravity-subagent-needle";
const NEEDLE_SHORT: &str = "short-transcript-only-prompt";
const NEEDLE_TOOL: &str = "antigravity-tool-output-needle";

struct EnvGuard {
    home: Option<String>,
    legacy: Option<String>,
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        restore(HOME_ENV, self.home.as_deref());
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
        home: std::env::var(HOME_ENV).ok(),
        legacy: std::env::var(LEGACY_HOME_ENV).ok(),
    }
}

fn with_homes<T>(
    home: &Path,
    legacy: Option<&Path>,
    body: impl FnOnce(&AntigravityAdapter) -> T,
) -> T {
    let _lock = env_lock();
    let previous = capture_env();
    set_env(HOME_ENV, &home.to_string_lossy());
    match legacy {
        Some(path) => set_env(LEGACY_HOME_ENV, &path.to_string_lossy()),
        None => unset_env(LEGACY_HOME_ENV),
    }
    let value = body(&AntigravityAdapter);
    drop(previous);
    value
}

fn adapter() -> AntigravityAdapter {
    AntigravityAdapter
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

fn user(text: &str, when: &str, source: &str, extra: &str) -> Value {
    json!({
        "type": "USER_INPUT",
        "source": source,
        "created_at": when,
        "content": format!("<USER_REQUEST>{text}</USER_REQUEST>\n{extra}"),
    })
}

fn user_without_source(text: &str, when: &str) -> Value {
    json!({
        "type": "USER_INPUT",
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

fn checkpoint(content: &str, when: &str) -> Value {
    json!({"type": "CHECKPOINT", "created_at": when, "content": content})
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

#[allow(clippy::too_many_arguments)]
fn insert_summary(
    conn: &Connection,
    id: &str,
    title: &str,
    preview: &str,
    updated: &str,
    workspace: &str,
    depth: i64,
    parent: &str,
    project: &str,
) {
    conn.execute(
        "INSERT INTO conversation_summaries (
            conversation_id, title, preview, last_modified_time, workspace_uris,
            nesting_depth, parent_conversation_id, project_id
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![id, title, preview, updated, workspace, depth, parent, project],
    )
    .unwrap();
}

fn insert_fts(conn: &Connection, id: &str, archived: &str) {
    conn.execute(
        "INSERT INTO conversations_fts (conversation_id, archived) VALUES (?1, ?2)",
        params![id, archived],
    )
    .unwrap();
}

struct Stores {
    home: PathBuf,
    ide: PathBuf,
    main_db: PathBuf,
    nested_db: PathBuf,
}

fn build_store(root: &Path) -> Stores {
    let home = root.join("home");
    let ide = root.join("ide");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ide).unwrap();
    let conn = create_summary_db(&home.join("conversation_summaries.db"));
    let rows = [
        (
            MAIN,
            TITLE_MAIN,
            TITLE_MAIN,
            stamp(2026, 9, 1, 10, 45),
            file_uri(PROJECT_ALPHA),
            0,
            "",
            "synthetic-project",
        ),
        (
            ARCHIVED,
            "Archived migration notes",
            "Archived migration notes",
            stamp(2026, 8, 20, 9, 0),
            file_uri(PROJECT_LEGACY),
            0,
            "",
            "synthetic-project",
        ),
        (
            NESTED,
            "Teamwork worker",
            "Teamwork worker",
            stamp(2026, 9, 2, 8, 0),
            file_uri(PROJECT_ALPHA),
            1,
            MAIN,
            "synthetic-project",
        ),
        (
            MIGRATED,
            "Legacy IDE migration",
            "Legacy IDE migration",
            stamp(2026, 8, 28, 12, 0),
            file_uri(PROJECT_LEGACY),
            0,
            "",
            "",
        ),
        (
            ORPHAN,
            "Orphan summary session",
            "Orphan summary session",
            stamp(2026, 9, 5, 9, 0),
            file_uri(PROJECT_ALPHA),
            0,
            "",
            "synthetic-project",
        ),
        (
            METADATA,
            "Metadata only session",
            "Metadata only session",
            stamp(2026, 8, 15, 7, 0),
            file_uri(PROJECT_ARCHIVE),
            0,
            "",
            "synthetic-project",
        ),
        (
            DEEP,
            "Deep search session",
            "Deep search session",
            stamp(2026, 8, 25, 11, 0),
            file_uri(PROJECT_DEEP),
            0,
            "",
            "synthetic-project",
        ),
        (
            PROMPT_TITLE,
            "ok",
            "should not win",
            stamp(2026, 9, 6, 9, 0),
            "[]".to_string(),
            0,
            "",
            "synthetic-project",
        ),
        (
            PREVIEW_TITLE,
            "ok",
            "Preview becomes the title",
            stamp(2026, 9, 6, 8, 0),
            serde_json::to_string(&vec!["plain/relative"]).unwrap(),
            0,
            "",
            "synthetic-project",
        ),
        (
            WINDOWS,
            "Windows workspace",
            "Windows workspace",
            stamp(2026, 9, 6, 7, 0),
            serde_json::to_string(&vec![
                "file:///C:/Users/example/win%20proj",
                "file:///Users/example/second",
            ])
            .unwrap(),
            0,
            "",
            "synthetic-project",
        ),
        (
            SOURCES,
            "Source filter session",
            "Source filter session",
            stamp(2026, 9, 6, 6, 0),
            "[]".to_string(),
            0,
            "",
            "synthetic-project",
        ),
        (
            PARENT_ONLY,
            "Parent only child",
            "Parent only child",
            stamp(2026, 9, 6, 5, 0),
            "[]".to_string(),
            0,
            MAIN,
            "synthetic-project",
        ),
    ];
    for (id, title, preview, updated, workspace, depth, parent, project) in rows {
        insert_summary(
            &conn, id, title, preview, &updated, &workspace, depth, parent, project,
        );
    }
    insert_fts(&conn, MAIN, "0");
    insert_fts(&conn, ARCHIVED, "0");
    insert_fts(&conn, ARCHIVED, "1");
    insert_fts(&conn, NESTED, "0");
    insert_fts(&conn, MIGRATED, "0");
    drop(conn);

    let main_db = conversation(&home, MAIN, &format!("steps containing {NEEDLE_DB_DECOY}"));
    for id in [
        ARCHIVED,
        NESTED,
        MIGRATED,
        DEEP,
        PROMPT_TITLE,
        PREVIEW_TITLE,
        WINDOWS,
        SOURCES,
        PARENT_ONLY,
    ] {
        conversation(&home, id, &format!("synthetic conversation {id}"));
    }
    conversation(
        &home,
        METADATA,
        &format!("metadata fallback {NEEDLE_DB_ONLY}"),
    );

    transcript(&home, MAIN, &main_records());
    transcript(
        &home,
        ARCHIVED,
        &[
            user(
                "Archive the migration notes.",
                &stamp(2026, 8, 20, 8, 55),
                "USER_EXPLICIT",
                "",
            ),
            planner(
                &format!("Archived the migration notes. {NEEDLE_ARCHIVED}"),
                &stamp(2026, 8, 20, 9, 0),
                vec![],
            ),
        ],
    );
    transcript(
        &home,
        NESTED,
        &[user(
            "Nested worker task. antigravity-nested-needle.",
            &stamp(2026, 9, 2, 7, 55),
            "USER_EXPLICIT",
            "",
        )],
    );
    transcript(
        &home,
        DEEP,
        &[
            user(
                "Locate the deep Antigravity marker.",
                &stamp(2026, 8, 25, 10, 55),
                "USER_EXPLICIT",
                "",
            ),
            generic(
                &format!("Search index cache: {NEEDLE_DEEP}"),
                &stamp(2026, 8, 25, 11, 0),
            ),
        ],
    );
    transcript(
        &home,
        PROMPT_TITLE,
        &[
            user("继续", &stamp(2026, 9, 6, 8, 50), "USER_EXPLICIT", ""),
            user(
                "Ship the bounded digest",
                &stamp(2026, 9, 6, 9, 0),
                "USER_EXPLICIT",
                "",
            ),
        ],
    );
    transcript(
        &home,
        PREVIEW_TITLE,
        &[user("继续", &stamp(2026, 9, 6, 8, 0), "USER_EXPLICIT", "")],
    );
    transcript(
        &home,
        SOURCES,
        &[
            user(
                "Empty source still counts.",
                &stamp(2026, 9, 6, 6, 1),
                "",
                "",
            ),
            user_without_source("Missing source still counts.", &stamp(2026, 9, 6, 6, 2)),
            user(
                "System source must not count.",
                &stamp(2026, 9, 6, 6, 3),
                "SYSTEM",
                "",
            ),
        ],
    );
    transcript(
        &ide,
        MIGRATED,
        &[
            user(
                PROMPT_MIGRATED,
                &stamp(2026, 8, 28, 11, 55),
                "USER_EXPLICIT",
                "",
            ),
            planner(
                "The migration is complete.",
                &stamp(2026, 8, 28, 12, 0),
                vec![],
            ),
        ],
    );
    transcript(
        &ide,
        IDE_ONLY,
        &[user(
            "IDE-only conversation that must not be listed.",
            &stamp(2026, 9, 6, 9, 0),
            "USER_EXPLICIT",
            "",
        )],
    );
    conversation(
        &ide,
        IDE_ONLY,
        "IDE-only conversation antigravity-ide-only-needle",
    );
    transcript(
        &home,
        ORPHAN_BRAIN,
        &[user(
            "Orphan brain conversation. antigravity-orphan-brain-needle",
            &stamp(2026, 9, 4, 9, 0),
            "USER_EXPLICIT",
            "",
        )],
    );

    let logs = home.join("brain").join(MAIN).join(".system_generated/logs");
    write_jsonl(
        &logs.join("transcript.jsonl"),
        &[user(
            NEEDLE_SHORT,
            &stamp(2026, 9, 1, 11, 0),
            "USER_EXPLICIT",
            "",
        )],
    );
    write_jsonl(
        &logs.join("subagent_transcript.jsonl"),
        &[user(
            NEEDLE_SUBAGENT,
            &stamp(2026, 9, 1, 10, 30),
            "USER_EXPLICIT",
            "",
        )],
    );

    let nested_db = home.join("conversations").join(format!("{NESTED}.db"));
    Stores {
        home,
        ide,
        main_db,
        nested_db,
    }
}

fn main_records() -> Vec<Value> {
    let handoff = format!("{PROJECT_ALPHA}/src/handoff.py");
    let notes = format!("{PROJECT_ALPHA}/docs/handoff.md");
    vec![
        user(PROMPT_MAIN, &stamp(2026, 9, 1, 10, 5), "USER_EXPLICIT", ""),
        planner(
            "I'll inspect the handoff module first.",
            &stamp(2026, 9, 1, 10, 6),
            vec![tool(
                "view_file",
                json!({"AbsolutePath": handoff, "toolSummary": "Viewed the handoff module"}),
            )],
        ),
        generic(&format!("Step output: {NEEDLE_TOOL}"), &stamp(2026, 9, 1, 10, 7)),
        planner(
            "",
            &stamp(2026, 9, 1, 10, 8),
            vec![
                tool(
                    "write_to_file",
                    json!({"TargetFile": handoff, "toolSummary": "Wrote the handoff module"}),
                ),
                tool(
                    "replace_file_content",
                    json!({"TargetFile": handoff, "toolSummary": "Updated the digest limit"}),
                ),
            ],
        ),
        user("继续", &stamp(2026, 9, 1, 10, 12), "USER_EXPLICIT", ""),
        planner(
            "继续完善摘要。",
            &stamp(2026, 9, 1, 10, 13),
            vec![tool(
                "run_command",
                json!({"CommandLine": "python3 -m unittest", "toolSummary": "Ran the unit tests"}),
            )],
        ),
        user(
            &format!("{PROMPT_TIGHTEN} <SKILL>do not keep this skill</SKILL>"),
            &stamp(2026, 9, 1, 10, 20),
            "USER_EXPLICIT",
            "TRAILER-SHOULD-NOT-APPEAR\n<ADDITIONAL_METADATA>Opened src/handoff.py.</ADDITIONAL_METADATA>\n",
        ),
        planner(
            "Adding regression coverage.",
            &stamp(2026, 9, 1, 10, 21),
            vec![tool(
                "write_file",
                json!({"Path": notes, "toolSummary": "Wrote the handoff notes"}),
            )],
        ),
        user(
            PROMPT_LAST,
            &stamp(2026, 9, 1, 10, 40),
            "USER_EXPLICIT",
            "<USER_SETTINGS_CHANGE>{\"theme\": \"dark\"}</USER_SETTINGS_CHANGE>\n",
        ),
        planner(
            "The digest is bounded and ready.",
            &stamp(2026, 9, 1, 10, 41),
            vec![
                tool(
                    "edit_file",
                    json!({"Path": "src/digest.py", "toolSummary": "Tightened the digest tests"}),
                ),
                tool(
                    "grep_search",
                    json!({"Query": "handoff digest", "toolSummary": "Searched the digest references"}),
                ),
                tool(
                    "view_file",
                    json!({"AbsolutePath": notes, "toolSummary": "Viewed the handoff notes"}),
                ),
            ],
        ),
        checkpoint(
            "- [x] Old plan that must be replaced\n",
            &stamp(2026, 9, 1, 10, 42),
        ),
        checkpoint("## Notes\nNo checkboxes here.\n", &stamp(2026, 9, 1, 10, 43)),
        checkpoint(
            "- [x] Refactor the digest\n- [ ] Add   prompt paging\n* [X] Star item\n+ [ ] Plus item\n- not a checkbox\n- [~] ignored\n",
            &stamp(2026, 9, 1, 10, 44),
        ),
        user(
            "<USER_REQUEST>Synthetic system reminder that must not count.</USER_REQUEST>",
            &stamp(2026, 9, 1, 10, 44),
            "SYSTEM",
            "",
        ),
        json!({
            "type": "ERROR_MESSAGE",
            "created_at": stamp(2026, 9, 1, 10, 44),
            "content": "Synthetic warning that must not count.",
        }),
    ]
}

fn listed(adapter: &AntigravityAdapter) -> Vec<SessionSummary> {
    adapter
        .iter_session_paths()
        .unwrap()
        .into_iter()
        .map(|path| adapter.summarize(&path).unwrap())
        .collect()
}

fn by_id<'a>(items: &'a [SessionSummary], id: &str) -> &'a SessionSummary {
    items.iter().find(|item| item.session_id == id).unwrap()
}

fn prompts(adapter: &AntigravityAdapter, summary: &SessionSummary) -> Vec<String> {
    adapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

fn search(query: &[&str], deep: bool, include_archived: bool) -> Vec<String> {
    let adapters = vec![Arc::new(AntigravityAdapter) as Arc<dyn HarnessAdapter>];
    let opts = SearchOptions {
        query: query.iter().map(|part| (*part).to_string()).collect(),
        deep,
        include_archived,
        limit: 0,
        ..SearchOptions::default()
    };
    search_sessions_with(&adapters, &opts, None)
        .unwrap()
        .results
        .into_iter()
        .map(|item| item.session_id)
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

fn set_mtime(path: &Path, secs: u64) {
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn registry_lists_desktop_and_cli_ready_and_leaves_only_cline_vscode_planned() {
    assert_eq!(adapter().name(), "antigravity");
    assert_eq!(
        adapter().aliases(),
        ["antigravity", "antigravity-desktop", "antigravity-ide"]
    );
    assert_eq!(adapter().variants(), "desktop, ide");
    assert_eq!(adapter().store_hint(), "~/.gemini/antigravity");
    for alias in ["antigravity", "antigravity-desktop", "antigravity-ide"] {
        assert_eq!(lookup_harness(alias).unwrap().name(), "antigravity");
    }
    assert_eq!(
        lookup_harness("antigravity-cli").unwrap().name(),
        "antigravity-cli"
    );
    assert_eq!(lookup_harness("agy").unwrap().name(), "antigravity-cli");
    assert!(PLANNED.iter().all(|row| row.name != "antigravity"));
    assert!(PLANNED.iter().all(|row| row.name != "antigravity-cli"));
    assert_eq!(
        PLANNED.iter().map(|row| row.name).collect::<Vec<_>>(),
        vec!["cline-vscode"]
    );
    let rows = harness_rows();
    let desktop = rows
        .iter()
        .find(|row| row["name"] == "antigravity")
        .unwrap();
    assert_eq!(desktop["status"], "ready");
    assert_eq!(desktop["variants"], "desktop, ide");
    assert_eq!(desktop["store"], "~/.gemini/antigravity");
    assert_eq!(
        desktop["aliases"],
        "antigravity, antigravity-desktop, antigravity-ide"
    );
    let cli = rows
        .iter()
        .find(|row| row["name"] == "antigravity-cli")
        .unwrap();
    assert_eq!(cli["status"], "ready");
    assert_eq!(cli["variants"], "cli");
    assert_eq!(cli["store"], "~/.gemini/antigravity-cli");
    assert_eq!(cli["aliases"], "antigravity-cli, agy");
}

#[test]
fn home_defaults_and_legacy_override_does_not_follow_a_desktop_override() {
    let _lock = env_lock();
    let previous = capture_env();
    unset_env(HOME_ENV);
    unset_env(LEGACY_HOME_ENV);
    let expected = home_dir().unwrap().join(".gemini/antigravity");
    assert_eq!(adapter().home(), expected);
    assert_eq!(
        legacy_home_path(CONFIG),
        Some(home_dir().unwrap().join(".gemini/antigravity-ide"))
    );

    let tmp = tempfile::TempDir::new().unwrap();
    set_env(HOME_ENV, &tmp.path().to_string_lossy());
    unset_env(LEGACY_HOME_ENV);
    assert!(legacy_home_path(CONFIG).is_none());
    assert_eq!(adapter().home(), tmp.path());
    drop(previous);
}

#[test]
fn lists_desktop_and_migrated_sessions_and_filters_the_rest() {
    let tmp = tempfile::TempDir::new().unwrap();
    let stores = build_store(tmp.path());
    with_homes(&stores.home, Some(&stores.ide), |adapter| {
        assert_eq!(
            adapter.session_roots(),
            vec![stores.home.join("conversations")]
        );
        let items = listed(adapter);
        let ids: Vec<&str> = items.iter().map(|item| item.session_id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                MAIN,
                ARCHIVED,
                MIGRATED,
                METADATA,
                DEEP,
                PROMPT_TITLE,
                PREVIEW_TITLE,
                WINDOWS,
                SOURCES,
            ]
        );
        for id in [NESTED, ORPHAN, IDE_ONLY, ORPHAN_BRAIN, PARENT_ONLY] {
            assert!(!ids.contains(&id), "{id} must not be listed");
        }
        assert!(adapter.owns(&stores.main_db));
        assert!(!adapter.owns(
            &stores
                .home
                .join("brain")
                .join(MAIN)
                .join(".system_generated/logs/transcript_full.jsonl")
        ));
        assert!(!adapter.owns(
            &stores
                .ide
                .join("conversations")
                .join(format!("{IDE_ONLY}.db"))
        ));

        let nested = adapter.summarize(&stores.nested_db).unwrap();
        assert_eq!(nested.session_id, NESTED);
        assert_eq!(
            prompts(adapter, &nested),
            vec!["Nested worker task. antigravity-nested-needle."]
        );

        let main = by_id(&items, MAIN);
        assert_eq!(main.entrypoint, "desktop");
        assert_eq!(main.variants, "desktop");
        assert_eq!(main.cwd, PROJECT_ALPHA);
        assert!(!main.archived);
        assert_eq!(main.updated, iso(&stamp(2026, 9, 1, 10, 45)));
        assert!(main.size_bytes > 0);

        let migrated = by_id(&items, MIGRATED);
        assert_eq!(migrated.entrypoint, "ide");
        assert_eq!(migrated.variants, "ide");
        assert_eq!(migrated.cwd, PROJECT_LEGACY);
        assert_eq!(migrated.first_prompt, PROMPT_MIGRATED);
        assert_eq!(prompts(adapter, migrated), vec![PROMPT_MIGRATED]);

        assert!(by_id(&items, ARCHIVED).archived);
        assert_eq!(by_id(&items, WINDOWS).cwd, "C:/Users/example/win proj");
        assert_eq!(by_id(&items, PREVIEW_TITLE).cwd, "plain/relative");
        assert_eq!(by_id(&items, PROMPT_TITLE).title, "Ship the bounded digest");
        assert_eq!(
            by_id(&items, PREVIEW_TITLE).title,
            "Preview becomes the title"
        );
        assert_eq!(
            prompts(adapter, by_id(&items, SOURCES)),
            vec!["Empty source still counts.", "Missing source still counts."]
        );
    });
}

#[test]
fn full_transcript_beats_the_short_file_and_digest_keeps_tools_todos_and_edits() {
    let tmp = tempfile::TempDir::new().unwrap();
    let stores = build_store(tmp.path());
    with_homes(&stores.home, Some(&stores.ide), |adapter| {
        let items = listed(adapter);
        let main = by_id(&items, MAIN).clone();
        let texts = prompts(adapter, &main);
        assert_eq!(
            texts,
            vec![PROMPT_MAIN, "继续", PROMPT_TIGHTEN, PROMPT_LAST]
        );
        for text in &texts {
            assert!(!text.contains("TRAILER-SHOULD-NOT-APPEAR"));
            assert!(!text.contains("<SKILL>"));
            assert!(!text.contains("ADDITIONAL_METADATA"));
            assert!(!text.contains("USER_SETTINGS_CHANGE"));
            assert!(!text.contains("Synthetic system reminder"));
        }
        assert!(!adapter
            .contains(&main, &[NEEDLE_SHORT.to_string()])
            .unwrap());
        assert!(!adapter
            .contains(&main, &[NEEDLE_SUBAGENT.to_string()])
            .unwrap());
        assert!(!adapter
            .contains(&main, &[NEEDLE_DB_DECOY.to_string()])
            .unwrap());
        assert!(adapter.contains(&main, &[NEEDLE_TOOL.to_string()]).unwrap());
        assert!(adapter
            .contains(&main, &["antigravity-main-needle".to_string()])
            .unwrap());

        let detail = adapter.load(&main).unwrap();
        assert_eq!(detail.turn_count, 4);
        assert_eq!(detail.compact_summary, "");
        assert_eq!(detail.summary.first_prompt, PROMPT_MAIN);
        assert_eq!(detail.summary.last_prompt, PROMPT_LAST);
        assert_eq!(detail.summary.started, Some(iso(&stamp(2026, 9, 1, 10, 5))));
        assert_eq!(detail.summary.updated, iso(&stamp(2026, 9, 1, 10, 45)));
        assert_eq!(
            detail
                .todos
                .iter()
                .map(|todo| (todo.subject.as_str(), todo.status.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("Refactor the digest", "completed"),
                ("Add prompt paging", "pending"),
                ("Star item", "completed"),
                ("Plus item", "pending"),
            ]
        );
        assert!(detail.todos.iter().all(|todo| todo.id.is_none()));
        assert_eq!(
            detail
                .edited_files
                .iter()
                .map(|file| (file.path.as_str(), file.count))
                .collect::<Vec<_>>(),
            vec![
                (format!("{PROJECT_ALPHA}/src/handoff.py").as_str(), 2),
                (format!("{PROJECT_ALPHA}/docs/handoff.md").as_str(), 1),
                (format!("{PROJECT_ALPHA}/src/digest.py").as_str(), 1),
            ]
        );
        assert_eq!(detail.tool_counts.get("view_file").copied(), Some(2));
        assert_eq!(detail.tool_counts.get("edit_file").copied(), Some(1));
        assert_eq!(detail.tool_counts.get("run_command").copied(), Some(1));
        let run = detail
            .recent_tools
            .iter()
            .find(|tool| tool.name == "run_command")
            .unwrap();
        assert_eq!(run.detail, "Ran the unit tests");
        assert_eq!(detail.exchanges.len(), 4);
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec!["I'll inspect the handoff module first."]
        );
        assert_eq!(detail.exchanges[0].tools.len(), 3);
        assert_eq!(detail.exchanges[3].tools.len(), 3);
        assert_eq!(detail.exchanges[3].tools[0].name, "edit_file");
        assert_eq!(
            detail.exchanges[3].tools[0].detail,
            "Tightened the digest tests"
        );
    });
}

#[test]
fn metadata_only_deep_search_reads_the_database_and_a_transcript_hides_its_decoy() {
    let tmp = tempfile::TempDir::new().unwrap();
    let stores = build_store(tmp.path());
    with_homes(&stores.home, Some(&stores.ide), |adapter| {
        let items = listed(adapter);
        let metadata = by_id(&items, METADATA);
        assert_eq!(metadata.first_prompt, "");
        assert_eq!(metadata.last_prompt, "");
        assert_eq!(metadata.entrypoint, "desktop");
        assert_eq!(metadata.variants, "desktop");
        let detail = adapter.load(metadata).unwrap();
        assert_eq!(detail.turn_count, 0);
        assert!(detail.todos.is_empty());
        assert!(detail.exchanges.is_empty());
        assert!(adapter
            .contains(metadata, &[NEEDLE_DB_ONLY.to_string()])
            .unwrap());

        let before = file_snapshot(&stores.home);
        assert_eq!(
            search(&["antigravity-main-needle"], false, false),
            vec![MAIN.to_string()]
        );
        assert!(search(&[NEEDLE_DEEP], false, false).is_empty());
        assert_eq!(search(&[NEEDLE_DEEP], true, false), vec![DEEP.to_string()]);
        assert_eq!(
            search(&[NEEDLE_DB_ONLY], true, false),
            vec![METADATA.to_string()]
        );
        assert!(search(&[NEEDLE_DB_DECOY], true, false).is_empty());
        assert!(search(&[NEEDLE_SHORT], true, false).is_empty());
        assert!(search(&[NEEDLE_SUBAGENT], true, false).is_empty());
        assert!(search(&["antigravity-nested-needle"], true, false).is_empty());
        assert!(search(&["antigravity-orphan-brain-needle"], true, false).is_empty());
        assert!(search(&["antigravity-ide-only-needle"], true, false).is_empty());
        assert!(search(&[NEEDLE_ARCHIVED], true, false).is_empty());
        assert_eq!(
            search(&[NEEDLE_ARCHIVED], true, true),
            vec![ARCHIVED.to_string()]
        );
        assert!(search(&["antigravity-main-needle", NEEDLE_DEEP], true, false).is_empty());
        assert_eq!(file_snapshot(&stores.home), before);
        assert_eq!(file_snapshot(&stores.ide), file_snapshot(&stores.ide));
    });
}

#[test]
fn scan_ignores_invalid_utf8_and_keeps_a_needle_that_crosses_a_chunk() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let session = "a17e5a20-1111-4a1b-8c1d-202020202020";
    conversation(&home, session, "db-decoy-should-miss");
    let path = home
        .join("brain")
        .join(session)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut raw = b"visible-needle anti".to_vec();
    raw.push(0xff);
    raw.extend_from_slice(b"gravity-scan-needle");
    let chunk = 4 * 1024 * 1024;
    let mut wide = b"early-only-needle".to_vec();
    wide.resize(chunk - 10, b'x');
    wide.extend_from_slice(b"boundary-span-needle");
    wide.extend_from_slice(b"tail-only-needle");
    // Two sessions: one for UTF-8, one for the chunk boundary.
    std::fs::write(&path, raw).unwrap();
    let wide_id = "a17e5a21-2222-4b2c-9d2e-212121212121";
    conversation(&home, wide_id, "unused");
    let wide_path = home
        .join("brain")
        .join(wide_id)
        .join(".system_generated/logs/transcript_full.jsonl");
    std::fs::create_dir_all(wide_path.parent().unwrap()).unwrap();
    std::fs::write(&wide_path, wide).unwrap();

    with_homes(&home, None, |adapter| {
        let items = listed(adapter);
        let utf8 = by_id(&items, session);
        assert!(adapter
            .contains(utf8, &["antigravity-scan-needle".to_string()])
            .unwrap());
        assert!(adapter
            .contains(utf8, &["visible-needle".to_string()])
            .unwrap());
        assert!(!adapter
            .contains(utf8, &["db-decoy-should-miss".to_string()])
            .unwrap());
        let wide = by_id(&items, wide_id);
        assert!(adapter
            .contains(wide, &["early-only-needle".to_string()])
            .unwrap());
        assert!(adapter
            .contains(wide, &["boundary-span-needle".to_string()])
            .unwrap());
        assert!(adapter
            .contains(wide, &["tail-only-needle".to_string()])
            .unwrap());
    });
}

#[test]
fn load_keeps_the_newest_exchanges_and_the_latest_tools() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let turns = "a17e5a30-1111-4a1b-8c1d-303030303030";
    let tools = "a17e5a31-2222-4b2c-9d2e-313131313131";
    conversation(&home, turns, "turns");
    conversation(&home, tools, "tools");
    let mut records = Vec::new();
    for index in 0..51 {
        records.push(user(
            &format!("turn-{index}"),
            &stamp(2026, 9, 7, 1, 0),
            "USER_EXPLICIT",
            "",
        ));
    }
    transcript(&home, turns, &records);
    let mut calls = Vec::new();
    for index in 0..9 {
        calls.push(tool(
            &format!("tool-{index}"),
            json!({"toolSummary": format!("did {index}")}),
        ));
    }
    transcript(
        &home,
        tools,
        &[
            user(
                "cap the digest",
                &stamp(2026, 9, 7, 2, 0),
                "USER_EXPLICIT",
                "",
            ),
            planner("assistant-1", &stamp(2026, 9, 7, 2, 1), vec![]),
            planner("assistant-2", &stamp(2026, 9, 7, 2, 2), vec![]),
            planner("assistant-3", &stamp(2026, 9, 7, 2, 3), vec![]),
            planner("assistant-4", &stamp(2026, 9, 7, 2, 4), calls),
        ],
    );
    with_homes(&home, None, |adapter| {
        let items = listed(adapter);
        let turn_detail = adapter.load(by_id(&items, turns)).unwrap();
        assert_eq!(turn_detail.turn_count, 51);
        assert_eq!(turn_detail.exchanges.len(), 50);
        assert_eq!(turn_detail.exchanges[0].user_text, "turn-1");
        assert_eq!(turn_detail.exchanges[49].user_text, "turn-50");

        let tool_detail = adapter.load(by_id(&items, tools)).unwrap();
        assert_eq!(
            tool_detail.exchanges[0].assistant_texts,
            vec!["assistant-2", "assistant-3", "assistant-4"]
        );
        assert_eq!(tool_detail.exchanges[0].tools.len(), 8);
        assert_eq!(tool_detail.exchanges[0].tools[0].name, "tool-1");
        assert_eq!(tool_detail.exchanges[0].tools[7].name, "tool-8");
        assert_eq!(tool_detail.tool_counts.len(), 9);
        assert_eq!(tool_detail.tool_counts.get("tool-0").copied(), Some(1));
        assert_eq!(tool_detail.recent_tools.len(), 9);
    });
}

#[test]
fn missing_columns_and_a_garbage_summary_db_still_list_the_conversation() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let id = "a17e5a40-1111-4a1b-8c1d-404040404040";
    conversation(&home, id, "older-schema");
    transcript(
        &home,
        id,
        &[user(
            "Title comes from the prompt",
            &stamp(2026, 9, 8, 1, 0),
            "USER_EXPLICIT",
            "",
        )],
    );
    let db = home.join("conversation_summaries.db");
    {
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "
            PRAGMA journal_mode=DELETE;
            CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT
            );
            INSERT INTO conversation_summaries (conversation_id, title)
            VALUES ('a17e5a40-1111-4a1b-8c1d-404040404040', 'Older schema title');
            ",
        )
        .unwrap();
    }
    with_homes(&home, None, |adapter| {
        let items = listed(adapter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Older schema title");
        assert_eq!(items[0].cwd, "");
        assert_eq!(items[0].entrypoint, "desktop");
        assert!(!items[0].archived);
        assert_eq!(items[0].first_prompt, "Title comes from the prompt");
    });

    std::fs::write(&db, b"this is not a sqlite database").unwrap();
    with_homes(&home, None, |adapter| {
        let items = listed(adapter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Title comes from the prompt");
        assert!(!items[0].archived);
    });
}

#[test]
fn snapshot_cache_is_keyed_by_path_and_archive_flag_and_expires() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home_a = tmp.path().join("a");
    let home_b = tmp.path().join("b");
    let id = "a17e5a50-1111-4a1b-8c1d-505050505050";
    for (home, archived) in [(&home_a, "1"), (&home_b, "0")] {
        let db = home.join("conversation_summaries.db");
        let conn = create_summary_db(&db);
        insert_summary(
            &conn,
            id,
            "Cached title",
            "Cached title",
            &stamp(2026, 9, 9, 1, 0),
            "[]",
            0,
            "",
            "synthetic-project",
        );
        insert_fts(&conn, id, archived);
        drop(conn);
        conversation(home, id, "cache-body");
        set_mtime(&db, 1_700_000_000);
    }
    let db_a = home_a.join("conversation_summaries.db");
    let db_b = home_b.join("conversation_summaries.db");
    assert_eq!(
        std::fs::metadata(&db_a).unwrap().len(),
        std::fs::metadata(&db_b).unwrap().len(),
        "same-size databases are the case a path-less cache would confuse"
    );

    with_homes(&home_a, None, |adapter| {
        let session = home_a.join("conversations").join(format!("{id}.db"));
        assert!(adapter.summarize(&session).unwrap().archived);
    });
    with_homes(&home_b, None, |adapter| {
        let session = home_b.join("conversations").join(format!("{id}.db"));
        assert!(!adapter.summarize(&session).unwrap().archived);
    });
    with_homes(&home_a, None, |adapter| {
        let session = home_a.join("conversations").join(format!("{id}.db"));
        assert!(adapter.summarize(&session).unwrap().archived);
        assert_eq!(adapter.summarize(&session).unwrap().title, "Cached title");

        let off = FamilyAdapter::new(FamilyConfig {
            archive_source: false,
            ..CONFIG
        });
        assert!(!off.summarize(&session).unwrap().archived);
        assert!(adapter.summarize(&session).unwrap().archived);
        assert!(!off.summarize(&session).unwrap().archived);

        let conn = Connection::open(&db_a).unwrap();
        conn.execute(
            "UPDATE conversation_summaries SET title = ?1 WHERE conversation_id = ?2",
            params!["Refreshed title", id],
        )
        .unwrap();
        drop(conn);
        set_mtime(&db_a, 1_700_000_050);
        assert_eq!(
            adapter.summarize(&session).unwrap().title,
            "Refreshed title"
        );
        assert!(adapter.summarize(&session).unwrap().archived);
    });
}

#[test]
fn wal_without_shm_is_read_without_creating_files() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let id = "a17e5a60-1111-4a1b-8c1d-606060606060";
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
    with_homes(&home, None, |adapter| {
        let items = listed(adapter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Wal title");
        let _ = adapter.load(&items[0]).unwrap();
        assert!(adapter.contains(&items[0], &[String::new()]).unwrap());
    });
    assert_eq!(file_snapshot(&home), before);
    assert!(!shm.exists());
    for suffix in ["-wal", "-shm", "-journal"] {
        let created = before.iter().any(|(name, _)| name.ends_with(suffix));
        let still = file_snapshot(&home)
            .iter()
            .any(|(name, _)| name.ends_with(suffix));
        assert_eq!(created, still, "{suffix}");
    }
}

#[test]
fn empty_store_lists_nothing() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let ide = tmp.path().join("ide");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&ide).unwrap();
    with_homes(&home, Some(&ide), |adapter| {
        assert!(adapter.iter_session_paths().unwrap().is_empty());
        assert!(search(&[], false, true).is_empty());
    });
}

#[test]
fn prompts_keep_timestamps_from_the_full_transcript() {
    let tmp = tempfile::TempDir::new().unwrap();
    let stores = build_store(tmp.path());
    with_homes(&stores.home, Some(&stores.ide), |adapter| {
        let main = by_id(&listed(adapter), MAIN).clone();
        let found: Vec<_> = adapter.iter_prompts(&main).unwrap().collect();
        assert_eq!(found[0].timestamp, Some(iso(&stamp(2026, 9, 1, 10, 5))));
        assert_eq!(found[3].timestamp, Some(iso(&stamp(2026, 9, 1, 10, 40))));
        let detail: SessionDetail = adapter.load(&main).unwrap();
        assert_eq!(detail.summary.branch, "");
        assert_eq!(detail.summary.model, "");
        assert_eq!(detail.summary.version, "");
    });
}

#[test]
fn live_scan_respects_summary_idle_gate_and_step_permissions() {
    use crate::live::{LivePhase, LiveScanOptions, LiveSignalKind};

    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("ag-home");
    std::fs::create_dir_all(home.join("conversations")).unwrap();

    let idle_id = "11111111-1111-4111-8111-111111111111";
    let perm_id = "22222222-2222-4222-8222-222222222222";

    // Create transcript for idle session containing stale "需要你确认" text
    let idle_tx = home
        .join("brain")
        .join(idle_id)
        .join(".system_generated/logs/transcript.jsonl");
    std::fs::create_dir_all(idle_tx.parent().unwrap()).unwrap();
    std::fs::write(
        &idle_tx,
        json!({"kind": "PLANNER_RESPONSE", "text": "需要你确认是否继续"}).to_string() + "\n",
    )
    .unwrap();

    // Create per-conversation DB for perm_id with non-empty permissions blob
    {
        let conn =
            Connection::open(home.join("conversations").join(format!("{perm_id}.db"))).unwrap();
        conn.execute("CREATE TABLE parent_references (id TEXT)", [])
            .unwrap();
        conn.execute(
            "CREATE TABLE steps (idx INTEGER, step_type INTEGER, status INTEGER, permissions BLOB, error_details BLOB)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO steps VALUES (1, 5, 1, X'0102', NULL)", [])
            .unwrap();
    }

    // Create conversation_summaries.db
    {
        let conn = Connection::open(home.join("conversation_summaries.db")).unwrap();
        conn.execute(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT,
                preview TEXT,
                step_count INTEGER,
                last_modified_time TEXT,
                workspace_uris TEXT,
                status TEXT,
                not_fully_idle INTEGER,
                killed INTEGER,
                parent_conversation_id TEXT,
                nesting_depth INTEGER,
                app_data_dir TEXT
            )",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                idle_id,
                "Idle session",
                "All done",
                4i64,
                "2026-12-20 10:00:00+00:00",
                "[\"file:///Users/example/my%20app\"]",
                "CASCADE_RUN_STATUS_IDLE",
                0i64,
                0i64,
                "",
                0i64,
                "antigravity"
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                perm_id,
                "Needs approval",
                "Waiting",
                1i64,
                "2026-12-20 10:05:00+00:00",
                "[\"file:///Users/example/other\"]",
                "CASCADE_RUN_STATUS_RUNNING",
                1i64,
                0i64,
                "",
                0i64,
                "antigravity"
            ],
        )
        .unwrap();
    }

    with_homes(&home, None, |adapter| {
        let sessions = adapter.live_scan(&LiveScanOptions::default()).unwrap();
        assert_eq!(sessions.len(), 2);

        let idle = sessions.iter().find(|s| s.session_id == idle_id).unwrap();
        assert_eq!(idle.phase, LivePhase::Done);
        assert!(!idle.has_pending_approval);
        assert_eq!(idle.cwd, "/Users/example/my app");

        let perm = sessions.iter().find(|s| s.session_id == perm_id).unwrap();
        assert_eq!(perm.phase, LivePhase::Waiting);
        assert!(perm.has_pending_approval);
        assert_eq!(perm.signal.kind, LiveSignalKind::Approval);
    });
}
