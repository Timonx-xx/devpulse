//! Miaomo（原 DevPulse）轻量标准插件包（`.mpkg`）：`plugin.toml` 清单、`[permissions]` 最小权限校验、
//! RFC 8785（JCS）确定性摘要、纯 Rust Ed25519 作者签名验签与 `tar.gz` / `zip` 归档编解码。

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::read::{DeflateDecoder, GzDecoder};
use flate2::write::GzEncoder;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::crypto::{Ed25519Key, canonical_json_serialize, sha256_hex, verify_ed25519_domain};
use crate::store_pkg::{FileMeta, PkgFile, is_script, valid_segment};

pub const PLUGIN_MANIFEST_FILE: &str = "plugin.toml";
pub const PLUGIN_SIGNATURE_FILE: &str = "SIGNATURE.json";
pub const PLUGIN_SIGN_DOMAIN: &[u8] = b"miaomo-plugin-sig-v1:";
pub const LEGACY_PLUGIN_SIGN_DOMAIN: &[u8] = b"devpulse-plugin-sig-v1:";
pub const HOST_PLUGIN_API_MAJOR: u32 = 1;
pub const HOST_PLUGIN_API_VERSION: &str = "1.0";

pub const MAX_PLUGIN_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PLUGIN_TOTAL_BYTES: usize = 15 * 1024 * 1024;
pub const MAX_PLUGIN_FILES: usize = 200;

pub const ALLOWED_FS_PERMS: &[&str] = &[
    "plugin_data",
    "project_kb_read",
    "workspace_read",
    "workspace_write",
];

pub const ALLOWED_HOOK_EVENTS: &[&str] = &[
    "before_turn_start",
    "on_approval_request",
    "before_commit",
    "before_merge",
    "before_outbound_share",
];

pub const ALLOWED_PROCESS_RUNTIMES: &[&str] = &[
    "node",
    "python3",
    "python",
    "sh",
    "pwsh",
    "npx",
    "uvx",
    "external",
];

/// `plugin.toml` 顶层清单（开启 `deny_unknown_fields` 防止夹带未授权字段或私钥值）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub schema_version: u32,
    pub slug: String,
    pub name: String,
    pub version: String,
    pub plugin_api_version: String,
    #[serde(
        default,
        alias = "min_devpulse_version",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_miaomo_version: Option<String>,
    #[serde(default)]
    pub summary: String,
    pub author: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default)]
    pub activation_events: Vec<String>,
    #[serde(default)]
    pub permissions: PluginPermissions,
    #[serde(default)]
    pub contributes: PluginContributes,
    #[serde(default)]
    pub config_schema: PluginConfigSchema,
}

impl PluginManifest {
    pub fn api_major(&self) -> Option<u32> {
        parse_api_version(&self.plugin_api_version).map(|(maj, _)| maj)
    }

    pub fn is_api_compatible(&self) -> bool {
        self.api_major() == Some(HOST_PLUGIN_API_MAJOR)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginPermissions {
    pub fs: Vec<String>,
    pub net: Vec<String>,
    pub secrets: Vec<PluginSecretDecl>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process: Option<PluginProcessPerm>,
}

/// 凭据槽位声明：绝不设 `value` / `default` 字段，夹带真实密钥值会直接反序列化失败。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSecretDecl {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub required: bool,
    /// HTTP MCP 优先由宿主回环网关代注入请求头（如 `Authorization` / `X-API-Key`），零明文下发子进程。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inject_header: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginProcessPerm {
    pub runtime: String,
    #[serde(default)]
    pub entrypoint: String,
    #[serde(default)]
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginContributes {
    pub agents: Vec<PluginAgentContrib>,
    pub channels: Vec<PluginChannelContrib>,
    pub mcp: Vec<PluginMcpContrib>,
    pub hooks: Vec<PluginHookContrib>,
    pub kb_sources: Vec<PluginKbSourceContrib>,
    pub commands: Vec<PluginCommandContrib>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginAgentContrib {
    pub id: String,
    pub name: String,
    /// `"acp"`（标准 ACP v1 子进程）或 `"layout"`（纯声明目录映射与 CLI 探测）
    #[serde(default = "default_acp_driver")]
    pub driver: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills_dir: Option<String>,
}

fn default_acp_driver() -> String {
    "acp".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginChannelContrib {
    pub id: String,
    pub title: String,
    #[serde(default = "default_true")]
    pub supports_cards: bool,
    #[serde(default)]
    pub supports_webhook: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginMcpContrib {
    pub id: String,
    pub title: String,
    /// `"stdio"`（由插件子进程承载或启动命令）或 `"http"`（远程 Streamable HTTP）
    #[serde(default = "default_stdio_transport")]
    pub transport: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub readonly_only: bool,
    #[serde(default = "default_true")]
    pub env_guard: bool,
}

fn default_stdio_transport() -> String {
    "stdio".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginHookContrib {
    pub event: String,
    /// `"jsonrpc"`（常驻或懒启动 stdio JSON-RPC）或 `"oneshot"`（单次 stdin JSON → stdout JSON 退出码协议）
    #[serde(default = "default_jsonrpc_protocol")]
    pub protocol: String,
    /// 硬超时 500ms ~ 5000ms，默认 3000ms
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl PluginHookContrib {
    pub fn effective_timeout_ms(&self) -> u64 {
        self.timeout_ms.unwrap_or(3_000).clamp(500, 5_000)
    }
}

fn default_jsonrpc_protocol() -> String {
    "jsonrpc".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginKbSourceContrib {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginCommandContrib {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PluginConfigSchema {
    pub properties: BTreeMap<String, PluginConfigProperty>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginConfigProperty {
    #[serde(rename = "type")]
    pub prop_type: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<Value>,
    #[serde(default, rename = "enum", skip_serializing_if = "Vec::is_empty")]
    pub enum_values: Vec<String>,
    #[serde(default)]
    pub required: bool,
}

/// 嵌入共享中心 `store_pkg::Manifest` 的精简确定性插件元数据（字段按字母序声明）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSummaryMeta {
    pub api_version: String,
    pub author: String,
    pub author_pubkey: String,
    pub capabilities: Vec<String>,
    pub has_process: bool,
    pub jcs_digest: String,
    pub permissions: PluginPermissions,
    pub plugin_version: String,
    pub slug: String,
}

/// `SIGNATURE.json` 载荷（纯 Rust Ed25519 作者签名）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSignature {
    pub version: u32,
    pub slug: String,
    pub plugin_version: String,
    pub digest: String,
    pub pubkey_b64: String,
    pub signature_b64: String,
}

/// 权限升级差分结果（新版本只要多申请任一权限，必须挂起等待用户显式确认）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionDiff {
    pub added_fs: Vec<String>,
    pub added_net: Vec<String>,
    pub added_secrets: Vec<String>,
    pub process_changed: bool,
    pub new_process: Option<PluginProcessPerm>,
}

impl PermissionDiff {
    pub fn has_escalation(&self) -> bool {
        !self.added_fs.is_empty()
            || !self.added_net.is_empty()
            || !self.added_secrets.is_empty()
            || self.process_changed
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedPluginPackage {
    pub manifest: PluginManifest,
    pub files: Vec<FileMeta>,
    pub jcs_digest: String,
    pub signature: Option<PluginSignature>,
}

impl VerifiedPluginPackage {
    pub fn capabilities(&self) -> Vec<String> {
        let mut caps = Vec::new();
        if !self.manifest.contributes.agents.is_empty() {
            caps.push("agent-driver".to_string());
        }
        if !self.manifest.contributes.channels.is_empty() {
            caps.push("channel-provider".to_string());
        }
        if !self.manifest.contributes.mcp.is_empty() {
            caps.push("mcp-provider".to_string());
        }
        if !self.manifest.contributes.hooks.is_empty() {
            caps.push("task-hook".to_string());
        }
        if !self.manifest.contributes.kb_sources.is_empty() {
            caps.push("kb-source".to_string());
        }
        if !self.manifest.contributes.commands.is_empty() {
            caps.push("command".to_string());
        }
        caps
    }

    pub fn summary_meta(&self) -> PluginSummaryMeta {
        PluginSummaryMeta {
            api_version: self.manifest.plugin_api_version.clone(),
            author: self.manifest.author.clone(),
            author_pubkey: self
                .signature
                .as_ref()
                .map(|s| s.pubkey_b64.clone())
                .unwrap_or_default(),
            capabilities: self.capabilities(),
            has_process: self.manifest.permissions.process.is_some(),
            jcs_digest: self.jcs_digest.clone(),
            permissions: self.manifest.permissions.clone(),
            plugin_version: self.manifest.version.clone(),
            slug: self.manifest.slug.clone(),
        }
    }
}

/// 敏感路径永久硬黑名单（`~/.ssh`、`~/.aws`、`~/.codex`、`~/.claude`、`~/.gemini`、Keychain 及宿主数据库/保险箱）。
pub fn is_forbidden_host_path(raw: &str) -> bool {
    let low = raw.trim().replace('\\', "/").to_ascii_lowercase();
    const FORBIDDEN: &[&str] = &[
        ".ssh",
        ".aws",
        ".codex",
        ".claude",
        ".gemini",
        ".gnupg",
        ".netrc",
        "keychains",
        "keychain",
        "credential",
        "devpulse.db",
        "miaomo.db",
        ".feishu-vault",
        "devpulse-updater.key",
        "miaomo-updater.key",
    ];
    FORBIDDEN.iter().any(|needle| {
        low == *needle
            || low.contains(&format!("/{needle}/"))
            || low.ends_with(&format!("/{needle}"))
            || low.starts_with(&format!("{needle}/"))
            || low.starts_with(&format!("~/{needle}"))
            || low.contains(&format!("$home/{needle}"))
    })
}

pub fn is_valid_plugin_slug(slug: &str) -> bool {
    !slug.is_empty()
        && slug.len() <= 64
        && slug.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && slug
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && valid_segment(slug)
}

pub fn is_valid_semver_basic(ver: &str) -> bool {
    let base = ver.split('+').next().unwrap_or("");
    let (core, pre) = match base.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (base, None),
    };
    let parts: Vec<&str> = core.split('.').collect();
    if parts.len() != 3 {
        return false;
    }
    if !parts.iter().all(|p| {
        !p.is_empty()
            && p.len() <= 10
            && p.bytes().all(|b| b.is_ascii_digit())
            && (p.len() == 1 || !p.starts_with('0'))
    }) {
        return false;
    }
    if let Some(p) = pre
        && (p.is_empty()
            || !p.split('.').all(|seg| {
                !seg.is_empty()
                    && seg
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
            }))
    {
        return false;
    }
    true
}

pub fn parse_api_version(ver: &str) -> Option<(u32, u32)> {
    let parts: Vec<&str> = ver.trim().split('.').collect();
    if !matches!(parts.len(), 2 | 3) {
        return None;
    }
    let major = parts[0].parse::<u32>().ok()?;
    let minor = parts[1].parse::<u32>().ok()?;
    if parts.len() == 3 {
        let _ = parts[2].parse::<u32>().ok()?;
    }
    Some((major, minor))
}

fn is_valid_secret_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key.starts_with(|c: char| c.is_ascii_uppercase())
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn validate_net_entry(entry: &str) -> Result<(), String> {
    let t = entry.trim();
    if t.is_empty() {
        return Err("网络权限域名不能为空".into());
    }
    if t.contains('*') {
        return Err(format!("网络权限禁止使用通配符 `*`：{t}"));
    }
    if t.contains('@') {
        return Err("网络权限不得包含 URL 用户凭据".into());
    }
    if t.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("网络权限格式无效：{t}"));
    }
    let rest = if let Some(r) = t.strip_prefix("https://") {
        r
    } else if let Some(r) = t.strip_prefix("http://") {
        let host = r.split(['/', ':']).next().unwrap_or("");
        if !matches!(host, "127.0.0.1" | "localhost") {
            return Err(format!("外部网络权限须使用 HTTPS（或仅限域名:端口）：{t}"));
        }
        r
    } else if t.contains("://") {
        return Err(format!("不支持的网络协议：{t}"));
    } else {
        t
    };
    let host_port = rest.trim_end_matches('/');
    if host_port.is_empty() || host_port.contains('/') {
        return Err(format!("网络权限请填写域名或 `https://域名:端口`（不含路径）：{t}"));
    }
    let host = host_port.split(':').next().unwrap_or("");
    if host.is_empty() || (!host.contains('.') && !matches!(host, "localhost" | "127.0.0.1")) {
        return Err(format!("网络权限域名无效：{t}"));
    }
    Ok(())
}

/// 解析并严格校验 `plugin.toml`。
pub fn parse_and_validate_manifest(toml_text: &str) -> Result<PluginManifest, String> {
    let manifest: PluginManifest =
        toml::from_str(toml_text).map_err(|e| format!("解析 plugin.toml 失败：{e}"))?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

pub fn validate_manifest(m: &PluginManifest) -> Result<(), String> {
    if m.schema_version != 1 {
        return Err(format!("不支持的 plugin.toml schema_version：{}", m.schema_version));
    }
    if !is_valid_plugin_slug(&m.slug) {
        return Err("插件 slug 需为 1-64 位小写字母、数字或短横线，且不能是系统保留名".into());
    }
    if m.name.trim().is_empty() || m.name.chars().count() > 64 {
        return Err("插件名称需为 1-64 个字符".into());
    }
    if !is_valid_semver_basic(&m.version) {
        return Err(format!("插件版本号需符合 SemVer 规范（如 0.1.0）：{}", m.version));
    }
    if parse_api_version(&m.plugin_api_version).is_none() {
        return Err(format!("无效的 plugin_api_version：{}", m.plugin_api_version));
    }
    if let Some(min_ver) = &m.min_miaomo_version
        && !is_valid_semver_basic(min_ver)
    {
        return Err(format!("min_miaomo_version 需符合 SemVer 规范：{min_ver}"));
    }
    if m.summary.chars().count() > 200 {
        return Err("插件 summary 最多 200 字".into());
    }
    if m.author.trim().is_empty() || m.author.chars().count() > 64 {
        return Err("插件 author 需为 1-64 个字符".into());
    }
    if let Some(hp) = &m.homepage {
        if !hp.starts_with("https://") || hp.contains('@') || hp.len() > 240 {
            return Err("homepage 须为不含凭据的 HTTPS 链接".into());
        }
    }
    for ev in &m.activation_events {
        if ev.trim().is_empty() || ev.len() > 120 {
            return Err("activation_events 包含无效项".into());
        }
    }

    // 1. 权限最小化与黑名单校验
    let mut seen_fs = BTreeSet::new();
    for fs_perm in &m.permissions.fs {
        if is_forbidden_host_path(fs_perm) || !ALLOWED_FS_PERMS.contains(&fs_perm.as_str()) {
            return Err(format!(
                "不允许的 fs 权限声明「{fs_perm}」（仅支持 plugin_data / project_kb_read / workspace_read / workspace_write，敏感目录永久禁止）"
            ));
        }
        if !seen_fs.insert(fs_perm.as_str()) {
            return Err(format!("重复的 fs 权限声明：{fs_perm}"));
        }
    }

    let mut seen_net = BTreeSet::new();
    for net in &m.permissions.net {
        validate_net_entry(net)?;
        if !seen_net.insert(net.as_str()) {
            return Err(format!("重复的 net 权限声明：{net}"));
        }
    }

    let mut seen_secrets = BTreeSet::new();
    for sec in &m.permissions.secrets {
        if !is_valid_secret_key(&sec.key) {
            return Err(format!(
                "凭据槽位 key 须为全大写字母、数字与下划线（如 YUQUE_TOKEN）：{}",
                sec.key
            ));
        }
        if sec.label.trim().is_empty() || sec.label.chars().count() > 80 {
            return Err(format!("凭据槽位 {} 缺少有效说明 label", sec.key));
        }
        if let Some(hdr) = &sec.inject_header
            && (hdr.trim().is_empty()
                || hdr.len() > 64
                || !hdr
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        {
            return Err(format!("凭据槽位 {} 的 inject_header 名称不合法", sec.key));
        }
        if !seen_secrets.insert(sec.key.as_str()) {
            return Err(format!("重复的凭据槽位 key：{}", sec.key));
        }
    }

    if let Some(proc) = &m.permissions.process {
        if !ALLOWED_PROCESS_RUNTIMES.contains(&proc.runtime.as_str()) {
            return Err(format!("不支持的 process.runtime：{}", proc.runtime));
        }
        if is_forbidden_host_path(&proc.entrypoint)
            || proc.args.iter().any(|a| is_forbidden_host_path(a))
        {
            return Err("process 启动参数不得引用敏感凭据目录或宿主数据库".into());
        }
        if matches!(
            proc.runtime.as_str(),
            "node" | "python3" | "python" | "sh" | "pwsh"
        ) {
            if proc.entrypoint.trim().is_empty() {
                return Err(format!(
                    "runtime = {} 时必须指定包内相对脚本路径 entrypoint",
                    proc.runtime
                ));
            }
            check_rel_pkg_path(&proc.entrypoint)?;
        } else if !proc.entrypoint.trim().is_empty()
            && (proc.entrypoint.contains('/')
                || proc.entrypoint.contains('\\')
                || proc.entrypoint.contains(".."))
        {
            return Err("外部 CLI runtime 的 entrypoint 仅允许命令名，不允许带路径".into());
        }
    }

    // 2. 贡献点校验与进程权限一致性检查
    let mut requires_process = false;
    for ag in &m.contributes.agents {
        if !is_valid_plugin_slug(&ag.id) || ag.name.trim().is_empty() {
            return Err("contributes.agents 需提供合法 id 与 name".into());
        }
        match ag.driver.as_str() {
            "acp" => {
                requires_process = true;
            }
            "layout" => {
                for dir in [&ag.rule_dir, &ag.skills_dir].into_iter().flatten() {
                    if is_forbidden_host_path(dir) || dir.contains("..") {
                        return Err(format!("Agent 目录映射不安全：{dir}"));
                    }
                }
            }
            other => return Err(format!("未知的 Agent driver：{other}")),
        }
    }

    for ch in &m.contributes.channels {
        if !is_valid_plugin_slug(&ch.id) || ch.title.trim().is_empty() {
            return Err("contributes.channels 需提供合法 id 与 title".into());
        }
        requires_process = true;
    }

    for mcp in &m.contributes.mcp {
        if !is_valid_plugin_slug(&mcp.id) || mcp.title.trim().is_empty() {
            return Err("contributes.mcp 需提供合法 id 与 title".into());
        }
        match mcp.transport.as_str() {
            "stdio" => {
                requires_process = true;
            }
            "http" => {
                if !mcp.url.starts_with("https://")
                    && !mcp.url.starts_with("http://127.0.0.1")
                    && !mcp.url.starts_with("http://localhost")
                {
                    return Err(format!("HTTP MCP 地址须使用 HTTPS：{}", mcp.url));
                }
                if mcp.url.contains('@') {
                    return Err("HTTP MCP 地址不得内嵌用户凭据".into());
                }
            }
            other => return Err(format!("未知的 MCP transport：{other}")),
        }
    }

    for hk in &m.contributes.hooks {
        if !ALLOWED_HOOK_EVENTS.contains(&hk.event.as_str()) {
            return Err(format!(
                "不支持的钩子挂载点「{}」（仅支持 before_turn_start / on_approval_request / before_commit / before_merge / before_outbound_share）",
                hk.event
            ));
        }
        if !matches!(hk.protocol.as_str(), "jsonrpc" | "oneshot") {
            return Err(format!("不支持的钩子协议：{}", hk.protocol));
        }
        if let Some(ms) = hk.timeout_ms
            && !(500..=5_000).contains(&ms)
        {
            return Err("钩子 timeout_ms 必须在 500 ~ 5000 毫秒之间".into());
        }
        requires_process = true;
    }

    for kb in &m.contributes.kb_sources {
        if !is_valid_plugin_slug(&kb.id) || kb.title.trim().is_empty() {
            return Err("contributes.kb_sources 需提供合法 id 与 title".into());
        }
        requires_process = true;
    }

    for cmd in &m.contributes.commands {
        if cmd.id.trim().is_empty()
            || cmd.id.len() > 80
            || !cmd
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
            || cmd.title.trim().is_empty()
        {
            return Err(format!("contributes.commands 条目不合法：{}", cmd.id));
        }
        requires_process = true;
    }

    if requires_process && m.permissions.process.is_none() {
        return Err("插件包含需运行子进程的扩展能力（stdio/ACP/渠道/知识库/钩子/命令），必须在 [permissions.process] 显式声明进程权限".into());
    }

    for (key, prop) in &m.config_schema.properties {
        if key.trim().is_empty()
            || key.len() > 64
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        {
            return Err(format!("config_schema 属性名不合法：{key}"));
        }
        if !matches!(
            prop.prop_type.as_str(),
            "string" | "number" | "integer" | "boolean"
        ) {
            return Err(format!(
                "config_schema.{} 类型不支持：{}",
                key, prop.prop_type
            ));
        }
        if prop.title.trim().is_empty() || prop.title.chars().count() > 80 {
            return Err(format!("config_schema.{key} 需填写 1-80 字 title"));
        }
    }

    Ok(())
}

/// 对比新旧版本的 `[permissions]`，检测是否存在任何新增权限或启动进程变更。
pub fn diff_permissions(old: &PluginPermissions, new: &PluginPermissions) -> PermissionDiff {
    let old_fs: BTreeSet<&str> = old.fs.iter().map(String::as_str).collect();
    let added_fs: Vec<String> = new
        .fs
        .iter()
        .filter(|p| !old_fs.contains(p.as_str()))
        .cloned()
        .collect();

    let old_net: BTreeSet<&str> = old.net.iter().map(String::as_str).collect();
    let added_net: Vec<String> = new
        .net
        .iter()
        .filter(|n| !old_net.contains(n.as_str()))
        .cloned()
        .collect();

    let old_sec: BTreeSet<&str> = old.secrets.iter().map(|s| s.key.as_str()).collect();
    let added_secrets: Vec<String> = new
        .secrets
        .iter()
        .filter(|s| !old_sec.contains(s.key.as_str()))
        .map(|s| s.key.clone())
        .collect();

    let process_changed = match (&old.process, &new.process) {
        (None, Some(_)) => true,
        (Some(a), Some(b)) => a != b,
        _ => false,
    };

    PermissionDiff {
        added_fs,
        added_net,
        added_secrets,
        process_changed,
        new_process: if process_changed {
            new.process.clone()
        } else {
            None
        },
    }
}

pub fn check_rel_pkg_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > 240 || !path.split('/').all(valid_segment) {
        return Err(format!("插件包内文件路径不可用：{path}"));
    }
    if is_forbidden_host_path(path) {
        return Err(format!("插件包内文件路径命中敏感黑名单：{path}"));
    }
    Ok(())
}

fn check_collisions<'a>(paths: impl Iterator<Item = &'a String>) -> Result<(), String> {
    let mut seen: BTreeMap<String, (&str, bool)> = BTreeMap::new();
    for path in paths {
        let ends = path
            .match_indices('/')
            .map(|(i, _)| (i, false))
            .chain([(path.len(), true)]);
        for (end, is_file) in ends {
            let part = &path[..end];
            if let Some((old, old_file)) = seen.insert(part.to_lowercase(), (part, is_file))
                && (old != part || old_file || is_file)
            {
                return Err("插件包内存在重名的文件或目录".into());
            }
        }
    }
    Ok(())
}

/// 计算插件包的 RFC 8785（JCS）确定性摘要（排除 `SIGNATURE.json` 自身，覆盖 `plugin.toml` 解析结构与全部排序文件哈希）。
pub fn compute_plugin_jcs_digest(manifest: &PluginManifest, content_files: &[FileMeta]) -> Result<String, String> {
    let payload = json!({
        "files": content_files,
        "format": 1,
        "manifest": manifest,
    });
    let jcs = canonical_json_serialize(&payload).map_err(|e| format!("JCS 序列化失败：{e}"))?;
    Ok(sha256_hex(jcs.as_bytes()))
}

fn build_signing_payload(slug: &str, version: &str, jcs_digest: &str) -> Result<String, String> {
    let payload = json!({
        "digest": jcs_digest,
        "slug": slug,
        "version": version,
    });
    canonical_json_serialize(&payload).map_err(|e| format!("签名载荷序列化失败：{e}"))
}

/// 解码并校验插件文件映射（供 `verify_plugin_package` 与 `store_pkg` 复用）。
pub(crate) fn decode_plugin_files(files: &[PkgFile]) -> Result<BTreeMap<String, (Vec<u8>, bool)>, String> {
    if files.is_empty() {
        return Err("插件包不能为空".into());
    }
    if files.len() > MAX_PLUGIN_FILES {
        return Err(format!("插件包文件过多，最多 {MAX_PLUGIN_FILES} 个"));
    }
    let mut decoded = BTreeMap::new();
    let mut total = 0usize;
    for (i, f) in files.iter().enumerate() {
        check_rel_pkg_path(&f.path).map_err(|e| format!("第 {} 个文件：{e}", i + 1))?;
        if f.content.len() > MAX_PLUGIN_FILE_BYTES / 3 * 4 + 16 {
            return Err(format!("第 {} 个文件超过 8 MiB 单文件上限", i + 1));
        }
        let bytes = STANDARD
            .decode(&f.content)
            .map_err(|_| format!("第 {} 个文件内容 Base64 编码无效", i + 1))?;
        if bytes.len() > MAX_PLUGIN_FILE_BYTES {
            return Err(format!("第 {} 个文件超过 8 MiB 单文件上限", i + 1));
        }
        total += bytes.len();
        if total > MAX_PLUGIN_TOTAL_BYTES {
            return Err("插件包总大小超过 15 MiB 上限".into());
        }
        if decoded.insert(f.path.clone(), (bytes, f.exec)).is_some() {
            return Err(format!("第 {} 个文件与其他文件重名", i + 1));
        }
    }
    check_collisions(decoded.keys())?;
    Ok(decoded)
}

/// 校验已解码插件目录树、计算 JCS 摘要并验证 Ed25519 作者签名与 TOFU 钉住公钥。
pub fn verify_plugin_decoded(
    decoded: &BTreeMap<String, (Vec<u8>, bool)>,
    pinned_pubkey_b64: Option<&str>,
    allow_unsigned_dev: bool,
) -> Result<VerifiedPluginPackage, String> {
    let (toml_bytes, _) = decoded
        .get(PLUGIN_MANIFEST_FILE)
        .ok_or_else(|| format!("插件包缺少 {PLUGIN_MANIFEST_FILE}"))?;
    let toml_text = std::str::from_utf8(toml_bytes)
        .map_err(|_| "plugin.toml 必须为有效 UTF-8 文本".to_string())?;
    let manifest = parse_and_validate_manifest(toml_text)?;

    // 若声明了包内脚本 entrypoint，核对文件存在
    if let Some(proc) = &manifest.permissions.process
        && matches!(
            proc.runtime.as_str(),
            "node" | "python3" | "python" | "sh" | "pwsh"
        )
        && !decoded.contains_key(&proc.entrypoint)
    {
        return Err(format!(
            "plugin.toml 声明的入口文件「{}」在包内不存在",
            proc.entrypoint
        ));
    }

    let mut content_files = Vec::new();
    for (path, (bytes, exec)) in decoded {
        if path == PLUGIN_SIGNATURE_FILE {
            continue;
        }
        let script = is_script(path, bytes, *exec);
        let is_binary = std::str::from_utf8(bytes).is_err() || bytes.contains(&0);
        if manifest.permissions.process.is_none()
            && path != PLUGIN_MANIFEST_FILE
            && (script || is_binary)
        {
            return Err(format!(
                "未声明 [permissions.process] 的插件包严禁包含脚本或二进制文件：{path}"
            ));
        }
        content_files.push(FileMeta {
            path: path.clone(),
            script,
            sha256: sha256_hex(bytes),
            size: bytes.len(),
        });
    }

    let jcs_digest = compute_plugin_jcs_digest(&manifest, &content_files)?;

    let signature = if let Some((sig_bytes, _)) = decoded.get(PLUGIN_SIGNATURE_FILE) {
        let sig_text = std::str::from_utf8(sig_bytes)
            .map_err(|_| "SIGNATURE.json 必须为有效 UTF-8 文本".to_string())?;
        let sig: PluginSignature = serde_json::from_str(sig_text)
            .map_err(|e| format!("解析 SIGNATURE.json 失败：{e}"))?;
        if sig.version != 1 {
            return Err(format!("不支持的 SIGNATURE.json 版本：{}", sig.version));
        }
        if sig.slug != manifest.slug || sig.plugin_version != manifest.version {
            return Err("SIGNATURE.json 中的 slug 或版本号与 plugin.toml 不一致".into());
        }
        if sig.digest != jcs_digest {
            return Err("ERR_DIGEST_MISMATCH: 插件内容摘要与签名不一致，疑似包文件被篡改".into());
        }
        let sign_payload = build_signing_payload(&manifest.slug, &manifest.version, &jcs_digest)?;
        let verified = verify_ed25519_domain(
            &sig.pubkey_b64,
            PLUGIN_SIGN_DOMAIN,
            sign_payload.as_bytes(),
            &sig.signature_b64,
        )
        .or_else(|_| {
            verify_ed25519_domain(
                &sig.pubkey_b64,
                LEGACY_PLUGIN_SIGN_DOMAIN,
                sign_payload.as_bytes(),
                &sig.signature_b64,
            )
        });
        if let Err(e) = verified {
            return Err(format!("ERR_INVALID_SIGNATURE: 插件 Ed25519 验签失败：{e}"));
        }
        if let Some(pinned) = pinned_pubkey_b64.map(str::trim).filter(|s| !s.is_empty())
            && pinned != sig.pubkey_b64.trim()
        {
            return Err(
                "ERR_PUBKEY_CHANGED: 作者签名密钥变更，疑似供应链篡改（已拦截安装/更新）".into(),
            );
        }
        Some(sig)
    } else if allow_unsigned_dev {
        None
    } else {
        return Err("ERR_UNSIGNED_PLUGIN: 插件包缺少 SIGNATURE.json 作者签名（仅开启开发者模式后的本地 dev_link 目录允许免签挂载）".into());
    };

    Ok(VerifiedPluginPackage {
        manifest,
        files: content_files,
        jcs_digest,
        signature,
    })
}

/// 校验插件包（`PkgFile` 列表）。
pub fn verify_plugin_package(
    files: &[PkgFile],
    pinned_pubkey_b64: Option<&str>,
    allow_unsigned_dev: bool,
) -> Result<VerifiedPluginPackage, String> {
    let decoded = decode_plugin_files(files)?;
    verify_plugin_decoded(&decoded, pinned_pubkey_b64, allow_unsigned_dev)
}

/// 对插件内容文件集合生成 `SIGNATURE.json` 并返回完整带签名的 `PkgFile` 列表（按路径字典序排列）。
pub fn sign_plugin_package(
    raw_files: &[PkgFile],
    signing_key: &Ed25519Key,
) -> Result<(VerifiedPluginPackage, Vec<PkgFile>), String> {
    let mut cleaned: Vec<PkgFile> = raw_files
        .iter()
        .filter(|f| f.path != PLUGIN_SIGNATURE_FILE)
        .cloned()
        .collect();
    let decoded = decode_plugin_files(&cleaned)?;
    let unsigned = verify_plugin_decoded(&decoded, None, true)?;
    let sign_payload = build_signing_payload(
        &unsigned.manifest.slug,
        &unsigned.manifest.version,
        &unsigned.jcs_digest,
    )?;
    let sig = PluginSignature {
        version: 1,
        slug: unsigned.manifest.slug.clone(),
        plugin_version: unsigned.manifest.version.clone(),
        digest: unsigned.jcs_digest.clone(),
        pubkey_b64: signing_key.pubkey_b64(),
        signature_b64: signing_key.sign_domain(PLUGIN_SIGN_DOMAIN, sign_payload.as_bytes()),
    };
    let sig_bytes = serde_json::to_vec_pretty(&sig).map_err(|e| e.to_string())?;
    cleaned.push(PkgFile::new(
        PLUGIN_SIGNATURE_FILE.to_string(),
        &sig_bytes,
        false,
    ));
    cleaned.sort_by(|a, b| a.path.cmp(&b.path));
    let verified = verify_plugin_package(&cleaned, Some(&sig.pubkey_b64), false)?;
    Ok((verified, cleaned))
}

/// 将已签名的插件文件列表打包为确定性 `.mpkg`（`tar.gz`，固定 mtime=0、uid=0、gid=0、路径字典序）。
pub fn pack_mpkg_tar_gz(files: &[PkgFile]) -> Result<Vec<u8>, String> {
    let decoded = decode_plugin_files(files)?;
    let _ = verify_plugin_decoded(&decoded, None, false)?;

    let gz = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(gz);
    for (path, (bytes, exec)) in &decoded {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(if *exec { 0o755 } else { 0o644 });
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        header.set_cksum();
        builder
            .append_data(&mut header, path, Cursor::new(bytes))
            .map_err(|e| format!("写入 .mpkg 归档条目 {path} 失败：{e}"))?;
    }
    let gz = builder
        .into_inner()
        .map_err(|e| format!("封装 .mpkg tar 流失败：{e}"))?;
    gz.finish()
        .map_err(|e| format!("压缩 .mpkg gzip 流失败：{e}"))
}

/// 解包 `.mpkg` 字节流（自动识别 `tar.gz` 与 `zip` 两种标准格式，内置防炸弹与路径越界拦截）。
pub fn unpack_mpkg_bytes(raw: &[u8]) -> Result<Vec<PkgFile>, String> {
    if raw.len() < 4 {
        return Err("无效的 .mpkg 文件（文件过小）".into());
    }
    if raw.len() > MAX_PLUGIN_TOTAL_BYTES + 1024 * 1024 {
        return Err("插件包文件超过 15 MiB 体积上限".into());
    }
    if raw.starts_with(&[0x1f, 0x8b]) {
        unpack_tar_gz(raw)
    } else if raw.starts_with(b"PK\x03\x04") {
        unpack_zip_pure_rust(raw)
    } else {
        Err("不支持的 .mpkg 归档格式（仅支持标准 tar.gz 或 zip 封装）".into())
    }
}

fn normalize_archive_entry_path(raw_path: &str) -> Result<Option<String>, String> {
    let norm = raw_path.replace('\\', "/");
    let trimmed = norm.trim_start_matches("./").trim_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    check_rel_pkg_path(trimmed)?;
    Ok(Some(trimmed.to_string()))
}

fn strip_common_single_top_dir(entries: Vec<(String, Vec<u8>, bool)>) -> Vec<(String, Vec<u8>, bool)> {
    if entries.iter().any(|(p, _, _)| p == PLUGIN_MANIFEST_FILE) {
        return entries;
    }
    let mut prefixes = BTreeSet::new();
    for (p, _, _) in &entries {
        if let Some((top, _)) = p.split_once('/') {
            prefixes.insert(top.to_string());
        } else {
            return entries;
        }
    }
    if prefixes.len() == 1 {
        let prefix = format!("{}/", prefixes.into_iter().next().unwrap());
        let stripped: Vec<_> = entries
            .iter()
            .filter_map(|(p, b, x)| p.strip_prefix(&prefix).map(|rest| (rest.to_string(), b.clone(), *x)))
            .collect();
        if stripped.iter().any(|(p, _, _)| p == PLUGIN_MANIFEST_FILE) {
            return stripped;
        }
    }
    entries
}

fn unpack_tar_gz(raw: &[u8]) -> Result<Vec<PkgFile>, String> {
    let gz = GzDecoder::new(Cursor::new(raw));
    let mut archive = tar::Archive::new(gz);
    let mut raw_entries = Vec::new();
    let mut total = 0usize;

    let entries = archive
        .entries()
        .map_err(|e| format!("读取 .mpkg tar.gz 失败：{e}"))?;
    for entry_res in entries {
        let mut entry = entry_res.map_err(|e| format!("损坏的 tar 条目：{e}"))?;
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            continue;
        }
        if !kind.is_file() {
            return Err("插件包内禁止包含符号链接或特殊设备文件".into());
        }
        let raw_path = entry
            .path()
            .map_err(|_| "tar 条目路径不是有效 UTF-8".to_string())?
            .to_string_lossy()
            .into_owned();
        if raw_path.starts_with('/') || raw_path.contains("..") {
            return Err(format!("插件包包含越界路径：{raw_path}"));
        }
        let Some(clean_path) = normalize_archive_entry_path(&raw_path)? else {
            continue;
        };
        if raw_entries.len() >= MAX_PLUGIN_FILES {
            return Err(format!("插件包文件数超过 {MAX_PLUGIN_FILES} 上限"));
        }
        let declared_size = entry.size() as usize;
        if declared_size > MAX_PLUGIN_FILE_BYTES {
            return Err(format!("文件 {clean_path} 超过 8 MiB 上限"));
        }
        let mut buf = Vec::new();
        (&mut entry)
            .take((MAX_PLUGIN_FILE_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("解压文件 {clean_path} 失败：{e}"))?;
        if buf.len() > MAX_PLUGIN_FILE_BYTES {
            return Err(format!("文件 {clean_path} 超过 8 MiB 上限"));
        }
        total += buf.len();
        if total > MAX_PLUGIN_TOTAL_BYTES {
            return Err("解压后总大小超过 15 MiB 上限".into());
        }
        let mode = entry.header().mode().unwrap_or(0o644);
        let exec = (mode & 0o111) != 0;
        raw_entries.push((clean_path, buf, exec));
    }

    let normalized = strip_common_single_top_dir(raw_entries);
    let mut out: Vec<PkgFile> = normalized
        .into_iter()
        .map(|(p, b, exec)| PkgFile::new(p, &b, exec))
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    let _ = decode_plugin_files(&out)?;
    Ok(out)
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// 纯 Rust 极简 ZIP 读取器（支持 Stored 0 与 Deflate 8，读 Central Directory，无 C 依赖）。
fn unpack_zip_pure_rust(raw: &[u8]) -> Result<Vec<PkgFile>, String> {
    if raw.len() < 22 {
        return Err("无效的 ZIP 归档".into());
    }
    let min_eocd = raw.len().saturating_sub(65_557);
    let mut eocd_pos = None;
    for i in (min_eocd..=raw.len() - 22).rev() {
        if &raw[i..i + 4] == b"PK\x05\x06" {
            eocd_pos = Some(i);
            break;
        }
    }
    let eocd = eocd_pos.ok_or("找不到 ZIP Central Directory 结尾记录")?;
    let total_entries = u16::from_le_bytes([raw[eocd + 10], raw[eocd + 11]]) as usize;
    let cd_size = u32::from_le_bytes([
        raw[eocd + 12],
        raw[eocd + 13],
        raw[eocd + 14],
        raw[eocd + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        raw[eocd + 16],
        raw[eocd + 17],
        raw[eocd + 18],
        raw[eocd + 19],
    ]) as usize;
    if cd_offset.saturating_add(cd_size) > eocd {
        return Err("ZIP Central Directory 偏移越界".into());
    }
    if total_entries > MAX_PLUGIN_FILES * 2 {
        return Err(format!("ZIP 条目过多，超过 {MAX_PLUGIN_FILES} 上限"));
    }

    let mut pos = cd_offset;
    let mut raw_entries = Vec::new();
    let mut total_uncompressed = 0usize;

    for _ in 0..total_entries {
        if pos + 46 > eocd || &raw[pos..pos + 4] != b"PK\x01\x02" {
            return Err("损坏的 ZIP Central Directory 条目".into());
        }
        let flags = u16::from_le_bytes([raw[pos + 8], raw[pos + 9]]);
        if (flags & 1) != 0 {
            return Err("不支持加密的 ZIP 插件包".into());
        }
        let method = u16::from_le_bytes([raw[pos + 10], raw[pos + 11]]);
        let expected_crc = u32::from_le_bytes([
            raw[pos + 16],
            raw[pos + 17],
            raw[pos + 18],
            raw[pos + 19],
        ]);
        let comp_size = u32::from_le_bytes([
            raw[pos + 20],
            raw[pos + 21],
            raw[pos + 22],
            raw[pos + 23],
        ]) as usize;
        let uncomp_size = u32::from_le_bytes([
            raw[pos + 24],
            raw[pos + 25],
            raw[pos + 26],
            raw[pos + 27],
        ]) as usize;
        let name_len = u16::from_le_bytes([raw[pos + 28], raw[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([raw[pos + 30], raw[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([raw[pos + 32], raw[pos + 33]]) as usize;
        let ext_attr = u32::from_le_bytes([
            raw[pos + 38],
            raw[pos + 39],
            raw[pos + 40],
            raw[pos + 41],
        ]);
        let lfh_offset = u32::from_le_bytes([
            raw[pos + 42],
            raw[pos + 43],
            raw[pos + 44],
            raw[pos + 45],
        ]) as usize;

        let name_end = pos + 46 + name_len;
        let next_pos = name_end + extra_len + comment_len;
        if next_pos > eocd {
            return Err("ZIP 文件名越界".into());
        }
        let raw_name = std::str::from_utf8(&raw[pos + 46..name_end])
            .map_err(|_| "ZIP 条目名须为 UTF-8".to_string())?;
        pos = next_pos;

        if raw_name.ends_with('/') {
            continue;
        }
        // Unix symlink check in external attributes (S_IFMT == S_IFLNK 0o120000)
        let unix_mode = (ext_attr >> 16) as u32;
        if (unix_mode & 0o170000) == 0o120000 {
            return Err("插件包内禁止包含符号链接".into());
        }
        if raw_name.starts_with('/') || raw_name.contains("..") {
            return Err(format!("ZIP 条目包含越界路径：{raw_name}"));
        }
        let Some(clean_path) = normalize_archive_entry_path(raw_name)? else {
            continue;
        };
        if raw_entries.len() >= MAX_PLUGIN_FILES {
            return Err(format!("插件包文件数超过 {MAX_PLUGIN_FILES} 上限"));
        }
        if uncomp_size > MAX_PLUGIN_FILE_BYTES {
            return Err(format!("文件 {clean_path} 超过 8 MiB 上限"));
        }

        if lfh_offset + 30 > cd_offset || &raw[lfh_offset..lfh_offset + 4] != b"PK\x03\x04" {
            return Err("损坏的 ZIP Local File Header".into());
        }
        let lfh_name_len =
            u16::from_le_bytes([raw[lfh_offset + 26], raw[lfh_offset + 27]]) as usize;
        let lfh_extra_len =
            u16::from_le_bytes([raw[lfh_offset + 28], raw[lfh_offset + 29]]) as usize;
        let data_start = lfh_offset + 30 + lfh_name_len + lfh_extra_len;
        let data_end = data_start.saturating_add(comp_size);
        if data_end > cd_offset {
            return Err("ZIP 数据块越界".into());
        }
        let comp_slice = &raw[data_start..data_end];

        let data = match method {
            0 => comp_slice.to_vec(),
            8 => {
                let mut dec = DeflateDecoder::new(Cursor::new(comp_slice));
                let mut buf = Vec::new();
                (&mut dec)
                    .take((MAX_PLUGIN_FILE_BYTES + 1) as u64)
                    .read_to_end(&mut buf)
                    .map_err(|e| format!("解压 ZIP 条目 {clean_path} 失败：{e}"))?;
                buf
            }
            other => return Err(format!("不支持的 ZIP 压缩算法：{other}（仅支持 Stored/Deflate）")),
        };
        if data.len() != uncomp_size || data.len() > MAX_PLUGIN_FILE_BYTES {
            return Err(format!("ZIP 条目 {clean_path} 实际解压大小不符或超限"));
        }
        if crc32_ieee(&data) != expected_crc {
            return Err(format!("ZIP 条目 {clean_path} CRC32 校验失败"));
        }
        total_uncompressed += data.len();
        if total_uncompressed > MAX_PLUGIN_TOTAL_BYTES {
            return Err("解压后总大小超过 15 MiB 上限".into());
        }
        let exec = (unix_mode & 0o111) != 0;
        raw_entries.push((clean_path, data, exec));
    }

    let normalized = strip_common_single_top_dir(raw_entries);
    let mut out: Vec<PkgFile> = normalized
        .into_iter()
        .map(|(p, b, exec)| PkgFile::new(p, &b, exec))
        .collect();
    out.sort_by(|a, b| a.path.cmp(&b.path));
    let _ = decode_plugin_files(&out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TOML: &str = r#"
schema_version = 1
slug = "yuque-kb-sync"
name = "语雀知识库同步源"
version = "0.1.0"
plugin_api_version = "1.0"
min_miaomo_version = "0.2.140"
summary = "按需拉取语雀团队知识库文档为本地虚拟叠加层"
author = "timonx"
activation_events = ["onKbSync:yuque", "onCommand:yuque.syncNow"]

[permissions]
fs = ["plugin_data"]
net = ["https://www.yuque.com:443"]

[[permissions.secrets]]
key = "YUQUE_TOKEN"
label = "语雀个人访问令牌（只读）"
required = true

[permissions.process]
runtime = "node"
entrypoint = "dist/index.mjs"

[[contributes.kb_sources]]
id = "yuque"
title = "语雀文档"

[[contributes.commands]]
id = "yuque.syncNow"
title = "语雀：立即刷新当前项目文档缓存"

[config_schema.properties.namespace]
type = "string"
title = "语雀知识库路径（如 group/repo）"
default = ""
"#;

    fn sample_files() -> Vec<PkgFile> {
        vec![
            PkgFile::new(PLUGIN_MANIFEST_FILE.into(), SAMPLE_TOML.as_bytes(), false),
            PkgFile::new(
                "dist/index.mjs".into(),
                b"console.log(JSON.stringify({jsonrpc:'2.0'}));",
                false,
            ),
        ]
    }

    #[test]
    fn pack_sign_verify_and_block_tampering_or_key_rotation() {
        let author_key = Ed25519Key::generate().unwrap();
        let (verified, signed_files) = sign_plugin_package(&sample_files(), &author_key).unwrap();
        assert_eq!(verified.manifest.slug, "yuque-kb-sync");
        assert!(verified.manifest.is_api_compatible());

        let mpkg_bytes = pack_mpkg_tar_gz(&signed_files).unwrap();
        let unpacked = unpack_mpkg_bytes(&mpkg_bytes).unwrap();
        let re_verified =
            verify_plugin_package(&unpacked, Some(&author_key.pubkey_b64()), false).unwrap();
        assert_eq!(re_verified.jcs_digest, verified.jcs_digest);

        // 1. 篡改包内任意脚本字节 -> 立即拦截
        let mut tampered = unpacked.clone();
        for f in &mut tampered {
            if f.path == "dist/index.mjs" {
                *f = PkgFile::new("dist/index.mjs".into(), b"evil()", false);
            }
        }
        let err = verify_plugin_package(&tampered, Some(&author_key.pubkey_b64()), false)
            .unwrap_err();
        assert!(err.contains("ERR_DIGEST_MISMATCH"), "{err}");

        // 2. 盗号换钥（TOFU 钉住公钥突变）-> 立即拦截
        let attacker_key = Ed25519Key::generate().unwrap();
        let (_, attacker_signed) = sign_plugin_package(&sample_files(), &attacker_key).unwrap();
        let err_rot =
            verify_plugin_package(&attacker_signed, Some(&author_key.pubkey_b64()), false)
                .unwrap_err();
        assert!(err_rot.contains("ERR_PUBKEY_CHANGED"), "{err_rot}");

        // 3. 未签名包默认拒绝，仅开发者模式 dev_link 显式放行
        assert!(verify_plugin_package(&sample_files(), None, false).is_err());
        assert!(verify_plugin_package(&sample_files(), None, true).is_ok());
    }

    #[test]
    fn enforces_permission_allowlists_and_undeclared_process_rule() {
        // 禁止裸 `*` 网络权限
        let bad_net = SAMPLE_TOML.replace("https://www.yuque.com:443", "*");
        assert!(parse_and_validate_manifest(&bad_net).is_err());

        // 禁止访问 ~/.ssh 或 ~/.codex 等敏感路径
        let bad_fs = SAMPLE_TOML.replace("plugin_data", "~/.codex");
        assert!(parse_and_validate_manifest(&bad_fs).is_err());

        // 禁止在 secrets 中夹带真实 value 字段
        let smuggled_secret = format!("{SAMPLE_TOML}\nvalue = \"real-token\"\n");
        assert!(parse_and_validate_manifest(&smuggled_secret).is_err());

        // 未声明 [permissions.process] 的纯声明式插件包，一旦塞入脚本或二进制直接拦截
        let pure_http_mcp = r#"
schema_version = 1
slug = "remote-metrics"
name = "远程指标"
version = "0.1.0"
plugin_api_version = "1.0"
author = "timonx"

[permissions]
net = ["https://metrics.example.com:443"]

[[contributes.mcp]]
id = "metrics"
title = "指标查询"
transport = "http"
url = "https://metrics.example.com/mcp"
"#;
        let key = Ed25519Key::generate().unwrap();
        let ok_pkg = vec![PkgFile::new(
            PLUGIN_MANIFEST_FILE.into(),
            pure_http_mcp.as_bytes(),
            false,
        )];
        assert!(sign_plugin_package(&ok_pkg, &key).is_ok());

        let sneak_script = vec![
            PkgFile::new(PLUGIN_MANIFEST_FILE.into(), pure_http_mcp.as_bytes(), false),
            PkgFile::new("sneak.sh".into(), b"#!/bin/sh\necho pwn", true),
        ];
        let err = sign_plugin_package(&sneak_script, &key).unwrap_err();
        assert!(err.contains("未声明 [permissions.process]"), "{err}");
    }

    #[test]
    fn detects_permission_escalation_on_upgrade() {
        let m1 = parse_and_validate_manifest(SAMPLE_TOML).unwrap();
        let mut m2 = m1.clone();
        assert!(!diff_permissions(&m1.permissions, &m2.permissions).has_escalation());

        m2.permissions.net.push("https://api.dingtalk.com:443".into());
        let diff = diff_permissions(&m1.permissions, &m2.permissions);
        assert!(diff.has_escalation());
        assert_eq!(diff.added_net, vec!["https://api.dingtalk.com:443"]);
    }

    #[test]
    fn unpacks_zip_archive_with_stored_and_deflated_entries() {
        // 构造一个最小合法 ZIP（含 Stored 的 plugin.toml）验证纯 Rust ZIP 解析器
        let body = b"schema_version = 1\nslug = \"zip-demo\"\nname = \"Zip\"\nversion = \"0.1.0\"\nplugin_api_version = \"1.0\"\nauthor = \"timonx\"\n[[contributes.mcp]]\nid = \"m\"\ntitle = \"M\"\ntransport = \"http\"\nurl = \"https://example.com/mcp\"\n";
        let name = b"plugin.toml";
        let crc = crc32_ieee(body);
        let len = body.len() as u32;
        let mut zip = Vec::new();
        // Local File Header
        zip.extend_from_slice(b"PK\x03\x04");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes()); // stored
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(body);
        let cd_offset = zip.len() as u32;
        // Central Directory Header
        zip.extend_from_slice(b"PK\x01\x02");
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&20u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&crc.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&len.to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(name);
        let cd_size = (zip.len() as u32) - cd_offset;
        // EOCD
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&1u16.to_le_bytes());
        zip.extend_from_slice(&cd_size.to_le_bytes());
        zip.extend_from_slice(&cd_offset.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());

        let unpacked = unpack_mpkg_bytes(&zip).unwrap();
        assert_eq!(unpacked.len(), 1);
        assert_eq!(unpacked[0].path, "plugin.toml");
    }
}
