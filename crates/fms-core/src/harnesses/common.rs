//! Format-neutral helpers shared by harness adapters.

use regex::Regex;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use crate::util::{expand_tilde, one_line};

pub const FILE_KEYS: &[&str] = &["file_path", "notebook_path", "path", "target_file"];

/// Serializes tests that set `PI_CODING_AGENT_SESSION_DIR`.
/// Pi and Oh My Pi both read that variable.
#[cfg(test)]
pub static CODING_AGENT_SESSION_DIR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn generic_prompts() -> &'static HashSet<&'static str> {
    static SET: OnceLock<HashSet<&'static str>> = OnceLock::new();
    SET.get_or_init(|| {
        [
            "continue",
            "go on",
            "keep going",
            "next",
            "ok",
            "yes",
            "继续",
            "接着",
            "继续吧",
            "好的",
            "好",
            "下一步",
            "?",
            "？",
        ]
        .into_iter()
        .collect()
    })
}

fn ws_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\s+").unwrap())
}

fn non_word_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[\d\W_]+$").unwrap())
}

pub fn is_generic(value: &str) -> bool {
    let compact = ws_re().replace_all(value, " ").trim().to_lowercase();
    if compact.is_empty() || compact.chars().count() <= 1 {
        return true;
    }
    if non_word_re().is_match(&compact) {
        return true;
    }
    generic_prompts().contains(compact.as_str())
}

pub fn choose_title(first_prompt: &str, last_prompt: &str) -> String {
    for candidate in [last_prompt, first_prompt] {
        if !candidate.is_empty() && !is_generic(candidate) {
            return one_line(candidate, 100);
        }
    }
    let fallback = if !last_prompt.is_empty() {
        last_prompt
    } else {
        first_prompt
    };
    one_line(fallback, 100)
}

/// Echo a recorded path in the style the harness stored it without OS normalization.
pub fn file_path(arguments: Option<&Map<String, Value>>, cwd: &str, keys: &[&str]) -> String {
    let Some(args) = arguments else {
        return String::new();
    };
    let mut value = String::new();
    for key in keys {
        if let Some(Value::String(s)) = args.get(*key) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                value = trimmed.to_string();
                break;
            }
        }
    }
    if value.is_empty() {
        return String::new();
    }
    if value.starts_with('~') {
        value = expand_tilde(&value).to_string_lossy().into_owned();
    }
    let bytes = value.as_bytes();
    let absolute =
        value.starts_with('/') || value.starts_with('\\') || (bytes.len() > 1 && bytes[1] == b':');
    if absolute || cwd.is_empty() {
        return value;
    }
    let sep = if value.contains('\\') { '\\' } else { '/' };
    let base = cwd.trim_end_matches(['/', '\\']);
    format!("{base}{sep}{value}")
}

pub fn tool_detail(arguments: Option<&Map<String, Value>>, keys: &[&str]) -> String {
    let Some(args) = arguments else {
        return String::new();
    };
    for key in keys {
        if let Some(Value::String(s)) = args.get(*key) {
            if !s.trim().is_empty() {
                return one_line(s, 160);
            }
        }
    }
    for val in args.values() {
        if let Value::String(s) = val {
            if !s.trim().is_empty() {
                return one_line(s, 160);
            }
        }
    }
    String::new()
}

pub fn tool_detail_for(
    name: &str,
    arguments: Option<&Map<String, Value>>,
    keys_by_tool: &HashMap<&str, &[&str]>,
) -> String {
    let keys = keys_by_tool.get(name).copied().unwrap_or(&[]);
    tool_detail(arguments, keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn title_skips_generic_last_prompt() {
        assert_eq!(
            choose_title("Fix OAuth token refresh", "继续"),
            "Fix OAuth token refresh"
        );
        assert_eq!(choose_title("ok", "继续"), "继续");
    }

    #[test]
    fn file_path_preserves_windows_style_relative_paths() {
        let mut map = Map::new();
        map.insert("path".into(), Value::String(r"src\main.rs".into()));
        assert_eq!(
            file_path(Some(&map), r"C:\repo\", FILE_KEYS),
            r"C:\repo\src\main.rs"
        );
    }
}
