//! Home resolution and brain-transcript discovery.
//!
//! The desktop home and the retired IDE home are separate. When a test or a
//! caller sets the desktop home and leaves the IDE override unset, the legacy
//! root stays empty so listing cannot wander into the real
//! `~/.gemini/antigravity-ide`.

use std::path::PathBuf;

use super::FamilyConfig;
use crate::util::{expand_tilde, home_dir};

const SUMMARY_DB: &str = "conversation_summaries.db";
const CONVERSATIONS_DIR: &str = "conversations";
const BRAIN_DIR: &str = "brain";
const LEGACY_DIR: &str = ".gemini/antigravity-ide";

/// Full transcript first. The short `transcript.jsonl` is only a fallback,
/// so a truncated copy can never add prompts or deep-search hits.
const TRANSCRIPT_NAMES: &[&str] = &[
    ".system_generated/logs/transcript_full.jsonl",
    ".system_generated/logs/transcript.jsonl",
];

pub(super) fn home_path(config: FamilyConfig) -> PathBuf {
    if let Some(value) = env_nonempty(config.home_env) {
        return expand_tilde(&value);
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(config.default_home_dir)
}

/// Legacy IDE brain root.
///
/// Returns `None` when this edition has no legacy companion, or when the
/// desktop home is overridden and the legacy override is not. The second case
/// is what keeps a fixture from reading the real IDE store.
pub(crate) fn legacy_home_path(config: FamilyConfig) -> Option<PathBuf> {
    let key = config.legacy_home_env?;
    if let Some(value) = env_nonempty(key) {
        return Some(expand_tilde(&value));
    }
    if env_nonempty(config.home_env).is_some() {
        return None;
    }
    Some(
        home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(LEGACY_DIR),
    )
}

pub(super) fn summary_db(config: FamilyConfig) -> PathBuf {
    home_path(config).join(SUMMARY_DB)
}

pub(super) fn conversations_root(config: FamilyConfig) -> PathBuf {
    home_path(config).join(CONVERSATIONS_DIR)
}

pub(super) fn brain_roots(config: FamilyConfig) -> Vec<(PathBuf, &'static str)> {
    let mut roots = vec![(home_path(config).join(BRAIN_DIR), config.entrypoint_label)];
    if let Some(legacy) = legacy_home_path(config) {
        roots.push((legacy.join(BRAIN_DIR), "ide"));
    }
    roots
}

pub(super) fn transcript_file(
    config: FamilyConfig,
    raw_id: &str,
) -> Option<(PathBuf, &'static str)> {
    if raw_id.is_empty() {
        return None;
    }
    for (root, label) in brain_roots(config) {
        for name in TRANSCRIPT_NAMES {
            let path = root.join(raw_id).join(name);
            if path.is_file() {
                return Some((path, label));
            }
        }
    }
    None
}

fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().filter(|value| !value.is_empty())
}
