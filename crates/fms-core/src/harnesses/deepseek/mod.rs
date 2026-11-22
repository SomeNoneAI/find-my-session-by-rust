//! DeepSeek Harness desktop sessions under `~/.dsh`.
//!
//! One compressed JSONL event log is the session. Several schema versions can
//! sit in the same directory; the highest `vN` is the full snapshot.

mod loader;
mod parser;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "deepseek";
pub const VARIANTS: &str = "desktop";

pub struct DeepSeekAdapter;

impl HarnessAdapter for DeepSeekAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["deepseek", "deepseek-harness", "dsh"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.dsh"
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

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        Ok(loader::contains_tokens(summary, tokens))
    }
}
