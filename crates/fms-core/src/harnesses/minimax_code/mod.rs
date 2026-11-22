//! MiniMax Code CLI sessions: one runtime database plus dated transcripts.
//!
//! `runtime-state.sqlite` lists sessions and stores the message history.
//! `messages.jsonl` is the session anchor and the only source of the
//! compaction summary. Display ids strip the `mvs_` prefix.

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

pub const NAME: &str = "minimax-code";
const ALIASES: &[&str] = &["minimax-code", "minimax", "mcode"];
const VARIANTS: &str = "cli";
const STORE_HINT: &str = "~/.minimax/v2";

pub struct MiniMaxCodeAdapter;

impl HarnessAdapter for MiniMaxCodeAdapter {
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
        store::session_roots()
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        loader::iter_session_paths()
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
        if let Some(rest) = wanted.strip_prefix("mvs_") {
            wanted = rest.to_string();
        }
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let session_id = self.session_id_for(&path).to_lowercase();
            if session_id.is_empty() || !session_id.starts_with(&wanted) {
                continue;
            }
            if let Ok(summary) = self.summarize(&path) {
                matches.push(summary);
            }
        }
        Ok(matches)
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        loader::contains(&summary.path, tokens)
    }

    fn owns(&self, path: &Path) -> bool {
        store::owns(path)
    }
}
