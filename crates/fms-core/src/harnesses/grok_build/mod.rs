//! Grok Build TUI, headless, and ACP sessions share `~/.grok/sessions`.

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
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "grok-build";
pub const VARIANTS: &str = "tui, headless, acp";

pub struct GrokBuildAdapter;

impl HarnessAdapter for GrokBuildAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["grok-build", "grok", "grok-cli"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.grok"
    }

    fn home(&self) -> PathBuf {
        store::home_path()
    }

    fn session_roots(&self) -> Vec<PathBuf> {
        vec![store::sessions_root()]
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

    fn owns(&self, path: &Path) -> bool {
        store::session_dir(path).is_some()
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        Ok(loader::contains_tokens(summary, tokens))
    }

    fn live_scan(&self, opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
        live::live_scan(self, opts)
    }
}
