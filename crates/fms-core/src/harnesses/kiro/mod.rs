//! Kiro desktop sessions stored under `~/.kiro/sessions`.

mod loader;
mod parser;
mod store;
#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "kiro";
pub const VARIANTS: &str = "desktop";

pub struct KiroAdapter;

impl HarnessAdapter for KiroAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["kiro", "kiro-desktop"]
    }

    fn variants(&self) -> &'static str {
        VARIANTS
    }

    fn store_hint(&self) -> &'static str {
        "~/.kiro/sessions"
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

    fn find(&self, needle: &str) -> FmsResult<Vec<SessionSummary>> {
        let mut wanted = needle.trim().to_lowercase();
        if let Some(rest) = wanted.strip_prefix("sess_") {
            wanted = rest.to_string();
        }
        let mut matches = Vec::new();
        for path in self.iter_session_paths()? {
            let Some(raw_id) = path.parent().and_then(|p| p.file_name()) else {
                continue;
            };
            let raw_id_str = raw_id.to_string_lossy().to_lowercase();
            let disp = store::display_id(&raw_id_str);
            if !raw_id_str.starts_with(&wanted) && !disp.starts_with(&wanted) {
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
}
