//! WorkBuddy AI, the international WorkBuddy desktop agent.
//!
//! Sessions are JSONL transcripts under `projects/<slug>/<session id>.jsonl`
//! plus one application database. The domestic edition keeps a separate store
//! and a separate ref namespace as `workbuddy-cn`.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::workbuddy_family::{FamilyAdapter, FamilyConfig};
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "workbuddy";
pub(crate) const HOME_ENV: &str = "FMS_WORKBUDDY_HOME";
pub(crate) const APP_DB_ENV: &str = "FMS_WORKBUDDY_APP_DB";

const CONFIG: FamilyConfig = FamilyConfig {
    name: NAME,
    aliases: &["workbuddy", "workbuddy-ai", "wb"],
    variants: "desktop",
    store_hint: "~/.workbuddy-ai",
    default_home_dir: ".workbuddy-ai",
    home_env: HOME_ENV,
    app_db_env: APP_DB_ENV,
};

pub struct WorkBuddyAdapter;

fn family() -> FamilyAdapter {
    FamilyAdapter::new(CONFIG)
}

impl HarnessAdapter for WorkBuddyAdapter {
    fn name(&self) -> &'static str {
        NAME
    }

    fn aliases(&self) -> &'static [&'static str] {
        CONFIG.aliases
    }

    fn variants(&self) -> &'static str {
        CONFIG.variants
    }

    fn store_hint(&self) -> &'static str {
        CONFIG.store_hint
    }

    fn home(&self) -> PathBuf {
        family().home()
    }

    fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        family().iter_session_paths()
    }

    fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
        family().summarize(path)
    }

    fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
        family().load(summary)
    }

    fn iter_prompts(
        &self,
        summary: &SessionSummary,
    ) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
        family().iter_prompts(summary)
    }

    fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> FmsResult<bool> {
        Ok(family().contains(summary, tokens))
    }
}
