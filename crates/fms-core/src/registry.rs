use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use crate::error::{FmsError, FmsResult};
use crate::harnesses::antigravity::AntigravityAdapter;
use crate::harnesses::antigravity_cli::AntigravityCLIAdapter;
use crate::harnesses::claude_code::ClaudeCodeAdapter;
use crate::harnesses::cline::ClineAdapter;
use crate::harnesses::codearts_agent::CodeArtsAgentAdapter;
use crate::harnesses::codebuddy_cn::CodeBuddyCNAdapter;
use crate::harnesses::codex::CodexAdapter;
use crate::harnesses::cursor::CursorAdapter;
use crate::harnesses::deepseek::DeepSeekAdapter;
use crate::harnesses::gemini_cli::GeminiCLIAdapter;
use crate::harnesses::grok_build::GrokBuildAdapter;
use crate::harnesses::kimi_code::KimiCodeAdapter;
use crate::harnesses::minimax_code::MiniMaxCodeAdapter;
use crate::harnesses::omp::OmpAdapter;
use crate::harnesses::opencode::OpenCodeAdapter;
use crate::harnesses::pi::PiAdapter;
use crate::harnesses::qoder::QoderAdapter;
use crate::harnesses::qoder_cn::QoderCNAdapter;
use crate::harnesses::qwen::QwenAdapter;
use crate::harnesses::workbuddy::WorkBuddyAdapter;
use crate::harnesses::workbuddy_cn::WorkBuddyCNAdapter;
use crate::harnesses::zcode::ZCodeAdapter;
use crate::harnesses::HarnessAdapter;

#[derive(Debug, Clone, Copy)]
pub struct PlannedHarness {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub variants: &'static str,
    pub store_hint: &'static str,
}

/// Recognized harnesses that do not have an adapter yet.
/// `cline-vscode` is the only one left.
pub const PLANNED: &[PlannedHarness] = &[PlannedHarness {
    name: "cline-vscode",
    aliases: &["cline-vscode"],
    variants: "vscode",
    store_hint: "Code globalStorage/saoudrizwan.claude-dev",
}];

pub fn ready_adapters() -> &'static [Arc<dyn HarnessAdapter>] {
    static READY: OnceLock<Vec<Arc<dyn HarnessAdapter>>> = OnceLock::new();
    READY
        .get_or_init(|| {
            // Same order as `READY` in the Python registry.
            vec![
                Arc::new(QoderCNAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(QoderAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(CodeBuddyCNAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(KimiCodeAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(ZCodeAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(CodeArtsAgentAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(WorkBuddyAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(WorkBuddyCNAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(CodexAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(DeepSeekAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(ClaudeCodeAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(ClineAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(GrokBuildAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(AntigravityAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(AntigravityCLIAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(MiniMaxCodeAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(CursorAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(PiAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(OmpAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(OpenCodeAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(GeminiCLIAdapter) as Arc<dyn HarnessAdapter>,
                Arc::new(QwenAdapter) as Arc<dyn HarnessAdapter>,
            ]
        })
        .as_slice()
}

pub fn ready_names() -> Vec<&'static str> {
    ready_adapters().iter().map(|a| a.name()).collect()
}

fn all_alias_entries() -> Vec<(&'static str, &'static str)> {
    let mut pairs = Vec::new();
    for adapter in ready_adapters() {
        for alias in adapter.aliases() {
            pairs.push((*alias, adapter.name()));
        }
    }
    for planned in PLANNED {
        for alias in planned.aliases {
            pairs.push((*alias, planned.name));
        }
    }
    pairs
}

fn close_matches(key: &str, candidates: &[&str], max_n: usize) -> Vec<String> {
    let mut scored: Vec<(f64, &str)> = candidates
        .iter()
        .copied()
        .map(|cand| (strsim::normalized_damerau_levenshtein(key, cand), cand))
        .filter(|(sim, _)| *sim >= 0.6)
        .collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for (_, cand) in scored {
        if seen.insert(cand) {
            out.push(cand.to_string());
            if out.len() >= max_n {
                break;
            }
        }
    }
    out
}

pub fn lookup_harness(name: &str) -> FmsResult<Arc<dyn HarnessAdapter>> {
    let key = name.trim().to_lowercase();
    let alias_entries = all_alias_entries();
    let target = alias_entries
        .iter()
        .find(|(alias, _)| *alias == key)
        .map(|(_, canonical)| *canonical);

    let Some(target) = target else {
        let keys: Vec<&str> = alias_entries.iter().map(|(a, _)| *a).collect();
        let suggestions = close_matches(&key, &keys, 3);
        let hint = if suggestions.is_empty() {
            String::new()
        } else {
            format!(" Did you mean: {}?", suggestions.join(", "))
        };
        return Err(FmsError::User(format!(
            "unknown harness '{name}'. Run 'fms harnesses'.{hint}"
        )));
    };

    for adapter in ready_adapters() {
        if adapter.name() == target {
            return Ok(adapter.clone());
        }
    }
    for planned in PLANNED {
        if planned.name == target {
            let ready = ready_names().join(", ");
            let ready_display = if ready.is_empty() {
                "(none yet — M0 skeleton)".to_string()
            } else {
                ready
            };
            return Err(FmsError::User(format!(
                "harness '{}' is planned but not implemented yet. Ready harnesses: {}",
                planned.name, ready_display
            )));
        }
    }
    Err(FmsError::User(format!("harness '{name}' is not available")))
}

pub fn get_adapters(requested: Option<&[String]>) -> FmsResult<Vec<Arc<dyn HarnessAdapter>>> {
    let Some(req) = requested else {
        return Ok(ready_adapters().to_vec());
    };
    if req.is_empty() {
        return Ok(ready_adapters().to_vec());
    }
    let mut names: HashSet<&'static str> = HashSet::new();
    for value in req {
        for part in value.split(',') {
            let key = part.trim().to_lowercase();
            if key.is_empty() {
                continue;
            }
            if key == "all" || key == "*" {
                for adapter in ready_adapters() {
                    names.insert(adapter.name());
                }
                continue;
            }
            let adapter = lookup_harness(&key)?;
            names.insert(adapter.name());
        }
    }
    if names.is_empty() {
        return Err(FmsError::User("no harness selected".to_string()));
    }
    Ok(ready_adapters()
        .iter()
        .filter(|a| names.contains(a.name()))
        .cloned()
        .collect())
}

pub fn adapter_for_path(path: &Path) -> Option<Arc<dyn HarnessAdapter>> {
    ready_adapters().iter().find(|a| a.owns(path)).cloned()
}

pub fn harness_rows() -> Vec<Value> {
    let mut rows = Vec::new();
    for adapter in ready_adapters() {
        rows.push(json!({
            "name": adapter.name(),
            "status": "ready",
            "variants": adapter.variants(),
            "store": adapter.store_hint(),
            "aliases": adapter.aliases().join(", "),
        }));
    }
    for planned in PLANNED {
        rows.push(json!({
            "name": planned.name,
            "status": "planned",
            "variants": planned.variants,
            "store": planned.store_hint,
            "aliases": planned.aliases.join(", "),
        }));
    }
    rows
}
