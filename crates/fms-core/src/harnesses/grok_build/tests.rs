use super::store::{self, HOME_ENV};
use super::GrokBuildAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{search_sessions_with, SearchOptions};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const MAIN: &str = "9a0b1c01-1111-4a1b-8c1d-111111111111";
const AUX: &str = "9a0b1c02-2222-4b2c-9d2e-222222222222";
const PLAIN: &str = "9a0b1c03-3333-4c3d-9e4f-333333333333";
const GAMMA: &str = "9a0b1c04-4444-4d4e-8f5a-444444444444";
const SUB: &str = "9a0b1c05-5555-4e5f-9a6b-555555555555";
const EMPTY: &str = "9a0b1c06-6666-4f6a-8b7c-666666666666";
const MARKER: &str = "9a0b1c07-7777-4a7b-9c8d-777777777777";
const TINY: &str = "9a0b1c08-8888-4a8b-8c9d-888888888888";
const ZERO: &str = "9a0b1c09-9999-4b9c-9d0e-999999999999";
const KIND: &str = "9a0b1c0a-aaaa-4c0d-8e1f-aaaaaaaaaaaa";
const EDGE: &str = "9a0b1c0b-bbbb-4d1e-9f2a-bbbbbbbbbbbb";
const CORRUPT: &str = "9a0b1c0c-cccc-4e2f-8a3b-cccccccccccc";
const PLUS: &str = "9a0b1c0d-dddd-4f3a-8b4c-dddddddddddd";
const DIVERGE_DIR: &str = "dir-diverge";
const DIVERGE_ID: &str = "custom-info-id-0001";

const CWD_ALPHA: &str = "/Users/example/project-alpha";
const CWD_AUX: &str = "/Users/example/project-aux";
const CWD_DELTA: &str = "/Users/example/project-delta";
const CWD_GAMMA: &str = "/Users/example/project-gamma";
const CWD_DECOY: &str = "/Users/example/should-not-win";
const CWD_PLUS: &str = "/tmp/a+b%ZZ";
const GROUP_ALPHA: &str = "%2FUsers%2Fexample%2Fproject-alpha";
const GROUP_GAMMA: &str = "%2FUsers%2Fexample%2Fproject-gamma";
const GROUP_PLUS: &str = "%2Ftmp%2Fa+b%ZZ";
const GROUP_DELTA: &str = "project-delta-9f2c";

const REFACTOR: &str = "Please refactor the handoff digest. main-needle";
const TIGHTEN: &str = "Tighten the digest tests.";
const REVIEW_SENTENCE: &str = "Please /review the diff";
const IMAGE_TEXT: &str = "[Image #1] Inspect the preview.";
const JOINED: &str = "Please summarize\nthe handoff.";
const SPLIT_JOIN: &str = "Alpha piece\nBeta piece";
const KEEP: &str = "Keep this sentence.";
const COMPACT: &str =
    "This session is being continued from a previous conversation.\n\nBound the digest.";
const GAMMA_PROMPT: &str = "A gamma prompt that must not become the title.";
const PLAIN_PROMPT: &str = "Investigate the migration drift in project delta.";
const AUX_DRAFT: &str = "Draft the migration notes.";
const CORRUPT_PROMPT: &str = "Recovered from a corrupt summary.";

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
    // SAFETY: `ENV_LOCK` serializes every test that reads or writes the Grok home.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn lock_home<T>(home: &Path, body: impl FnOnce(&GrokBuildAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let previous = std::env::var(HOME_ENV).ok();
    set_env(HOME_ENV, &home.to_string_lossy());
    let _restore = RestoreEnv { home: previous };
    body(&GrokBuildAdapter)
}

fn with_fixture<T>(body: impl FnOnce(&GrokBuildAdapter, &Path) -> T) -> T {
    let dir = tempfile::TempDir::new().unwrap();
    build_home(dir.path());
    lock_home(dir.path(), |adapter| body(adapter, dir.path()))
}

fn stamp(day: u32, hour: u32, min: u32, sec: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 10, day, hour, min, sec).unwrap()
}

fn iso(at: DateTime<Utc>) -> String {
    crate::util::to_iso(Some(at)).unwrap()
}

fn touch(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn write_text(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn write_json(path: &Path, value: &Value) {
    write_text(
        path,
        &format!("{}\n", serde_json::to_string_pretty(value).unwrap()),
    );
}

fn write_lines(path: &Path, lines: &[String], trailer: &str) {
    let mut body = lines.join("\n");
    if !lines.is_empty() {
        body.push('\n');
    }
    body.push_str(trailer);
    write_text(path, &body);
}

fn line(value: &Value) -> String {
    serde_json::to_string(value).unwrap()
}

struct SummarySpec<'a> {
    id: &'a str,
    cwd: Option<&'a str>,
    title: &'a str,
    summary_text: &'a str,
    model: &'a str,
    branch: &'a str,
    created: DateTime<Utc>,
    updated: DateTime<Utc>,
    kind: Option<&'a str>,
    parent: Option<&'a str>,
}

fn write_summary(path: &Path, spec: SummarySpec<'_>) {
    let mut info = Map::new();
    info.insert("id".into(), json!(spec.id));
    if let Some(cwd) = spec.cwd {
        info.insert("cwd".into(), json!(cwd));
    }
    let mut data = Map::new();
    data.insert("info".into(), Value::Object(info));
    data.insert("generated_title".into(), json!(spec.title));
    data.insert("session_summary".into(), json!(spec.summary_text));
    data.insert("created_at".into(), json!(iso(spec.created)));
    data.insert("updated_at".into(), json!(iso(spec.updated)));
    data.insert("last_active_at".into(), json!(iso(spec.updated)));
    data.insert("current_model_id".into(), json!(spec.model));
    data.insert("head_branch".into(), json!(spec.branch));
    if let Some(kind) = spec.kind {
        data.insert("session_kind".into(), json!(kind));
    }
    if let Some(parent) = spec.parent {
        data.insert("parent_session_id".into(), json!(parent));
    }
    write_json(path, &Value::Object(data));
}

fn user_update(content: Value, meta: Map<String, Value>, at: DateTime<Utc>, method: &str) -> Value {
    json!({
        "timestamp": at.timestamp(),
        "method": method,
        "params": {
            "update": {
                "sessionUpdate": "user_message_chunk",
                "content": content,
                "_meta": meta
            }
        }
    })
}

fn text_meta(index: Option<i64>, model: &str, hidden: bool, synthetic: bool) -> Map<String, Value> {
    let mut meta = Map::new();
    meta.insert("modelId".into(), json!(model));
    if let Some(index) = index {
        meta.insert("promptIndex".into(), json!(index));
    }
    if hidden {
        meta.insert("hideFromScrollback".into(), json!(true));
    }
    if synthetic {
        meta.insert("syntheticPrompt".into(), json!(true));
    }
    meta
}

fn user_text(
    text: &str,
    index: Option<i64>,
    at: DateTime<Utc>,
    model: &str,
    method: &str,
) -> Value {
    user_update(
        json!({"type": "text", "text": text}),
        text_meta(index, model, false, false),
        at,
        method,
    )
}

fn user_flag(text: &str, index: i64, at: DateTime<Utc>, hidden: bool, synthetic: bool) -> Value {
    user_update(
        json!({"type": "text", "text": text}),
        text_meta(Some(index), "chunk-model", hidden, synthetic),
        at,
        "session/update",
    )
}

fn agent(text: &str, at: DateTime<Utc>, kind: &str) -> Value {
    json!({
        "timestamp": at.timestamp(),
        "method": "session/update",
        "params": {
            "update": {
                "sessionUpdate": kind,
                "content": {"type": "text", "text": text}
            }
        }
    })
}

fn tool(name: &str, arguments: Value, at: DateTime<Utc>) -> Value {
    json!({
        "timestamp": at.timestamp(),
        "method": "session/update",
        "params": {
            "update": {
                "sessionUpdate": "tool_call",
                "title": name,
                "rawInput": arguments
            }
        }
    })
}

fn simple_session(dir: &Path, id: &str, prompt: &str, cwd: Option<&str>, title: &str) {
    let at = stamp(21, 12, 0, 0);
    write_lines(
        &dir.join("updates.jsonl"),
        &[line(&user_text(
            prompt,
            Some(0),
            at,
            "chunk-model",
            "session/update",
        ))],
        "",
    );
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id,
            cwd,
            title,
            summary_text: "",
            model: "summary-model",
            branch: "",
            created: at,
            updated: at,
            kind: None,
            parent: None,
        },
    );
}

fn build_home(home: &Path) {
    let sessions = home.join("sessions");
    let alpha = sessions.join(GROUP_ALPHA);
    write_text(&alpha.join(".cwd"), &format!("{CWD_DECOY}\n"));
    build_main(&alpha.join(MAIN));
    build_aux(&alpha.join(AUX));
    build_sub(&alpha.join(SUB));
    build_empty(&alpha.join(EMPTY));
    build_zero(&alpha.join(ZERO));
    build_kind(&alpha.join(KIND));
    build_corrupt(&alpha.join(CORRUPT));
    build_tiny(&alpha.join(TINY));
    write_json(
        &alpha.join("notes.json"),
        &json!({"note": "decoy-notes-needle"}),
    );

    let delta = sessions.join(GROUP_DELTA);
    write_text(&delta.join(".cwd"), &format!("{CWD_DELTA}\n"));
    simple_session(&delta.join(PLAIN), PLAIN, PLAIN_PROMPT, None, "");
    write_lines(
        &delta.join(PLAIN).join("updates.jsonl"),
        &[
            line(&user_text(
                PLAIN_PROMPT,
                Some(0),
                stamp(27, 15, 0, 0),
                "chunk-model",
                "session/update",
            )),
            line(&agent(
                "Checking the migration ledger. deep-only-needle",
                stamp(27, 15, 20, 0),
                "agent_message_chunk",
            )),
            line(&agent(
                "API error: synthetic quota exceeded.",
                stamp(27, 15, 30, 0),
                "agent_message_chunk",
            )),
        ],
        "",
    );
    build_edge(&delta.join(EDGE));

    simple_session(
        &sessions.join(GROUP_GAMMA).join(GAMMA),
        GAMMA,
        GAMMA_PROMPT,
        None,
        "ok",
    );
    write_summary(
        &sessions.join(GROUP_GAMMA).join(GAMMA).join("summary.json"),
        SummarySpec {
            id: GAMMA,
            cwd: None,
            title: "ok",
            summary_text: "Decoded group title",
            model: "summary-model",
            branch: "",
            created: stamp(22, 8, 0, 0),
            updated: stamp(22, 8, 5, 0),
            kind: None,
            parent: None,
        },
    );

    simple_session(
        &sessions.join(GROUP_PLUS).join(PLUS),
        PLUS,
        "plus",
        Some("  \t"),
        "",
    );
    simple_session(
        &sessions.join("other-group").join(MARKER),
        MARKER,
        "marker session that listing must hide",
        None,
        "Marker title",
    );
    simple_session(
        &sessions.join("diverge-group").join(DIVERGE_DIR),
        DIVERGE_ID,
        "Identity comes from summary info.",
        None,
        "Diverged id",
    );

    touch(&alpha.join(MAIN).join("updates.jsonl"), 25);
    touch(&alpha.join(AUX).join("updates.jsonl"), 26);
    touch(&alpha.join(SUB).join("updates.jsonl"), 20);
    touch(&alpha.join(KIND).join("updates.jsonl"), 29);
    touch(&alpha.join(CORRUPT).join("updates.jsonl"), 19);
    touch(&alpha.join(TINY).join("updates.jsonl"), 24);
    touch(&delta.join(PLAIN).join("updates.jsonl"), 28);
    touch(&delta.join(EDGE).join("updates.jsonl"), 23);
    touch(
        &sessions.join(GROUP_GAMMA).join(GAMMA).join("updates.jsonl"),
        27,
    );
    touch(
        &sessions.join(GROUP_PLUS).join(PLUS).join("updates.jsonl"),
        21,
    );
    touch(
        &sessions
            .join("other-group")
            .join(MARKER)
            .join("updates.jsonl"),
        30,
    );
    touch(
        &sessions
            .join("diverge-group")
            .join(DIVERGE_DIR)
            .join("updates.jsonl"),
        22,
    );
}

fn build_main(dir: &Path) {
    let tighten = json!([
        {"type": "text", "text": "<system-reminder>\nThe user opened src/handoff.ts.\n</system-reminder>"},
        {"type": "image", "mimeType": "image/png", "data": "AAAA"},
        {"type": "text", "text": TIGHTEN}
    ]);
    let records = vec![
        line(&user_text(
            &format!("<user-prompt-submit-hook>\nsecret\n</user-prompt-submit-hook>\n{REFACTOR}"),
            Some(0),
            stamp(20, 9, 10, 0),
            "chunk-model",
            "_x.ai/session/update",
        )),
        line(&agent(
            "thought-only-needle",
            stamp(20, 9, 11, 0),
            "agent_thought_chunk",
        )),
        line(&agent(
            "I'll inspect the parser first.",
            stamp(20, 9, 11, 1),
            "agent_message_chunk",
        )),
        line(&tool(
            "read_file",
            json!({"target_file": format!("{CWD_ALPHA}/src/handoff.ts")}),
            stamp(20, 9, 11, 2),
        )),
        line(&json!({
            "timestamp": stamp(20, 9, 12, 0).timestamp(),
            "params": {"update": {
                "sessionUpdate": "tool_call_update",
                "title": "read_file",
                "rawOutput": "Parsed the handoff module. tool-output-needle"
            }}
        })),
        "{this is not json".to_string(),
        "[1, 2, 3]".to_string(),
        line(&user_text(
            "继续",
            Some(1),
            stamp(20, 9, 30, 0),
            "chunk-model",
            "session/update",
        )),
        line(&user_update(
            tighten,
            text_meta(Some(2), "chunk-model", false, false),
            stamp(20, 9, 50, 0),
            "session/update",
        )),
        line(&tool(
            "search_replace:",
            json!({"file_path": "src/handoff.ts"}),
            stamp(20, 9, 52, 0),
        )),
        line(&tool(
            "search_replace:",
            json!({"file_path": "src/handoff.ts"}),
            stamp(20, 9, 53, 0),
        )),
        line(&tool(
            "write",
            json!({"file_path": "docs/handoff.md"}),
            stamp(20, 9, 54, 0),
        )),
        line(&tool(
            "run_terminal_command",
            json!({"command": "python3 -m pytest -q"}),
            stamp(20, 9, 54, 1),
        )),
        line(&tool(
            "todo_write",
            json!({"todos": [{"content": "stale todo", "status": "pending"}]}),
            stamp(20, 9, 54, 2),
        )),
        line(&json!({
            "timestamp": stamp(20, 9, 55, 0).timestamp(),
            "params": {"update": {
                "sessionUpdate": "plan",
                "entries": [
                    {"content": "   ", "subject": "ignored subject", "status": "pending"},
                    {"content": "", "subject": "Empty content uses subject", "status": "pending"},
                    {"content": "Refactor the digest", "status": "done"},
                    {"content": "Add prompt paging", "status": "in_progress"}
                ]
            }}
        })),
        line(&user_flag(
            "Hidden reminder that must not count.",
            3,
            stamp(20, 9, 56, 0),
            true,
            false,
        )),
        line(&user_flag(
            "Synthetic sweep prompt that must not count.",
            4,
            stamp(20, 9, 56, 1),
            false,
            true,
        )),
        line(&user_text(
            "/review",
            Some(5),
            stamp(20, 9, 57, 0),
            "chunk-model",
            "session/update",
        )),
        line(&user_text(
            "[Request interrupted by user]",
            Some(6),
            stamp(20, 9, 57, 1),
            "chunk-model",
            "session/update",
        )),
        line(&user_text(
            "Caveat: synthetic internal note",
            Some(12),
            stamp(20, 9, 57, 2),
            "chunk-model",
            "session/update",
        )),
        line(&user_text(
            "This session is being continued from a previous conversation that ran out of context.",
            Some(13),
            stamp(20, 9, 57, 3),
            "chunk-model",
            "session/update",
        )),
        line(&json!({
            "timestamp": stamp(20, 10, 0, 0).timestamp(),
            "params": {"update": {
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "image", "mimeType": "image/png", "data": "AAAA"},
                "_meta": {"modelId": "chunk-model", "promptIndex": 7}
            }}
        })),
        line(&user_text(
            IMAGE_TEXT,
            Some(7),
            stamp(20, 10, 0, 1),
            "chunk-model",
            "session/update",
        )),
        line(&user_text(
            REVIEW_SENTENCE,
            Some(8),
            stamp(20, 10, 1, 0),
            "chunk-model",
            "session/update",
        )),
        line(&user_text(
            "Please summarize",
            Some(9),
            stamp(20, 10, 5, 0),
            "chunk-model",
            "session/update",
        )),
        line(&json!({"timestamp": 1, "params": {"update": null}})),
        line(&json!({"timestamp": 1, "params": {"update": {}}})),
        line(&json!({"timestamp": 1, "method": "session/update", "params": {}})),
        line(&user_text(
            "the handoff.",
            Some(9),
            stamp(20, 10, 5, 1),
            "chunk-model",
            "session/update",
        )),
        line(&agent(
            "All bounded and ready.",
            stamp(20, 10, 7, 0),
            "agent_message_chunk",
        )),
        line(&json!({
            "timestamp": stamp(20, 10, 7, 1).timestamp(),
            "method": "session/update",
            "params": {"update": {
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": "Alpha piece"}
            }}
        })),
        line(&json!({
            "timestamp": stamp(20, 10, 7, 2).timestamp(),
            "method": "session/update",
            "params": {"update": {
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": "Beta piece"}
            }}
        })),
        line(&user_flag(
            "A hidden model update after the last prompt.",
            11,
            stamp(20, 10, 7, 3),
            true,
            false,
        )),
    ];
    // The hidden chunk above still uses chunk-model. Override its model below.
    let mut records = records;
    records.pop();
    let mut hidden = text_meta(Some(11), "hidden-model", true, false);
    hidden.insert("modelId".into(), json!("hidden-model"));
    records.push(line(&user_update(
        json!({"type": "text", "text": "A hidden model update after the last prompt."}),
        hidden,
        stamp(20, 10, 7, 3),
        "session/update",
    )));
    write_lines(&dir.join("updates.jsonl"), &records, "{\"timestamp\":1");
    write_lines(
        &dir.join("chat_history.jsonl"),
        &[line(&json!({
            "type": "user",
            "content": [{"type": "text", "text": "chat-only-needle"}]
        }))],
        "",
    );
    write_text(
        &dir.join("system_prompt.txt"),
        "system-prompt-needle must stay out of deep search\n",
    );
    write_text(
        &dir.join("compaction").join("segment_001.md"),
        "HISTORICAL compaction-only-needle\n",
    );
    write_text(
        &dir.join("compaction").join(".secret.md"),
        "dotfile-markdown-needle\n",
    );
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: MAIN,
            cwd: Some(CWD_ALPHA),
            title: "Refactor the handoff digest for the CLI",
            summary_text: "",
            model: " summary-model ",
            branch: " feature/handoff ",
            created: stamp(20, 9, 10, 0),
            updated: stamp(20, 10, 8, 0),
            kind: None,
            parent: None,
        },
    );
    write_checkpoints(dir);
    std::fs::create_dir_all(dir.join("subagents").join(SUB)).unwrap();
    let marker = dir.join("subagents").join(MARKER);
    std::fs::create_dir_all(&marker).unwrap();
    write_text(&marker.join("secret.txt"), "marker-file-needle\n");
}

fn write_checkpoints(dir: &Path) {
    let folder = dir.join("compaction_checkpoints");
    let loser = json!({
        "prompt_index_at_compaction": 99,
        "compacted_history": [{
            "type": "user",
            "content": "This session is being continued from a previous conversation.\nsixth-should-lose"
        }]
    });
    let low = json!({
        "prompt_index_at_compaction": 1,
        "compacted_history": [{
            "type": "user",
            "content": "This session is being continued from a previous conversation.\nlow-index-should-lose"
        }]
    });
    let winner = json!({
        "prompt_index_at_compaction": 40,
        "compacted_history": [{
            "type": "user",
            "content": [
                {"type": "text", "text": "\nThis session is being continued from a previous conversation.\n"},
                {"type": "text", "text": "Bound the digest."}
            ]
        }]
    });
    let mid = json!({
        "prompt_index_at_compaction": 10,
        "compacted_history": [{
            "type": "user",
            "content": "This session is being continued from a previous conversation.\nmid-should-lose"
        }]
    });
    let older = json!({
        "prompt_index_at_compaction": 3,
        "compacted_history": [{
            "type": "user",
            "content": "This session is being continued from a previous conversation.\nolder-should-lose"
        }]
    });
    let empty = json!({
        "prompt_index_at_compaction": 80,
        "compacted_history": [{
            "type": "user",
            "content": "A normal note without the prefix."
        }]
    });
    let hidden = json!({
        "prompt_index_at_compaction": 1000,
        "compacted_history": [{
            "type": "user",
            "content": "This session is being continued from a previous conversation.\ndotfile-checkpoint-should-lose"
        }]
    });
    write_json(&folder.join("sixth.json"), &loser);
    write_json(&folder.join("low.json"), &low);
    write_json(&folder.join("winner.json"), &winner);
    write_json(&folder.join("mid.json"), &mid);
    write_json(&folder.join("older.json"), &older);
    write_json(&folder.join("newest-empty.json"), &empty);
    write_json(&folder.join(".hidden.json"), &hidden);
    touch(&folder.join("sixth.json"), 1_000);
    touch(&folder.join("low.json"), 2_000);
    touch(&folder.join("winner.json"), 3_000);
    touch(&folder.join("mid.json"), 4_000);
    touch(&folder.join("older.json"), 5_000);
    touch(&folder.join("newest-empty.json"), 6_000);
    touch(&folder.join(".hidden.json"), 9_000);
}

fn build_aux(dir: &Path) {
    write_lines(
        &dir.join("updates.jsonl"),
        &[
            line(&user_text(
                AUX_DRAFT,
                Some(0),
                stamp(26, 14, 0, 0),
                "chunk-model",
                "session/update",
            )),
            line(&agent(
                "Drafted the migration notes.",
                stamp(26, 14, 1, 0),
                "agent_message_chunk",
            )),
            line(&user_text(
                "继续",
                Some(1),
                stamp(26, 14, 3, 0),
                "chunk-model",
                "session/update",
            )),
        ],
        "",
    );
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: AUX,
            cwd: Some(CWD_AUX),
            title: "继续",
            summary_text: "",
            model: "summary-model",
            branch: "main",
            created: stamp(26, 14, 0, 0),
            updated: stamp(26, 14, 5, 0),
            kind: Some("session"),
            parent: Some(MAIN),
        },
    );
}

fn build_sub(dir: &Path) {
    write_lines(
        &dir.join("updates.jsonl"),
        &[line(&user_text(
            "Subagent scratch work. subagent-needle",
            Some(0),
            stamp(20, 9, 20, 0),
            "chunk-model",
            "session/update",
        ))],
        "",
    );
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: SUB,
            cwd: Some(CWD_ALPHA),
            title: "Subagent",
            summary_text: "",
            model: "summary-model",
            branch: "",
            created: stamp(20, 9, 20, 0),
            updated: stamp(20, 9, 21, 0),
            kind: Some("subagent"),
            parent: Some(MAIN),
        },
    );
}

fn build_empty(dir: &Path) {
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: EMPTY,
            cwd: Some(CWD_ALPHA),
            title: "",
            summary_text: "",
            model: "",
            branch: "",
            created: stamp(28, 8, 0, 0),
            updated: stamp(28, 8, 0, 0),
            kind: Some("subagent"),
            parent: Some(MAIN),
        },
    );
}

fn build_zero(dir: &Path) {
    write_text(&dir.join("updates.jsonl"), "");
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: ZERO,
            cwd: Some(CWD_ALPHA),
            title: "",
            summary_text: "",
            model: "summary-model",
            branch: "",
            created: stamp(28, 9, 0, 0),
            updated: stamp(28, 9, 0, 0),
            kind: None,
            parent: None,
        },
    );
}

fn build_kind(dir: &Path) {
    write_lines(
        &dir.join("updates.jsonl"),
        &[line(&user_text(
            "Kind-only child. kind-needle",
            Some(0),
            stamp(20, 9, 22, 0),
            "chunk-model",
            "session/update",
        ))],
        "",
    );
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: KIND,
            cwd: Some(CWD_ALPHA),
            title: "Kind child",
            summary_text: "",
            model: "summary-model",
            branch: "",
            created: stamp(20, 9, 22, 0),
            updated: stamp(20, 9, 22, 0),
            kind: Some("  Subagent_resume "),
            parent: None,
        },
    );
}

fn build_corrupt(dir: &Path) {
    write_lines(
        &dir.join("updates.jsonl"),
        &[line(&user_text(
            CORRUPT_PROMPT,
            Some(0),
            stamp(20, 8, 0, 0),
            "chunk-model",
            "session/update",
        ))],
        "",
    );
    write_text(&dir.join("summary.json"), "{\n");
}

fn build_tiny(dir: &Path) {
    write_lines(
        &dir.join("updates.jsonl"),
        &[
            line(&user_text(
                "1",
                Some(0),
                stamp(23, 1, 0, 0),
                "chunk-model",
                "session/update",
            )),
            line(&tool(
                "todo_write",
                json!({"todos": {
                    "todos": [],
                    "entries": [
                        {"content": "   ", "subject": "should skip whitespace", "status": "pending"},
                        {"subject": "From todo_write", "status": "done"}
                    ]
                }}),
                stamp(23, 1, 1, 0),
            )),
        ],
        "",
    );
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: TINY,
            cwd: Some(CWD_ALPHA),
            title: "",
            summary_text: "",
            model: "summary-model",
            branch: "",
            created: stamp(23, 1, 0, 0),
            updated: stamp(23, 1, 2, 0),
            kind: None,
            parent: None,
        },
    );
}

fn build_edge(dir: &Path) {
    write_lines(
        &dir.join("updates.jsonl"),
        &[
            line(&user_text(
                KEEP,
                Some(4),
                stamp(24, 2, 0, 0),
                "chunk-model",
                "session/update",
            )),
            line(&user_text(
                "<task-notification>\nbackground job finished\n</task-notification>",
                Some(4),
                stamp(24, 2, 1, 0),
                "chunk-model",
                "session/update",
            )),
        ],
        "",
    );
    write_summary(
        &dir.join("summary.json"),
        SummarySpec {
            id: EDGE,
            cwd: None,
            title: "",
            summary_text: "",
            model: "summary-model",
            branch: "",
            created: stamp(24, 2, 0, 0),
            updated: stamp(24, 2, 1, 0),
            kind: None,
            parent: None,
        },
    );
}

fn listed_ids(adapter: &GrokBuildAdapter) -> Vec<String> {
    adapter
        .iter_session_paths()
        .unwrap()
        .into_iter()
        .map(|path| {
            path.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn summaries(adapter: &GrokBuildAdapter) -> Vec<SessionSummary> {
    adapter
        .iter_session_paths()
        .unwrap()
        .iter()
        .map(|path| adapter.summarize(path).unwrap())
        .collect()
}

fn find_summary<'a>(items: &'a [SessionSummary], session_id: &str) -> &'a SessionSummary {
    items
        .iter()
        .find(|item| item.session_id == session_id)
        .unwrap_or_else(|| panic!("missing session {session_id}"))
}

fn prompt_texts(adapter: &GrokBuildAdapter, summary: &SessionSummary) -> Vec<String> {
    adapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

fn search_ids(query: &[&str], deep: bool) -> Vec<String> {
    let adapter: Arc<dyn HarnessAdapter> = Arc::new(GrokBuildAdapter);
    let outcome = search_sessions_with(
        &[adapter],
        &SearchOptions {
            query: query.iter().map(|item| (*item).to_string()).collect(),
            limit: 0,
            deep,
            ..SearchOptions::default()
        },
        None,
    )
    .unwrap();
    outcome
        .results
        .into_iter()
        .map(|item| item.session_id)
        .collect()
}

#[test]
fn registry_lists_grok_build_ready() {
    assert_eq!(lookup_harness("grok").unwrap().name(), "grok-build");
    assert_eq!(lookup_harness("grok-cli").unwrap().name(), "grok-build");
    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "grok-build")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["variants"], "tui, headless, acp");
    assert_eq!(matched[0]["store"], "~/.grok");
    assert_eq!(matched[0]["aliases"], "grok-build, grok, grok-cli");
    assert!(rows
        .iter()
        .any(|row| row["name"] == "cline-vscode" && row["status"] == "planned"));
    assert!(!rows
        .iter()
        .any(|row| row["name"] == "grok-build" && row["status"] == "planned"));
}

#[test]
fn empty_home_env_uses_dot_grok() {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let previous = std::env::var(HOME_ENV).ok();
    set_env(HOME_ENV, "");
    let home = store::home_path();
    match &previous {
        Some(value) => set_env(HOME_ENV, value),
        None => unset_env(HOME_ENV),
    }
    assert_eq!(
        home.file_name().and_then(|name| name.to_str()),
        Some(".grok")
    );
}

#[test]
fn lists_sessions_and_skips_children_placeholders_and_decoys() {
    with_fixture(|adapter, home| {
        assert_eq!(adapter.home(), home);
        assert_eq!(adapter.session_roots(), vec![home.join("sessions")]);
        assert_eq!(
            listed_ids(adapter),
            vec![
                PLAIN.to_string(),
                GAMMA.to_string(),
                AUX.to_string(),
                MAIN.to_string(),
                TINY.to_string(),
                EDGE.to_string(),
                DIVERGE_DIR.to_string(),
                PLUS.to_string(),
            ]
        );
        let items = summaries(adapter);
        let aux = find_summary(&items, AUX);
        assert_eq!(aux.title, AUX_DRAFT);
        assert_eq!(aux.first_prompt, AUX_DRAFT);
        assert_eq!(aux.last_prompt, "继续");
        assert_eq!(aux.cwd, CWD_AUX);

        let gamma = find_summary(&items, GAMMA);
        assert_eq!(gamma.title, "Decoded group title");
        assert_eq!(gamma.cwd, CWD_GAMMA);
        assert_ne!(gamma.title, GAMMA_PROMPT);

        let plain = find_summary(&items, PLAIN);
        assert_eq!(plain.cwd, CWD_DELTA);
        assert_eq!(plain.title, PLAIN_PROMPT);

        let plus = find_summary(&items, PLUS);
        assert_eq!(plus.cwd, CWD_PLUS);

        let tiny = find_summary(&items, TINY);
        assert_eq!(tiny.title, "1");
        assert_ne!(tiny.title, TINY);

        let edge = find_summary(&items, EDGE);
        assert_eq!(edge.title, EDGE);
        assert!(edge.first_prompt.is_empty());

        assert!(adapter.find("9a0b1c01").unwrap().len() == 1);
        assert!(adapter.find("9a0b1c05").unwrap().is_empty());
        assert!(adapter.find("9a0b1c07").unwrap().is_empty());
        assert_eq!(adapter.find("dir-div").unwrap().len(), 1);
        assert!(adapter.find("custom-in").unwrap().is_empty());
    });
}

#[test]
fn parses_updates_todos_tools_and_compaction() {
    with_fixture(|adapter, _home| {
        let items = summaries(adapter);
        let summary = find_summary(&items, MAIN);
        assert_eq!(summary.session_id, MAIN);
        assert_eq!(summary.cwd, CWD_ALPHA);
        assert_eq!(summary.branch, "feature/handoff");
        assert_eq!(summary.model, "summary-model");
        assert_eq!(summary.entrypoint, "");
        assert_eq!(summary.version, "");
        assert!(!summary.archived);
        assert_eq!(summary.variants, "tui, headless, acp");
        assert_eq!(summary.started, Some(stamp(20, 9, 10, 0)));
        assert_eq!(summary.updated, stamp(20, 10, 8, 0));
        assert_eq!(summary.title, "Refactor the handoff digest for the CLI");
        assert_eq!(summary.short_ref(), "grok-build:9a0b1c01");
        assert!(summary.size_bytes > 0);
        assert!(adapter.resume_argv(summary).is_none());
        assert_eq!(
            adapter.session_id_for(&summary.path),
            MAIN,
            "find refs use the directory name, not the updates.jsonl stem"
        );

        let prompts = adapter.iter_prompts(summary).unwrap().collect::<Vec<_>>();
        let texts: Vec<_> = prompts.iter().map(|prompt| prompt.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                REFACTOR,
                "继续",
                TIGHTEN,
                IMAGE_TEXT,
                REVIEW_SENTENCE,
                JOINED,
                SPLIT_JOIN,
            ]
        );
        assert_eq!(prompts[0].timestamp, Some(stamp(20, 9, 10, 0)));
        assert_eq!(prompts[5].timestamp, Some(stamp(20, 10, 5, 0)));
        assert!(texts.iter().all(|text| !text.contains("system-reminder")));
        assert!(texts
            .iter()
            .all(|text| !text.contains("user-prompt-submit-hook")));
        assert!(!texts.contains(&"/review"));
        assert_eq!(summary.first_prompt, REFACTOR);
        assert_eq!(summary.last_prompt, SPLIT_JOIN);

        let detail = adapter.load(summary).unwrap();
        assert_eq!(detail.summary.model, "hidden-model");
        assert_eq!(detail.summary.first_prompt, REFACTOR);
        assert_eq!(detail.summary.last_prompt, "Beta piece");
        assert_eq!(detail.turn_count, 8);
        assert_eq!(detail.compact_summary, COMPACT);
        assert!(!detail.compact_summary.contains("sixth-should-lose"));
        assert!(!detail.compact_summary.contains("low-index-should-lose"));
        assert!(!detail
            .compact_summary
            .contains("dotfile-checkpoint-should-lose"));
        assert!(!detail.compact_summary.contains("compaction-only-needle"));
        let subjects: Vec<_> = detail
            .todos
            .iter()
            .map(|item| (item.subject.as_str(), item.status.as_str()))
            .collect();
        assert_eq!(
            subjects,
            vec![
                ("Empty content uses subject", "pending"),
                ("Refactor the digest", "completed"),
                ("Add prompt paging", "in_progress"),
            ]
        );
        let edited: Vec<_> = detail
            .edited_files
            .iter()
            .map(|file| (file.path.clone(), file.count))
            .collect();
        assert_eq!(
            edited,
            vec![
                (format!("{CWD_ALPHA}/src/handoff.ts"), 2),
                (format!("{CWD_ALPHA}/docs/handoff.md"), 1),
            ]
        );
        assert_eq!(detail.tool_counts.get("search_replace"), Some(&2));
        assert_eq!(detail.tool_counts.get("read_file"), Some(&1));
        assert_eq!(detail.tool_counts.get("write"), Some(&1));
        assert_eq!(detail.tool_counts.get("run_terminal_command"), Some(&1));
        assert_eq!(detail.tool_counts.get("todo_write"), Some(&1));
        assert_eq!(detail.tool_counts.len(), 5);
        let tool_names: Vec<_> = detail
            .recent_tools
            .iter()
            .map(|call| call.name.as_str())
            .collect();
        assert_eq!(
            tool_names,
            vec![
                "read_file",
                "search_replace",
                "search_replace",
                "write",
                "run_terminal_command",
                "todo_write",
            ]
        );
        assert_eq!(
            detail.exchanges[0].tools[0].detail,
            format!("{CWD_ALPHA}/src/handoff.ts")
        );
        assert_eq!(detail.exchanges[2].tools[3].detail, "python3 -m pytest -q");
        let assistant = detail
            .exchanges
            .iter()
            .flat_map(|exchange| exchange.assistant_texts.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(assistant.contains("I'll inspect the parser first."));
        assert!(assistant.contains("All bounded and ready."));
        assert!(!assistant.contains("thought-only-needle"));
        assert!(!assistant.contains("tool-output-needle"));

        let plain = find_summary(&items, PLAIN);
        let plain_detail = adapter.load(plain).unwrap();
        let plain_assistant = plain_detail
            .exchanges
            .iter()
            .flat_map(|exchange| exchange.assistant_texts.iter())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        assert!(plain_assistant.contains("API error: synthetic quota exceeded."));
        assert_eq!(plain_detail.turn_count, 1);

        let tiny = find_summary(&items, TINY);
        let tiny_detail = adapter.load(tiny).unwrap();
        assert_eq!(
            tiny_detail
                .todos
                .iter()
                .map(|item| (item.subject.as_str(), item.status.as_str()))
                .collect::<Vec<_>>(),
            vec![("From todo_write", "completed")]
        );
    });
}

#[test]
fn load_keeps_a_chunk_that_joined_filtering_drops() {
    with_fixture(|adapter, _home| {
        let items = summaries(adapter);
        let edge = find_summary(&items, EDGE);
        assert!(prompt_texts(adapter, edge).is_empty());
        let detail = adapter.load(edge).unwrap();
        assert_eq!(detail.turn_count, 1);
        assert_eq!(detail.summary.first_prompt, KEEP);
        assert_eq!(detail.summary.last_prompt, KEEP);
        assert_eq!(detail.exchanges[0].user_text, KEEP);
        assert!(search_ids(&["Keep"], false).is_empty());
        assert_eq!(search_ids(&["Keep"], true), vec![EDGE.to_string()]);
    });
}

#[test]
fn owns_only_the_session_directory_itself() {
    with_fixture(|adapter, home| {
        let alpha = home.join("sessions").join(GROUP_ALPHA);
        let main = alpha.join(MAIN);
        let updates = main.join("updates.jsonl");
        assert!(adapter.owns(&updates));
        assert!(adapter.owns(&main.join("summary.json")));
        assert!(adapter.owns(&main));
        assert!(adapter.owns(&alpha.join(EMPTY)));
        assert!(adapter.owns(&alpha.join(ZERO).join("updates.jsonl")));
        assert!(adapter.owns(&alpha.join(SUB).join("updates.jsonl")));
        assert!(adapter.owns(Path::new(&format!("{}#L10", updates.display()))));
        assert!(!adapter.owns(&alpha.join("notes.json")));
        assert!(!adapter.owns(&main.join("compaction").join("segment_001.md")));
        assert!(!adapter.owns(&main.join("compaction_checkpoints").join("winner.json")));
        assert!(!adapter.owns(&main.join("subagents").join(MARKER)));
        assert!(!adapter.owns(Path::new("/tmp/not-a-grok-session")));
        assert_eq!(adapter.session_id_for(&updates), MAIN);
        assert_ne!(adapter.session_id_for(&updates), "updates");
    });
}

#[test]
fn summarize_errors_follow_the_python_order() {
    with_fixture(|adapter, home| {
        let missing = PathBuf::from("/no/such/grok/session");
        assert_eq!(
            adapter.summarize(&missing).unwrap_err().to_string(),
            format!("not a Grok Build session: {}", missing.display())
        );

        let alpha = home.join("sessions").join(GROUP_ALPHA);
        let empty = alpha.join(EMPTY);
        let empty_err = adapter.summarize(&empty).unwrap_err().to_string();
        assert_eq!(
            empty_err,
            format!(
                "cannot read Grok Build transcript: {}",
                empty.join("updates.jsonl").display()
            )
        );
        assert!(!empty_err.contains("not resumable"));

        let kind = alpha.join(KIND).join("updates.jsonl");
        let kind_err = adapter.summarize(&kind).unwrap_err().to_string();
        assert_eq!(
            kind_err,
            format!(
                "Grok Build subagent session is not resumable: {}",
                kind.display()
            )
        );

        let sub = alpha.join(SUB).join("updates.jsonl");
        assert!(adapter
            .summarize(&sub)
            .unwrap_err()
            .to_string()
            .contains("not resumable"));

        let zero = alpha.join(ZERO).join("updates.jsonl");
        let zero_summary = adapter.summarize(&zero).unwrap();
        assert_eq!(zero_summary.session_id, ZERO);
        assert_eq!(zero_summary.title, ZERO);
        assert_eq!(zero_summary.size_bytes, 0);
        assert!(prompt_texts(adapter, &zero_summary).is_empty());
        assert_eq!(adapter.load(&zero_summary).unwrap().turn_count, 0);

        let corrupt = alpha.join(CORRUPT).join("updates.jsonl");
        let corrupt_summary = adapter.summarize(&corrupt).unwrap();
        assert_eq!(corrupt_summary.session_id, CORRUPT);
        assert_eq!(corrupt_summary.title, CORRUPT_PROMPT);
        assert_eq!(corrupt_summary.cwd, CWD_DECOY);

        let marker = home
            .join("sessions")
            .join("other-group")
            .join(MARKER)
            .join("updates.jsonl");
        let marker_summary = adapter.summarize(&marker).unwrap();
        assert_eq!(marker_summary.session_id, MARKER);

        let diverge = home
            .join("sessions")
            .join("diverge-group")
            .join(DIVERGE_DIR)
            .join("updates.jsonl");
        assert_eq!(adapter.session_id_for(&diverge), DIVERGE_DIR);
        assert_eq!(adapter.summarize(&diverge).unwrap().session_id, DIVERGE_ID);
        assert_eq!(
            adapter.summarize(&diverge).unwrap().short_ref(),
            "grok-build:custom-i"
        );
    });
}

#[test]
fn deep_search_reads_transcript_history_and_compaction_only() {
    with_fixture(|adapter, _home| {
        let items = summaries(adapter);
        let main = find_summary(&items, MAIN);
        let plain = find_summary(&items, PLAIN);
        assert!(adapter
            .contains(
                main,
                &["tool-output-needle".into(), "chat-only-needle".into()]
            )
            .unwrap());
        assert!(adapter
            .contains(main, &["compaction-only-needle".into()])
            .unwrap());
        assert!(adapter
            .contains(main, &["thought-only-needle".into()])
            .unwrap());
        assert!(!adapter
            .contains(main, &["system-prompt-needle".into()])
            .unwrap());
        assert!(!adapter
            .contains(main, &["dotfile-markdown-needle".into()])
            .unwrap());
        assert!(!adapter
            .contains(main, &["marker-file-needle".into()])
            .unwrap());
        assert!(!adapter
            .contains(
                main,
                &["tool-output-needle".into(), "deep-only-needle".into()]
            )
            .unwrap());
        assert!(adapter
            .contains(plain, &["deep-only-needle".into()])
            .unwrap());
        assert!(adapter.contains(main, &[]).unwrap());
        assert!(adapter.contains(main, &[String::new()]).unwrap());

        assert_eq!(
            search_ids(&["deep-only-needle"], true),
            vec![PLAIN.to_string()]
        );
        assert!(search_ids(&["deep-only-needle"], false).is_empty());
        assert!(search_ids(&["subagent-needle"], true).is_empty());
        assert!(search_ids(&["decoy-notes-needle"], true).is_empty());
        assert!(search_ids(&["system-prompt-needle"], true).is_empty());
        assert_eq!(search_ids(&["main-needle"], false), vec![MAIN.to_string()]);
    });
}

#[test]
fn edited_file_cap_does_not_revive_an_evicted_path() {
    let dir = tempfile::TempDir::new().unwrap();
    let session = dir
        .path()
        .join("sessions")
        .join("cap-group")
        .join("cap-session");
    let updates = session.join("updates.jsonl");
    let mut lines = vec![line(&user_text(
        "Edit many files.",
        Some(0),
        stamp(20, 1, 0, 0),
        "chunk-model",
        "session/update",
    ))];
    for index in 0..31 {
        lines.push(line(&tool(
            "search_replace",
            json!({"file_path": format!("f{index:02}.txt")}),
            stamp(20, 1, 0, 1),
        )));
    }
    lines.push(line(&tool(
        "search_replace",
        json!({"file_path": "f00.txt"}),
        stamp(20, 1, 0, 2),
    )));
    write_lines(&updates, &lines, "");
    write_summary(
        &session.join("summary.json"),
        SummarySpec {
            id: "cap-session",
            cwd: Some("/repo"),
            title: "Cap",
            summary_text: "",
            model: "summary-model",
            branch: "",
            created: stamp(20, 1, 0, 0),
            updated: stamp(20, 1, 0, 2),
            kind: None,
            parent: None,
        },
    );
    lock_home(dir.path(), |adapter| {
        let summary = adapter.summarize(&updates).unwrap();
        let detail = adapter.load(&summary).unwrap();
        let paths: Vec<_> = detail
            .edited_files
            .iter()
            .map(|file| file.path.clone())
            .collect();
        assert_eq!(paths.len(), 30);
        assert_eq!(paths[0], "/repo/f01.txt");
        assert_eq!(paths[29], "/repo/f30.txt");
        assert!(paths.iter().all(|path| !path.ends_with("f00.txt")));
    });
}

#[test]
fn live_scan_filters_hidden_and_subagents_and_reads_active_pid() {
    use crate::live::{LivePhase, LiveScanOptions, LiveSignalKind};

    let dir = tempfile::TempDir::new().unwrap();
    let sessions_dir = dir.path().join("sessions").join("%2FUsers%2Fexample%2Fapp");

    // Active visible session with open tool call
    let active_dir = sessions_dir.join("grok-live-1");
    std::fs::create_dir_all(&active_dir).unwrap();
    std::fs::write(
        active_dir.join("summary.json"),
        json!({
            "info": { "id": "grok-live-1", "cwd": "/Users/example/app" },
            "generated_title": "Live Grok task",
            "num_messages": 2,
            "updated_at": "2026-12-20T10:00:00Z"
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        active_dir.join("updates.jsonl"),
        json!({
            "method": "session/update",
            "timestamp": "2026-12-20T10:01:00Z",
            "params": { "update": { "sessionUpdate": "tool_call", "title": "run_terminal_command", "status": "running" } }
        })
        .to_string()
            + "\n",
    )
    .unwrap();

    // Hidden session (must be excluded)
    let hidden_dir = sessions_dir.join("grok-hidden");
    std::fs::create_dir_all(&hidden_dir).unwrap();
    std::fs::write(
        hidden_dir.join("summary.json"),
        json!({
            "info": { "id": "grok-hidden", "cwd": "/Users/example/app" },
            "hidden": true,
            "num_messages": 1
        })
        .to_string(),
    )
    .unwrap();

    // Subagent session (must be excluded)
    let sub_dir = sessions_dir.join("grok-sub");
    std::fs::create_dir_all(&sub_dir).unwrap();
    std::fs::write(
        sub_dir.join("summary.json"),
        json!({
            "info": { "id": "grok-sub", "cwd": "/Users/example/app" },
            "session_kind": "subagent_worker",
            "num_messages": 1
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(sub_dir.join("updates.jsonl"), "{}\n").unwrap();

    std::fs::write(
        dir.path().join("active_sessions.json"),
        json!([{ "session_id": "grok-live-1", "pid": 4242 }]).to_string(),
    )
    .unwrap();

    lock_home(dir.path(), |adapter| {
        let sessions = adapter.live_scan(&LiveScanOptions::default()).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, "grok-live-1");
        assert_eq!(sessions[0].pid, Some(4242));
        assert_eq!(sessions[0].phase, LivePhase::Running);
        assert_eq!(sessions[0].signal.kind, LiveSignalKind::ToolRunning);
    });
}
