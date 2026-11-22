//! OpenCode home resolution and the virtual `opencode.db#<raw id>` source path.
//!
//! `FMS_OPENCODE_HOME` replaces the store. Otherwise the database lives at
//! `$XDG_DATA_HOME/opencode/opencode.db`, or `~/.local/share/opencode/opencode.db`.

use std::path::{Path, PathBuf};

use crate::error::{FmsError, FmsResult};
use crate::util::{expand_tilde, home_dir};

pub(super) const HOME_ENV: &str = "FMS_OPENCODE_HOME";

pub(super) fn home_path() -> PathBuf {
    if let Ok(value) = std::env::var(HOME_ENV) {
        if !value.is_empty() {
            return expand_tilde(&value);
        }
    }
    let base = match std::env::var("XDG_DATA_HOME") {
        Ok(value) if !value.is_empty() => expand_tilde(&value),
        _ => home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("share"),
    };
    base.join("opencode")
}

pub(super) fn db_path() -> PathBuf {
    home_path().join("opencode.db")
}

pub(super) fn virtual_path(raw_id: &str) -> PathBuf {
    let db = db_path();
    PathBuf::from(format!("{}#{raw_id}", db.to_string_lossy()))
}

pub(super) fn raw_id(path: &Path) -> FmsResult<String> {
    let name = path
        .file_name()
        .map(|value| value.to_string_lossy().into_owned())
        .unwrap_or_default();
    match name.split_once('#') {
        Some((_, id)) if !id.is_empty() => Ok(id.to_string()),
        _ => Err(FmsError::User(format!(
            "not an opencode session source: {}",
            path.display()
        ))),
    }
}

pub(super) fn display_id(raw_id: &str) -> String {
    for prefix in ["session_", "ses_"] {
        if let Some(rest) = raw_id.strip_prefix(prefix) {
            return rest.to_string();
        }
    }
    raw_id.to_string()
}

/// Database file for a virtual source, falling back to the configured home.
pub(super) fn db_for_path(path: &Path) -> PathBuf {
    let name_has_hash = path
        .file_name()
        .map(|name| name.to_string_lossy().contains('#'))
        .unwrap_or(false);
    if name_has_hash {
        let text = path.to_string_lossy();
        if let Some((base, _)) = text.split_once('#') {
            let base = expand_tilde(base);
            if base.is_file() {
                return base;
            }
        }
    }
    db_path()
}

pub(super) fn owns(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let base_text = text
        .split_once('#')
        .map(|(base, _)| base)
        .unwrap_or(text.as_ref());
    let base = expand_tilde(base_text);
    match (
        std::fs::canonicalize(&base),
        std::fs::canonicalize(db_path()),
    ) {
        (Ok(resolved), Ok(db)) => resolved == db,
        _ => false,
    }
}
