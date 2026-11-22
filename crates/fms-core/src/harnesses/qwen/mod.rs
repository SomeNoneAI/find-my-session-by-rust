//! Qwen Code CLI sessions. Two on-disk layouts share one adapter:
//! 0.x chats under `projects/<encoded-cwd>/chats/*.jsonl`, and 1.0-preview
//! flat logs at `projects/<encoded-cwd>/<session-uuid>.jsonl`.

mod loader;
mod parser;
mod store;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UsageSummary, UserPrompt};

pub const NAME: &str = "qwen";
pub const VARIANTS: &str = "cli";

pub struct QwenAdapter;

impl HarnessAdapter for QwenAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["qwen"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.qwen"
    }

    fn home(&self) -> PathBuf {
        store::home_path()
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        store::list_session_paths(&self.home())
    }

    fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
        loader::summarize_session(path)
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
            "qwen".to_string(),
            "--resume".to_string(),
            summary.session_id.clone(),
        ])
    }
}
