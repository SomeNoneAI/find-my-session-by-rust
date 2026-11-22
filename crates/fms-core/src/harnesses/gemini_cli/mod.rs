//! Gemini CLI sessions. One replayable JSONL chat lives under
//! `~/.gemini/tmp/<project>/chats/session-<timestamp>-<uuid>.jsonl`.

mod loader;
mod parser;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};
use crate::util::{file_contains_all, normalize_text};

pub const NAME: &str = "gemini-cli";
pub const VARIANTS: &str = "cli";

pub struct GeminiCLIAdapter;

impl HarnessAdapter for GeminiCLIAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["gemini-cli", "gemini"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.gemini"
    }

    fn home(&self) -> PathBuf {
        store::home_path()
    }

    fn session_roots(&self) -> Vec<PathBuf> {
        vec![store::tmp_root()]
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        store::list_session_paths(&self.home())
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
        store::display_id(path)
    }

    fn find(&self, needle: &str) -> FmsResult<Vec<SessionSummary>> {
        let wanted = normalize_text(needle.trim());
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let display = normalize_text(&store::display_id(&path));
            if !display.starts_with(&wanted) {
                let header_id = normalize_text(&store::header_session_id(&path));
                if !header_id.starts_with(&wanted) {
                    continue;
                }
            }
            if let Ok(summary) = self.summarize(&path) {
                matches.push(summary);
            }
        }
        Ok(matches)
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        // Deep search counts the raw chat, including tool payloads and the
        // `$set` snapshots that head/tail prompt metadata never keeps.
        Ok(file_contains_all(&summary.path, tokens, 4 * 1024 * 1024))
    }
}
