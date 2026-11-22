use super::parser::clean_prompt;
use super::store::{self, HOME_ENV};
use super::ClineAdapter;
use crate::harnesses::HarnessAdapter;
use crate::models::SessionSummary;
use crate::registry::{harness_rows, lookup_harness};
use crate::util::to_iso;
use chrono::{TimeZone, Utc};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

static ENV_LOCK: Mutex<()> = Mutex::new(());

const SESSION_MAIN: &str = "session_1793000000100_c1a0d";
const SESSION_AUX: &str = "session_1793000000200_c1a0e";
const SESSION_PLAIN: &str = "1793000000000_c1a0f";
const SESSION_COMPACT: &str = "session_1793000000300_c1a0g";
const SESSION_BAD: &str = "session_bad_zzzz";
const SUBAGENT_STEM: &str = "lint-style__c1a0z";

const PROJECT_ALPHA: &str = "/Users/example/project-alpha";
const PROJECT_AUX: &str = "/Users/example/project-aux";
const EDITOR_REL: &str = "src/digest.py";
const EDITOR_ABS: &str = "/Users/example/project-alpha/src/render.py";
const TITLE_MAIN: &str = "Refactor the Cline digest";
const PROMPT_MAIN_FIRST: &str = "Please refactor the Cline handoff digest. main-needle";
const PROMPT_MAIN_CONTINUE: &str = "继续";
const PROMPT_MAIN_SHIP: &str = "Ship the compact summary fallback.";
const PROMPT_MAIN_LAST: &str = "Tighten the digest tests.";
const PROMPT_AUX_FIRST: &str = "Draft the migration notes.";
const PROMPT_PLAIN: &str = "Investigate the migration drift.";
const PROMPT_COMPACT_EARLY: &str = "Plan the migration.";
const PROMPT_COMPACT_RESUME: &str = "Continue after compaction.";
const COMPACT_SUMMARY: &str = "Context summary:\n\nBound the digest.\n\ncompact-only-needle";
const EARLIER_SUMMARY: &str = "Context summary:\n\nEarlier synthetic context.";
const NEEDLE_DEEP: &str = "deep-only-needle";
const NEEDLE_TOOL: &str = "tool-output-needle";
const NEEDLE_INJECTED: &str = "injected-needle";
const NEEDLE_SUBAGENT: &str = "subagent-needle";
const NEEDLE_COMPACT: &str = "compact-only-needle";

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
    // SAFETY: `ENV_LOCK` serializes every test that touches the Cline home variable.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env_var(key: &str) {
    unsafe { std::env::remove_var(key) }
}

fn with_home<T>(home: &Path, body: impl FnOnce(&ClineAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap();
    let previous = std::env::var(HOME_ENV).ok();
    set_env_var(HOME_ENV, &home.to_string_lossy());
    let _restore = RestoreEnv { home: previous };
    body(&ClineAdapter)
}

fn epoch_ms(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> i64 {
    Utc.with_ymd_and_hms(year, month, day, hour, min, sec)
        .unwrap()
        .timestamp_millis()
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let body = serde_json::to_string_pretty(value).unwrap();
    std::fs::write(path, format!("{body}\n")).unwrap();
}

fn set_mtime(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

fn prompt_message(id: &str, ts: i64, text: &str, mode: &str) -> Value {
    json!({
        "id": id,
        "role": "user",
        "content": [{
            "type": "text",
            "text": format!("<user_input mode=\"{mode}\">{text}</user_input>"),
        }],
        "ts": ts,
    })
}

fn user_message(id: &str, ts: i64, text: &str) -> Value {
    json!({
        "id": id,
        "role": "user",
        "content": [{"type": "text", "text": text}],
        "ts": ts,
    })
}

fn messages_doc(id: &str, updated_at: &str, messages: Value) -> Value {
    json!({
        "version": 1,
        "updated_at": updated_at,
        "agent": "cline",
        "sessionId": id,
        "messages": messages,
        "system_prompt": "Synthetic system prompt.",
    })
}

fn session_dir(home: &Path, id: &str) -> PathBuf {
    home.join("data").join("sessions").join(id)
}

fn messages_file(home: &Path, id: &str) -> PathBuf {
    session_dir(home, id).join(format!("{id}.messages.json"))
}

struct Fixture {
    main: PathBuf,
    aux: PathBuf,
    plain: PathBuf,
    compact: PathBuf,
    bad: PathBuf,
    subagent: PathBuf,
}

fn install_store(home: &Path) -> Fixture {
    let main = messages_file(home, SESSION_MAIN);
    write_json(
        &main,
        &messages_doc(
            SESSION_MAIN,
            "2026-10-25T09:05:31.000Z",
            json!([
                prompt_message(
                    "m1",
                    epoch_ms(2026, 10, 25, 9, 0, 5),
                    PROMPT_MAIN_FIRST,
                    "yolo"
                ),
                user_message(
                    "m2",
                    epoch_ms(2026, 10, 25, 9, 0, 6),
                    &format!("[SYSTEM] This run is not complete. {NEEDLE_INJECTED}"),
                ),
                json!({
                    "id": "m3",
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "I'll inspect the digest renderer."},
                        {"type": "thinking", "text": "hidden-thought"},
                        {
                            "type": "tool_use",
                            "name": "read_files",
                            "input": {"files": [{"path": EDITOR_ABS}]},
                        },
                    ],
                    "ts": epoch_ms(2026, 10, 25, 9, 0, 30),
                }),
                json!({
                    "id": "m4",
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "name": "read_files",
                        "content": [{"result": format!("render() // {NEEDLE_TOOL}")}],
                    }],
                    "ts": epoch_ms(2026, 10, 25, 9, 0, 31),
                }),
                json!({
                    "id": "m5",
                    "role": "assistant",
                    "content": [{
                        "type": "tool_use",
                        "name": "editor",
                        "input": {"command": "str_replace", "path": EDITOR_REL},
                    }],
                    "ts": epoch_ms(2026, 10, 25, 9, 1, 0),
                }),
                prompt_message(
                    "m6",
                    epoch_ms(2026, 10, 25, 9, 2, 0),
                    PROMPT_MAIN_CONTINUE,
                    "act"
                ),
                json!({
                    "id": "m7",
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "Continuing with the bounded digest."},
                        {
                            "type": "tool_use",
                            "name": "editor",
                            "input": {"command": "str_replace", "path": EDITOR_ABS},
                        },
                    ],
                    "ts": epoch_ms(2026, 10, 25, 9, 2, 30),
                }),
                user_message(
                    "m8",
                    epoch_ms(2026, 10, 25, 9, 3, 0),
                    &format!("Your previous response was cut off. Continue. {NEEDLE_INJECTED}"),
                ),
                user_message(
                    "m9",
                    epoch_ms(2026, 10, 25, 9, 3, 1),
                    &format!("System-delivered teammate update. {NEEDLE_INJECTED}"),
                ),
                prompt_message(
                    "m10",
                    epoch_ms(2026, 10, 25, 9, 4, 0),
                    PROMPT_MAIN_SHIP,
                    "yolo"
                ),
                json!({
                    "id": "m11",
                    "role": "assistant",
                    "content": [
                        {"type": "thinking", "text": "still hidden"},
                        {"type": "text", "text": format!("The digest stays bounded. {NEEDLE_DEEP}")},
                    ],
                    "ts": epoch_ms(2026, 10, 25, 9, 4, 30),
                }),
                prompt_message(
                    "m12",
                    epoch_ms(2026, 10, 25, 9, 5, 0),
                    PROMPT_MAIN_LAST,
                    "yolo"
                ),
                json!({
                    "id": "m13",
                    "role": "assistant",
                    "content": [
                        {"type": "text", "text": "Done."},
                        {
                            "type": "tool_use",
                            "name": "editor",
                            "input": {"path": EDITOR_REL},
                        },
                    ],
                    "ts": epoch_ms(2026, 10, 25, 9, 5, 30),
                }),
            ]),
        ),
    );
    write_json(
        &session_dir(home, SESSION_MAIN).join(format!("{SESSION_MAIN}.json")),
        &json!({
            "source": "cli",
            "started_at": "2026-10-25T09:00:05.000Z",
            "ended_at": "2026-10-25T10:30:00.000Z",
            "model": "synthetic-cline-1",
            "cwd": PROJECT_ALPHA,
            "prompt": PROMPT_MAIN_FIRST,
            "metadata": {
                "title": TITLE_MAIN,
                "sessionHistoryOrigin": {"version": "0.0.1-synthetic"},
                "git": {"branch": "feature/synthetic-digest"},
            },
        }),
    );

    let aux = messages_file(home, SESSION_AUX);
    write_json(
        &aux,
        &messages_doc(
            SESSION_AUX,
            "2026-10-26T08:30:00.000Z",
            json!([
                prompt_message(
                    "a1",
                    epoch_ms(2026, 10, 26, 8, 0, 0),
                    PROMPT_AUX_FIRST,
                    "yolo"
                ),
                prompt_message(
                    "a2",
                    epoch_ms(2026, 10, 26, 8, 30, 0),
                    PROMPT_MAIN_CONTINUE,
                    "act"
                ),
            ]),
        ),
    );
    write_json(
        &session_dir(home, SESSION_AUX).join(format!("{SESSION_AUX}.json")),
        &json!({
            "source": "desktop",
            "started_at": "2026-10-26T08:00:00.000Z",
            "ended_at": "2026-10-26T09:00:00.000Z",
            "model": "synthetic-cline-2",
            "cwd": PROJECT_AUX,
            "prompt": PROMPT_AUX_FIRST,
            "metadata": {
                "title": "hello",
                "sessionHistoryOrigin": {"version": "0.0.2-synthetic"},
                "git": {"branch": "feature/synthetic-notes"},
            },
        }),
    );

    let compact = messages_file(home, SESSION_COMPACT);
    write_json(
        &compact,
        &messages_doc(
            SESSION_COMPACT,
            "2026-10-24T11:05:00.000Z",
            json!([
                prompt_message(
                    "c1",
                    epoch_ms(2026, 10, 24, 10, 0, 0),
                    PROMPT_COMPACT_EARLY,
                    "yolo"
                ),
                user_message("c2", epoch_ms(2026, 10, 24, 10, 30, 0), EARLIER_SUMMARY),
                prompt_message(
                    "c3",
                    epoch_ms(2026, 10, 24, 11, 0, 0),
                    PROMPT_COMPACT_RESUME,
                    "yolo"
                ),
            ]),
        ),
    );
    write_json(
        &session_dir(home, SESSION_COMPACT).join(format!("{SESSION_COMPACT}.json")),
        &json!({
            "source": "desktop",
            "started_at": "2026-10-24T10:00:00.000Z",
            "ended_at": "2026-10-24T12:00:00.000Z",
            "cwd": "/Users/example/project-gamma",
            "metadata": {"title": "Compact the Cline session context"},
        }),
    );
    write_json(
        &session_dir(home, SESSION_COMPACT).join(format!("{SESSION_COMPACT}.compaction.json")),
        &json!({
            "version": 1,
            "updated_at": "2026-10-24T12:00:00.000Z",
            "messages": [user_message("c-sum", epoch_ms(2026, 10, 24, 11, 30, 0), COMPACT_SUMMARY)],
        }),
    );

    let plain = messages_file(home, SESSION_PLAIN);
    write_json(
        &plain,
        &messages_doc(
            SESSION_PLAIN,
            "2026-10-23T10:00:00.000Z",
            json!([prompt_message(
                "p1",
                epoch_ms(2026, 10, 23, 8, 0, 0),
                PROMPT_PLAIN,
                "yolo"
            ),]),
        ),
    );

    let bad = messages_file(home, SESSION_BAD);
    if let Some(parent) = bad.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&bad, b"\xff\xfe this is not a transcript").unwrap();

    let subagent = session_dir(home, SESSION_MAIN).join(format!("{SUBAGENT_STEM}.messages.json"));
    write_json(
        &subagent,
        &messages_doc(
            "parent__team",
            "2026-10-25T09:06:30.000Z",
            json!([prompt_message(
                "s1",
                epoch_ms(2026, 10, 25, 9, 6, 0),
                &format!("Scratch. {NEEDLE_SUBAGENT}"),
                "yolo"
            ),]),
        ),
    );

    set_mtime(&bad, 10);
    set_mtime(&plain, 20);
    set_mtime(&compact, 30);
    set_mtime(&main, 40);
    set_mtime(&aux, 50);

    Fixture {
        main,
        aux,
        plain,
        compact,
        bad,
        subagent,
    }
}

fn prompt_texts(adapter: &ClineAdapter, summary: &SessionSummary) -> Vec<String> {
    adapter
        .iter_prompts(summary)
        .unwrap()
        .map(|prompt| prompt.text)
        .collect()
}

fn refs_of(rows: &[SessionSummary]) -> Vec<String> {
    rows.iter().map(|row| row.short_ref()).collect()
}

#[test]
fn ref_id_uses_the_suffix_and_falls_back_to_eight_chars() {
    assert_eq!(store::ref_id("session_1793000000100_c1a0d"), "c1a0d");
    assert_eq!(store::ref_id("1793000000000_c1a0f"), "c1a0f");
    assert_eq!(store::ref_id("abcdefghi"), "bcdefghi");
    assert_eq!(store::ref_id("ab_cd"), "ab_cd");
    assert_eq!(store::ref_id("session_x"), "ession_x");
    assert_eq!(
        store::id_keys(SESSION_MAIN),
        vec![
            SESSION_MAIN.to_string(),
            "c1a0d".to_string(),
            "1793000000100_c1a0d".to_string(),
        ]
    );
}

#[test]
fn clean_prompt_unwraps_user_input_and_drops_injected_context() {
    assert_eq!(
        clean_prompt("<user_input mode=\"act\">Ship it</user_input>"),
        "Ship it"
    );
    assert_eq!(
        clean_prompt("<user_input>\nline one\n\nline two\n</user_input>"),
        "line one\n\nline two"
    );
    assert_eq!(
        clean_prompt("<user_input>one</user_input>\n<user_input>two</user_input>"),
        "one\ntwo"
    );
    assert_eq!(clean_prompt("<user_input mode=\"yolo\">Keep"), "Keep");
    assert_eq!(clean_prompt("[SYSTEM] do the thing"), "");
    assert_eq!(clean_prompt("  [SYSTEM] padded"), "");
    assert_eq!(clean_prompt("System-delivered teammate update"), "");
    assert_eq!(
        clean_prompt("Your previous response was cut off. Continue."),
        ""
    );
    assert_eq!(clean_prompt("Context summary:\n\nearlier"), "");
    assert_eq!(clean_prompt("A real request"), "A real request");
}

#[test]
fn registry_lists_cline_ready_and_leaves_vscode_planned() {
    let adapter = lookup_harness("cline").unwrap();
    assert_eq!(adapter.name(), "cline");
    assert_eq!(adapter.aliases(), ["cline"]);
    assert_eq!(adapter.variants(), "desktop, cli");
    assert_eq!(adapter.store_hint(), "~/.cline/data/sessions");

    let rows = harness_rows();
    let matched: Vec<_> = rows.iter().filter(|row| row["name"] == "cline").collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "cline");
    assert_eq!(matched[0]["variants"], "desktop, cli");
    assert_eq!(matched[0]["store"], "~/.cline/data/sessions");
    assert!(rows
        .iter()
        .any(|row| row["name"] == "cline-vscode" && row["status"] == "planned"));
}

#[test]
fn home_defaults_to_dot_cline_and_honors_override() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    with_home(&home, |adapter| {
        assert_eq!(adapter.home(), home);
        assert_eq!(
            adapter.session_roots(),
            vec![home.join("data").join("sessions")]
        );
    });

    let _lock = ENV_LOCK.lock().unwrap();
    let previous = std::env::var(HOME_ENV).ok();
    unset_env_var(HOME_ENV);
    let _restore = RestoreEnv { home: previous };
    let fallback = ClineAdapter.home();
    assert!(fallback.ends_with(".cline"), "{fallback:?}");
}

#[test]
fn find_matches_raw_id_stripped_prefix_and_suffix() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    let fixture = install_store(&home);
    with_home(&home, |adapter| {
        let listed = adapter.iter_session_paths().unwrap();
        assert_eq!(
            listed,
            vec![
                fixture.aux.clone(),
                fixture.main.clone(),
                fixture.compact.clone(),
                fixture.plain.clone(),
                fixture.bad.clone(),
            ]
        );
        assert!(listed.iter().all(|path| path != &fixture.subagent));

        assert_eq!(
            refs_of(&adapter.find("c1a0e").unwrap()),
            vec!["cline:c1a0e".to_string()]
        );
        assert_eq!(
            refs_of(&adapter.find("1793000000000").unwrap()),
            vec!["cline:c1a0f".to_string()]
        );
        assert_eq!(
            refs_of(&adapter.find("session_1793000000300").unwrap()),
            vec!["cline:c1a0g".to_string()]
        );
        assert_eq!(
            refs_of(&adapter.find("C1A0D").unwrap()),
            vec!["cline:c1a0d".to_string()]
        );
        assert_eq!(
            refs_of(&adapter.find("c1a0").unwrap()),
            vec![
                "cline:c1a0e".to_string(),
                "cline:c1a0d".to_string(),
                "cline:c1a0g".to_string(),
                "cline:c1a0f".to_string(),
            ]
        );
        assert!(adapter.find("c1a0z").unwrap().is_empty());
        assert!(adapter.find(SUBAGENT_STEM).unwrap().is_empty());
    });
}

#[test]
fn subagent_transcript_is_excluded_and_not_resumable() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    let fixture = install_store(&home);
    with_home(&home, |adapter| {
        assert!(adapter.owns(&fixture.subagent));
        let err = adapter.summarize(&fixture.subagent).unwrap_err();
        assert!(err.to_string().contains("subagent transcript"), "{err}");
        let mut prompts = adapter
            .iter_prompts(&adapter.summarize(&fixture.main).unwrap())
            .unwrap();
        assert!(!prompts.any(|prompt| prompt.text.contains(NEEDLE_SUBAGENT)));

        let main = adapter.summarize(&fixture.main).unwrap();
        assert!(!adapter
            .contains(&main, &[NEEDLE_SUBAGENT.to_string()])
            .unwrap());
    });
}

#[test]
fn prompts_skip_wrappers_injected_context_and_tool_results() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    let fixture = install_store(&home);
    with_home(&home, |adapter| {
        let main = adapter.summarize(&fixture.main).unwrap();
        assert_eq!(
            prompt_texts(adapter, &main),
            vec![
                PROMPT_MAIN_FIRST,
                PROMPT_MAIN_CONTINUE,
                PROMPT_MAIN_SHIP,
                PROMPT_MAIN_LAST,
            ]
        );
        let joined = prompt_texts(adapter, &main).join("\n");
        assert!(!joined.contains("<user_input"));
        assert!(!joined.contains(NEEDLE_INJECTED));
        assert!(!joined.contains(NEEDLE_TOOL));
        assert!(!joined.contains(NEEDLE_DEEP));
        assert!(!joined.contains("hidden-thought"));

        let aux = adapter.summarize(&fixture.aux).unwrap();
        assert_eq!(aux.title, PROMPT_AUX_FIRST);
        assert_eq!(aux.first_prompt, PROMPT_AUX_FIRST);
        assert_eq!(aux.last_prompt, PROMPT_MAIN_CONTINUE);
        assert_eq!(aux.entrypoint, "desktop");
        assert_eq!(
            prompt_texts(adapter, &aux),
            vec![PROMPT_AUX_FIRST, PROMPT_MAIN_CONTINUE]
        );
    });
}

#[test]
fn digest_reads_metadata_tools_edited_files_and_compaction() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    let fixture = install_store(&home);
    with_home(&home, |adapter| {
        let from_dir = adapter
            .summarize(&session_dir(&home, SESSION_MAIN))
            .unwrap();
        let from_meta = adapter
            .summarize(&session_dir(&home, SESSION_MAIN).join(format!("{SESSION_MAIN}.json")))
            .unwrap();
        assert_eq!(from_dir.session_id, SESSION_MAIN);
        assert_eq!(from_meta.path, fixture.main);

        let main = adapter.summarize(&fixture.main).unwrap();
        assert_eq!(main.short_ref(), "cline:c1a0d");
        assert_eq!(main.title, TITLE_MAIN);
        assert_eq!(main.first_prompt, PROMPT_MAIN_FIRST);
        assert_eq!(main.last_prompt, PROMPT_MAIN_LAST);
        assert_eq!(main.cwd, PROJECT_ALPHA);
        assert_eq!(main.branch, "feature/synthetic-digest");
        assert_eq!(main.model, "synthetic-cline-1");
        assert_eq!(main.entrypoint, "cli");
        assert_eq!(main.version, "0.0.1-synthetic");
        assert!(!main.archived);
        assert_eq!(main.variants, "desktop, cli");
        assert_eq!(
            to_iso(main.started).as_deref(),
            Some("2026-10-25T09:00:05Z")
        );
        assert_eq!(
            to_iso(Some(main.updated)).as_deref(),
            Some("2026-10-25T10:30:00Z")
        );
        assert_eq!(
            main.size_bytes,
            std::fs::metadata(&fixture.main).unwrap().len()
        );
        assert_eq!(
            adapter.resume_argv(&main).unwrap(),
            vec![
                "cline".to_string(),
                "--id".to_string(),
                SESSION_MAIN.to_string()
            ]
        );
        assert_eq!(adapter.session_id_for(&fixture.main), SESSION_MAIN);
        assert_eq!(
            adapter.session_id_for(
                &session_dir(&home, SESSION_COMPACT)
                    .join(format!("{SESSION_COMPACT}.compaction.json"))
            ),
            SESSION_COMPACT
        );

        let detail = adapter.load(&main).unwrap();
        assert_eq!(detail.turn_count, 4);
        assert!(detail.todos.is_empty());
        assert!(detail.compact_summary.is_empty());
        assert_eq!(detail.edited_files.len(), 2);
        assert_eq!(
            detail.edited_files[0].path,
            format!("{PROJECT_ALPHA}/{EDITOR_REL}")
        );
        assert_eq!(detail.edited_files[0].count, 2);
        assert_eq!(detail.edited_files[1].path, EDITOR_ABS);
        assert_eq!(detail.edited_files[1].count, 1);
        assert_eq!(detail.tool_counts.get("editor"), Some(&3));
        assert_eq!(detail.tool_counts.get("read_files"), Some(&1));
        assert_eq!(
            detail
                .recent_tools
                .iter()
                .map(|tool| tool.name.as_str())
                .collect::<Vec<_>>(),
            vec!["read_files", "editor", "editor", "editor"]
        );
        assert_eq!(detail.recent_tools[0].detail, EDITOR_ABS);
        assert_eq!(detail.recent_tools[1].detail, EDITOR_REL);
        let last = detail.exchanges.last().unwrap();
        assert_eq!(last.user_text, PROMPT_MAIN_LAST);
        assert_eq!(last.assistant_texts, vec!["Done.".to_string()]);
        assert_eq!(last.tools.len(), 1);
        assert!(detail.exchanges.iter().all(|exchange| !exchange
            .assistant_texts
            .iter()
            .any(|text| text.contains("hidden"))));
        assert!(adapter
            .contains(&main, &[NEEDLE_DEEP.to_string(), NEEDLE_TOOL.to_string()])
            .unwrap());
        assert!(adapter.contains(&main, &[]).unwrap());

        let compact = adapter.summarize(&fixture.compact).unwrap();
        let compact_detail = adapter.load(&compact).unwrap();
        assert_eq!(compact_detail.compact_summary, COMPACT_SUMMARY);
        assert!(!compact_detail.compact_summary.contains("Earlier synthetic"));
        assert_eq!(compact_detail.turn_count, 2);
        assert_eq!(
            prompt_texts(adapter, &compact),
            vec![PROMPT_COMPACT_EARLY, PROMPT_COMPACT_RESUME]
        );
        assert!(adapter
            .contains(&compact, &[NEEDLE_COMPACT.to_string()])
            .unwrap());
        assert!(!adapter
            .contains(&main, &[NEEDLE_COMPACT.to_string()])
            .unwrap());

        let plain = adapter.summarize(&fixture.plain).unwrap();
        assert_eq!(plain.session_id, SESSION_PLAIN);
        assert_eq!(plain.short_ref(), "cline:c1a0f");
        assert_eq!(plain.title, PROMPT_PLAIN);
        assert_eq!(plain.cwd, "");
        assert_eq!(plain.model, "");
        assert_eq!(plain.entrypoint, "");
        assert_eq!(plain.version, "");
        assert_eq!(
            to_iso(Some(plain.updated)).as_deref(),
            Some("2026-10-23T10:00:00Z")
        );
        assert_eq!(
            to_iso(plain.started).as_deref(),
            Some("2026-10-23T08:00:00Z")
        );
    });
}

#[test]
fn corrupt_files_do_not_panic_and_keep_complete_messages() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    let fixture = install_store(&home);
    with_home(&home, |adapter| {
        let err = adapter.summarize(&fixture.bad).unwrap_err();
        assert!(
            err.to_string().contains("cannot read Cline transcript"),
            "{err}"
        );
        assert!(adapter.find(SESSION_BAD).unwrap().is_empty());

        let broken_compact =
            session_dir(&home, SESSION_MAIN).join(format!("{SESSION_MAIN}.compaction.json"));
        std::fs::write(&broken_compact, b"{not-json").unwrap();
        let main = adapter.summarize(&fixture.main).unwrap();
        let detail = adapter.load(&main).unwrap();
        assert!(detail.compact_summary.is_empty());
        assert_eq!(detail.turn_count, 4);

        let truncated_id = "session_1793000000500_c1cut";
        let truncated = messages_file(&home, truncated_id);
        if let Some(parent) = truncated.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let body = r#"{
  "updated_at": "2026-10-22T10:00:00.000Z",
  "messages": [
    {
      "role": "user",
      "content": [{"type": "text", "text": "<user_input>Keep the first prompt</user_input>"}],
      "ts": 1761110400000
    },
    {
      "role": "user",
      "content": [{"type": "text", "text": "trun
"#;
        std::fs::write(&truncated, body).unwrap();
        let summary = adapter.summarize(&truncated).unwrap();
        assert_eq!(summary.first_prompt, "Keep the first prompt");
        assert_eq!(
            prompt_texts(adapter, &summary),
            vec!["Keep the first prompt"]
        );

        let empty_id = "session_1793000000600_c1emp";
        let empty = messages_file(&home, empty_id);
        if let Some(parent) = empty.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&empty, b"{\n  \"messages\": [ ,,, ").unwrap();
        let empty_summary = adapter.summarize(&empty).unwrap();
        assert_eq!(empty_summary.title, empty_id);
        assert!(empty_summary.first_prompt.is_empty());
        assert!(prompt_texts(adapter, &empty_summary).is_empty());
    });
}

#[test]
fn crlf_transcript_keeps_both_prompts() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    let id = SESSION_AUX;
    let path = messages_file(&home, id);
    let doc = messages_doc(
        id,
        "2026-10-26T08:30:00.000Z",
        json!([
            prompt_message(
                "a1",
                epoch_ms(2026, 10, 26, 8, 0, 0),
                PROMPT_AUX_FIRST,
                "yolo"
            ),
            prompt_message(
                "a2",
                epoch_ms(2026, 10, 26, 8, 30, 0),
                PROMPT_MAIN_CONTINUE,
                "act"
            ),
        ]),
    );
    let pretty = serde_json::to_string_pretty(&doc)
        .unwrap()
        .replace('\n', "\r\n");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, pretty).unwrap();
    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(summary.first_prompt, PROMPT_AUX_FIRST);
        assert_eq!(summary.last_prompt, PROMPT_MAIN_CONTINUE);
        assert_eq!(
            prompt_texts(adapter, &summary),
            vec![PROMPT_AUX_FIRST, PROMPT_MAIN_CONTINUE]
        );
    });
}

#[test]
fn tail_prompt_is_recovered_past_a_one_megabyte_window() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("cline-home");
    let id = "session_1793000000700_c1big";
    let path = messages_file(&home, id);
    let blob = "x".repeat(1_500_000);
    let doc = messages_doc(
        id,
        "2026-10-27T00:00:00.000Z",
        json!([
            prompt_message("h", 1, "HEAD_PROMPT", "yolo"),
            json!({
                "role": "assistant",
                "content": [{"type": "text", "text": blob}],
                "ts": 2,
            }),
            prompt_message("t", 3, "TAIL_PROMPT", "yolo"),
            json!({
                "role": "assistant",
                "content": [{"type": "text", "text": "y".repeat(1_500_000)}],
                "ts": 4,
            }),
        ]),
    );
    write_json(&path, &doc);
    write_json(
        &session_dir(&home, id).join(format!("{id}.json")),
        &json!({
            "ended_at": "2026-10-27T01:00:00.000Z",
            "cwd": PROJECT_ALPHA,
        }),
    );
    with_home(&home, |adapter| {
        let summary = adapter.summarize(&path).unwrap();
        assert_eq!(summary.first_prompt, "HEAD_PROMPT");
        assert_eq!(summary.last_prompt, "TAIL_PROMPT");
        assert_eq!(
            prompt_texts(adapter, &summary),
            vec!["HEAD_PROMPT".to_string(), "TAIL_PROMPT".to_string()]
        );
    });
}
