//! ZCode home resolution and the virtual `db.sqlite#<raw id>` source path.
//!
//! `FMS_ZCODE_HOME` replaces `~/.zcode`. `FMS_ZCODE_APP_DB` replaces the desktop
//! task index. Sessions are rows, so the digest source is
//! `<cli/db/db.sqlite>#<raw session id>`.

use std::path::{Path, PathBuf};

use crate::error::{FmsError, FmsResult};
use crate::util::{expand_tilde, home_dir};

pub(super) const HOME_ENV: &str = "FMS_ZCODE_HOME";
pub(super) const APP_DB_ENV: &str = "FMS_ZCODE_APP_DB";

pub(super) fn home_path() -> PathBuf {
    env_path(HOME_ENV).unwrap_or_else(|| {
        home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".zcode")
    })
}

pub(super) fn db_path() -> PathBuf {
    home_path().join("cli").join("db").join("db.sqlite")
}

/// Desktop task index. An override that is missing is not replaced by the default.
pub(super) fn app_db_path() -> Option<PathBuf> {
    if let Ok(value) = std::env::var(APP_DB_ENV) {
        if !value.is_empty() {
            let path = expand_tilde(&value);
            return path.is_file().then_some(path);
        }
    }
    let candidate = home_path().join("v2").join("tasks-index.sqlite");
    candidate.is_file().then_some(candidate)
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
            "not a zcode session source: {}",
            path.display()
        ))),
    }
}

pub(super) fn display_id(raw_id: &str) -> String {
    for prefix in ["session_", "sess_"] {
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

fn env_path(key: &str) -> Option<PathBuf> {
    let value = std::env::var(key).ok()?;
    if value.is_empty() {
        return None;
    }
    Some(expand_tilde(&value))
}
