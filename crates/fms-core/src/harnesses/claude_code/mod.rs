//! Claude Code CLI and IDE transcripts share one local store.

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

pub const NAME: &str = "claude-code";
pub const VARIANTS: &str = "cli, ide";

pub struct ClaudeCodeAdapter;

impl HarnessAdapter for ClaudeCodeAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["claude", "claude-code"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.claude"
    }

    fn home(&self) -> PathBuf {
        store::home_path()
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        store::list_session_paths(&self.home())
    }

    fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
        loader::summarize_transcript(path)
    }

    fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
        loader::load_session(&self.home(), summary)
    }

    fn iter_prompts(
        &self,
        summary: &SessionSummary,
    ) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
        loader::iter_prompts(summary)
    }

    fn usage_summary(&self, summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
        loader::usage_summary(summary)
    }

    fn resume_argv(&self, summary: &SessionSummary) -> Option<Vec<String>> {
        Some(vec![
            "claude".to_string(),
            "--resume".to_string(),
            summary.session_id.clone(),
        ])
    }

    fn live_scan(&self, opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
        live::live_scan(self, opts)
    }
}
