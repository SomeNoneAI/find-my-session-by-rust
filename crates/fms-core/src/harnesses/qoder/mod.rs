//! International Qoder desktop and CLI share one store at `~/.qoder`.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::qoder_family::{FamilyAdapter, FamilyConfig};
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "qoder";
pub(crate) const HOME_ENV: &str = "FMS_QODER_HOME";
pub(crate) const APP_DB_ENV: &str = "FMS_QODER_APP_DB";
pub(crate) const APP_BUNDLE_DIRS: &[&str] = &["com.qoder.app.stable", "Qoder"];

const CONFIG: FamilyConfig = FamilyConfig {
    name: NAME,
    aliases: &["qoder", "qoder-intl", "qoder-global", "qoder-international"],
    variants: "desktop, cli",
    store_hint: "~/.qoder",
    default_home_dir: ".qoder",
    home_env: HOME_ENV,
    app_bundle_dirs: APP_BUNDLE_DIRS,
    app_db_env: APP_DB_ENV,
};

pub struct QoderAdapter;

fn family() -> FamilyAdapter {
    FamilyAdapter::new(CONFIG)
}

impl HarnessAdapter for QoderAdapter {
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
}
