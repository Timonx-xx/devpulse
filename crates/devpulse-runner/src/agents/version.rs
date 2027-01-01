//! Agent 本机版本解析、上游最新版本检测与安全一键升级。
//!
//! - **只读检测**：解析本机 CLI `--version` 的规范语义版本，并按安装方式或官方公开源并发查询最新版本号
//!   （npm Registry、Anthropic Claude 官方发布通道、GitHub Releases、PyPI、Homebrew JSON API / `brew info`）。
//! - **精确比对**：按 SemVer 2.0 规则比较（含预发布版本），避免开发版/新版误报。
//! - **安全一键升级**：根据本机实际安装方式自动匹配升级命令（`npm`/`pnpm`/`bun`/`brew`/`brew --cask`/`uv`/`pip`/CLI 自带 `update`/`upgrade`），
//!   一律以结构化 `Command::new(exe).args(...)` 执行，杜绝 Shell 注入，并遵循进程树隔离与受保护环境变量清理。

use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use devpulse_core::ids::now_ms;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::task::JoinSet;

use super::{AgentConfig, BUILTIN_AGENTS, builtin_spec, locate_binary, read_cli_version};
use crate::env::{find_tool, isolate_process_group, kill_process_tree, quiet_tokio, tool_path};

const CLAUDE_GCS_LATEST_URL: &str =
    "https://storage.googleapis.com/claude-code-dist-86c565f3-f756-42ad-8dfa-d59b1c096819/claude-code-releases/latest";
const NPM_REGISTRY_BASE: &str = "https://registry.npmjs.org";
const GITHUB_API_BASE: &str = "https://api.github.com";
const PYPI_BASE: &str = "https://pypi.org";
const BREW_API_BASE: &str = "https://formulae.brew.sh/api";
const UPGRADE_TIMEOUT_SECS: u64 = 180;
const MAX_OUTPUT_CHARS: usize = 4000;

static HTTP_CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
static SEMVER_RE: OnceLock<Regex> = OnceLock::new();

fn http_client() -> &'static reqwest::Client {
    HTTP_CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent(format!("DevPulse/{}", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(12))
            .build()
            .expect("agent version http client")
    })
}

fn semver_re() -> &'static Regex {
    SEMVER_RE.get_or_init(|| {
        Regex::new(r"(?:^|[^0-9A-Za-z._])v?(\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)(?:\+[0-9A-Za-z.-]+)?(?:$|[^0-9A-Za-z._-])")
            .expect("valid semver regex")
    })
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentUpdateStatus {
    /// 已发现新版本，可升级
    UpdateAvailable,
    /// 本机已是最新版本
    UpToDate,
    /// 本机未安装
    NotInstalled,
    /// 本机已安装但无法获取最新版本（无公开源、自定义 Agent 或网络查询失败）
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentVersionInfo {
    pub id: String,
    pub name: String,
    pub found: bool,
    pub binary_path: Option<String>,
    pub current_raw: Option<String>,
    pub current_version: Option<String>,
    pub latest_version: Option<String>,
    pub has_update: bool,
    pub status: AgentUpdateStatus,
    pub source_label: Option<String>,
    pub release_url: Option<String>,
    pub install_method: Option<String>,
    pub can_upgrade: bool,
    pub upgrade_command: Option<String>,
    pub error: Option<String>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentUpgradeResult {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub command: String,
    pub before_version: Option<String>,
    pub after_version: Option<String>,
    pub after_raw: Option<String>,
    pub upgraded: bool,
    pub output: String,
    pub error: Option<String>,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum UpstreamSource {
    Npm(&'static str),
    ClaudeRelease { npm_fallback: &'static str },
    GitHubRelease { repo: &'static str, npm_fallback: Option<&'static str> },
    PyPi(&'static str),
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum InstallMethod {
    BrewCask(String),
    BrewFormula(String),
    Pnpm(&'static str),
    Bun(&'static str),
    Npm(&'static str),
    UvTool(&'static str),
    Pip(&'static str),
    NativeSelfUpdate { args: Vec<String> },
    Unknown,
}

impl InstallMethod {
    fn label(&self) -> Option<&'static str> {
        match self {
            Self::BrewCask(_) => Some("Homebrew Cask"),
            Self::BrewFormula(_) => Some("Homebrew"),
            Self::Pnpm(_) => Some("pnpm"),
            Self::Bun(_) => Some("bun"),
            Self::Npm(_) => Some("npm"),
            Self::UvTool(_) => Some("uv"),
            Self::Pip(_) => Some("pip"),
            Self::NativeSelfUpdate { .. } => Some("CLI 自更新"),
            Self::Unknown => None,
        }
    }
}

#[derive(Debug, Clone)]
struct UpgradePlan {
    program: PathBuf,
    args: Vec<String>,
    display: String,
    method_label: &'static str,
}

#[derive(Debug, Clone)]
struct LatestLookup {
    version: String,
    source_label: String,
    release_url: Option<String>,
}

fn upstream_source(id: &str) -> UpstreamSource {
    match id {
        "codex" => UpstreamSource::Npm("@openai/codex"),
        "claude" => UpstreamSource::ClaudeRelease { npm_fallback: "@anthropic-ai/claude-code" },
        "gemini" => UpstreamSource::Npm("@google/gemini-cli"),
        "opencode" => UpstreamSource::GitHubRelease {
            repo: "anomalyco/opencode",
            npm_fallback: Some("opencode-ai"),
        },
        "copilot" => UpstreamSource::Npm("@github/copilot"),
        "goose" => UpstreamSource::GitHubRelease {
            repo: "block/goose",
            npm_fallback: None,
        },
        "cline" => UpstreamSource::Npm("cline"),
        "kilo" => UpstreamSource::Npm("@kilocode/cli"),
        "amp" => UpstreamSource::Npm("@sourcegraph/amp"),
        "qwen" => UpstreamSource::Npm("@qwen-code/qwen-code"),
        "kimi" => UpstreamSource::GitHubRelease {
            repo: "MoonshotAI/kimi-cli",
            npm_fallback: None,
        },
        "auggie" => UpstreamSource::Npm("@augmentcode/auggie"),
        "codebuddy" => UpstreamSource::Npm("@tencent-ai/codebuddy-code"),
        "aider" => UpstreamSource::PyPi("aider-chat"),
        _ => UpstreamSource::None,
    }
}

fn npm_package_for(id: &str) -> Option<&'static str> {
    match id {
        "codex" => Some("@openai/codex"),
        "claude" => Some("@anthropic-ai/claude-code"),
        "gemini" => Some("@google/gemini-cli"),
        "opencode" => Some("opencode-ai"),
        "copilot" => Some("@github/copilot"),
        "cline" => Some("cline"),
        "kilo" => Some("@kilocode/cli"),
        "amp" => Some("@sourcegraph/amp"),
        "qwen" => Some("@qwen-code/qwen-code"),
        "auggie" => Some("@augmentcode/auggie"),
        "codebuddy" => Some("@tencent-ai/codebuddy-code"),
        _ => None,
    }
}

fn python_package_for(id: &str) -> Option<&'static str> {
    match id {
        "aider" => Some("aider-chat"),
        "kimi" => Some("kimi-cli"),
        _ => None,
    }
}

fn native_update_args(id: &str) -> Option<&'static [&'static str]> {
    match id {
        "codex" => Some(&["update"]),
        "claude" => Some(&["update"]),
        "antigravity" => Some(&["update"]),
        "grok" => Some(&["update"]),
        "opencode" => Some(&["upgrade"]),
        _ => None,
    }
}

/// 从任意 CLI 版本输出中提取首个规范语义版本号（如 `"codex-cli 0.177.4"` → `"0.177.4"`）。
pub fn extract_semver(raw: &str) -> Option<String> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(caps) = semver_re().captures(text)
        && let Some(m) = caps.get(1)
    {
        return Some(m.as_str().to_string());
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Option<String>,
}

fn parse_semver(raw: &str) -> Option<ParsedSemver> {
    let cleaned = extract_semver(raw)?;
    let (core, pre) = match cleaned.split_once('-') {
        Some((c, p)) => (c, Some(p.to_string())),
        None => (cleaned.as_str(), None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = parts.next()?.parse::<u64>().ok()?;
    let patch = parts.next()?.parse::<u64>().ok()?;
    Some(ParsedSemver { major, minor, patch, pre })
}

/// 按 SemVer 2.0 规则比较两个版本字符串。
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let va = parse_semver(a)?;
    let vb = parse_semver(b)?;
    let core_ord = (va.major, va.minor, va.patch).cmp(&(vb.major, vb.minor, vb.patch));
    if core_ord != Ordering::Equal {
        return Some(core_ord);
    }
    match (&va.pre, &vb.pre) {
        (None, None) => Some(Ordering::Equal),
        (None, Some(_)) => Some(Ordering::Greater),
        (Some(_), None) => Some(Ordering::Less),
        (Some(pa), Some(pb)) => {
            let a_ids: Vec<&str> = pa.split('.').collect();
            let b_ids: Vec<&str> = pb.split('.').collect();
            for (x, y) in a_ids.iter().zip(b_ids.iter()) {
                let ord = match (x.parse::<u64>(), y.parse::<u64>()) {
                    (Ok(nx), Ok(ny)) => nx.cmp(&ny),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => x.cmp(y),
                };
                if ord != Ordering::Equal {
                    return Some(ord);
                }
            }
            Some(a_ids.len().cmp(&b_ids.len()))
        }
    }
}

fn is_safe_pkg_token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'@' | b'+'))
}

fn extract_path_segment_after(path_str: &str, marker: &str) -> Option<String> {
    let normalized = path_str.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let idx = lower.find(marker)?;
    let rest = &normalized[idx + marker.len()..];
    let seg = rest.split('/').next()?.trim();
    if is_safe_pkg_token(seg) {
        Some(seg.to_string())
    } else {
        None
    }
}

fn detect_install_method_from_paths(agent_id: &str, raw: &Path, resolved: &Path) -> InstallMethod {
    let candidates = [resolved.to_string_lossy().into_owned(), raw.to_string_lossy().into_owned()];

    for p in &candidates {
        if let Some(cask) = extract_path_segment_after(p, "/caskroom/") {
            return InstallMethod::BrewCask(cask);
        }
    }
    for p in &candidates {
        if let Some(formula) = extract_path_segment_after(p, "/cellar/") {
            return InstallMethod::BrewFormula(formula);
        }
    }

    if let Some(pkg) = npm_package_for(agent_id) {
        for p in &candidates {
            let lower = p.replace('\\', "/").to_ascii_lowercase();
            if lower.contains("/pnpm/") || lower.contains("/library/pnpm/") || lower.contains("/.local/share/pnpm/") {
                return InstallMethod::Pnpm(pkg);
            }
            if lower.contains("/.bun/") {
                return InstallMethod::Bun(pkg);
            }
            if lower.contains("/node_modules/")
                || lower.contains("/.nvm/")
                || lower.contains("/.fnm/")
                || lower.contains("/.volta/")
                || lower.contains("/.npm-global/")
                || lower.contains("/.npm/")
                || lower.contains("/appdata/roaming/npm/")
            {
                return InstallMethod::Npm(pkg);
            }
        }
    }

    if let Some(pkg) = python_package_for(agent_id) {
        for p in &candidates {
            let lower = p.replace('\\', "/").to_ascii_lowercase();
            if lower.contains("/uv/tools/") || lower.contains("/.local/share/uv/") {
                return InstallMethod::UvTool(pkg);
            }
            if lower.contains("/site-packages/") || lower.contains("/python") || lower.contains("/pipx/") {
                return InstallMethod::Pip(pkg);
            }
        }
    }

    if let Some(args) = native_update_args(agent_id) {
        return InstallMethod::NativeSelfUpdate {
            args: args.iter().map(|s| s.to_string()).collect(),
        };
    }

    // 未命中路径特征但有明确 npm / python 包名时，若对应包管理器可用也允许回退升级
    if let Some(pkg) = npm_package_for(agent_id)
        && find_tool("npm").is_some()
    {
        return InstallMethod::Npm(pkg);
    }
    if let Some(pkg) = python_package_for(agent_id) {
        if agent_id == "kimi" && find_tool("uv").is_some() {
            return InstallMethod::UvTool(pkg);
        }
        if find_tool("pip3").is_some() || find_tool("pip").is_some() {
            return InstallMethod::Pip(pkg);
        }
    }

    InstallMethod::Unknown
}

fn detect_install_method(agent_id: &str, bin: &Path) -> InstallMethod {
    let resolved = std::fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
    detect_install_method_from_paths(agent_id, bin, &resolved)
}

/// 若二进制位于 nvm/fnm/volta 或 node 目录下，优先找同目录树里的 `npm`/`pnpm`/`bun`，确保升级同一份安装。
fn find_sibling_node_pm(bin: &Path, pm: &str) -> Option<PathBuf> {
    let resolved = std::fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
    let names: Vec<String> = if cfg!(windows) {
        vec![format!("{pm}.cmd"), format!("{pm}.exe"), pm.to_string()]
    } else {
        vec![pm.to_string()]
    };

    for root in [bin, resolved.as_path()] {
        for ancestor in root.ancestors() {
            // 直接同级 bin 目录（如 ~/.nvm/versions/node/v26.13.1/bin/codex → .../bin/npm）
            for n in &names {
                let direct = ancestor.join(n);
                if direct.is_file() {
                    return Some(direct);
                }
            }
            // 从 .../v26.13.1/lib/node_modules/@openai/codex/... 向上找到 .../v26.13.1/bin/npm
            let bin_dir = ancestor.join("bin");
            if bin_dir.is_dir() {
                for n in &names {
                    let cand = bin_dir.join(n);
                    if cand.is_file() {
                        return Some(cand);
                    }
                }
            }
            // 仅在 node/nvm/fnm/volta/npm 根目录附近搜索，避免爬太高
            if ancestor.file_name().and_then(|s| s.to_str()) == Some("versions") {
                break;
            }
        }
    }

    find_tool(pm)
}

fn build_upgrade_plan(agent_id: &str, bin: &Path, method: &InstallMethod) -> Option<UpgradePlan> {
    match method {
        InstallMethod::BrewCask(token) => {
            if !is_safe_pkg_token(token) {
                return None;
            }
            let brew = find_tool("brew")?;
            Some(UpgradePlan {
                program: brew,
                args: vec!["upgrade".into(), "--cask".into(), token.clone()],
                display: format!("brew upgrade --cask {token}"),
                method_label: "Homebrew Cask",
            })
        }
        InstallMethod::BrewFormula(formula) => {
            if !is_safe_pkg_token(formula) {
                return None;
            }
            let brew = find_tool("brew")?;
            Some(UpgradePlan {
                program: brew,
                args: vec!["upgrade".into(), formula.clone()],
                display: format!("brew upgrade {formula}"),
                method_label: "Homebrew",
            })
        }
        InstallMethod::Pnpm(pkg) => {
            let pnpm = find_sibling_node_pm(bin, "pnpm")?;
            let spec = format!("{pkg}@latest");
            Some(UpgradePlan {
                program: pnpm,
                args: vec!["add".into(), "-g".into(), spec.clone()],
                display: format!("pnpm add -g {spec}"),
                method_label: "pnpm",
            })
        }
        InstallMethod::Bun(pkg) => {
            let bun = find_sibling_node_pm(bin, "bun")?;
            let spec = format!("{pkg}@latest");
            Some(UpgradePlan {
                program: bun,
                args: vec!["add".into(), "-g".into(), spec.clone()],
                display: format!("bun add -g {spec}"),
                method_label: "bun",
            })
        }
        InstallMethod::Npm(pkg) => {
            let npm = find_sibling_node_pm(bin, "npm")?;
            let spec = format!("{pkg}@latest");
            Some(UpgradePlan {
                program: npm,
                args: vec!["install".into(), "-g".into(), spec.clone()],
                display: format!("npm install -g {spec}"),
                method_label: "npm",
            })
        }
        InstallMethod::UvTool(pkg) => {
            let uv = find_tool("uv")?;
            Some(UpgradePlan {
                program: uv,
                args: vec!["tool".into(), "upgrade".into(), (*pkg).into()],
                display: format!("uv tool upgrade {pkg}"),
                method_label: "uv",
            })
        }
        InstallMethod::Pip(pkg) => {
            let pip = find_tool("pip3").or_else(|| find_tool("pip"))?;
            let pip_name = pip.file_name().and_then(|s| s.to_str()).unwrap_or("pip3");
            Some(UpgradePlan {
                program: pip.clone(),
                args: vec!["install".into(), "--upgrade".into(), (*pkg).into()],
                display: format!("{pip_name} install --upgrade {pkg}"),
                method_label: "pip",
            })
        }
        InstallMethod::NativeSelfUpdate { args } => {
            if args.is_empty() {
                return None;
            }
            let bin_name = bin
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(agent_id);
            Some(UpgradePlan {
                program: bin.to_path_buf(),
                args: args.clone(),
                display: format!("{bin_name} {}", args.join(" ")),
                method_label: "CLI 自更新",
            })
        }
        InstallMethod::Unknown => None,
    }
}

async fn fetch_npm_latest(client: &reqwest::Client, base_url: &str, package: &str) -> Result<LatestLookup, String> {
    let url = format!("{}/{}/latest", base_url.trim_end_matches('/'), package);
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("查询 npm 失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("npm 返回 HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| format!("解析 npm 响应失败：{e}"))?;
    let raw = body
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "npm 响应缺少 version 字段".to_string())?;
    let version = extract_semver(raw).unwrap_or_else(|| raw.trim().to_string());
    Ok(LatestLookup {
        version,
        source_label: format!("npm {package}"),
        release_url: Some(format!("https://www.npmjs.com/package/{package}")),
    })
}

async fn fetch_claude_latest(
    client: &reqwest::Client,
    gcs_url: &str,
    npm_base: &str,
    npm_fallback: &str,
) -> Result<LatestLookup, String> {
    if let Ok(resp) = client.get(gcs_url).send().await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
        && let Some(ver) = extract_semver(&text)
    {
        return Ok(LatestLookup {
            version: ver,
            source_label: "Anthropic 官方发布".into(),
            release_url: Some("https://github.com/anthropics/claude-code/releases".into()),
        });
    }
    fetch_npm_latest(client, npm_base, npm_fallback).await
}

async fn fetch_github_latest(client: &reqwest::Client, api_base: &str, repo: &str) -> Result<LatestLookup, String> {
    let url = format!("{}/repos/{}/releases/latest", api_base.trim_end_matches('/'), repo);
    let resp = client
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("查询 GitHub Release 失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API 返回 HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| format!("解析 GitHub Release 失败：{e}"))?;
    let tag = body
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or_else(|| "GitHub Release 缺少 tag_name".to_string())?;
    let version = extract_semver(tag).unwrap_or_else(|| tag.trim().trim_start_matches('v').to_string());
    let html_url = body
        .get("html_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| Some(format!("https://github.com/{repo}/releases")));
    Ok(LatestLookup {
        version,
        source_label: format!("GitHub {repo}"),
        release_url: html_url,
    })
}

async fn fetch_pypi_latest(client: &reqwest::Client, base_url: &str, package: &str) -> Result<LatestLookup, String> {
    let url = format!("{}/pypi/{}/json", base_url.trim_end_matches('/'), package);
    let resp = client
        .get(&url)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("查询 PyPI 失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("PyPI 返回 HTTP {}", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|e| format!("解析 PyPI 响应失败：{e}"))?;
    let raw = body
        .get("info")
        .and_then(|i| i.get("version"))
        .and_then(Value::as_str)
        .ok_or_else(|| "PyPI 响应缺少 info.version".to_string())?;
    let version = extract_semver(raw).unwrap_or_else(|| raw.trim().to_string());
    Ok(LatestLookup {
        version,
        source_label: format!("PyPI {package}"),
        release_url: Some(format!("https://pypi.org/project/{package}/")),
    })
}

fn parse_brew_cask_json(raw: &str, token: &str) -> Result<LatestLookup, String> {
    let start = raw.find('{').ok_or_else(|| "brew 输出不含 JSON".to_string())?;
    let val: Value = serde_json::from_str(&raw[start..]).map_err(|e| format!("解析 Homebrew Cask JSON 失败：{e}"))?;
    let cask = val
        .get("casks")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .unwrap_or(&val);
    let raw_ver = cask
        .get("version")
        .and_then(Value::as_str)
        .ok_or_else(|| "Homebrew Cask 缺少 version 字段".to_string())?;
    let version = extract_semver(raw_ver).unwrap_or_else(|| raw_ver.trim().to_string());
    let homepage = cask.get("homepage").and_then(Value::as_str).map(str::to_string);
    Ok(LatestLookup {
        version,
        source_label: format!("Homebrew Cask {token}"),
        release_url: homepage,
    })
}

fn parse_brew_formula_json(raw: &str, formula: &str) -> Result<LatestLookup, String> {
    let start = raw.find('{').ok_or_else(|| "brew 输出不含 JSON".to_string())?;
    let val: Value = serde_json::from_str(&raw[start..]).map_err(|e| format!("解析 Homebrew Formula JSON 失败：{e}"))?;
    let item = val
        .get("formulae")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .unwrap_or(&val);
    let raw_ver = item
        .get("versions")
        .and_then(|v| v.get("stable"))
        .and_then(Value::as_str)
        .ok_or_else(|| "Homebrew Formula 缺少 versions.stable 字段".to_string())?;
    let version = extract_semver(raw_ver).unwrap_or_else(|| raw_ver.trim().to_string());
    let homepage = item.get("homepage").and_then(Value::as_str).map(str::to_string);
    Ok(LatestLookup {
        version,
        source_label: format!("Homebrew {formula}"),
        release_url: homepage,
    })
}

async fn fetch_brew_cask_latest(client: &reqwest::Client, token: &str) -> Result<LatestLookup, String> {
    if !is_safe_pkg_token(token) {
        return Err("无效的 Homebrew Cask 名称".into());
    }
    let url = format!("{BREW_API_BASE}/cask/{token}.json");
    if let Ok(resp) = client.get(&url).send().await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
        && let Ok(parsed) = parse_brew_cask_json(&text, token)
    {
        return Ok(parsed);
    }
    let token_owned = token.to_string();
    tokio::task::spawn_blocking(move || {
        let brew = find_tool("brew").ok_or_else(|| "未找到 brew 命令".to_string())?;
        let (ok, text) = run_brew_info(&brew, &["info", "--json=v2", "--cask", &token_owned])
            .ok_or_else(|| "调用 brew info 超时".to_string())?;
        if !ok {
            return Err(format!("brew info 失败：{}", first_line(&text)));
        }
        parse_brew_cask_json(&text, &token_owned)
    })
    .await
    .map_err(|e| e.to_string())?
}

async fn fetch_brew_formula_latest(client: &reqwest::Client, formula: &str) -> Result<LatestLookup, String> {
    if !is_safe_pkg_token(formula) {
        return Err("无效的 Homebrew Formula 名称".into());
    }
    let url = format!("{BREW_API_BASE}/formula/{formula}.json");
    if let Ok(resp) = client.get(&url).send().await
        && resp.status().is_success()
        && let Ok(text) = resp.text().await
        && let Ok(parsed) = parse_brew_formula_json(&text, formula)
    {
        return Ok(parsed);
    }
    let formula_owned = formula.to_string();
    tokio::task::spawn_blocking(move || {
        let brew = find_tool("brew").ok_or_else(|| "未找到 brew 命令".to_string())?;
        let (ok, text) = run_brew_info(&brew, &["info", "--json=v2", &formula_owned])
            .ok_or_else(|| "调用 brew info 超时".to_string())?;
        if !ok {
            return Err(format!("brew info 失败：{}", first_line(&text)));
        }
        parse_brew_formula_json(&text, &formula_owned)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn run_brew_info(brew: &Path, args: &[&str]) -> Option<(bool, String)> {
    let mut cmd = std::process::Command::new(brew);
    cmd.args(args)
        .env("PATH", tool_path())
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::env::quiet_std(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(30)),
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

async fn lookup_latest(agent_id: &str, method: &InstallMethod) -> Result<Option<LatestLookup>, String> {
    let client = http_client();

    // Homebrew 安装的 CLI 优先查 Homebrew 对应源，与 `brew upgrade` 实际可升级版本保持一致
    match method {
        InstallMethod::BrewCask(token) => {
            if let Ok(found) = fetch_brew_cask_latest(client, token).await {
                return Ok(Some(found));
            }
        }
        InstallMethod::BrewFormula(formula) => {
            if let Ok(found) = fetch_brew_formula_latest(client, formula).await {
                return Ok(Some(found));
            }
        }
        _ => {}
    }

    match upstream_source(agent_id) {
        UpstreamSource::Npm(pkg) => fetch_npm_latest(client, NPM_REGISTRY_BASE, pkg).await.map(Some),
        UpstreamSource::ClaudeRelease { npm_fallback } => {
            fetch_claude_latest(client, CLAUDE_GCS_LATEST_URL, NPM_REGISTRY_BASE, npm_fallback)
                .await
                .map(Some)
        }
        UpstreamSource::GitHubRelease { repo, npm_fallback } => {
            match fetch_github_latest(client, GITHUB_API_BASE, repo).await {
                Ok(v) => Ok(Some(v)),
                Err(gh_err) => {
                    if let Some(pkg) = npm_fallback
                        && let Ok(v) = fetch_npm_latest(client, NPM_REGISTRY_BASE, pkg).await
                    {
                        return Ok(Some(v));
                    }
                    if agent_id == "kimi"
                        && let Ok(v) = fetch_pypi_latest(client, PYPI_BASE, "kimi-cli").await
                    {
                        return Ok(Some(v));
                    }
                    Err(gh_err)
                }
            }
        }
        UpstreamSource::PyPi(pkg) => fetch_pypi_latest(client, PYPI_BASE, pkg).await.map(Some),
        UpstreamSource::None => Ok(None),
    }
}

/// 检查单个 Agent 的本机版本、上游最新版本、更新状态与一键升级方案。
pub async fn check_one(cfg: &AgentConfig) -> AgentVersionInfo {
    let cfg_clone = cfg.clone();
    let local = tokio::task::spawn_blocking(move || {
        let bin = locate_binary(&cfg_clone);
        let raw_ver = bin.as_deref().and_then(|p| read_cli_version(p, Duration::from_secs(3)));
        let method = bin
            .as_deref()
            .map(|p| detect_install_method(&cfg_clone.id, p))
            .unwrap_or(InstallMethod::Unknown);
        let plan = bin.as_deref().and_then(|p| build_upgrade_plan(&cfg_clone.id, p, &method));
        (bin, raw_ver, method, plan)
    })
    .await
    .ok();

    let Some((bin, raw_ver, method, plan)) = local else {
        return AgentVersionInfo {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            found: false,
            binary_path: None,
            current_raw: None,
            current_version: None,
            latest_version: None,
            has_update: false,
            status: AgentUpdateStatus::Unknown,
            source_label: None,
            release_url: None,
            install_method: None,
            can_upgrade: false,
            upgrade_command: None,
            error: Some("版本探测任务意外中止".into()),
            checked_at: now_ms(),
        };
    };

    let Some(bin_path) = bin else {
        return AgentVersionInfo {
            id: cfg.id.clone(),
            name: cfg.name.clone(),
            found: false,
            binary_path: None,
            current_raw: None,
            current_version: None,
            latest_version: None,
            has_update: false,
            status: AgentUpdateStatus::NotInstalled,
            source_label: None,
            release_url: None,
            install_method: None,
            can_upgrade: false,
            upgrade_command: None,
            error: None,
            checked_at: now_ms(),
        };
    };

    let current_version = raw_ver.as_deref().and_then(extract_semver);
    let can_upgrade = plan.is_some();
    let upgrade_command = plan.as_ref().map(|p| p.display.clone());
    let install_method = plan
        .as_ref()
        .map(|p| p.method_label.to_string())
        .or_else(|| method.label().map(str::to_string));

    let (latest_version, source_label, release_url, error) = match lookup_latest(&cfg.id, &method).await {
        Ok(Some(found)) => (Some(found.version), Some(found.source_label), found.release_url, None),
        Ok(None) => (None, None, None, Some("暂无公开版本源".into())),
        Err(e) => (None, None, None, Some(e)),
    };

    let (has_update, status) = match (current_version.as_deref(), latest_version.as_deref()) {
        (Some(cur), Some(lat)) => match compare_versions(lat, cur) {
            Some(Ordering::Greater) => (true, AgentUpdateStatus::UpdateAvailable),
            Some(Ordering::Equal | Ordering::Less) => (false, AgentUpdateStatus::UpToDate),
            None => (false, AgentUpdateStatus::Unknown),
        },
        _ => (false, AgentUpdateStatus::Unknown),
    };

    AgentVersionInfo {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        found: true,
        binary_path: Some(crate::storage::display_path(&bin_path)),
        current_raw: raw_ver,
        current_version,
        latest_version,
        has_update,
        status,
        source_label,
        release_url,
        install_method,
        can_upgrade,
        upgrade_command,
        error,
        checked_at: now_ms(),
    }
}

/// 并发检查所有已安装（或已启用）Agent 的版本状态。
pub async fn check_all_installed(configs: Vec<AgentConfig>) -> Vec<AgentVersionInfo> {
    let mut all_cfgs: Vec<AgentConfig> = Vec::new();
    let cfg_map: std::collections::HashMap<String, AgentConfig> =
        configs.iter().cloned().map(|c| (c.id.clone(), c)).collect();
    let mut seen = std::collections::HashSet::new();

    for spec in BUILTIN_AGENTS {
        seen.insert(spec.id.to_string());
        let cfg = cfg_map
            .get(spec.id)
            .cloned()
            .unwrap_or_else(|| AgentConfig::from_builtin(spec, false));
        all_cfgs.push(cfg);
    }
    for cfg in configs {
        if !seen.contains(&cfg.id) {
            all_cfgs.push(cfg);
        }
    }

    // 先快速并发筛选本机已安装或已启用的 Agent，避免对未安装的 15+ 内置 Agent 发无意义的外部请求
    let mut locate_set = JoinSet::new();
    for (idx, cfg) in all_cfgs.into_iter().enumerate() {
        locate_set.spawn_blocking(move || {
            let found = locate_binary(&cfg).is_some();
            (idx, cfg, found)
        });
    }
    let mut targets: Vec<(usize, AgentConfig)> = Vec::new();
    while let Some(res) = locate_set.join_next().await {
        if let Ok((idx, cfg, found)) = res
            && (found || cfg.enabled)
        {
            targets.push((idx, cfg));
        }
    }

    let mut check_set = JoinSet::new();
    for (idx, cfg) in targets {
        check_set.spawn(async move { (idx, check_one(&cfg).await) });
    }
    let mut out = Vec::new();
    while let Some(res) = check_set.join_next().await {
        if let Ok(item) = res {
            out.push(item);
        }
    }
    out.sort_by_key(|(idx, _)| *idx);
    out.into_iter().map(|(_, v)| v).collect()
}

async fn run_plan(plan: &UpgradePlan, verb: &str) -> Result<(bool, String, Option<String>), String> {
    let mut cmd = tokio::process::Command::new(&plan.program);
    cmd.args(&plan.args)
        .env("PATH", tool_path())
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    quiet_tokio(&mut cmd);
    isolate_process_group(&mut cmd);

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("无法启动{verb}命令 `{}`：{e}", plan.display))?;

    let wait_res = tokio::time::timeout(Duration::from_secs(UPGRADE_TIMEOUT_SECS), async {
        // 并发读取 stdout/stderr 避免缓冲区满造成死锁
        let stdout_handle = child.stdout.take();
        let stderr_handle = child.stderr.take();
        let read_out = async move {
            let mut buf = Vec::new();
            if let Some(mut s) = stdout_handle {
                let _ = tokio::io::AsyncReadExt::read_to_end(&mut s, &mut buf).await;
            }
            buf
        };
        let read_err = async move {
            let mut buf = Vec::new();
            if let Some(mut s) = stderr_handle {
                let _ = tokio::io::AsyncReadExt::read_to_end(&mut s, &mut buf).await;
            }
            buf
        };
        let (status_res, out_bytes, err_bytes) = tokio::join!(child.wait(), read_out, read_err);
        (status_res, out_bytes, err_bytes)
    })
    .await;

    Ok(match wait_res {
        Ok((Ok(status), out_bytes, err_bytes)) => {
            let stdout = String::from_utf8_lossy(&out_bytes);
            let stderr = String::from_utf8_lossy(&err_bytes);
            let combined = combine_output(&stdout, &stderr);
            if status.success() {
                (true, combined, None)
            } else {
                let reason = first_nonempty_line(&stderr)
                    .or_else(|| first_nonempty_line(&stdout))
                    .unwrap_or_else(|| format!("命令退出码 {:?}", status.code()));
                (false, combined, Some(reason))
            }
        }
        Ok((Err(e), _, _)) => (false, String::new(), Some(format!("等待{verb}进程失败：{e}"))),
        Err(_) => {
            kill_process_tree(&mut child).await;
            (false, String::new(), Some(format!("{verb}超时（超过 {UPGRADE_TIMEOUT_SECS} 秒）")))
        }
    })
}

/// 应用内直接安装的命令：只接受内置注册表里的 npm / uv / pip / Homebrew 包，不执行远程脚本。
fn build_install_plan(id: &str, user_prefix: bool) -> Result<UpgradePlan, String> {
    let brew = |args: &[&str]| {
        let program = find_tool("brew").ok_or("未找到 Homebrew，请先安装 Homebrew，或改用终端安装")?;
        Ok(UpgradePlan {
            program,
            args: args.iter().map(|s| s.to_string()).collect(),
            display: format!("brew {}", args.join(" ")),
            method_label: "Homebrew",
        })
    };
    if let Some(pkg) = npm_package_for(id) {
        let program = find_tool("npm").ok_or("未找到 npm，请先安装 Node.js 20 或更高版本")?;
        let spec = format!("{pkg}@latest");
        let mut args = vec!["install".to_string(), "-g".into()];
        let mut display = "npm install -g ".to_string();
        if user_prefix {
            let home = crate::env::home_dir().ok_or("未找到用户目录")?;
            args.extend(["--prefix".into(), home.join(".local").to_string_lossy().into_owned()]);
            display.push_str("--prefix ~/.local ");
        }
        args.push(spec.clone());
        return Ok(UpgradePlan { program, args, display: display + &spec, method_label: "npm" });
    }
    if let Some(pkg) = python_package_for(id) {
        if let Some(uv) = find_tool("uv") {
            return Ok(UpgradePlan {
                program: uv,
                args: vec!["tool".into(), "install".into(), pkg.into()],
                display: format!("uv tool install {pkg}"),
                method_label: "uv",
            });
        }
        let pipx = find_tool("pipx").ok_or("未找到 uv 或 pipx，请先安装其中一个")?;
        return Ok(UpgradePlan {
            program: pipx,
            args: vec!["install".into(), pkg.into()],
            display: format!("pipx install {pkg}"),
            method_label: "pipx",
        });
    }
    match id {
        "grok" if cfg!(target_os = "macos") => brew(&["install", "grok"]),
        "goose" if cfg!(target_os = "macos") => brew(&["install", "block/tap/goose"]),
        _ => Err("该 Agent 需按官方说明在终端安装".into()),
    }
}

/// 可在应用内安装时返回将执行的命令。
pub fn install_command(id: &str) -> Option<String> {
    build_install_plan(id, false).ok().map(|p| p.display)
}

/// 应用内安装：全局目录不可写时自动改装到 `~/.local`，不请求管理员权限。
pub async fn install_agent(cfg: &AgentConfig) -> Result<AgentUpgradeResult, String> {
    let started = Instant::now();
    let id = cfg.id.clone();
    let mut plan = tokio::task::spawn_blocking(move || build_install_plan(&id, false)).await.map_err(|e| e.to_string())??;
    let (mut ok, mut output, mut error) = run_plan(&plan, "安装").await?;
    if !ok && plan.method_label == "npm" && ["EACCES", "EPERM"].iter().any(|c| output.contains(c)) {
        plan = build_install_plan(&cfg.id, true)?;
        (ok, output, error) = run_plan(&plan, "安装").await?;
    }
    crate::env::refresh_tool_path();
    let after = cfg.clone();
    let after_raw = tokio::task::spawn_blocking(move || {
        locate_binary(&after).map(|bin| read_cli_version(&bin, Duration::from_secs(10)).unwrap_or_default())
    })
    .await
    .ok()
    .flatten();
    if ok && after_raw.is_none() {
        ok = false;
        error = Some("命令已完成，但未在常见目录找到该 CLI，请点「重新扫描」或手动指定路径".into());
    }
    Ok(AgentUpgradeResult {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        ok,
        command: plan.display,
        before_version: None,
        after_version: after_raw.as_deref().and_then(extract_semver),
        after_raw,
        upgraded: ok,
        output,
        error,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

/// 执行单个 Agent 的一键升级，并在升级后重新探测本机版本。
pub async fn upgrade_agent(cfg: &AgentConfig) -> Result<AgentUpgradeResult, String> {
    let started = Instant::now();
    let cfg_clone = cfg.clone();
    let prep = tokio::task::spawn_blocking(move || {
        let bin = locate_binary(&cfg_clone);
        let before_raw = bin.as_deref().and_then(|p| read_cli_version(p, Duration::from_secs(3)));
        let method = bin
            .as_deref()
            .map(|p| detect_install_method(&cfg_clone.id, p))
            .unwrap_or(InstallMethod::Unknown);
        let plan = bin.as_deref().and_then(|p| build_upgrade_plan(&cfg_clone.id, p, &method));
        (bin, before_raw, plan)
    })
    .await
    .map_err(|e| format!("准备升级失败：{e}"))?;

    let (bin, before_raw, plan) = prep;
    let Some(_bin) = bin else {
        let hint = builtin_spec(&cfg.id).map(|s| s.install_hint).unwrap_or("请先安装该 CLI");
        return Err(format!("本机尚未安装 {}，请先安装：{hint}", cfg.name));
    };
    let Some(plan) = plan else {
        let hint = builtin_spec(&cfg.id).map(|s| s.install_hint).unwrap_or("请按该 CLI 文档手动升级");
        return Err(format!("暂不支持自动升级 {}，请在终端手动升级（{hint}）", cfg.name));
    };

    let before_version = before_raw.as_deref().and_then(extract_semver).or(before_raw.clone());

    let (ok, combined_output, error) = run_plan(&plan, "升级").await?;

    // 升级后重新定位并读取版本（覆盖可能变化的可执行文件路径/符号链接）
    let cfg_after = cfg.clone();
    let after_raw = tokio::task::spawn_blocking(move || {
        let bin = locate_binary(&cfg_after)?;
        read_cli_version(&bin, Duration::from_secs(3))
    })
    .await
    .ok()
    .flatten();
    let after_version = after_raw.as_deref().and_then(extract_semver).or(after_raw.clone());

    let upgraded = ok
        && match (before_version.as_deref(), after_version.as_deref()) {
            (Some(b), Some(a)) => match compare_versions(a, b) {
                Some(Ordering::Greater) => true,
                Some(_) => false,
                None => a != b,
            },
            (None, Some(_)) => true,
            _ => false,
        };

    Ok(AgentUpgradeResult {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        ok,
        command: plan.display,
        before_version,
        after_version,
        after_raw,
        upgraded,
        output: combined_output,
        error,
        elapsed_ms: started.elapsed().as_millis() as u64,
    })
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    let mut parts = Vec::new();
    let out = stdout.trim();
    let err = stderr.trim();
    if !out.is_empty() {
        parts.push(out);
    }
    if !err.is_empty() {
        parts.push(err);
    }
    let joined = parts.join("\n");
    if joined.chars().count() <= MAX_OUTPUT_CHARS {
        return joined;
    }
    let tail: String = joined
        .chars()
        .rev()
        .take(MAX_OUTPUT_CHARS)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…（仅保留末尾输出）\n{tail}")
}

fn first_line(raw: &str) -> String {
    first_nonempty_line(raw).unwrap_or_else(|| "未知错误".into())
}

fn first_nonempty_line(raw: &str) -> Option<String> {
    raw.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|s| s.chars().take(180).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::get};
    use tokio::net::TcpListener;

    #[test]
    fn extracts_semver_from_real_cli_outputs() {
        assert_eq!(extract_semver("codex-cli 0.177.4").as_deref(), Some("0.177.4"));
        assert_eq!(extract_semver("2.1.355 (Claude Code)").as_deref(), Some("2.1.355"));
        assert_eq!(extract_semver("1.6.3").as_deref(), Some("1.6.3"));
        assert_eq!(
            extract_semver("grok 2.0.15 (f5c6f2a85b5a, public 1.0.106) [unified]").as_deref(),
            Some("2.0.15")
        );
        assert_eq!(extract_semver("opencode v2.5.1").as_deref(), Some("2.5.1"));
        assert_eq!(extract_semver("rust-v0.114.0-beta.2+abc").as_deref(), Some("0.114.0-beta.2"));
        assert_eq!(extract_semver("192.168.1.1"), None);
        assert_eq!(extract_semver("no version here"), None);
    }

    #[test]
    fn compares_semver_with_prerelease() {
        assert_eq!(compare_versions("0.180.0", "0.177.4"), Some(Ordering::Greater));
        assert_eq!(compare_versions("2.1.357", "2.1.355"), Some(Ordering::Greater));
        assert_eq!(compare_versions("2.5.1", "v2.5.1"), Some(Ordering::Equal));
        assert_eq!(compare_versions("2.5.0", "2.5.1"), Some(Ordering::Less));
        assert_eq!(compare_versions("1.0.0", "1.0.0-beta.1"), Some(Ordering::Greater));
        assert_eq!(compare_versions("1.0.0-beta.10", "1.0.0-beta.2"), Some(Ordering::Greater));
    }

    #[test]
    fn detects_install_methods_from_paths() {
        assert_eq!(
            detect_install_method_from_paths(
                "codex",
                Path::new("/Users/u/.nvm/versions/node/v26.13.1/bin/codex"),
                Path::new("/Users/u/.nvm/versions/node/v26.13.1/lib/node_modules/@openai/codex/bin/codex.js"),
            ),
            InstallMethod::Npm("@openai/codex")
        );
        assert_eq!(
            detect_install_method_from_paths(
                "grok",
                Path::new("/opt/homebrew/bin/grok"),
                Path::new("/opt/homebrew/Caskroom/grok-build/2.0.15/agent-host-2.0.15-macos-aarch64"),
            ),
            InstallMethod::BrewCask("grok-build".into())
        );
        assert_eq!(
            detect_install_method_from_paths(
                "opencode",
                Path::new("/opt/homebrew/bin/opencode"),
                Path::new("/opt/homebrew/Cellar/opencode/2.5.1/bin/opencode"),
            ),
            InstallMethod::BrewFormula("opencode".into())
        );
        assert_eq!(
            detect_install_method_from_paths(
                "claude",
                Path::new("/Users/u/.local/bin/claude"),
                Path::new("/Users/u/.local/share/claude/versions/bundles/2.1.355/claude"),
            ),
            InstallMethod::NativeSelfUpdate { args: vec!["update".into()] }
        );
        assert_eq!(
            detect_install_method_from_paths(
                "antigravity",
                Path::new("/Users/u/.local/bin/agy"),
                Path::new("/Users/u/.local/bin/agy"),
            ),
            InstallMethod::NativeSelfUpdate { args: vec!["update".into()] }
        );
        assert_eq!(
            detect_install_method_from_paths(
                "gemini",
                Path::new("/Users/u/Library/pnpm/gemini"),
                Path::new("/Users/u/Library/pnpm/global/5/node_modules/@google/gemini-cli/bin/gemini"),
            ),
            InstallMethod::Pnpm("@google/gemini-cli")
        );
    }

    #[test]
    fn parses_brew_json_with_prefix_banner() {
        let cask_raw = "==> Downloading Homebrew API data\n{\"casks\":[{\"token\":\"grok-build\",\"version\":\"2.0.16\",\"homepage\":\"https://grok.com\"}]}";
        let cask = parse_brew_cask_json(cask_raw, "grok-build").unwrap();
        assert_eq!(cask.version, "2.0.16");
        assert_eq!(cask.source_label, "Homebrew Cask grok-build");

        let formula_raw = "{\"formulae\":[{\"name\":\"opencode\",\"versions\":{\"stable\":\"2.6.0\"},\"homepage\":\"https://opencode.ai\"}]}";
        let formula = parse_brew_formula_json(formula_raw, "opencode").unwrap();
        assert_eq!(formula.version, "2.6.0");
        assert_eq!(formula.source_label, "Homebrew opencode");
    }

    #[tokio::test]
    async fn fetches_npm_github_pypi_and_claude_from_mock_server() {
        let app = Router::new()
            .route(
                "/@openai/codex/latest",
                get(|| async { r#"{"name":"@openai/codex","version":"0.180.0"}"# }),
            )
            .route(
                "/claude-latest",
                get(|| async { "2.1.357\n" }),
            )
            .route(
                "/repos/anomalyco/opencode/releases/latest",
                get(|| async { r#"{"tag_name":"v2.6.1","html_url":"https://github.com/anomalyco/opencode/releases/tag/v2.6.1"}"# }),
            )
            .route(
                "/pypi/aider-chat/json",
                get(|| async { r#"{"info":{"version":"0.86.2"}}"# }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let base = format!("http://{addr}");
        let client = reqwest::Client::new();

        let npm = fetch_npm_latest(&client, &base, "@openai/codex").await.unwrap();
        assert_eq!(npm.version, "0.180.0");
        assert_eq!(npm.source_label, "npm @openai/codex");

        let claude = fetch_claude_latest(&client, &format!("{base}/claude-latest"), &base, "@anthropic-ai/claude-code")
            .await
            .unwrap();
        assert_eq!(claude.version, "2.1.357");
        assert_eq!(claude.source_label, "Anthropic 官方发布");

        let gh = fetch_github_latest(&client, &base, "anomalyco/opencode").await.unwrap();
        assert_eq!(gh.version, "2.6.1");
        assert_eq!(gh.release_url.as_deref(), Some("https://github.com/anomalyco/opencode/releases/tag/v2.6.1"));

        let pypi = fetch_pypi_latest(&client, &base, "aider-chat").await.unwrap();
        assert_eq!(pypi.version, "0.86.2");
        assert_eq!(pypi.source_label, "PyPI aider-chat");

        srv.abort();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn upgrades_mock_native_cli_and_detects_new_version() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-agent-upgrade-test-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ver_file = dir.join("ver.txt");
        std::fs::write(&ver_file, "1.0.0\n").unwrap();

        let script = dir.join("agy");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  cat \"{}\"\nelif [ \"$1\" = \"update\" ]; then\n  echo \"1.2.0\" > \"{}\"\n  echo \"Updated agy to 1.2.0\"\nelse\n  exit 1\nfi\n",
                ver_file.display(),
                ver_file.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let cfg = AgentConfig {
            id: "antigravity".into(),
            name: "Antigravity".into(),
            vendor: "Google".into(),
            builtin: true,
            enabled: true,
            driver: crate::agents::DriverKind::Acp,
            explorer_tier: None,
            command: Some(script.to_string_lossy().into_owned()),
            args: vec!["acp".into()],
            default_model: None,
            default_effort: None,
            custom_models: vec![],
        };

        let res = upgrade_agent(&cfg).await.unwrap();
        assert!(res.ok, "upgrade should succeed: {:?}", res.error);
        assert!(res.upgraded);
        assert_eq!(res.before_version.as_deref(), Some("1.0.0"));
        assert_eq!(res.after_version.as_deref(), Some("1.2.0"));
        assert!(res.output.contains("Updated agy to 1.2.0"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn engine_version_check_and_upgrade_roundtrip_and_invalidates_model_cache() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, Mutex};
        use crate::{Engine, EventSink};

        struct NoopSink;
        impl EventSink for NoopSink {
            fn emit(&self, _e: crate::EngineEvent) {}
        }

        let dir = std::env::temp_dir().join(format!("dp-engine-upgrade-test-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ver_file = dir.join("ver.txt");
        std::fs::write(&ver_file, "1.5.0\n").unwrap();

        let script = dir.join("agy");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then\n  cat \"{}\"\nelif [ \"$1\" = \"update\" ]; then\n  echo \"1.6.0\" > \"{}\"\n  echo \"upgraded\"\nelse\n  exit 0\nfi\n",
                ver_file.display(),
                ver_file.display()
            ),
        )
        .unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();

        let store = Arc::new(Mutex::new(devpulse_core::Store::open_in_memory().unwrap()));
        let engine = Engine::new(store, dir.join("data"), Arc::new(NoopSink));
        engine
            .agents_save(AgentConfig {
                id: "antigravity".into(),
                name: "Antigravity".into(),
                vendor: "Google".into(),
                builtin: true,
                enabled: true,
                driver: crate::agents::DriverKind::Acp,
                explorer_tier: None,
                command: Some(script.to_string_lossy().into_owned()),
                args: vec!["acp".into()],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();

        let before = engine.agents_check_versions(Some("antigravity")).await.unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].current_version.as_deref(), Some("1.5.0"));
        assert!(before[0].can_upgrade);
        assert_eq!(before[0].upgrade_command.as_deref(), Some("agy update"));

        let up = engine.agent_upgrade("antigravity").await.unwrap();
        assert!(up.ok);
        assert!(up.upgraded);
        assert_eq!(up.before_version.as_deref(), Some("1.5.0"));
        assert_eq!(up.after_version.as_deref(), Some("1.6.0"));

        let after = engine.agents_check_versions(Some("antigravity")).await.unwrap();
        assert_eq!(after[0].current_version.as_deref(), Some("1.6.0"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
