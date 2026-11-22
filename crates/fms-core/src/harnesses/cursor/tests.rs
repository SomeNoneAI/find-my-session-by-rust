use super::loader::{SUMMARY_FULL_READ_MAX, SUMMARY_HEAD_RECORDS, SUMMARY_TAIL_BYTES};
use super::parser::{
    choose_title, extract_user_query, is_generic_prompt, is_generic_title, parse_cursor_timestamp,
    strip_think,
};
use super::store::{encode_project_dir, uri_to_path, APP_DB_ENV, HOME_ENV, WORKSPACE_ENV};
use super::CursorAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{doctor_with, search_sessions_with, SearchOptions};
use crate::util::to_iso;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const MAIN: &str = "f1c00001-1111-4a1b-8c1d-111111111111";
const PLAIN: &str = "f1c00002-2222-4b2c-9d2e-222222222222";
const ARCHIVED: &str = "f1c00003-3333-4c3d-9e4f-333333333333";
const ERROR: &str = "f1c00004-4444-4d4e-8f5a-444444444444";
const EMPTY: &str = "f1c00005-5555-4e5f-9a6b-555555555555";
const JSON_ID: &str = "f1c00006-6666-4f6a-8b7c-666666666666";
const SUB: &str = "f1c00007-7777-4a7b-9c8d-777777777777";
const DECOY: &str = "f1c00008-8888-4b8c-8d9e-888888888888";

const ALPHA: &str = "/Users/example/project-alpha";
const BETA: &str = "/Users/example/project-beta";
const GAMMA: &str = "/Users/example/project-gamma";
const SLUG_ALPHA: &str = "Users-example-project-alpha";
const SLUG_BETA: &str = "Users-example-project-beta";
const SLUG_GAMMA: &str = "Users-example-project-gamma";

const TITLE_MAIN: &str = "Bound the handoff digest for the Cursor CLI";
const TITLE_ARCHIVED: &str = "Archived Cursor conversation";
const PROMPTS_MAIN: [&str; 4] = [
    "Refactor the handoff digest so the CLI stays bounded. cursor-main-needle",
    "继续",
    "Ship the compact summary fallback.",
    "Tighten the digest tests.",
];
const PROMPT_PLAIN: &str = "Investigate the migration drift in project gamma.";
const PROMPT_ARCHIVED: &str = "Archived request that must stay hidden by default.";
const PROMPT_JSON: &str = "Document the Cursor store.";
const OVERVIEW: &str = "Summary of the conversation so far:\nThe user asked to bound the handoff digest for the Cursor adapter.";
const API_ERROR: &str = "API error: quota exceeded for this plan.";
const TURN_ERROR: &str = "Named models unavailable Free plans can only use Auto.";
const DEEP: &str = "cursor-deep-only-needle";
const INJECTED: &str = "cursor-injected-needle";

struct PreviousEnv {
    home: Option<String>,
    app_db: Option<String>,
    workspace: Option<String>,
}

struct RestoreEnv {
    previous: PreviousEnv,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        restore(HOME_ENV, &self.previous.home);
        restore(APP_DB_ENV, &self.previous.app_db);
        restore(WORKSPACE_ENV, &self.previous.workspace);
    }
}

fn restore(key: &str, value: &Option<String>) {
    match value {
        Some(value) => set_env(key, value),
        None => unset_env(key),
    }
}

fn set_env(key: &str, value: &str) {
    // SAFETY: `ENV_LOCK` serializes every test that reads or writes Cursor paths.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    // SAFETY: `ENV_LOCK` serializes every test that reads or writes Cursor paths.
    unsafe { std::env::remove_var(key) }
}

fn with_env<T>(
    home: &Path,
    app_db: &Path,
    workspace: Option<&Path>,
    body: impl FnOnce() -> T,
) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let previous = PreviousEnv {
        home: std::env::var(HOME_ENV).ok(),
        app_db: std::env::var(APP_DB_ENV).ok(),
        workspace: std::env::var(WORKSPACE_ENV).ok(),
    };
    set_env(HOME_ENV, &home.to_string_lossy());
    set_env(APP_DB_ENV, &app_db.to_string_lossy());
    match workspace {
        Some(path) => set_env(WORKSPACE_ENV, &path.to_string_lossy()),
        None => unset_env(WORKSPACE_ENV),
    }
    // Declared after the lock so the environment is restored before the next test runs.
    let _restore = RestoreEnv { previous };
    body()
}

fn with_rich<T>(body: impl FnOnce(&CursorAdapter, &Path) -> T) -> T {
    let dir = tempfile::tempdir().unwrap();
    build_rich(dir.path());
    let db = index_path(dir.path());
    with_env(dir.path(), &db, None, || body(&CursorAdapter, dir.path()))
}

fn index_path(home: &Path) -> PathBuf {
    home.join("User")
        .join("globalStorage")
        .join("conversation-search.db")
}

fn listed(include_archived: bool) -> Vec<SessionSummary> {
    search_sessions_with(
        &[Arc::new(CursorAdapter) as Arc<dyn HarnessAdapter>],
        &SearchOptions {
            limit: 0,
            include_archived,
            ..SearchOptions::default()
        },
        None,
    )
    .unwrap()
    .results
}

fn iso(value: Option<DateTime<Utc>>) -> String {
    to_iso(value).unwrap_or_default()
}

fn epoch_ms(month: u32, day: u32, hour: u32, min: u32) -> i64 {
    Utc.with_ymd_and_hms(2026, month, day, hour, min, 0)
        .unwrap()
        .timestamp_millis()
}

fn prompt_body(stamp: &str, text: &str) -> String {
    format!("<timestamp>{stamp}</timestamp>\n<user_query>\n{text}\n</user_query>")
}

fn user_record(text: &str) -> Value {
    json!({
        "role": "user",
        "message": {"content": [{"type": "text", "text": text}]}
    })
}

fn assistant_record(text: &str) -> Value {
    json!({
        "role": "assistant",
        "message": {"content": [{"type": "text", "text": text}]}
    })
}

fn assistant_tool(text: &str, name: &str, input: Value) -> Value {
    json!({
        "role": "assistant",
        "message": {
            "content": [
                {"type": "text", "text": text},
                {"type": "tool_use", "name": name, "input": input}
            ]
        }
    })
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

fn transcript(home: &Path, slug: &str, id: &str, ext: &str) -> PathBuf {
    home.join("projects")
        .join(slug)
        .join("agent-transcripts")
        .join(id)
        .join(format!("{id}.{ext}"))
}

fn write_workspace(root: &Path, hash: &str, folder: &str) {
    let path = root.join(hash).join("workspace.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let body = serde_json::to_vec_pretty(&json!({"folder": folder})).unwrap();
    std::fs::write(path, body).unwrap();
}

fn write_index(path: &Path, rows: &[(&str, &str, &str, Option<i64>, i64)]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
    conn.execute_batch(
        "CREATE TABLE conversations (
            id TEXT, title TEXT, branches TEXT, updated_at INTEGER, is_archived INTEGER
        )",
    )
    .unwrap();
    for (id, title, branches, updated, archived) in rows {
        conn.execute(
            "INSERT INTO conversations (id, title, branches, updated_at, is_archived)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![id, title, branches, updated, archived],
        )
        .unwrap();
    }
}

fn build_rich(home: &Path) {
    let main_user = json!({
        "role": "user",
        "message": {
            "content": [
                {"type": "text", "text": prompt_body("Tue, Oct 20, 2026, 9:10 AM (UTC+8)", PROMPTS_MAIN[0])},
                {"type": "tool_use", "name": "ignored_user_tool", "input": {"command": "nope"}}
            ]
        }
    });
    write_jsonl(
        &transcript(home, SLUG_ALPHA, MAIN, "jsonl"),
        &[
            json!({"type": "metadata", "metadata": {"overview": OVERVIEW}}),
            main_user,
            assistant_record("I'll read the adapter first."),
            assistant_tool(
                "Reading the adapter.",
                "read_file",
                json!({"file_path": format!("{ALPHA}/src/adapter.py")}),
            ),
            assistant_tool(
                "Applying the edit.",
                "edit_file",
                json!({"file_path": format!("{ALPHA}/src/adapter.py")}),
            ),
            assistant_tool(
                "Recording the plan.",
                "todo_write",
                json!({"todos": [
                    {"content": "Bound the digest", "status": "done"},
                    {"content": "Add prompt paging", "status": "in_progress"}
                ]}),
            ),
            user_record(&prompt_body(
                "Tue, Oct 20, 2026, 9:20 AM (UTC+8)",
                PROMPTS_MAIN[1],
            )),
            assistant_record("Continuing with the bounded digest."),
            user_record(&prompt_body(
                "Tue, Oct 20, 2026, 9:30 AM (UTC+8)",
                PROMPTS_MAIN[2],
            )),
            assistant_record("The compact summary fallback is in place."),
            user_record(&prompt_body(
                "Tue, Oct 20, 2026, 9:40 AM (UTC+8)",
                PROMPTS_MAIN[3],
            )),
            assistant_record(
                "<think>internal reasoning that must not leak</think>All bounded and ready.",
            ),
            json!({"type": "turn_ended", "status": "success"}),
        ],
    );
    write_jsonl(
        &transcript(home, SLUG_GAMMA, PLAIN, "jsonl"),
        &[
            user_record(&prompt_body(
                "Tue, Oct 27, 2026, 3:00 PM (UTC+8)",
                PROMPT_PLAIN,
            )),
            user_record(&format!(
                "<system_reminder>\nThe workspace is open. {INJECTED}\n</system_reminder>"
            )),
            assistant_record(&format!(
                "Checking the migration ledger. {DEEP} found here."
            )),
            assistant_record(API_ERROR),
            json!({"type": "turn_ended", "status": "error", "error": API_ERROR}),
        ],
    );
    write_jsonl(
        &transcript(home, SLUG_BETA, ARCHIVED, "jsonl"),
        &[
            user_record(&prompt_body("Wed, Oct 21, 2026, 10:05 AM (UTC+8)", PROMPT_ARCHIVED)),
            user_record(
                "<user_query>\n<summary_request>\nPlease summarize.\n</summary_request>\n</user_query>",
            ),
            assistant_record("Archived reply. cursor-archived-needle"),
            json!({"type": "turn_ended", "status": "success"}),
        ],
    );
    let error_records = [json!({"type": "turn_ended", "status": "error", "error": TURN_ERROR})];
    write_jsonl(&transcript(home, SLUG_BETA, ERROR, "jsonl"), &error_records);
    write_jsonl(
        &transcript(home, SLUG_ALPHA, EMPTY, "jsonl"),
        &error_records,
    );
    let json_path = transcript(home, SLUG_BETA, JSON_ID, "json");
    std::fs::create_dir_all(json_path.parent().unwrap()).unwrap();
    std::fs::write(
        &json_path,
        serde_json::to_vec_pretty(&json!({
            "mode": "agent",
            "messages": [
                {"role": "user", "text": prompt_body("Thu, Oct 22, 2026, 11:00 AM (UTC+8)", PROMPT_JSON)},
                {
                    "role": "assistant",
                    "text": "Documented.",
                    "toolCalls": [{
                        "toolName": "write_file",
                        "args": {"file_path": format!("{BETA}/docs/store.md")}
                    }]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    write_jsonl(
        &home
            .join("projects")
            .join(SLUG_ALPHA)
            .join("agent-transcripts")
            .join(MAIN)
            .join("subagents")
            .join(format!("{SUB}.jsonl")),
        &[user_record(&prompt_body(
            "Tue, Oct 20, 2026, 9:15 AM (UTC+8)",
            "Subagent scratch work. cursor-subagent-needle.",
        ))],
    );
    write_jsonl(
        &home
            .join("projects")
            .join(SLUG_ALPHA)
            .join("agent-transcripts")
            .join("subagents")
            .join("child.jsonl"),
        &[user_record("named like a session directory")],
    );
    write_jsonl(
        &home
            .join("projects")
            .join(SLUG_ALPHA)
            .join("canvases")
            .join(format!("{DECOY}.jsonl")),
        &[user_record("Decoy transcript. cursor-decoy-needle.")],
    );
    write_jsonl(
        &home
            .join("projects")
            .join(SLUG_GAMMA)
            .join("mcps")
            .join("server")
            .join(format!("{DECOY}.jsonl")),
        &[user_record("Decoy transcript. cursor-decoy-needle.")],
    );
    let notes = transcript(home, SLUG_ALPHA, MAIN, "jsonl")
        .parent()
        .unwrap()
        .join("notes.txt");
    std::fs::write(notes, "not a transcript").unwrap();

    write_index(
        &index_path(home),
        &[
            (
                MAIN,
                TITLE_MAIN,
                r#"["feature/handoff"]"#,
                Some(epoch_ms(10, 20, 9, 45)),
                0,
            ),
            (PLAIN, "General chat", "", Some(epoch_ms(10, 27, 15, 30)), 0),
            (
                ARCHIVED,
                TITLE_ARCHIVED,
                r#"["main"]"#,
                Some(epoch_ms(10, 21, 10, 5)),
                1,
            ),
            (ERROR, "General chat", "", Some(epoch_ms(10, 19, 8, 0)), 0),
            (EMPTY, "General chat", "", Some(epoch_ms(10, 19, 7, 55)), 1),
            (JSON_ID, "", "", Some(epoch_ms(10, 22, 11, 5)), 0),
        ],
    );
    let workspace = home.join("User").join("workspaceStorage");
    write_workspace(&workspace, "wsalpha0001", &format!("file://{ALPHA}"));
    write_workspace(&workspace, "wsbeta0001", &format!("file://{BETA}"));
    write_workspace(&workspace, "wsgamma001", &format!("file://{GAMMA}"));
}

fn by_id<'a>(sessions: &'a [SessionSummary], id: &str) -> &'a SessionSummary {
    sessions
        .iter()
        .find(|session| session.session_id == id)
        .unwrap_or_else(|| panic!("missing session {id}"))
}

#[test]
fn registry_lists_cursor_ready() {
    let adapter = lookup_harness("cursor").unwrap();
    assert_eq!(adapter.name(), "cursor");
    assert_eq!(lookup_harness("cursor-agent").unwrap().name(), "cursor");
    assert_eq!(lookup_harness("cursor-ide").unwrap().name(), "cursor");
    assert_eq!(lookup_harness("CURSOR").unwrap().name(), "cursor");
    assert_eq!(adapter.aliases(), ["cursor", "cursor-agent", "cursor-ide"]);
    assert_eq!(adapter.variants(), "desktop, cli");
    assert_eq!(adapter.store_hint(), "~/.cursor/projects");
    assert!(!PLANNED.iter().any(|item| item.name == "cursor"));

    let matched: Vec<_> = harness_rows()
        .into_iter()
        .filter(|row| row["name"] == "cursor")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "cursor, cursor-agent, cursor-ide");
    assert_eq!(matched[0]["variants"], "desktop, cli");
    assert_eq!(matched[0]["store"], "~/.cursor/projects");
}

#[test]
fn listing_recovers_cwd_and_skips_subagents() {
    with_rich(|adapter, home| {
        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths.len(), 6);
        assert!(paths.iter().all(|path| {
            let text = path.to_string_lossy();
            !text.contains("subagents") && !text.contains("canvases") && !text.contains("/mcps/")
        }));
        assert_eq!(adapter.session_roots(), vec![home.join("projects")]);
        assert!(adapter.find(SUB).unwrap().is_empty());
        assert_eq!(adapter.find("f1c00001").unwrap().len(), 1);
        assert!(adapter.owns(&transcript(home, SLUG_ALPHA, MAIN, "jsonl")));

        let active = listed(false);
        assert_eq!(
            active
                .iter()
                .map(|session| session.short_ref())
                .collect::<Vec<_>>(),
            vec![
                "cursor:f1c00002",
                "cursor:f1c00006",
                "cursor:f1c00001",
                "cursor:f1c00004",
            ]
        );
        let all = listed(true);
        assert_eq!(all.len(), 6);
        assert_eq!(by_id(&all, MAIN).cwd, ALPHA);
        assert_eq!(by_id(&all, PLAIN).cwd, GAMMA);
        assert_eq!(by_id(&all, ARCHIVED).cwd, BETA);
        assert_eq!(by_id(&all, ERROR).cwd, BETA);
        assert_eq!(by_id(&all, EMPTY).cwd, ALPHA);
        assert_eq!(by_id(&all, JSON_ID).cwd, BETA);
        assert!(!by_id(&all, MAIN).archived);
        assert!(by_id(&all, ARCHIVED).archived);
        assert!(by_id(&all, EMPTY).archived);
        assert_eq!(by_id(&all, MAIN).branch, "feature/handoff");
        assert_eq!(by_id(&all, ARCHIVED).branch, "main");
        assert_eq!(by_id(&all, PLAIN).branch, "");
        assert_eq!(by_id(&all, MAIN).title, TITLE_MAIN);
        assert_eq!(by_id(&all, PLAIN).title, PROMPT_PLAIN);
        assert_eq!(by_id(&all, ERROR).title, "General chat");
        assert_eq!(by_id(&all, JSON_ID).title, PROMPT_JSON);
        assert_eq!(iso(by_id(&all, MAIN).started), "2026-10-20T01:10:00Z");
        assert_eq!(iso(Some(by_id(&all, MAIN).updated)), "2026-10-20T09:45:00Z");
        assert_eq!(iso(by_id(&all, PLAIN).started), "2026-10-27T07:00:00Z");
        assert_eq!(
            iso(Some(by_id(&all, PLAIN).updated)),
            "2026-10-27T15:30:00Z"
        );
        assert_eq!(iso(by_id(&all, ERROR).started), "2026-10-19T08:00:00Z");
        assert_eq!(by_id(&all, MAIN).model, "");
        assert_eq!(by_id(&all, MAIN).version, "");

        let doc = doctor_with(&[Arc::new(CursorAdapter) as Arc<dyn HarnessAdapter>], false);
        assert_eq!(doc["stores"][0]["candidates"], 6);
        assert_eq!(doc["stores"][0]["readable"], 6);
        assert_eq!(doc["stores"][0]["skipped"], 0);
    });
}

#[test]
fn load_keeps_last_three_assistant_texts_and_maps_todos() {
    with_rich(|adapter, _home| {
        let summary = by_id(&listed(true), MAIN).clone();
        let prompts: Vec<_> = adapter.iter_prompts(&summary).unwrap().collect();
        assert_eq!(prompts.len(), 4);
        assert_eq!(prompts[0].text, PROMPTS_MAIN[0]);
        assert_eq!(prompts[1].text, "继续");
        assert_eq!(iso(prompts[0].timestamp), "2026-10-20T01:10:00Z");
        assert_eq!(iso(prompts[3].timestamp), "2026-10-20T01:40:00Z");

        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 4);
        assert_eq!(detail.compact_summary, OVERVIEW);
        assert_eq!(detail.summary.first_prompt, PROMPTS_MAIN[0]);
        assert_eq!(detail.summary.last_prompt, PROMPTS_MAIN[3]);
        assert_eq!(detail.exchanges.len(), 4);
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec![
                "Reading the adapter.".to_string(),
                "Applying the edit.".to_string(),
                "Recording the plan.".to_string(),
            ]
        );
        assert_eq!(
            detail.exchanges[0]
                .tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec!["read_file", "edit_file", "todo_write"]
        );
        assert_eq!(
            detail.exchanges[0].tools[0].detail,
            format!("{ALPHA}/src/adapter.py")
        );
        assert_eq!(detail.exchanges[0].tools[2].detail, "");
        assert_eq!(
            iso(detail.exchanges[0].tools[0].timestamp),
            "2026-10-20T01:10:00Z"
        );
        assert_eq!(detail.tool_counts.get("read_file"), Some(&1));
        assert_eq!(detail.tool_counts.get("edit_file"), Some(&1));
        assert_eq!(detail.tool_counts.get("todo_write"), Some(&1));
        assert!(!detail.tool_counts.contains_key("ignored_user_tool"));
        assert_eq!(detail.todos.len(), 2);
        assert_eq!(detail.todos[0].subject, "Bound the digest");
        assert_eq!(detail.todos[0].status, "completed");
        assert_eq!(detail.todos[1].status, "in_progress");
        assert_eq!(detail.edited_files.len(), 1);
        assert_eq!(
            detail.edited_files[0].path,
            format!("{ALPHA}/src/adapter.py")
        );
        assert_eq!(detail.edited_files[0].count, 1);
        assert_eq!(
            detail.exchanges[3].assistant_texts,
            vec!["All bounded and ready.".to_string()]
        );
        assert!(!detail.compact_summary.contains("internal reasoning"));
    });
}

#[test]
fn plain_error_and_archived_sessions_follow_the_index() {
    with_rich(|adapter, _home| {
        let all = listed(true);
        let plain = by_id(&all, PLAIN);
        let plain_detail = adapter.load(plain).unwrap();
        assert_eq!(plain_detail.turn_count, 1);
        assert_eq!(
            plain_detail.exchanges[0].assistant_texts,
            vec![
                format!("Checking the migration ledger. {DEEP} found here."),
                API_ERROR.to_string(),
                format!("Turn ended: error: {API_ERROR}"),
            ]
        );
        let plain_prompts: Vec<_> = adapter
            .iter_prompts(plain)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect();
        assert_eq!(plain_prompts, vec![PROMPT_PLAIN.to_string()]);
        assert!(!plain_prompts.join("\n").contains(INJECTED));
        assert!(adapter.contains(plain, &[DEEP.to_string()]).unwrap());

        let archived = by_id(&all, ARCHIVED);
        let archived_prompts: Vec<_> = adapter.iter_prompts(archived).unwrap().collect();
        assert_eq!(archived_prompts.len(), 1);
        assert_eq!(archived_prompts[0].text, PROMPT_ARCHIVED);
        assert!(!archived_prompts[0].text.contains("summary_request"));
        assert_eq!(iso(archived.started), "2026-10-21T02:05:00Z");
        assert_eq!(archived.title, TITLE_ARCHIVED);

        let error = adapter.load(by_id(&all, ERROR)).unwrap();
        assert_eq!(error.turn_count, 0);
        assert_eq!(error.exchanges.len(), 1);
        assert_eq!(error.exchanges[0].user_text, "");
        assert_eq!(
            error.exchanges[0].assistant_texts,
            vec![format!("Turn ended: error: {TURN_ERROR}")]
        );
        assert!(adapter
            .iter_prompts(by_id(&all, ERROR))
            .unwrap()
            .next()
            .is_none());
        assert_eq!(
            adapter.resume_argv(by_id(&all, MAIN)).unwrap(),
            vec![
                "cursor-agent".to_string(),
                "--resume".to_string(),
                MAIN.to_string()
            ]
        );
    });
}

#[test]
fn json_transcript_records_the_write() {
    with_rich(|adapter, _home| {
        let summary = by_id(&listed(false), JSON_ID).clone();
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert_eq!(detail.summary.first_prompt, PROMPT_JSON);
        assert_eq!(iso(detail.summary.started), "2026-10-22T03:00:00Z");
        assert_eq!(iso(Some(detail.summary.updated)), "2026-10-22T11:05:00Z");
        assert_eq!(detail.tool_counts.get("write_file"), Some(&1));
        assert_eq!(detail.edited_files.len(), 1);
        assert_eq!(detail.edited_files[0].path, format!("{BETA}/docs/store.md"));
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec!["Documented.".to_string()]
        );
        assert_eq!(detail.compact_summary, "");
    });
}

#[test]
fn resume_reads_do_not_create_wal_or_change_the_index() {
    with_rich(|adapter, home| {
        let db = index_path(home);
        let before = std::fs::read(&db).unwrap();
        let sessions = listed(true);
        for summary in &sessions {
            let _ = adapter.load(summary).unwrap();
            let _ = adapter.iter_prompts(summary).unwrap().count();
            let _ = adapter.resume_argv(summary);
        }
        assert_eq!(std::fs::read(&db).unwrap(), before);
        assert!(!PathBuf::from(format!("{}-wal", db.display())).exists());
        assert!(!PathBuf::from(format!("{}-shm", db.display())).exists());
    });
}

#[test]
fn missing_or_unreadable_index_keeps_every_session_active() {
    let dir = tempfile::tempdir().unwrap();
    build_rich(dir.path());
    let home = dir.path();
    let cases = [
        home.join("missing.sqlite"),
        home.join("garbage.sqlite"),
        home.join("empty-schema.sqlite"),
        home.join("db-as-dir"),
    ];
    std::fs::write(&cases[1], b"this is not sqlite").unwrap();
    {
        let conn = rusqlite::Connection::open(&cases[2]).unwrap();
        conn.pragma_update(None, "journal_mode", "DELETE").unwrap();
        conn.execute("CREATE TABLE notes (id INTEGER)", []).unwrap();
    }
    std::fs::create_dir_all(&cases[3]).unwrap();
    for db in &cases {
        with_env(home, db, None, || {
            let sessions = listed(false);
            assert_eq!(sessions.len(), 6, "index {}", db.display());
            assert!(sessions.iter().all(|session| !session.archived));
            assert_eq!(by_id(&sessions, ERROR).title, ERROR);
        });
    }
}

#[test]
fn bad_jsonl_lines_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let path = transcript(home, SLUG_ALPHA, MAIN, "jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut body = Vec::new();
    body.extend(
        serde_json::to_vec(&user_record("<user_query>\nfirst prompt\n</user_query>")).unwrap(),
    );
    body.push(b'\n');
    body.extend(b"this is not json {\n");
    body.extend(b"\xff\xfe broken\n");
    body.extend(
        serde_json::to_vec(&user_record("<user_query>\nsecond prompt\n</user_query>")).unwrap(),
    );
    body.push(b'\n');
    std::fs::write(&path, body).unwrap();
    write_workspace(
        &home.join("User").join("workspaceStorage"),
        "wsalpha0001",
        &format!("file://{ALPHA}"),
    );
    with_env(home, &index_path(home), None, || {
        let summary = &listed(false)[0];
        assert_eq!(summary.first_prompt, "first prompt");
        assert_eq!(summary.last_prompt, "second prompt");
        assert_eq!(summary.cwd, ALPHA);
        let texts: Vec<_> = CursorAdapter
            .iter_prompts(summary)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect();
        assert_eq!(
            texts,
            vec!["first prompt".to_string(), "second prompt".to_string()]
        );
    });
}

#[test]
fn summarize_ignores_a_prompt_outside_the_head_and_tail() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let id = "f1c00009-9999-4a9b-8c9d-999999999999";
    let path = transcript(home, "empty-window", id, "jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut body = String::new();
    for index in 0..SUMMARY_HEAD_RECORDS {
        body.push_str(&format!(
            "{{\"type\":\"turn_ended\",\"status\":\"success\",\"n\":{index}}}\n"
        ));
    }
    body.push_str(
        &serde_json::to_string(&user_record(
            "<user_query>\nmiddle-only-needle\n</user_query>",
        ))
        .unwrap(),
    );
    body.push('\n');
    let prompt_end = body.len();
    let pad = format!(
        "{{\"type\":\"turn_ended\",\"status\":\"success\",\"pad\":\"{}\"}}\n",
        "x".repeat(180)
    );
    while body.len() <= SUMMARY_FULL_READ_MAX as usize
        || body.len() - prompt_end < SUMMARY_TAIL_BYTES as usize + 8192
    {
        body.push_str(&pad);
    }
    std::fs::write(&path, &body).unwrap();
    with_env(home, &home.join("missing.sqlite"), None, || {
        let summary = CursorAdapter.summarize(&path).unwrap();
        assert!(summary.size_bytes > SUMMARY_FULL_READ_MAX);
        assert_eq!(summary.title, id);
        assert_eq!(summary.first_prompt, "");
        assert_eq!(summary.last_prompt, "");
        assert_eq!(summary.cwd, "");
        let prompts: Vec<_> = CursorAdapter
            .iter_prompts(&summary)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect();
        assert_eq!(prompts, vec!["middle-only-needle".to_string()]);
        let detail = CursorAdapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert_eq!(detail.summary.title, id);
        assert_eq!(detail.summary.first_prompt, "middle-only-needle");
    });
}

#[test]
fn workspace_override_and_collisions_recover_cwd() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let db = index_path(home);
    let derived = home.join("User").join("workspaceStorage");
    write_workspace(&derived, "aaa", "file:///tmp/a-b");
    write_workspace(&derived, "zzz", "file:///tmp/a/b");
    write_workspace(
        &derived,
        "local",
        "file://localhost/Users/example/local-proj",
    );
    write_workspace(&derived, "share", "file://server/share/docs");
    write_workspace(&derived, "encoded", "file:///Users/example/my%20proj");
    let slug_collision = encode_project_dir("/tmp/a-b");
    write_jsonl(
        &transcript(home, &slug_collision, MAIN, "jsonl"),
        &[user_record("<user_query>collision</user_query>")],
    );
    write_jsonl(
        &transcript(home, "empty-window", PLAIN, "jsonl"),
        &[user_record("<user_query>no cwd</user_query>")],
    );
    write_jsonl(
        &transcript(home, "1730000000000", ERROR, "jsonl"),
        &[user_record("<user_query>timestamp slug</user_query>")],
    );
    write_jsonl(
        &transcript(
            home,
            &encode_project_dir("/Users/example/local-proj"),
            ARCHIVED,
            "jsonl",
        ),
        &[user_record("<user_query>local</user_query>")],
    );
    write_jsonl(
        &transcript(
            home,
            &encode_project_dir("//server/share/docs"),
            EMPTY,
            "jsonl",
        ),
        &[user_record("<user_query>share</user_query>")],
    );
    write_jsonl(
        &transcript(
            home,
            &encode_project_dir("/Users/example/my proj"),
            JSON_ID,
            "jsonl",
        ),
        &[user_record("<user_query>encoded</user_query>")],
    );

    with_env(home, &db, None, || {
        let sessions = listed(false);
        assert_eq!(by_id(&sessions, MAIN).cwd, "/tmp/a-b");
        assert_eq!(by_id(&sessions, PLAIN).cwd, "");
        assert_eq!(by_id(&sessions, ERROR).cwd, "");
        assert_eq!(by_id(&sessions, ARCHIVED).cwd, "/Users/example/local-proj");
        assert_eq!(by_id(&sessions, EMPTY).cwd, "//server/share/docs");
        assert_eq!(by_id(&sessions, JSON_ID).cwd, "/Users/example/my proj");
    });

    let override_root = dir.path().join("override-ws");
    write_workspace(&override_root, "only", "file:///override/project");
    let slug = encode_project_dir("/override/project");
    write_jsonl(
        &transcript(home, &slug, "override-session", "jsonl"),
        &[user_record("<user_query>override</user_query>")],
    );
    with_env(home, &db, Some(&override_root), || {
        let sessions = listed(false);
        assert_eq!(
            by_id(&sessions, "override-session").cwd,
            "/override/project"
        );
        assert_eq!(by_id(&sessions, MAIN).cwd, "");
    });
}

#[test]
fn lists_both_json_and_jsonl_when_both_exist() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    write_jsonl(
        &transcript(home, SLUG_ALPHA, MAIN, "jsonl"),
        &[user_record("<user_query>from jsonl</user_query>")],
    );
    let json_path = transcript(home, SLUG_ALPHA, MAIN, "json");
    std::fs::write(
        &json_path,
        serde_json::to_vec(&json!({
            "messages": [{"role": "user", "text": "<user_query>from json</user_query>"}]
        }))
        .unwrap(),
    )
    .unwrap();
    with_env(home, &home.join("missing.sqlite"), None, || {
        let paths = CursorAdapter.iter_session_paths().unwrap();
        assert_eq!(paths.len(), 2);
        assert!(paths.iter().any(|path| path.extension().unwrap() == "json"));
        assert!(paths
            .iter()
            .any(|path| path.extension().unwrap() == "jsonl"));
    });
}

#[test]
fn tool_caps_keep_the_newest_calls_and_join_relative_paths() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let cwd = "/work/demo";
    write_workspace(
        &home.join("User").join("workspaceStorage"),
        "demo",
        &format!("file://{cwd}"),
    );
    let mut named_tools = vec![json!({"type": "text", "text": ""})];
    for index in 0..9 {
        named_tools.push(json!({
            "type": "tool_use",
            "name": format!("t{index}"),
            "input": {"n": index}
        }));
    }
    let mut edits = vec![json!({"type": "text", "text": "editing"})];
    for index in 0..31 {
        edits.push(json!({
            "type": "tool_use",
            "name": "edit_file",
            "input": {"file_path": format!("src/f{index:02}.py")}
        }));
    }
    edits.push(json!({
        "type": "tool_use",
        "name": "edit_file",
        "input": {"path": "src/a.py"}
    }));
    write_jsonl(
        &transcript(home, &encode_project_dir(cwd), MAIN, "jsonl"),
        &[
            json!({
                "role": "user",
                "message": {
                    "content": [
                        {"type": "text", "text": "<user_query>cap the tools</user_query>"},
                        {"type": "tool_use", "name": "user_only", "input": {"command": "skip"}}
                    ]
                }
            }),
            json!({"role": "assistant", "message": {"content": named_tools}}),
            json!({"role": "assistant", "message": {"content": edits}}),
        ],
    );
    with_env(home, &index_path(home), None, || {
        let summary = &listed(false)[0];
        assert_eq!(summary.cwd, cwd);
        let detail = CursorAdapter.load(summary).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert!(!detail.tool_counts.contains_key("user_only"));
        assert_eq!(detail.tool_counts.get("t0"), Some(&1));
        assert_eq!(detail.tool_counts.get("edit_file"), Some(&32));
        assert_eq!(detail.exchanges[0].tools.len(), 8);
        assert_eq!(detail.exchanges[0].tools[0].name, "edit_file");
        assert_eq!(detail.recent_tools.len(), 20);
        assert_eq!(detail.edited_files.len(), 30);
        assert_eq!(detail.edited_files[0].path, format!("{cwd}/src/f02.py"));
        assert_eq!(
            detail.edited_files.last().unwrap().path,
            format!("{cwd}/src/a.py")
        );
        assert!(detail
            .edited_files
            .iter()
            .all(|file| !file.path.ends_with("f00.py") && !file.path.ends_with("f01.py")));
    });
}

#[test]
fn branch_text_null_updated_and_cache_refresh() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let raw_id = "branch-raw";
    let list_id = "branch-list";
    let null_id = "branch-null";
    for id in [raw_id, list_id, null_id] {
        write_jsonl(
            &transcript(home, "empty-window", id, "jsonl"),
            &[user_record("<user_query>branch probe</user_query>")],
        );
    }
    let db = index_path(home);
    write_index(
        &db,
        &[
            (
                raw_id,
                "Raw branch",
                "feature/not-json",
                Some(epoch_ms(10, 1, 1, 0)),
                0,
            ),
            (
                list_id,
                "List branch",
                r#"["", "release/1"]"#,
                Some(epoch_ms(10, 2, 1, 0)),
                0,
            ),
            (null_id, "", "", None, 0),
        ],
    );
    let null_path = transcript(home, "empty-window", null_id, "jsonl");
    let file = std::fs::File::options()
        .write(true)
        .open(&null_path)
        .unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        .unwrap();
    with_env(home, &db, None, || {
        let sessions = listed(false);
        assert_eq!(by_id(&sessions, raw_id).branch, "feature/not-json");
        assert_eq!(by_id(&sessions, list_id).branch, "release/1");
        let expected = Utc.timestamp_opt(1_700_000_000, 0).single().unwrap();
        assert_eq!(
            iso(Some(by_id(&sessions, null_id).updated)),
            iso(Some(expected))
        );
    });

    std::fs::remove_file(&db).unwrap();
    write_index(
        &db,
        &[(
            raw_id,
            "Renamed after the cache",
            "feature/not-json",
            Some(epoch_ms(10, 1, 1, 0)),
            0,
        )],
    );
    with_env(home, &db, None, || {
        let sessions = listed(false);
        assert_eq!(by_id(&sessions, raw_id).title, "Renamed after the cache");
    });
}

#[test]
fn empty_home_is_safe() {
    let dir = tempfile::tempdir().unwrap();
    with_env(dir.path(), &dir.path().join("missing.sqlite"), None, || {
        assert!(listed(true).is_empty());
        assert_eq!(
            CursorAdapter.session_roots(),
            vec![dir.path().join("projects")]
        );
        assert!(CursorAdapter.iter_session_paths().unwrap().is_empty());
        let doc = doctor_with(&[Arc::new(CursorAdapter) as Arc<dyn HarnessAdapter>], false);
        assert_eq!(doc["stores"][0]["candidates"], 0);
        assert_eq!(doc["stores"][0]["readable"], 0);
    });
}

#[test]
fn parser_extracts_queries_timestamps_and_generic_titles() {
    assert_eq!(
        extract_user_query("<system_reminder>cursor-injected-needle</system_reminder>"),
        ""
    );
    assert_eq!(
        extract_user_query("<user_query>\nhello\n</user_query>"),
        "hello"
    );
    assert_eq!(
        extract_user_query(
            "<user_query>\n<SUMMARY_REQUEST>skip</SUMMARY_REQUEST>\n</user_query><user_query>kept</user_query>"
        ),
        "kept"
    );
    assert_eq!(
        extract_user_query("<user_query>one</user_query><user_query>two</user_query>"),
        "one\n\ntwo"
    );
    assert_eq!(
        iso(parse_cursor_timestamp("Tue, Oct 20, 2026, 9:10 AM (UTC+8)")),
        "2026-10-20T01:10:00Z"
    );
    assert_eq!(
        iso(parse_cursor_timestamp("Oct 27, 2026, 3:00 PM (UTC+8)")),
        "2026-10-27T07:00:00Z"
    );
    assert_eq!(
        iso(parse_cursor_timestamp("Oct 21, 2026, 12:00 AM (UTC+0)")),
        "2026-10-21T00:00:00Z"
    );
    assert_eq!(
        iso(parse_cursor_timestamp("Oct 21, 2026, 12:00 PM")),
        "2026-10-21T12:00:00Z"
    );
    assert!(parse_cursor_timestamp("October 20, 2026, 9:10 AM").is_none());
    assert_eq!(
        iso(parse_cursor_timestamp("Oct 21, 2026, 1:00 AM (UTC+24)")),
        "2026-10-21T01:00:00Z"
    );
    assert_eq!(
        iso(parse_cursor_timestamp("2026-10-20T09:10:00Z")),
        "2026-10-20T09:10:00Z"
    );
    assert_eq!(
        strip_think("<think>secret</think>All bounded and ready.").trim(),
        "All bounded and ready."
    );
    assert_eq!(
        strip_think("<THINKING>nope</THINKING>visible").trim(),
        "visible"
    );
    assert_eq!(choose_title("Fix the digest", "继续"), "Fix the digest");
    assert_eq!(choose_title("yes", "ok"), "yes");
    assert_eq!(choose_title("继续", "继续"), "继续");
    assert!(is_generic_prompt("okay"));
    assert!(is_generic_prompt("??"));
    assert!(!is_generic_prompt("yes"));
    assert!(is_generic_title("General Chat"));
    assert_eq!(
        encode_project_dir("/Users/example/project-alpha"),
        SLUG_ALPHA
    );
    assert_eq!(encode_project_dir("a-b/c"), encode_project_dir("a/b-c"));
    assert_eq!(encode_project_dir("a---b"), "a-b");
    assert_eq!(uri_to_path("file:///Users/example/project-alpha"), ALPHA);
    assert_eq!(
        uri_to_path("file:///Users/example/my%20proj"),
        "/Users/example/my proj"
    );
    assert_eq!(uri_to_path("file:///tmp/a+b"), "/tmp/a+b");
    assert_eq!(
        uri_to_path("file://localhost/Users/example/local-proj"),
        "/Users/example/local-proj"
    );
    assert_eq!(
        uri_to_path("file://server/share/docs"),
        "//server/share/docs"
    );
    assert_eq!(
        uri_to_path("file:///Users/example/project-alpha?x=1#y"),
        ALPHA
    );
    assert_eq!(uri_to_path("vscode://foo"), "");
    assert_eq!(uri_to_path("/plain/path"), "/plain/path");
}
