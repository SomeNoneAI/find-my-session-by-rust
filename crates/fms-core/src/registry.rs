use serde::Serialize;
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
use crate::harnesses::kiro::KiroAdapter;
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
                Arc::new(KiroAdapter) as Arc<dyn HarnessAdapter>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HarnessForm {
    Cli,
    Gui,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct HarnessDescriptor {
    pub name: &'static str,
    pub display_name: &'static str,
    pub aliases: &'static [&'static str],
    pub variants: &'static str,
    pub default_form: HarnessForm,
    pub store_hint: &'static str,
    pub homepage: &'static str,
    pub process_names: &'static [&'static str],
    pub macos_bundle_ids: &'static [&'static str],
    pub macos_app_names: &'static [&'static str],
    pub deep_link_template: Option<&'static str>,
}

const HARNESS_DESCRIPTORS: &[HarnessDescriptor] = &[
    HarnessDescriptor {
        name: "qoder-cn",
        display_name: "Qoder CN",
        aliases: &["qoder-cn", "qodercn", "qoder_cn", "qoder-china"],
        variants: "desktop, cli",
        default_form: HarnessForm::Gui,
        store_hint: "~/.qoder-cn",
        homepage: "https://qoder.com",
        process_names: &["Qoder", "qoderclicn"],
        macos_bundle_ids: &["com.qoder.QoderCN"],
        macos_app_names: &["Qoder.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "qoder",
        display_name: "Qoder",
        aliases: &["qoder", "qoder-intl"],
        variants: "desktop, ide",
        default_form: HarnessForm::Gui,
        store_hint: "~/.qoder",
        homepage: "https://qoder.com",
        process_names: &["Qoder", "qodercli"],
        macos_bundle_ids: &["com.qoder.Qoder"],
        macos_app_names: &["Qoder.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "codebuddy-cn",
        display_name: "CodeBuddy CN",
        aliases: &["codebuddy-cn", "codebuddycn", "cb-cn"],
        variants: "desktop",
        default_form: HarnessForm::Gui,
        store_hint: "CodeBuddy CN/codebuddy-sessions.vscdb",
        homepage: "https://copilot.tencent.com",
        process_names: &["CodeBuddy CN", "CodeBuddy"],
        macos_bundle_ids: &["com.tencent.codebuddy.cn"],
        macos_app_names: &["CodeBuddy CN.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "kimi-code",
        display_name: "Kimi Code",
        aliases: &["kimi-code", "kimi", "kimi-code-cli", "kimi-code-desktop"],
        variants: "desktop, cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.kimi-code",
        homepage: "https://www.kimi.com",
        process_names: &["kimi", "kimi-code", "Kimi Code", "Kimi"],
        macos_bundle_ids: &["com.kimi.code.desktop"],
        macos_app_names: &["Kimi Code.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "kiro",
        display_name: "Kiro",
        aliases: &["kiro", "kiro-desktop"],
        variants: "desktop",
        default_form: HarnessForm::Gui,
        store_hint: "~/.kiro/sessions",
        homepage: "https://kiro.dev",
        process_names: &["Kiro"],
        macos_bundle_ids: &["dev.kiro.desktop"],
        macos_app_names: &["Kiro.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "zcode",
        display_name: "ZCode",
        aliases: &["zcode", "z-code", "zai"],
        variants: "desktop, cli",
        default_form: HarnessForm::Gui,
        store_hint: "~/.zcode",
        homepage: "https://zcode.ai",
        process_names: &["ZCode", "zcode"],
        macos_bundle_ids: &[],
        macos_app_names: &["ZCode.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "codearts-agent",
        display_name: "CodeArts Agent",
        aliases: &[
            "codearts-agent",
            "codearts",
            "codeartsdoer",
            "codearts-doer",
        ],
        variants: "desktop",
        default_form: HarnessForm::Gui,
        store_hint: "~/.codeartsdoer",
        homepage: "https://www.huaweicloud.com/product/codearts.html",
        process_names: &["CodeArts Agent"],
        macos_bundle_ids: &[],
        macos_app_names: &["CodeArts Agent.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "workbuddy",
        display_name: "WorkBuddy AI",
        aliases: &["workbuddy", "workbuddy-ai", "wb"],
        variants: "desktop",
        default_form: HarnessForm::Gui,
        store_hint: "~/.workbuddy-ai",
        homepage: "https://www.workbuddy.ai",
        process_names: &["WorkBuddy AI"],
        macos_bundle_ids: &["com.workbuddy.workbuddy-ai"],
        macos_app_names: &["WorkBuddy AI.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "workbuddy-cn",
        display_name: "WorkBuddy CN",
        aliases: &["workbuddy-cn", "workbuddycn", "workbuddy_cn", "wb-cn"],
        variants: "desktop",
        default_form: HarnessForm::Gui,
        store_hint: "~/.workbuddy",
        homepage: "https://www.workbuddy.cn",
        process_names: &["WorkBuddy", "WorkBuddy CN"],
        macos_bundle_ids: &["com.tencent.workbuddy.mac"],
        macos_app_names: &["WorkBuddy.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "codex",
        display_name: "Codex",
        aliases: &["codex", "chatgpt-codex"],
        variants: "desktop, ide, cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.codex",
        homepage: "https://chatgpt.com/codex",
        process_names: &["ChatGPT", "Codex", "Codex.app", "codex"],
        macos_bundle_ids: &["com.openai.codex"],
        macos_app_names: &["Codex.app", "ChatGPT.app"],
        deep_link_template: Some("codex://threads/{session_id}"),
    },
    HarnessDescriptor {
        name: "deepseek",
        display_name: "DeepSeek Harness",
        aliases: &["deepseek", "deepseek-harness", "dsh"],
        variants: "desktop",
        default_form: HarnessForm::Gui,
        store_hint: "~/.dsh",
        homepage: "https://www.deepseek.com",
        process_names: &["DeepSeek", "dsh"],
        macos_bundle_ids: &[],
        macos_app_names: &["DeepSeek.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "claude-code",
        display_name: "Claude Code",
        aliases: &["claude", "claude-code"],
        variants: "cli, ide",
        default_form: HarnessForm::Cli,
        store_hint: "~/.claude",
        homepage: "https://docs.anthropic.com/en/docs/claude-code",
        process_names: &["claude", "Claude"],
        macos_bundle_ids: &["com.anthropic.claudefordesktop"],
        macos_app_names: &["Claude.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "cline",
        display_name: "Cline",
        aliases: &["cline"],
        variants: "desktop, cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.cline",
        homepage: "https://cline.bot",
        process_names: &["cline", "Cline"],
        macos_bundle_ids: &[],
        macos_app_names: &["Cline.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "grok-build",
        display_name: "Grok Build",
        aliases: &["grok-build", "grok", "grok-cli"],
        variants: "tui, headless, acp",
        default_form: HarnessForm::Cli,
        store_hint: "~/.grok",
        homepage: "https://grok.x.ai",
        process_names: &["grok", "xai-grok", "Grok", "Grok Bot"],
        macos_bundle_ids: &["com.anysphere.sand"],
        macos_app_names: &["Grok Bot.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "antigravity",
        display_name: "Antigravity",
        aliases: &["antigravity", "antigravity-desktop", "antigravity-ide"],
        variants: "desktop, ide",
        default_form: HarnessForm::Gui,
        store_hint: "~/.gemini/antigravity",
        homepage: "https://antigravity.google",
        process_names: &["Antigravity", "Antigravity.app"],
        macos_bundle_ids: &["com.google.antigravity"],
        macos_app_names: &["Antigravity.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "antigravity-cli",
        display_name: "Antigravity CLI",
        aliases: &["antigravity-cli", "agy"],
        variants: "cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.gemini/antigravity-cli",
        homepage: "https://antigravity.google",
        process_names: &["agy", "antigravity-cli"],
        macos_bundle_ids: &[],
        macos_app_names: &[],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "minimax-code",
        display_name: "MiniMax Code",
        aliases: &["minimax-code", "minimax", "mcode"],
        variants: "cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.minimax/v2",
        homepage: "https://www.minimaxi.com",
        process_names: &["mcode", "minimax-code"],
        macos_bundle_ids: &[],
        macos_app_names: &[],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "cursor",
        display_name: "Cursor",
        aliases: &["cursor", "cursor-agent", "cursor-ide"],
        variants: "desktop, cli",
        default_form: HarnessForm::Gui,
        store_hint: "~/.cursor/projects",
        homepage: "https://cursor.com",
        process_names: &["Cursor", "cursor-agent"],
        macos_bundle_ids: &["com.todesktop.230313mzl4w4u92"],
        macos_app_names: &["Cursor.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "pi",
        display_name: "Pi",
        aliases: &["pi", "pi-cli"],
        variants: "cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.pi/agent/sessions",
        homepage: "https://pi.dev",
        process_names: &["pi"],
        macos_bundle_ids: &[],
        macos_app_names: &[],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "omp",
        display_name: "Oh My Pi",
        aliases: &["omp", "oh-my-pi"],
        variants: "cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.omp/agent/sessions",
        homepage: "https://github.com/can1357/oh-my-pi",
        process_names: &["omp"],
        macos_bundle_ids: &[],
        macos_app_names: &[],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "opencode",
        display_name: "OpenCode",
        aliases: &["opencode"],
        variants: "cli, tui, ide",
        default_form: HarnessForm::Cli,
        store_hint: "~/.local/share/opencode",
        homepage: "https://opencode.ai",
        process_names: &["opencode"],
        macos_bundle_ids: &[],
        macos_app_names: &["OpenCode.app"],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "gemini-cli",
        display_name: "Gemini CLI",
        aliases: &["gemini-cli", "gemini"],
        variants: "cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.gemini",
        homepage: "https://geminicli.com",
        process_names: &["gemini"],
        macos_bundle_ids: &[],
        macos_app_names: &[],
        deep_link_template: None,
    },
    HarnessDescriptor {
        name: "qwen",
        display_name: "Qwen Code",
        aliases: &["qwen", "qwen-code"],
        variants: "cli",
        default_form: HarnessForm::Cli,
        store_hint: "~/.qwen",
        homepage: "https://qwenlm.github.io/qwen-code-docs",
        process_names: &["qwen"],
        macos_bundle_ids: &[],
        macos_app_names: &[],
        deep_link_template: None,
    },
];

pub fn harness_descriptors() -> &'static [HarnessDescriptor] {
    HARNESS_DESCRIPTORS
}

pub fn descriptor_for(name: &str) -> Option<&'static HarnessDescriptor> {
    let key = name.trim().to_lowercase();
    HARNESS_DESCRIPTORS
        .iter()
        .find(|desc| desc.name == key || desc.aliases.iter().any(|alias| *alias == key))
}
