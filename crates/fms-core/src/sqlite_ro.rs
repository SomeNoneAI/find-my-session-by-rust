use rusqlite::{Connection, OpenFlags};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Convert a local filesystem path into a properly percent-encoded `file://` URI
/// suitable for SQLite URI mode on Unix and Windows.
pub fn path_to_file_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let mut encoded = String::with_capacity(raw.len() + 16);
    encoded.push_str("file://");

    #[cfg(windows)]
    let normalized = raw.replace('\\', "/");
    #[cfg(not(windows))]
    let normalized = raw.into_owned();

    if !normalized.starts_with('/') {
        encoded.push('/');
    }

    for byte in normalized.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                encoded.push(*byte as char)
            }
            other => {
                encoded.push_str(&format!("%{:02X}", other));
            }
        }
    }
    encoded
}

/// Open a SQLite database strictly read-only.
///
/// Tries `?mode=ro` first so live WAL changes are visible, and falls back to
/// `?mode=ro&immutable=1` when that open cannot query the schema. A WAL file
/// whose `-shm` sidecar is missing is opened immutable immediately: `mode=ro`
/// would create the sidecar in a writable directory, and the immutable
/// snapshot still sees pages already checkpointed into the main database.
pub fn open_readonly(path: &Path, timeout_ms: u64) -> Result<Connection, rusqlite::Error> {
    let base_uri = path_to_file_uri(path);
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    if !wal_missing_shm(path) {
        let primary_uri = format!("{base_uri}?mode=ro");
        if let Ok(conn) = Connection::open_with_flags(&primary_uri, flags) {
            let _ = conn.busy_timeout(Duration::from_millis(timeout_ms));
            match conn.query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(())) {
                Ok(()) | Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(conn),
                Err(_) => {}
            }
        }
    }

    let fallback_uri = format!("{base_uri}?mode=ro&immutable=1");
    let conn = Connection::open_with_flags(&fallback_uri, flags)?;
    let _ = conn.busy_timeout(Duration::from_millis(timeout_ms));
    Ok(conn)
}

/// SQLite header byte 18 is the write version. `2` means WAL. Opening that
/// file with `mode=ro` creates `-shm` when the sidecar is absent.
fn wal_missing_shm(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mut header = [0u8; 20];
    if file.read_exact(&mut header).is_err() {
        return false;
    }
    &header[..16] == b"SQLite format 3\0" && header[18] == 2 && !sidecar(path, "-shm").is_file()
}

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn encodes_spaces_and_hash_in_uri() {
        let uri = path_to_file_uri(Path::new("/tmp/my dir/test#1.sqlite"));
        assert_eq!(uri, "file:///tmp/my%20dir/test%231.sqlite");
    }

    #[test]
    fn opens_readonly_without_creating_wal_or_mutating() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("sample.sqlite");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)", [])
                .unwrap();
            conn.execute("INSERT INTO items (id, name) VALUES (1, 'alpha')", [])
                .unwrap();
        }
        let ro = open_readonly(&db_path, 1000).unwrap();
        let name: String = ro
            .query_row("SELECT name FROM items WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "alpha");
        // Verify writes are strictly rejected
        assert!(ro
            .execute("INSERT INTO items (id, name) VALUES (2, 'beta')", [])
            .is_err());
    }

    #[test]
    fn opens_wal_without_shm_and_creates_no_sidecar() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("wal.sqlite");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;")
                .unwrap();
            conn.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, name TEXT)", [])
                .unwrap();
            conn.execute("INSERT INTO items (id, name) VALUES (1, 'alpha')", [])
                .unwrap();
            conn.execute_batch("PRAGMA wal_checkpoint(FULL);").unwrap();
        }
        let shm = sidecar(&db_path, "-shm");
        let _ = std::fs::remove_file(&shm);
        let mut before: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        before.sort();

        let ro = open_readonly(&db_path, 1000).unwrap();
        let name: String = ro
            .query_row("SELECT name FROM items WHERE id = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "alpha");
        drop(ro);

        let mut after: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        after.sort();
        assert_eq!(before, after);
        assert!(!shm.exists());
    }
}
