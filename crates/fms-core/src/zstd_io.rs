//! Pure-Rust streaming zstd decoding (`ruzstd`) and bounded scan caching.
//!
//! No external `zstd` CLI or C library is required; compressed stores such as
//! Codex (`.jsonl.zst`) and DeepSeek (`.jsonl.zstd`) work out of the box on
//! every platform.

use std::any::Any;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::UNIX_EPOCH;

use crate::error::{FmsError, FmsResult};

const SCAN_CACHE_MAX_ENTRIES: usize = 32;
const SCAN_CACHE_MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScanCacheKey {
    pub path: PathBuf,
    pub mtime_ns: u128,
    pub size: u64,
}

pub fn scan_cache_key(path: &Path) -> Option<ScanCacheKey> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ns = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Some(ScanCacheKey {
        path: path.to_path_buf(),
        mtime_ns,
        size: meta.len(),
    })
}

/// Decompress at most `cap` bytes from a zstd-compressed file using pure-Rust `ruzstd`.
pub fn decompress_head(path: &Path, cap: usize) -> FmsResult<Vec<u8>> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut decoder = ruzstd::StreamingDecoder::new(reader)
        .map_err(|e| FmsError::Parse(format!("cannot decompress {}: {e}", path.display())))?;
    let mut out = Vec::with_capacity(cap.min(64 * 1024));
    let mut handle = (&mut decoder).take(cap as u64);
    handle
        .read_to_end(&mut out)
        .map_err(|e| FmsError::Parse(format!("cannot decompress {}: {e}", path.display())))?;
    Ok(out)
}

/// Open a transcript file as a buffered byte stream, transparently streaming
/// through `ruzstd` when `compressed` is true.
pub fn open_line_reader(path: &Path, compressed: bool) -> FmsResult<Box<dyn BufRead + Send>> {
    let file = File::open(path)?;
    if !compressed {
        return Ok(Box::new(BufReader::new(file)));
    }
    let decoder = ruzstd::StreamingDecoder::new(BufReader::new(file))
        .map_err(|e| FmsError::Parse(format!("cannot decompress {}: {e}", path.display())))?;
    Ok(Box::new(BufReader::new(decoder)))
}

struct CacheSlot {
    key: ScanCacheKey,
    value: Arc<dyn Any + Send + Sync>,
    bytes: usize,
}

struct ScanCacheState {
    entries: VecDeque<CacheSlot>,
    total_bytes: usize,
}

fn cache_lock() -> &'static Mutex<ScanCacheState> {
    static CACHE: OnceLock<Mutex<ScanCacheState>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(ScanCacheState {
            entries: VecDeque::new(),
            total_bytes: 0,
        })
    })
}

pub fn cached_scan<T, F>(
    key: Option<ScanCacheKey>,
    estimate_bytes: usize,
    produce: F,
) -> FmsResult<Arc<T>>
where
    T: Send + Sync + 'static,
    F: FnOnce() -> FmsResult<T>,
{
    let Some(key) = key else {
        return Ok(Arc::new(produce()?));
    };

    {
        let mut state = cache_lock().lock().unwrap();
        if let Some(pos) = state.entries.iter().position(|slot| slot.key == key) {
            if let Some(slot) = state.entries.remove(pos) {
                let value = slot.value.clone();
                state.entries.push_back(slot);
                if let Ok(typed) = Arc::downcast::<T>(value) {
                    return Ok(typed);
                }
            }
        }
    }

    let created = Arc::new(produce()?);
    let mut state = cache_lock().lock().unwrap();
    if let Some(pos) = state.entries.iter().position(|slot| slot.key == key) {
        if let Some(old) = state.entries.remove(pos) {
            state.total_bytes = state.total_bytes.saturating_sub(old.bytes);
        }
    }
    state.total_bytes += estimate_bytes;
    state.entries.push_back(CacheSlot {
        key,
        value: created.clone(),
        bytes: estimate_bytes,
    });
    while state.entries.len() > SCAN_CACHE_MAX_ENTRIES
        || (state.total_bytes > SCAN_CACHE_MAX_BYTES && state.entries.len() > 1)
    {
        if let Some(evicted) = state.entries.pop_front() {
            state.total_bytes = state.total_bytes.saturating_sub(evicted.bytes);
        }
    }
    Ok(created)
}

pub fn clear_scan_cache() {
    let mut state = cache_lock().lock().unwrap();
    state.entries.clear();
    state.total_bytes = 0;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn decodes_minimal_valid_zstd_frame_pure_rust() {
        // Valid zstd frame encoding "hello zstd\n" (generated via standard zstd raw block):
        // Magic: 28 b5 2f fd | FHD: 20 (single segment, 1-byte FCS) | FCS: 0b (11 bytes)
        // Block header: last=1, type=0 (raw), size=11 -> (11<<3)|1 = 89 = 0x59, 0x00, 0x00
        let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x20, 0x0b, 0x59, 0x00, 0x00];
        frame.extend_from_slice(b"hello zstd\n");

        let tmp = TempDir::new().unwrap();
        let file_path = tmp.path().join("sample.jsonl.zst");
        let mut f = File::create(&file_path).unwrap();
        f.write_all(&frame).unwrap();

        let head = decompress_head(&file_path, 1024).unwrap();
        assert_eq!(head, b"hello zstd\n");

        let mut reader = open_line_reader(&file_path, true).unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, "hello zstd\n");
    }
}
