//! Shared transcript adapter for WorkBuddy AI and domestic WorkBuddy.
//!
//! Both editions keep sessions as `projects/<slug>/<session id>.jsonl`, with a
//! per-session todo directory and one `workbuddy.db` that carries titles and
//! archive state. The stores and ref namespaces stay separate; an edition
//! adapter only supplies the home directory and environment overrides.

mod db;
mod loader;
mod parser;
mod store;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

/// Edition-specific paths and names. All fields are static so an edition
/// adapter can build this without allocating.
#[derive(Debug, Clone, Copy)]
pub struct FamilyConfig {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub variants: &'static str,
    pub store_hint: &'static str,
    pub default_home_dir: &'static str,
    pub home_env: &'static str,
    pub app_db_env: &'static str,
}

/// Shared find/load orchestration. Edition adapters delegate here.
#[derive(Debug, Clone, Copy)]
pub struct FamilyAdapter {
    config: FamilyConfig,
}

impl FamilyAdapter {
    pub fn new(config: FamilyConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> FamilyConfig {
        self.config
    }

    pub fn home(&self) -> PathBuf {
        store::home_path(self.config)
    }

    pub fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        store::list_session_paths(&self.home())
    }

    pub fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
        loader::summarize(self.config, path)
    }

    pub fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
        loader::load_session(self.config, summary)
    }

    pub fn iter_prompts(
        &self,
        summary: &SessionSummary,
    ) -> FmsResult<Box<dyn Iterator<Item = UserPrompt>>> {
        loader::iter_prompts(summary)
    }

    pub fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> bool {
        loader::contains(&summary.path, tokens)
    }
}

/// Serializes tests that change `FMS_WORKBUDDY_*` or `FMS_WORKBUDDY_CN_*`.
/// Edition tests restore those variables before releasing the guard.
#[cfg(test)]
pub(crate) fn edition_env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}
