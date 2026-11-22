//! Qoder CN desktop and `qoderclicn` share one store at `~/.qoder-cn`.

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use crate::error::FmsResult;
use crate::harnesses::qoder_family::{FamilyAdapter, FamilyConfig};
use crate::harnesses::HarnessAdapter;
use crate::models::{SessionDetail, SessionSummary, UserPrompt};

pub const NAME: &str = "qoder-cn";
pub(crate) const HOME_ENV: &str = "FMS_QODER_CN_HOME";
pub(crate) const APP_DB_ENV: &str = "FMS_QODER_CN_APP_DB";

const CONFIG: FamilyConfig = FamilyConfig {
    name: NAME,
    aliases: &["qoder-cn", "qodercn", "qoder_cn", "qcn"],
    variants: "desktop, cli",
    store_hint: "~/.qoder-cn",
    default_home_dir: ".qoder-cn",
    home_env: HOME_ENV,
    app_bundle_dirs: &["com.qodercn.app.stable", "QoderCN"],
    app_db_env: APP_DB_ENV,
};

pub struct QoderCNAdapter;

fn family() -> FamilyAdapter {
    FamilyAdapter::new(CONFIG)
}

impl HarnessAdapter for QoderCNAdapter {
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
