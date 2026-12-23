//! Read-only live session status types, credential guards, and bounded scanning.

use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::FmsResult;
use crate::harnesses::HarnessAdapter;
use crate::registry::{descriptor_for, get_adapters, HarnessForm};
use crate::util::one_line;

pub const DEFAULT_MAX_SESSIONS_PER_HARNESS: usize = 80;
pub const DEFAULT_ACTIVE_WINDOW_MS: i64 = 10 * 60 * 1000;
pub const DEFAULT_DETAIL_LOG_CHARS: usize = 4_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LivePhase {
    Running,
    Waiting,
    Action,
    Halted,
    Done,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum LiveSignalKind {
    AskUser,
    Approval,
    ToolRunning,
    AssistantIdle,
    TurnComplete,
    UserPrompt,
    Error,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LivePromptOption {
    pub id: String,
    pub label: String,
    pub primary: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LiveSignal {
    pub kind: LiveSignalKind,
    pub tool_name: Option<String>,
    pub question: Option<String>,
    pub options: Vec<LivePromptOption>,
    pub message: Option<String>,
    pub summary: Option<String>,
    pub turn_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct LiveSessionMeta {
    pub run_status: Option<String>,
    pub not_fully_idle: bool,
    pub killed: bool,
    pub originator: Option<String>,
    pub cli_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSession {
    pub harness: String,
    pub session_id: String,
    pub ref_id: String,
    pub path: String,
    pub cwd: String,
    pub title: String,
    pub variants: String,
    pub entrypoint: String,
    pub form: String,
    pub updated_at_ms: i64,
    pub last_activity_at_ms: i64,
    pub archived: bool,
    pub unfinished: bool,
    pub signal: LiveSignal,
    pub phase: LivePhase,
    pub has_pending_approval: bool,
    pub pid: Option<i32>,
    pub detail_log: String,
    pub resume_argv: Option<Vec<String>>,
    pub meta: LiveSessionMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveHarnessReport {
    pub harness: String,
    pub display_name: String,
    pub default_form: String,
    pub installed: bool,
    pub sessions: Vec<LiveSession>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSnapshot {
    pub scanned_at_ms: i64,
    pub harnesses: Vec<LiveHarnessReport>,
}

#[derive(Debug, Clone)]
pub struct LiveScanOptions {
    pub harnesses: Option<Vec<String>>,
    pub max_sessions_per_harness: usize,
    pub include_archived: bool,
    pub active_window_ms: i64,
    pub detail_log_chars: usize,
    pub include_detail_log: bool,
}

impl Default for LiveScanOptions {
    fn default() -> Self {
        Self {
            harnesses: None,
            max_sessions_per_harness: DEFAULT_MAX_SESSIONS_PER_HARNESS,
            include_archived: false,
            active_window_ms: DEFAULT_ACTIVE_WINDOW_MS,
            detail_log_chars: DEFAULT_DETAIL_LOG_CHARS,
            include_detail_log: true,
        }
    }
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Reject credential / auth / token files so they are never read or returned in detail logs.
pub fn is_credential_path(path: &Path) -> bool {
    let normalized = path.to_string_lossy().replace('\\', "/").to_lowercase();
    let trimmed = normalized.trim();
    let file_name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    matches!(
        file_name,
        "auth.json" | ".credentials.json" | "server.token" | "config.toml" | "credentials"
    ) || trimmed.contains("/credentials/")
}

/// Bounded read of head or tail bytes of a regular file. Credential paths return empty string.
pub fn read_file_slice(path: &Path, max_bytes: usize, from_end: bool) -> io::Result<String> {
    if max_bytes == 0 || is_credential_path(path) {
        return Ok(String::new());
    }
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(err) => return Err(err),
    };
    if !meta.is_file() {
        return Ok(String::new());
    }
    let len = meta.len();
    if len == 0 {
        return Ok(String::new());
    }
    let mut file = match File::open(path) {
        Ok(f) => f,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(String::new()),
        Err(err) => return Err(err),
    };
    let to_read = (len as usize).min(max_bytes);
    if from_end && len > to_read as u64 {
        file.seek(SeekFrom::Start(len - to_read as u64))?;
    }
    let mut buf = vec![0u8; to_read];
    let mut read = 0usize;
    while read < to_read {
        match file.read(&mut buf[read..]) {
            Ok(0) => break,
            Ok(n) => read += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        }
    }
    buf.truncate(read);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn tail_as_detail_log(raw: &str, empty_text: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return empty_text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    let count = trimmed.chars().count();
    if count <= max_chars {
        return trimmed.to_string();
    }
    trimmed
        .chars()
        .skip(count.saturating_sub(max_chars))
        .collect()
}

pub fn form_label(entrypoint: &str, harness: &str) -> String {
    let lower = entrypoint.trim().to_lowercase();
    if lower.contains("desktop") || lower.contains("ide") || lower.contains("gui") {
        return "gui".to_string();
    }
    if lower.contains("cli") || lower.contains("tui") || lower.contains("acp") {
        return "cli".to_string();
    }
    match descriptor_for(harness).map(|d| d.default_form) {
        Some(HarnessForm::Gui) => "gui".to_string(),
        _ => "cli".to_string(),
    }
}

pub fn form_str(form: HarnessForm) -> String {
    match form {
        HarnessForm::Cli => "cli".to_string(),
        HarnessForm::Gui => "gui".to_string(),
    }
}

pub fn truncate_single_line(text: &str, max_chars: usize) -> String {
    one_line(text, max_chars)
}

/// Conservative baseline live scanner for Tier 2 harnesses.
pub fn default_live_scan<A: HarnessAdapter + ?Sized>(
    adapter: &A,
    opts: &LiveScanOptions,
) -> FmsResult<Vec<LiveSession>> {
    if !adapter.home().is_dir() {
        return Ok(Vec::new());
    }
    let limit = opts.max_sessions_per_harness.max(1);
    let candidate_cap = limit.saturating_mul(2).max(16);
    let paths = adapter.iter_session_paths()?;
    let mut summaries = Vec::new();
    for path in paths.into_iter().take(candidate_cap) {
        let Ok(summary) = adapter.summarize(&path) else {
            continue;
        };
        if !opts.include_archived && summary.archived {
            continue;
        }
        summaries.push(summary);
        if summaries.len() >= limit {
            break;
        }
    }
    summaries.sort_by(|a, b| b.updated.cmp(&a.updated));
    summaries.truncate(limit);

    let now_ms = now_unix_ms();
    let mut sessions = Vec::with_capacity(summaries.len());
    for (idx, summary) in summaries.into_iter().enumerate() {
        let updated_ms = summary.updated.timestamp_millis();
        let recent = now_ms.saturating_sub(updated_ms) <= opts.active_window_ms;
        let form = form_label(&summary.entrypoint, adapter.name());

        let mut signal = LiveSignal::default();
        let mut unfinished = false;
        let mut phase = LivePhase::Done;
        let mut detail_log = String::new();

        if opts.include_detail_log && (recent || idx < 8) {
            if summary.path.is_file() && !is_credential_path(&summary.path) {
                let tail = read_file_slice(&summary.path, 16 * 1024, true).unwrap_or_default();
                detail_log = tail_as_detail_log(&tail, "", opts.detail_log_chars);
            }
            if detail_log.is_empty() {
                if let Ok(detail) = adapter.load(&summary) {
                    if let Some(last) = detail.exchanges.last() {
                        if let Some(reply) = last.assistant_texts.last() {
                            signal = LiveSignal {
                                kind: LiveSignalKind::TurnComplete,
                                summary: Some(truncate_single_line(reply, 120)),
                                ..Default::default()
                            };
                        } else if !last.tools.is_empty() && recent {
                            unfinished = true;
                            phase = LivePhase::Running;
                            signal = LiveSignal {
                                kind: LiveSignalKind::ToolRunning,
                                tool_name: last.tools.last().map(|t| t.name.clone()),
                                ..Default::default()
                            };
                        } else if !last.user_text.is_empty() && recent {
                            unfinished = true;
                            phase = LivePhase::Running;
                            signal = LiveSignal {
                                kind: LiveSignalKind::UserPrompt,
                                summary: Some(truncate_single_line(&last.user_text, 120)),
                                ..Default::default()
                            };
                        }
                    }
                    if detail_log.is_empty() {
                        let mut parts = Vec::new();
                        if !detail.compact_summary.is_empty() {
                            parts.push(truncate_single_line(&detail.compact_summary, 400));
                        }
                        if let Some(last) = detail.exchanges.last() {
                            if !last.user_text.is_empty() {
                                parts.push(format!(
                                    "user: {}",
                                    truncate_single_line(&last.user_text, 300)
                                ));
                            }
                            if let Some(reply) = last.assistant_texts.last() {
                                parts.push(format!(
                                    "assistant: {}",
                                    truncate_single_line(reply, 300)
                                ));
                            }
                        }
                        detail_log =
                            tail_as_detail_log(&parts.join("\n"), "", opts.detail_log_chars);
                    }
                }
            }
        }

        if signal.kind == LiveSignalKind::Unknown && !summary.last_prompt.is_empty() {
            signal = LiveSignal {
                kind: LiveSignalKind::TurnComplete,
                summary: Some(truncate_single_line(&summary.last_prompt, 120)),
                ..Default::default()
            };
        }

        let resume_argv = adapter.resume_argv(&summary);
        sessions.push(LiveSession {
            harness: adapter.name().to_string(),
            session_id: summary.session_id,
            ref_id: summary.ref_id,
            path: summary.path.to_string_lossy().into_owned(),
            cwd: summary.cwd,
            title: summary.title,
            variants: summary.variants,
            entrypoint: summary.entrypoint,
            form,
            updated_at_ms: updated_ms,
            last_activity_at_ms: updated_ms,
            archived: summary.archived,
            unfinished,
            signal,
            phase,
            has_pending_approval: false,
            pid: None,
            detail_log,
            resume_argv,
            meta: LiveSessionMeta {
                cli_version: if summary.version.is_empty() {
                    None
                } else {
                    Some(summary.version)
                },
                ..Default::default()
            },
        });
    }

    Ok(sessions)
}

pub fn scan_live(opts: &LiveScanOptions) -> FmsResult<LiveSnapshot> {
    let adapters = get_adapters(opts.harnesses.as_deref())?;
    scan_live_with(&adapters, opts)
}

pub fn scan_live_with(
    adapters: &[Arc<dyn HarnessAdapter>],
    opts: &LiveScanOptions,
) -> FmsResult<LiveSnapshot> {
    let scan_one = |adapter: &Arc<dyn HarnessAdapter>| -> LiveHarnessReport {
        let name = adapter.name();
        let desc = descriptor_for(name);
        let display_name = desc
            .map(|d| d.display_name.to_string())
            .unwrap_or_else(|| name.to_string());
        let default_form = desc
            .map(|d| form_str(d.default_form))
            .unwrap_or_else(|| "cli".to_string());
        let installed = adapter.home().is_dir();
        if !installed {
            return LiveHarnessReport {
                harness: name.to_string(),
                display_name,
                default_form,
                installed: false,
                sessions: Vec::new(),
                error: None,
            };
        }
        match adapter.live_scan(opts) {
            Ok(sessions) => LiveHarnessReport {
                harness: name.to_string(),
                display_name,
                default_form,
                installed: true,
                sessions,
                error: None,
            },
            Err(err) => LiveHarnessReport {
                harness: name.to_string(),
                display_name,
                default_form,
                installed: true,
                sessions: Vec::new(),
                error: Some(err.to_string()),
            },
        }
    };

    let reports: Vec<LiveHarnessReport> = if adapters.len() <= 1 {
        adapters.iter().map(scan_one).collect()
    } else {
        let workers = adapters.len().min(8);
        if let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(workers).build() {
            pool.install(|| adapters.par_iter().map(scan_one).collect())
        } else {
            adapters.iter().map(scan_one).collect()
        }
    };

    Ok(LiveSnapshot {
        scanned_at_ms: now_unix_ms(),
        harnesses: reports,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Exchange, SessionDetail, SessionSummary, ToolCall};
    use crate::registry::{harness_descriptors, ready_names};
    use crate::util::parse_timestamp_str;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use tempfile::TempDir;

    struct DummyTier2Adapter {
        root: PathBuf,
    }

    impl HarnessAdapter for DummyTier2Adapter {
        fn name(&self) -> &'static str {
            "kiro"
        }
        fn aliases(&self) -> &'static [&'static str] {
            &["kiro"]
        }
        fn variants(&self) -> &'static str {
            "desktop"
        }
        fn store_hint(&self) -> &'static str {
            "~/.kiro/sessions"
        }
        fn home(&self) -> PathBuf {
            self.root.clone()
        }
        fn session_roots(&self) -> Vec<PathBuf> {
            vec![self.root.clone()]
        }
        fn iter_session_paths(&self) -> FmsResult<Vec<PathBuf>> {
            Ok(vec![self.root.join("s1.jsonl")])
        }
        fn summarize(&self, path: &Path) -> FmsResult<SessionSummary> {
            Ok(SessionSummary {
                harness: "kiro".into(),
                session_id: "s1".into(),
                path: path.to_path_buf(),
                cwd: "/Users/example/repo".into(),
                updated: parse_timestamp_str("2026-12-20T10:00:00Z").unwrap(),
                title: "Should we approve?".into(),
                first_prompt: "Run checks".into(),
                last_prompt: "Should we approve?".into(),
                started: parse_timestamp_str("2026-12-20T09:50:00Z"),
                branch: String::new(),
                model: String::new(),
                entrypoint: "desktop".into(),
                version: "1.0".into(),
                size_bytes: 12,
                variants: "desktop".into(),
                archived: false,
                ref_id: String::new(),
            })
        }
        fn load(&self, summary: &SessionSummary) -> FmsResult<SessionDetail> {
            Ok(SessionDetail {
                summary: summary.clone(),
                compact_summary: String::new(),
                todos: Vec::new(),
                exchanges: vec![Exchange {
                    user_text: "Run checks".into(),
                    timestamp: summary.started,
                    assistant_texts: vec!["All checks passed.".into()],
                    tools: vec![ToolCall {
                        name: "Bash".into(),
                        detail: "cargo test".into(),
                        timestamp: Some(summary.updated),
                    }],
                }],
                edited_files: Vec::new(),
                tool_counts: BTreeMap::from([("Bash".into(), 1)]),
                recent_tools: Vec::new(),
                turn_count: 1,
            })
        }
        fn iter_prompts(
            &self,
            _summary: &SessionSummary,
        ) -> FmsResult<Box<dyn Iterator<Item = crate::models::UserPrompt>>> {
            Ok(Box::new(std::iter::empty()))
        }
    }

    #[test]
    fn credential_paths_are_blocked_on_slice_reads() {
        let tmp = TempDir::new().unwrap();
        for name in [
            "auth.json",
            ".credentials.json",
            "server.token",
            "config.toml",
        ] {
            let p = tmp.path().join(name);
            std::fs::write(&p, "super-secret-token").unwrap();
            assert!(is_credential_path(&p));
            assert_eq!(read_file_slice(&p, 1024, false).unwrap(), "");
            assert_eq!(read_file_slice(&p, 1024, true).unwrap(), "");
        }
        let nested = tmp.path().join("credentials").join("oauth.json");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "secret").unwrap();
        assert!(is_credential_path(&nested));
        assert_eq!(read_file_slice(&nested, 1024, true).unwrap(), "");
    }

    #[test]
    fn descriptors_cover_every_ready_harness() {
        let descs = harness_descriptors();
        let ready = ready_names();
        assert_eq!(descs.len(), ready.len());
        for name in ready {
            assert!(
                descriptor_for(name).is_some(),
                "missing descriptor for {name}"
            );
        }
    }

    #[test]
    fn default_live_scan_is_conservative_and_never_fabricates_prompts() {
        let tmp = TempDir::new().unwrap();
        std::fs::write(tmp.path().join("s1.jsonl"), "{\"ok\":true}\n").unwrap();
        let adapter = DummyTier2Adapter {
            root: tmp.path().to_path_buf(),
        };
        let sessions = default_live_scan(&adapter, &LiveScanOptions::default()).unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].phase, LivePhase::Done);
        assert!(!sessions[0].has_pending_approval);
        assert_ne!(sessions[0].signal.kind, LiveSignalKind::AskUser);
        assert_ne!(sessions[0].signal.kind, LiveSignalKind::Approval);
    }
}
