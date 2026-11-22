//! Pi coding agent sessions. One JSONL tree per session lives under
//! `~/.pi/agent/sessions/<workspace>/<timestamp>_<session-id>.jsonl`.

mod loader;
mod parser;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UsageSummary, UserPrompt};

pub const NAME: &str = "pi";
pub const VARIANTS: &str = "cli";

pub struct PiAdapter;

impl HarnessAdapter for PiAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["pi", "pi-cli"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.pi/agent/sessions"
    }

    fn home(&self) -> PathBuf {
        store::home_path()
    }

    fn session_roots(&self) -> Vec<PathBuf> {
        vec![store::sessions_root()]
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        store::list_session_paths()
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
        store::session_id_from_path(path)
    }

    fn usage_summary(&self, summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
        loader::usage_summary(summary)
    }

    fn resume_argv(&self, summary: &SessionSummary) -> Option<Vec<String>> {
        Some(vec![
            "pi".to_string(),
            "--session".to_string(),
            summary.session_id.clone(),
        ])
    }
}
