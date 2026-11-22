//! Cursor desktop and CLI agent transcripts share one local store.
//!
//! JSONL transcripts live under `~/.cursor/projects/<project>/agent-transcripts`.
//! Titles, branches, archive flags, and update times come from the desktop
//! conversation index. The real cwd is recovered from workspace manifests
//! because the project directory name is a lossy encoding.

mod db;
mod loader;
mod parser;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "cursor";
pub const VARIANTS: &str = "desktop, cli";

pub struct CursorAdapter;

impl HarnessAdapter for CursorAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["cursor", "cursor-agent", "cursor-ide"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.cursor/projects"
    }

    fn home(&self) -> PathBuf {
        store::home_path()
    }

    fn session_roots(&self) -> Vec<PathBuf> {
        store::session_roots()
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        Ok(store::list_session_paths())
    }

    fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
        loader::summarize_session(path)
    }

    fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
        loader::load_session(summary)
    }

    fn iter_prompts(
        &self,
        summary: &SessionSummary,
    ) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
        loader::iter_prompts(summary)
    }

    fn session_id_for(&self, path: &Path) -> String {
        store::session_id_for(path)
    }

    fn resume_argv(&self, summary: &SessionSummary) -> Option<Vec<String>> {
        Some(vec![
            "cursor-agent".to_string(),
            "--resume".to_string(),
            summary.session_id.clone(),
        ])
    }
}
