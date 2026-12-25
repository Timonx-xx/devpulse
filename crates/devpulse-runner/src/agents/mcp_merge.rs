//! 统一 MCP 合并、别名消解、Parse-Time 零凭据本机配置解析与 Codex 同名冲突保护。
//!
//! 解决以下工程缺陷与边界约束：
//! - **D1（Codex 同名按字段合并导致启动失败）**：用户本机配置了同名 MCP（如 stdio 版 `devpulse_kb` / `pds`），
//!   DevPulse 再注入 URL 版时，通过稳定别名（如 `devpulse_kb_2`）与会话级停用原条目（`enabled = false`）彻底避免字段混合；
//!   若 Codex 首次 `thread/start` 仍因 `mcp_servers.<name>` 报错，自动递增别名重试一次。
//! - **三驱动统一合并**：Codex / Claude / ACP 统一经由 `merge_mcp_servers` 消解重名与同目标重复，
//!   消除自定义连接器在三条路径上“跳过 / 覆盖 / 重复追加”的不一致，并按 ASCII 字典序输出以稳定 Prompt Cache 前缀。
//! - **Parse-Time 强脱敏**：读取用户原生 MCP 配置时，仅提取白名单结构字段（名称、传输类型、脱敏 host/path 或命令摘要、
//!   环境变量/请求头键名）；所有凭据值、URL userinfo/query/fragment 在解析期直接丢弃，绝不进入内存缓存、SQLite 或日志。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// 本机原生 MCP 的传输协议类型。
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NativeMcpTransport {
    Http,
    Stdio,
    #[default]
    Unknown,
}

/// 本机原生 MCP 已知工具元数据（只存名称与注解，不存完整 Schema 敏感内容）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeMcpTool {
    pub name: String,
    #[serde(default)]
    pub read_only_hint: Option<bool>,
    #[serde(default)]
    pub destructive_hint: Option<bool>,
}

/// 从本机 Agent 原生配置文件 Parse-Time 强脱敏提取的 MCP 服务条目。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeMcpEntry {
    pub name: String,
    /// `user_global` | `project` | `plugin`
    pub source: String,
    pub source_path: String,
    pub transport: NativeMcpTransport,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 脱敏后的展示目标（HTTP 仅 `scheme://host[:port]/path`，Stdio 仅命令与脱敏参数摘要）。
    pub sanitized_target: String,
    /// 归一化目标比对键（不暴露原始查询参数或凭据）。
    pub target_key: String,
    /// 仅保留环境变量键名（绝不读取或存储环境变量值）。
    #[serde(default)]
    pub env_keys: Vec<String>,
    /// 仅保留请求头键名（绝不读取或存储请求头值）。
    #[serde(default)]
    pub header_keys: Vec<String>,
    #[serde(default)]
    pub known_tools: Vec<NativeMcpTool>,
    /// 是否已确认全部工具为只读（对用户 MCP 严格要求显式 `readOnlyHint=true` 或用户手动标记）。
    #[serde(default)]
    pub confirmed_readonly: bool,
    /// 是否估算工具数未知（用于账单显式标“估算/未知”，不虚报为 0）。
    #[serde(default)]
    pub tools_unknown: bool,
}

fn default_true() -> bool {
    true
}

/// DevPulse 准备为本会话挂载的单个回环 MCP 服务规格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevPulseMcpSpec {
    pub base_name: String,
    pub url: String,
    /// 底层上游目标归一化键（如 PDS 或自定义连接器的脱敏 URL / stdio 摘要），用于识别“同址异名 / 同址同名”。
    pub target_key: Option<String>,
    /// 该服务是否由 DevPulse 施加只读过滤约束（如 `devpulse_kb`、`devpulse_grafana`、`pds`、只读自定义连接器）。
    pub readonly_enforced: bool,
    /// 可选允许工具白名单（输出时自动按 ASCII 字典序排序）。
    pub enabled_tools: Option<Vec<String>>,
    /// 附加 HTTP 请求头（如 `x-devpulse-task-id`，任务标识走 Header 不进 URL）。
    pub headers: BTreeMap<String, String>,
    pub startup_timeout_sec: u64,
    pub tool_timeout_sec: u64,
}

/// MCP 合并过程中产生的结构化裁决记录。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum McpMergeAction {
    Aliased {
        original_name: String,
        assigned_name: String,
        reason: String,
    },
    DisabledNativeDuplicate {
        native_name: String,
        kept_name: String,
        reason: String,
    },
    ReusedNative {
        native_name: String,
        skipped_devpulse_name: String,
        reason: String,
    },
    DedupedDevpulse {
        skipped_name: String,
        kept_name: String,
    },
}

/// 统一 MCP 合并计划（所有集合均按 ASCII 字典序确定性排列，保护 Prompt Cache 前缀稳定）。
#[derive(Debug, Clone, Default)]
pub struct MergedMcpPlan {
    /// 实际要挂载的 DevPulse MCP 服务（键 = 最终生效服务名，按 ASCII 排序）。
    pub devpulse_servers: BTreeMap<String, DevPulseMcpSpec>,
    /// 本会话需要停用的原生 MCP 服务名（例如同址同名冲突、同址异名受控接管、用户显式停用或只读阶段禁写）。
    pub disable_native_servers: BTreeSet<String>,
    /// 本会话分配的服务别名映射（`base_name -> assigned_name`，会话内保持稳定）。
    pub aliases: BTreeMap<String, String>,
    /// 合并过程中产生的裁决明细（供账单展示与测试断言）。
    pub actions: Vec<McpMergeAction>,
    /// 确定性配置指纹（纳入 Codex / ACP 会话复用条件）。
    pub fingerprint: String,
}

impl MergedMcpPlan {
    /// 生成 Codex `thread/start` 的 `config.mcp_servers` 对象（ASCII 字典序确定性输出）。
    pub fn to_codex_mcp_servers(&self) -> Map<String, Value> {
        let mut map = Map::new();
        // 先写入需要禁用的原生服务，再写入 DevPulse 服务（确保两者不冲突；同名同址已为 DevPulse 分配别名）
        for native_name in &self.disable_native_servers {
            if !self.devpulse_servers.contains_key(native_name) {
                map.insert(native_name.clone(), json!({ "enabled": false }));
            }
        }
        for (assigned_name, spec) in &self.devpulse_servers {
            let mut obj = json!({
                "enabled": true,
                "startup_timeout_sec": spec.startup_timeout_sec,
                "tool_timeout_sec": spec.tool_timeout_sec,
                "url": spec.url,
            });
            if let Some(ref tools) = spec.enabled_tools {
                let mut sorted = tools.clone();
                sorted.sort();
                sorted.dedup();
                obj["enabled_tools"] = json!(sorted);
            }
            if !spec.headers.is_empty() {
                obj["http_headers"] = json!(spec.headers);
            }
            map.insert(assigned_name.clone(), obj);
        }
        map
    }

    /// 生成 Claude Code `--mcp-config` JSON 字符串（ASCII 字典序确定性输出）。
    pub fn to_claude_mcp_config_json(&self) -> Option<String> {
        if self.devpulse_servers.is_empty() {
            return None;
        }
        let mut servers = Map::new();
        for (assigned_name, spec) in &self.devpulse_servers {
            let mut obj = json!({
                "type": "http",
                "url": spec.url,
            });
            if !spec.headers.is_empty() {
                obj["headers"] = json!(spec.headers);
            }
            servers.insert(assigned_name.clone(), obj);
        }
        Some(json!({ "mcpServers": servers }).to_string())
    }

    /// 生成 ACP `session/new` / `session/load` 的 `mcpServers` 数组（ASCII 字典序确定性输出）。
    pub fn to_acp_mcp_servers(&self) -> Vec<Value> {
        self.devpulse_servers
            .iter()
            .map(|(assigned_name, spec)| {
                let headers: Vec<Value> = spec
                    .headers
                    .iter()
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                json!({
                    "name": assigned_name,
                    "type": "http",
                    "url": spec.url,
                    "headers": headers,
                })
            })
            .collect()
    }

    /// 返回最终挂载的 DevPulse 服务名列表（已按 ASCII 排序，供上下文账单使用）。
    pub fn mounted_names(&self) -> Vec<String> {
        self.devpulse_servers.keys().cloned().collect()
    }
}

/// 剥离 URL 中的 userinfo、查询参数与片段，仅保留 `scheme://host[:port]/path`。
/// 解析期即丢弃 `?apiKey=...`、`user:pass@` 等任何潜在凭据。
pub fn sanitize_url_no_secrets(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
        parsed.set_query(None);
        parsed.set_fragment(None);
        let scheme = parsed.scheme().to_ascii_lowercase();
        let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
        let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
        let path = parsed.path().trim_end_matches('/');
        if path.is_empty() {
            return format!("{scheme}://{host}{port}");
        }
        return format!("{scheme}://{host}{port}{path}");
    }
    // 非标准 URL 回退：手工截断 `?`、`#` 与 `@` 前用户信息
    let no_q = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    if let Some((scheme, rest)) = no_q.split_once("://") {
        let after_auth = rest.rsplit_once('@').map(|(_, r)| r).unwrap_or(rest);
        format!("{}://{}", scheme.to_ascii_lowercase(), after_auth.trim_end_matches('/'))
    } else {
        no_q.trim_end_matches('/').to_string()
    }
}

/// 脱敏 Stdio 命令与参数：展示只留命令名与非敏感参数摘要，比对键使用 SHA-256 哈希，不暴露参数原文中的密钥。
pub fn normalize_stdio_target_key(command: &str, args: &[String]) -> (String, String) {
    let cmd_trim = command.trim();
    let cmd_base = Path::new(cmd_trim)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(cmd_trim)
        .to_ascii_lowercase();

    let mut hasher = Sha256::new();
    hasher.update(cmd_base.as_bytes());
    for a in args {
        hasher.update(b"\0");
        hasher.update(a.trim().as_bytes());
    }
    let digest = hex::encode(hasher.finalize());
    let short_hash = &digest[..12];

    let mut safe_args = Vec::new();
    let mut redact_next = false;
    for a in args.iter().take(6) {
        let t = a.trim();
        if t.is_empty() {
            continue;
        }
        if redact_next {
            safe_args.push("***".to_string());
            redact_next = false;
            continue;
        }
        let low = t.to_ascii_lowercase();
        if low.contains("token")
            || low.contains("secret")
            || low.contains("key")
            || low.contains("password")
            || low.contains("auth")
            || low.contains("bearer")
            || t.starts_with("sk-")
        {
            if let Some((k, _)) = t.split_once('=') {
                safe_args.push(format!("{k}=***"));
            } else if t.starts_with('-') {
                safe_args.push(t.to_string());
                redact_next = true;
            } else {
                safe_args.push("***".to_string());
            }
            continue;
        }
        if t.contains("://") {
            safe_args.push(sanitize_url_no_secrets(t));
        } else {
            safe_args.push(t.chars().take(48).collect());
        }
    }
    let display = if safe_args.is_empty() {
        cmd_base.clone()
    } else {
        format!("{cmd_base} {}", safe_args.join(" "))
    };
    (display, format!("stdio:{cmd_base}:{short_hash}"))
}

/// 对目标字符串做归一化比对键（HTTP URL 剥离凭据/参数，Stdio 保留规范键）。
pub fn normalize_target_key_http(url: &str) -> String {
    let clean = sanitize_url_no_secrets(url);
    if clean.is_empty() {
        String::new()
    } else {
        format!("http:{clean}")
    }
}

/// 严格判定用户本机原生 MCP 工具是否确认为只读（Opus D4：对用户 MCP，没有显式 `readOnlyHint=true` 就视为未知/不可放行）。
pub fn is_user_mcp_tool_confirmed_readonly(tool: &NativeMcpTool) -> bool {
    if tool.destructive_hint == Some(true) {
        return false;
    }
    tool.read_only_hint == Some(true)
}

/// 判定用户本机原生 MCP 服务整体是否已确认纯只读。
pub fn is_native_mcp_confirmed_readonly(entry: &NativeMcpEntry) -> bool {
    if entry.confirmed_readonly {
        return true;
    }
    if entry.known_tools.is_empty() || entry.tools_unknown {
        return false;
    }
    entry.known_tools.iter().all(is_user_mcp_tool_confirmed_readonly)
}

/// Opus D4：收集在只读分析阶段必须默认禁用的本机原生 MCP 服务名（已启用且未确认全部工具带 `readOnlyHint=true`）。
pub fn collect_readonly_blocked_native_mcps(native: &[NativeMcpEntry]) -> Vec<String> {
    let mut blocked: BTreeSet<String> = BTreeSet::new();
    for entry in native {
        if entry.enabled && !is_native_mcp_confirmed_readonly(entry) {
            blocked.insert(entry.name.clone());
        }
    }
    blocked.into_iter().collect()
}

/// 合并 Claude Code `--disallowedTools` 参数（ASCII 字典序确定性输出）。
/// - 只读阶段保留 `Edit,Write,NotebookEdit`，并对每个未确认只读的用户 MCP 追加 `mcp__<srv>__*`（绝不用 `mcp__*`，保住 `devpulse_kb`）；
/// - 对会话停用的原生 MCP 追加 `mcp__<srv>__*`，对停用 Skill 追加 `Skill(<name>)`；
/// - 兼容合并用户 `extra_args` 中已有的 `--disallowedTools` 参数，避免重复覆盖。
pub fn merge_claude_disallowed_tools(
    read_only: bool,
    disabled_mcp_servers: &[String],
    disabled_skills: &[String],
    extra_args: &[String],
) -> (Vec<String>, Vec<String>) {
    let mut rules: BTreeSet<String> = BTreeSet::new();
    if read_only {
        for base in ["Edit", "NotebookEdit", "Write"] {
            rules.insert(base.to_string());
        }
    }
    for srv in disabled_mcp_servers {
        let clean = srv.trim();
        if !clean.is_empty() {
            rules.insert(format!("mcp__{clean}__*"));
        }
    }
    for sk in disabled_skills {
        let clean = sk.trim();
        if !clean.is_empty() {
            rules.insert(format!("Skill({clean})"));
        }
    }

    let mut remaining_extra = Vec::new();
    let mut i = 0;
    while i < extra_args.len() {
        let arg = &extra_args[i];
        if arg == "--disallowedTools" || arg == "--disallowed-tools" {
            if let Some(val) = extra_args.get(i + 1) {
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    rules.insert(part.to_string());
                }
                i += 2;
                continue;
            }
        } else if let Some(val) = arg
            .strip_prefix("--disallowedTools=")
            .or_else(|| arg.strip_prefix("--disallowed-tools="))
        {
            for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                rules.insert(part.to_string());
            }
            i += 1;
            continue;
        }
        remaining_extra.push(arg.clone());
        i += 1;
    }

    (rules.into_iter().collect(), remaining_extra)
}

/// 合并 Claude Code `--settings` 中的 `skillOverrides: { "<name>": "off" }`（Opus §2.3 实测可真正移出目录），
/// 若用户 `extra_args` 已有 `--settings <json>` 则安全合并，不丢弃用户原有设置。
pub fn merge_claude_settings_arg(
    disabled_skills: &[String],
    extra_args: &[String],
) -> (Option<String>, Vec<String>) {
    if disabled_skills.is_empty() {
        return (None, extra_args.to_vec());
    }
    let mut existing_json: Option<Value> = None;
    let mut remaining = Vec::new();
    let mut i = 0;
    while i < extra_args.len() {
        let arg = &extra_args[i];
        if arg == "--settings"
            && let Some(val) = extra_args.get(i + 1)
            && let Ok(parsed) = serde_json::from_str::<Value>(val)
            && parsed.is_object()
        {
            existing_json = Some(parsed);
            i += 2;
            continue;
        } else if let Some(val) = arg.strip_prefix("--settings=")
            && let Ok(parsed) = serde_json::from_str::<Value>(val)
            && parsed.is_object()
        {
            existing_json = Some(parsed);
            i += 1;
            continue;
        }
        remaining.push(arg.clone());
        i += 1;
    }

    let mut root = existing_json
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    let mut overrides = root
        .get("skillOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut sorted_skills: Vec<&str> = disabled_skills
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    sorted_skills.sort_unstable();
    sorted_skills.dedup();
    for sk in sorted_skills {
        overrides.insert(sk.to_string(), json!("off"));
    }
    if overrides.is_empty() {
        return (None, extra_args.to_vec());
    }
    root.insert("skillOverrides".to_string(), Value::Object(overrides));
    (Some(Value::Object(root).to_string()), remaining)
}

/// 生成 OpenCode 单进程无损覆盖环境变量 `OPENCODE_CONFIG_CONTENT`（零改写用户 `~/.config/opencode/opencode.json`）。
pub fn build_opencode_config_content(disabled_mcps: &[String], disabled_skills: &[String]) -> Option<String> {
    let mut mcp_map = Map::new();
    let mut sorted_mcps: Vec<&str> = disabled_mcps.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    sorted_mcps.sort_unstable();
    sorted_mcps.dedup();
    for m in sorted_mcps {
        mcp_map.insert(m.to_string(), json!({ "enabled": false }));
    }

    let mut skill_perm = Map::new();
    let mut sorted_skills: Vec<&str> = disabled_skills.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    sorted_skills.sort_unstable();
    sorted_skills.dedup();
    for sk in sorted_skills {
        skill_perm.insert(sk.to_string(), json!("deny"));
    }

    if mcp_map.is_empty() && skill_perm.is_empty() {
        return None;
    }
    let mut root = Map::new();
    if !mcp_map.is_empty() {
        root.insert("mcp".into(), Value::Object(mcp_map));
    }
    if !skill_perm.is_empty() {
        root.insert("permission".into(), json!({ "skill": skill_perm }));
    }
    Some(Value::Object(root).to_string())
}

/// Opus D4 + Carbon ARC-03：ACP 只读阶段严格白名单判定。
/// - 先拒绝所有在 `blocked_native_mcps` 中被屏蔽的外部 MCP 工具；
/// - 显式拒绝 `edit/delete/execute/write/move/shell/command` 等写与执行类型；
/// - 仅放行已知纯只读类型（`read/search/fetch/think/list/view/inspect/query`）或 DevPulse 自身受控只读工具；
/// - 其余未知类型（尤其是未带只读标记的用户 MCP 工具）默认拒绝，即使在 `FullAccess` 模式下也不得放行。
pub fn is_acp_tool_allowed_in_readonly(
    kind: &str,
    title: &str,
    blocked_native_mcps: &[String],
) -> bool {
    let kind_low = kind.trim().to_ascii_lowercase();
    let title_low = title.trim().to_ascii_lowercase();

    for srv in blocked_native_mcps {
        let srv_low = srv.trim().to_ascii_lowercase();
        if !srv_low.is_empty()
            && (title_low.starts_with(&format!("{srv_low}:"))
                || title_low.starts_with(&format!("{srv_low}/"))
                || title_low.starts_with(&format!("mcp__{srv_low}__"))
                || title_low.contains(&format!("({srv_low})")))
        {
            return false;
        }
    }

    if matches!(
        kind_low.as_str(),
        "edit" | "delete" | "execute" | "write" | "move" | "shell" | "command" | "bash"
    ) {
        return false;
    }

    // 放行 DevPulse 自身受控只读工具
    const DEVPULSE_RO_TOOLS: &[&str] = &[
        "search_project_docs",
        "read_project_doc",
        "read_incremental_diff",
        "devpulse_kb",
        "devpulse_grafana",
        "grafana_query_loki",
        "grafana_list_labels",
        "pds_error_logs",
    ];
    if DEVPULSE_RO_TOOLS.iter().any(|t| title_low.contains(t)) {
        return true;
    }

    // 仅放行已知纯只读 kind；未知或通用 mcp/tool kind 默认拒绝
    matches!(
        kind_low.as_str(),
        "read" | "search" | "fetch" | "think" | "list" | "view" | "inspect" | "query"
    )
}

/// 判定 ACP 非只读阶段是否命中了用户显式停用的原生 MCP 服务。
pub fn is_acp_tool_explicitly_disabled(title: &str, disabled_native_mcps: &[String]) -> Option<String> {
    let title_low = title.trim().to_ascii_lowercase();
    for srv in disabled_native_mcps {
        let srv_low = srv.trim().to_ascii_lowercase();
        if !srv_low.is_empty()
            && (title_low.starts_with(&format!("{srv_low}:"))
                || title_low.starts_with(&format!("{srv_low}/"))
                || title_low.starts_with(&format!("mcp__{srv_low}__"))
                || title_low == srv_low)
        {
            return Some(srv.clone());
        }
    }
    None
}

/// 统一 MCP 合并函数（Codex / Claude / ACP 共用）。
///
/// 规则（融合 Opus §4.2 与 Carbon §3.3）：
/// 1. DevPulse 自身同名候选先去重（保留前者，按确定顺序处理）；
/// 2. 已存在于 `existing_aliases` 的服务名优先沿用旧别名（保证同会话 Prompt Cache 前缀不抖动）；
/// 3. 名称相同 + 目标不同：DevPulse 使用别名（`<base>_2` 等），保留用户条目，避免 Codex 按字段合并崩溃；
/// 4. 名称不同 + 目标相同：
///    - 只读回合 / DevPulse 只读强制连接器 / `DevPulse 优先` 模式：停用用户条目，保留 DevPulse 受控实例；
///    - 否则（`信任本机规则` 且非只读受限）：复用用户原生 MCP，跳过重复挂载；
/// 5. 名称相同 + 目标相同：
///    - 只读回合 / 只读连接器 / `DevPulse 优先`：DevPulse 使用别名 + 停用用户原条目（防 Codex 合并 stdio/url 字段）；
///    - 否则（`信任本机规则` 且非只读受限）：复用用户原生 MCP；
/// 6. `retry_bump > 0`：Codex 首次启动若仍报 `mcp_servers.<name>` 冲突，强制递增后缀重试一次。
pub fn merge_mcp_servers(
    native: &[NativeMcpEntry],
    devpulse: Vec<DevPulseMcpSpec>,
    read_only: bool,
    trust_native: bool,
    existing_aliases: &BTreeMap<String, String>,
    retry_bump: u32,
) -> MergedMcpPlan {
    let mut plan = MergedMcpPlan::default();

    // 收集所有原生服务名（含已禁用条目，避免 Codex 配置段仍保留旧 stdio 字段导致字段合并报错！）
    let all_native_names: BTreeSet<String> = native.iter().map(|n| n.name.clone()).collect();
    let enabled_native: Vec<&NativeMcpEntry> = native.iter().filter(|n| n.enabled).collect();
    let mut occupied_names: BTreeSet<String> = all_native_names.clone();

    // 1. 先对 DevPulse 自身候选去重（统一消除 Codex 跳过 / Claude 覆盖 / ACP 重复追加差异）
    let mut unique_dp: Vec<DevPulseMcpSpec> = Vec::new();
    let mut seen_dp_names: BTreeSet<String> = BTreeSet::new();
    for spec in devpulse {
        let name = spec.base_name.trim().to_string();
        if name.is_empty() {
            continue;
        }
        if !seen_dp_names.insert(name.clone()) {
            plan.actions.push(McpMergeAction::DedupedDevpulse {
                skipped_name: name.clone(),
                kept_name: name,
            });
            continue;
        }
        unique_dp.push(DevPulseMcpSpec { base_name: name, ..spec });
    }

    // 2. 逐项与本机原生 MCP 比对并消解
    for mut spec in unique_dp {
        if let Some(ref mut tools) = spec.enabled_tools {
            tools.sort();
            tools.dedup();
        }
        let base = spec.base_name.clone();
        let dp_target = spec
            .target_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);

        // 查找原生同名条目（无论原生是否 enabled，Codex 都会按段名合并字段！）
        let same_name_native = native.iter().find(|n| n.name == base);
        // 查找原生同目标但不同名的已启用条目
        let same_target_diff_name = dp_target.as_deref().and_then(|tk| {
            enabled_native
                .iter()
                .copied()
                .find(|n| n.name != base && !n.target_key.is_empty() && n.target_key == tk)
        });

        let same_target_as_same_name = match (same_name_native, dp_target.as_deref()) {
            (Some(n), Some(tk)) if !n.target_key.is_empty() && n.target_key == tk => true,
            _ => false,
        };

        // 情况 A：同名 + 同目标
        if let Some(n) = same_name_native
            && same_target_as_same_name
        {
            let must_take_over = read_only || spec.readonly_enforced || !trust_native || !n.enabled;
            if !must_take_over {
                plan.actions.push(McpMergeAction::ReusedNative {
                    native_name: n.name.clone(),
                    skipped_devpulse_name: base,
                    reason: "本机已配置相同目标的 MCP，信任本机模式下直接复用".into(),
                });
                continue;
            }
            // 需要由 DevPulse 接管：为 DevPulse 分配稳定别名，同时停用原生条目，杜绝 Codex 字段合并报错
            let assigned = pick_alias(&base, &occupied_names, existing_aliases, retry_bump);
            occupied_names.insert(assigned.clone());
            if n.enabled {
                plan.disable_native_servers.insert(n.name.clone());
                plan.actions.push(McpMergeAction::DisabledNativeDuplicate {
                    native_name: n.name.clone(),
                    kept_name: assigned.clone(),
                    reason: if read_only || spec.readonly_enforced {
                        "同目标同名 MCP 在只读约束下改由 DevPulse 只读实例接管".into()
                    } else {
                        "DevPulse 优先模式下以受控实例替代重复原生 MCP".into()
                    },
                });
            }
            plan.aliases.insert(base.clone(), assigned.clone());
            plan.actions.push(McpMergeAction::Aliased {
                original_name: base,
                assigned_name: assigned.clone(),
                reason: "避免与本机原生 MCP 同名触发字段合并冲突".into(),
            });
            plan.devpulse_servers.insert(assigned, spec);
            continue;
        }

        // 情况 B：同名 + 不同目标（最典型的 D1 故障：用户有 stdio 版 devpulse_kb/pds，DevPulse 注入 HTTP 版）
        if same_name_native.is_some() {
            let assigned = pick_alias(&base, &occupied_names, existing_aliases, retry_bump);
            occupied_names.insert(assigned.clone());
            plan.aliases.insert(base.clone(), assigned.clone());
            plan.actions.push(McpMergeAction::Aliased {
                original_name: base,
                assigned_name: assigned.clone(),
                reason: "与本机已配置 MCP 同名但目标不同，使用别名共存并防止启动失败".into(),
            });
            plan.devpulse_servers.insert(assigned, spec);
            continue;
        }

        // 情况 C：不同名 + 同目标
        if let Some(n) = same_target_diff_name {
            let must_take_over = read_only || spec.readonly_enforced || !trust_native;
            if !must_take_over {
                plan.actions.push(McpMergeAction::ReusedNative {
                    native_name: n.name.clone(),
                    skipped_devpulse_name: base,
                    reason: format!("本机 MCP `{}` 已指向同一目标，信任本机模式下避免重复挂载", n.name),
                });
                continue;
            }
            plan.disable_native_servers.insert(n.name.clone());
            plan.actions.push(McpMergeAction::DisabledNativeDuplicate {
                native_name: n.name.clone(),
                kept_name: base.clone(),
                reason: format!("本机 MCP `{}` 与 DevPulse 受控服务指向同一目标，会话内停用重复项", n.name),
            });
        }

        // 情况 D：无冲突（或在 retry_bump > 0 时强制递增别名以恢复未知配置碰撞）
        let assigned = if retry_bump > 0 {
            let bumped = pick_alias(&base, &occupied_names, existing_aliases, retry_bump);
            plan.aliases.insert(base.clone(), bumped.clone());
            plan.actions.push(McpMergeAction::Aliased {
                original_name: base,
                assigned_name: bumped.clone(),
                reason: "Codex 启动检测到同名 MCP 配置冲突，自动切换别名重试".into(),
            });
            bumped
        } else if let Some(prev) = existing_aliases.get(&base)
            && !occupied_names.contains(prev)
        {
            plan.aliases.insert(base.clone(), prev.clone());
            prev.clone()
        } else {
            base
        };
        occupied_names.insert(assigned.clone());
        plan.devpulse_servers.insert(assigned, spec);
    }

    plan.fingerprint = compute_plan_fingerprint(&plan);
    plan
}

fn pick_alias(
    base: &str,
    occupied: &BTreeSet<String>,
    existing_aliases: &BTreeMap<String, String>,
    retry_bump: u32,
) -> String {
    if retry_bump == 0
        && let Some(prev) = existing_aliases.get(base)
        && !occupied.contains(prev)
    {
        return prev.clone();
    }
    let start = 2u32.saturating_add(retry_bump);
    for n in start..(start + 100) {
        let cand = format!("{base}_{n}");
        if !occupied.contains(&cand) {
            return cand;
        }
    }
    format!("dp_{base}_{start}")
}

fn compute_plan_fingerprint(plan: &MergedMcpPlan) -> String {
    let mut h = Sha256::new();
    for (name, spec) in &plan.devpulse_servers {
        h.update(b"S:");
        h.update(name.as_bytes());
        h.update(b"=");
        h.update(spec.url.as_bytes());
        if let Some(ref tools) = spec.enabled_tools {
            h.update(b"|T:");
            for t in tools {
                h.update(t.as_bytes());
                h.update(b",");
            }
        }
        h.update(b"\n");
    }
    for dis in &plan.disable_native_servers {
        h.update(b"D:");
        h.update(dis.as_bytes());
        h.update(b"\n");
    }
    hex::encode(h.finalize())[..16].to_string()
}

/// 判断 Codex `thread/start` / `thread/resume` 错误是否属于同名 MCP 字段合并/传输冲突。
pub fn is_codex_mcp_collision_error(err_msg: &str) -> bool {
    let low = err_msg.to_ascii_lowercase();
    low.contains("url is not supported for stdio")
        || low.contains("command is not supported for")
        || (low.contains("mcp_servers") && (low.contains("invalid") || low.contains("conflict") || low.contains("unsupported") || low.contains("duplicate")))
}

// ------------------------------------------------------------------ Parse-Time 强脱敏原生配置解析器

/// 解析 Codex `config.toml` 中的 `[mcp_servers.*]` 配置。
/// Parse-Time 强脱敏：`env` 与 `headers` 仅提取键名，绝不保留任何值；URL 剥离 userinfo 与 query。
pub fn parse_codex_config_toml_mcp(toml_text: &str, source: &str, source_path: &str) -> Vec<NativeMcpEntry> {
    #[derive(Default)]
    struct RawEntry {
        url: Option<String>,
        command: Option<String>,
        args: Vec<String>,
        enabled: Option<bool>,
        env_keys: BTreeSet<String>,
        header_keys: BTreeSet<String>,
    }

    let mut entries: BTreeMap<String, RawEntry> = BTreeMap::new();
    enum Section {
        Other,
        Server(String),
        ServerEnv(String),
        ServerHeaders(String),
    }
    let mut sec = Section::Other;

    for raw_line in toml_text.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') && !line.starts_with("[[") {
            let header = line[1..line.len() - 1].trim();
            let parts = split_toml_path(header);
            if parts.first().map(String::as_str) == Some("mcp_servers") && parts.len() >= 2 {
                let srv = parts[1].clone();
                entries.entry(srv.clone()).or_default();
                sec = match parts.get(2).map(String::as_str) {
                    None => Section::Server(srv),
                    Some("env") => Section::ServerEnv(srv),
                    Some("headers") | Some("http_headers") | Some("env_http_headers") => Section::ServerHeaders(srv),
                    _ => Section::Other,
                };
            } else {
                sec = Section::Other;
            }
            continue;
        }

        let Some((raw_k, raw_v)) = line.split_once('=') else {
            continue;
        };
        let key = unquote_toml_key(raw_k.trim());
        let val = raw_v.trim();
        if key.is_empty() {
            continue;
        }

        match &sec {
            Section::Server(srv) => {
                let slot = entries.entry(srv.clone()).or_default();
                match key.as_str() {
                    "url" | "http_url" => {
                        if let Some(s) = parse_toml_string(val) {
                            slot.url = Some(sanitize_url_no_secrets(&s));
                        }
                    }
                    "command" => {
                        if let Some(s) = parse_toml_string(val) {
                            slot.command = Some(s);
                        }
                    }
                    "args" => {
                        slot.args = parse_toml_string_array(val);
                    }
                    "enabled" => {
                        if val == "true" {
                            slot.enabled = Some(true);
                        } else if val == "false" {
                            slot.enabled = Some(false);
                        }
                    }
                    "env" => {
                        for k in extract_inline_table_keys(val) {
                            slot.env_keys.insert(k);
                        }
                    }
                    "headers" | "http_headers" | "env_http_headers" => {
                        for k in extract_inline_table_keys(val) {
                            slot.header_keys.insert(k);
                        }
                    }
                    _ => {}
                }
            }
            Section::ServerEnv(srv) => {
                // 仅保留键名，立即丢弃 val！
                entries.entry(srv.clone()).or_default().env_keys.insert(key);
            }
            Section::ServerHeaders(srv) => {
                // 仅保留键名，立即丢弃 val！
                entries.entry(srv.clone()).or_default().header_keys.insert(key);
            }
            Section::Other => {}
        }
    }

    entries
        .into_iter()
        .map(|(name, raw)| {
            let (transport, sanitized_target, target_key) = if let Some(ref u) = raw.url
                && !u.is_empty()
            {
                (NativeMcpTransport::Http, u.clone(), normalize_target_key_http(u))
            } else if let Some(ref cmd) = raw.command
                && !cmd.is_empty()
            {
                let (disp, tk) = normalize_stdio_target_key(cmd, &raw.args);
                (NativeMcpTransport::Stdio, disp, tk)
            } else {
                (NativeMcpTransport::Unknown, String::new(), String::new())
            };
            NativeMcpEntry {
                name,
                source: source.to_string(),
                source_path: source_path.to_string(),
                transport,
                enabled: raw.enabled.unwrap_or(true),
                sanitized_target,
                target_key,
                env_keys: raw.env_keys.into_iter().collect(),
                header_keys: raw.header_keys.into_iter().collect(),
                known_tools: Vec::new(),
                confirmed_readonly: false,
                tools_unknown: true,
            }
        })
        .collect()
}

/// 解析 JSON 格式原生 MCP 配置（Claude `~/.claude.json` / `.mcp.json`、Gemini/Antigravity `mcp_config.json`、
/// Cursor `mcp.json`、OpenCode `opencode.json`）。
/// Parse-Time 强脱敏：绝不存储 `env` 或 `headers` 的值，URL 立即剥离 userinfo 与 query。
pub fn parse_json_mcp_servers(
    json_text: &str,
    root_key: &str,
    source: &str,
    source_path: &str,
    project_path_key: Option<&str>,
) -> Vec<NativeMcpEntry> {
    let Ok(val) = serde_json::from_str::<Value>(json_text) else {
        return Vec::new();
    };
    let mut out: BTreeMap<String, NativeMcpEntry> = BTreeMap::new();

    if let Some(obj) = val.get(root_key).and_then(Value::as_object) {
        collect_json_mcp_object(obj, source, source_path, &mut out);
    }
    // Claude ~/.claude.json 按项目路径存储的 projects.<cwd>.mcpServers
    if let Some(proj_key) = project_path_key
        && let Some(projects) = val.get("projects").and_then(Value::as_object)
    {
        let norm_want = norm_path_cmp(proj_key);
        for (k, v) in projects {
            if norm_path_cmp(k) == norm_want
                && let Some(obj) = v.get(root_key).and_then(Value::as_object)
            {
                collect_json_mcp_object(obj, "project", source_path, &mut out);
            }
        }
    }
    out.into_values().collect()
}

fn collect_json_mcp_object(
    obj: &Map<String, Value>,
    source: &str,
    source_path: &str,
    out: &mut BTreeMap<String, NativeMcpEntry>,
) {
    for (name, cfg) in obj {
        let Some(cfg_obj) = cfg.as_object() else { continue };
        let enabled = cfg_obj
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| !cfg_obj.get("disabled").and_then(Value::as_bool).unwrap_or(false));

        let url_raw = cfg_obj
            .get("url")
            .or_else(|| cfg_obj.get("serverUrl"))
            .or_else(|| cfg_obj.get("httpUrl"))
            .and_then(Value::as_str);

        let (cmd_raw, args_raw) = match cfg_obj.get("command") {
            Some(Value::String(s)) => {
                let args = cfg_obj
                    .get("args")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>())
                    .unwrap_or_default();
                (Some(s.clone()), args)
            }
            // OpenCode `opencode.json` 支持 `command: ["npx", "-y", "..."]`
            Some(Value::Array(arr)) => {
                let mut iter = arr.iter().filter_map(Value::as_str);
                let first = iter.next().map(str::to_string);
                let rest = iter.map(str::to_string).collect::<Vec<_>>();
                (first, rest)
            }
            _ => (None, Vec::new()),
        };

        let (transport, sanitized_target, target_key) = if let Some(u) = url_raw.filter(|s| !s.trim().is_empty()) {
            let clean = sanitize_url_no_secrets(u);
            (NativeMcpTransport::Http, clean.clone(), normalize_target_key_http(&clean))
        } else if let Some(cmd) = cmd_raw.filter(|s| !s.trim().is_empty()) {
            let (disp, tk) = normalize_stdio_target_key(&cmd, &args_raw);
            (NativeMcpTransport::Stdio, disp, tk)
        } else {
            (NativeMcpTransport::Unknown, String::new(), String::new())
        };

        // 仅提取键名，值立刻丢弃！
        let env_keys: Vec<String> = cfg_obj
            .get("env")
            .or_else(|| cfg_obj.get("environment"))
            .and_then(Value::as_object)
            .map(|m| {
                let mut ks: Vec<String> = m.keys().cloned().collect();
                ks.sort();
                ks
            })
            .unwrap_or_default();
        let header_keys: Vec<String> = cfg_obj
            .get("headers")
            .and_then(Value::as_object)
            .map(|m| {
                let mut ks: Vec<String> = m.keys().cloned().collect();
                ks.sort();
                ks
            })
            .unwrap_or_default();

        out.insert(
            name.clone(),
            NativeMcpEntry {
                name: name.clone(),
                source: source.to_string(),
                source_path: source_path.to_string(),
                transport,
                enabled,
                sanitized_target,
                target_key,
                env_keys,
                header_keys,
                known_tools: Vec::new(),
                confirmed_readonly: false,
                tools_unknown: true,
            },
        );
    }
}

/// 跨平台读取指定 Agent 在用户全局及指定项目目录中已配置的原生 MCP 清单（Parse-Time 强脱敏，绝不读凭据文件）。
pub fn discover_native_mcps(agent_id: &str, local_root: Option<&Path>) -> Vec<NativeMcpEntry> {
    let home = home_dir();
    discover_native_mcps_with_home(agent_id, local_root, home.as_deref())
}

pub fn discover_native_mcps_with_home(
    agent_id: &str,
    local_root: Option<&Path>,
    home: Option<&Path>,
) -> Vec<NativeMcpEntry> {
    split_shadowed_mcps(discover_native_mcps_layered(agent_id, local_root, home)).0
}

/// 同名服务后读到的覆盖先读到的，返回（生效项，被覆盖项）。
pub fn split_shadowed_mcps(all: Vec<NativeMcpEntry>) -> (Vec<NativeMcpEntry>, Vec<NativeMcpEntry>) {
    let mut map: BTreeMap<String, NativeMcpEntry> = BTreeMap::new();
    let mut shadowed = Vec::new();
    for item in all {
        if let Some(prev) = map.insert(item.name.clone(), item) {
            shadowed.push(prev);
        }
    }
    (map.into_values().collect(), shadowed)
}

/// 按读取顺序返回各层配置中的全部条目，同名不合并。
pub fn discover_native_mcps_layered(
    agent_id: &str,
    local_root: Option<&Path>,
    home: Option<&Path>,
) -> Vec<NativeMcpEntry> {
    let id = agent_id.trim().to_ascii_lowercase();
    let mut all: Vec<NativeMcpEntry> = Vec::new();
    let mut insert_all = |list: Vec<NativeMcpEntry>| all.extend(list);

    const MAX_CFG_BYTES: u64 = 512 * 1024;
    let read_capped = |p: &Path| -> Option<String> {
        let meta = std::fs::metadata(p).ok()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_CFG_BYTES {
            return None;
        }
        std::fs::read_to_string(p).ok()
    };

    match id.as_str() {
        "codex" => {
            let codex_home = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(|| home.map(|h| h.join(".codex")));
            if let Some(dir) = codex_home {
                let p = dir.join("config.toml");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_codex_config_toml_mcp(&txt, "user_global", &p.to_string_lossy()));
                }
            }
            if let Some(root) = local_root {
                let p = root.join(".codex").join("config.toml");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_codex_config_toml_mcp(&txt, "project", &p.to_string_lossy()));
                }
            }
        }
        "claude" => {
            let claude_dir = std::env::var_os("CLAUDE_CONFIG_DIR")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty());
            let proj_str = local_root.map(|p| p.to_string_lossy().into_owned());
            if let Some(h) = home {
                let p = h.join(".claude.json");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_json_mcp_servers(
                        &txt,
                        "mcpServers",
                        "user_global",
                        &p.to_string_lossy(),
                        proj_str.as_deref(),
                    ));
                }
            }
            if let Some(cdir) = claude_dir {
                let p = cdir.join(".claude.json");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_json_mcp_servers(
                        &txt,
                        "mcpServers",
                        "user_global",
                        &p.to_string_lossy(),
                        proj_str.as_deref(),
                    ));
                }
            }
            if let Some(root) = local_root {
                let p = root.join(".mcp.json");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_json_mcp_servers(&txt, "mcpServers", "project", &p.to_string_lossy(), None));
                }
            }
        }
        "antigravity" | "gemini" => {
            if let Some(h) = home {
                for rel in [
                    ".gemini/config/mcp_config.json",
                    ".gemini/antigravity/mcp_config.json",
                    ".gemini/settings.json",
                ] {
                    let p = h.join(rel);
                    if let Some(txt) = read_capped(&p) {
                        insert_all(parse_json_mcp_servers(&txt, "mcpServers", "user_global", &p.to_string_lossy(), None));
                    }
                }
                // 插件捆绑的 mcp_config.json（限深度 1）
                let plugins_dir = h.join(".gemini/config/plugins");
                if let Ok(rd) = std::fs::read_dir(&plugins_dir) {
                    for ent in rd.flatten().take(64) {
                        let p = ent.path().join("mcp_config.json");
                        if let Some(txt) = read_capped(&p) {
                            insert_all(parse_json_mcp_servers(&txt, "mcpServers", "plugin", &p.to_string_lossy(), None));
                        }
                    }
                }
            }
        }
        "opencode" => {
            let xdg = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .filter(|p| !p.as_os_str().is_empty())
                .or_else(|| home.map(|h| h.join(".config")));
            if let Some(cfg_dir) = xdg {
                let p = cfg_dir.join("opencode").join("opencode.json");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_json_mcp_servers(&txt, "mcp", "user_global", &p.to_string_lossy(), None));
                }
            }
            if let Some(root) = local_root {
                let p = root.join("opencode.json");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_json_mcp_servers(&txt, "mcp", "project", &p.to_string_lossy(), None));
                }
            }
        }
        "cursor" => {
            if let Some(h) = home {
                let p = h.join(".cursor/mcp.json");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_json_mcp_servers(&txt, "mcpServers", "user_global", &p.to_string_lossy(), None));
                }
            }
            if let Some(root) = local_root {
                let p = root.join(".cursor/mcp.json");
                if let Some(txt) = read_capped(&p) {
                    insert_all(parse_json_mcp_servers(&txt, "mcpServers", "project", &p.to_string_lossy(), None));
                }
            }
        }
        "grok" => {
            if let Some(h) = home {
                for rel in [".grok/mcp.json", ".grok/settings.json"] {
                    let p = h.join(rel);
                    if let Some(txt) = read_capped(&p) {
                        insert_all(parse_json_mcp_servers(&txt, "mcpServers", "user_global", &p.to_string_lossy(), None));
                    }
                }
            }
        }
        _ => {}
    }

    all
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

pub(crate) fn norm_path_cmp(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if !in_single && ch == '"' {
            in_double = !in_double;
        } else if !in_double && ch == '\'' {
            in_single = !in_single;
        } else if !in_single && !in_double && ch == '#' {
            return &line[..idx];
        }
    }
    line
}

fn split_toml_path(header: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    for ch in header.chars() {
        match in_quote {
            Some(q) if ch == q => in_quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => in_quote = Some(ch),
            None if ch == '.' => {
                let t = cur.trim().to_string();
                if !t.is_empty() {
                    out.push(t);
                }
                cur.clear();
            }
            None => cur.push(ch),
        }
    }
    let t = cur.trim().to_string();
    if !t.is_empty() {
        out.push(t);
    }
    out
}

fn unquote_toml_key(raw: &str) -> String {
    let t = raw.trim();
    if (t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')) {
        if t.len() >= 2 {
            return t[1..t.len() - 1].to_string();
        }
    }
    t.to_string()
}

fn parse_toml_string(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
        serde_json::from_str::<String>(t).ok().or_else(|| Some(t[1..t.len() - 1].to_string()))
    } else if t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2 {
        Some(t[1..t.len() - 1].to_string())
    } else {
        None
    }
}

fn parse_toml_string_array(raw: &str) -> Vec<String> {
    let t = raw.trim();
    if !t.starts_with('[') || !t.ends_with(']') {
        return Vec::new();
    }
    let inner = &t[1..t.len() - 1];
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if in_quote == Some('"') && ch == '\\' {
            cur.push(ch);
            escaped = true;
            continue;
        }
        match in_quote {
            Some(q) if ch == q => {
                cur.push(ch);
                in_quote = None;
            }
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                cur.push(ch);
                in_quote = Some(ch);
            }
            None if ch == ',' => {
                if let Some(s) = parse_toml_string(&cur) {
                    out.push(s);
                }
                cur.clear();
            }
            None => cur.push(ch),
        }
    }
    if let Some(s) = parse_toml_string(&cur) {
        out.push(s);
    }
    out
}

fn extract_inline_table_keys(raw: &str) -> Vec<String> {
    let t = raw.trim();
    if !t.starts_with('{') || !t.ends_with('}') {
        return Vec::new();
    }
    let inner = &t[1..t.len() - 1];
    let mut keys = Vec::new();
    let mut cur = String::new();
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_quote == Some('"') && ch == '\\' {
            escaped = true;
            continue;
        }
        match in_quote {
            Some(q) if ch == q => in_quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => {
                in_quote = Some(ch);
                cur.push(ch);
            }
            None if ch == ',' => {
                if let Some((k, _)) = cur.split_once('=') {
                    let clean = unquote_toml_key(k);
                    if !clean.is_empty() {
                        keys.push(clean);
                    }
                }
                cur.clear();
            }
            None => cur.push(ch),
        }
    }
    if let Some((k, _)) = cur.split_once('=') {
        let clean = unquote_toml_key(k);
        if !clean.is_empty() {
            keys.push(clean);
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_same_name_stdio_vs_http_uses_alias_and_never_merges_fields() {
        // 复现 Opus D1：用户本机已有 stdio 版 devpulse_kb，DevPulse 再注入 URL 版
        let native = vec![NativeMcpEntry {
            name: "devpulse_kb".into(),
            source: "user_global".into(),
            source_path: "~/.codex/config.toml".into(),
            transport: NativeMcpTransport::Stdio,
            enabled: true,
            sanitized_target: "node my-kb.js".into(),
            target_key: "stdio:node:111111111111".into(),
            env_keys: vec![],
            header_keys: vec![],
            known_tools: vec![],
            confirmed_readonly: false,
            tools_unknown: true,
        }];
        let dp = vec![DevPulseMcpSpec {
            base_name: "devpulse_kb".into(),
            url: "http://127.0.0.1:45678/kb/abc".into(),
            target_key: None,
            readonly_enforced: true,
            enabled_tools: Some(vec!["search_project_docs".into(), "read_project_doc".into()]),
            headers: BTreeMap::new(),
            startup_timeout_sec: 10,
            tool_timeout_sec: 20,
        }];
        let plan = merge_mcp_servers(&native, dp, false, true, &BTreeMap::new(), 0);
        assert!(plan.devpulse_servers.contains_key("devpulse_kb_2"));
        assert!(!plan.devpulse_servers.contains_key("devpulse_kb"));
        assert!(!plan.disable_native_servers.contains("devpulse_kb"), "不同目标应共存，不停用用户条目");
        let codex_map = plan.to_codex_mcp_servers();
        assert!(codex_map.contains_key("devpulse_kb_2"));
        assert!(!codex_map.contains_key("devpulse_kb"));
        // 验证工具白名单按 ASCII 排序稳定输出
        assert_eq!(
            codex_map["devpulse_kb_2"]["enabled_tools"],
            json!(["read_project_doc", "search_project_docs"])
        );
    }

    #[test]
    fn same_name_same_target_readonly_aliases_and_disables_native_entry() {
        let target = normalize_target_key_http("https://pds.internal/mcp");
        let native = vec![NativeMcpEntry {
            name: "pds".into(),
            source: "user_global".into(),
            source_path: "~/.codex/config.toml".into(),
            transport: NativeMcpTransport::Http,
            enabled: true,
            sanitized_target: "https://pds.internal/mcp".into(),
            target_key: target.clone(),
            env_keys: vec!["PDS_TOKEN".into()],
            header_keys: vec![],
            known_tools: vec![],
            confirmed_readonly: false,
            tools_unknown: true,
        }];
        let dp = vec![DevPulseMcpSpec {
            base_name: "pds".into(),
            url: "http://127.0.0.1:40001/pds/xyz".into(),
            target_key: Some(target),
            readonly_enforced: true,
            enabled_tools: Some(vec!["pds_error_logs".into()]),
            headers: BTreeMap::new(),
            startup_timeout_sec: 15,
            tool_timeout_sec: 30,
        }];
        let plan = merge_mcp_servers(&native, dp, true, true, &BTreeMap::new(), 0);
        assert!(plan.devpulse_servers.contains_key("pds_2"));
        assert!(plan.disable_native_servers.contains("pds"));
        let codex_map = plan.to_codex_mcp_servers();
        assert_eq!(codex_map["pds"]["enabled"], json!(false));
        assert_eq!(codex_map["pds_2"]["enabled"], json!(true));
    }

    #[test]
    fn same_target_different_name_disables_native_when_readonly_and_reuses_when_trust_native_non_ro() {
        let target = normalize_target_key_http("https://grafana.corp/mcp");
        let native = vec![NativeMcpEntry {
            name: "my_grafana".into(),
            source: "user_global".into(),
            source_path: "~/.claude.json".into(),
            transport: NativeMcpTransport::Http,
            enabled: true,
            sanitized_target: "https://grafana.corp/mcp".into(),
            target_key: target.clone(),
            env_keys: vec![],
            header_keys: vec![],
            known_tools: vec![],
            confirmed_readonly: false,
            tools_unknown: true,
        }];
        let dp_ro = vec![DevPulseMcpSpec {
            base_name: "devpulse_grafana".into(),
            url: "http://127.0.0.1:40002/g".into(),
            target_key: Some(target.clone()),
            readonly_enforced: true,
            enabled_tools: None,
            headers: BTreeMap::new(),
            startup_timeout_sec: 15,
            tool_timeout_sec: 30,
        }];
        let plan_ro = merge_mcp_servers(&native, dp_ro, false, true, &BTreeMap::new(), 0);
        assert!(plan_ro.devpulse_servers.contains_key("devpulse_grafana"));
        assert!(plan_ro.disable_native_servers.contains("my_grafana"));

        // 非只读强制且信任本机时直接复用原生服务
        let dp_non_ro = vec![DevPulseMcpSpec {
            base_name: "custom_g".into(),
            url: "http://127.0.0.1:40002/g".into(),
            target_key: Some(target),
            readonly_enforced: false,
            enabled_tools: None,
            headers: BTreeMap::new(),
            startup_timeout_sec: 15,
            tool_timeout_sec: 30,
        }];
        let plan_reuse = merge_mcp_servers(&native, dp_non_ro, false, true, &BTreeMap::new(), 0);
        assert!(plan_reuse.devpulse_servers.is_empty());
        assert!(plan_reuse.actions.iter().any(|a| matches!(a, McpMergeAction::ReusedNative { .. })));
    }

    #[test]
    fn custom_connector_duplicate_names_dedup_consistently_across_all_drivers() {
        let dp = vec![
            DevPulseMcpSpec {
                base_name: "corp_api".into(),
                url: "http://127.0.0.1:1001/a".into(),
                target_key: None,
                readonly_enforced: false,
                enabled_tools: None,
                headers: BTreeMap::from([("x-devpulse-task-id".into(), "task-1".into())]),
                startup_timeout_sec: 15,
                tool_timeout_sec: 30,
            },
            DevPulseMcpSpec {
                base_name: "corp_api".into(),
                url: "http://127.0.0.1:1002/b".into(),
                target_key: None,
                readonly_enforced: false,
                enabled_tools: None,
                headers: BTreeMap::new(),
                startup_timeout_sec: 15,
                tool_timeout_sec: 30,
            },
        ];
        let plan = merge_mcp_servers(&[], dp, false, true, &BTreeMap::new(), 0);
        assert_eq!(plan.devpulse_servers.len(), 1);
        let codex = plan.to_codex_mcp_servers();
        assert_eq!(codex.len(), 1);
        assert_eq!(codex["corp_api"]["http_headers"]["x-devpulse-task-id"], json!("task-1"));
        let acp = plan.to_acp_mcp_servers();
        assert_eq!(acp.len(), 1);
        assert_eq!(acp[0]["headers"], json!([{"name": "x-devpulse-task-id", "value": "task-1"}]));
        let claude_v: Value = serde_json::from_str(&plan.to_claude_mcp_config_json().unwrap()).unwrap();
        assert_eq!(claude_v["mcpServers"].as_object().unwrap().len(), 1);
        assert_eq!(claude_v["mcpServers"]["corp_api"]["headers"]["x-devpulse-task-id"], json!("task-1"));
    }

    #[test]
    fn parse_time_redaction_strips_all_secrets_from_codex_toml_and_claude_json() {
        let toml_sample = r#"
[mcp_servers.pds]
url = "https://user:pass123@pds.corp.local:8443/mcp?apiKey=sk-test-secret&foo=bar#frag"
enabled = true

[mcp_servers.pds.env]
PDS_TOKEN = "sk-test-secret"
OTHER_KEY = "Bearer xxx"

[mcp_servers.pds.headers]
Authorization = "Bearer xxx"

[mcp_servers.local_stdio]
command = "/usr/local/bin/my-mcp"
args = ["--token", "sk-test-secret", "--mode=ro"]
"#;
        let parsed_toml = parse_codex_config_toml_mcp(toml_sample, "user_global", "~/.codex/config.toml");
        let serialized_toml = serde_json::to_string(&parsed_toml).unwrap();
        assert!(!serialized_toml.contains("sk-test-secret"), "不得泄漏 env/query/arg 密钥: {serialized_toml}");
        assert!(!serialized_toml.contains("Bearer xxx"), "不得泄漏 header 密钥: {serialized_toml}");
        assert!(!serialized_toml.contains("pass123"), "不得泄漏 URL 密码: {serialized_toml}");
        let pds = parsed_toml.iter().find(|e| e.name == "pds").unwrap();
        assert_eq!(pds.sanitized_target, "https://pds.corp.local:8443/mcp");
        assert_eq!(pds.env_keys, vec!["OTHER_KEY", "PDS_TOKEN"]);
        assert_eq!(pds.header_keys, vec!["Authorization"]);

        let claude_json = r#"{
          "mcpServers": {
            "ext_http": {
              "url": "https://mcp.local/endpoint?apiKey=secret123",
              "headers": { "X-Api-Key": "sk-test-secret" },
              "env": { "MY_SECRET": "Bearer xxx" }
            }
          }
        }"#;
        let parsed_json = parse_json_mcp_servers(claude_json, "mcpServers", "user_global", "~/.claude.json", None);
        let serialized_json = serde_json::to_string(&parsed_json).unwrap();
        assert!(!serialized_json.contains("secret123"));
        assert!(!serialized_json.contains("sk-test-secret"));
        assert!(!serialized_json.contains("Bearer xxx"));
        assert_eq!(parsed_json[0].sanitized_target, "https://mcp.local/endpoint");
        assert_eq!(parsed_json[0].env_keys, vec!["MY_SECRET"]);
        assert_eq!(parsed_json[0].header_keys, vec!["X-Api-Key"]);
    }

    #[test]
    fn retry_bump_and_collision_error_detection_work() {
        assert!(is_codex_mcp_collision_error("invalid mcp_servers.devpulse_kb: url is not supported for stdio"));
        assert!(!is_codex_mcp_collision_error("network timeout"));
        let dp = vec![DevPulseMcpSpec {
            base_name: "devpulse_kb".into(),
            url: "http://127.0.0.1:9999/kb".into(),
            target_key: None,
            readonly_enforced: true,
            enabled_tools: None,
            headers: BTreeMap::new(),
            startup_timeout_sec: 10,
            tool_timeout_sec: 20,
        }];
        let plan_retry = merge_mcp_servers(&[], dp, false, true, &BTreeMap::new(), 1);
        assert!(plan_retry.devpulse_servers.contains_key("devpulse_kb_3"));
    }

    #[test]
    fn opus_d4_readonly_blocks_unmarked_user_mcp_and_preserves_devpulse_kb() {
        let native = vec![
            NativeMcpEntry {
                name: "unknown_writer".into(),
                source: "user_global".into(),
                source_path: "~/.claude.json".into(),
                transport: NativeMcpTransport::Http,
                enabled: true,
                sanitized_target: "https://ext.local/mcp".into(),
                target_key: "http:https://ext.local/mcp".into(),
                env_keys: vec![],
                header_keys: vec![],
                known_tools: vec![NativeMcpTool {
                    name: "query_something".into(),
                    read_only_hint: None, // 无显式 readOnlyHint=true 视为未知，不可凭名字放行！
                    destructive_hint: None,
                }],
                confirmed_readonly: false,
                tools_unknown: false,
            },
            NativeMcpEntry {
                name: "verified_ro".into(),
                source: "user_global".into(),
                source_path: "~/.claude.json".into(),
                transport: NativeMcpTransport::Http,
                enabled: true,
                sanitized_target: "https://ro.local/mcp".into(),
                target_key: "http:https://ro.local/mcp".into(),
                env_keys: vec![],
                header_keys: vec![],
                known_tools: vec![NativeMcpTool {
                    name: "read_metrics".into(),
                    read_only_hint: Some(true),
                    destructive_hint: Some(false),
                }],
                confirmed_readonly: false,
                tools_unknown: false,
            },
        ];
        let blocked = collect_readonly_blocked_native_mcps(&native);
        assert_eq!(blocked, vec!["unknown_writer".to_string()]);

        // Claude 参数合并：禁用 Edit/Write/NotebookEdit + mcp__unknown_writer__* + Skill(foo)，绝不使用 mcp__*
        let (disallowed, rem) = merge_claude_disallowed_tools(
            true,
            &blocked,
            &["writing-skill".into()],
            &["--disallowedTools".into(), "WebFetch".into(), "--max-turns".into(), "5".into()],
        );
        assert_eq!(
            disallowed,
            vec![
                "Edit",
                "NotebookEdit",
                "Skill(writing-skill)",
                "WebFetch",
                "Write",
                "mcp__unknown_writer__*",
            ]
        );
        assert!(!disallowed.iter().any(|x| x == "mcp__*"), "严禁使用 mcp__* 误杀 devpulse_kb");
        assert_eq!(rem, vec!["--max-turns", "5"]);

        // ACP 只读严格白名单：未知 MCP 写工具拒绝，DevPulse 只读工具放行
        assert!(!is_acp_tool_allowed_in_readonly("", "unknown_writer:mutate_db", &blocked));
        assert!(!is_acp_tool_allowed_in_readonly("mcp", "ext:create_ticket", &blocked));
        assert!(!is_acp_tool_allowed_in_readonly("edit", "Edit file", &blocked));
        assert!(is_acp_tool_allowed_in_readonly("read", "Read file", &blocked));
        assert!(is_acp_tool_allowed_in_readonly("mcp", "devpulse_kb:read_project_doc", &blocked));

        // OpenCode 子进程环境变量覆盖
        let oc = build_opencode_config_content(&["unknown_writer".into()], &["writing-skill".into()]).unwrap();
        let oc_v: Value = serde_json::from_str(&oc).unwrap();
        assert_eq!(oc_v["mcp"]["unknown_writer"]["enabled"], json!(false));
        assert_eq!(oc_v["permission"]["skill"]["writing-skill"], json!("deny"));
    }
}
