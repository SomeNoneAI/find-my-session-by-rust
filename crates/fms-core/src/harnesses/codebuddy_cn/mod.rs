//! CodeBuddy CN desktop sessions.
//!
//! The index is `codebuddy-sessions.vscdb`. Message bodies, todos, and edited-file
//! snapshots live beside it under the coding-copilot extension directory. Source
//! paths are virtual (`codebuddy-sessions.vscdb#<session id>`). There is no
//! verified resume command.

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

pub const NAME: &str = "codebuddy-cn";
const ALIASES: &[&str] = &["codebuddy-cn", "codebuddycn", "cb-cn"];
const VARIANTS: &str = "desktop";
const STORE_HINT: &str = "CodeBuddy CN/codebuddy-sessions.vscdb";
pub(super) const ENTRYPOINT: &str = "desktop";

pub struct CodeBuddyCNAdapter;

impl HarnessAdapter for CodeBuddyCNAdapter {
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
        Ok(loader::session_paths())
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
        store::session_id_for(path)
    }

    fn find(&self, needle: &str) -> FmsResult<Vec<SessionSummary>> {
        let wanted = needle.to_lowercase();
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let Ok(summary) = self.summarize(&path) else {
                continue;
            };
            if summary.session_id.to_lowercase().starts_with(&wanted) {
                matches.push(summary);
            }
        }
        Ok(matches)
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        Ok(loader::contains(summary, tokens))
    }

    fn owns(&self, path: &Path) -> bool {
        store::owns(path)
    }
}
