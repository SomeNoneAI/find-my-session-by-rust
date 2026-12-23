//! Antigravity CLI (`agy`).
//!
//! The CLI keeps its own conversation store under `~/.gemini/antigravity-cli`.
//! That store has no archive index and no retired IDE companion, so every
//! listed session stays active and reports the `cli` entrypoint. Record
//! parsing is shared with the desktop adapter.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::antigravity_family::{FamilyAdapter, FamilyConfig};
use crate::harnesses::HarnessAdapter;
use crate::live::{LiveScanOptions, LiveSession};
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "antigravity-cli";
pub(crate) const HOME_ENV: &str = "FMS_ANTIGRAVITY_CLI_HOME";

const CONFIG: FamilyConfig = FamilyConfig {
    name: NAME,
    aliases: &["antigravity-cli", "agy"],
    variants: "cli",
    store_hint: "~/.gemini/antigravity-cli",
    default_home_dir: ".gemini/antigravity-cli",
    home_env: HOME_ENV,
    legacy_home_env: None,
    entrypoint_label: "cli",
    archive_source: false,
};

pub struct AntigravityCLIAdapter;

fn family() -> FamilyAdapter {
    FamilyAdapter::new(CONFIG)
}

impl HarnessAdapter for AntigravityCLIAdapter {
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

    fn session_roots(&self) -> Vec<PathBuf> {
        family().session_roots()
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

    fn live_scan(&self, opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
        family().live_scan(opts)
    }
}
