use super::store::HOME_ENV;
use super::DeepSeekAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::service::{search_sessions_with, SearchOptions};
use crate::util::to_iso;
use crate::zstd_io::decompress_head;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const MAIN: &str = "d5ee0001-1111-4a1b-8c1d-111111111111";
const ARCHIVED: &str = "d5ee0002-2222-4b2c-9d2e-222222222222";
const PLAIN: &str = "d5ee0003-3333-4c3d-9e3f-333333333333";
const MULTI: &str = "d5ee0004-4444-4d4e-8f4a-444444444444";
const SUB: &str = "d5ee0005-5555-4e5f-9a5b-555555555555";
const EMPTY: &str = "d5ee0006-6666-4f6a-8b6c-666666666666";
const DELEG: &str = "d5ee0007-7777-4a7b-8c7d-777777777777";
const TIE: &str = "d5ee0008-8888-4b8c-9d8e-888888888888";
const KEPT: &str = "d5ee0009-9999-4c9d-8e9f-999999999999";
const CORRUPT: &str = "d5ee000a-aaaa-4d0e-9f0a-aaaaaaaaaaaa";
const BROKEN: &str = "d5ee000b-bbbb-4e1f-8a1b-bbbbbbbbbbbb";
const EDGE: &str = "d5ee000c-cccc-4f2a-8b2c-cccccccccccc";

const PROJECT_ALPHA: &str = "/Users/example/project-alpha";
const PROJECT_BETA: &str = "/Users/example/project-beta";
const PROJECT_PACKAGES: &str = "/Users/example/project-alpha/packages";
const GROUP_ALPHA: &str = "--Users-example-project-alpha--";
const GROUP_BETA: &str = "--Users-example-project-beta--";

const MODEL_MAIN: &str = "example-deepseek-model-1";
const MODEL_ALT: &str = "example-deepseek-model-2";
const TITLE_MAIN: &str = "Bounded handoff digest refactor";
const TITLE_ARCHIVED: &str = "Archived rollout notes";
const TITLE_MULTI: &str = "Resume the bounded digest.";

const PROMPTS: [&str; 4] = [
    "Please refactor the handoff digest so the CLI stays bounded. main-only-needle",
    "继续",
    "Ship the compact summary fallback.",
    "Tighten the digest tests.",
];
const PROMPT_ARCHIVED: &str = "The archived-needle lives here.";
const PROMPT_PLAIN: &str = "Investigate the migration drift in project gamma.";
const PROMPT_ABANDONED: &str = "Abandoned rewrite attempt.";
const PROMPT_MULTI: &str = "Resume the bounded digest.";
const PROMPT_SUB: &str = "Subagent scratch work. subagent-only-needle.";
const PROMPT_DELEG: &str = "Delegated child. delegated-only-needle.";
const PROMPT_TIE_NEW: &str = "unversioned-wins";
const PROMPT_TIE_OLD: &str = "version-digit-loses-tie";
const PROMPT_KEPT: &str = "kept-after-empty-high-version";
const PROMPT_BROKEN: &str = "survives-bad-line";
const COMPACT: &str =
    "Summary of the conversation so far:\nThe digest was bounded and prompt paging was verified.";
const TOOL_NEEDLE: &str = "tool-output-needle";
const DEEP_NEEDLE: &str = "deep-only-needle";
const ERROR_TEXT: &str = "API error: quota exceeded.";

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
    // SAFETY: `ENV_LOCK` serializes every test that reads or writes the DeepSeek home.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn lock_home<T>(home: &Path, body: impl FnOnce(&DeepSeekAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let previous = std::env::var(HOME_ENV).ok();
    set_env(HOME_ENV, &home.to_string_lossy());
    let _restore = RestoreEnv { home: previous };
    body(&DeepSeekAdapter)
}

fn with_home<T>(body: impl FnOnce(&DeepSeekAdapter, &Path) -> T) -> T {
    let dir = tempfile::tempdir().unwrap();
    build_home(dir.path());
    lock_home(dir.path(), |adapter| body(adapter, dir.path()))
}

fn ms(month: u32, day: u32, hour: u32, min: u32) -> i64 {
    stamp(month, day, hour, min).timestamp() * 1000
}

fn epoch(month: u32, day: u32, hour: u32, min: u32) -> u64 {
    stamp(month, day, hour, min).timestamp() as u64
}

fn stamp(month: u32, day: u32, hour: u32, min: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, month, day, hour, min, 0)
        .unwrap()
}

fn iso(value: DateTime<Utc>) -> String {
    to_iso(Some(value)).unwrap()
}

fn touch(path: &Path, secs: u64) {
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

/// A single-segment raw zstd frame. `ruzstd` is decoder-only, so tests build
/// the frame themselves and never call the `zstd` CLI.
fn zstd_frame(data: &[u8]) -> Vec<u8> {
    assert!(
        data.len() <= 256 + 65535,
        "test transcript exceeds one raw block"
    );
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

fn write_zstd(dir: &Path, name: &str, records: &[Value], mtime: u64) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let mut plain = String::new();
    for record in records {
        plain.push_str(&serde_json::to_string(record).unwrap());
        plain.push('\n');
    }
    let path = dir.join(name);
    std::fs::write(&path, zstd_frame(plain.as_bytes())).unwrap();
    touch(&path, mtime);
    path
}

fn header(id: &str, cwd: &str, created: i64, depth: i64) -> Value {
    let stored = if depth == 0 {
        format!("session-{id}")
    } else {
        id.to_string()
    };
    json!({
        "type": "session",
        "version": 4,
        "id": stored,
        "createdAt": created,
        "cwd": cwd,
        "delegationDepth": depth,
    })
}

fn record(seq: i64, time: i64, kind: &str, data: Value) -> Value {
    json!({"type": kind, "seq": seq, "time": time, "data": data})
}

fn user(seq: i64, time: i64, text: &str, source: &str) -> Value {
    record(
        seq,
        time,
        "user/message",
        json!({
            "content": [{"type": "text", "text": text}],
            "source": {"kind": source},
            "role": "user",
        }),
    )
}

fn assistant(seq: i64, time: i64, text: &str) -> Value {
    record(
        seq,
        time,
        "assistant/message",
        json!({
            "message": {
                "role": "assistant",
                "content": [
                    {"type": "reasoning", "text": "hidden reasoning"},
                    {"type": "text", "text": text},
                ],
            }
        }),
    )
}

fn tool(seq: i64, time: i64, name: &str, arguments: Value) -> Value {
    record(
        seq,
        time,
        "tool/call",
        json!({
            "name": name,
            "arguments": serde_json::to_string(&arguments).unwrap(),
        }),
    )
}

fn title(seq: i64, time: i64, text: &str) -> Value {
    record(seq, time, "session/title", json!({"title": text}))
}

fn todos(seq: i64, time: i64, items: &[(&str, &str)]) -> Value {
    record(
        seq,
        time,
        "todo/write",
        json!({
            "todos": items
                .iter()
                .map(|(content, status)| json!({"content": content, "status": status}))
                .collect::<Vec<_>>(),
        }),
    )
}

fn request_header(seq: i64, time: i64, model: &str) -> Value {
    record(
        seq,
        time,
        "request/header",
        json!({"header": {"config": {"model": model}}}),
    )
}

fn main_records() -> Vec<Value> {
    vec![
        header(MAIN, PROJECT_ALPHA, ms(10, 20, 9, 0), 0),
        request_header(2, ms(10, 20, 9, 0), MODEL_MAIN),
        user(
            3,
            ms(10, 20, 9, 1),
            "Injected agent instructions that are not a prompt.",
            "agent-instructions",
        ),
        user(
            4,
            ms(10, 20, 9, 1),
            "Injected runtime context that is not a prompt.",
            "runtime-context",
        ),
        user(5, ms(10, 20, 9, 10), PROMPTS[0], "user"),
        title(6, ms(10, 20, 9, 10), "Refactor the handoff digest"),
        assistant(7, ms(10, 20, 9, 11), "I'll inspect the digest."),
        tool(
            8,
            ms(10, 20, 9, 12),
            "bash",
            json!({"command": "sed -n '1,40p' src/digest.py"}),
        ),
        record(
            9,
            ms(10, 20, 9, 13),
            "tool/result",
            json!({"message": {"content": [{"type": "text", "text": format!("{TOOL_NEEDLE}\nDigest module loaded.")}]}}),
        ),
        assistant(
            10,
            ms(10, 20, 9, 14),
            "The digest is bounded; I'll split the edit.",
        ),
        tool(
            11,
            ms(10, 20, 9, 14),
            "edit",
            json!({"file_path": "src/digest.py", "old_string": "limit = 100", "new_string": "limit = 200"}),
        ),
        tool(
            12,
            ms(10, 20, 9, 15),
            "edit",
            json!({"file_path": "src/digest.py", "old_string": "limit = 200", "new_string": "limit = 250"}),
        ),
        todos(
            13,
            ms(10, 20, 9, 16),
            &[
                ("Refactor the digest", "completed"),
                ("Add prompt paging", "pending"),
            ],
        ),
        assistant(14, ms(10, 20, 9, 16), "Digest bounded."),
        title(15, ms(10, 20, 9, 20), TITLE_MAIN),
        user(16, ms(10, 20, 9, 30), PROMPTS[1], "user"),
        assistant(17, ms(10, 20, 9, 31), "Continuing with paging."),
        user(
            18,
            ms(10, 20, 9, 39),
            "Injected tool-job context that is not a prompt.",
            "tool-jobs",
        ),
        record(
            19,
            ms(10, 20, 9, 40),
            "agent/inbox/spliced",
            json!({"inserted": [{"content": [{"type": "text", "text": PROMPTS[2]}], "source": {"kind": "user"}}]}),
        ),
        user(20, ms(10, 20, 9, 40), PROMPTS[2], "user"),
        record(
            21,
            ms(10, 20, 9, 45),
            "compaction/summary",
            json!({"summary": [{"type": "text", "text": COMPACT}], "rawOutput": [{"type": "text", "text": COMPACT}]}),
        ),
        record(
            22,
            ms(10, 20, 9, 46),
            "user/message",
            json!({"content": [{"type": "image", "attachment": "synthetic.png"}], "source": {"kind": "user"}}),
        ),
        record(
            23,
            ms(10, 20, 9, 47),
            "system/message",
            json!({"message": {"content": [{"type": "text", "text": "Synthetic system note."}]}}),
        ),
        record(
            24,
            ms(10, 20, 9, 48),
            "developer/message",
            json!({"message": {"content": [{"type": "text", "text": "Synthetic developer note."}]}}),
        ),
        user(25, ms(10, 20, 9, 50), PROMPTS[3], "user"),
        assistant(26, ms(10, 20, 9, 51), "Tests tightened."),
        tool(
            27,
            ms(10, 20, 9, 52),
            "write",
            json!({"file_path": "docs/handoff.md", "content": "# Handoff"}),
        ),
        todos(
            28,
            ms(10, 20, 9, 53),
            &[
                ("Refactor the digest", "completed"),
                ("Add prompt paging", "completed"),
                ("Update the handoff docs", "pending"),
            ],
        ),
        record(
            29,
            ms(10, 20, 10, 5),
            "working-directory/change",
            json!({"cwd": PROJECT_PACKAGES}),
        ),
        record(
            30,
            ms(10, 20, 10, 6),
            "model/selection",
            json!({"model": MODEL_ALT}),
        ),
        title(31, ms(10, 20, 10, 8), TITLE_MAIN),
        record(32, ms(10, 20, 10, 10), "turn/end", json!({"turn": 4})),
    ]
}

fn build_home(home: &Path) {
    let sessions = home.join("sessions");
    let main_dir = sessions.join(GROUP_ALPHA).join(format!("session-{MAIN}"));
    write_zstd(
        &main_dir,
        "session.v3.jsonl.zstd",
        &main_records(),
        epoch(10, 20, 10, 10),
    );
    std::fs::write(main_dir.join("session.lock"), b"").unwrap();

    write_zstd(
        &sessions
            .join(GROUP_BETA)
            .join(format!("session-{ARCHIVED}")),
        "session.v4.jsonl.zstd",
        &[
            header(ARCHIVED, PROJECT_BETA, ms(10, 21, 9, 30), 0),
            request_header(2, ms(10, 21, 9, 30), MODEL_MAIN),
            title(3, ms(10, 21, 9, 30), TITLE_ARCHIVED),
            user(4, ms(10, 21, 9, 35), PROMPT_ARCHIVED, "user"),
            assistant(5, ms(10, 21, 10, 5), "Archived work."),
        ],
        epoch(10, 21, 10, 5),
    );

    write_zstd(
        &sessions.join(GROUP_BETA).join(format!("session-{PLAIN}")),
        "session.jsonl.zstd",
        &[
            header(PLAIN, "/Users/example/project-gamma", ms(10, 27, 15, 0), 0),
            request_header(2, ms(10, 27, 15, 0), "example-deepseek-model-3"),
            user(3, ms(10, 27, 15, 5), PROMPT_PLAIN, "user"),
            assistant(
                4,
                ms(10, 27, 15, 20),
                &format!("Checking the migration ledger. {DEEP_NEEDLE} found here."),
            ),
            record(
                5,
                ms(10, 27, 15, 30),
                "assistant/chunk",
                json!({"chunk": {"reason": {"kind": "error", "failure": {"message": ERROR_TEXT}}}}),
            ),
            record(
                6,
                ms(10, 27, 15, 30),
                "assistant/chunk",
                json!({"chunk": {"reason": {"kind": "error", "failure": {"message": ERROR_TEXT}}}}),
            ),
        ],
        epoch(10, 27, 15, 30),
    );

    let multi = sessions.join(GROUP_ALPHA).join(format!("session-{MULTI}"));
    write_zstd(
        &multi,
        "session.v2.jsonl.zstd",
        &[
            header(MULTI, PROJECT_BETA, ms(10, 24, 9, 0), 0),
            user(2, ms(10, 24, 9, 5), PROMPT_ABANDONED, "user"),
            assistant(3, ms(10, 24, 9, 6), "Abandoned response."),
        ],
        epoch(10, 25, 12, 0),
    );
    write_zstd(
        &multi,
        "session.v4.jsonl.zstd",
        &[
            header(MULTI, PROJECT_BETA, ms(10, 25, 11, 0), 0),
            request_header(2, ms(10, 25, 11, 0), MODEL_ALT),
            title(3, ms(10, 25, 11, 1), TITLE_MULTI),
            user(4, ms(10, 25, 11, 5), PROMPT_MULTI, "user"),
            assistant(5, ms(10, 25, 11, 12), "Resumed from the bounded digest."),
        ],
        epoch(10, 25, 11, 12),
    );

    write_zstd(
        &sessions.join(GROUP_ALPHA).join(format!("session-{EMPTY}")),
        "session.v4.jsonl.zstd",
        &[header(EMPTY, PROJECT_ALPHA, ms(10, 26, 9, 0), 0)],
        epoch(10, 26, 11, 0),
    );

    write_zstd(
        &sessions.join(GROUP_BETA).join(SUB),
        "session.v4.jsonl.zstd",
        &[
            header(SUB, PROJECT_BETA, ms(10, 24, 8, 0), 1),
            user(2, ms(10, 24, 8, 1), PROMPT_SUB, "user"),
        ],
        epoch(10, 24, 8, 2),
    );

    write_zstd(
        &sessions.join(GROUP_ALPHA).join(format!("session-{DELEG}")),
        "session.v4.jsonl.zstd",
        &[
            header(DELEG, PROJECT_BETA, ms(10, 24, 8, 0), 1),
            user(2, ms(10, 24, 8, 1), PROMPT_DELEG, "user"),
        ],
        epoch(10, 24, 8, 3),
    );

    let tie = sessions.join(GROUP_ALPHA).join(format!("session-{TIE}"));
    write_zstd(
        &tie,
        "session.v1.jsonl.zstd",
        &[
            header(TIE, PROJECT_ALPHA, ms(10, 19, 1, 0), 0),
            user(2, ms(10, 19, 1, 1), PROMPT_TIE_OLD, "user"),
        ],
        epoch(10, 19, 1, 0),
    );
    write_zstd(
        &tie,
        "session.jsonl.zstd",
        &[
            header(TIE, PROJECT_ALPHA, ms(10, 19, 2, 0), 0),
            user(2, ms(10, 19, 2, 1), PROMPT_TIE_NEW, "user"),
        ],
        epoch(10, 19, 2, 0),
    );

    let kept = sessions.join(GROUP_ALPHA).join(format!("session-{KEPT}"));
    write_zstd(
        &kept,
        "session.v2.jsonl.zstd",
        &[
            header(KEPT, PROJECT_ALPHA, ms(10, 18, 1, 0), 0),
            user(2, ms(10, 18, 1, 1), PROMPT_KEPT, "user"),
        ],
        epoch(10, 18, 1, 0),
    );
    std::fs::write(kept.join("session.v9.jsonl.zstd"), b"").unwrap();
    touch(&kept.join("session.v9.jsonl.zstd"), epoch(10, 18, 3, 0));

    let corrupt = sessions
        .join(GROUP_ALPHA)
        .join(format!("session-{CORRUPT}"));
    std::fs::create_dir_all(&corrupt).unwrap();
    let corrupt_path = corrupt.join("session.v1.jsonl.zstd");
    std::fs::write(&corrupt_path, [0x28, 0xb5, 0x2f, 0xfd, 0xff, 0x00]).unwrap();
    touch(&corrupt_path, epoch(10, 17, 1, 0));

    let broken_dir = sessions.join(GROUP_ALPHA).join(format!("session-{BROKEN}"));
    std::fs::create_dir_all(&broken_dir).unwrap();
    let mut broken_plain = String::new();
    broken_plain.push_str(
        &serde_json::to_string(&header(BROKEN, PROJECT_ALPHA, ms(10, 17, 2, 0), 0)).unwrap(),
    );
    broken_plain.push('\n');
    broken_plain.push_str("NOT JSON {{{{\n");
    broken_plain.push_str(
        &serde_json::to_string(&user(3, ms(10, 17, 2, 1), PROMPT_BROKEN, "user")).unwrap(),
    );
    broken_plain.push('\n');
    let broken_path = broken_dir.join("session.v1.jsonl.zstd");
    std::fs::write(&broken_path, zstd_frame(broken_plain.as_bytes())).unwrap();
    touch(&broken_path, epoch(10, 17, 2, 0));

    write_zstd(
        &sessions.join(GROUP_ALPHA).join(format!("session-{EDGE}")),
        "session.v1.jsonl.zstd",
        &[
            header(EDGE, PROJECT_ALPHA, ms(10, 16, 1, 0), 0),
            tool(
                2,
                ms(10, 16, 1, 1),
                "present",
                json!({"files": ["a.txt", " b.txt ", ""]}),
            ),
            tool(
                3,
                ms(10, 16, 1, 2),
                "todo_write",
                json!({"todos": [{"content": "Ship the edge list", "status": "pending"}]}),
            ),
            tool(4, ms(10, 16, 1, 3), "mystery", json!("not-an-object")),
            record(
                5,
                ms(10, 16, 1, 4),
                "assistant/chunk",
                json!({"chunk": {"reason": {"kind": "stop"}}}),
            ),
            record(
                6,
                ms(10, 16, 1, 5),
                "assistant/chunk",
                json!({"chunk": {"reason": {"kind": "error", "failure": {"message": "quota exceeded"}}}}),
            ),
            record(
                7,
                ms(10, 16, 1, 6),
                "assistant/chunk",
                json!({"chunk": {"reason": {"kind": "error", "failure": {"message": "quota exceeded"}}}}),
            ),
        ],
        epoch(10, 16, 1, 6),
    );

    let no_transcript = sessions
        .join(GROUP_ALPHA)
        .join("session-d5ee000d-dddd-4a3b-8c4d-dddddddddddd");
    std::fs::create_dir_all(&no_transcript).unwrap();
    std::fs::write(no_transcript.join("session.lock"), b"").unwrap();
    std::fs::write(sessions.join("not-a-group.txt"), b"ignore").unwrap();

    let storages = home.join("storages");
    std::fs::create_dir_all(&storages).unwrap();
    std::fs::write(
        storages.join("workspace.json"),
        serde_json::to_string_pretty(&json!({
            "global": {"archivedSessionIds": [format!("SESSION-{ARCHIVED}")]}
        }))
        .unwrap(),
    )
    .unwrap();
}

fn search_ids(query: &[&str], deep: bool, include_archived: bool) -> Vec<String> {
    let adapter: Arc<dyn HarnessAdapter> = Arc::new(DeepSeekAdapter);
    let outcome = search_sessions_with(
        std::slice::from_ref(&adapter),
        &SearchOptions {
            query: query.iter().map(|part| (*part).to_string()).collect(),
            deep,
            include_archived,
            limit: 0,
            ..SearchOptions::default()
        },
        None,
    )
    .unwrap();
    outcome
        .results
        .into_iter()
        .map(|summary| summary.session_id)
        .collect()
}

fn summary_of(adapter: &DeepSeekAdapter, id: &str) -> SessionSummary {
    let path = adapter
        .iter_session_paths()
        .unwrap()
        .into_iter()
        .find(|path| adapter.session_id_for(path) == id)
        .unwrap_or_else(|| panic!("missing session dir {id}"));
    adapter.summarize(&path).unwrap()
}

fn prompts_of(adapter: &DeepSeekAdapter, summary: &SessionSummary) -> Vec<String> {
    adapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

#[test]
fn registry_lists_deepseek_ready() {
    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "deepseek")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["variants"], "desktop");
    assert_eq!(matched[0]["store"], "~/.dsh");
    assert_eq!(matched[0]["aliases"], "deepseek, deepseek-harness, dsh");
    for alias in ["deepseek", "deepseek-harness", "dsh"] {
        assert_eq!(lookup_harness(alias).unwrap().name(), "deepseek");
    }
}

#[test]
fn decodes_zstd_and_prefers_the_highest_version() {
    with_home(|adapter, home| {
        assert_eq!(adapter.session_roots(), vec![home.join("sessions")]);
        let main = summary_of(adapter, MAIN);
        let bytes = std::fs::read(&main.path).unwrap();
        assert_eq!(&bytes[..4], &[0x28, 0xb5, 0x2f, 0xfd]);
        let decoded = decompress_head(&main.path, bytes.len() + 1024).unwrap();
        let text = String::from_utf8_lossy(&decoded);
        assert!(text.contains(PROMPTS[0]));
        assert!(text.contains("session/title"));
        assert!(main.path.ends_with("session.v3.jsonl.zstd"));
        assert_eq!(main.size_bytes, bytes.len() as u64);
        assert!(adapter.resume_argv(&main).is_none());

        let multi = summary_of(adapter, MULTI);
        assert!(multi.path.ends_with("session.v4.jsonl.zstd"));
        assert_eq!(multi.first_prompt, PROMPT_MULTI);
        assert_eq!(multi.title, TITLE_MULTI);
        assert_eq!(multi.model, MODEL_ALT);
        assert_eq!(prompts_of(adapter, &multi), vec![PROMPT_MULTI.to_string()]);
        assert!(!adapter
            .contains(&multi, &[PROMPT_ABANDONED.to_string()])
            .unwrap());

        let tie = summary_of(adapter, TIE);
        assert!(tie.path.ends_with("session.jsonl.zstd"));
        assert_eq!(tie.first_prompt, PROMPT_TIE_NEW);

        let kept = summary_of(adapter, KEPT);
        assert!(kept.path.ends_with("session.v2.jsonl.zstd"));
        assert_eq!(kept.first_prompt, PROMPT_KEPT);

        let names: Vec<_> = adapter
            .iter_session_paths()
            .unwrap()
            .iter()
            .map(|path| adapter.session_id_for(path))
            .collect();
        assert!(!names.iter().any(|id| id == SUB));
        assert!(!names.iter().any(|id| id.contains("d5ee000d")));
    });
}

#[test]
fn lists_sessions_and_filters_archive_state() {
    with_home(|adapter, home| {
        let active = search_ids(&[], false, false);
        assert_eq!(
            active,
            vec![
                PLAIN.to_string(),
                EMPTY.to_string(),
                MULTI.to_string(),
                MAIN.to_string(),
                TIE.to_string(),
                KEPT.to_string(),
                BROKEN.to_string(),
                EDGE.to_string(),
            ]
        );

        let archived = summary_of(adapter, ARCHIVED);
        assert!(archived.archived);
        assert_eq!(archived.title, TITLE_ARCHIVED);
        assert_eq!(archived.cwd, PROJECT_BETA);

        let with_archived = search_ids(&[], false, true);
        assert!(with_archived.contains(&ARCHIVED.to_string()));
        assert!(!with_archived
            .iter()
            .any(|id| id == SUB || id == DELEG || id == CORRUPT));

        std::fs::remove_file(home.join("storages").join("workspace.json")).unwrap();
        let degraded = search_ids(&[], false, false);
        assert!(degraded.contains(&ARCHIVED.to_string()));
        assert!(!summary_of(adapter, ARCHIVED).archived);

        std::fs::write(home.join("storages").join("workspace.json"), b"{").unwrap();
        assert!(!summary_of(adapter, ARCHIVED).archived);
        assert!(search_ids(&[], false, false).contains(&ARCHIVED.to_string()));
    });
}

#[test]
fn excludes_child_sessions_and_skips_injected_context() {
    with_home(|adapter, home| {
        let deleg = adapter
            .iter_session_paths()
            .unwrap()
            .into_iter()
            .find(|path| adapter.session_id_for(path) == DELEG)
            .unwrap();
        let err = adapter.summarize(&deleg).unwrap_err();
        assert!(err.to_string().contains("subagent"), "{err}");
        assert!(!search_ids(&[], false, true)
            .iter()
            .any(|id| id == DELEG || id == SUB));

        let sub_path = home
            .join("sessions")
            .join(GROUP_BETA)
            .join(SUB)
            .join("session.v4.jsonl.zstd");
        assert!(sub_path.is_file());
        assert!(!adapter.iter_session_paths().unwrap().contains(&sub_path));

        let main = summary_of(adapter, MAIN);
        assert_eq!(
            prompts_of(adapter, &main),
            PROMPTS.map(str::to_string).to_vec()
        );
        let joined = prompts_of(adapter, &main).join("\n");
        assert!(!joined.contains("Injected "));
        assert!(!joined.contains("Synthetic "));
        assert_eq!(joined.matches(PROMPTS[2]).count(), 1);
        assert!(!joined.contains("image"));
    });
}

#[test]
fn load_digest_tracks_tools_todos_compaction_and_cwd() {
    with_home(|adapter, _home| {
        let main = summary_of(adapter, MAIN);
        assert_eq!(main.title, TITLE_MAIN);
        assert_eq!(main.cwd, PROJECT_PACKAGES);
        assert_eq!(main.model, MODEL_ALT);
        assert_eq!(main.entrypoint, "desktop");
        assert_eq!(main.branch, "");
        assert_eq!(main.version, "");
        assert_eq!(iso(main.updated), "2026-10-20T10:10:00Z");
        assert_eq!(
            to_iso(main.started).as_deref(),
            Some("2026-10-20T09:00:00Z")
        );
        assert!(!main.archived);

        let detail = adapter.load(&main).unwrap();
        assert_eq!(detail.turn_count, 4);
        assert_eq!(detail.compact_summary, COMPACT);
        assert_eq!(detail.summary.cwd, PROJECT_PACKAGES);
        assert_eq!(detail.summary.first_prompt, PROMPTS[0]);
        assert_eq!(detail.summary.last_prompt, PROMPTS[3]);
        assert_eq!(
            detail
                .todos
                .iter()
                .map(|item| (item.subject.as_str(), item.status.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("Refactor the digest", "completed"),
                ("Add prompt paging", "completed"),
                ("Update the handoff docs", "pending"),
            ]
        );
        let digest = format!("{PROJECT_ALPHA}/src/digest.py");
        let handoff = format!("{PROJECT_ALPHA}/docs/handoff.md");
        assert_eq!(
            detail
                .edited_files
                .iter()
                .map(|file| (file.path.as_str(), file.count))
                .collect::<Vec<_>>(),
            vec![(digest.as_str(), 2), (handoff.as_str(), 1)]
        );
        assert_eq!(detail.tool_counts.get("edit"), Some(&2));
        assert_eq!(detail.tool_counts.get("bash"), Some(&1));
        assert_eq!(detail.tool_counts.get("write"), Some(&1));
        assert_eq!(
            detail
                .recent_tools
                .iter()
                .map(|tool| (tool.name.as_str(), tool.detail.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("bash", "sed -n '1,40p' src/digest.py"),
                ("edit", "src/digest.py"),
                ("edit", "src/digest.py"),
                ("write", "docs/handoff.md"),
            ]
        );
        assert!(detail.exchanges.iter().all(|exchange| {
            exchange
                .assistant_texts
                .iter()
                .all(|text| !text.contains("hidden reasoning"))
        }));

        let plain = summary_of(adapter, PLAIN);
        assert_eq!(plain.title, PROMPT_PLAIN);
        assert_eq!(plain.model, "example-deepseek-model-3");
        let plain_detail = adapter.load(&plain).unwrap();
        assert_eq!(plain_detail.turn_count, 1);
        assert_eq!(
            plain_detail.exchanges[0].assistant_texts,
            vec![
                format!("Checking the migration ledger. {DEEP_NEEDLE} found here."),
                ERROR_TEXT.to_string(),
            ]
        );

        let empty = summary_of(adapter, EMPTY);
        assert_eq!(empty.title, EMPTY);
        assert_eq!(empty.first_prompt, "");
        assert_eq!(iso(empty.updated), "2026-10-26T11:00:00Z");
        assert_eq!(
            to_iso(empty.started).as_deref(),
            Some("2026-10-26T09:00:00Z")
        );
        let empty_detail = adapter.load(&empty).unwrap();
        assert_eq!(empty_detail.turn_count, 0);
        assert!(empty_detail.todos.is_empty());
        assert!(empty_detail.edited_files.is_empty());

        let edge = summary_of(adapter, EDGE);
        let edge_detail = adapter.load(&edge).unwrap();
        assert_eq!(edge_detail.turn_count, 0);
        assert_eq!(edge_detail.todos.len(), 1);
        assert_eq!(edge_detail.todos[0].subject, "Ship the edge list");
        assert_eq!(edge_detail.recent_tools[0].detail, "a.txt, b.txt");
        assert_eq!(edge_detail.recent_tools[2].name, "mystery");
        assert_eq!(edge_detail.recent_tools[2].detail, "");
        assert_eq!(
            edge_detail.exchanges[0].assistant_texts,
            vec!["quota exceeded".to_string()]
        );
    });
}

#[test]
fn deep_search_and_corrupt_streams_stay_bounded() {
    with_home(|adapter, home| {
        assert_eq!(
            search_ids(&[TOOL_NEEDLE], false, false),
            Vec::<String>::new()
        );
        assert_eq!(
            search_ids(&[TOOL_NEEDLE], true, false),
            vec![MAIN.to_string()]
        );
        assert_eq!(
            search_ids(&[DEEP_NEEDLE], true, false),
            vec![PLAIN.to_string()]
        );
        assert_eq!(
            search_ids(&["archived-needle"], true, false),
            Vec::<String>::new()
        );
        assert_eq!(
            search_ids(&["archived-needle"], true, true),
            vec![ARCHIVED.to_string()]
        );
        assert!(search_ids(&["subagent-only-needle"], true, true).is_empty());
        assert!(search_ids(&["delegated-only-needle"], true, true).is_empty());
        assert!(search_ids(&[PROMPT_ABANDONED], true, true).is_empty());
        assert_eq!(
            search_ids(&["handoff"], false, false),
            vec![MAIN.to_string()]
        );

        let broken = summary_of(adapter, BROKEN);
        assert_eq!(
            prompts_of(adapter, &broken),
            vec![PROMPT_BROKEN.to_string()]
        );

        let corrupt = adapter
            .iter_session_paths()
            .unwrap()
            .into_iter()
            .find(|path| adapter.session_id_for(path) == CORRUPT)
            .unwrap();
        let err = adapter.summarize(&corrupt).unwrap_err();
        let message = err.to_string();
        assert!(
            message.contains("decompress") || message.contains("header"),
            "{message}"
        );
        let corrupt_summary = SessionSummary {
            path: corrupt.clone(),
            session_id: CORRUPT.to_string(),
            harness: "deepseek".to_string(),
            ..summary_of(adapter, MAIN)
        };
        assert!(!adapter
            .contains(&corrupt_summary, &["hello".to_string()])
            .unwrap());
        assert!(adapter.contains(&corrupt_summary, &[]).unwrap());
        assert!(adapter.iter_prompts(&corrupt_summary).is_err());

        let mut saw_sidecar = false;
        walk(home, &mut |path| {
            if path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.ends_with("-wal") || name.ends_with("-shm") || name.ends_with("-journal")
                })
            {
                saw_sidecar = true;
            }
        });
        assert!(!saw_sidecar);
    });
}

fn walk(path: &Path, visit: &mut dyn FnMut(&Path)) {
    visit(path);
    let Ok(entries) = std::fs::read_dir(path) else {
        return;
    };
    for entry in entries.flatten() {
        walk(&entry.path(), visit);
    }
}
