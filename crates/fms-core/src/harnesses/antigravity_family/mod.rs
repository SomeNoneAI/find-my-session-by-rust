//! Shared conversation adapter for Antigravity desktop and the Antigravity CLI.
//!
//! Every edition keeps one SQLite database per conversation, metadata in
//! `conversation_summaries.db`, and the readable transcript under
//! `brain/<id>/.system_generated/logs`. Desktop and the retired IDE share one
//! store; the CLI is a separate harness with the same parser and no archive
//! index. An edition adapter only supplies names, homes, and whether archive
//! rows should be read.

mod db;
mod live;
mod loader;
mod parser;
mod store;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::live::{LiveScanOptions, LiveSession};
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

/// Edition-specific names and store switches. All fields are static so an
/// edition adapter can build this without allocating.
#[derive(Debug, Clone, Copy)]
pub struct FamilyConfig {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub variants: &'static str,
    pub store_hint: &'static str,
    pub default_home_dir: &'static str,
    pub home_env: &'static str,
    pub legacy_home_env: Option<&'static str>,
    pub entrypoint_label: &'static str,
    /// Desktop summaries carry `conversations_fts`. The CLI database does not,
    /// so the CLI adapter leaves this false and every session stays active.
    pub archive_source: bool,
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

    pub fn session_roots(&self) -> Vec<PathBuf> {
        vec![store::conversations_root(self.config)]
    }

    pub fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
        loader::iter_session_paths(self.config)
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
        loader::iter_prompts(self.config, summary)
    }

    pub fn contains(&self, summary: &SessionSummary, tokens: &[String]) -> bool {
        loader::contains(self.config, summary, tokens)
    }

    pub fn live_scan(&self, opts: &LiveScanOptions) -> FmsResult<Vec<LiveSession>> {
        live::live_scan(self.config, opts)
    }
}

/// Serializes tests that change Antigravity home variables.
/// Desktop and CLI edition tests share this lock so parallel scans cannot
/// observe each other's overrides.
#[cfg(test)]
pub(crate) fn edition_env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|err| err.into_inner())
}

#[cfg(test)]
pub(crate) use store::legacy_home_path;
