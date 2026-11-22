//! Synthetic CodeBuddy CN stores. Identifiers, paths, and prompts are invented.

use super::store::HOME_ENV;
use super::{parser, store, CodeBuddyCNAdapter, NAME};
use crate::harnesses::HarnessAdapter;
use crate::models::{EditedFile, PromptOrder, SessionSummary, TodoItem};
use crate::registry::{harness_rows, lookup_harness, PLANNED};
use crate::service::{search_sessions_with, SearchOptions};
use chrono::{TimeZone, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

const SESSION_MAIN: &str = "c0de9001-aaaa-bbbb-cccc-111111111111";
const SESSION_PLAIN: &str = "c0de9002-aaaa-bbbb-cccc-222222222222";
const SESSION_NO_QUEUE: &str = "c0de9003-aaaa-bbbb-cccc-333333333333";
const SESSION_IMAGE: &str = "c0de9004-aaaa-bbbb-cccc-444444444444";
const SESSION_ARCHIVED: &str = "c0de9005-aaaa-bbbb-cccc-555555555555";

const PROJECT_ALPHA: &str = "/Users/example/project-alpha";
const PROJECT_BETA: &str = "/Users/example/project-beta";
const PROJECT_GAMMA: &str = "/Users/example/project-gamma";

const PROMPTS_MAIN: [&str; 3] = [
    "Please refactor the handoff digest so the CLI stays bounded. codebuddy-main-needle",
    "Ship the compact summary fallback.",
    "Tighten the digest tests.",
];
const PROMPT_PLAIN: &str = "Investigate the migration drift in project gamma.";
const PROMPT_IMAGE: &str = "图片是这样的";
const PROMPT_ARCHIVED: &str = "Archived session prompt. codebuddy-archived-needle";
const TITLE_MAIN: &str = "Refactor the handoff digest for the CLI";
const PROMPT_STRIPPED: &str = "Check the preview layout.";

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
    // SAFETY: callers hold `ENV_LOCK`, so tests do not race on this variable.
    unsafe { std::env::set_var(key, value) }
}

fn unset_env(key: &str) {
    // SAFETY: callers hold `ENV_LOCK`, so tests do not race on this variable.
    unsafe { std::env::remove_var(key) }
}

fn with_env<T>(home: Option<&Path>, body: impl FnOnce(&CodeBuddyCNAdapter) -> T) -> T {
    let _lock = ENV_LOCK.lock().unwrap_or_else(|err| err.into_inner());
    let prev = std::env::var(HOME_ENV).ok();
    match home {
        Some(path) => set_env(HOME_ENV, &path.to_string_lossy()),
        None => unset_env(HOME_ENV),
    }
    let _restore = RestoreEnv {
        key: HOME_ENV,
        prev,
    };
    body(&CodeBuddyCNAdapter)
}

fn stamp(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
        .unwrap()
}

fn ms(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
    stamp(year, month, day, hour, minute).timestamp_millis()
}

fn write_json(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

fn text_block(text: &str, counter: &mut i32) -> Value {
    *counter += 1;
    json!({
        "type": "text",
        "text": text,
        "_meta": {"blockId": format!("block-synthetic-{counter}")},
    })
}

fn user_item(session_id: &str, order: i64, when: i64, prompt: &str, counter: &mut i32) -> Value {
    json!({
        "id": format!("mq-{when}-user-{order}"),
        "conversationId": session_id,
        "contentBlocks": [text_block(prompt, counter)],
        "previewText": prompt.chars().take(60).collect::<String>(),
        "status": "sent",
        "order": order,
        "createdAt": when,
        "updatedAt": when + 1000,
        "modeId": "craft",
        "modelId": "hy4-synthetic",
        "lastAttemptAt": when + 500,
    })
}

fn assistant_item(session_id: &str, order: i64, when: i64) -> Value {
    json!({
        "id": format!("mq-{when}-asst-{order}"),
        "conversationId": session_id,
        "contentBlocks": [{"type": "assistant", "text": "synthetic reply", "_meta": {}}],
        "previewText": "synthetic reply",
        "status": "completed",
        "order": order,
        "createdAt": when,
        "updatedAt": when + 1000,
        "modeId": "craft",
        "modelId": "hy4-synthetic",
        "lastAttemptAt": when + 500,
    })
}

fn index_row(
    session_id: &str,
    cwd: &str,
    title: &str,
    status: &str,
    created: i64,
    updated: i64,
) -> Value {
    json!({
        "conversationId": session_id,
        "cwd": cwd,
        "userId": "00000000-0000-4000-8000-000000000000",
        "title": title,
        "status": status,
        "createdAt": created,
        "updatedAt": updated,
    })
}

fn write_index(home: &Path, rows: &[Value]) {
    std::fs::create_dir_all(home).unwrap();
    let db_path = home.join("codebuddy-sessions.vscdb");
    let conn = Connection::open(&db_path).unwrap();
    conn.execute_batch(
        "
        PRAGMA journal_mode=DELETE;
        CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);
        ",
    )
    .unwrap();
    for row in rows {
        let session_id = row["conversationId"].as_str().unwrap();
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            params![
                format!("session:{session_id}"),
                serde_json::to_string(row).unwrap()
            ],
        )
        .unwrap();
    }
}

fn archive_record(payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() < 255);
    let mut record = b"genie-archived-session-ids".to_vec();
    record.push((payload.len() + 1) as u8);
    record.push(0x01);
    record.extend_from_slice(payload);
    record
}

fn write_archive_log(home: &Path, session_ids: &[&str]) {
    let payload = serde_json::to_vec(&session_ids).unwrap();
    let leveldb = home.join("Local Storage").join("leveldb");
    std::fs::create_dir_all(&leveldb).unwrap();
    std::fs::write(leveldb.join("000003.log"), archive_record(&payload)).unwrap();
}

fn extension_root(home: &Path) -> PathBuf {
    home.join("User")
        .join("globalStorage")
        .join("tencent-cloud.coding-copilot")
}

fn queue_payload(session_id: &str, updated: i64, items: Vec<Value>) -> Value {
    json!({
        "version": 2,
        "lastUpdated": updated,
        "conversations": {
            session_id: {
                "version": 2,
                "conversationId": session_id,
                "updatedAt": updated,
                "runtime": {"activated": true},
                "items": items,
            }
        }
    })
}

fn build_home(home: &Path) {
    let mut counter = 0;
    let created_main = ms(2026, 10, 20, 17, 0);
    write_index(
        home,
        &[
            index_row(
                SESSION_MAIN,
                PROJECT_ALPHA,
                TITLE_MAIN,
                "Working",
                created_main,
                ms(2026, 10, 20, 18, 8),
            ),
            index_row(
                SESSION_PLAIN,
                PROJECT_GAMMA,
                "",
                "Completed",
                ms(2026, 10, 21, 9, 0),
                ms(2026, 10, 21, 9, 30),
            ),
            index_row(
                SESSION_NO_QUEUE,
                PROJECT_BETA,
                "Session without a message queue",
                "Completed",
                ms(2026, 10, 22, 9, 0),
                ms(2026, 10, 22, 9, 30),
            ),
            index_row(
                SESSION_IMAGE,
                PROJECT_BETA,
                "",
                "Completed",
                ms(2026, 10, 23, 9, 0),
                ms(2026, 10, 23, 9, 30),
            ),
            index_row(
                SESSION_ARCHIVED,
                PROJECT_GAMMA,
                "",
                "Completed",
                ms(2026, 10, 19, 9, 0),
                ms(2026, 10, 19, 9, 30),
            ),
        ],
    );

    let extension = extension_root(home);
    let queue_dir = extension.join("message-queue");
    let mut main_items = Vec::new();
    for (order, prompt) in PROMPTS_MAIN.iter().enumerate() {
        let when = created_main + order as i64 * 900_000;
        main_items.push(user_item(
            SESSION_MAIN,
            order as i64,
            when,
            prompt,
            &mut counter,
        ));
        main_items.push(assistant_item(SESSION_MAIN, order as i64, when + 60_000));
    }
    main_items.push(user_item(
        SESSION_MAIN,
        PROMPTS_MAIN.len() as i64,
        created_main + 4_000_000,
        "<system-reminder>stale context</system-reminder>Check the preview layout.",
        &mut counter,
    ));
    write_json(
        &queue_dir.join("main-queue.json"),
        &queue_payload(SESSION_MAIN, created_main + 5_000_000, main_items),
    );
    write_json(
        &queue_dir.join("plain-queue.json"),
        &queue_payload(
            SESSION_PLAIN,
            ms(2026, 10, 21, 9, 30),
            vec![user_item(
                SESSION_PLAIN,
                0,
                ms(2026, 10, 21, 9, 5),
                PROMPT_PLAIN,
                &mut counter,
            )],
        ),
    );
    write_json(
        &queue_dir.join("image-queue.json"),
        &queue_payload(
            SESSION_IMAGE,
            ms(2026, 10, 23, 9, 30),
            vec![json!({
                "id": "mq-image-1",
                "conversationId": SESSION_IMAGE,
                "contentBlocks": [
                    {
                        "type": "image",
                        "data": "aVBORw0KGgo=",
                        "mimeType": "image/png",
                        "uri": "image.png",
                        "_meta": {},
                    },
                    {"type": "text", "text": PROMPT_IMAGE, "_meta": {}},
                ],
                "previewText": format!("image.png {PROMPT_IMAGE}"),
                "status": "sent",
                "order": 0,
                "createdAt": ms(2026, 10, 23, 9, 5),
                "updatedAt": ms(2026, 10, 23, 9, 6),
                "modeId": "craft",
                "modelId": "hy4-synthetic",
                "lastAttemptAt": ms(2026, 10, 23, 9, 6),
            })],
        ),
    );
    write_json(
        &queue_dir.join("archived-queue.json"),
        &queue_payload(
            SESSION_ARCHIVED,
            ms(2026, 10, 19, 9, 30),
            vec![user_item(
                SESSION_ARCHIVED,
                0,
                ms(2026, 10, 19, 9, 5),
                PROMPT_ARCHIVED,
                &mut counter,
            )],
        ),
    );
    // A hidden queue file and a non-json note must not change the session list or the size.
    std::fs::write(queue_dir.join(".hidden.json"), b"{}").unwrap();
    std::fs::write(queue_dir.join("notes.txt"), b"ignore me").unwrap();

    write_archive_log(home, &[SESSION_ARCHIVED]);
    write_json(
        &extension.join("todos").join(format!("{SESSION_MAIN}.json")),
        &json!({
            "conversationId": SESSION_MAIN,
            "todos": [
                {"id": "1", "status": "in_progress", "content": "Add prompt paging"},
                {"id": "2", "status": "pending", "content": "Update docs"},
                {"id": "3", "content": "   "},
                "not-an-object",
            ],
            "updatedAt": ms(2026, 10, 20, 18, 0),
        }),
    );
    let changes = extension.join("file-changes").join(SESSION_MAIN);
    for name in ["handoff.ts_1e5e6d47.json", "handoff.md_85e37a49.json"] {
        write_json(&changes.join(name), &json!({"changes": []}));
    }
    write_json(
        &extension
            .join("file-changes")
            .join(SESSION_PLAIN)
            .join("secret.ts_deadbeef.json"),
        &json!({"changes": []}),
    );
    std::fs::create_dir_all(
        extension
            .join("genie-history")
            .join("cHJvamVjdC1hbHBoYQ")
            .join("conversations")
            .join(SESSION_MAIN),
    )
    .unwrap();
    std::fs::write(home.join("last-session.json"), b"{}").unwrap();
}

fn with_store<T>(body: impl FnOnce(&CodeBuddyCNAdapter, &Path) -> T) -> T {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("codebuddy-cn-home");
    build_home(&home);
    with_env(Some(&home), |adapter| body(adapter, &home))
}

fn summaries(adapter: &CodeBuddyCNAdapter) -> Vec<SessionSummary> {
    adapter
        .iter_session_paths()
        .unwrap()
        .iter()
        .map(|path| adapter.summarize(path).unwrap())
        .collect()
}

fn search(
    query: &[&str],
    deep: bool,
    include_archived: bool,
    cwd: Option<&str>,
    since: Option<&str>,
    latest: bool,
    limit: usize,
) -> Vec<SessionSummary> {
    let adapters = vec![Arc::new(CodeBuddyCNAdapter) as Arc<dyn HarnessAdapter>];
    let opts = SearchOptions {
        query: query.iter().map(|item| (*item).to_string()).collect(),
        harness: None,
        cwd: cwd.map(str::to_string),
        since: since.map(str::to_string),
        limit,
        deep,
        include_archived,
        latest,
        timeout_secs: 0.0,
    };
    search_sessions_with(&adapters, &opts, None)
        .unwrap()
        .results
}

fn ids(items: &[SessionSummary]) -> Vec<&str> {
    items.iter().map(|item| item.session_id.as_str()).collect()
}

fn sidecars(db: &Path) -> Vec<PathBuf> {
    ["-wal", "-shm", "-journal"]
        .into_iter()
        .map(|suffix| PathBuf::from(format!("{}{suffix}", db.display())))
        .filter(|path| path.exists())
        .collect()
}

fn set_mtime(path: &Path, secs: u64) {
    let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(UNIX_EPOCH + Duration::from_secs(secs))
        .unwrap();
}

#[test]
fn registry_lists_codebuddy_cn_as_ready() {
    let adapter = lookup_harness("codebuddy-cn").unwrap();
    assert_eq!(adapter.name(), "codebuddy-cn");
    assert_eq!(adapter.aliases(), ["codebuddy-cn", "codebuddycn", "cb-cn"]);
    assert_eq!(adapter.variants(), "desktop");
    assert_eq!(
        adapter.store_hint(),
        "CodeBuddy CN/codebuddy-sessions.vscdb"
    );
    for alias in ["codebuddycn", "cb-cn"] {
        assert_eq!(lookup_harness(alias).unwrap().name(), "codebuddy-cn");
    }
    match lookup_harness("codebuddy") {
        Ok(_) => panic!("plain codebuddy must not resolve to CodeBuddy CN"),
        Err(err) => assert!(err.to_string().contains("unknown harness")),
    }

    let rows = harness_rows();
    let matched: Vec<_> = rows
        .iter()
        .filter(|row| row["name"] == "codebuddy-cn")
        .collect();
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0]["status"], "ready");
    assert_eq!(matched[0]["aliases"], "codebuddy-cn, codebuddycn, cb-cn");
    assert_eq!(matched[0]["variants"], "desktop");
    assert_eq!(matched[0]["store"], "CodeBuddy CN/codebuddy-sessions.vscdb");
    assert!(PLANNED.iter().all(|row| row.name != "codebuddy-cn"));
}

#[test]
fn empty_env_uses_the_platform_codebuddy_cn_directory() {
    with_env(None, |adapter| {
        set_env(HOME_ENV, "/tmp/fms-codebuddy-cn-home");
        assert_eq!(adapter.home(), PathBuf::from("/tmp/fms-codebuddy-cn-home"));
        assert_eq!(
            store::sessions_db(),
            PathBuf::from("/tmp/fms-codebuddy-cn-home/codebuddy-sessions.vscdb")
        );

        set_env(HOME_ENV, "");
        let home = crate::util::home_dir().unwrap();
        let expected = if cfg!(target_os = "macos") {
            home.join("Library")
                .join("Application Support")
                .join("CodeBuddy CN")
        } else if cfg!(windows) {
            std::env::var_os("APPDATA")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join("AppData").join("Roaming"))
                .join("CodeBuddy CN")
        } else {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".config"))
                .join("CodeBuddy CN")
        };
        assert_eq!(adapter.home(), expected);
    });
}

#[test]
fn sessions_list_newest_first_and_hide_the_archive() {
    with_store(|adapter, home| {
        let items = summaries(adapter);
        assert_eq!(
            ids(&items),
            vec![
                SESSION_IMAGE,
                SESSION_NO_QUEUE,
                SESSION_PLAIN,
                SESSION_MAIN,
                SESSION_ARCHIVED,
            ]
        );
        assert!(items
            .iter()
            .filter(|item| item.session_id != SESSION_ARCHIVED)
            .all(|item| !item.archived));
        assert!(items.last().unwrap().archived);

        let visible = search(&[], false, false, None, None, false, 0);
        assert_eq!(
            ids(&visible),
            vec![SESSION_IMAGE, SESSION_NO_QUEUE, SESSION_PLAIN, SESSION_MAIN]
        );
        let roots = adapter.session_roots();
        assert_eq!(roots, vec![extension_root(home)]);
        assert!(roots[0].join("genie-history").is_dir());
        assert!(home.join("last-session.json").is_file());
    });
}

#[test]
fn titles_prompts_and_virtual_paths_follow_the_index() {
    with_store(|adapter, home| {
        let items = summaries(adapter);
        let main = items
            .iter()
            .find(|item| item.session_id == SESSION_MAIN)
            .unwrap();
        assert_eq!(main.title, TITLE_MAIN);
        assert_eq!(main.first_prompt, PROMPTS_MAIN[0]);
        assert_eq!(main.last_prompt, PROMPT_STRIPPED);
        assert_eq!(main.model, "hy4-synthetic");
        assert_eq!(main.cwd, PROJECT_ALPHA);
        assert_eq!(main.updated, stamp(2026, 10, 20, 18, 8));
        assert_eq!(main.started, Some(stamp(2026, 10, 20, 17, 0)));
        assert_eq!(main.entrypoint, "desktop");
        assert!(main.version.is_empty());
        assert!(main.branch.is_empty());
        assert_eq!(main.variants, "desktop");
        assert_eq!(main.short_ref(), "codebuddy-cn:c0de9001");
        let db = home.join("codebuddy-sessions.vscdb");
        assert_eq!(
            main.path,
            PathBuf::from(format!("{}#{SESSION_MAIN}", db.display()))
        );
        assert!(adapter.owns(&db));
        assert!(adapter.owns(&main.path));
        assert!(!adapter.owns(Path::new("/tmp/not-a-codebuddy-store/file.json")));
        assert_eq!(adapter.session_id_for(Path::new("session:AbC")), "abc");
        assert_eq!(adapter.session_id_for(&main.path), SESSION_MAIN);

        let plain = items
            .iter()
            .find(|item| item.session_id == SESSION_PLAIN)
            .unwrap();
        assert_eq!(plain.title, PROMPT_PLAIN);
        assert_eq!(plain.first_prompt, PROMPT_PLAIN);

        let quiet = items
            .iter()
            .find(|item| item.session_id == SESSION_NO_QUEUE)
            .unwrap();
        assert_eq!(quiet.title, "Session without a message queue");
        assert!(quiet.first_prompt.is_empty());
        assert!(quiet.model.is_empty());
        assert_eq!(main.size_bytes, plain.size_bytes);
        assert_eq!(main.size_bytes, quiet.size_bytes);
        let queued: u64 = store::queue_files()
            .iter()
            .map(|path| std::fs::metadata(path).unwrap().len())
            .sum();
        assert_eq!(main.size_bytes, queued);
        assert!(queued > 0);
        assert!(store::queue_files().iter().all(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".json")
        }));
    });
}

#[test]
fn search_find_and_archive_follow_the_python_rules() {
    with_store(|adapter, _home| {
        let handoff = search(&["handoff"], false, false, None, None, false, 0);
        assert_eq!(ids(&handoff), vec![SESSION_MAIN]);
        assert_eq!(handoff[0].title, TITLE_MAIN);

        let migration = search(&["migration"], false, false, None, None, false, 0);
        assert_eq!(ids(&migration), vec![SESSION_PLAIN]);
        assert_eq!(migration[0].title, PROMPT_PLAIN);

        assert!(search(&["no-such-topic"], false, false, None, None, false, 0).is_empty());
        assert!(search(&["tighten"], false, false, None, None, false, 0).is_empty());
        let deep_tighten = search(&["tighten"], true, false, None, None, false, 0);
        assert_eq!(ids(&deep_tighten), vec![SESSION_MAIN]);
        assert!(search(&["synthetic reply"], false, false, None, None, false, 0).is_empty());
        let deep_reply = search(&["synthetic reply"], true, false, None, None, false, 0);
        assert_eq!(ids(&deep_reply), vec![SESSION_MAIN]);

        let by_cwd = search(&[], false, false, Some(PROJECT_ALPHA), None, false, 0);
        assert_eq!(ids(&by_cwd), vec![SESSION_MAIN]);
        let since = search(&[], false, false, None, Some("2026-10-23"), false, 0);
        assert_eq!(ids(&since), vec![SESSION_IMAGE]);
        let latest = search(&[], false, false, None, None, true, 1);
        assert_eq!(ids(&latest), vec![SESSION_IMAGE]);

        assert!(search(
            &["codebuddy-archived-needle"],
            true,
            false,
            None,
            None,
            false,
            0
        )
        .is_empty());
        let archived = search(
            &["codebuddy-archived-needle"],
            true,
            true,
            None,
            None,
            false,
            0,
        );
        assert_eq!(ids(&archived), vec![SESSION_ARCHIVED]);
        let everyone = search(&[], false, true, None, None, false, 0);
        assert_eq!(everyone.len(), 5);
        assert!(everyone.iter().any(|item| item.archived));

        let found = adapter.find("C0DE9005").unwrap();
        assert_eq!(found.len(), 1);
        assert!(found[0].archived);
        assert!(adapter.find(" c0de9001").unwrap().is_empty());
        assert!(adapter.find("ffff").unwrap().is_empty());
        assert_eq!(adapter.find("").unwrap().len(), 5);

        let main = summaries(adapter)
            .into_iter()
            .find(|item| item.session_id == SESSION_MAIN)
            .unwrap();
        let image = summaries(adapter)
            .into_iter()
            .find(|item| item.session_id == SESSION_IMAGE)
            .unwrap();
        assert!(adapter
            .contains(&main, &["hy4-synthetic".to_string()])
            .unwrap());
        assert!(adapter
            .contains(
                &main,
                &["refactor".to_string(), "codebuddy-main-needle".to_string()],
            )
            .unwrap());
        // "preview" is a substring of the JSON key previewText, so it is not a cross-item example.
        assert!(!adapter
            .contains(&main, &["tighten".to_string(), "ship".to_string()])
            .unwrap());
        assert!(adapter.contains(&main, &[]).unwrap());
        assert!(adapter
            .contains(&image, &["image.png".to_string()])
            .unwrap());
        let image_prompts: Vec<_> = adapter.iter_prompts(&image).unwrap().collect();
        assert_eq!(image_prompts.len(), 1);
        assert_eq!(image_prompts[0].text, PROMPT_IMAGE);
        assert!(!image_prompts[0].text.contains("image.png"));
    });
}

#[test]
fn show_and_prompts_use_the_virtual_path() {
    with_store(|adapter, home| {
        let harness = vec![NAME.to_string()];
        let db = home.join("codebuddy-sessions.vscdb");
        let source = format!("{}#{SESSION_MAIN}", db.display());
        let detail = crate::service::load_session(&source, Some(&harness)).unwrap();
        assert_eq!(detail.summary.session_id, SESSION_MAIN);
        assert_eq!(detail.turn_count, 4);
        assert_eq!(detail.exchanges.len(), 4);
        assert_eq!(detail.exchanges[0].user_text, PROMPTS_MAIN[0]);
        assert_eq!(detail.exchanges[3].user_text, PROMPT_STRIPPED);
        assert!(detail
            .exchanges
            .iter()
            .all(|item| item.assistant_texts.is_empty()));
        assert!(detail.compact_summary.is_empty());
        assert!(detail.tool_counts.is_empty());
        assert!(detail.recent_tools.is_empty());
        assert_eq!(
            detail.todos,
            vec![
                TodoItem {
                    id: None,
                    subject: "Add prompt paging".to_string(),
                    description: None,
                    status: "in_progress".to_string(),
                },
                TodoItem {
                    id: None,
                    subject: "Update docs".to_string(),
                    description: None,
                    status: "pending".to_string(),
                },
            ]
        );
        assert_eq!(
            detail.edited_files,
            vec![
                EditedFile {
                    path: "handoff.md".to_string(),
                    count: 1,
                },
                EditedFile {
                    path: "handoff.ts".to_string(),
                    count: 1,
                },
            ]
        );
        assert!(adapter.resume_argv(&detail.summary).is_none());
        assert!(adapter.usage_summary(&detail.summary).unwrap().is_none());

        let quiet = crate::service::load_session("codebuddy-cn:c0de9003", Some(&harness)).unwrap();
        assert_eq!(quiet.summary.session_id, SESSION_NO_QUEUE);
        assert_eq!(quiet.turn_count, 0);
        assert!(quiet.exchanges.is_empty());

        let archived = crate::service::load_session("cb-cn:c0de9005", Some(&harness)).unwrap();
        assert!(archived.summary.archived);
        assert_eq!(archived.turn_count, 1);

        let page = crate::service::list_prompts(
            "codebuddy-cn:c0de9001",
            Some(&harness),
            2,
            2,
            PromptOrder::Oldest,
            false,
        )
        .unwrap();
        assert_eq!(page.total, 4);
        assert_eq!(page.prompts.len(), 2);
        assert_eq!(page.prompts[0].1.text, PROMPTS_MAIN[2]);
        assert_eq!(page.prompts[1].1.text, PROMPT_STRIPPED);
        assert!(!page.prompts[1].1.text.contains("stale context"));
        assert_eq!(page.prompts[0].0, 3);

        let counted =
            crate::service::list_prompts(&source, Some(&harness), 0, 0, PromptOrder::Oldest, true)
                .unwrap();
        assert_eq!(counted.total, 4);
        assert!(counted.prompts.is_empty());

        let image = crate::service::list_prompts(
            "codebuddy-cn:c0de9004",
            Some(&harness),
            0,
            0,
            PromptOrder::Oldest,
            false,
        )
        .unwrap();
        assert_eq!(image.prompts.len(), 1);
        assert_eq!(image.prompts[0].1.text, PROMPT_IMAGE);
        assert!(!image.prompts[0].1.text.contains("synthetic reply"));

        let past = crate::service::list_prompts(
            "codebuddy-cn:c0de9001",
            Some(&harness),
            99,
            20,
            PromptOrder::Oldest,
            false,
        )
        .unwrap();
        assert!(past.prompts.is_empty());
        assert_eq!(past.total, 4);

        match crate::service::load_session("codebuddy-cn:ffffffff", Some(&harness)) {
            Ok(_) => panic!("unknown prefix should not resolve"),
            Err(err) => assert!(err.to_string().contains("no session matched")),
        }
        let ghost = store::virtual_path("ffffffff-ffff-ffff-ffff-ffffffffffff");
        match adapter.summarize(&ghost) {
            Ok(_) => panic!("unknown id should not summarize"),
            Err(err) => assert!(err.to_string().contains("unknown CodeBuddy CN session")),
        }
    });
}

#[test]
fn doctor_counts_every_indexed_session_and_an_empty_home() {
    with_store(|_adapter, _home| {
        let adapters = vec![Arc::new(CodeBuddyCNAdapter) as Arc<dyn HarnessAdapter>];
        let report = crate::service::doctor_with(&adapters, false);
        let store = &report["stores"][0];
        assert_eq!(store["candidates"], 5);
        assert_eq!(store["readable"], 5);
        assert_eq!(store["skipped"], 0);
    });

    let tmp = tempfile::TempDir::new().unwrap();
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    with_env(Some(&empty), |_adapter| {
        let adapters = vec![Arc::new(CodeBuddyCNAdapter) as Arc<dyn HarnessAdapter>];
        let report = crate::service::doctor_with(&adapters, false);
        assert_eq!(report["stores"][0]["candidates"], 0);
        assert!(search(&[], false, true, None, None, false, 0).is_empty());
        let db = empty.join("codebuddy-sessions.vscdb");
        assert!(!db.exists());
        assert!(sidecars(&db).is_empty());
    });
}

#[test]
fn reading_a_store_does_not_create_wal_or_shm_sidecars() {
    with_store(|adapter, home| {
        let db = home.join("codebuddy-sessions.vscdb");
        assert!(sidecars(&db).is_empty());
        let before = std::fs::read(&db).unwrap();
        let mtime = std::fs::metadata(&db).unwrap().modified().unwrap();

        let items = summaries(adapter);
        let main = items
            .iter()
            .find(|item| item.session_id == SESSION_MAIN)
            .unwrap()
            .clone();
        let _ = adapter.load(&main).unwrap();
        let _ = adapter.iter_prompts(&main).unwrap().count();
        let _ = adapter
            .contains(&main, &["hy4-synthetic".to_string()])
            .unwrap();
        let _ = search(&["handoff"], true, true, None, None, false, 0);

        assert_eq!(std::fs::read(&db).unwrap(), before);
        assert_eq!(std::fs::metadata(&db).unwrap().modified().unwrap(), mtime);
        assert!(sidecars(&db).is_empty());
    });
}

#[test]
fn wal_mode_reads_leave_the_database_and_wal_bytes_unchanged() {
    with_store(|adapter, home| {
        let db = home.join("codebuddy-sessions.vscdb");
        let writer = Connection::open(&db).unwrap();
        writer
            .execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
            .unwrap();
        writer
            .execute(
                "UPDATE ItemTable SET value = value WHERE key LIKE 'session:%'",
                [],
            )
            .unwrap();
        let wal = PathBuf::from(format!("{}-wal", db.display()));
        assert!(wal.is_file(), "writer should have created a WAL");
        let db_bytes = std::fs::read(&db).unwrap();
        let db_mtime = std::fs::metadata(&db).unwrap().modified().unwrap();
        let wal_bytes = std::fs::read(&wal).unwrap();

        let items = summaries(adapter);
        let main = items
            .iter()
            .find(|item| item.session_id == SESSION_MAIN)
            .unwrap()
            .clone();
        let _ = adapter.load(&main).unwrap();
        let _ = search(&["handoff"], true, false, None, None, false, 0);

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
fn missing_corrupt_and_locked_databases_degrade() {
    let tmp = tempfile::TempDir::new().unwrap();
    let missing = tmp.path().join("missing.vscdb");
    assert!(super::db::sessions(&missing).is_empty());
    assert!(sidecars(&missing).is_empty());

    let corrupt = tmp.path().join("corrupt.vscdb");
    std::fs::write(&corrupt, b"this is not sqlite").unwrap();
    assert!(super::db::sessions(&corrupt).is_empty());
    assert!(sidecars(&corrupt).is_empty());
    assert_eq!(std::fs::read(&corrupt).unwrap(), b"this is not sqlite");

    let home = tmp.path().join("broken-home");
    std::fs::create_dir_all(&home).unwrap();
    let db = home.join("codebuddy-sessions.vscdb");
    std::fs::write(&db, b"still not sqlite").unwrap();
    with_env(Some(&home), |adapter| {
        assert!(adapter.iter_session_paths().unwrap().is_empty());
        assert!(sidecars(&db).is_empty());
    });

    let queued = tmp.path().join("bad-queue-home");
    write_index(
        &queued,
        &[index_row(
            "bad-queue",
            PROJECT_ALPHA,
            "Still listed",
            "Working",
            10,
            20,
        )],
    );
    let queue = extension_root(&queued).join("message-queue");
    std::fs::create_dir_all(&queue).unwrap();
    std::fs::write(queue.join("bad.json"), [0xff, 0xfe, b'{']).unwrap();
    std::fs::write(queue.join("also-bad.json"), b"{not json").unwrap();
    let todos = extension_root(&queued).join("todos");
    std::fs::create_dir_all(&todos).unwrap();
    std::fs::write(todos.join("bad-queue.json"), [0xff, 0xfe]).unwrap();
    with_env(Some(&queued), |adapter| {
        let items = summaries(adapter);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "Still listed");
        assert!(items[0].first_prompt.is_empty());
        let detail = adapter.load(&items[0]).unwrap();
        assert!(detail.todos.is_empty());
        assert_eq!(detail.turn_count, 0);
        assert!(sidecars(&queued.join("codebuddy-sessions.vscdb")).is_empty());
    });

    let locked_db = tmp.path().join("locked.vscdb");
    {
        let conn = Connection::open(&locked_db).unwrap();
        conn.execute_batch(
            "
            PRAGMA journal_mode=DELETE;
            CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);
            ",
        )
        .unwrap();
        let row = index_row("lock-id", "~/kept/project", "Locked", "Working", 1, 2);
        conn.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            params!["session:lock-id", serde_json::to_string(&row).unwrap()],
        )
        .unwrap();
        conn.execute_batch("BEGIN EXCLUSIVE").unwrap();
        let during = super::db::sessions(&locked_db);
        conn.execute_batch("COMMIT").unwrap();
        let after = super::db::sessions(&locked_db);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].session_id, "lock-id");
        assert_eq!(after[0].cwd, "~/kept/project");
        if during.is_empty() {
            assert_eq!(after.len(), 1);
        }
        drop(conn);
    }
}

#[test]
fn index_cache_invalidates_and_bad_rows_are_skipped() {
    let tmp = tempfile::TempDir::new().unwrap();
    let db = tmp.path().join("index.vscdb");
    let conn = Connection::open(&db).unwrap();
    conn.execute_batch(
        "
        PRAGMA journal_mode=DELETE;
        CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);
        ",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
        params![
            "session:kept",
            r#"{"conversationId":"Kept","cwd":"~/work","title":"Hello","createdAt":"2026-10-20T17:00:00Z","updatedAt":"1761000000000"}"#
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
        params![
            "session:FromKey",
            r#"{"conversationId":"","cwd":"~/from-key"}"#
        ],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
        params!["session:bad-json", "not-json"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
        params!["session:array", "[]"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
        params!["session:", r#"{"conversationId":""}"#],
    )
    .unwrap();
    drop(conn);

    let first = super::db::sessions(&db);
    let ids: Vec<_> = first.iter().map(|item| item.session_id.as_str()).collect();
    assert!(ids.contains(&"kept"));
    assert!(ids.contains(&"fromkey"));
    assert_eq!(ids.len(), 2);
    let kept = first.iter().find(|item| item.session_id == "kept").unwrap();
    assert_eq!(kept.cwd, "~/work");
    assert_eq!(kept.created, Some(stamp(2026, 10, 20, 17, 0)));
    assert!(kept.updated.is_none());

    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
        params![
            "session:added",
            r#"{"conversationId":"added","cwd":"/tmp"}"#
        ],
    )
    .unwrap();
    drop(conn);
    let second = super::db::sessions(&db);
    assert_eq!(second.len(), 3);
    assert!(second.iter().any(|item| item.session_id == "added"));
}

#[test]
fn parser_filters_prompts_tools_and_file_names() {
    assert_eq!(
        parser::clean_prompt("<task-notification>ping</task-notification> Keep going."),
        "Keep going."
    );
    assert_eq!(
        parser::choose_title("Fix the digest", "继续"),
        "Fix the digest"
    );
    assert_eq!(
        parser::epoch_ms(&json!("2026-10-20T18:08:00Z")),
        Some(stamp(2026, 10, 20, 18, 8))
    );
    assert!(parser::epoch_ms(&json!("1761000000000")).is_none());
    assert_eq!(
        parser::epoch_ms(&json!(ms(2026, 10, 20, 18, 8))),
        Some(stamp(2026, 10, 20, 18, 8))
    );
    assert!(parser::epoch_ms(&json!(0)).is_none());
    assert!(parser::epoch_ms(&json!(true)).is_none());
    assert_eq!(
        parser::json_blob(&json!({"a": 1, "b": ["x", true]})),
        r#"{"a": 1, "b": ["x", true]}"#
    );
    assert_eq!(
        parser::edited_files_from_names(&[
            "handoff.ts_aaa.json".to_string(),
            "handoff.ts_bbb.json".to_string(),
            "README.json".to_string(),
            "_abcd.json".to_string(),
            "handoff.md_ccc.json".to_string(),
        ]),
        vec![
            EditedFile {
                path: "README.json".to_string(),
                count: 1,
            },
            EditedFile {
                path: "_abcd.json".to_string(),
                count: 1,
            },
            EditedFile {
                path: "handoff.md".to_string(),
                count: 1,
            },
            EditedFile {
                path: "handoff.ts".to_string(),
                count: 2,
            },
        ]
    );

    let bytes = serde_json::to_vec(&json!({
        "conversations": {
            "Case-Id": {
                "items": [
                    {
                        "status": "sent",
                        "order": 1,
                        "createdAt": "not-a-clock",
                        "contentBlocks": [{"type": "text", "text": "second"}],
                        "modelId": "later-model",
                    },
                    {
                        "status": "sent",
                        "order": true,
                        "createdAt": 0,
                        "previewText": "fallback preview",
                        "contentBlocks": [{"type": "image", "uri": "pic.png"}],
                    },
                ]
            }
        }
    }))
    .unwrap();
    let mut items = parser::items_in_queue(&bytes, "case-id");
    items.sort_by(|left, right| {
        left.order
            .cmp(&right.order)
            .then_with(|| left.created_key.cmp(&right.created_key))
    });
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].order, 1);
    assert!(items[0].created_key.is_empty());
    assert_eq!(items[0].prompt, "fallback preview");
    assert!(items[0].is_user);
    assert!(items[0].timestamp.is_none());
    assert_eq!(items[1].prompt, "second");
    assert_eq!(items[1].model_id, "later-model");
    assert!(parser::items_in_queue(&[0xff, 0xfe], "case-id").is_empty());
    assert!(parser::parse_todos(&[0xff, 0xfe]).is_empty());
}

#[test]
fn load_keeps_the_first_fifty_prompts_and_still_reads_later_tools() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let session_id = "cap-session";
    write_index(
        &home,
        &[index_row(
            session_id,
            "~/kept/project",
            "",
            "Working",
            10,
            20,
        )],
    );
    let mut items = Vec::new();
    for order in 0..51 {
        items.push(json!({
            "status": "sent",
            "order": order,
            "createdAt": 1_000 + order,
            "contentBlocks": [{"type": "text", "text": format!("prompt {order}")}],
            "previewText": format!("prompt {order}"),
        }));
    }
    items.push(json!({
        "status": "completed",
        "order": 100,
        "createdAt": 9_000,
        "compactSummary": "Handoff parser work summarized.",
        "contentBlocks": [
            {"type": "assistant", "text": "synthetic reply"},
            {
                "type": "tool_use",
                "name": "Edit",
                "input": {"file_path": "src/handoff.ts"},
            },
        ],
    }));
    write_json(
        &extension_root(&home).join("message-queue").join("cap.json"),
        &queue_payload(session_id, 20, items),
    );
    let mut todos = Vec::new();
    for index in 0..401 {
        todos.push(json!({"content": format!("todo {index:03}"), "status": "pending"}));
    }
    write_json(
        &extension_root(&home)
            .join("todos")
            .join(format!("{session_id}.json")),
        &json!({"todos": todos}),
    );
    let changes = extension_root(&home).join("file-changes").join(session_id);
    for index in 0..31 {
        write_json(
            &changes.join(format!("f{index:02}_hash.json")),
            &json!({"changes": []}),
        );
    }

    with_env(Some(&home), |adapter| {
        let summary = summaries(adapter).pop().unwrap();
        assert_eq!(summary.cwd, "~/kept/project");
        assert_eq!(summary.title, "prompt 50");
        let detail = adapter.load(&summary).unwrap();
        assert_eq!(detail.turn_count, 50);
        assert_eq!(detail.exchanges.len(), 50);
        assert_eq!(detail.exchanges[0].user_text, "prompt 0");
        assert_eq!(detail.exchanges[49].user_text, "prompt 49");
        assert_eq!(detail.compact_summary, "Handoff parser work summarized.");
        assert_eq!(detail.tool_counts.get("Edit"), Some(&1));
        assert_eq!(detail.recent_tools.len(), 1);
        assert_eq!(detail.recent_tools[0].detail, "src/handoff.ts");
        assert_eq!(detail.todos.len(), 400);
        assert_eq!(detail.todos[0].subject, "todo 000");
        assert_eq!(detail.todos[399].subject, "todo 399");
        assert_eq!(detail.edited_files.len(), 30);
        assert_eq!(detail.edited_files[0].path, "f00");
        assert_eq!(detail.edited_files[29].path, "f29");
        let prompts: Vec<_> = adapter.iter_prompts(&summary).unwrap().collect();
        assert_eq!(prompts.len(), 51);
        assert_eq!(prompts[50].text, "prompt 50");
        assert!(prompts
            .iter()
            .all(|prompt| prompt.text != "synthetic reply"));
    });
}

#[test]
fn long_prompts_ellipsis_only_on_the_summary_line() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let session_id = "long-session";
    let text = "测".repeat(4001);
    write_index(
        &home,
        &[index_row(session_id, PROJECT_ALPHA, "", "Working", 10, 20)],
    );
    write_json(
        &extension_root(&home)
            .join("message-queue")
            .join("long.json"),
        &queue_payload(
            session_id,
            20,
            vec![json!({
                "status": "sent",
                "order": 0,
                "createdAt": 10,
                "contentBlocks": [{"type": "text", "text": text}],
            })],
        ),
    );
    with_env(Some(&home), |adapter| {
        let summary = summaries(adapter).pop().unwrap();
        let first: Vec<char> = summary.first_prompt.chars().collect();
        assert_eq!(first.len(), 4000);
        assert_eq!(*first.last().unwrap(), '…');
        assert!(first[..3999].iter().all(|ch| *ch == '测'));
        let detail = adapter.load(&summary).unwrap();
        let shown: Vec<char> = detail.exchanges[0].user_text.chars().collect();
        assert_eq!(shown.len(), 4000);
        assert!(shown.iter().all(|ch| *ch == '测'));
        let prompts: Vec<_> = adapter.iter_prompts(&summary).unwrap().collect();
        assert_eq!(prompts[0].text.chars().count(), 4001);
    });
}

#[test]
fn the_newest_archive_record_wins_including_an_empty_list() {
    let tmp = tempfile::TempDir::new().unwrap();
    let home = tmp.path().join("home");
    let leveldb = home.join("Local Storage").join("leveldb");
    std::fs::create_dir_all(&leveldb).unwrap();
    let older = leveldb.join("000001.log");
    let newer = leveldb.join("000002.log");
    let mut first = archive_record(br#"["Old-Id", 3, ""]"#);
    first.extend(b"genie-archived-session-ids\n\x01");
    first.extend(archive_record(br#"["Second-Id"]"#));
    std::fs::write(&older, first).unwrap();
    std::fs::write(&newer, archive_record(br#"["New-Id"]"#)).unwrap();
    set_mtime(&older, 1_700_000_000);
    set_mtime(&newer, 1_700_000_100);
    with_env(Some(&home), |_adapter| {
        let ids = store::archived_ids();
        assert_eq!(ids.len(), 1);
        assert!(ids.contains("new-id"));
    });

    std::fs::write(&newer, archive_record(b"[]")).unwrap();
    set_mtime(&newer, 1_700_000_200);
    with_env(Some(&home), |_adapter| {
        assert!(store::archived_ids().is_empty());
    });
}
