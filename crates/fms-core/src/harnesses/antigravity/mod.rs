//! Antigravity desktop and its retired IDE edition.
//!
//! Both editions share one conversation store under `~/.gemini/antigravity`.
//! Migrated IDE transcripts stay under `~/.gemini/antigravity-ide`. The
//! Antigravity CLI keeps a separate store and a separate ref namespace as
//! `antigravity-cli`.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::antigravity_family::{FamilyAdapter, FamilyConfig};
use crate::harnesses::HarnessAdapter;
use crate::live::{LiveScanOptions, LiveSession};
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "antigravity";
pub(crate) const HOME_ENV: &str = "FMS_ANTIGRAVITY_HOME";
pub(crate) const LEGACY_HOME_ENV: &str = "FMS_ANTIGRAVITY_IDE_HOME";

const CONFIG: FamilyConfig = FamilyConfig {
    name: NAME,
    aliases: &["antigravity", "antigravity-desktop", "antigravity-ide"],
    variants: "desktop, ide",
    store_hint: "~/.gemini/antigravity",
    default_home_dir: ".gemini/antigravity",
    home_env: HOME_ENV,
    legacy_home_env: Some(LEGACY_HOME_ENV),
    entrypoint_label: "desktop",
    archive_source: true,
};

pub struct AntigravityAdapter;

fn family() -> FamilyAdapter {
    FamilyAdapter::new(CONFIG)
}

impl HarnessAdapter for AntigravityAdapter {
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
