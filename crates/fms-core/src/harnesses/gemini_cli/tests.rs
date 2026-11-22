use super::store::HOME_ENV;
use super::GeminiCLIAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::util::to_iso;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct RestoreEnv {
    home: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match &self.home {
            Some(value) => set_env_var(HOME_ENV, value),
            None => unset_env_var(HOME_ENV),
        }
    }
}

fn set_env_var(key: &str, value: &str) {
    // SAFETY: `ENV_LOCK` serializes every test that touches Gemini CLI home.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env_var(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn with_home<T>(home: &Path, body: impl FnOnce(&GeminiCLIAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap();
    let previous = std::env::var(HOME_ENV).ok();
    set_env_var(HOME_ENV, &home.to_string_lossy());
    let _restore = RestoreEnv { home: previous };
    body(&GeminiCLIAdapter)
}

fn write_chat(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn write_bytes(path: &Path, body: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn write_project_root(home: &Path, project: &str, cwd: &str) {
    let path = home.join("tmp").join(project).join(".project_root");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, cwd).unwrap();
}

fn set_mtime(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn chat_path(home: &Path, project: &str, file_name: &str) -> PathBuf {
    home.join("tmp").join(project).join("chats").join(file_name)
}

fn prompt_texts(summary: &SessionSummary) -> Vec<String> {
    GeminiCLIAdapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

const MAIN_FILE: &str = "session-2026-10-20T09-10-11111111.jsonl";

fn main_log() -> String {
    r#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","projectHash":"abc","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:10:00.000Z","kind":"main"}
{"id":"mctx","timestamp":"2026-10-20T09:10:00.000Z","type":"user","content":[{"text":"<session_context>\nThis is the Gemini CLI.\n</session_context>"}]}
{"id":"mctx","timestamp":"2026-10-20T09:10:00.000Z","type":"user","content":[{"text":"<session_context>\nThis is the Gemini CLI.\n</session_context>"}]}
{"id":"m2","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"Refactor the handoff digest so the CLI stays bounded."},{"text":"Keep it under two pages."}]}
{"$set":{"lastUpdated":"2026-10-20T09:12:00.000Z"}}
{"id":"m3","timestamp":"2026-10-20T09:12:30.000Z","type":"gemini","model":"synthetic-gemini-1","thoughts":[{"subject":"Planning","description":"Read the parser module."}],"content":[{"text":"I'll read the parser first."}]}
{"id":"m4","timestamp":"2026-10-20T09:13:00.000Z","type":"user","content":[{"functionResponse":{"id":"call_1","name":"read_file","response":"{'output': 'parser module contents'}"}}]}
{"id":"m5","timestamp":"2026-10-20T09:14:00.000Z","type":"gemini","model":"synthetic-gemini-1","content":[{"text":"Done. The digest is bounded."}]}
{"id":"m6","timestamp":"2026-10-20T09:15:00.000Z","type":"error","content":"[API Error: exceed quota limit]"}
{"id":"m7","timestamp":"2026-10-20T09:15:30.000Z","type":"info","content":"Gemini CLI update available! 0.46.0 -> 0.49.0"}
{"id":"m8","timestamp":"2026-10-20T09:16:00.000Z","type":"user","content":[{"text":"继续"}]}
{"id":"m9","timestamp":"2026-10-20T09:17:00.000Z","type":"user","content":[{"text":"Summarize the handoff digest limits for the README."}]}
{"$set":{"messages":[{"id":"mctx","timestamp":"2026-10-20T09:10:00.000Z","type":"user","content":[{"text":"<session_context>\nThis is the Gemini CLI.\n</session_context>"}]},{"id":"m2","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"Refactor the handoff digest so the CLI stays bounded."},{"text":"Keep it under two pages."}]},{"id":"m3","timestamp":"2026-10-20T09:12:30.000Z","type":"gemini","model":"synthetic-gemini-1","content":[{"text":"I'll read the parser first."}]},{"id":"m4","timestamp":"2026-10-20T09:13:00.000Z","type":"user","content":[{"functionResponse":{"id":"call_1","name":"read_file","response":"{'output': 'parser module contents'}"}}]},{"id":"m5","timestamp":"2026-10-20T09:14:00.000Z","type":"gemini","model":"synthetic-gemini-1","content":[{"text":"Done. The digest is bounded."}]},{"id":"m9","timestamp":"2026-10-20T09:17:00.000Z","type":"user","content":[{"text":"Summarize the handoff digest limits for the README."}]}],"lastUpdated":"2026-10-20T09:18:00.000Z"}}
{"id":"m10","timestamp":"2026-10-20T09:20:00.000Z","type":"user","content":[{"text":"Pin the parser tests."}]}
{"id":"m12","timestamp":"2026-10-20T09:21:00.000Z","type":"error","content":"[API Error: {\"error\":{\"message\":\"rate limit reached\"}}]"}
"#
    .to_string()
}

#[test]
fn registry_lists_gemini_cli_as_ready() {
    let adapter = lookup_harness("gemini").unwrap();
    assert_eq!(adapter.name(), "gemini-cli");
    assert_eq!(lookup_harness("gemini-cli").unwrap().name(), "gemini-cli");
    assert_eq!(lookup_harness("GEMINI").unwrap().name(), "gemini-cli");
    assert_eq!(adapter.aliases(), ["gemini-cli", "gemini"]);
    assert_eq!(adapter.variants(), "cli");
    assert_eq!(adapter.store_hint(), "~/.gemini");

    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "gemini-cli")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "gemini-cli, gemini");
    assert_eq!(matched[0]["variants"], "cli");
    assert_eq!(matched[0]["store"], "~/.gemini");
}

#[test]
fn snapshot_replay_keeps_the_replaced_list_and_later_appends() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    write_project_root(&home, "project-alpha", "/Users/example/project-alpha\n");
    let path = chat_path(&home, "project-alpha", MAIN_FILE);
    let mut body = main_log();
    body.push_str("{\"id\":\"m11\",\"timestamp\":\"2026-10-20T09:2");
    write_chat(&path, &body);

    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(summary.session_id, "11111111");
        assert_eq!(summary.short_ref(), "gemini-cli:11111111");
        assert_eq!(summary.cwd, "/Users/example/project-alpha");
        assert_eq!(summary.model, "synthetic-gemini-1");
        assert_eq!(summary.title, "Pin the parser tests.");
        assert_eq!(
            to_iso(summary.started).as_deref(),
            Some("2026-10-20T09:10:00Z")
        );
        assert_eq!(
            to_iso(Some(summary.updated)).as_deref(),
            Some("2026-10-20T09:21:00Z")
        );
        assert!(summary.size_bytes > 0);

        let prompts = prompt_texts(&summary);
        assert_eq!(
            prompts,
            vec![
                "Refactor the handoff digest so the CLI stays bounded.\nKeep it under two pages."
                    .to_string(),
                "Summarize the handoff digest limits for the README.".to_string(),
                "Pin the parser tests.".to_string(),
            ]
        );
        let joined = prompts.join("\n");
        assert!(!joined.contains("session_context"));
        assert!(!joined.contains("继续"));
        assert!(!joined.contains("parser module contents"));

        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 3);
        assert_eq!(detail.compact_summary, "");
        assert!(detail.todos.is_empty());
        assert!(detail.edited_files.is_empty());
        assert_eq!(detail.tool_counts.get("read_file"), Some(&1));
        assert_eq!(detail.exchanges.len(), 3);
        assert_eq!(
            detail.exchanges[0].assistant_texts,
            vec![
                "I'll read the parser first.".to_string(),
                "Done. The digest is bounded.".to_string(),
            ]
        );
        assert_eq!(detail.exchanges[0].tools.len(), 1);
        assert_eq!(detail.exchanges[0].tools[0].name, "read_file");
        assert_eq!(
            detail.exchanges[0].tools[0].detail,
            "{'output': 'parser module contents'}"
        );
        let rendered = detail
            .exchanges
            .iter()
            .flat_map(|exchange| exchange.assistant_texts.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(rendered.contains("[API Error:"));
        assert!(rendered.contains("rate limit reached"));
        assert!(!rendered.contains("exceed quota"));
        assert!(!rendered.contains("update available"));
        assert!(!rendered.contains("Read the parser module."));
    });
}

#[test]
fn project_root_is_the_cwd_and_a_missing_root_stays_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    write_project_root(&home, "project-alpha", "  /Users/example/project-alpha \n");
    let with_root = chat_path(&home, "project-alpha", MAIN_FILE);
    write_chat(
        &with_root,
        r#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:10:00.000Z"}
{"id":"m1","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"Pin the parser tests."}]}
"#,
    );
    let without_root = chat_path(
        &home,
        "project-beta",
        "session-2026-10-22T11-30-33333333.jsonl",
    );
    write_chat(
        &without_root,
        r#"{"sessionId":"33333333-4444-4c3d-9e4f-333333333333","startTime":"2026-10-22T11:30:00.000Z","lastUpdated":"2026-10-22T11:30:00.000Z"}
{"id":"b2","timestamp":"2026-10-22T11:31:00.000Z","type":"user","content":[{"text":"Draft the migration notes."}]}
"#,
    );

    with_home(&home, |adapter| {
        let rooted = adapter.summarize(&with_root).unwrap();
        assert_eq!(rooted.cwd, "/Users/example/project-alpha");
        let loose = adapter.summarize(&without_root).unwrap();
        assert_eq!(loose.cwd, "");
    });
}

#[test]
fn injected_context_is_filtered_and_wrappers_are_stripped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let path = chat_path(&home, "project-alpha", MAIN_FILE);
    write_chat(
        &path,
        r#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:10:00.000Z"}
{"id":"c","timestamp":"2026-10-20T09:10:00.000Z","type":"user","content":[{"text":"<session_context>\nsecret\n</session_context>"}]}
{"id":"e","timestamp":"2026-10-20T09:10:01.000Z","type":"user","content":[{"text":"<ENVIRONMENT_CONTEXT>hidden env</ENVIRONMENT_CONTEXT>"}]}
{"id":"space","timestamp":"2026-10-20T09:10:02.000Z","type":"user","content":[{"text":"  <session_context>not really"}]}
{"id":"h","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"<system-reminder>hidden</system-reminder>\nPlease refactor\n<task-notification>ping</task-notification>"}]}
{"id":"tool","timestamp":"2026-10-20T09:12:00.000Z","type":"user","content":[{"functionResponse":{"name":"read_file","response":{"output":"from dict"}}}]}
{"id":"err","timestamp":"2026-10-20T09:13:00.000Z","type":"error","content":"quota exceeded"}
{"id":"info","timestamp":"2026-10-20T09:14:00.000Z","type":"info","content":"Gemini CLI update available"}
"#,
    );

    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(
            prompt_texts(&summary),
            vec![
                "<session_context>not really".to_string(),
                "Please refactor".to_string(),
            ]
        );
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 2);
        assert_eq!(detail.exchanges[1].user_text, "Please refactor");
        assert_eq!(detail.exchanges[1].tools[0].name, "read_file");
        assert_eq!(detail.exchanges[1].tools[0].detail, "from dict");
        assert_eq!(
            detail.exchanges[1].assistant_texts,
            vec!["[API error] quota exceeded".to_string()]
        );
        let mut rendered = String::new();
        for exchange in &detail.exchanges {
            rendered.push_str(&exchange.user_text);
            for text in &exchange.assistant_texts {
                rendered.push_str(text);
            }
        }
        assert!(!rendered.contains("hidden"));
        assert!(!rendered.contains("update available"));
        assert!(!rendered.contains("hidden env"));
        assert!(!rendered.contains("secret"));
    });
}

#[test]
fn find_matches_display_id_or_header_session_id() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let main = chat_path(&home, "project-alpha", MAIN_FILE);
    write_chat(
        &main,
        r#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:11:00.000Z"}
{"id":"m1","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"Pin the parser tests."}]}
"#,
    );
    let other = chat_path(
        &home,
        "project-beta",
        "session-2026-10-22T11-30-33333333.jsonl",
    );
    write_chat(
        &other,
        r#"{"sessionId":"33333333-4444-4c3d-9e4f-333333333333","startTime":"2026-10-22T11:30:00.000Z","lastUpdated":"2026-10-22T11:31:00.000Z"}
{"id":"b2","timestamp":"2026-10-22T11:31:00.000Z","type":"user","content":[{"text":"Draft the migration notes."}]}
"#,
    );
    set_mtime(&main, 10);
    set_mtime(&other, 20);

    with_home(&home, |adapter| {
        assert_eq!(adapter.session_id_for(&main), "11111111");
        let by_display = adapter.find("11111111").unwrap();
        assert_eq!(by_display.len(), 1);
        assert_eq!(by_display[0].session_id, "11111111");

        let by_header = adapter.find("11111111-2222-4A1B").unwrap();
        assert_eq!(by_header.len(), 1);
        assert_eq!(by_header[0].path, main);

        let other_only = adapter.find("33333333").unwrap();
        assert_eq!(other_only.len(), 1);
        assert_eq!(other_only[0].session_id, "33333333");
        assert!(adapter.find("zzzz").unwrap().is_empty());
    });
}

#[test]
fn contains_reads_the_raw_log_not_just_prompts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let path = chat_path(&home, "project-alpha", MAIN_FILE);
    write_chat(&path, &main_log());

    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        let prompts = prompt_texts(&summary).join("\n");
        assert!(!prompts.contains("parser module contents"));
        assert!(adapter
            .contains(&summary, &["parser module contents".to_string()])
            .unwrap());
        assert!(!adapter
            .contains(&summary, &["no-such-needle".to_string()])
            .unwrap());
    });
}

#[test]
fn corrupt_and_non_object_lines_are_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let path = chat_path(&home, "project-alpha", MAIN_FILE);
    let mut body = Vec::new();
    body.extend_from_slice(
        br#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:10:00.000Z"}
{"id":"a","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"keep the first prompt"}]}
not json at all
[1,2,3]
null
"#,
    );
    body.extend_from_slice(&[0xff, 0xfe, b'\n']);
    body.extend_from_slice(br#"{"id":"broken","timestamp":"2026-10-20T09:2"#);
    body.push(b'\n');
    body.extend_from_slice(
        br#"{"id":"c","timestamp":"2026-10-20T09:12:00.000Z","type":"user","content":[{"text":"keep the second prompt"}]}
"#,
    );
    write_bytes(&path, &body);

    let garbage = chat_path(
        &home,
        "project-beta",
        "session-2026-10-22T11-30-33333333.jsonl",
    );
    write_bytes(&garbage, b"\xff\xfe{not-json\n");

    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(
            prompt_texts(&summary),
            vec![
                "keep the first prompt".to_string(),
                "keep the second prompt".to_string(),
            ]
        );
        let garbage_summary = adapter.summarize(&garbage).unwrap();
        assert_eq!(garbage_summary.session_id, "33333333");
        assert_eq!(garbage_summary.title, "33333333");
        assert!(prompt_texts(&garbage_summary).is_empty());
    });
}

#[test]
fn metadata_set_does_not_drop_messages_or_move_updated() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let path = chat_path(&home, "project-alpha", MAIN_FILE);
    write_chat(
        &path,
        r#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:10:00.000Z"}
{"id":"a","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"still here"}]}
{"$set":{"lastUpdated":"2026-10-20T09:30:00.000Z"}}
{"id":"b","timestamp":"2026-10-20T09:12:00.000Z","type":"user","content":[{"text":"and here"}]}
"#,
    );

    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(
            prompt_texts(&summary),
            vec!["still here".to_string(), "and here".to_string()]
        );
        assert_eq!(
            to_iso(Some(summary.updated)).as_deref(),
            Some("2026-10-20T09:12:00Z")
        );
    });
}

#[test]
fn duplicate_ids_do_not_append_and_a_bad_snapshot_clears() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let deduped = chat_path(&home, "project-alpha", MAIN_FILE);
    write_chat(
        &deduped,
        r#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:11:00.000Z"}
{"id":"p","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"original prompt"}]}
{"id":"p","timestamp":"2026-10-20T09:12:00.000Z","type":"user","content":[{"text":"should not replace"}]}
"#,
    );
    let cleared = chat_path(
        &home,
        "project-beta",
        "session-2026-10-22T11-30-33333333.jsonl",
    );
    write_chat(
        &cleared,
        r#"{"sessionId":"33333333-4444-4c3d-9e4f-333333333333","startTime":"2026-10-22T11:30:00.000Z","lastUpdated":"2026-10-22T11:30:00.000Z"}
{"id":"old","timestamp":"2026-10-22T11:31:00.000Z","type":"user","content":[{"text":"dropped by bad snapshot"}]}
{"$set":{"messages":"nope"}}
{"id":"new","timestamp":"2026-10-22T11:32:00.000Z","type":"user","content":[{"text":"kept after clear"}]}
"#,
    );

    with_home(&home, |adapter| {
        let summary = adapter.summarize(&deduped).unwrap();
        assert_eq!(prompt_texts(&summary), vec!["original prompt".to_string()]);
        let cleared_summary = adapter.summarize(&cleared).unwrap();
        assert_eq!(
            prompt_texts(&cleared_summary),
            vec!["kept after clear".to_string()]
        );
    });
}

#[test]
fn generic_last_prompt_does_not_become_the_title() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let path = chat_path(&home, "project-alpha", MAIN_FILE);
    write_chat(
        &path,
        r#"{"sessionId":"11111111-2222-4a1b-8c1d-111111111111","startTime":"2026-10-20T09:10:00.000Z","lastUpdated":"2026-10-20T09:10:00.000Z"}
{"id":"real","timestamp":"2026-10-20T09:11:00.000Z","type":"user","content":[{"text":"Pin the parser tests."}]}
{"id":"ok","timestamp":"2026-10-20T09:12:00.000Z","type":"user","content":[{"text":"继续"}]}
"#,
    );
    let only_generic = chat_path(
        &home,
        "project-beta",
        "session-2026-10-21T10-00-22222222.jsonl",
    );
    write_chat(
        &only_generic,
        r#"{"sessionId":"22222222-3333-4b2c-9d2e-222222222222","startTime":"2026-10-21T10:00:00.000Z","lastUpdated":"2026-10-21T10:00:00.000Z"}
{"id":"ok","timestamp":"2026-10-21T10:01:00.000Z","type":"user","content":[{"text":"继续"}]}
"#,
    );

    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(summary.title, "Pin the parser tests.");
        assert_eq!(summary.last_prompt, "继续");
        let generic = adapter.summarize(&only_generic).unwrap();
        assert_eq!(generic.title, "22222222");
        assert_eq!(generic.session_id, "22222222");
    });
}

#[test]
fn empty_session_falls_back_to_the_id_and_listing_skips_other_files() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("gemini-home");
    let empty = chat_path(
        &home,
        "project-alpha",
        "session-2026-10-21T10-00-22222222.jsonl",
    );
    write_chat(
        &empty,
        r#"{"sessionId":"22222222-3333-4b2c-9d2e-222222222222","startTime":"2026-10-21T10:00:00.000Z","lastUpdated":"2026-10-21T10:00:00.000Z","kind":"main"}
"#,
    );
    let main = chat_path(
        &home,
        "project-beta",
        "session-2026-10-22T11-30-33333333.jsonl",
    );
    write_chat(
        &main,
        r#"{"sessionId":"33333333-4444-4c3d-9e4f-333333333333","startTime":"2026-10-22T11:30:00.000Z","lastUpdated":"2026-10-22T11:32:00.000Z"}
{"id":"b2","timestamp":"2026-10-22T11:31:00.000Z","type":"user","content":[{"text":"Draft the migration notes."}]}
"#,
    );
    write_chat(
        &home.join("tmp/project-alpha/chats/notes.jsonl"),
        "{\"id\":\"ignore\"}\n",
    );
    write_chat(
        &home.join("tmp/project-alpha/not-chats/session-deadbeef.jsonl"),
        "{\"id\":\"ignore\"}\n",
    );
    write_chat(
        &home.join("history/session-old.jsonl"),
        "{\"id\":\"ignore\"}\n",
    );
    write_chat(&home.join("settings.json"), "{}\n");
    write_chat(&home.join("GEMINI.md"), "ignore\n");
    set_mtime(&empty, 10);
    set_mtime(&main, 30);

    with_home(&home, |adapter| {
        assert_eq!(adapter.session_roots(), vec![home.join("tmp")]);
        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths, vec![main.clone(), empty.clone()]);
        assert!(adapter.owns(&main));
        assert!(!adapter.owns(&home.join("settings.json")));

        let summary = adapter.summarize(&empty).unwrap();
        assert_eq!(summary.title, "22222222");
        assert_eq!(summary.first_prompt, "");
        assert_eq!(summary.last_prompt, "");
        assert_eq!(
            to_iso(Some(summary.updated)).as_deref(),
            Some("2026-10-21T10:00:00Z")
        );
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 0);
        assert!(detail.exchanges.is_empty());
        assert!(adapter.resume_argv(&summary).is_none());
    });
}

#[test]
fn empty_home_override_falls_back_to_the_default_directory() {
    let _lock = ENV_LOCK.lock().unwrap();
    let _restore = RestoreEnv {
        home: std::env::var(HOME_ENV).ok(),
    };
    unset_env_var(HOME_ENV);
    assert!(GeminiCLIAdapter.home().ends_with(".gemini"));
    set_env_var(HOME_ENV, "");
    assert!(GeminiCLIAdapter.home().ends_with(".gemini"));
    set_env_var(HOME_ENV, "~/gemini-override");
    let expanded = GeminiCLIAdapter.home();
    assert!(expanded.ends_with("gemini-override"));
    assert!(!expanded.starts_with("~"));
}
