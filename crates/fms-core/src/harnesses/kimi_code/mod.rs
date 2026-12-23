//! Kimi Code desktop and CLI share one local store and one session namespace.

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

pub const NAME: &str = "kimi-code";
pub const VARIANTS: &str = "desktop, cli";

pub struct KimiCodeAdapter;

impl HarnessAdapter for KimiCodeAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["kimi-code", "kimi", "kimi-code-cli", "kimi-code-desktop"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.kimi-code"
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

    /// `show kimi-code:session_<id>` is accepted. The stored id has no prefix.
    fn find(&self, needle: &str) -> FmsResult<Vec<SessionSummary>> {
        let mut wanted = needle.trim().to_lowercase();
        if let Some(rest) = wanted.strip_prefix("session_") {
            wanted = rest.to_string();
        }
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let session_id = self.session_id_for(&path).to_lowercase();
            if !session_id.starts_with(&wanted) {
                continue;
            }
            if let Ok(summary) = self.summarize(&path) {
                matches.push(summary);
            }
        }
        Ok(matches)
    }

    fn resume_argv(&self, summary: &SessionSummary) -> Option<Vec<String>> {
        Some(vec![
            "kimi".to_string(),
            "--session".to_string(),
            summary.session_id.clone(),
        ])
    }

    fn live_scan(&self, opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
        live::live_scan(self, opts)
    }
}
