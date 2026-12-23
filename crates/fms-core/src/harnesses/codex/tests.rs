use super::parser::{is_subagent, prompt_from_record, tool_args, ToolArgs};
use super::store::HOME_ENV;
use super::CodexAdapter;
use crate::error::FmsError;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{doctor_with, search_sessions_with, SearchOptions};
use crate::util::{parse_timestamp_str, to_iso};
use crate::zstd_io::decompress_head;
use chrono::{NaiveDate, TimeZone, Utc};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const SESSION_MAIN: &str = "c0de0001-1111-4a1b-8c1d-111111111111";
const SESSION_RESUMED: &str = "c0de0002-2222-4b2c-9d2e-222222222222";
const SEGMENT_RESUMED: &str = "c0de0003-3333-4c3d-9e3f-333333333333";
const SESSION_PLAIN: &str = "c0de0004-4444-4d4e-8f4a-444444444444";
const SESSION_SUBAGENT: &str = "c0de0005-5555-4e5f-9a5b-555555555555";
const SESSION_ARCHIVED: &str = "c0de0006-6666-4f6a-8b6c-666666666666";
const SESSION_ZSTD: &str = "c0de0007-7777-4a7b-9c7d-777777777777";
const SESSION_DEDUP: &str = "c0de0008-8888-4a8b-8c8d-888888888888";
const SEGMENT_DEDUP: &str = "c0de0009-9999-4a9b-9c9d-999999999999";

const PROJECT_ALPHA: &str = "/Users/example/project-alpha";
const PROJECT_RESUME: &str = "/Users/example/project-resume";
const PROJECT_GAMMA: &str = "/Users/example/project-gamma";
const PROJECT_BETA: &str = "/Users/example/project-beta";
const TITLE_MAIN: &str = "Refactor the handoff digest for the CLI";
const TITLE_ARCHIVED: &str = "Archived rollout notes";
const COMPACT: &str = "Summary of the conversation so far:\nThe conversation is between an AI agent and a user.\nA previous turn asked to bound the handoff digest.";
const RESUMED_COMPACT: &str = "Summary of the earlier rollout: keep the digest bounded.";
const PROMPTS_MAIN: [&str; 6] = [
    "Please refactor the handoff digest so the CLI stays bounded. main-only-needle",
    "继续",
    "Ship the compact summary fallback.",
    "Tighten the digest tests.",
    "Fix the hover state in the preview.",
    "Check the preview layout.",
];

struct RestoreEnv {
    home: Option<String>,
}

impl Drop for RestoreEnv {
    fn drop(&mut self) {
        match &self.home {
            Some(value) => set_env(HOME_ENV, value),
            None => unset_env(HOME_ENV),
        }
    }
}

fn set_env(key: &str, value: &str) {
    // SAFETY: `ENV_LOCK` serializes every test that reads or writes FMS_CODEX_HOME.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    // SAFETY: `ENV_LOCK` serializes every test that reads or writes FMS_CODEX_HOME.
    unsafe { std::env::remove_var(key) }
}

fn lock_home<T>(home: &Path, body: impl FnOnce(&CodexAdapter) -> T) -> T {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let previous = std::env::var(HOME_ENV).ok();
    set_env(HOME_ENV, &home.to_string_lossy());
    let _restore = RestoreEnv { home: previous };
    super::clear_caches();
    body(&CodexAdapter)
}

fn ts(month: u32, day: u32, hour: u32, minute: u32) -> String {
    format!("2026-{month:02}-{day:02}T{hour:02}:{minute:02}:00Z")
}

fn epoch_ms(month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    let naive = NaiveDate::from_ymd_opt(2026, month, day)
        .unwrap()
        .and_hms_opt(hour, minute, 0)
        .unwrap();
    Utc.from_utc_datetime(&naive).timestamp_millis()
}

fn iso(value: impl Into<Option<chrono::DateTime<Utc>>>) -> Option<String> {
    to_iso(value.into())
}

fn write_text(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

fn write_jsonl(path: &Path, records: &[Value]) {
    let mut body = String::new();
    for record in records {
        body.push_str(&record.to_string());
        body.push('\n');
    }
    write_text(path, &body);
}

fn append_bytes(path: &Path, bytes: &[u8]) {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    file.write_all(bytes).unwrap();
}

fn rollout(
    root: &Path,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
    name: &str,
) -> PathBuf {
    root.join("2026")
        .join(format!("{month:02}"))
        .join(format!("{day:02}"))
        .join(format!(
            "rollout-2026-{month:02}-{day:02}T{hour:02}-{minute:02}-{second:02}-{name}.jsonl"
        ))
}

fn record(kind: &str, timestamp: &str, ordinal: i64, payload: Value) -> Value {
    json!({
        "timestamp": timestamp,
        "type": kind,
        "ordinal": ordinal,
        "payload": payload,
    })
}

#[allow(clippy::too_many_arguments)]
fn meta(
    session_id: &str,
    timestamp: &str,
    ordinal: i64,
    cwd: &str,
    originator: &str,
    source: Value,
    version: &str,
    branch: Option<&str>,
    history_base: Option<Value>,
    thread_source: Option<&str>,
) -> Value {
    let mut payload = json!({
        "id": session_id,
        "session_id": session_id,
        "timestamp": timestamp,
        "cwd": cwd,
        "originator": originator,
        "cli_version": version,
        "source": source,
    });
    let obj = payload.as_object_mut().unwrap();
    if let Some(branch) = branch {
        obj.insert(
            "git".into(),
            json!({"branch": branch, "commit_hash": "0000000000000000000000000000000000000000"}),
        );
    }
    if let Some(history_base) = history_base {
        obj.insert("history_base".into(), history_base);
    }
    if let Some(thread_source) = thread_source {
        obj.insert("thread_source".into(), json!(thread_source));
    }
    record("session_meta", timestamp, ordinal, payload)
}

fn user(timestamp: &str, ordinal: i64, text: &str, kinds: Option<Vec<&str>>) -> Value {
    let mut payload = json!({
        "type": "message",
        "role": "user",
        "content": [{"type": "input_text", "text": text}],
    });
    if let Some(kinds) = kinds {
        payload.as_object_mut().unwrap().insert(
            "internal_chat_message_metadata_passthrough".into(),
            json!({"content_item_kinds": kinds}),
        );
    }
    record("response_item", timestamp, ordinal, payload)
}

fn assistant(timestamp: &str, ordinal: i64, text: &str) -> Value {
    record(
        "response_item",
        timestamp,
        ordinal,
        json!({
            "type": "message",
            "role": "assistant",
            "content": [{"type": "output_text", "text": text}],
        }),
    )
}

fn shell_call(timestamp: &str, ordinal: i64, cmd: &str) -> Value {
    record(
        "response_item",
        timestamp,
        ordinal,
        json!({
            "type": "function_call",
            "name": "shell",
            "arguments": json!({"cmd": cmd, "workdir": PROJECT_ALPHA}).to_string(),
            "call_id": format!("call_{ordinal}"),
        }),
    )
}

fn function_output(timestamp: &str, ordinal: i64, text: &str) -> Value {
    record(
        "response_item",
        timestamp,
        ordinal,
        json!({
            "type": "function_call_output",
            "call_id": format!("call_{}", ordinal - 1),
            "output": text,
        }),
    )
}

fn patch_call(timestamp: &str, ordinal: i64, input: &str) -> Value {
    record(
        "response_item",
        timestamp,
        ordinal,
        json!({
            "type": "custom_tool_call",
            "name": "apply_patch",
            "input": input,
            "call_id": format!("call_{ordinal}"),
        }),
    )
}

fn ids_of(results: &[SessionSummary]) -> Vec<&str> {
    results
        .iter()
        .map(|item| item.session_id.as_str())
        .collect()
}

fn search(query: &[&str], deep: bool, include_archived: bool) -> Vec<SessionSummary> {
    let opts = SearchOptions {
        query: query.iter().map(|part| (*part).to_string()).collect(),
        limit: 0,
        deep,
        include_archived,
        ..SearchOptions::default()
    };
    search_sessions_with(&[Arc::new(CodexAdapter)], &opts, None)
        .unwrap()
        .results
}

fn stub(path: PathBuf) -> SessionSummary {
    SessionSummary {
        harness: "codex".into(),
        session_id: "x".into(),
        path,
        cwd: String::new(),
        updated: parse_timestamp_str("2026-10-20T00:00:00Z").unwrap(),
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

fn obj(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn user_record(text: &str) -> Map<String, Value> {
    obj(json!({
        "type": "response_item",
        "payload": {
            "type": "message",
            "role": "user",
            "content": [{"type": "input_text", "text": text}],
        }
    }))
}

/// A single-segment raw zstd frame. `ruzstd` is decoder-only, so tests build
/// the frame themselves and never call the `zstd` CLI.
fn zstd_frame(data: &[u8]) -> Vec<u8> {
    assert!(data.len() <= 128 * 1024);
    let mut out = vec![0x28, 0xb5, 0x2f, 0xfd];
    let size = data.len();
    if size <= 255 {
        out.push(0x20);
        out.push(size as u8);
    } else {
        out.push(0x60);
        let stored = (size - 256) as u16;
        out.extend_from_slice(&stored.to_le_bytes());
    }
    let header = ((size as u32) << 3) | 1;
    out.extend_from_slice(&header.to_le_bytes()[..3]);
    out.extend_from_slice(data);
    out
}

fn write_home(home: &Path) {
    let sessions = home.join("sessions");
    let archived = home.join("archived_sessions");
    let main_path = rollout(&sessions, 10, 20, 9, 10, 5, SESSION_MAIN);
    let patch_both = "\
*** Begin Patch
*** Update File: src/handoff.ts
@@
-const limit = 100;
+const limit = 200;
*** Add File: docs/handoff.md
+# Handoff
*** End Patch
";
    let patch_one = "\
*** Begin Patch
*** Update File: src/handoff.ts
@@
-const limit = 200;
+const limit = 250;
*** End Patch
";
    write_jsonl(
        &main_path,
        &[
            meta(SESSION_MAIN, &ts(10, 20, 9, 10), 0, PROJECT_ALPHA, "Codex Desktop", json!("desktop"), "0.0.1-synthetic", Some("feature/handoff"), None, None),
            record("turn_context", &ts(10, 20, 9, 10), 1, json!({"cwd": PROJECT_ALPHA, "model": "synthetic-model-1"})),
            user(&ts(10, 20, 9, 10), 2, "# AGENTS.md instructions for /Users/example/project-alpha\n\n<INSTRUCTIONS>\nPrefer small diffs.\n</INSTRUCTIONS>", None),
            user(&ts(10, 20, 9, 10), 3, &format!("<environment_context>\n  <cwd>{PROJECT_ALPHA}</cwd>\n</environment_context>"), None),
            user(&ts(10, 20, 9, 11), 4, PROMPTS_MAIN[0], Some(vec!["user.text"])),
            record("event_msg", &ts(10, 20, 9, 11), 5, json!({"type": "user_message", "message": PROMPTS_MAIN[0]})),
            assistant(&ts(10, 20, 9, 12), 6, "I'll read the parser first."),
            shell_call(&ts(10, 20, 9, 12), 7, "sed -n '1,120p' src/handoff.ts"),
            function_output(&ts(10, 20, 9, 13), 8, "Parsed the handoff module. tool-output-needle"),
            patch_call(&ts(10, 20, 9, 14), 9, patch_both),
            user(&ts(10, 20, 9, 30), 11, PROMPTS_MAIN[1], None),
            record("turn_context", &ts(10, 20, 9, 31), 12, json!({"cwd": PROJECT_ALPHA, "model": "synthetic-model-1"})),
            user(&ts(10, 20, 9, 45), 13, PROMPTS_MAIN[2], None),
            record("compacted", &ts(10, 20, 10, 0), 14, json!({"message": COMPACT})),
            user(&ts(10, 20, 10, 2), 15, &format!("# Files mentioned by the user:\n\n## src/handoff.ts:1-40\n\n## My request for Codex:\n{}", PROMPTS_MAIN[3]), None),
            patch_call(&ts(10, 20, 10, 3), 16, patch_one),
            user(&ts(10, 20, 10, 4), 18, &format!("# Browser comments:\n\n## localhost:3000/preview\nComment:\n{}", PROMPTS_MAIN[4]), None),
            user(&ts(10, 20, 10, 5), 19, &format!("<in-app-browser-context url=\"http://localhost:3000/preview\">\nVisible text only.\n</in-app-browser-context>\n{}", PROMPTS_MAIN[5]), None),
            user(&ts(10, 20, 10, 5), 20, "<task-notification>\n<task-id>AB12CD</task-id>\n<status>completed</status>\n</task-notification>", None),
            user(&ts(10, 20, 10, 6), 21, "This must not become a prompt.", Some(vec!["context.environment"])),
            user(&ts(10, 20, 10, 6), 22, "/review", None),
            assistant(&ts(10, 20, 10, 7), 23, "All bounded and ready."),
            record("response_item", &ts(10, 20, 10, 7), 24, json!({"type": "reasoning", "content": [{"type": "reasoning_text", "text": "Synthetic reasoning."}]})),
            record("token_usage_record", &ts(10, 20, 10, 8), 25, json!({"input_tokens": 10, "output_tokens": 5})),
        ],
    );
    append_bytes(&main_path, b"{not-json\n");
    append_bytes(&main_path, b"\xff\xfe\n");
    append_bytes(
        &main_path,
        b"{\"timestamp\": \"2026-10-20T10:09:00Z\", \"type\": \"response_item\", \"ordinal\": 26, \"payload\": {\"type\": \"message\", \"role\": \"user\", \"content\": [{\"type\": \"input_text\", \"text\": \"truncated prompt\"",
    );

    let root_records = vec![
        meta(
            SESSION_RESUMED,
            &ts(9, 28, 17, 36),
            0,
            PROJECT_RESUME,
            "codex-tui",
            json!("cli"),
            "0.0.1-synthetic",
            Some("main"),
            None,
            None,
        ),
        record(
            "turn_context",
            &ts(9, 28, 17, 36),
            1,
            json!({"cwd": PROJECT_RESUME, "model": "synthetic-model-1"}),
        ),
        user(
            &ts(9, 28, 17, 40),
            2,
            "Draft the rollout resume plan.",
            None,
        ),
        user(&ts(9, 28, 17, 41), 3, "继续", None),
        assistant(&ts(9, 28, 17, 42), 4, "Drafted the plan."),
        user(&ts(9, 28, 17, 50), 5, "Abandoned rewrite attempt.", None),
        assistant(&ts(9, 28, 17, 51), 6, "Abandoned response."),
    ];
    let byte_cap: u64 = root_records
        .iter()
        .filter(|record| record["ordinal"].as_i64().unwrap() < 4)
        .map(|record| record.to_string().len() as u64 + 1)
        .sum();
    let root_path = rollout(&sessions, 9, 28, 17, 36, 10, SESSION_RESUMED);
    write_jsonl(&root_path, &root_records);
    let tip_name = format!("{SESSION_RESUMED}_{SEGMENT_RESUMED}");
    write_jsonl(
        &rollout(&sessions, 10, 25, 11, 0, 0, &tip_name),
        &[
            meta(
                SESSION_RESUMED,
                &ts(10, 25, 11, 0),
                4,
                PROJECT_RESUME,
                "codex-web-gui",
                json!("vscode"),
                "0.0.1-synthetic",
                Some("dev"),
                Some(json!({
                    "thread_id": SESSION_RESUMED,
                    "end_ordinal_exclusive": 4,
                    "end_byte_offset": byte_cap,
                })),
                None,
            ),
            record(
                "turn_context",
                &ts(10, 25, 11, 0),
                5,
                json!({"cwd": PROJECT_RESUME, "model": "synthetic-model-2"}),
            ),
            user(
                &ts(10, 25, 11, 5),
                6,
                "Resume from the compacted state.",
                None,
            ),
            record(
                "compacted",
                &ts(10, 25, 11, 8),
                7,
                json!({"message": RESUMED_COMPACT}),
            ),
            assistant(
                &ts(10, 25, 11, 12),
                8,
                "Resumed with the compacted summary.",
            ),
        ],
    );

    write_jsonl(
        &rollout(&sessions, 10, 27, 15, 0, 0, SESSION_PLAIN),
        &[
            meta(
                SESSION_PLAIN,
                &ts(10, 27, 15, 0),
                0,
                PROJECT_GAMMA,
                "codex-tui",
                json!("cli"),
                "0.0.2-synthetic",
                None,
                None,
                None,
            ),
            record(
                "turn_context",
                &ts(10, 27, 15, 0),
                1,
                json!({"cwd": PROJECT_GAMMA, "model": "synthetic-model-1"}),
            ),
            user(
                &ts(10, 27, 15, 5),
                2,
                "Investigate the migration drift in project gamma.",
                None,
            ),
            assistant(
                &ts(10, 27, 15, 20),
                3,
                "Checking the migration ledger. deep-only-needle found here.",
            ),
            assistant(&ts(10, 27, 15, 30), 4, "API error: quota exceeded."),
        ],
    );
    write_jsonl(
        &rollout(&sessions, 10, 24, 8, 0, 0, SESSION_SUBAGENT),
        &[
            meta(
                SESSION_SUBAGENT,
                &ts(10, 24, 8, 0),
                0,
                PROJECT_BETA,
                "codex-tui",
                json!({"subagent": {"parent_thread_id": SESSION_MAIN}}),
                "0.0.2-synthetic",
                None,
                None,
                Some("subagent"),
            ),
            user(
                &ts(10, 24, 8, 1),
                2,
                "Subagent scratch work. subagent-only-needle.",
                None,
            ),
            assistant(&ts(10, 24, 8, 2), 3, "Subagent output."),
        ],
    );
    write_jsonl(
        &rollout(&archived, 10, 21, 9, 30, 0, SESSION_ARCHIVED),
        &[
            meta(
                SESSION_ARCHIVED,
                &ts(10, 21, 9, 30),
                0,
                PROJECT_BETA,
                "codex-tui",
                json!("cli"),
                "0.0.1-synthetic",
                Some("release/1.0"),
                None,
                None,
            ),
            record(
                "turn_context",
                &ts(10, 21, 9, 30),
                1,
                json!({"cwd": PROJECT_BETA, "model": "synthetic-model-1"}),
            ),
            user(
                &ts(10, 21, 9, 35),
                2,
                "The archived-needle lives here.",
                None,
            ),
            assistant(&ts(10, 21, 10, 5), 3, "Archived work."),
        ],
    );

    write_jsonl(
        &home.join("session_index.jsonl"),
        &[
            json!({"id": SESSION_MAIN, "thread_name": TITLE_MAIN, "updated_at": epoch_ms(10, 20, 10, 8)}),
            json!({"id": SESSION_ARCHIVED, "thread_name": TITLE_ARCHIVED, "updated_at": epoch_ms(10, 21, 10, 5)}),
            json!({"id": SESSION_SUBAGENT, "thread_name": "Subagent task", "updated_at": epoch_ms(10, 24, 8, 2)}),
            json!({"id": SESSION_PLAIN, "thread_name": "继续", "updated_at": epoch_ms(10, 27, 15, 30)}),
            json!({"id": "c0de00ff-ffff-4fff-8fff-ffffffffffff", "thread_name": "Stale index entry that has no rollout", "updated_at": epoch_ms(10, 1, 0, 0)}),
            json!({"id": "blank-title", "thread_name": "", "updated_at": epoch_ms(10, 1, 0, 0)}),
        ],
    );
    write_text(
        &home.join("history.jsonl"),
        "{\"text\": \"Legacy history entry that must never be listed.\"}\n",
    );
    write_text(
        &sessions.join("notes.jsonl"),
        "{\"text\": \"not a rollout\"}\n",
    );
    write_text(
        &sessions
            .join("2026")
            .join("10")
            .join("20")
            .join("rollout-2026-10-20T00-00-00-not-a-uuid.jsonl"),
        "{\"text\": \"bad name\"}\n",
    );
}

fn summary_by_id(adapter: &CodexAdapter, session_id: &str) -> SessionSummary {
    adapter
        .iter_session_paths()
        .unwrap()
        .into_iter()
        .map(|path| adapter.summarize(&path))
        .filter_map(Result::ok)
        .find(|summary| summary.session_id == session_id)
        .unwrap_or_else(|| panic!("missing session {session_id}"))
}

#[test]
fn registry_lists_codex_as_ready() {
    let adapter = lookup_harness("chatgpt-codex").unwrap();
    assert_eq!(adapter.name(), "codex");
    assert_eq!(lookup_harness("CODEX").unwrap().name(), "codex");
    assert_eq!(adapter.aliases(), ["codex", "chatgpt-codex"]);
    assert_eq!(adapter.variants(), "desktop, ide, cli");
    assert_eq!(adapter.store_hint(), "~/.codex");
    assert!(PLANNED.iter().all(|planned| planned.name != "codex"));

    let matched: Vec<_> = harness_rows()
        .into_iter()
        .filter(|row| row["name"] == "codex")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["variants"], "desktop, ide, cli");
    assert_eq!(matched[0]["store"], "~/.codex");
    assert_eq!(matched[0]["aliases"], "codex, chatgpt-codex");
}

#[test]
fn empty_home_env_falls_through_to_dot_codex() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let previous = std::env::var(HOME_ENV).ok();
    set_env(HOME_ENV, "");
    let _restore = RestoreEnv { home: previous };
    let home = CodexAdapter.home();
    assert!(home.ends_with(".codex"));
}

#[test]
fn parser_keeps_real_requests_and_drops_wrappers() {
    assert_eq!(
        prompt_from_record(&user_record(
            "<system-reminder>hide</system-reminder>\nKeep this request."
        )),
        "Keep this request."
    );
    assert_eq!(
        prompt_from_record(&user_record("<skill>\nname: demo\nDo not run")),
        ""
    );
    assert_eq!(
        prompt_from_record(&user_record("## Referenced ChatGPT conversation:\nhello")),
        ""
    );
    assert_eq!(prompt_from_record(&user_record("/review")), "");
    assert_eq!(
        prompt_from_record(&user_record("/review extra")),
        "/review extra"
    );
    assert_eq!(
        prompt_from_record(&user_record(
            "Visible\n<in-app-browser-context url=\"x\">\nsecret"
        )),
        "Visible"
    );
    assert_eq!(
        prompt_from_record(&user_record("# AGENTS.md instructions\n\nbody")),
        ""
    );
    assert_eq!(
        prompt_from_record(&user_record(
            "# Files mentioned by the user:\n\ncode\n\n## My request for Codex:\nTighten the digest tests."
        )),
        "Tighten the digest tests."
    );

    let source_only = obj(json!({"source": {"subagent": {"parent_thread_id": "p"}}}));
    let thread_only = obj(json!({"thread_source": "subagent", "source": "cli"}));
    let normal = obj(json!({"source": "desktop", "thread_source": "user"}));
    assert!(is_subagent(&source_only));
    assert!(is_subagent(&thread_only));
    assert!(!is_subagent(&normal));

    let function = obj(json!({
        "type": "function_call",
        "name": "apply_patch",
        "arguments": "{\"cmd\":\"ls\"}",
    }));
    match tool_args(&function) {
        ToolArgs::Object(map) => assert_eq!(map.get("cmd").and_then(Value::as_str), Some("ls")),
        ToolArgs::Text(_) => panic!("function_call arguments are parsed objects"),
    }
}

#[test]
fn shared_store_covers_plain_jsonl_stitch_archive_and_bad_lines() {
    let dir = tempfile::tempdir().unwrap();
    write_home(dir.path());
    lock_home(dir.path(), |adapter| {
        assert_eq!(adapter.home(), dir.path());
        let roots = adapter.session_roots();
        assert_eq!(roots[0], dir.path().join("sessions"));
        assert_eq!(roots[1], dir.path().join("archived_sessions"));

        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths.len(), 5);
        assert!(paths
            .iter()
            .all(|path| path.extension().and_then(|ext| ext.to_str()) == Some("jsonl")));
        assert!(!paths.iter().any(|path| {
            let name = path.file_name().unwrap().to_string_lossy();
            name.contains(SESSION_RESUMED) && !name.contains(SEGMENT_RESUMED)
        }));
        let subagent_path = paths
            .iter()
            .find(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .contains(SESSION_SUBAGENT)
            })
            .unwrap();
        let err = adapter.summarize(subagent_path).unwrap_err();
        assert!(matches!(err, FmsError::Parse(_)));
        assert!(err
            .to_string()
            .contains("codex subagent session is not resumable"));
        assert!(err.to_string().contains(SESSION_SUBAGENT));

        let main = summary_by_id(adapter, SESSION_MAIN);
        assert_eq!(main.short_ref(), "codex:c0de0001");
        assert_eq!(main.title, TITLE_MAIN);
        assert_eq!(main.first_prompt, PROMPTS_MAIN[0]);
        assert_eq!(main.last_prompt, PROMPTS_MAIN[5]);
        assert_eq!(main.cwd, PROJECT_ALPHA);
        assert_eq!(main.branch, "feature/handoff");
        assert_eq!(main.model, "synthetic-model-1");
        assert_eq!(main.entrypoint, "desktop");
        assert_eq!(main.version, "0.0.1-synthetic");
        assert!(!main.archived);
        assert_eq!(main.variants, "desktop, ide, cli");
        assert_eq!(iso(main.started).as_deref(), Some("2026-10-20T09:10:00Z"));
        assert_eq!(
            iso(Some(main.updated)).as_deref(),
            Some("2026-10-20T10:09:00Z")
        );
        assert_eq!(
            main.size_bytes,
            std::fs::metadata(&main.path).unwrap().len()
        );
        assert_eq!(
            adapter.resume_argv(&main).unwrap(),
            vec![
                "codex".to_string(),
                "resume".to_string(),
                SESSION_MAIN.to_string()
            ]
        );
        assert!(adapter.owns(&main.path));
        assert_eq!(adapter.find("c0de0001").unwrap().len(), 1);

        let prompts: Vec<_> = adapter.iter_prompts(&main).unwrap().collect();
        assert_eq!(
            prompts
                .iter()
                .map(|prompt| prompt.text.as_str())
                .collect::<Vec<_>>(),
            PROMPTS_MAIN
        );
        assert_eq!(
            iso(prompts[0].timestamp).as_deref(),
            Some("2026-10-20T09:11:00Z")
        );
        assert_eq!(
            iso(prompts[5].timestamp).as_deref(),
            Some("2026-10-20T10:05:00Z")
        );

        let detail = adapter.load(&main).unwrap();
        assert_eq!(
            iso(Some(detail.summary.updated)).as_deref(),
            Some("2026-10-20T10:09:00Z")
        );
        assert_eq!(detail.turn_count, 6);
        assert!(detail.todos.is_empty());
        assert_eq!(detail.compact_summary, COMPACT);
        assert_eq!(detail.tool_counts.get("apply_patch"), Some(&2));
        assert_eq!(detail.tool_counts.get("shell"), Some(&1));
        assert_eq!(
            detail
                .edited_files
                .iter()
                .map(|file| (file.path.as_str(), file.count))
                .collect::<Vec<_>>(),
            vec![
                ("/Users/example/project-alpha/src/handoff.ts", 2),
                ("/Users/example/project-alpha/docs/handoff.md", 1),
            ]
        );
        assert_eq!(detail.recent_tools.len(), 3);
        assert_eq!(detail.recent_tools[0].name, "shell");
        assert_eq!(
            detail.recent_tools[0].detail,
            "sed -n '1,120p' src/handoff.ts"
        );
        assert_eq!(
            iso(detail.recent_tools[0].timestamp).as_deref(),
            Some("2026-10-20T09:12:00Z")
        );
        assert_eq!(
            detail.recent_tools[1].detail,
            "src/handoff.ts, docs/handoff.md"
        );
        assert_eq!(
            iso(detail.recent_tools[1].timestamp).as_deref(),
            Some("2026-10-20T09:14:00Z")
        );
        assert_eq!(detail.recent_tools[2].detail, "src/handoff.ts");
        assert_eq!(
            iso(detail.recent_tools[2].timestamp).as_deref(),
            Some("2026-10-20T10:03:00Z")
        );
        let hover = &detail.exchanges[detail.exchanges.len() - 2];
        assert_eq!(hover.user_text, PROMPTS_MAIN[4]);
        assert!(hover.assistant_texts.is_empty());
        assert!(hover.tools.is_empty());
        let preview = detail.exchanges.last().unwrap();
        assert_eq!(preview.user_text, PROMPTS_MAIN[5]);
        assert_eq!(preview.assistant_texts, vec!["All bounded and ready."]);
        assert!(preview.tools.is_empty());

        let resumed = summary_by_id(adapter, SESSION_RESUMED);
        let resumed_name = resumed.path.file_name().unwrap().to_string_lossy();
        assert!(resumed_name.contains(SEGMENT_RESUMED));
        assert_eq!(adapter.session_id_for(&resumed.path), SESSION_RESUMED);
        assert_eq!(resumed.first_prompt, "Draft the rollout resume plan.");
        assert_eq!(resumed.last_prompt, "Resume from the compacted state.");
        assert_eq!(resumed.title, "Resume from the compacted state.");
        assert_eq!(resumed.entrypoint, "ide");
        assert_eq!(resumed.branch, "dev");
        assert_eq!(resumed.model, "synthetic-model-2");
        assert_eq!(resumed.cwd, PROJECT_RESUME);
        assert_eq!(
            iso(resumed.started).as_deref(),
            Some("2026-09-28T17:36:00Z")
        );
        assert_eq!(
            iso(Some(resumed.updated)).as_deref(),
            Some("2026-10-25T11:12:00Z")
        );
        let resumed_prompts: Vec<_> = adapter
            .iter_prompts(&resumed)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect();
        assert_eq!(
            resumed_prompts,
            vec![
                "Draft the rollout resume plan.".to_string(),
                "继续".to_string(),
                "Resume from the compacted state.".to_string(),
            ]
        );
        let resumed_detail = adapter.load(&resumed).unwrap();
        assert_eq!(resumed_detail.turn_count, 3);
        assert_eq!(resumed_detail.compact_summary, RESUMED_COMPACT);
        assert_eq!(resumed_detail.summary.entrypoint, "ide");
        assert_eq!(resumed_detail.summary.branch, "dev");
        let resumed_users: Vec<_> = resumed_detail
            .exchanges
            .iter()
            .map(|exchange| exchange.user_text.as_str())
            .collect();
        assert_eq!(
            resumed_users,
            vec![
                "Draft the rollout resume plan.",
                "继续",
                "Resume from the compacted state.",
            ]
        );
        assert_eq!(
            resumed_detail.exchanges.last().unwrap().assistant_texts,
            vec!["Resumed with the compacted summary."]
        );
        assert!(!adapter
            .contains(&resumed, &["Drafted the plan.".into()])
            .unwrap());
        assert!(!adapter
            .contains(&resumed, &["Abandoned rewrite attempt.".into()])
            .unwrap());
        assert!(adapter
            .contains(&resumed, &["Draft the rollout resume plan.".into()])
            .unwrap());
        assert!(adapter
            .contains(&resumed, &["Resumed with the compacted summary.".into()])
            .unwrap());

        let plain = summary_by_id(adapter, SESSION_PLAIN);
        assert_eq!(
            plain.title,
            "Investigate the migration drift in project gamma."
        );
        assert_eq!(plain.first_prompt, plain.title);
        assert_eq!(plain.last_prompt, plain.title);
        assert_eq!(plain.entrypoint, "cli");
        assert_eq!(plain.version, "0.0.2-synthetic");
        assert_eq!(plain.branch, "");
        assert_eq!(
            iso(Some(plain.updated)).as_deref(),
            Some("2026-10-27T15:30:00Z")
        );
        let plain_detail = adapter.load(&plain).unwrap();
        assert_eq!(plain_detail.turn_count, 1);
        assert_eq!(
            plain_detail.exchanges[0].assistant_texts,
            vec![
                "Checking the migration ledger. deep-only-needle found here.".to_string(),
                "API error: quota exceeded.".to_string(),
            ]
        );

        let archived = summary_by_id(adapter, SESSION_ARCHIVED);
        assert!(archived.archived);
        assert_eq!(archived.title, TITLE_ARCHIVED);
        assert_eq!(archived.branch, "release/1.0");
        assert_eq!(
            iso(Some(archived.updated)).as_deref(),
            Some("2026-10-21T10:05:00Z")
        );
        assert_eq!(
            adapter.resume_argv(&archived).unwrap(),
            vec![
                "codex".to_string(),
                "resume".to_string(),
                SESSION_ARCHIVED.to_string()
            ]
        );

        assert_eq!(
            ids_of(&search(&[], false, false)),
            vec![SESSION_PLAIN, SESSION_RESUMED, SESSION_MAIN]
        );
        assert_eq!(
            ids_of(&search(&[], false, true)),
            vec![
                SESSION_PLAIN,
                SESSION_RESUMED,
                SESSION_ARCHIVED,
                SESSION_MAIN
            ]
        );
        assert_eq!(
            ids_of(&search(&["main-only-needle"], false, false)),
            vec![SESSION_MAIN]
        );
        assert!(search(&["tool-output-needle"], false, false).is_empty());
        assert_eq!(
            ids_of(&search(&["tool-output-needle"], true, false)),
            vec![SESSION_MAIN]
        );
        assert!(search(&["deep-only-needle"], false, false).is_empty());
        assert_eq!(
            ids_of(&search(&["deep-only-needle"], true, false)),
            vec![SESSION_PLAIN]
        );
        assert!(search(&["archived-needle"], true, false).is_empty());
        assert_eq!(
            ids_of(&search(&["archived-needle"], true, true)),
            vec![SESSION_ARCHIVED]
        );
        assert!(search(&["subagent-only-needle"], true, true).is_empty());
        assert!(search(&["Drafted the plan."], true, true).is_empty());
        assert!(search(&["Abandoned rewrite attempt."], true, true).is_empty());
        assert!(search(&["Legacy history entry"], true, true).is_empty());
        assert!(search(&["Stale index entry"], true, true).is_empty());

        let latest = search_sessions_with(
            &[Arc::new(CodexAdapter)],
            &SearchOptions {
                limit: 1,
                latest: true,
                ..SearchOptions::default()
            },
            None,
        )
        .unwrap();
        assert_eq!(latest.results[0].session_id, SESSION_PLAIN);

        let doc = doctor_with(&[Arc::new(CodexAdapter)], false);
        let store = &doc["stores"][0];
        assert_eq!(store["candidates"], 5);
        assert_eq!(store["readable"], 4);
        assert_eq!(store["skipped"], 1);
        assert_eq!(store["issues"][0]["reason"], "parse-error");
        assert_eq!(store["issues"][0]["count"], 1);
        assert_eq!(
            store["issues"][0]["detail"],
            "codex subagent session is not resumable: <session>"
        );
    });
}

#[test]
fn ordinal_dedupe_lists_a_repeated_prompt_once() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    let session = SESSION_DEDUP;
    write_jsonl(
        &rollout(&sessions, 10, 1, 1, 0, 0, session),
        &[
            meta(
                session,
                &ts(10, 1, 1, 0),
                0,
                "/tmp/dedup",
                "codex-tui",
                json!("cli"),
                "0",
                None,
                None,
                None,
            ),
            user(&ts(10, 1, 1, 1), 1, "keep-once", None),
        ],
    );
    let tip = format!("{session}_{SEGMENT_DEDUP}");
    write_jsonl(
        &rollout(&sessions, 10, 2, 1, 0, 0, &tip),
        &[
            meta(
                session,
                &ts(10, 2, 1, 0),
                2,
                "/tmp/dedup",
                "codex-tui",
                json!("cli"),
                "0",
                None,
                Some(json!({"thread_id": session, "end_ordinal_exclusive": 2})),
                None,
            ),
            user(&ts(10, 2, 1, 1), 1, "drop-me", None),
            user(&ts(10, 2, 1, 2), 3, "second-segment", None),
        ],
    );
    lock_home(dir.path(), |adapter| {
        let summary = summary_by_id(adapter, session);
        let prompts: Vec<_> = adapter
            .iter_prompts(&summary)
            .unwrap()
            .map(|prompt| prompt.text)
            .collect();
        assert_eq!(
            prompts,
            vec!["keep-once".to_string(), "second-segment".to_string()]
        );
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 3);
        assert_eq!(detail.exchanges[1].user_text, "drop-me");
    });
}

#[test]
fn compressed_rollout_decodes_without_the_zstd_cli() {
    let dir = tempfile::tempdir().unwrap();
    let sessions = dir.path().join("sessions");
    let plain_path = rollout(&sessions, 10, 23, 9, 0, 0, SESSION_ZSTD);
    let records = vec![
        meta(
            SESSION_ZSTD,
            &ts(10, 23, 9, 0),
            0,
            PROJECT_BETA,
            "Codex Desktop",
            json!("desktop"),
            "0.0.1-synthetic",
            Some("dev"),
            None,
            None,
        ),
        record(
            "turn_context",
            &ts(10, 23, 9, 0),
            1,
            json!({"cwd": PROJECT_BETA, "model": "synthetic-model-1"}),
        ),
        user(
            &ts(10, 23, 9, 1),
            2,
            "Compressed rollout survives decompression.",
            None,
        ),
        assistant(
            &ts(10, 23, 9, 5),
            3,
            "Decompressed without writing. zstd-only-needle",
        ),
    ];
    let mut plain = String::new();
    for record in &records {
        plain.push_str(&record.to_string());
        plain.push('\n');
    }
    let frame = zstd_frame(plain.as_bytes());
    let zst_path = plain_path.with_extension("jsonl.zst");
    if let Some(parent) = zst_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&zst_path, &frame).unwrap();
    assert!(!plain_path.exists());
    assert_eq!(
        decompress_head(&zst_path, plain.len() + 32).unwrap(),
        plain.as_bytes()
    );

    lock_home(dir.path(), |adapter| {
        let paths = adapter.iter_session_paths().unwrap();
        assert_eq!(paths.len(), 1);
        assert!(paths[0].to_string_lossy().ends_with(".jsonl.zst"));
        let summary = adapter.summarize(&paths[0]).unwrap();
        assert_eq!(summary.session_id, SESSION_ZSTD);
        assert_eq!(
            summary.first_prompt,
            "Compressed rollout survives decompression."
        );
        assert_eq!(summary.entrypoint, "desktop");
        assert_eq!(summary.branch, "dev");
        assert_eq!(summary.size_bytes, frame.len() as u64);
        assert_eq!(
            iso(Some(summary.updated)).as_deref(),
            Some("2026-10-23T09:05:00Z")
        );
        assert!(adapter
            .contains(&summary, &["zstd-only-needle".into()])
            .unwrap());
        assert_eq!(
            ids_of(&search(&["zstd-only-needle"], true, false)),
            vec![SESSION_ZSTD]
        );
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert_eq!(
            detail.exchanges[0].assistant_texts[0],
            "Decompressed without writing. zstd-only-needle"
        );
    });
}

#[test]
fn corrupt_zstd_is_a_parse_error_and_contains_is_false() {
    let dir = tempfile::tempdir().unwrap();
    let path = rollout(&dir.path().join("sessions"), 10, 23, 9, 0, 0, SESSION_ZSTD)
        .with_extension("jsonl.zst");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, [0u8, 1, 2, 3, 4]).unwrap();
    lock_home(dir.path(), |adapter| {
        let err = adapter.summarize(&path).unwrap_err();
        assert!(err.to_string().contains("decompress"), "{err}");
        assert!(!adapter
            .contains(&stub(path.clone()), &["hello".into()])
            .unwrap());
        assert!(adapter.contains(&stub(path), &[]).unwrap());
    });
}

#[test]
fn index_epoch_is_the_updated_time_when_records_have_none() {
    let dir = tempfile::tempdir().unwrap();
    let session = "c0de000a-aaaa-4aaa-8aaa-aaaaaaaaaaaa";
    write_jsonl(
        &rollout(&dir.path().join("sessions"), 10, 1, 0, 0, 0, session),
        &[
            record(
                "session_meta",
                "",
                0,
                json!({"id": session, "cwd": "/tmp/epoch", "originator": "Codex Desktop", "cli_version": "0", "source": "desktop"}),
            ),
            record(
                "response_item",
                "",
                1,
                json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": "No timestamps here."}]}),
            ),
        ],
    );
    write_jsonl(
        &dir.path().join("session_index.jsonl"),
        &[
            json!({"id": session, "thread_name": "Epoch indexed title", "updated_at": epoch_ms(10, 1, 0, 0)}),
        ],
    );
    lock_home(dir.path(), |adapter| {
        let summary = summary_by_id(adapter, session);
        assert_eq!(summary.title, "Epoch indexed title");
        assert_eq!(
            iso(Some(summary.updated)).as_deref(),
            Some("2026-10-01T00:00:00Z")
        );
        assert_eq!(
            iso(summary.started).as_deref(),
            Some("2026-10-01T00:00:00Z")
        );
    });
}

#[test]
fn live_scan_reads_sqlite_and_multi_mb_backward_lifecycle() {
    use crate::live::{LivePhase, LiveScanOptions, LiveSignalKind};
    use rusqlite::Connection;

    let dir = tempfile::TempDir::new().unwrap();
    let rollout_desktop = dir.path().join("sessions/2026/12/20/rollout-desktop.jsonl");
    let rollout_cli = dir.path().join("sessions/2026/12/20/rollout-cli.jsonl");
    std::fs::create_dir_all(rollout_desktop.parent().unwrap()).unwrap();

    // Write > 2.2 MB rollout where `task_started` is well before the 16KB tail
    let mut big = String::new();
    big.push_str(
        &json!({
            "type": "event_msg",
            "timestamp": "2026-12-20T10:00:00Z",
            "payload": { "type": "task_started", "turn_id": "turn_big" }
        })
        .to_string(),
    );
    big.push('\n');
    let pad = json!({
        "type": "response_item",
        "timestamp": "2026-12-20T10:00:05Z",
        "payload": { "type": "message", "role": "assistant", "content": "x".repeat(800) }
    })
    .to_string();
    while big.len() < 2_200_000 {
        big.push_str(&pad);
        big.push('\n');
    }
    // Even if custom_tool_call says status="completed" on the call message itself, no output arrived
    big.push_str(
        &json!({
            "type": "response_item",
            "timestamp": "2026-12-20T10:01:00Z",
            "payload": { "type": "custom_tool_call", "call_id": "call_1", "name": "exec_command", "status": "completed" }
        })
        .to_string(),
    );
    big.push('\n');
    std::fs::write(&rollout_desktop, big).unwrap();

    // CLI thread with completed turn and prose mentioning "permission" (must NOT false-positive!)
    let cli_lines = [
        json!({
            "type": "event_msg",
            "timestamp": "2026-12-20T09:00:00Z",
            "payload": { "type": "task_started", "turn_id": "turn_cli" }
        }),
        json!({
            "type": "response_item",
            "timestamp": "2026-12-20T09:00:10Z",
            "payload": { "type": "message", "role": "assistant", "content": "Checking permission logic in src." }
        }),
        json!({
            "type": "event_msg",
            "timestamp": "2026-12-20T09:01:00Z",
            "payload": { "type": "task_complete", "turn_id": "turn_cli", "last_agent_message": "Done" }
        }),
    ];
    std::fs::write(
        &rollout_cli,
        cli_lines
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n")
            + "\n",
    )
    .unwrap();

    let db_path = dir.path().join("state_5.sqlite");
    {
        let conn = Connection::open(&db_path).unwrap();
        conn.execute(
            "CREATE TABLE threads (
                id TEXT PRIMARY KEY,
                title TEXT,
                name TEXT,
                cwd TEXT,
                rollout_path TEXT,
                source TEXT,
                thread_source TEXT,
                archived INTEGER,
                updated_at_ms INTEGER,
                preview TEXT,
                cli_version TEXT,
                originator TEXT
            )",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            rusqlite::params![
                "th-desktop",
                "Big active turn",
                "",
                "/Users/example/app",
                rollout_desktop.to_string_lossy().to_string(),
                "desktop",
                "user",
                0i64,
                1766224860000i64,
                "Running",
                "0.1.0",
                "Codex Desktop"
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            rusqlite::params![
                "th-cli",
                "CLI permission discussion",
                "",
                "/Users/example/cli",
                rollout_cli.to_string_lossy().to_string(),
                "cli",
                "user",
                0i64,
                1766221260000i64,
                "Done",
                "0.1.0",
                "codex-tui"
            ],
        )
        .unwrap();
    }

    lock_home(dir.path(), |adapter| {
        let sessions = adapter.live_scan(&LiveScanOptions::default()).unwrap();
        assert_eq!(sessions.len(), 2);

        let desk = sessions
            .iter()
            .find(|s| s.session_id == "th-desktop")
            .unwrap();
        assert_eq!(desk.form, "gui");
        assert_eq!(desk.phase, LivePhase::Running);
        assert!(desk.unfinished);
        assert_eq!(desk.signal.kind, LiveSignalKind::ToolRunning);

        let cli = sessions.iter().find(|s| s.session_id == "th-cli").unwrap();
        assert_eq!(cli.form, "cli");
        assert_eq!(cli.phase, LivePhase::Done);
        assert!(!cli.unfinished);
        assert!(!cli.has_pending_approval);
    });
}
