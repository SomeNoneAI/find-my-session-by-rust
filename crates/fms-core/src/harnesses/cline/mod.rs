//! Cline desktop and CLI sessions. Both write `~/.cline/data/sessions`.
//! The VS Code extension store is a different harness and stays planned.

mod loader;
mod parser;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "cline";
pub const VARIANTS: &str = "desktop, cli";

pub struct ClineAdapter;

impl HarnessAdapter for ClineAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["cline"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.cline/data/sessions"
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
        store::session_id_for(path)
    }

    fn find(&self, needle: &str) -> FmsResult<Vec<SessionSummary>> {
        let wanted = needle.to_lowercase();
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let session_id = store::session_id_for(&path);
            let keys = store::id_keys(&session_id);
            if !keys
                .iter()
                .any(|key| key.to_lowercase().starts_with(&wanted))
            {
                continue;
            }
            if let Ok(summary) = self.summarize(&path) {
                matches.push(summary);
            }
        }
        Ok(matches)
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        Ok(loader::contains_tokens(summary, tokens))
    }

    fn resume_argv(&self, summary: &SessionSummary) -> Option<Vec<String>> {
        Some(vec![
            "cline".to_string(),
            "--id".to_string(),
            summary.session_id.clone(),
        ])
    }
}
