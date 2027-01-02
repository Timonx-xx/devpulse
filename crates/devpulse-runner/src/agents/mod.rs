//! 多 Agent 注册表、本机 CLI 发现扫描、探活与模型目录（参考 Hermesh 机制）。
//!
//! - **21 个内置 Agent**：原生驱动（`codex` app-server、`claude` stream-json、`grok` stream-json）
//!   + 统一 ACP（Agent Client Protocol）stdio 驱动（`antigravity`、`gemini`、`opencode`、`cursor`、
//!   `copilot`、`goose`、`cline`、`kilo`、`amp`、`kiro`、`qwen`、`kimi`、`deepseek`、`droid`、
//!   `auggie`、`codebuddy`、`junie`、`aider`）。
//! - **自定义 Agent**：用户可在设置页添加任意自定义 ACP/CLI Agent，与内置 Agent 统一管理与派活。
//! - **零凭据触碰**：所有 Agent 均复用用户本机官方 CLI 登录态，DevPulse 不读取、不转存凭据文件。

pub mod acp;
pub mod conflicts;
pub mod dedup;
pub mod discovery_cache;
mod layout;
pub mod mcp_merge;
pub mod proxy;
pub mod setup;
pub mod store_import;
pub mod store_install;
pub mod store_mcp_import;
pub mod stream_cli;
pub mod version;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use devpulse_core::model::valid_engine_id;
use devpulse_core::{Store, StoreError};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;

pub use crate::codex::ProbeState;
use crate::catalog::{Effort, ModelInfo};
use crate::codex;
use crate::env::{apply_agent_proxy_env_std, find_tool_with_extras, quiet_std, tool_path};

pub const CONFIG_META_KEY: &str = "agent_configs";

/// Agent 执行驱动类型。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum DriverKind {
    ExternalBot,
    /// 原生 `codex app-server` JSON-RPC 驱动
    CodexAppServer,
    /// 原生 Claude Code `stream-json` 驱动
    ClaudeStream,
    /// Grok CLI `stream-json` 驱动
    GrokStream,
    /// 统一 ACP（Agent Client Protocol）stdio JSON-RPC 驱动
    #[default]
    Acp,
}

impl DriverKind {
    pub fn label(&self) -> &'static str {
        match self {
            Self::CodexAppServer => "原生 Codex App-Server",
            Self::ClaudeStream => "原生 Claude Stream",
            Self::GrokStream => "原生 Grok Stream",
            Self::ExternalBot => "绑定 Bot",
            Self::Acp => "ACP 统一驱动",
        }
    }
}

pub struct StaticModel {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub efforts: &'static [&'static str],
    pub default_effort: Option<&'static str>,
    pub images: bool,
    pub is_default: bool,
}

/// Agent 探索与原生规则加载能力分级（INJ-01）。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ExplorerTier {
    /// Tier-A：强探索 + 原生规则自加载（Codex / Claude / Antigravity / Cursor / OpenCode / Gemini / Amp / Droid / Auggie / Copilot）
    NativeExplorer,
    /// Tier-B：弱探索 / 通用 ACP（Aider / Grok / Qwen / Kimi / DeepSeek / Cline / Kilo / Goose / Kiro / CodeBuddy / Junie 及自定义）
    #[default]
    GuidedExplorer,
    /// Tier-C：免仓库运行态（运行期当 `local_root.is_none()` 或 `EmptyDir` 自动覆盖）
    RepoFree,
}

impl ExplorerTier {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NativeExplorer => "native_explorer",
            Self::GuidedExplorer => "guided_explorer",
            Self::RepoFree => "repo_free",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::NativeExplorer => "Tier-A 强探索",
            Self::GuidedExplorer => "Tier-B 弱探索",
            Self::RepoFree => "Tier-C 免仓库",
        }
    }
}

/// 内置 Agent 规格。
pub struct BuiltinAgentSpec {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    pub driver: DriverKind,
    pub explorer_tier: ExplorerTier,
    pub binaries: &'static [&'static str],
    pub acp_args: &'static [&'static str],
    pub extra_home_paths: &'static [&'static str],
    pub install_hint: &'static str,
    pub login_hint: &'static str,
    pub default_models: &'static [StaticModel],
}

const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "max"];
const GROK_EFFORTS: &[&str] = &["low", "medium", "high"];
const GEMINI_EFFORTS: &[&str] = &["low", "medium", "high"];

const CLAUDE_MODELS: &[StaticModel] = &[
    StaticModel {
        id: "sonnet",
        name: "Claude Sonnet（官方默认最新）",
        description: "始终指向当前最新 Sonnet",
        efforts: CLAUDE_EFFORTS,
        default_effort: Some("medium"),
        images: true,
        is_default: true,
    },
    StaticModel {
        id: "opus",
        name: "Claude Opus（官方最新旗舰）",
        description: "深度架构分析与复杂重构（始终指向最新 Opus）",
        efforts: CLAUDE_EFFORTS,
        default_effort: Some("medium"),
        images: true,
        is_default: false,
    },
    StaticModel {
        id: "haiku",
        name: "Claude Haiku（官方最新轻量）",
        description: "快速轻量问答与修改",
        efforts: &["low", "medium"],
        default_effort: Some("low"),
        images: true,
        is_default: false,
    },
    StaticModel {
        id: "claude-sonnet-4-6",
        name: "Claude Sonnet 4.6",
        description: "日常编码与均衡推理",
        efforts: CLAUDE_EFFORTS,
        default_effort: Some("medium"),
        images: true,
        is_default: false,
    },
    StaticModel {
        id: "claude-opus-4-6",
        name: "Claude Opus 4.6",
        description: "深度架构分析与复杂重构",
        efforts: CLAUDE_EFFORTS,
        default_effort: Some("medium"),
        images: true,
        is_default: false,
    },
];

const ANTIGRAVITY_MODELS: &[StaticModel] = &[
    StaticModel {
        id: "gemini-4-neon-high",
        name: "Gemini Neon (High)",
        description: "Antigravity 默认主力模型",
        efforts: &[],
        default_effort: None,
        images: true,
        is_default: true,
    },
    StaticModel {
        id: "gemini-4-carbon-high",
        name: "Gemini Carbon (High)",
        description: "深度审查与复杂工程推理",
        efforts: &[],
        default_effort: None,
        images: true,
        is_default: false,
    },
    StaticModel {
        id: "gemini-helium-medium",
        name: "Gemini Helium (Medium)",
        description: "快速响应与轻量任务",
        efforts: &[],
        default_effort: None,
        images: true,
        is_default: false,
    },
];

const GEMINI_MODELS: &[StaticModel] = &[
    StaticModel {
        id: "gemini-2.5-pro",
        name: "Gemini 2.5 Pro",
        description: "长上下文与复杂代码推理",
        efforts: GEMINI_EFFORTS,
        default_effort: Some("medium"),
        images: true,
        is_default: true,
    },
    StaticModel {
        id: "gemini-2.5-flash",
        name: "Gemini 2.5 Flash",
        description: "高速低延迟代码修改",
        efforts: GEMINI_EFFORTS,
        default_effort: Some("low"),
        images: true,
        is_default: false,
    },
];

const GROK_MODELS: &[StaticModel] = &[
    StaticModel {
        id: "grok-4.7",
        name: "Grok 4.7",
        description: "Grok CLI 默认编码模型",
        efforts: GROK_EFFORTS,
        default_effort: Some("medium"),
        images: true,
        is_default: true,
    },
    StaticModel {
        id: "grok-code-fast-1",
        name: "Grok Code Fast",
        description: "快速迭代与编辑",
        efforts: GROK_EFFORTS,
        default_effort: Some("low"),
        images: false,
        is_default: false,
    },
];

/// 21 个内置 Agent 定义（参考 Hermesh 21 内置体系：原生 codex/claude/grok + 统一 ACP 驱动）。
pub const BUILTIN_AGENTS: &[BuiltinAgentSpec] = &[
    // 1. Codex (OpenAI) — 原生 app-server
    BuiltinAgentSpec {
        id: "codex",
        name: "Codex",
        vendor: "OpenAI",
        driver: DriverKind::CodexAppServer,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["codex"],
        acp_args: &[],
        extra_home_paths: &[".local/bin/codex", ".codex/bin/codex"],
        install_hint: "npm i -g @openai/codex",
        login_hint: "codex login",
        default_models: &[],
    },
    // 2. Claude Code (Anthropic) — 原生 stream-json
    BuiltinAgentSpec {
        id: "claude",
        name: "Claude Code",
        vendor: "Anthropic",
        driver: DriverKind::ClaudeStream,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["claude"],
        acp_args: &[],
        extra_home_paths: &[".local/bin/claude", ".claude/local/claude", ".claude/bin/claude"],
        install_hint: "curl -fsSL https://claude.ai/install.sh | bash",
        login_hint: "claude auth login",
        default_models: CLAUDE_MODELS,
    },
    // 3. Antigravity (Google) — ACP 统一驱动
    BuiltinAgentSpec {
        id: "antigravity",
        name: "Antigravity",
        vendor: "Google",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["agy", "antigravity"],
        acp_args: &["acp"],
        extra_home_paths: &[".local/bin/agy", ".antigravity/bin/agy"],
        install_hint: "安装 Antigravity CLI（agy）并加入 PATH",
        login_hint: "agy login",
        default_models: ANTIGRAVITY_MODELS,
    },
    // 4. Gemini CLI (Google) — ACP 统一驱动（自动兼容旧版 --experimental-acp）
    BuiltinAgentSpec {
        id: "gemini",
        name: "Gemini CLI",
        vendor: "Google",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["gemini"],
        acp_args: &["--acp"],
        extra_home_paths: &[".local/bin/gemini", ".gemini/bin/gemini"],
        install_hint: "npm i -g @google/gemini-cli",
        login_hint: "gemini（按终端提示完成 Google 登录）",
        default_models: GEMINI_MODELS,
    },
    // 5. Grok (xAI) — 原生 stream-json
    BuiltinAgentSpec {
        id: "grok",
        name: "Grok",
        vendor: "xAI",
        driver: DriverKind::GrokStream,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["grok"],
        acp_args: &[],
        extra_home_paths: &[".local/bin/grok", ".grok/bin/grok"],
        install_hint: "brew install grok 或参考官方 CLI 安装文档",
        login_hint: "grok login",
        default_models: GROK_MODELS,
    },
    // 6. OpenCode — ACP 统一驱动
    BuiltinAgentSpec {
        id: "opencode",
        name: "OpenCode",
        vendor: "OpenCode",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["opencode"],
        acp_args: &["acp"],
        extra_home_paths: &[".opencode/bin/opencode", ".local/bin/opencode"],
        install_hint: "brew install anomalyco/tap/opencode",
        login_hint: "opencode auth login",
        default_models: &[],
    },
    // 7. Cursor Agent — ACP 统一驱动
    BuiltinAgentSpec {
        id: "cursor",
        name: "Cursor Agent",
        vendor: "Cursor",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["cursor-agent", "agent"],
        acp_args: &["acp"],
        extra_home_paths: &[".local/bin/cursor-agent", ".cursor/bin/cursor-agent"],
        install_hint: "curl https://cursor.com/install -fsS | bash",
        login_hint: "cursor-agent login",
        default_models: &[],
    },
    // 8. GitHub Copilot CLI — ACP 统一驱动
    BuiltinAgentSpec {
        id: "copilot",
        name: "GitHub Copilot",
        vendor: "GitHub",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["copilot"],
        acp_args: &["--acp"],
        extra_home_paths: &[".local/bin/copilot"],
        install_hint: "npm i -g @github/copilot",
        login_hint: "copilot auth login",
        default_models: &[],
    },
    // 9. Goose (Block) — ACP 统一驱动
    BuiltinAgentSpec {
        id: "goose",
        name: "Goose",
        vendor: "Block",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["goose"],
        acp_args: &["acp"],
        extra_home_paths: &[".local/bin/goose", ".goose/bin/goose"],
        install_hint: "brew install block/tap/goose",
        login_hint: "goose configure",
        default_models: &[],
    },
    // 10. Cline CLI — ACP 统一驱动
    BuiltinAgentSpec {
        id: "cline",
        name: "Cline",
        vendor: "Cline",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["cline"],
        acp_args: &["--acp"],
        extra_home_paths: &[".local/bin/cline"],
        install_hint: "npm i -g cline",
        login_hint: "cline auth",
        default_models: &[],
    },
    // 11. Kilo Code — ACP 统一驱动
    BuiltinAgentSpec {
        id: "kilo",
        name: "Kilo Code",
        vendor: "Kilo",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["kilocode", "kilo"],
        acp_args: &["acp"],
        extra_home_paths: &[".local/bin/kilocode", ".local/bin/kilo"],
        install_hint: "npm i -g @kilocode/cli",
        login_hint: "kilocode auth",
        default_models: &[],
    },
    // 12. Amp (Sourcegraph) — ACP 统一驱动
    BuiltinAgentSpec {
        id: "amp",
        name: "Amp",
        vendor: "Sourcegraph",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["amp"],
        acp_args: &["acp"],
        extra_home_paths: &[".amp/bin/amp", ".local/bin/amp"],
        install_hint: "npm i -g @sourcegraph/amp",
        login_hint: "amp login",
        default_models: &[],
    },
    // 13. Kiro CLI (AWS) — ACP 统一驱动
    BuiltinAgentSpec {
        id: "kiro",
        name: "Kiro CLI",
        vendor: "AWS",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["kiro-cli"],
        acp_args: &["acp"],
        extra_home_paths: &[".kiro/bin/kiro-cli", ".local/bin/kiro-cli"],
        install_hint: "curl -fsSL https://cli.kiro.dev/install | bash",
        login_hint: "kiro-cli login",
        default_models: &[],
    },
    // 14. Qwen Code (Alibaba) — ACP 统一驱动
    BuiltinAgentSpec {
        id: "qwen",
        name: "Qwen Code",
        vendor: "Alibaba",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["qwen"],
        acp_args: &["--acp"],
        extra_home_paths: &[".qwen/bin/qwen", ".local/bin/qwen"],
        install_hint: "npm i -g @qwen-code/qwen-code",
        login_hint: "qwen（按终端提示完成登录或配置 API Key）",
        default_models: &[],
    },
    // 15. Kimi CLI (Moonshot) — ACP 统一驱动
    BuiltinAgentSpec {
        id: "kimi",
        name: "Kimi CLI",
        vendor: "Moonshot",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["kimi"],
        acp_args: &["acp"],
        extra_home_paths: &[".kimi/bin/kimi", ".local/bin/kimi"],
        install_hint: "uv tool install kimi-cli",
        login_hint: "kimi login",
        default_models: &[],
    },
    // 16. DeepSeek CLI — ACP 统一驱动
    BuiltinAgentSpec {
        id: "deepseek",
        name: "DeepSeek",
        vendor: "DeepSeek",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["dsh", "deepseek"],
        acp_args: &["acp"],
        extra_home_paths: &[".local/bin/dsh", ".local/bin/deepseek"],
        install_hint: "安装 DeepSeek CLI（dsh）并初始化 acp profile",
        login_hint: "dsh login",
        default_models: &[],
    },
    // 17. Factory Droid — ACP 统一驱动
    BuiltinAgentSpec {
        id: "droid",
        name: "Factory Droid",
        vendor: "Factory",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["droid"],
        acp_args: &["acp"],
        extra_home_paths: &[".factory/bin/droid", ".droid/bin/droid", ".local/bin/droid"],
        install_hint: "curl -fsSL https://app.factory.ai/cli | sh",
        login_hint: "droid login",
        default_models: &[],
    },
    // 18. Augment Code — ACP 统一驱动
    BuiltinAgentSpec {
        id: "auggie",
        name: "Augment Code",
        vendor: "Augment",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::NativeExplorer,
        binaries: &["auggie"],
        acp_args: &["--acp"],
        extra_home_paths: &[".augment/bin/auggie", ".local/bin/auggie"],
        install_hint: "npm i -g @augmentcode/auggie",
        login_hint: "auggie login",
        default_models: &[],
    },
    // 19. CodeBuddy — ACP 统一驱动
    BuiltinAgentSpec {
        id: "codebuddy",
        name: "CodeBuddy",
        vendor: "Tencent",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["codebuddy"],
        acp_args: &["--acp"],
        extra_home_paths: &[".codebuddy/bin/codebuddy", ".local/bin/codebuddy"],
        install_hint: "npm i -g @tencent-ai/codebuddy-code",
        login_hint: "codebuddy login",
        default_models: &[],
    },
    // 20. JetBrains Junie — ACP 统一驱动
    BuiltinAgentSpec {
        id: "junie",
        name: "Junie",
        vendor: "JetBrains",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["junie"],
        acp_args: &["--acp"],
        extra_home_paths: &[".junie/bin/junie", ".local/bin/junie"],
        install_hint: "安装 JetBrains Junie CLI",
        login_hint: "junie login",
        default_models: &[],
    },
    // 21. Aider — ACP 统一驱动
    BuiltinAgentSpec {
        id: "aider",
        name: "Aider",
        vendor: "Aider",
        driver: DriverKind::Acp,
        explorer_tier: ExplorerTier::GuidedExplorer,
        binaries: &["aider"],
        acp_args: &["--acp"],
        extra_home_paths: &[".aider/bin/aider", ".local/bin/aider"],
        install_hint: "pip install aider-chat",
        login_hint: "通过环境变量配置对应模型商 API Key",
        default_models: &[],
    },
];

pub fn builtin_spec(id: &str) -> Option<&'static BuiltinAgentSpec> {
    BUILTIN_AGENTS.iter().find(|a| a.id == id)
}

/// 返回指定 Agent ID 的默认探索能力分级（自定义未知 Agent 默认为 Tier-B `GuidedExplorer`）。
pub fn default_explorer_tier(id: &str) -> ExplorerTier {
    builtin_spec(id)
        .map(|s| s.explorer_tier)
        .unwrap_or(ExplorerTier::GuidedExplorer)
}

/// 软链防越界校验：确认目标路径解析后仍在 `root` 目录内且为常规非空文本文件。
pub fn is_confined_rule_file(root: &Path, path: &Path, max_bytes: u64) -> bool {
    let Ok(canon_root) = std::fs::canonicalize(root) else {
        return false;
    };
    let Ok(canon_path) = std::fs::canonicalize(path) else {
        return false;
    };
    if !canon_path.starts_with(&canon_root) {
        return false;
    }
    let Ok(meta) = std::fs::metadata(&canon_path) else {
        return false;
    };
    meta.is_file() && meta.len() > 0 && meta.len() <= max_bytes
}

/// 按各 Agent 真实加载语义解析仓库内实际已加载的规则文件清单 `(相对路径, 绝对路径)`。
/// - 解决 Opus D2：Codex 不认 `CLAUDE.md`；Claude 在 `CLAUDE.md` 与 `AGENTS.md` 并存时不认 `AGENTS.md`；
/// - OpenCode 优先 `AGENTS.md`，仅在 `AGENTS.md` 不存在时回退 `CLAUDE.md`；
/// - 补齐 `.agents/rules/*.md`、`.claude/rules/*.md`、`.cursor/rules/*.mdc`、`.github/instructions/*.instructions.md`；
/// - 若 Codex 线程已返回 `instructionSources`，直接以官方返回路径为准。
pub fn resolve_actual_native_rule_paths(
    agent_id: &str,
    local_root: &Path,
    codex_instruction_sources: Option<&[String]>,
) -> Vec<(String, PathBuf)> {
    const MAX_RULE_BYTES: u64 = 256 * 1024;
    let id = agent_id.trim().to_ascii_lowercase();
    let mut out: Vec<(String, PathBuf)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let push_rel = |rel: &str, p: PathBuf, out_vec: &mut Vec<(String, PathBuf)>, seen_set: &mut HashSet<String>| {
        if is_confined_rule_file(local_root, &p, MAX_RULE_BYTES) {
            let norm = rel.replace('\\', "/");
            let key = if cfg!(windows) { norm.to_ascii_lowercase() } else { norm.clone() };
            if seen_set.insert(key) {
                out_vec.push((norm, p));
            }
        }
    };

    if id == "codex" {
        if let Some(sources) = codex_instruction_sources
            && !sources.is_empty()
        {
            for src in sources {
                let p = PathBuf::from(src);
                let abs = if p.is_absolute() { p } else { local_root.join(&p) };
                let rel_owned = abs.strip_prefix(local_root).ok().map(|r| r.to_string_lossy().into_owned());
                if let Some(rel) = rel_owned {
                    push_rel(&rel, abs, &mut out, &mut seen);
                } else if abs.is_file() {
                    let norm = abs.to_string_lossy().replace('\\', "/");
                    if seen.insert(norm.clone()) {
                        out.push((norm, abs));
                    }
                }
            }
            return out;
        }
    }
    let canon_root = std::fs::canonicalize(local_root).unwrap_or_else(|_| local_root.to_path_buf());
    if let Some(paths)=layout::Paths::new(&id,&canon_root,true) {
        for (p,active) in paths.rules() {
            if active && let Ok(rel)=p.strip_prefix(&canon_root) {
                push_rel(&rel.to_string_lossy(),p.clone(),&mut out,&mut seen);
            }
        }
    }
    out
}

/// 持久化于本机 `meta["agent_configs"]` 的 Agent 配置。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub builtin: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub driver: DriverKind,
    /// 可选：手动覆盖探索能力分级（留空时沿用内置分级，自定义 Agent 默认 `guided_explorer`）。
    #[serde(default)]
    pub explorer_tier: Option<ExplorerTier>,
    /// 可选：用户手动指定的 CLI 路径或命令名（留空时自动扫描 PATH 与常见目录）。
    #[serde(default)]
    pub command: Option<String>,
    /// 可选：覆盖/附加启动参数（ACP 驱动默认用内置 `acp_args`）。
    #[serde(default)]
    pub args: Vec<String>,
    /// 该 Agent 的默认模型（留空时跟随 CLI 自身默认）。
    #[serde(default)]
    pub default_model: Option<String>,
    /// 该 Agent 的默认推理强度。
    #[serde(default)]
    pub default_effort: Option<String>,
    /// 用户补充的可选模型 ID（供无动态枚举接口的 Agent 或自建路由使用）。
    #[serde(default)]
    pub custom_models: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl AgentConfig {
    pub fn from_builtin(spec: &BuiltinAgentSpec, enabled: bool) -> Self {
        Self {
            id: spec.id.to_string(),
            name: spec.name.to_string(),
            vendor: spec.vendor.to_string(),
            builtin: true,
            enabled,
            driver: spec.driver,
            explorer_tier: Some(spec.explorer_tier),
            command: None,
            args: spec.acp_args.iter().map(|s| s.to_string()).collect(),
            default_model: None,
            default_effort: None,
            custom_models: Vec::new(),
        }
    }

    /// 返回生效的探索能力分级（不含运行期 `RepoFree` 覆盖）。
    pub fn effective_explorer_tier(&self) -> ExplorerTier {
        match self.explorer_tier {
            Some(ExplorerTier::RepoFree) | None => default_explorer_tier(&self.id),
            Some(t) => t,
        }
    }

    pub fn effective_args(&self) -> Vec<String> {
        if !self.args.is_empty() {
            return self.args.clone();
        }
        builtin_spec(&self.id)
            .map(|s| s.acp_args.iter().map(|a| a.to_string()).collect())
            .unwrap_or_default()
    }
}

/// 发现扫描条目（展示给设置页与派活选择器）。
#[derive(Debug, Clone, Serialize)]
pub struct AgentDiscovery {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub driver: DriverKind,
    pub driver_label: String,
    pub explorer_tier: ExplorerTier,
    pub builtin: bool,
    pub enabled: bool,
    pub found: bool,
    pub binary_path: Option<String>,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub version: Option<String>,
    pub install_hint: String,
    pub login_hint: String,
    /// 未安装时的补充说明，例如只装了同名桌面应用。
    pub note: Option<String>,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub custom_models: Vec<String>,
}

/// 单 Agent 深度连通性探活结果。
#[derive(Debug, Clone, Serialize, Default)]
pub struct AgentProbe {
    pub id: String,
    pub name: String,
    pub driver: DriverKind,
    pub found: bool,
    pub ok: bool,
    /// 未就绪的原因；`unavailable` 表示没探测成，登录状态未知
    pub state: ProbeState,
    pub binary_path: Option<String>,
    pub version: Option<String>,
    pub account_summary: Option<String>,
    pub protocol_info: Option<String>,
    pub capabilities: Vec<String>,
    pub error: Option<String>,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub stages: Vec<acp::ProbeStageResult>,
    #[serde(default)]
    pub failed_stage: Option<String>,
    #[serde(default)]
    pub cold_start_relaxed: bool,
    #[serde(default)]
    pub init_timeout_ms: Option<u64>,
    #[serde(default)]
    pub session_new_timeout_ms: Option<u64>,
    #[serde(default)]
    pub diagnostics: Option<acp::ProbeDiagnostics>,
}

/// 已就绪（已启用 + 已安装 + 登录/连通检测通过）的 Agent 摘要。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadyAgentSummary {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub version: Option<String>,
    pub account_summary: Option<String>,
}

/// 本机已发现但暂未就绪的 Agent 摘要（未启用 / 未登录 / 状态未确认）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnreadyAgentSummary {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub enabled: bool,
    pub found: bool,
    pub state: ProbeState,
    pub reason: String,
    pub install_hint: String,
    pub login_hint: String,
}

/// 派活前的 Agent 就绪状态汇总（统一复用现有发现缓存与登录/连通探活结果）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentReadinessReport {
    pub selected_agent: Option<String>,
    pub selected_ready: bool,
    pub selected_name: Option<String>,
    pub selected_enabled: bool,
    pub selected_found: bool,
    pub selected_state: Option<ProbeState>,
    pub selected_reason: Option<String>,
    pub selected_install_hint: Option<String>,
    pub selected_login_hint: Option<String>,
    pub ready_agents: Vec<ReadyAgentSummary>,
    pub installed_unready: Vec<UnreadyAgentSummary>,
    pub recommended_agent: Option<String>,
    pub summary: String,
}

/// 基于现有发现列表与登录/连通探活结果，计算统一、无默认 codex 回退的就绪报告。
pub fn build_readiness_report(
    selected: Option<&str>,
    discoveries: &[AgentDiscovery],
    probes: &HashMap<String, AgentProbe>,
) -> AgentReadinessReport {
    let selected_norm = selected
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);

    let mut ready_agents = Vec::new();
    let mut installed_unready = Vec::new();

    for d in discoveries {
        let probe = probes.get(&d.id);
        let is_ready = d.enabled
            && d.found
            && probe.is_some_and(|p| p.ok || p.state == ProbeState::Ready);
        if is_ready {
            ready_agents.push(ReadyAgentSummary {
                id: d.id.clone(),
                name: d.name.clone(),
                vendor: d.vendor.clone(),
                version: probe.and_then(|p| p.version.clone()).or_else(|| d.version.clone()),
                account_summary: probe.and_then(|p| p.account_summary.clone()),
            });
        } else if d.found {
            let (state, reason) = if !d.enabled {
                (
                    probe.map(|p| p.state).unwrap_or(ProbeState::Unavailable),
                    format!("{} 已安装，但尚未在 DevPulse 中启用", d.name),
                )
            } else if let Some(p) = probe {
                match p.state {
                    ProbeState::NotLoggedIn => (
                        ProbeState::NotLoggedIn,
                        p.error
                            .clone()
                            .unwrap_or_else(|| format!("{} 尚未登录，请先执行 {}", d.name, d.login_hint)),
                    ),
                    ProbeState::NotFound => (
                        ProbeState::NotFound,
                        p.error
                            .clone()
                            .unwrap_or_else(|| format!("未检测到 {}（{}）", d.name, d.install_hint)),
                    ),
                    ProbeState::Unavailable => (
                        ProbeState::Unavailable,
                        p.error
                            .clone()
                            .unwrap_or_else(|| format!("{} 连通或登录状态未确认，请先检测", d.name)),
                    ),
                    ProbeState::Ready => (ProbeState::Ready, String::new()),
                }
            } else {
                (
                    ProbeState::Unavailable,
                    format!("{} 登录状态未确认，请先检测", d.name),
                )
            };
            installed_unready.push(UnreadyAgentSummary {
                id: d.id.clone(),
                name: d.name.clone(),
                vendor: d.vendor.clone(),
                enabled: d.enabled,
                found: d.found,
                state,
                reason,
                install_hint: d.install_hint.clone(),
                login_hint: d.login_hint.clone(),
            });
        }
    }

    let ready_names: Vec<&str> = ready_agents.iter().map(|a| a.name.as_str()).collect();
    let ready_hint_suffix = if ready_names.is_empty() {
        String::new()
    } else {
        format!("（本机已就绪：{}）", ready_names.join("、"))
    };

    let recommended_agent = selected_norm
        .as_deref()
        .filter(|sid| ready_agents.iter().any(|r| r.id == *sid))
        .map(str::to_string)
        .or_else(|| ready_agents.first().map(|r| r.id.clone()));

    let (
        selected_ready,
        selected_name,
        selected_enabled,
        selected_found,
        selected_state,
        selected_reason,
        selected_install_hint,
        selected_login_hint,
        summary,
    ) = if let Some(ref sid) = selected_norm {
        let disc = discoveries.iter().find(|d| d.id == *sid);
        let spec = builtin_spec(sid);
        let name = disc
            .map(|d| d.name.clone())
            .or_else(|| spec.map(|s| s.name.to_string()))
            .unwrap_or_else(|| sid.clone());
        let install_hint = disc
            .map(|d| d.install_hint.clone())
            .or_else(|| spec.map(|s| s.install_hint.to_string()));
        let login_hint = disc
            .map(|d| d.login_hint.clone())
            .or_else(|| spec.map(|s| s.login_hint.to_string()));
        let enabled = disc.is_some_and(|d| d.enabled);
        let found = disc.is_some_and(|d| d.found);
        let probe = probes.get(sid);

        if ready_agents.iter().any(|r| r.id == *sid) {
            (
                true,
                Some(name.clone()),
                true,
                true,
                Some(ProbeState::Ready),
                None,
                install_hint,
                login_hint,
                format!("{name} 已就绪"),
            )
        } else if !found {
            let reason = format!(
                "当前所选 {name} 尚未安装，请先安装或切换其他已就绪 Agent{ready_hint_suffix}"
            );
            (
                false,
                Some(name),
                enabled,
                false,
                Some(ProbeState::NotFound),
                Some(reason.clone()),
                install_hint,
                login_hint,
                reason,
            )
        } else if !enabled {
            let reason = format!(
                "当前所选 {name} 已安装但尚未在 DevPulse 中启用，请前往「设置 → Agent」启用{ready_hint_suffix}"
            );
            (
                false,
                Some(name),
                false,
                true,
                probe.map(|p| p.state).or(Some(ProbeState::Unavailable)),
                Some(reason.clone()),
                install_hint,
                login_hint,
                reason,
            )
        } else if let Some(p) = probe {
            let reason = match p.state {
                ProbeState::NotLoggedIn => format!(
                    "当前所选 {name} 尚未登录（{}），请先完成登录或切换其他已就绪 Agent{ready_hint_suffix}",
                    login_hint.as_deref().unwrap_or("请在终端登录")
                ),
                ProbeState::NotFound => format!(
                    "未检测到 {name}，请先安装或切换其他已就绪 Agent{ready_hint_suffix}"
                ),
                ProbeState::Unavailable => {
                    let detail = p
                        .error
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("连通或登录状态未确认");
                    format!("当前所选 {name} 暂未就绪：{detail}{ready_hint_suffix}")
                }
                ProbeState::Ready => format!("{name} 已就绪"),
            };
            (
                false,
                Some(name),
                true,
                true,
                Some(p.state),
                Some(reason.clone()),
                install_hint,
                login_hint,
                reason,
            )
        } else {
            let reason = format!(
                "当前所选 {name} 登录状态未确认，请先检测或切换其他已就绪 Agent{ready_hint_suffix}"
            );
            (
                false,
                Some(name),
                true,
                true,
                Some(ProbeState::Unavailable),
                Some(reason.clone()),
                install_hint,
                login_hint,
                reason,
            )
        }
    } else if !ready_agents.is_empty() {
        let sum = format!("请先选择执行 Agent（本机已就绪：{}）", ready_names.join("、"));
        (false, None, false, false, None, Some(sum.clone()), None, None, sum)
    } else if !installed_unready.is_empty() {
        let not_logged: Vec<&str> = installed_unready
            .iter()
            .filter(|a| a.enabled && a.state == ProbeState::NotLoggedIn)
            .map(|a| a.name.as_str())
            .collect();
        let disabled: Vec<&str> = installed_unready
            .iter()
            .filter(|a| !a.enabled)
            .map(|a| a.name.as_str())
            .collect();
        let sum = if !not_logged.is_empty() {
            format!(
                "已启用 {}，但尚未完成登录；请前往「设置 → Agent」完成登录后再派活。",
                not_logged.join("、")
            )
        } else if !disabled.is_empty() {
            format!(
                "本机已检测到 {}，但尚未启用；请前往「设置 → Agent」启用并确认登录。",
                disabled.join("、")
            )
        } else {
            let names: Vec<&str> = installed_unready.iter().map(|a| a.name.as_str()).collect();
            format!(
                "本机已安装 {}，但连通或登录状态尚未就绪；请前往「设置 → Agent」检测并完成登录。",
                names.join("、")
            )
        };
        (false, None, false, false, None, Some(sum.clone()), None, None, sum)
    } else {
        let sum = "本机暂未检测到已安装的 AI Agent，请前往「设置 → Agent」安装并登录任意 Agent（如 Codex、Claude Code、Gemini CLI、OpenCode 等）。".to_string();
        (false, None, false, false, None, Some(sum.clone()), None, None, sum)
    };

    AgentReadinessReport {
        selected_agent: selected_norm,
        selected_ready,
        selected_name,
        selected_enabled,
        selected_found,
        selected_state,
        selected_reason,
        selected_install_hint,
        selected_login_hint,
        ready_agents,
        installed_unready,
        recommended_agent,
        summary,
    }
}

pub const AGENT_PROBE_LOG_FILENAME: &str = "agent-probe.log";
const MAX_PROBE_LOG_BYTES: u64 = 1024 * 1024;
const KEEP_PROBE_LOG_BYTES: usize = 256 * 1024;

pub fn probe_logs_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("logs")
}

/// 将脱敏后的单次探活摘要与错误日志追加写入 `<data_dir>/logs/agent-probe.log`（超 1 MiB 自动截断保留尾部）。
pub fn append_probe_log(data_dir: &Path, probe: &AgentProbe) -> Option<String> {
    let dir = probe_logs_dir(data_dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    let path = dir.join(AGENT_PROBE_LOG_FILENAME);
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > MAX_PROBE_LOG_BYTES
        && let Ok(bytes) = std::fs::read(&path)
    {
        let start = bytes.len().saturating_sub(KEEP_PROBE_LOG_BYTES);
        let _ = std::fs::write(&path, &bytes[start..]);
    }

    let ts = devpulse_core::ids::now_ms();
    let mut entry = String::new();
    entry.push_str(&format!(
        "=== [{ts}] agent={} ({}) driver={:?} ok={} state={:?} elapsed_ms={} cold_relaxed={} ===\n",
        probe.id, probe.name, probe.driver, probe.ok, probe.state, probe.elapsed_ms, probe.cold_start_relaxed
    ));
    if let Some(ref bin) = probe.binary_path {
        entry.push_str(&format!("binary: {}\n", acp::sanitize_diagnostic_excerpt(bin)));
    }
    if let Some(ref ver) = probe.version {
        entry.push_str(&format!("version: {}\n", acp::sanitize_diagnostic_excerpt(ver)));
    }
    for st in &probe.stages {
        entry.push_str(&format!(
            "  stage [{}] {}: status={} elapsed_ms={:?} timeout_ms={:?} detail={}\n",
            st.id,
            st.label,
            st.status,
            st.elapsed_ms,
            st.timeout_ms,
            st.detail.as_deref().map(acp::sanitize_diagnostic_excerpt).unwrap_or_default()
        ));
    }
    if let Some(ref err) = probe.error {
        entry.push_str(&format!("error: {}\n", acp::sanitize_diagnostic_excerpt(err)));
    }
    if let Some(ref diag) = probe.diagnostics {
        if let Some(ref kind) = diag.root_cause_kind {
            entry.push_str(&format!("root_cause_kind: {kind}\n"));
        }
        if let Some(ref sum) = diag.root_cause_summary {
            entry.push_str(&format!("root_cause: {}\n", acp::sanitize_diagnostic_excerpt(sum)));
        }
        if let Some(ref lc) = diag.login_check {
            entry.push_str(&format!("login_check: [{}] {}\n", lc.status, acp::sanitize_diagnostic_excerpt(&lc.summary)));
        }
        if let Some(ref pc) = diag.proxy_check {
            entry.push_str(&format!(
                "proxy_check: source={} inherited={} http={:?} https={:?} all={:?} no_proxy={:?}\n",
                pc.source, pc.inherited_into_child, pc.http_proxy, pc.https_proxy, pc.all_proxy, pc.no_proxy
            ));
        }
        if let Some(ref ex) = diag.stderr_excerpt
            && !ex.trim().is_empty()
        {
            entry.push_str("--- stderr / log excerpt ---\n");
            entry.push_str(&acp::sanitize_diagnostic_excerpt(ex));
            entry.push('\n');
        }
    }
    entry.push('\n');

    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(entry.as_bytes());
    }
    Some(crate::storage::display_path(&path))
}

/// 读取 `<data_dir>/logs/agent-probe.log` 尾部脱敏文本（供前端日志入口展示）。
pub fn read_probe_log_tail(data_dir: &Path, max_bytes: usize) -> Result<(String, String), String> {
    let dir = probe_logs_dir(data_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建日志目录：{e}"))?;
    let path = dir.join(AGENT_PROBE_LOG_FILENAME);
    let display = crate::storage::display_path(&path);
    if !path.is_file() {
        return Ok((display, String::new()));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("读取探活日志失败：{e}"))?;
    let cap = max_bytes.clamp(1024, 64 * 1024);
    let slice = if bytes.len() > cap { &bytes[bytes.len() - cap..] } else { &bytes[..] };
    let text = String::from_utf8_lossy(slice).into_owned();
    Ok((display, text))
}

/// 读取已保存的 Agent 配置列表；首次使用未配置时返回空列表（不再默认启用 codex）。
pub fn load_configs(store: &Store) -> Vec<AgentConfig> {
    let saved: Option<Vec<AgentConfig>> = store
        .meta_get(CONFIG_META_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str(&raw).ok());
    match saved {
        Some(mut list) if !list.is_empty() => {
            // 同步内置元数据（vendor/builtin），不覆盖用户配置
            for item in &mut list {
                if let Some(spec) = builtin_spec(&item.id) {
                    item.builtin = true;
                    if item.vendor.is_empty() {
                        item.vendor = spec.vendor.to_string();
                    }
                    if item.name.trim().is_empty() {
                        item.name = spec.name.to_string();
                    }
                }
            }
            list
        }
        _ => Vec::new(),
    }
}

pub fn save_configs(store: &mut Store, list: &[AgentConfig]) -> Result<(), StoreError> {
    let raw = serde_json::to_string(list)?;
    store.meta_set(CONFIG_META_KEY, Some(&raw))
}

/// 校验并更新/新增一条 Agent 配置（内置可改参数与开关，自定义可新建或编辑）。
pub fn upsert_config(store: &mut Store, mut cfg: AgentConfig) -> Result<Vec<AgentConfig>, String> {
    cfg.id = cfg.id.trim().to_lowercase();
    if !valid_engine_id(&cfg.id) {
        return Err("Agent ID 需以小写字母或数字开头，仅允许小写字母、数字、-、_、:（最长 64 字符）".into());
    }
    cfg.name = cfg.name.trim().to_string();
    if cfg.name.is_empty() {
        return Err("Agent 名称不能为空".into());
    }
    cfg.command = cfg.command.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    cfg.default_model = cfg.default_model.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    cfg.default_effort = cfg.default_effort.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    cfg.args = cfg.args.into_iter().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    cfg.custom_models = cfg
        .custom_models
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    if let Some(spec) = builtin_spec(&cfg.id) {
        cfg.builtin = true;
        if cfg.vendor.trim().is_empty() {
            cfg.vendor = spec.vendor.to_string();
        }
    } else {
        cfg.builtin = false;
        if cfg.command.is_none() {
            return Err("自定义 Agent 必须填写 CLI 命令或可执行文件路径".into());
        }
        if cfg.vendor.trim().is_empty() {
            cfg.vendor = "自定义".into();
        }
    }

    let mut list = load_configs(store);
    if let Some(slot) = list.iter_mut().find(|x| x.id == cfg.id) {
        *slot = cfg;
    } else {
        list.push(cfg);
    }
    save_configs(store, &list).map_err(|e| e.to_string())?;
    Ok(list)
}

/// 切换某 Agent（内置或自定义）的启用状态。
pub fn set_enabled(store: &mut Store, id: &str, enabled: bool) -> Result<Vec<AgentConfig>, String> {
    let id = id.trim().to_lowercase();
    let mut list = load_configs(store);
    if let Some(slot) = list.iter_mut().find(|x| x.id == id) {
        slot.enabled = enabled;
    } else if let Some(spec) = builtin_spec(&id) {
        list.push(AgentConfig::from_builtin(spec, enabled));
    } else {
        return Err(format!("未知 Agent：{id}"));
    }
    save_configs(store, &list).map_err(|e| e.to_string())?;
    Ok(list)
}

/// 删除一条自定义 Agent（内置 Agent 仅停用，不可删除）。
pub fn remove_custom(store: &mut Store, id: &str) -> Result<Vec<AgentConfig>, String> {
    let id = id.trim().to_lowercase();
    if builtin_spec(&id).is_some() {
        return Err("内置 Agent 不可删除，请直接关闭启用开关".into());
    }
    let mut list = load_configs(store);
    let before = list.len();
    list.retain(|x| x.id != id);
    if list.len() == before {
        return Err(format!("未找到自定义 Agent：{id}"));
    }
    save_configs(store, &list).map_err(|e| e.to_string())?;
    Ok(list)
}

/// 枚举已启用标准插件（`[[contributes.agents]]`）贡献的 ACP Agent 配置（不写入 `meta["agent_configs"]`）。
pub fn plugin_contributed_configs(store: &Store) -> Vec<AgentConfig> {
    let Ok(records) = store.list_plugins() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for rec in records {
        if !rec.enabled || rec.security_flagged || rec.pending_permissions.is_some() {
            continue;
        }
        for ag in &rec.manifest.contributes.agents {
            if ag.driver != "acp" {
                continue;
            }
            let (command, args) = if !ag.command.trim().is_empty() {
                (Some(ag.command.trim().to_string()), ag.args.clone())
            } else if let Some(ref proc) = rec.manifest.permissions.process
                && let Ok((bin, proc_args)) = crate::plugins::supervisor::resolve_spawn_command(
                    std::path::Path::new(&rec.install_dir),
                    proc,
                )
            {
                (Some(bin.to_string_lossy().into_owned()), proc_args)
            } else {
                continue;
            };
            out.push(AgentConfig {
                id: format!("plugin:{}:{}", rec.slug, ag.id),
                name: ag.name.clone(),
                vendor: format!("插件 · {}", rec.author),
                builtin: false,
                enabled: true,
                driver: DriverKind::Acp,
                explorer_tier: Some(ExplorerTier::GuidedExplorer),
                command,
                args,
                default_model: None,
                default_effort: None,
                custom_models: Vec::new(),
            });
        }
    }
    out
}

/// 解析某个 Agent 的有效配置（优先已保存配置，其次已启用插件贡献的 ACP Agent，最后内置规格）。
pub fn resolve_config(store: &Store, id: &str) -> Option<AgentConfig> {
    let list = load_configs(store);
    if let Some(found) = list.into_iter().find(|x| x.id == id) {
        return Some(found);
    }
    let plugin_agents = plugin_contributed_configs(store);
    if let Some(found) = plugin_agents
        .into_iter()
        .find(|x| x.id == id || x.id.rsplit(':').next() == Some(id))
    {
        return Some(found);
    }
    builtin_spec(id).map(|spec| AgentConfig::from_builtin(spec, false))
}

/// 校验候选可执行文件是否与目标 Agent 身份匹配，防止泛化命令名（如 `cursor` 的 `"agent"`）
/// 在 Windows/macOS 上误命中其他厂商 CLI（如 `.grok/bin/agent.exe` 输出 `grok 1.0.106`）。
pub(crate) fn is_binary_compatible_with_agent(agent_id: &str, bin: &Path, version: Option<&str>) -> bool {
    let low_path = bin.to_string_lossy().to_ascii_lowercase();
    let stem = bin
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let low_ver = version.unwrap_or("").to_ascii_lowercase();
    if agent_id.eq_ignore_ascii_case("cursor") {
        // Homebrew 的 grok-build 会在 bin 目录放一个名为 agent 的软链，只看链接路径认不出来，需连同真实路径一起判断
        let real_path = std::fs::canonicalize(bin)
            .map(|p| p.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        let path_is_grok = [low_path.as_str(), real_path.as_str()].iter().any(|p| {
            p.split(['/', '\\'])
                .any(|seg| matches!(seg, ".grok" | "grok" | "grok-build"))
        });
        if path_is_grok {
            return false;
        }
        if stem == "agent" && (low_ver.contains("grok") || low_ver.contains("xai")) && !low_ver.contains("cursor") {
            return false;
        }
        if !low_ver.is_empty() && low_ver.starts_with("grok ") && !low_ver.contains("cursor") {
            return false;
        }
    }
    if agent_id.eq_ignore_ascii_case("claude") && is_claude_desktop_binary(bin) {
        return false;
    }
    true
}

/// 是否为 Claude 桌面应用的主程序（`Claude.app/Contents/MacOS/Claude`），它不是 Claude Code CLI。
/// CLI 同样可能打包成 `claude.app`，需要放行：桌面应用自带的位于 `claude-code/<版本>/` 下，
/// 官方安装脚本从 2.1.355 起放在 `~/.local/share/claude/versions/bundles/<版本>/` 下。
fn is_claude_desktop_binary(bin: &Path) -> bool {
    let is_desktop = |p: &Path| {
        let low = p.to_string_lossy().to_ascii_lowercase();
        low.ends_with("/claude.app/contents/macos/claude")
            && !low.split('/').any(|seg| seg == "claude-code")
            && !low.contains("/claude/versions/")
    };
    // 同时看真实路径，避免软链绕过
    is_desktop(bin) || std::fs::canonicalize(bin).is_ok_and(|p| is_desktop(&p))
}

/// Agent 未安装时的补充说明：只装了 Claude 桌面应用的 Mac 需要另装 Claude Code。
pub(crate) fn missing_note(agent_id: &str, found: bool) -> Option<String> {
    if found || !cfg!(target_os = "macos") || !agent_id.eq_ignore_ascii_case("claude") {
        return None;
    }
    let user_app = crate::env::home_dir().map(|h| h.join("Applications/Claude.app"));
    let has_desktop = Path::new("/Applications/Claude.app").is_dir() || user_app.is_some_and(|p| p.is_dir());
    has_desktop.then(|| "本机装的是 Claude 桌面应用，DevPulse 需要的是命令行工具 Claude Code，请另行安装，两者可以共存。".to_string())
}

/// 定位某个 Agent 的本机可执行文件（优先自定义覆盖路径，codex 走原生包穿透，其余扫 PATH + 常见安装目录）。
pub fn locate_binary(cfg: &AgentConfig) -> Option<PathBuf> {
    if cfg.driver == DriverKind::CodexAppServer && cfg.command.as_deref().is_none_or(|s| s.trim().is_empty()) {
        return codex::locate().map(|b| b.path);
    }
    if let Some(spec) = builtin_spec(&cfg.id) {
        // 自定义覆盖路径直接走原逻辑；内置扫描需逐候选校验厂商特征（防止 cursor 的 "agent" 误扫 .grok/bin/agent.exe）
        if cfg.command.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            return find_tool_with_extras(spec.binaries, spec.extra_home_paths, cfg.command.as_deref());
        }
        for name in spec.binaries {
            if let Some(found) = crate::env::find_tool(name)
                && is_binary_compatible_with_agent(&cfg.id, &found, None)
            {
                return Some(found);
            }
        }
        if let Some(home) = crate::env::home_dir() {
            for rel in spec.extra_home_paths {
                let cand = home.join(rel);
                if cand.is_file() && is_binary_compatible_with_agent(&cfg.id, &cand, None) {
                    return Some(cand);
                }
                #[cfg(windows)]
                for ext in [".exe", ".cmd", ".bat"] {
                    let cand_ext = home.join(format!("{rel}{ext}"));
                    if cand_ext.is_file() && is_binary_compatible_with_agent(&cfg.id, &cand_ext, None) {
                        return Some(cand_ext);
                    }
                }
            }
        }
        return None;
    }
    find_tool_with_extras(&[], &[], cfg.command.as_deref())
}

/// 并发扫描全部 21 个内置 Agent + 已配置的自定义 Agent（PATH + 登录 Shell PATH + 常见安装目录）。
pub async fn scan_all(configs: Vec<AgentConfig>) -> Vec<AgentDiscovery> {
    let cfg_map: HashMap<String, AgentConfig> = configs.iter().cloned().map(|c| (c.id.clone(), c)).collect();
    let mut ordered: Vec<(AgentConfig, &'static str, &'static str)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for spec in BUILTIN_AGENTS {
        seen.insert(spec.id.to_string());
        let cfg = cfg_map
            .get(spec.id)
            .cloned()
            .unwrap_or_else(|| AgentConfig::from_builtin(spec, false));
        ordered.push((cfg, spec.install_hint, spec.login_hint));
    }
    for cfg in configs {
        if !seen.contains(&cfg.id) {
            ordered.push((cfg, "自定义 CLI", "按该 CLI 自身文档完成登录"));
        }
    }

    let mut set = JoinSet::new();
    for (idx, (cfg, install_hint, login_hint)) in ordered.into_iter().enumerate() {
        set.spawn_blocking(move || {
            let mut bin = locate_binary(&cfg);
            let mut version = bin.as_deref().and_then(|p| read_cli_version(p, Duration::from_secs(4)));
            if let Some(ref p) = bin
                && !is_binary_compatible_with_agent(&cfg.id, p, version.as_deref())
            {
                bin = None;
                version = None;
            }
            let disc = AgentDiscovery {
                id: cfg.id.clone(),
                name: cfg.name.clone(),
                vendor: cfg.vendor.clone(),
                driver: cfg.driver,
                driver_label: cfg.driver.label().to_string(),
                explorer_tier: cfg.effective_explorer_tier(),
                builtin: cfg.builtin,
                enabled: cfg.enabled,
                found: bin.is_some(),
                note: missing_note(&cfg.id, bin.is_some()),
                binary_path: bin.map(|p| crate::storage::display_path(&p)),
                command: cfg.command.clone(),
                args: cfg.effective_args(),
                version,
                install_hint: install_hint.to_string(),
                login_hint: login_hint.to_string(),
                default_model: cfg.default_model.clone(),
                default_effort: cfg.default_effort.clone(),
                custom_models: cfg.custom_models.clone(),
            };
            (idx, disc)
        });
    }

    let mut results = Vec::new();
    while let Some(res) = set.join_next().await {
        if let Ok(item) = res {
            results.push(item);
        }
    }
    results.sort_by_key(|(idx, _)| *idx);
    results.into_iter().map(|(_, d)| d).collect()
}

/// 针对单个 Agent 执行带分阶段回调、可配置超时与日志落盘的深度连通性探活。
pub async fn probe_agent_with_options<F>(
    cfg: &AgentConfig,
    timeouts: acp::AcpTimeoutConfig,
    force_relax: bool,
    data_dir: Option<&Path>,
    mut on_stage: F,
) -> AgentProbe
where
    F: FnMut(acp::ProbeStageProgress) + Send,
{
    let mut out = probe_agent_inner(cfg, timeouts, force_relax, &mut on_stage).await;
    if out.ok {
        out.state = ProbeState::Ready;
    } else if !out.found {
        out.state = ProbeState::NotFound;
    } else if cfg.driver == DriverKind::Acp && out.state == ProbeState::Unavailable {
        // 保持 probe_acp_staged 已识别的 NotLoggedIn；其余再按错误文本兜底核验
        out.state = auth_failure_state(out.error.as_deref().unwrap_or_default());
    }
    if let Some(dir) = data_dir
        && let Some(log_path) = append_probe_log(dir, &out)
    {
        if let Some(ref mut diag) = out.diagnostics {
            diag.log_file_path = Some(log_path);
        } else {
            out.diagnostics = Some(acp::ProbeDiagnostics {
                log_file_path: Some(log_path),
                ..Default::default()
            });
        }
    }
    out
}

/// CLI 的登录查询以非零退出时，只有明确说未登录才算未登录；崩溃、断网等一律视为没探测成。
fn auth_failure_state(text: &str) -> ProbeState {
    let low = text.to_lowercase();
    let denied = [
        "not logged in",
        "not authenticated",
        "logged out",
        "未登录",
        "请先登录",
        "please log in",
        "please login",
        "please sign in",
        "authentication required",
        "auth_required",
        "no credentials",
        "unauthenticated",
        "invalid_grant",
        "token expired",
        "session expired",
        "\"loggedin\": false",
        "\"loggedin\":false",
        "（-32000）",
        "(-32000)",
    ];
    if denied.iter().any(|k| low.contains(k))
        || (low.contains("run") && low.contains(" login"))
        || (low.contains("missing") && low.contains("api key"))
    {
        ProbeState::NotLoggedIn
    } else {
        ProbeState::Unavailable
    }
}

/// 解析 `claude auth status` 输出（支持新版 JSON 与旧版纯文本），绝不暴露邮箱或组织 ID。
fn parse_claude_auth_status(exit_ok: bool, raw: &str) -> (ProbeState, Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed)
        && v.is_object()
    {
        let logged_in = v.get("loggedIn").and_then(|x| x.as_bool());
        if logged_in == Some(true) {
            let method = v.get("authMethod").and_then(|x| x.as_str()).unwrap_or("");
            let plan = v
                .get("subscriptionType")
                .or_else(|| v.get("planTier"))
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty());
            let summary = match (method, plan) {
                ("claude.ai", Some(p)) => format!("Claude.ai ({p})"),
                ("claude.ai", None) => "Claude.ai".into(),
                (m, Some(p)) if !m.is_empty() && m != "none" => format!("{m} ({p})"),
                (m, None) if !m.is_empty() && m != "none" => m.to_string(),
                _ => "已复用本机 Claude 登录".into(),
            };
            return (ProbeState::Ready, Some(summary), None);
        }
        if logged_in == Some(false) {
            return (
                ProbeState::NotLoggedIn,
                None,
                Some("Claude 未登录，请在终端执行 claude auth login 完成浏览器登录".into()),
            );
        }
    }
    if exit_ok {
        if auth_failure_state(trimmed) == ProbeState::NotLoggedIn {
            return (
                ProbeState::NotLoggedIn,
                None,
                Some("Claude 未登录，请在终端执行 claude auth login 完成浏览器登录".into()),
            );
        }
        let summary = first_clean_line(trimmed)
            .filter(|l| !l.starts_with('{') && !l.contains('@'))
            .or_else(|| Some("已复用本机 Claude 登录".into()));
        return (ProbeState::Ready, summary, None);
    }
    let low = trimmed.to_ascii_lowercase();
    if low.contains("unknown command") || low.contains("unrecognized") {
        return (ProbeState::Ready, Some("CLI 已就绪（旧版不支持 auth status，复用本机登录）".into()), None);
    }
    let st = auth_failure_state(trimmed);
    let err = match st {
        ProbeState::NotLoggedIn => Some("Claude 未登录，请在终端执行 claude auth login 完成浏览器登录".into()),
        _ => first_clean_line(trimmed)
            .filter(|l| !l.starts_with('{'))
            .or_else(|| Some("Claude 登录状态查询失败".into())),
    };
    (st, None, err)
}

/// 检查 `grok --help` 的 Commands 段是否声明了指定子命令（如 `whoami` / `about`），
/// 防止在无 `whoami` 子命令的旧版/Windows Grok（如 `1.0.106`）上把 `whoami` 当作首条 Prompt 启交互 TUI 导致卡死超时。
fn grok_help_supports_subcommand(help_text: &str, subcmd: &str) -> bool {
    let mut in_commands = false;
    for raw in help_text.lines() {
        let trimmed = raw.trim();
        let low = trimmed.to_ascii_lowercase();
        if low == "commands:" || low.starts_with("commands:") || low == "subcommands:" {
            in_commands = true;
            continue;
        }
        if in_commands {
            if trimmed.is_empty() {
                continue;
            }
            if !raw.starts_with(' ') && !raw.starts_with('\t') && trimmed.ends_with(':') {
                break;
            }
            if let Some(first) = trimmed.split_whitespace().next()
                && first.eq_ignore_ascii_case(subcmd)
            {
                return true;
            }
        }
    }
    false
}

/// 解析 `grok about` 输出：提取版本/订阅档位并脱敏邮箱。
fn parse_grok_about(exit_ok: bool, raw: &str) -> (ProbeState, Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if auth_failure_state(trimmed) == ProbeState::NotLoggedIn {
        return (
            ProbeState::NotLoggedIn,
            None,
            Some("Grok 未登录，请在终端执行 grok login 完成登录".into()),
        );
    }
    if exit_ok && !trimmed.is_empty() {
        let tier = trimmed.lines().find_map(|line| {
            let low = line.trim().to_ascii_lowercase();
            if low.starts_with("subscription tier") {
                line.split_whitespace().last().map(str::to_string)
            } else {
                None
            }
        });
        let has_user = trimmed.lines().any(|line| {
            let low = line.trim().to_ascii_lowercase();
            (low.starts_with("user email") || low.starts_with("account"))
                && !low.contains("not logged")
                && !low.contains("none")
                && !low.contains("unavailable")
        });
        let summary = match (has_user, tier) {
            (true, Some(t)) => format!("已复用本机 Grok 登录（{t}）"),
            (true, None) => "已复用本机 Grok 登录".into(),
            (false, _) => "CLI 已就绪（复用本机 Grok 登录）".into(),
        };
        return (ProbeState::Ready, Some(summary), None);
    }
    let st = auth_failure_state(trimmed);
    let err = first_clean_line(trimmed).or_else(|| Some("Grok 环境状态查询失败".into()));
    (st, None, err)
}

/// 解析 `grok whoami` 输出：未登录时实测返回退出码 0 + `Not logged in`，必须按正文严格拦截并脱敏邮箱。
fn parse_grok_whoami(exit_ok: bool, raw: &str) -> (ProbeState, Option<String>, Option<String>) {
    let trimmed = raw.trim();
    if auth_failure_state(trimmed) == ProbeState::NotLoggedIn {
        return (
            ProbeState::NotLoggedIn,
            None,
            Some("Grok 未登录，请在终端执行 grok login 完成登录".into()),
        );
    }
    if exit_ok && !trimmed.is_empty() {
        let low = trimmed.to_ascii_lowercase();
        let summary = if low.contains("cursor.com") {
            "已登录本机 Grok（Cursor / xAI）".into()
        } else {
            "已复用本机 Grok 登录".into()
        };
        return (ProbeState::Ready, Some(summary), None);
    }
    let st = auth_failure_state(trimmed);
    let err = first_clean_line(trimmed).or_else(|| Some("Grok 登录状态查询失败".into()));
    (st, None, err)
}

/// 只读提取 `~/.claude/settings.json` 中的 `model` 默认值（零凭据读取，不读 env/apiKeyHelper）。
fn read_claude_configured_model() -> Option<String> {
    let base = std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::env::home_dir().map(|h| h.join(".claude")))?;
    let path = base.join("settings.json");
    let raw = std::fs::read_to_string(path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    v.get("model")
        .and_then(|m| m.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(str::to_string)
}

async fn probe_agent_inner<F>(
    cfg: &AgentConfig,
    timeouts: acp::AcpTimeoutConfig,
    force_relax: bool,
    on_stage: &mut F,
) -> AgentProbe
where
    F: FnMut(acp::ProbeStageProgress) + Send,
{
    let started = Instant::now();
    let login_hint = builtin_spec(&cfg.id)
        .map(|s| s.login_hint)
        .unwrap_or("按该 CLI 文档完成登录");
    let install_hint = builtin_spec(&cfg.id)
        .map(|s| s.install_hint)
        .unwrap_or("请检查命令路径是否正确");
    let mut out = AgentProbe {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        driver: cfg.driver,
        ..Default::default()
    };

    if cfg.driver == DriverKind::CodexAppServer && cfg.command.is_none() {
        let mut stages = vec![
            acp::ProbeStageResult {
                id: "spawn".into(),
                label: "进程启动".into(),
                status: "running".into(),
                elapsed_ms: None,
                timeout_ms: None,
                detail: Some("正在定位并启动 codex app-server…".into()),
            },
            acp::ProbeStageResult {
                id: "handshake".into(),
                label: "协议握手".into(),
                status: "pending".into(),
                elapsed_ms: None,
                timeout_ms: Some(40_000),
                detail: None,
            },
            acp::ProbeStageResult {
                id: "account".into(),
                label: "账号校验".into(),
                status: "pending".into(),
                elapsed_ms: None,
                timeout_ms: Some(20_000),
                detail: None,
            },
        ];
        on_stage(acp::ProbeStageProgress {
            agent_id: cfg.id.clone(),
            current_stage_id: "spawn".into(),
            current_stage_label: "进程启动".into(),
            status: "running".into(),
            stages: stages.clone(),
            elapsed_ms: 0,
            cold_start_relaxed: false,
        });
        let p = codex::probe().await;
        let (_, proxy_check) = tokio::task::spawn_blocking(crate::env::resolve_proxy_env_overrides)
            .await
            .unwrap_or_default();
        out.found = p.found;
        out.ok = p.found && p.app_server_ok && p.logged_in;
        out.state = p.state;
        out.binary_path = p.binary_path;
        out.version = p.version;
        out.account_summary = match (p.account_type.as_deref(), p.plan_type.as_deref()) {
            (Some("chatgpt"), Some(plan)) => Some(format!("ChatGPT {plan}")),
            (Some("chatgpt"), None) => Some("ChatGPT".into()),
            (Some(t), _) if t != "none" => Some(t.to_string()),
            _ => None,
        };
        out.protocol_info = if p.app_server_ok { Some("codex app-server JSON-RPC".into()) } else { None };
        out.error = p.error;
        out.elapsed_ms = p.elapsed_ms;

        if !p.found {
            stages[0].status = "failed".into();
            stages[0].elapsed_ms = Some(p.elapsed_ms);
            stages[0].detail = out.error.clone();
            stages[1].status = "skipped".into();
            stages[2].status = "skipped".into();
            out.failed_stage = Some("spawn".into());
        } else if !p.app_server_ok {
            stages[0].status = "ok".into();
            stages[1].status = "failed".into();
            stages[1].elapsed_ms = Some(p.elapsed_ms);
            stages[1].detail = out.error.clone();
            stages[2].status = "skipped".into();
            out.failed_stage = Some("handshake".into());
        } else if !p.logged_in {
            stages[0].status = "ok".into();
            stages[1].status = "ok".into();
            stages[2].status = "failed".into();
            stages[2].elapsed_ms = Some(p.elapsed_ms);
            stages[2].detail = Some("未登录".into());
            out.failed_stage = Some("account".into());
        } else {
            stages[0].status = "ok".into();
            stages[1].status = "ok".into();
            stages[2].status = "ok".into();
            stages[2].elapsed_ms = Some(p.elapsed_ms);
            stages[2].detail = out.account_summary.clone();
        }
        out.stages = stages.clone();
        out.diagnostics = Some(acp::ProbeDiagnostics {
            root_cause_kind: if out.ok {
                None
            } else if !p.found {
                Some("binary_missing".into())
            } else if p.state == ProbeState::NotLoggedIn {
                Some("auth_required".into())
            } else {
                Some("unknown".into())
            },
            root_cause_summary: out.error.clone(),
            terminal_command: Some("codex --version && codex login".into()),
            login_check: Some(acp::LoginCheckStatus {
                status: if p.logged_in {
                    "logged_in".into()
                } else if p.state == ProbeState::NotLoggedIn {
                    "not_logged_in".into()
                } else {
                    "unknown".into()
                },
                summary: out
                    .account_summary
                    .clone()
                    .unwrap_or_else(|| if p.state == ProbeState::NotLoggedIn { "Codex 未登录".into() } else { "登录状态未确认".into() }),
                command: Some("codex login".into()),
            }),
            proxy_check: Some(proxy_check),
            stderr_excerpt: None,
            log_file_path: None,
            suggestions: if out.ok {
                Vec::new()
            } else {
                vec!["在终端运行 `codex --version` 与 `codex login` 确认 CLI 与账号状态".into()]
            },
        });
        on_stage(acp::ProbeStageProgress {
            agent_id: cfg.id.clone(),
            current_stage_id: out.failed_stage.clone().unwrap_or_else(|| "account".into()),
            current_stage_label: if out.ok { "账号校验".into() } else { "检测失败".into() },
            status: if out.ok { "ok".into() } else { "failed".into() },
            stages,
            elapsed_ms: out.elapsed_ms,
            cold_start_relaxed: false,
        });
        return out;
    }

    let cfg_clone = cfg.clone();
    let bin = tokio::task::spawn_blocking(move || locate_binary(&cfg_clone))
        .await
        .ok()
        .flatten();
    let Some(bin) = bin else {
        let (_, proxy_check) = tokio::task::spawn_blocking(crate::env::resolve_proxy_env_overrides)
            .await
            .unwrap_or_default();
        out.error = Some(format!("未在 PATH 或常见安装目录中找到 {}（{}）", cfg.name, install_hint));
        out.elapsed_ms = started.elapsed().as_millis() as u64;
        out.failed_stage = Some("spawn".into());
        out.stages = vec![
            acp::ProbeStageResult {
                id: "spawn".into(),
                label: "进程启动".into(),
                status: "failed".into(),
                elapsed_ms: Some(out.elapsed_ms),
                timeout_ms: None,
                detail: out.error.clone(),
            },
            acp::ProbeStageResult {
                id: "handshake".into(),
                label: if cfg.driver == DriverKind::Acp { "ACP 握手".into() } else { "版本检测".into() },
                status: "skipped".into(),
                elapsed_ms: None,
                timeout_ms: None,
                detail: None,
            },
            acp::ProbeStageResult {
                id: if cfg.driver == DriverKind::Acp { "session_new".into() } else { "auth".into() },
                label: if cfg.driver == DriverKind::Acp { "session/new".into() } else { "登录校验".into() },
                status: "skipped".into(),
                elapsed_ms: None,
                timeout_ms: None,
                detail: None,
            },
        ];
        out.diagnostics = Some(acp::ProbeDiagnostics {
            root_cause_kind: Some("binary_missing".into()),
            root_cause_summary: out.error.clone(),
            terminal_command: Some(install_hint.to_string()),
            login_check: None,
            proxy_check: Some(proxy_check),
            stderr_excerpt: None,
            log_file_path: None,
            suggestions: vec![
                format!("按安装指引安装 {}：{}", cfg.name, install_hint),
                "若已安装但未在默认 PATH 中，请前往「设置 → Agent → 配置」手动指定可执行文件路径".into(),
            ],
        });
        return out;
    };
    out.found = true;
    out.binary_path = Some(crate::storage::display_path(&bin));
    let bin_for_ver = bin.clone();
    out.version = tokio::task::spawn_blocking(move || read_cli_version(&bin_for_ver, Duration::from_secs(6)))
        .await
        .ok()
        .flatten();

    match cfg.driver {
        DriverKind::ExternalBot => {},
        DriverKind::CodexAppServer => {
            // 自定义路径 codex：补齐 account/read 校验，避免未登录时误报就绪
            let bin_struct = codex::CodexBinary { path: bin, native: true, extra_path: vec![], env: proxy::env_for(&cfg.id) };
            let fut = async {
                let (srv, _init, _rx) = crate::appserver::AppServer::spawn(&bin_struct, None).await?;
                let acct = srv
                    .request_timeout("account/read", serde_json::json!({"refreshToken": false}), Duration::from_secs(20))
                    .await;
                srv.shutdown().await;
                acct
            };
            match tokio::time::timeout(Duration::from_secs(40), fut).await {
                Ok(Ok(account)) => {
                    out.protocol_info = Some("codex app-server JSON-RPC".into());
                    let requires = account.get("requiresOpenaiAuth").and_then(|x| x.as_bool());
                    if let Some(a) = account.get("account").filter(|a| !a.is_null()) {
                        out.ok = true;
                        out.state = ProbeState::Ready;
                        let ty = a.get("type").and_then(|x| x.as_str());
                        let plan = a.get("planType").and_then(|x| x.as_str());
                        out.account_summary = match (ty, plan) {
                            (Some("chatgpt"), Some(p)) => Some(format!("ChatGPT {p}")),
                            (Some("chatgpt"), None) => Some("ChatGPT".into()),
                            (Some(t), _) if t != "none" => Some(t.to_string()),
                            _ => None,
                        };
                    } else if requires == Some(false) {
                        out.ok = true;
                        out.state = ProbeState::Ready;
                        out.account_summary = Some("自定义 Provider（免 OpenAI 登录）".into());
                    } else {
                        out.ok = false;
                        out.state = ProbeState::NotLoggedIn;
                        out.error = Some("Codex 未登录，请在终端执行 codex login".into());
                    }
                }
                Ok(Err(e)) => {
                    out.state = ProbeState::Unavailable;
                    out.error = Some(e.to_string());
                }
                Err(_) => {
                    out.state = ProbeState::Unavailable;
                    out.error = Some("codex app-server 探活超时".into());
                }
            }
        }
        DriverKind::ClaudeStream => {
            out.protocol_info = Some("Claude Code stream-json".into());
            let (_, proxy_check) = tokio::task::spawn_blocking(crate::env::resolve_proxy_env_overrides)
                .await
                .unwrap_or_default();
            let bin_auth = bin.clone();
            let auth_out = tokio::task::spawn_blocking(move || run_short_cli(&bin_auth, &["auth", "status"], Duration::from_secs(8)))
                .await
                .ok()
                .flatten();
            if let Some((ok, text)) = auth_out {
                let (st, summary, err) = parse_claude_auth_status(ok, &text);
                out.state = st;
                out.ok = st == ProbeState::Ready;
                out.account_summary = summary;
                out.error = err;
            } else {
                out.ok = false;
                out.state = ProbeState::Unavailable;
                out.error = Some("claude auth status 探活超时（请检查代理或先在终端运行 claude 确认无首次欢迎提示）".into());
            }
            out.stages = vec![
                acp::ProbeStageResult {
                    id: "spawn".into(),
                    label: "进程启动".into(),
                    status: "ok".into(),
                    elapsed_ms: None,
                    timeout_ms: None,
                    detail: out.version.clone(),
                },
                acp::ProbeStageResult {
                    id: "auth".into(),
                    label: "登录校验".into(),
                    status: if out.ok { "ok".into() } else { "failed".into() },
                    elapsed_ms: Some(started.elapsed().as_millis() as u64),
                    timeout_ms: Some(8000),
                    detail: if out.ok { out.account_summary.clone() } else { out.error.clone() },
                },
            ];
            if !out.ok {
                out.failed_stage = Some("auth".into());
            }
            out.diagnostics = Some(acp::ProbeDiagnostics {
                root_cause_kind: if out.ok {
                    None
                } else if out.state == ProbeState::NotLoggedIn {
                    Some("auth_required".into())
                } else {
                    Some("unknown".into())
                },
                root_cause_summary: out.error.clone(),
                terminal_command: Some("claude auth status".into()),
                login_check: Some(acp::LoginCheckStatus {
                    status: if out.ok { "logged_in".into() } else if out.state == ProbeState::NotLoggedIn { "not_logged_in".into() } else { "unknown".into() },
                    summary: out.account_summary.clone().or_else(|| out.error.clone()).unwrap_or_default(),
                    command: Some("claude auth login".into()),
                }),
                proxy_check: Some(proxy_check),
                stderr_excerpt: None,
                log_file_path: None,
                suggestions: if out.ok { Vec::new() } else { vec!["在终端运行 `claude auth login` 完成浏览器登录与首次目录信任".into()] },
            });
        }
        DriverKind::GrokStream => {
            out.protocol_info = Some("Grok stream-json".into());
            let (_, proxy_check) = tokio::task::spawn_blocking(crate::env::resolve_proxy_env_overrides)
                .await
                .unwrap_or_default();
            // 先查 `grok --help` 确认是否支持 `whoami` / `about` 子命令：
            // Windows Grok 1.0.106 无 `whoami` 子命令，直接执行 `grok whoami` 会把 "whoami" 当首条 Prompt 拉起交互 TUI 并 8s 卡死超时。
            let bin_help = bin.clone();
            let help_res = tokio::task::spawn_blocking(move || run_short_cli(&bin_help, &["--help"], Duration::from_secs(4)))
                .await
                .ok()
                .flatten();
            let help_text = help_res.as_ref().map(|(_, t)| t.as_str()).unwrap_or("");
            let has_whoami = grok_help_supports_subcommand(help_text, "whoami");
            let has_about = grok_help_supports_subcommand(help_text, "about");
            let mut probe_cmd_label = "grok --version";

            if has_whoami {
                probe_cmd_label = "grok whoami";
                let bin_who = bin.clone();
                let proxy_env = proxy::env_for(&cfg.id);
                let who = tokio::task::spawn_blocking(move || run_short_cli_env(&bin_who, &["whoami"], Duration::from_secs(6), &proxy_env))
                    .await
                    .ok()
                    .flatten();
                if let Some((ok, text)) = who {
                    let (st, summary, err) = parse_grok_whoami(ok, &text);
                    out.state = st;
                    out.ok = st == ProbeState::Ready;
                    out.account_summary = summary;
                    out.error = err;
                } else {
                    out.ok = false;
                    out.state = ProbeState::Unavailable;
                    out.error = Some("grok whoami 探活超时（请检查网络代理或先在终端运行 grok）".into());
                }
            } else if has_about {
                probe_cmd_label = "grok about";
                let bin_about = bin.clone();
                let proxy_env = proxy::env_for(&cfg.id);
                let about = tokio::task::spawn_blocking(move || run_short_cli_env(&bin_about, &["about"], Duration::from_secs(6), &proxy_env))
                    .await
                    .ok()
                    .flatten();
                if let Some((ok, text)) = about {
                    let (st, summary, err) = parse_grok_about(ok, &text);
                    out.state = st;
                    out.ok = st == ProbeState::Ready;
                    out.account_summary = summary;
                    out.error = err;
                } else {
                    out.ok = false;
                    out.state = ProbeState::Unavailable;
                    out.error = Some("grok about 探活超时（请检查本机 Grok CLI 状态）".into());
                }
            } else {
                // 不含 `whoami` / `about` 的 Grok CLI（如 Windows 1.0.106）：验证可执行与 `--version` 正常即标记就绪，绝不启动交互 TUI。
                if out.version.is_some() || help_res.as_ref().is_some_and(|(ok, _)| *ok) {
                    out.state = ProbeState::Ready;
                    out.ok = true;
                    out.account_summary = Some("CLI 已就绪（复用本机 Grok 登录；当前版本无独立登录查询子命令）".into());
                    out.error = None;
                } else {
                    out.ok = false;
                    out.state = ProbeState::Unavailable;
                    out.error = Some("无法读取 Grok CLI 版本与帮助信息，请在终端运行 `grok --version` 排查".into());
                }
            }
            out.stages = vec![
                acp::ProbeStageResult {
                    id: "spawn".into(),
                    label: "进程启动".into(),
                    status: "ok".into(),
                    elapsed_ms: None,
                    timeout_ms: None,
                    detail: out.version.clone(),
                },
                acp::ProbeStageResult {
                    id: "auth".into(),
                    label: "登录校验".into(),
                    status: if out.ok { "ok".into() } else { "failed".into() },
                    elapsed_ms: Some(started.elapsed().as_millis() as u64),
                    timeout_ms: Some(6000),
                    detail: if out.ok { out.account_summary.clone() } else { out.error.clone() },
                },
            ];
            if !out.ok {
                out.failed_stage = Some("auth".into());
            }
            out.diagnostics = Some(acp::ProbeDiagnostics {
                root_cause_kind: if out.ok {
                    None
                } else if out.state == ProbeState::NotLoggedIn {
                    Some("auth_required".into())
                } else {
                    Some("unknown".into())
                },
                root_cause_summary: out.error.clone(),
                terminal_command: Some(probe_cmd_label.into()),
                login_check: Some(acp::LoginCheckStatus {
                    status: if out.ok { "logged_in".into() } else if out.state == ProbeState::NotLoggedIn { "not_logged_in".into() } else { "unknown".into() },
                    summary: out.account_summary.clone().or_else(|| out.error.clone()).unwrap_or_default(),
                    command: Some("grok login".into()),
                }),
                proxy_check: Some(proxy_check),
                stderr_excerpt: None,
                log_file_path: None,
                suggestions: if out.ok { Vec::new() } else { vec!["在终端运行 `grok login` 完成登录".into()] },
            });
        }
        DriverKind::Acp => {
            let args = cfg.effective_args();
            let resolved = timeouts.resolve(&cfg.id, force_relax);
            let workdir = std::env::temp_dir();
            let res = acp::probe_acp_staged(
                &cfg.id,
                &cfg.name,
                &bin,
                &args,
                &workdir,
                login_hint,
                &resolved,
                |ev| on_stage(ev),
            )
            .await;
            out.ok = res.ok;
            out.state = res.state;
            out.protocol_info = res.protocol_info;
            out.account_summary = res.account_summary;
            out.capabilities = res.capabilities;
            out.error = res.error;
            out.failed_stage = res.failed_stage;
            out.stages = res.stages;
            out.cold_start_relaxed = res.cold_start_relaxed;
            out.init_timeout_ms = Some(res.init_timeout_ms);
            out.session_new_timeout_ms = Some(res.session_new_timeout_ms);
            out.diagnostics = Some(res.diagnostics);
        }
    }

    out.elapsed_ms = started.elapsed().as_millis() as u64;
    out
}

/// 使用可配置 ACP 超时参数获取指定 Agent 的可用模型列表。
pub async fn list_models_for_agent_with_timeouts(
    cfg: &AgentConfig,
    cwd: Option<&Path>,
    timeouts: acp::AcpTimeoutConfig,
) -> Result<Vec<ModelInfo>, String> {
    let mut models: Vec<ModelInfo> = Vec::new();
    let cfg_clone = cfg.clone();
    let bin = tokio::task::spawn_blocking(move || locate_binary(&cfg_clone))
        .await
        .ok()
        .flatten();

    match cfg.driver {
        DriverKind::ExternalBot => {},
        DriverKind::Acp => {
            if let Some(ref b) = bin {
                let args = cfg.effective_args();
                let workdir = cwd.map(Path::to_path_buf).unwrap_or_else(std::env::temp_dir);
                let resolved = timeouts.resolve(&cfg.id, false);
                if let Ok(live) = acp::list_models(b, &args, &workdir, resolved, &cfg.id).await
                    && !live.is_empty()
                {
                    models = live;
                }
                // opencode 回退：`opencode models`
                if models.is_empty() && cfg.id == "opencode" {
                    let b2 = b.clone();
                    let proxy_env = proxy::env_for(&cfg.id);
                    if let Ok(Some((true, out))) =
                        tokio::task::spawn_blocking(move || run_short_cli_env(&b2, &["models"], Duration::from_secs(6), &proxy_env)).await
                    {
                        models = parse_plain_model_lines(&out);
                    }
                }
            }
        }
        DriverKind::GrokStream => {
            if let Some(ref b) = bin {
                let b2 = b.clone();
                let proxy_env = proxy::env_for(&cfg.id);
                if let Ok(Some((true, out))) =
                    tokio::task::spawn_blocking(move || run_short_cli_env(&b2, &["models"], Duration::from_secs(6), &proxy_env)).await
                {
                    models = parse_grok_models(&out);
                }
            }
        }
        DriverKind::ClaudeStream | DriverKind::CodexAppServer => {}
    }

    // 若动态获取为空，使用内置模型目录
    if models.is_empty()
        && let Some(spec) = builtin_spec(&cfg.id)
    {
        models = spec
            .default_models
            .iter()
            .map(|m| ModelInfo {
                id: m.id.to_string(),
                name: m.name.to_string(),
                description: m.description.to_string(),
                efforts: m
                    .efforts
                    .iter()
                    .map(|e| Effort { id: e.to_string(), description: String::new() })
                    .collect(),
                default_effort: m.default_effort.map(str::to_string),
                images: m.images,
                is_default: m.is_default,
            })
            .collect();
    }

    // Claude Code：只读合入 ~/.claude/settings.json 中用户配置的默认模型（零凭据）
    if cfg.driver == DriverKind::ClaudeStream
        && let Some(configured) = read_claude_configured_model()
    {
        if !models.iter().any(|m| m.id == configured) {
            models.insert(
                0,
                ModelInfo {
                    id: configured.clone(),
                    name: format!("{configured}（来自 Claude 配置）"),
                    description: "本机 ~/.claude/settings.json 当前默认模型".into(),
                    efforts: CLAUDE_EFFORTS
                        .iter()
                        .map(|e| Effort { id: (*e).to_string(), description: String::new() })
                        .collect(),
                    default_effort: Some("medium".into()),
                    images: true,
                    is_default: true,
                },
            );
        }
        for m in &mut models {
            m.is_default = m.id == configured;
        }
    }

    // 合并用户在设置页填写的自定义模型
    for cm in &cfg.custom_models {
        if !models.iter().any(|m| m.id == *cm) {
            models.push(ModelInfo {
                id: cm.clone(),
                name: cm.clone(),
                description: "自定义模型".into(),
                efforts: Vec::new(),
                default_effort: None,
                images: true,
                is_default: models.is_empty(),
            });
        }
    }

    // 应用用户配置的默认模型/强度
    if let Some(ref def_m) = cfg.default_model {
        if !models.iter().any(|m| m.id == *def_m) {
            models.push(ModelInfo {
                id: def_m.clone(),
                name: def_m.clone(),
                description: "来自 Agent 默认配置".into(),
                efforts: Vec::new(),
                default_effort: cfg.default_effort.clone(),
                images: true,
                is_default: true,
            });
        }
        for m in &mut models {
            m.is_default = m.id == *def_m;
            if m.is_default
                && let Some(ref e) = cfg.default_effort
            {
                m.default_effort = Some(e.clone());
            }
        }
    }

    Ok(models)
}

pub fn parse_grok_models(raw: &str) -> Vec<ModelInfo> {
    if auth_failure_state(raw) == ProbeState::NotLoggedIn {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut default_id: Option<String> = None;
    for line in raw.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Default model:") {
            let id = rest.trim();
            if !id.is_empty() && !id.eq_ignore_ascii_case("default") {
                default_id = Some(id.to_string());
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("* ").or_else(|| trimmed.strip_prefix("- ")) {
            let is_def = rest.contains("(default)");
            let id = rest.split_whitespace().next().unwrap_or("").trim();
            if !id.is_empty() && !id.eq_ignore_ascii_case("default") && !out.iter().any(|m: &ModelInfo| m.id == id) {
                out.push(ModelInfo {
                    id: id.to_string(),
                    name: id.to_string(),
                    description: if is_def { "Grok 默认模型".into() } else { "Grok CLI 可用模型".into() },
                    efforts: GROK_EFFORTS
                        .iter()
                        .map(|e| Effort { id: e.to_string(), description: String::new() })
                        .collect(),
                    default_effort: Some("medium".into()),
                    images: true,
                    is_default: is_def,
                });
            }
        }
    }
    if let Some(def) = default_id {
        for m in &mut out {
            m.is_default = m.id == def;
        }
    }
    out
}

fn parse_plain_model_lines(raw: &str) -> Vec<ModelInfo> {
    let mut out = Vec::new();
    for line in raw.lines() {
        let id = line.trim();
        if id.is_empty() || id.contains(' ') || id.starts_with("Usage") || id.starts_with("Error") {
            continue;
        }
        if !out.iter().any(|m: &ModelInfo| m.id == id) {
            out.push(ModelInfo {
                id: id.to_string(),
                name: id.to_string(),
                description: "CLI 可用模型".into(),
                efforts: Vec::new(),
                default_effort: None,
                images: true,
                is_default: out.is_empty(),
            });
        }
    }
    out
}

fn first_clean_line(raw: &str) -> Option<String> {
    raw.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|s| s.chars().take(120).collect())
}

pub(crate) fn read_cli_version(bin: &Path, timeout: Duration) -> Option<String> {
    let (ok, text) = run_short_cli(bin, &["--version"], timeout)?;
    if !ok && text.trim().is_empty() {
        return None;
    }
    first_clean_line(&text)
}

pub(crate) fn run_short_cli(bin: &Path, args: &[&str], timeout: Duration) -> Option<(bool, String)> {
    run_short_cli_env(bin, args, timeout, &[])
}

/// 同 [`run_short_cli`]，附加子进程环境变量（单 Agent 代理）。
pub(crate) fn run_short_cli_env(bin: &Path, args: &[&str], timeout: Duration, env: &[(String, String)]) -> Option<(bool, String)> {
    let mut cmd = std::process::Command::new(bin);
    cmd.args(args)
        .env("PATH", tool_path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    apply_agent_proxy_env_std(&mut cmd);
    cmd.envs(env.iter().map(|(k, v)| (k, v)));
    quiet_std(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let text = if !stdout.is_empty() { stdout } else { stderr };
    Some((out.status.success(), text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_failure_is_logged_out_only_when_cli_says_so() {
        for t in ["Not logged in", "{\n  \"loggedIn\": false\n}", "Please run `grok login`", "未登录"] {
            assert_eq!(auth_failure_state(t), ProbeState::NotLoggedIn, "{t}");
        }
        for t in ["", "connect ETIMEDOUT", "Segmentation fault", "ACP 启动超时"] {
            assert_eq!(auth_failure_state(t), ProbeState::Unavailable, "{t}");
        }
    }

    #[test]
    fn registry_has_21_unique_builtins() {
        assert_eq!(BUILTIN_AGENTS.len(), 21);
        let ids: HashSet<&str> = BUILTIN_AGENTS.iter().map(|a| a.id).collect();
        assert_eq!(ids.len(), 21);
        for required in ["codex", "claude", "antigravity", "gemini", "grok", "opencode", "cursor", "copilot", "goose", "deepseek"] {
            assert!(builtin_spec(required).is_some(), "missing builtin {required}");
        }
        assert_eq!(builtin_spec("codex").unwrap().driver, DriverKind::CodexAppServer);
        assert_eq!(builtin_spec("claude").unwrap().driver, DriverKind::ClaudeStream);
        assert_eq!(builtin_spec("antigravity").unwrap().driver, DriverKind::Acp);
        assert_eq!(builtin_spec("opencode").unwrap().driver, DriverKind::Acp);
    }

    #[test]
    fn config_crud_and_defaults_work() {
        let mut store = Store::open_in_memory().unwrap();
        let initial = load_configs(&store);
        assert!(initial.is_empty(), "首次使用不应默认启用任何 Agent");

        // 启用内置 claude 与 antigravity
        let list = set_enabled(&mut store, "claude", true).unwrap();
        assert!(list.iter().any(|a| a.id == "claude" && a.enabled));
        let list = set_enabled(&mut store, "antigravity", true).unwrap();
        assert!(list.iter().any(|a| a.id == "antigravity" && a.enabled));

        // 添加自定义 ACP Agent
        let custom = AgentConfig {
            id: "my-acp".into(),
            name: "My Custom ACP".into(),
            vendor: "Team".into(),
            builtin: false,
            enabled: true,
            driver: DriverKind::Acp,
            explorer_tier: None,
            command: Some("/usr/local/bin/my-agent".into()),
            args: vec!["acp".into()],
            default_model: Some("team-model-1".into()),
            default_effort: None,
            custom_models: vec!["team-model-1".into(), "team-model-2".into()],
        };
        let list = upsert_config(&mut store, custom).unwrap();
        assert!(list.iter().any(|a| a.id == "my-acp" && !a.builtin));

        // 内置不可删除，自定义可删除
        assert!(remove_custom(&mut store, "claude").is_err());
        let list = remove_custom(&mut store, "my-acp").unwrap();
        assert!(!list.iter().any(|a| a.id == "my-acp"));
    }

    #[test]
    fn claude_auth_status_parses_json_without_leaking_email_or_brace() {
        let ok_json = r#"{
  "loggedIn": true,
  "authMethod": "claude.ai",
  "email": "secret@example.com",
  "subscriptionType": "pro"
}"#;
        let (st, summary, err) = parse_claude_auth_status(true, ok_json);
        assert_eq!(st, ProbeState::Ready);
        assert_eq!(summary.as_deref(), Some("Claude.ai (pro)"));
        assert!(err.is_none());
        assert!(!summary.unwrap().contains("secret@example.com"));

        let out_json = r#"{"loggedIn": false, "authMethod": "none"}"#;
        let (st2, summary2, err2) = parse_claude_auth_status(true, out_json);
        assert_eq!(st2, ProbeState::NotLoggedIn);
        assert!(summary2.is_none());
        assert!(err2.unwrap().contains("claude auth login"));
    }

    #[test]
    fn grok_whoami_catches_exit_zero_not_logged_in_and_redacts_email() {
        let (st_out, sum_out, err_out) = parse_grok_whoami(true, "Not logged in\n");
        assert_eq!(st_out, ProbeState::NotLoggedIn);
        assert!(sum_out.is_none());
        assert!(err_out.unwrap().contains("grok login"));

        let (st_ok, sum_ok, err_ok) = parse_grok_whoami(true, "✓ Logged in as user@example.com\nYou are logged in with cursor.com.\n");
        assert_eq!(st_ok, ProbeState::Ready);
        assert!(err_ok.is_none());
        let s = sum_ok.unwrap();
        assert!(!s.contains("user@example.com"));
        assert!(s.contains("Grok"));
    }

    #[test]
    fn parses_grok_models_output() {
        let sample = "You are logged in.\n\nDefault model: grok-4.7\n\nAvailable models:\n  * grok-4.7 (default)\n  * grok-code-fast-1\n";
        let list = parse_grok_models(sample);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "grok-4.7");
        assert!(list[0].is_default);
        assert_eq!(list[1].id, "grok-code-fast-1");
        assert!(!list[1].is_default);

        let unauth = "You are not authenticated.\n\nDefault model: default\n\nAvailable models:\n  * default (default)\n";
        assert!(parse_grok_models(unauth).is_empty());
    }

    #[tokio::test]
    async fn scan_all_returns_all_21_builtins_and_customs() {
        let store = Store::open_in_memory().unwrap();
        let list = scan_all(load_configs(&store)).await;
        assert_eq!(list.len(), 21);
        for d in list.iter().filter(|d| d.found) {
            eprintln!("[scan] found {} ({}) @ {:?} ver={:?}", d.id, d.driver_label, d.binary_path, d.version);
        }
    }

    #[test]
    fn explorer_tier_covers_all_21_builtins_and_allows_custom_override() {
        assert_eq!(BUILTIN_AGENTS.len(), 21);
        for id in ["codex", "claude", "antigravity", "cursor", "opencode", "gemini", "amp", "droid", "auggie", "copilot"] {
            assert_eq!(default_explorer_tier(id), ExplorerTier::NativeExplorer, "{id} should be Tier-A");
        }
        for id in ["aider", "grok", "qwen", "kimi", "deepseek", "cline", "kilo", "goose", "kiro", "codebuddy", "junie"] {
            assert_eq!(default_explorer_tier(id), ExplorerTier::GuidedExplorer, "{id} should be Tier-B");
        }
        assert_eq!(default_explorer_tier("unknown-custom"), ExplorerTier::GuidedExplorer);

        let mut cfg = AgentConfig::from_builtin(builtin_spec("aider").unwrap(), true);
        assert_eq!(cfg.effective_explorer_tier(), ExplorerTier::GuidedExplorer);
        cfg.explorer_tier = Some(ExplorerTier::NativeExplorer);
        assert_eq!(cfg.effective_explorer_tier(), ExplorerTier::NativeExplorer);
    }

    #[test]
    fn cursor_rejects_grok_agent_binary_and_version_fingerprint() {
        assert!(!is_binary_compatible_with_agent(
            "cursor",
            Path::new(r"C:\Users\Administrator\.grok\bin\agent.exe"),
            None,
        ));
        assert!(!is_binary_compatible_with_agent(
            "cursor",
            Path::new("/usr/local/bin/agent"),
            Some("grok 1.0.106"),
        ));
        assert!(is_binary_compatible_with_agent(
            "cursor",
            Path::new("/Users/dev/.local/bin/cursor-agent"),
            Some("cursor-agent 0.9.1"),
        ));
        assert!(is_binary_compatible_with_agent(
            "cursor",
            Path::new("/Users/dev/.cursor/bin/agent"),
            Some("cursor 1.2.0"),
        ));
    }

    #[test]
    fn claude_rejects_desktop_app_but_accepts_real_cli() {
        for p in ["/Applications/Claude.app/Contents/MacOS/claude", "/Users/dev/Applications/Claude.app/Contents/MacOS/Claude"] {
            // 版本号像 CLI 也不放行，旧缓存里的误检结果随之失效
            assert!(!is_binary_compatible_with_agent("claude", Path::new(p), Some("20.3155.2")), "{p}");
        }
        for p in [
            "/Users/dev/.local/bin/claude",
            "/opt/homebrew/bin/claude",
            "/Users/dev/Library/Application Support/Claude/claude-code/2.1.358/ab12/claude.app/Contents/MacOS/claude",
            "/Users/dev/.local/share/claude/versions/bundles/2.1.358@ab12.cd34/claude.app/Contents/MacOS/claude",
        ] {
            assert!(is_binary_compatible_with_agent("claude", Path::new(p), None), "{p}");
        }
        assert!(missing_note("claude", true).is_none());
        assert!(missing_note("codex", false).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn claude_rejects_symlink_to_desktop_app() {
        let tmp = std::env::temp_dir().join(format!("dp-claude-link-{}", devpulse_core::ids::new_id()));
        let app = tmp.join("Claude.app/Contents/MacOS");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::write(app.join("Claude"), "").unwrap();
        std::os::unix::fs::symlink(app.join("Claude"), tmp.join("claude-link")).unwrap();
        assert!(!is_binary_compatible_with_agent("claude", &tmp.join("claude-link"), None));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn cursor_rejects_homebrew_agent_symlink_to_grok_build() {
        let tmp = std::env::temp_dir().join(format!("dp-cursor-link-{}", devpulse_core::ids::new_id()));
        let cask = tmp.join("Caskroom/grok-build/2.0.15");
        let bin = tmp.join("bin");
        std::fs::create_dir_all(&cask).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(cask.join("agent-host"), "").unwrap();
        std::os::unix::fs::symlink(cask.join("agent-host"), bin.join("agent")).unwrap();
        // 不依赖版本号即可排除，否则每次扫描都会重新探测，发现缓存永远不命中
        assert!(!is_binary_compatible_with_agent("cursor", &bin.join("agent"), None));
        assert!(is_binary_compatible_with_agent("grok", &bin.join("agent"), None));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn grok_help_subcommand_and_about_parsing() {
        let win_106_help = "Grok CLI 1.0.106\n\nUsage: grok [OPTIONS] [PROMPT]...\n\nOptions:\n  -p, --single  Single turn\n";
        assert!(!grok_help_supports_subcommand(win_106_help, "whoami"));
        assert!(!grok_help_supports_subcommand(win_106_help, "about"));

        let unified_help = "Grok Build TUI\n\nCommands:\n  about   Display version and account\n  whoami  Show account\n";
        assert!(grok_help_supports_subcommand(unified_help, "whoami"));
        assert!(grok_help_supports_subcommand(unified_help, "about"));

        let about_out = "About Grok Build\nCLI Version 2.0.15\nSubscription Tier Free\nUser Email test@example.com\n";
        let (st, sum, err) = parse_grok_about(true, about_out);
        assert_eq!(st, ProbeState::Ready);
        assert!(err.is_none());
        let s = sum.unwrap();
        assert!(!s.contains("test@example.com"));
        assert!(s.contains("Free"));
    }

    #[test]
    fn readiness_report_never_falls_back_to_codex_and_guides_ready_agents() {
        let mk_disc = |id: &str, name: &str, enabled: bool, found: bool| AgentDiscovery {
            id: id.into(),
            name: name.into(),
            vendor: "Vendor".into(),
            driver: DriverKind::Acp,
            driver_label: "ACP".into(),
            explorer_tier: ExplorerTier::NativeExplorer,
            builtin: true,
            enabled,
            found,
            binary_path: found.then(|| format!("/usr/local/bin/{id}")),
            command: None,
            args: Vec::new(),
            version: found.then(|| "1.0.0".into()),
            install_hint: format!("install {id}"),
            login_hint: format!("{id} login"),
            note: None,
            default_model: None,
            default_effort: None,
            custom_models: Vec::new(),
        };
        let mk_probe = |id: &str, name: &str, state: ProbeState| AgentProbe {
            id: id.into(),
            name: name.into(),
            driver: DriverKind::Acp,
            found: state != ProbeState::NotFound,
            ok: state == ProbeState::Ready,
            state,
            ..Default::default()
        };

        // 1) 无任何安装 Agent：recommended_agent 必须为 None，不回退 codex
        let discs_empty = vec![
            mk_disc("codex", "Codex", false, false),
            mk_disc("claude", "Claude Code", false, false),
        ];
        let r_empty = build_readiness_report(None, &discs_empty, &HashMap::new());
        assert!(!r_empty.selected_ready);
        assert!(r_empty.ready_agents.is_empty());
        assert!(r_empty.recommended_agent.is_none());
        assert!(r_empty.summary.contains("设置 → Agent"));

        // 2) 未装 Codex 但 Claude 已启用并登录：未选择时引导选 Claude；选了未装的 Codex 时拒绝并推荐 Claude
        let discs = vec![
            mk_disc("codex", "Codex", true, false),
            mk_disc("claude", "Claude Code", true, true),
            mk_disc("gemini", "Gemini CLI", true, true),
        ];
        let mut probes = HashMap::new();
        probes.insert("claude".into(), mk_probe("claude", "Claude Code", ProbeState::Ready));
        probes.insert("gemini".into(), mk_probe("gemini", "Gemini CLI", ProbeState::NotLoggedIn));

        let r_none = build_readiness_report(None, &discs, &probes);
        assert!(!r_none.selected_ready);
        assert_eq!(r_none.recommended_agent.as_deref(), Some("claude"));
        assert_eq!(r_none.ready_agents.len(), 1);
        assert_eq!(r_none.installed_unready.len(), 1);
        assert_eq!(r_none.installed_unready[0].id, "gemini");

        let r_codex = build_readiness_report(Some("codex"), &discs, &probes);
        assert!(!r_codex.selected_ready);
        assert_eq!(r_codex.selected_state, Some(ProbeState::NotFound));
        assert_eq!(r_codex.recommended_agent.as_deref(), Some("claude"));
        assert!(r_codex.summary.contains("Claude Code"));

        let r_claude = build_readiness_report(Some("claude"), &discs, &probes);
        assert!(r_claude.selected_ready);
        assert_eq!(r_claude.recommended_agent.as_deref(), Some("claude"));
    }
}
