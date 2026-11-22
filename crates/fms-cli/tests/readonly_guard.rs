use fms_core::fingerprint::fingerprint_store;
use fms_core::sqlite_ro::open_readonly;
use rusqlite::Connection;
use tempfile::TempDir;

#[test]
fn readonly_sqlite_and_fingerprint_never_create_wal_or_shm_in_readonly_dir() {
    let tmp = TempDir::new().unwrap();
    let store_dir = tmp.path().join("store");
    std::fs::create_dir(&store_dir).unwrap();
    let db_path = store_dir.join("sessions.sqlite");

    {
        let conn = Connection::open(&db_path).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.execute(
            "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, title) VALUES ('s1', 'SECRET_SHOULD_NOT_LEAK')",
            [],
        )
        .unwrap();
        // Checkpoint and close so main db has all rows cleanly before locking directory
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }

    // Remove any leftover wal/shm files from creation time, then lock permissions on Unix
    for suffix in ["-wal", "-shm"] {
        let p = store_dir.join(format!("sessions.sqlite{suffix}"));
        if p.exists() {
            let _ = std::fs::remove_file(p);
        }
    }

    let bytes_before = std::fs::read(&db_path).unwrap();

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    }

    // Must still open and query cleanly (via immutable=1 fallback if needed)
    let conn = open_readonly(&db_path, 1000).expect("open_readonly on locked WAL dir");
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    drop(conn);

    // Fingerprint must also succeed and never leak content
    let fp = fingerprint_store(std::slice::from_ref(&db_path));
    let dumped = serde_json::to_string(&fp).unwrap();
    assert!(!dumped.contains("SECRET_SHOULD_NOT_LEAK"));
    assert_eq!(fp["kinds"]["sqlite"]["files"], 1);
    assert_eq!(fp["kinds"]["sqlite"]["records"], 1);

    // Verify no sidecar files were created and bytes are unchanged
    let entries: Vec<_> = std::fs::read_dir(&store_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["sessions.sqlite".to_string()]);
    assert_eq!(std::fs::read(&db_path).unwrap(), bytes_before);

    // Restore permissions so TempDir cleanup succeeds cleanly
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&store_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
}
