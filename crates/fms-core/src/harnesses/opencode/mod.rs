//! OpenCode keeps every session as rows in one SQLite database.
//!
//! Source paths are virtual (`opencode.db#<raw id>`). Child rows (`parent_id`
//! set) are subagent runs and are never listed.

mod db;
mod live;
mod loader;
mod parser;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::live::{LiveScanOptions, LiveSession};
use crate::models::{SessionDetail, SessionSummary, UsageSummary, UserPrompt};

pub const NAME: &str = "opencode";
const ALIASES: &[&str] = &["opencode"];
const VARIANTS: &str = "cli, tui, ide";
const STORE_HINT: &str = "~/.local/share/opencode";

pub struct OpenCodeAdapter;

impl HarnessAdapter for OpenCodeAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        ALIASES
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        STORE_HINT
    }

    fn home(&self) -> PathBuf {
        store::home_path()
    }

    fn session_roots(&self) -> Vec<PathBuf> {
        // Sessions are rows, not files. An empty root list keeps the default
        // directory walk from treating the database as a project tree.
        Vec::new()
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        let db_file = store::db_path();
        if !db_file.is_file() {
            return Ok(Vec::new());
        }
        let Ok(conn) = db::open(&db_file) else {
            return Ok(Vec::new());
        };
        let Ok(ids) = db::list_raw_ids(&conn) else {
            return Ok(Vec::new());
        };
        Ok(ids.into_iter().map(|id| store::virtual_path(&id)).collect())
    }

    fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
        loader::summarize(path)
    }

    fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
        loader::load(summary)
    }

    fn iter_prompts(
        &self,
        summary: &SessionSummary,
    ) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
        loader::iter_prompts(summary)
    }

    fn session_id_for(&self, path: &Path) -> String {
        store::raw_id(path)
            .map(|raw| store::display_id(&raw))
            .unwrap_or_default()
    }

    fn find(&self, needle: &str) -> FmsResult<Vec<SessionSummary>> {
        let mut wanted = needle.trim().to_lowercase();
        for prefix in ["session_", "ses_"] {
            if let Some(rest) = wanted.strip_prefix(prefix) {
                wanted = rest.to_string();
                break;
            }
        }
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let session_id = self.session_id_for(&path).to_lowercase();
            if !session_id.starts_with(&wanted) {
                continue;
            }
            if let Ok(summary) = self.summarize(&path) {
                matches.push(summary);
            }
        }
        Ok(matches)
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        let Ok(raw_id) = store::raw_id(&summary.path) else {
            return Ok(false);
        };
        let db_file = store::db_for_path(&summary.path);
        if !db_file.is_file() {
            return Ok(false);
        }
        let Ok(conn) = db::open(&db_file) else {
            return Ok(false);
        };
        match db::session_contains(&conn, &raw_id, tokens) {
            Ok(found) => Ok(found),
            Err(_) => Ok(false),
        }
    }

    fn usage_summary(&self, summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
        loader::usage_summary(summary)
    }

    fn resume_argv(&self, summary: &SessionSummary) -> Option<Vec<String>> {
        let raw_id = store::raw_id(&summary.path).ok()?;
        Some(vec![
            "opencode".to_string(),
            "--session".to_string(),
            raw_id,
        ])
    }

    fn owns(&self, path: &Path) -> bool {
        store::owns(path)
    }

    fn live_scan(&self, opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
        live::live_scan(opts)
    }
}
