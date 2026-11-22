use chrono::{
    DateTime, Duration, Local, LocalResult, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc,
};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

use crate::error::{FmsError, FmsResult};

fn datetime_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}[T ]").unwrap())
}

fn date_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}$").unwrap())
}

fn duration_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d+)([mhdw])$").unwrap())
}

fn ws_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

fn multi_nl_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\n{3,}").unwrap())
}

pub fn parse_timestamp_str(raw: &str) -> Option<DateTime<Utc>> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let normalized = if let Some(stripped) = text.strip_suffix('Z') {
        format!("{stripped}+00:00")
    } else if let Some(stripped) = text.strip_suffix('z') {
        format!("{stripped}+00:00")
    } else {
        text.to_string()
    };

    if let Ok(dt) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(dt.with_timezone(&Utc));
    }
    // Support space-separated ISO strings with offset (e.g. "2026-10-20 09:00:05+08:00")
    if let Ok(dt) = DateTime::parse_from_str(&normalized, "%Y-%m-%d %H:%M:%S%.f%:z") {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(dt) = DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%:z") {
        return Some(dt.with_timezone(&Utc));
    }
    // Naive ISO datetime -> interpret as UTC (matches Python util.parse_timestamp)
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(text, fmt) {
            return Some(naive.and_utc());
        }
    }
    if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return date.and_hms_opt(0, 0, 0).map(|n| n.and_utc());
    }
    None
}

pub fn parse_timestamp_num(number: f64) -> Option<DateTime<Utc>> {
    if !number.is_finite() {
        return None;
    }
    let secs_f = if number > 100_000_000_000.0 {
        number / 1000.0
    } else {
        number
    };
    let secs = secs_f.trunc() as i64;
    let nanos = ((secs_f.fract()) * 1_000_000_000.0).round() as i64;
    let (adj_secs, adj_nanos) = if nanos < 0 {
        (secs - 1, (1_000_000_000 + nanos) as u32)
    } else if nanos >= 1_000_000_000 {
        (secs + 1, (nanos - 1_000_000_000) as u32)
    } else {
        (secs, nanos as u32)
    };
    DateTime::<Utc>::from_timestamp(adj_secs, adj_nanos)
}

pub fn parse_timestamp(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::Null | Value::Bool(_) | Value::Array(_) | Value::Object(_) => None,
        Value::Number(num) => num.as_f64().and_then(parse_timestamp_num),
        Value::String(s) => parse_timestamp_str(s),
    }
}

pub fn parse_since(value: &str, now: Option<DateTime<Utc>>) -> FmsResult<DateTime<Utc>> {
    let text = value.trim();
    let lower = text.to_ascii_lowercase();
    if let Some(caps) = duration_re().captures(&lower) {
        let amount: i64 = caps[1]
            .parse()
            .map_err(|_| FmsError::User(format!("invalid time value: {value}")))?;
        let unit_secs: i64 = match &caps[2] {
            "m" => 60,
            "h" => 60 * 60,
            "d" => 24 * 60 * 60,
            "w" => 7 * 24 * 60 * 60,
            _ => unreachable!(),
        };
        let current = now.unwrap_or_else(Utc::now);
        let delta = amount
            .checked_mul(unit_secs)
            .ok_or_else(|| FmsError::User(format!("invalid time value: {value}")))?;
        return Ok(current - Duration::seconds(delta));
    }

    if date_re().is_match(text) {
        if let Ok(date) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
            if let Some(naive_midnight) = date.and_hms_opt(0, 0, 0) {
                let local_dt = match Local.from_local_datetime(&naive_midnight) {
                    LocalResult::Single(dt) => dt,
                    LocalResult::Ambiguous(dt, _) => dt,
                    LocalResult::None => {
                        return Ok(naive_midnight.and_utc());
                    }
                };
                return Ok(local_dt.with_timezone(&Utc));
            }
        }
    }

    if datetime_prefix_re().is_match(text) {
        if let Some(parsed) = parse_timestamp_str(text) {
            return Ok(parsed);
        }
    }

    Err(FmsError::User(format!("invalid time value: {value}")))
}

pub fn to_iso(value: Option<DateTime<Utc>>) -> Option<String> {
    value.map(|dt| dt.to_rfc3339_opts(SecondsFormat::Secs, true))
}

pub fn format_local(value: Option<DateTime<Utc>>) -> String {
    match value {
        None => "-".to_string(),
        Some(dt) => dt
            .with_timezone(&Local)
            .format("%Y-%m-%d %H:%M")
            .to_string(),
    }
}

pub fn normalize_text(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    // Casefold approximation: lowercase + sharp-s expansion matching Python str.casefold()
    nfkc.to_lowercase().replace('ß', "ss")
}

fn truncate_chars(text: &str, limit: usize) -> String {
    if limit == 0 || text.chars().count() <= limit {
        return text.to_string();
    }
    let prefix: String = text.chars().take(limit.saturating_sub(1)).collect();
    format!("{}…", prefix.trim_end())
}

pub fn one_line(value: &str, limit: usize) -> String {
    let collapsed = ws_re().replace_all(value, " ");
    let trimmed = collapsed.trim();
    truncate_chars(trimmed, limit)
}

pub fn block_text(value: &str, limit: usize) -> String {
    let trimmed = value.trim();
    let collapsed = multi_nl_re().replace_all(trimmed, "\n\n");
    truncate_chars(&collapsed, limit)
}

pub fn home_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("HOME") {
        if !raw.is_empty() {
            return Some(PathBuf::from(raw));
        }
    }
    #[cfg(windows)]
    if let Ok(raw) = std::env::var("USERPROFILE") {
        if !raw.is_empty() {
            return Some(PathBuf::from(raw));
        }
    }
    dirs::home_dir()
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    if raw == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from(raw));
    }
    if let Some(rest) = raw.strip_prefix("~/").or_else(|| raw.strip_prefix("~\\")) {
        if let Some(home) = home_dir() {
            return home.join(rest);
        }
    }
    PathBuf::from(raw)
}

pub fn abbreviate_path(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let Some(home) = home_dir() else {
        return value.to_string();
    };
    let resolved_home = std::fs::canonicalize(&home).unwrap_or(home);
    let home_str = resolved_home.to_string_lossy();
    if value == home_str.as_ref() {
        return "~".to_string();
    }
    let sep = std::path::MAIN_SEPARATOR;
    let prefix = format!("{home_str}{sep}");
    if value.starts_with(&prefix) {
        return format!("~{}", &value[home_str.len()..]);
    }
    value.to_string()
}

/// Lexically normalize an absolute path without touching the filesystem
/// (matches Python's `os.path.normpath(os.path.abspath(os.path.expanduser(p)))`).
pub fn lexical_abs_norm(raw: &str) -> PathBuf {
    let expanded = expand_tilde(raw);
    let abs = if expanded.is_absolute() {
        expanded
    } else if let Ok(cwd) = std::env::current_dir() {
        cwd.join(expanded)
    } else {
        expanded
    };

    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in abs.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => stack.push(comp),
            },
            _ => stack.push(comp),
        }
    }
    let mut out = PathBuf::new();
    for comp in stack {
        out.push(comp.as_os_str());
    }
    out
}

pub fn path_key(value: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let norm = lexical_abs_norm(value).to_string_lossy().into_owned();
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        norm.to_lowercase()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        norm
    }
}

pub fn cwd_matches(session_cwd: &str, target: &str) -> bool {
    let session = path_key(session_cwd);
    let wanted = path_key(target);
    if session.is_empty() || wanted.is_empty() {
        return false;
    }
    if session == wanted {
        return true;
    }
    let sep = std::path::MAIN_SEPARATOR;
    let wanted_prefix = if wanted.ends_with(sep) {
        wanted.clone()
    } else {
        format!("{wanted}{sep}")
    };
    let session_prefix = if session.ends_with(sep) {
        session.clone()
    } else {
        format!("{session}{sep}")
    };
    session.starts_with(&wanted_prefix) || wanted.starts_with(&session_prefix)
}

pub fn load_json_object(raw: &[u8]) -> Option<Map<String, Value>> {
    let text = String::from_utf8_lossy(raw);
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

pub fn iter_head_records(
    path: &Path,
    max_bytes: usize,
    max_records: usize,
) -> Vec<Map<String, Value>> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut reader = BufReader::new(file);
    let mut buf = Vec::new();
    let mut total = 0usize;
    let mut count = 0usize;
    let mut records = Vec::new();

    loop {
        buf.clear();
        let Ok(n) = reader.read_until(b'\n', &mut buf) else {
            break;
        };
        if n == 0 {
            break;
        }
        total += n;
        count += 1;
        if let Some(obj) = load_json_object(&buf) {
            records.push(obj);
        }
        if total >= max_bytes || count >= max_records {
            break;
        }
    }
    records
}

pub fn iter_tail_records(path: &Path, max_bytes: u64) -> Vec<Map<String, Value>> {
    let Ok(meta) = std::fs::metadata(path) else {
        return Vec::new();
    };
    let size = meta.len();
    if size == 0 {
        return Vec::new();
    }
    let start = size.saturating_sub(max_bytes);
    let Ok(mut file) = File::open(path) else {
        return Vec::new();
    };
    if file.seek(SeekFrom::Start(start)).is_err() {
        return Vec::new();
    }
    let mut data = Vec::new();
    if file.read_to_end(&mut data).is_err() {
        return Vec::new();
    }
    let mut lines: Vec<&[u8]> = data.split(|&b| b == b'\n').collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0);
    }
    if let Some(last) = lines.last() {
        if last.is_empty() || load_json_object(last).is_none() {
            lines.pop();
        }
    }
    lines.into_iter().filter_map(load_json_object).collect()
}

pub fn iter_file_records(path: &Path) -> Box<dyn Iterator<Item = Map<String, Value>>> {
    let Ok(file) = File::open(path) else {
        return Box::new(std::iter::empty());
    };
    Box::new(JsonlRecordIter {
        reader: BufReader::new(file),
        buf: Vec::new(),
    })
}

struct JsonlRecordIter<R: BufRead> {
    reader: R,
    buf: Vec<u8>,
}

impl<R: BufRead> Iterator for JsonlRecordIter<R> {
    type Item = Map<String, Value>;

    fn next(&mut self) -> Option<Self::Item> {
        loop {
            self.buf.clear();
            match self.reader.read_until(b'\n', &mut self.buf) {
                Ok(0) | Err(_) => return None,
                Ok(_) => {
                    if let Some(obj) = load_json_object(&self.buf) {
                        return Some(obj);
                    }
                }
            }
        }
    }
}

pub fn file_contains_all(path: &Path, tokens: &[String], chunk_size: usize) -> bool {
    let mut remaining: HashSet<String> = tokens
        .iter()
        .map(|t| normalize_text(t))
        .filter(|t| !t.is_empty())
        .collect();
    if remaining.is_empty() {
        return true;
    }
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let mut overlap: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; chunk_size.max(1024)];

    while !remaining.is_empty() {
        let Ok(n) = file.read(&mut chunk) else {
            return false;
        };
        if n == 0 {
            break;
        }
        let mut combined = Vec::with_capacity(overlap.len() + n);
        combined.extend_from_slice(&overlap);
        combined.extend_from_slice(&chunk[..n]);

        let text = normalize_text(&String::from_utf8_lossy(&combined));
        remaining.retain(|tok| !text.contains(tok.as_str()));

        let keep = combined.len().min(512);
        overlap.clear();
        overlap.extend_from_slice(&combined[combined.len() - keep..]);
    }
    remaining.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_handles_multibyte_chinese_safely() {
        assert_eq!(one_line("你好世界测试字符串", 5), "你好世界…");
        assert_eq!(one_line("  hello\n\tworld  ", 0), "hello world");
        assert_eq!(block_text("a\n\n\n\nb", 0), "a\n\nb");
    }

    #[test]
    fn parse_timestamp_handles_seconds_millis_and_iso() {
        let ms = parse_timestamp(&Value::from(1_760_000_000_000i64)).unwrap();
        let sec = parse_timestamp(&Value::from(1_760_000_000i64)).unwrap();
        assert_eq!(ms, sec);
        assert!(parse_timestamp(&Value::Bool(true)).is_none());
        let iso = parse_timestamp_str("2026-10-20T09:00:05.123Z").unwrap();
        assert_eq!(to_iso(Some(iso)).as_deref(), Some("2026-10-20T09:00:05Z"));
    }

    #[test]
    fn cwd_matches_bidirectional_with_boundary() {
        assert!(cwd_matches(
            "/Users/example/proj/sub",
            "/Users/example/proj"
        ));
        assert!(cwd_matches(
            "/Users/example/proj",
            "/Users/example/proj/sub"
        ));
        assert!(!cwd_matches("/Users/example/proj2", "/Users/example/proj"));
    }

    #[test]
    fn parse_since_relative_and_invalid() {
        let now = parse_timestamp_str("2026-10-20T10:00:00Z").unwrap();
        let since = parse_since("24h", Some(now)).unwrap();
        assert_eq!(to_iso(Some(since)).as_deref(), Some("2026-10-19T10:00:00Z"));
        assert!(parse_since("nonsense", Some(now)).is_err());
    }
}
