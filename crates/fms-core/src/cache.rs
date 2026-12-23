//! WAL-aware file stamp and bounded LRU cache for read-only polling.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::UNIX_EPOCH;

const DEFAULT_MAX_CACHE_ENTRIES: usize = 256;

/// Combined modification stamp of a primary file (e.g. SQLite DB) and its
/// optional `-wal` sidecar.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct WalAwareFileStamp {
    pub path: String,
    pub mtime_secs: u64,
    pub mtime_nanos: u32,
    pub len: u64,
    pub wal_mtime_secs: u64,
    pub wal_mtime_nanos: u32,
    pub wal_len: u64,
}

impl WalAwareFileStamp {
    /// Newer `(secs, nanos)` between the main file and `-wal`.
    pub fn effective_mtime(&self) -> (u64, u32) {
        let db = (self.mtime_secs, self.mtime_nanos);
        let wal = (self.wal_mtime_secs, self.wal_mtime_nanos);
        if wal > db {
            wal
        } else {
            db
        }
    }

    /// Effective modification time in Unix milliseconds.
    pub fn effective_mtime_ms(&self) -> i64 {
        let (secs, nanos) = self.effective_mtime();
        let ms = u128::from(secs)
            .saturating_mul(1000)
            .saturating_add(u128::from(nanos) / 1_000_000);
        i64::try_from(ms).unwrap_or(i64::MAX)
    }
}

/// Build the `-wal` sidecar path preserving the full file extension.
pub fn wal_path_for(db_path: &Path) -> PathBuf {
    let mut os = OsString::from(db_path.as_os_str());
    os.push("-wal");
    PathBuf::from(os)
}

fn system_time_to_pair(meta: &fs::Metadata) -> (u64, u32) {
    match meta.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => (d.as_secs(), d.subsec_nanos()),
            Err(_) => (0, 0),
        },
        Err(_) => (0, 0),
    }
}

/// Collect a WAL-aware stamp for `path`. Returns `Ok(None)` when missing or
/// not a regular file; propagates permission or other I/O errors.
pub fn extract_wal_aware_stamp(path: &Path) -> io::Result<Option<WalAwareFileStamp>> {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if !meta.is_file() {
        return Ok(None);
    }

    let (mtime_secs, mtime_nanos) = system_time_to_pair(&meta);
    let wal_path = wal_path_for(path);
    let (wal_mtime_secs, wal_mtime_nanos, wal_len) = match fs::metadata(&wal_path) {
        Ok(wal_meta) if wal_meta.is_file() => {
            let (secs, nanos) = system_time_to_pair(&wal_meta);
            (secs, nanos, wal_meta.len())
        }
        Ok(_) => (0, 0, 0),
        Err(err) if err.kind() == io::ErrorKind::NotFound => (0, 0, 0),
        Err(err) => return Err(err),
    };

    Ok(Some(WalAwareFileStamp {
        path: path.to_string_lossy().to_string(),
        mtime_secs,
        mtime_nanos,
        len: meta.len(),
        wal_mtime_secs,
        wal_mtime_nanos,
        wal_len,
    }))
}

/// Thread-safe bounded LRU cache keyed by `WalAwareFileStamp`.
pub struct FileStampCache<V> {
    inner: Mutex<HashMap<String, (WalAwareFileStamp, V, u64)>>,
    seq: AtomicU64,
    max_entries: usize,
}

impl<V: Clone> FileStampCache<V> {
    pub fn new(max_entries: usize) -> Self {
        Self {
            inner: Mutex::new(HashMap::new()),
            seq: AtomicU64::new(1),
            max_entries: max_entries.max(1),
        }
    }

    pub fn with_default_capacity() -> Self {
        Self::new(DEFAULT_MAX_CACHE_ENTRIES)
    }

    fn lock_recovered(&self) -> MutexGuard<'_, HashMap<String, (WalAwareFileStamp, V, u64)>> {
        match self.inner.lock() {
            Ok(guard) => guard,
            Err(poisoned) => {
                let mut guard = poisoned.into_inner();
                guard.clear();
                self.inner.clear_poison();
                guard
            }
        }
    }

    pub fn get_if_fresh(&self, path: &str, stamp: &WalAwareFileStamp) -> Option<V> {
        let mut guard = self.lock_recovered();
        let entry = guard.get_mut(path)?;
        if &entry.0 == stamp {
            entry.2 = self.seq.fetch_add(1, Ordering::Relaxed);
            Some(entry.1.clone())
        } else {
            None
        }
    }

    pub fn insert(&self, path: String, stamp: WalAwareFileStamp, value: V) {
        let tick = self.seq.fetch_add(1, Ordering::Relaxed);
        let mut guard = self.lock_recovered();
        if guard.len() >= self.max_entries && !guard.contains_key(&path) {
            if let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, (_, _, seq))| *seq)
                .map(|(k, _)| k.clone())
            {
                guard.remove(&oldest_key);
            }
        }
        guard.insert(path, (stamp, value, tick));
    }

    pub fn remove(&self, path: &str) {
        self.lock_recovered().remove(path);
    }

    pub fn clear(&self) {
        self.lock_recovered().clear();
    }

    pub fn retain_paths(&self, active_paths: &HashSet<String>) {
        self.lock_recovered()
            .retain(|path, _| active_paths.contains(path));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;
    use tempfile::TempDir;

    #[test]
    fn wal_aware_stamp_detects_uncheckpointed_wal_changes() {
        let tmp = TempDir::new().unwrap();
        let db_path = tmp.path().join("state.sqlite");

        let rw = Connection::open(&db_path).unwrap();
        rw.pragma_update(None, "journal_mode", "WAL").unwrap();
        rw.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT);", [])
            .unwrap();
        rw.execute("INSERT INTO items (val) VALUES ('v1');", [])
            .unwrap();

        let stamp1 = extract_wal_aware_stamp(&db_path).unwrap().unwrap();
        rw.execute("INSERT INTO items (val) VALUES ('v2');", [])
            .unwrap();

        let stamp2 = extract_wal_aware_stamp(&db_path).unwrap().unwrap();
        assert_ne!(stamp1, stamp2);
        assert!(stamp2.wal_len > stamp1.wal_len);
        assert!(stamp2.effective_mtime_ms() >= stamp1.effective_mtime_ms());
    }

    #[test]
    fn cache_bounds_capacity_and_recovers_from_poisoned_mutex() {
        let cache = FileStampCache::new(2);
        let stamp_a = WalAwareFileStamp {
            path: "a".into(),
            mtime_secs: 1,
            mtime_nanos: 0,
            len: 10,
            wal_mtime_secs: 0,
            wal_mtime_nanos: 0,
            wal_len: 0,
        };
        let stamp_b = WalAwareFileStamp {
            path: "b".into(),
            ..stamp_a.clone()
        };
        let stamp_c = WalAwareFileStamp {
            path: "c".into(),
            ..stamp_a.clone()
        };

        cache.insert("a".into(), stamp_a.clone(), 1);
        cache.insert("b".into(), stamp_b.clone(), 2);
        assert_eq!(cache.get_if_fresh("a", &stamp_a), Some(1));
        cache.insert("c".into(), stamp_c.clone(), 3);
        assert_eq!(cache.get_if_fresh("b", &stamp_b), None);
        assert_eq!(cache.get_if_fresh("a", &stamp_a), Some(1));
        assert_eq!(cache.get_if_fresh("c", &stamp_c), Some(3));

        let mut keep = HashSet::new();
        keep.insert("c".to_string());
        cache.retain_paths(&keep);
        assert_eq!(cache.get_if_fresh("a", &stamp_a), None);

        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = cache.inner.lock().unwrap();
            panic!("simulate mutex poison");
        }));
        assert_eq!(cache.get_if_fresh("c", &stamp_c), None);
        cache.insert("c".into(), stamp_c.clone(), 99);
        assert_eq!(cache.get_if_fresh("c", &stamp_c), Some(99));
    }
}
