pub mod antigravity;
pub mod antigravity_cli;
pub mod antigravity_family;
pub mod claude_code;
pub mod cline;
pub mod codearts_agent;
pub mod codebuddy_cn;
pub mod codex;
pub mod common;
pub mod cursor;
pub mod deepseek;
pub mod gemini_cli;
pub mod grok_build;
pub mod kimi_code;
pub mod kiro;
pub mod minimax_code;
pub mod omp;
pub mod opencode;
pub mod pi;
pub mod qoder;
pub mod qoder_cn;
pub mod qoder_family;
pub mod qwen;
pub mod workbuddy;
pub mod workbuddy_cn;
pub mod workbuddy_family;
pub mod zcode;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::live::{default_live_scan, LiveScanOptions, LiveSession};
use crate::models::{SessionDetail, SessionSummary, UsageSummary, UserPrompt};
use crate::util::file_contains_all;

/// Format-neutral adapter contract implemented by every coding-agent harness.
pub trait HarnessAdapter: Send + Sync {
    fn name(&self) -> &'static str;
    fn aliases(&self) -> &'static [&'static str];
    fn variants(&self) -> &'static str;
    fn store_hint(&self) -> &'static str;

    fn home(&self) -> PathBuf;

    fn session_roots(&self) -> Vec<PathBuf> {
        vec![self.home().join("projects")]
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>>;

    fn summarize(&self, path: &Path) -> FmsResult<SessionSummary>;

    fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail>;

    fn iter_prompts(
        &self,
        summary: &SessionSummary,
    ) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>>;

    fn session_id_for(&self, path: &Path) -> String {
        path.file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    }

    fn find(&self, needle: &str) -> FmsResult<Vec<SessionSummary>> {
        let wanted = needle.to_lowercase();
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let sid = self.session_id_for(&path).to_lowercase();
            if !sid.starts_with(&wanted) {
                continue;
            }
            if let Ok(summary) = self.summarize(&path) {
                matches.push(summary);
            }
        }
        Ok(matches)
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        Ok(file_contains_all(&summary.path, tokens, 4 * 1024 * 1024))
    }

    fn usage_summary(&self, _summary: &SessionSummary) -> FmsResult<Option<UsageSummary>> {
        Ok(None)
    }

    fn resume_argv(&self, _summary: &SessionSummary) -> Option<Vec<String>> {
        None
    }

    fn owns(&self, path: &Path) -> bool {
        let Ok(resolved) = std::fs::canonicalize(path) else {
            return false;
        };
        for root in self.session_roots() {
            if let Ok(resolved_root) = std::fs::canonicalize(&root) {
                if resolved.starts_with(&resolved_root) {
                    return true;
                }
            }
        }
        false
    }

    fn live_scan(&self, opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
        default_live_scan(self, opts)
    }
}
