//! Agent 三级分层探测缓存（L-Fast / L-Medium / L-Deep）、跨平台原生规则/Skills/MCP 只读解析器
//! 与非破坏性会话级扩展覆盖表（零凭据读取、零宿主文件篡改、防软链越界）。
//!
//! 严格恪守以下安全与性能门禁：
//! 1. **零凭据泄漏**：解析本机 MCP 配置经由 `mcp_merge` Parse-Time 强脱敏，绝不读取 `auth.json`，
//!    内存缓存、SQLite `meta` 与返回给前端的 JSON 中绝不出现密钥值、请求头值或 URL 查询参数。
//! 2. **零宿主文件篡改**：所有扩展启停与三档策略覆盖独立存于 `meta["agent_extension_overrides_v1"]`，
//!    绝不向 `~/.codex`、`~/.claude`、`~/.gemini`、`~/.config/opencode` 或仓库内原生文件写回任何字节。
//! 3. **防软链越界**：扫描仓库内 `.agents/`、`.claude/`、`.codex/`、`.cursor/`、`.opencode/` 时，
//!    必须 `canonicalize` 后确认位于 `local_root` 内部，跳过指向仓库外的恶意软链及含 `\0` 的非文本文件。
//! 4. **三级缓存零全扫**：`L-Medium` 二进制与 `--version` 结果持久化于 `meta["agent_discovery_cache_v1"]`，
//!    命中缓存时 0 次 `<bin> --version` 子进程派生；`L-Fast` 基于白名单 `stat(mtime,size)` 指纹增量解析。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::{Duration, UNIX_EPOCH};

use devpulse_core::{Store, ids};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::task::JoinSet;

use super::mcp_merge::{
    NativeMcpEntry, NativeMcpTransport, discover_native_mcps_layered, home_dir,
    is_native_mcp_confirmed_readonly, split_shadowed_mcps,
};
use super::{
    AgentConfig, AgentDiscovery, BUILTIN_AGENTS, DriverKind, is_confined_rule_file, locate_binary,
    read_cli_version, resolve_actual_native_rule_paths,
};
use crate::env::tool_path;
use crate::knowledge::estimate_tokens;

pub const META_AGENT_DISCOVERY_CACHE: &str = "agent_discovery_cache_v1";
pub const META_AGENT_EXTENSION_OVERRIDES: &str = "agent_extension_overrides_v1";

pub(crate) const MAX_RULE_FILE_BYTES: u64 = 256 * 1024;
const MAX_SKILL_FILE_BYTES: u64 = 128 * 1024;
const MAX_SKILLS_PER_DIR: usize = 128;
const MAX_PROJECT_CACHE_ENTRIES: usize = 32;

// ------------------------------------------------------------------ L-Medium：二进制与版本持久缓存

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BinaryCacheEntry {
    pub command_override: Option<String>,
    pub binary_path: Option<String>,
    pub mtime_ms: Option<i64>,
    pub size: Option<u64>,
    pub version: Option<String>,
    pub checked_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DiscoveryCacheSnapshot {
    pub path_hash: String,
    #[serde(default)]
    pub entries: BTreeMap<String, BinaryCacheEntry>,
}

fn hash_str_short(raw: &str) -> String {
    let mut h = Sha256::new();
    h.update(raw.as_bytes());
    hex::encode(h.finalize())[..16].to_string()
}

fn file_mtime_and_size(path: &Path) -> Option<(i64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Some((mtime_ms, meta.len()))
}

fn load_discovery_cache(store: &Store) -> DiscoveryCacheSnapshot {
    store
        .meta_get(META_AGENT_DISCOVERY_CACHE)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<DiscoveryCacheSnapshot>(&raw).ok())
        .unwrap_or_default()
}

fn save_discovery_cache(store: &mut Store, snap: &DiscoveryCacheSnapshot) {
    if let Ok(raw) = serde_json::to_string(snap) {
        let _ = store.meta_set(META_AGENT_DISCOVERY_CACHE, Some(&raw));
    }
}

fn ordered_configs(configs: Vec<AgentConfig>) -> Vec<(AgentConfig, &'static str, &'static str)> {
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
    ordered
}

fn build_discovery_item(
    cfg: &AgentConfig,
    install_hint: &str,
    login_hint: &str,
    binary_path: Option<String>,
    version: Option<String>,
) -> AgentDiscovery {
    AgentDiscovery {
        id: cfg.id.clone(),
        name: cfg.name.clone(),
        vendor: cfg.vendor.clone(),
        driver: cfg.driver,
        driver_label: cfg.driver.label().to_string(),
        explorer_tier: cfg.effective_explorer_tier(),
        builtin: cfg.builtin,
        enabled: cfg.enabled,
        found: binary_path.is_some(),
        binary_path,
        command: cfg.command.clone(),
        args: cfg.effective_args(),
        version,
        install_hint: install_hint.to_string(),
        login_hint: login_hint.to_string(),
        default_model: cfg.default_model.clone(),
        default_effort: cfg.default_effort.clone(),
        custom_models: cfg.custom_models.clone(),
    }
}

/// 纯内存 + SQLite 快照原地组装 Agent 列表（0 子进程派生，耗时 < 1ms）。
/// 适用于 `agents_toggle`、`agents_save` 与首屏极速水合。
pub fn hydrate_discoveries_from_cache(store: &Store, configs: Vec<AgentConfig>) -> Option<Vec<AgentDiscovery>> {
    let snap = load_discovery_cache(store);
    if snap.entries.is_empty() {
        return None;
    }
    let ordered = ordered_configs(configs);
    let mut out = Vec::with_capacity(ordered.len());
    for (cfg, install_hint, login_hint) in ordered {
        let entry = snap.entries.get(&cfg.id);
        let bin = entry.and_then(|e| e.binary_path.clone());
        let ver = entry.and_then(|e| e.version.clone());
        out.push(build_discovery_item(&cfg, install_hint, login_hint, bin, ver));
    }
    Some(out)
}

/// L-Medium 分层探测扫描：
/// - `force_refresh == false` 时，先对缓存中的 `binary_path` 做 `stat(mtime, size)` 核验与 `PATH` 哈希校验；
///   未变动条目直接复用缓存（0 次 `<bin> --version` 子进程派生）；仅对新增或变更的条目并发重探；
/// - `force_refresh == true` 时执行全量重探并刷新 SQLite 持久快照。
pub async fn scan_all_cached(
    store: &std::sync::Arc<std::sync::Mutex<Store>>,
    configs: Vec<AgentConfig>,
    force_refresh: bool,
) -> (Vec<AgentDiscovery>, usize) {
    let cur_path_hash = hash_str_short(&tool_path().to_string_lossy());
    let cached_snap = {
        let st = store.lock().unwrap_or_else(|e| e.into_inner());
        load_discovery_cache(&st)
    };
    let path_unchanged = !force_refresh && cached_snap.path_hash == cur_path_hash && !cached_snap.entries.is_empty();
    let ordered = ordered_configs(configs);

    let mut ready: Vec<(usize, AgentDiscovery, BinaryCacheEntry)> = Vec::new();
    let mut to_probe: Vec<(usize, AgentConfig, &'static str, &'static str)> = Vec::new();

    for (idx, (cfg, install_hint, login_hint)) in ordered.into_iter().enumerate() {
        if path_unchanged
            && let Some(prev) = cached_snap.entries.get(&cfg.id)
            && prev.command_override == cfg.command
        {
            let still_valid = match &prev.binary_path {
                Some(bp) => file_mtime_and_size(Path::new(bp))
                    .is_some_and(|(mt, sz)| prev.mtime_ms == Some(mt) && prev.size == Some(sz)),
                None => true,
            };
            if still_valid {
                let disc = build_discovery_item(
                    &cfg,
                    install_hint,
                    login_hint,
                    prev.binary_path.clone(),
                    prev.version.clone(),
                );
                ready.push((idx, disc, prev.clone()));
                continue;
            }
        }
        to_probe.push((idx, cfg, install_hint, login_hint));
    }

    let spawned_count = to_probe.len();
    let mut set = JoinSet::new();
    for (idx, cfg, install_hint, login_hint) in to_probe {
        set.spawn_blocking(move || {
            let bin = locate_binary(&cfg);
            let (mtime_ms, size) = bin
                .as_deref()
                .and_then(file_mtime_and_size)
                .map(|(m, s)| (Some(m), Some(s)))
                .unwrap_or((None, None));
            let version = bin
                .as_deref()
                .and_then(|p| read_cli_version(p, Duration::from_secs(2)));
            let display_bin = bin.map(|p| crate::storage::display_path(&p));
            let disc = build_discovery_item(&cfg, install_hint, login_hint, display_bin.clone(), version.clone());
            let entry = BinaryCacheEntry {
                command_override: cfg.command.clone(),
                binary_path: display_bin,
                mtime_ms,
                size,
                version,
                checked_at: ids::now_ms(),
            };
            (idx, disc, entry)
        });
    }

    while let Some(res) = set.join_next().await {
        if let Ok(item) = res {
            ready.push(item);
        }
    }

    ready.sort_by_key(|(idx, _, _)| *idx);
    let mut next_snap = DiscoveryCacheSnapshot {
        path_hash: cur_path_hash,
        entries: BTreeMap::new(),
    };
    let mut results = Vec::with_capacity(ready.len());
    for (_, disc, entry) in ready {
        next_snap.entries.insert(disc.id.clone(), entry);
        results.push(disc);
    }

    if spawned_count > 0 || force_refresh || cached_snap.entries.is_empty() {
        let mut st = store.lock().unwrap_or_else(|e| e.into_inner());
        save_discovery_cache(&mut st, &next_snap);
    }

    (results, spawned_count)
}

// ------------------------------------------------------------------ 非破坏性扩展覆盖表（全局 + 按项目）

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AgentOverrideScope {
    /// 在 DevPulse 中停用的原生 Skill 名称列表（按 ASCII 排序）。
    #[serde(default)]
    pub disabled_skills: Vec<String>,
    /// 在 DevPulse 中停用的原生 MCP 服务名列表（按 ASCII 排序）。
    #[serde(default)]
    pub disabled_mcps: Vec<String>,
    /// 用户显式标定为“纯只读”的本机原生 MCP 服务名（只读阶段可放行）。
    #[serde(default)]
    pub readonly_marked_mcps: Vec<String>,
    /// 按项目覆盖的三档规则裁决模式：`trust_native` | `devpulse_first` | `granular`（None 表示继承全局）。
    #[serde(default)]
    pub arbitration_mode: Option<String>,
    /// `granular` 模式下的六槽位覆盖（`slot -> "native" | "devpulse"`）。
    #[serde(default)]
    pub slot_overrides: BTreeMap<String, String>,
}

/// 持久化于本机 `meta["agent_extension_overrides_v1"]` 的扩展启停与规则裁决覆盖表。
/// 绝不写回任何用户本机原生 Agent 配置文件。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct AgentExtensionOverrides {
    /// 全局默认覆盖：`agent_id -> AgentOverrideScope`
    #[serde(default)]
    pub global: BTreeMap<String, AgentOverrideScope>,
    /// 按项目覆盖：`project_id -> (agent_id -> AgentOverrideScope)`
    #[serde(default)]
    pub projects: BTreeMap<String, BTreeMap<String, AgentOverrideScope>>,
}

impl AgentExtensionOverrides {
    pub fn load(store: &Store) -> Self {
        store
            .meta_get(META_AGENT_EXTENSION_OVERRIDES)
            .ok()
            .flatten()
            .and_then(|raw| serde_json::from_str::<Self>(&raw).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, store: &mut Store) -> Result<(), String> {
        let raw = serde_json::to_string(self).map_err(|e| format!("编码扩展覆盖失败：{e}"))?;
        store
            .meta_set(META_AGENT_EXTENSION_OVERRIDES, Some(&raw))
            .map_err(|e| format!("保存扩展覆盖失败：{e}"))
    }

    /// 合并全局与项目覆盖：项目覆盖优先于全局默认（并保持确定性 ASCII 排序）。
    pub fn effective_for(&self, agent_id: &str, project_id: Option<&str>) -> AgentOverrideScope {
        let aid = agent_id.trim().to_ascii_lowercase();
        let g = self.global.get(&aid).cloned().unwrap_or_default();
        let Some(pid) = project_id.map(str::trim).filter(|s| !s.is_empty()) else {
            return normalize_scope(g);
        };
        let Some(p) = self.projects.get(pid).and_then(|m| m.get(&aid)) else {
            return normalize_scope(g);
        };
        let mut disabled_skills: BTreeSet<String> = g.disabled_skills.into_iter().collect();
        disabled_skills.extend(p.disabled_skills.iter().cloned());
        let mut disabled_mcps: BTreeSet<String> = g.disabled_mcps.into_iter().collect();
        disabled_mcps.extend(p.disabled_mcps.iter().cloned());
        let mut readonly_marked_mcps: BTreeSet<String> = g.readonly_marked_mcps.into_iter().collect();
        readonly_marked_mcps.extend(p.readonly_marked_mcps.iter().cloned());
        let mut slot_overrides = g.slot_overrides;
        for (k, v) in &p.slot_overrides {
            slot_overrides.insert(k.clone(), v.clone());
        }
        AgentOverrideScope {
            disabled_skills: disabled_skills.into_iter().collect(),
            disabled_mcps: disabled_mcps.into_iter().collect(),
            readonly_marked_mcps: readonly_marked_mcps.into_iter().collect(),
            arbitration_mode: p.arbitration_mode.clone().or(g.arbitration_mode),
            slot_overrides,
        }
    }

    pub fn set_scope(
        &mut self,
        agent_id: &str,
        project_id: Option<&str>,
        scope: AgentOverrideScope,
    ) {
        let aid = agent_id.trim().to_ascii_lowercase();
        let clean = normalize_scope(scope);
        match project_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(pid) => {
                self.projects
                    .entry(pid.to_string())
                    .or_default()
                    .insert(aid, clean);
            }
            None => {
                self.global.insert(aid, clean);
            }
        }
    }
}

fn normalize_scope(mut s: AgentOverrideScope) -> AgentOverrideScope {
    let clean_vec = |v: Vec<String>| -> Vec<String> {
        let set: BTreeSet<String> = v
            .into_iter()
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect();
        set.into_iter().collect()
    };
    s.disabled_skills = clean_vec(s.disabled_skills);
    s.disabled_mcps = clean_vec(s.disabled_mcps);
    s.readonly_marked_mcps = clean_vec(s.readonly_marked_mcps);
    s
}

// ------------------------------------------------------------------ L-Fast：原生规则 / Skills / MCP 透视模型

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentCapabilityTier {
    /// `hard_isolation` | `soft_suppression` | `readonly_only`
    pub tier: String,
    pub badge: String,
    pub can_toggle_skills: bool,
    pub can_toggle_mcp: bool,
    pub note: String,
}

pub fn capability_for_agent(agent_id: &str, driver: DriverKind) -> AgentCapabilityTier {
    let id = agent_id.trim().to_ascii_lowercase();
    match (id.as_str(), driver) {
        ("codex", _) | (_, DriverKind::CodexAppServer) => AgentCapabilityTier {
            tier: "hard_isolation".into(),
            badge: "硬隔离 · 省前缀 Token".into(),
            can_toggle_skills: true,
            can_toggle_mcp: true,
            note: "经由会话配置临时覆盖，零修改 ~/.codex/config.toml；对新会话生效。".into(),
        },
        ("claude", _) | (_, DriverKind::ClaudeStream) => AgentCapabilityTier {
            tier: "hard_isolation".into(),
            badge: "硬隔离 · 省前缀 Token".into(),
            can_toggle_skills: true,
            can_toggle_mcp: true,
            note: "经由单会话 --disallowedTools 与 --settings 覆盖，零修改 ~/.claude；对新会话生效。".into(),
        },
        ("opencode", _) => AgentCapabilityTier {
            tier: "hard_isolation".into(),
            badge: "硬隔离 · 省前缀 Token".into(),
            can_toggle_skills: true,
            can_toggle_mcp: true,
            note: "经由子进程 OPENCODE_CONFIG_CONTENT 覆盖，零修改 ~/.config/opencode；对新会话生效。".into(),
        },
        ("grok", _) | (_, DriverKind::GrokStream) => AgentCapabilityTier {
            tier: "hard_isolation".into(),
            badge: "硬隔离 · 省前缀 Token".into(),
            can_toggle_skills: false,
            can_toggle_mcp: true,
            note: "经由单会话 --disallowed-tools 屏蔽，零修改 ~/.grok；对新会话生效。".into(),
        },
        ("antigravity" | "gemini" | "cursor", _) | (_, DriverKind::Acp) => AgentCapabilityTier {
            tier: "soft_suppression".into(),
            badge: "软抑制+执行拦截".into(),
            can_toggle_skills: true,
            can_toggle_mcp: true,
            note: "受 ACP 协议限制，停用项通过首轮软抑制与审批拦截生效（目录首轮开销仍保留）；对新会话生效。".into(),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeRuleItem {
    pub path: String,
    pub raw_path: String,
    /// `user_global` | `project_root` | `project_subdir` | `plugin`
    pub layer: String,
    /// `always_on` | `on_demand`
    pub trigger: String,
    pub bytes: u64,
    pub estimated_tokens: usize,
    pub modified_ms: i64,
    pub truncation_warning: Option<String>,
    pub actually_loaded: bool,
    pub content_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeSkillItem {
    pub name: String,
    pub description: String,
    pub path: String,
    pub raw_path: String,
    /// `project_dir` | `project_manifest` | `user_global` | `plugin_bundled` | `shadowed`
    pub source: String,
    pub shadowed_by: Option<String>,
    pub dir_tokens: usize,
    pub body_tokens: usize,
    pub native_enabled: bool,
    pub effective_enabled: bool,
    pub overridden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NativeMcpView {
    pub name: String,
    pub source: String,
    pub source_path: String,
    pub transport: NativeMcpTransport,
    pub sanitized_target: String,
    pub target_key: String,
    pub env_keys: Vec<String>,
    pub header_keys: Vec<String>,
    pub tools_count: Option<usize>,
    pub tools_unknown: bool,
    pub confirmed_readonly: bool,
    pub estimated_schema_tokens: usize,
    pub native_enabled: bool,
    pub effective_enabled: bool,
    pub overridden: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentNativeProfile {
    pub agent_id: String,
    pub project_id: Option<String>,
    pub watch_fingerprint: String,
    pub capability: AgentCapabilityTier,
    pub rules: Vec<NativeRuleItem>,
    pub skills: Vec<NativeSkillItem>,
    pub mcps: Vec<NativeMcpView>,
    #[serde(default)]
    pub stale_override_skills: Vec<String>,
    #[serde(default)]
    pub stale_override_mcps: Vec<String>,
    pub total_rules_tokens: usize,
    pub total_skills_dir_tokens: usize,
    pub total_mcp_schema_tokens: usize,
    pub has_unknown_mcp_tools: bool,
    pub scanned_at_ms: i64,
    /// 当前视角下的冲突清单，由引擎按裁决策略填充。
    #[serde(default)]
    pub conflicts: Vec<super::conflicts::NativeConflictItem>,
}

/// 内存内解析上下文（含规则正文与 Skill 3-gram，绝不落 SQLite，供 <2ms 去重与六槽位冲突检测使用）。
#[derive(Debug, Clone)]
pub struct ParsedNativeContext {
    pub profile: AgentNativeProfile,
    pub rule_texts: Vec<(NativeRuleItem, String)>,
    pub skill_bodies: BTreeMap<String, String>,
    pub native_mcps: Vec<NativeMcpEntry>,
    /// 同名但被其他层级覆盖的 MCP（已脱敏），只用于冲突提示。
    pub shadowed_mcps: Vec<NativeMcpView>,
}

/// 双层内存缓存（全局 Profile + 有界项目叠加层 LRU），按白名单 `stat(mtime,size)` 指纹自动增量失效。
pub struct AgentProfileCache {
    entries: RwLock<HashMap<(String, String), ParsedNativeContext>>,
}

impl Default for AgentProfileCache {
    fn default() -> Self {
        Self::new()
    }
}

impl AgentProfileCache {
    pub fn new() -> Self {
        Self {
            entries: RwLock::new(HashMap::new()),
        }
    }

    pub fn invalidate_all(&self) {
        if let Ok(mut guard) = self.entries.write() {
            guard.clear();
        }
    }

    /// 获取指定 `(agent_id, local_root)` 的完整原生上下文；白名单文件 `(mtime, size)` 未变时直接命中内存缓存（< 1ms）。
    pub fn get_or_scan(
        &self,
        agent_id: &str,
        driver: DriverKind,
        project_id: Option<&str>,
        local_root: Option<&Path>,
        overrides: &AgentExtensionOverrides,
        force_refresh: bool,
    ) -> ParsedNativeContext {
        let home = home_dir();
        self.get_or_scan_with_home(
            agent_id,
            driver,
            project_id,
            local_root,
            home.as_deref(),
            overrides,
            force_refresh,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn get_or_scan_with_home(
        &self,
        agent_id: &str,
        driver: DriverKind,
        project_id: Option<&str>,
        local_root: Option<&Path>,
        home: Option<&Path>,
        overrides: &AgentExtensionOverrides,
        force_refresh: bool,
    ) -> ParsedNativeContext {
        let aid = agent_id.trim().to_ascii_lowercase();
        let root_key = local_root
            .map(|p| normalize_path_key(&p.to_string_lossy()))
            .unwrap_or_default();
        let cache_key = (aid.clone(), root_key);
        let scope_ov = overrides.effective_for(&aid, project_id);
        let ov_fp = hash_str_short(&serde_json::to_string(&scope_ov).unwrap_or_default());
        let watch_fp = format!(
            "{}|ov={ov_fp}",
            compute_watch_fingerprint(&aid, local_root, home)
        );

        if !force_refresh
            && let Ok(guard) = self.entries.read()
            && let Some(hit) = guard.get(&cache_key)
            && hit.profile.watch_fingerprint == watch_fp
        {
            return hit.clone();
        }

        let parsed = scan_native_profile_uncached(
            &aid,
            driver,
            project_id,
            local_root,
            home,
            &scope_ov,
            watch_fp,
        );

        if let Ok(mut guard) = self.entries.write() {
            if guard.len() >= MAX_PROJECT_CACHE_ENTRIES && !guard.contains_key(&cache_key) {
                if let Some(oldest_k) = guard
                    .iter()
                    .min_by_key(|(_, v)| v.profile.scanned_at_ms)
                    .map(|(k, _)| k.clone())
                {
                    guard.remove(&oldest_k);
                }
            }
            guard.insert(cache_key, parsed.clone());
        }
        parsed
    }
}

pub fn normalize_path_key(raw: &str) -> String {
    let s = raw.trim().replace('\\', "/").trim_end_matches('/').to_string();
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

pub(crate) fn display_with_tilde(path: &Path, home: Option<&Path>) -> String {
    let norm = crate::storage::display_path(path).replace('\\', "/");
    if let Some(h) = home {
        let h_norm = crate::storage::display_path(h).replace('\\', "/");
        let h_trim = h_norm.trim_end_matches('/');
        if !h_trim.is_empty() && norm.starts_with(h_trim) {
            let rest = &norm[h_trim.len()..];
            if rest.is_empty() || rest.starts_with('/') {
                return format!("~{rest}");
            }
        }
    }
    norm
}

/// 仅对白名单路径做轻量 `stat(mtime, size)` 计算指纹（绝不遍历 `$HOME` 或递归全代码仓）。
fn compute_watch_fingerprint(agent_id: &str, local_root: Option<&Path>, home: Option<&Path>) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut stat_one = |p: &Path| {
        if let Ok(m) = std::fs::metadata(p) {
            let mt = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(0);
            parts.push(format!("{}:{mt}:{}", p.to_string_lossy(), m.len()));
        }
    };

    for p in global_watch_paths(agent_id, home) {
        stat_one(&p);
    }
    if let Some(root) = local_root {
        for rel in [
            "AGENTS.md",
            "AGENTS.override.md",
            "CLAUDE.md",
            "CLAUDE.local.md",
            ".claude/CLAUDE.md",
            ".claude/rules",
            "GEMINI.md",
            "GROK.md",
            ".cursorrules",
            ".cursor/rules",
            ".agents/rules",
            ".agents/skills",
            ".agents/skills.json",
            ".claude/skills",
            ".codex/skills",
            ".codex/config.toml",
            ".opencode/skills",
            ".mcp.json",
            ".cursor/mcp.json",
            "opencode.json",
            ".github/copilot-instructions.md",
        ] {
            stat_one(&root.join(rel));
        }
    }
    hash_str_short(&parts.join("|"))
}

pub(crate) fn codex_home_dir(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| home.map(|h| h.join(".codex")))
}

fn claude_home_dir(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| home.map(|h| h.join(".claude")))
}

fn opencode_home_dir(home: Option<&Path>) -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join("opencode"))
        .or_else(|| home.map(|h| h.join(".config/opencode")))
}

fn global_watch_paths(agent_id: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let mut out = Vec::new();
    match agent_id {
        "codex" => {
            if let Some(d) = codex_home_dir(home) {
                for rel in ["AGENTS.override.md", "AGENTS.md", "config.toml", "skills", "plugins"] {
                    out.push(d.join(rel));
                }
            }
        }
        "claude" => {
            if let Some(h) = home {
                out.push(h.join(".claude.json"));
            }
            if let Some(d) = claude_home_dir(home) {
                for rel in ["CLAUDE.md", "rules", "skills", "commands", "settings.json"] {
                    out.push(d.join(rel));
                }
            }
        }
        "antigravity" | "gemini" => {
            if let Some(h) = home {
                for rel in [
                    ".gemini/config/GEMINI.md",
                    ".gemini/config/AGENTS.md",
                    ".gemini/config/rules",
                    ".gemini/config/skills",
                    ".gemini/config/plugins",
                    ".gemini/config/mcp_config.json",
                    ".gemini/antigravity/mcp_config.json",
                    ".gemini/settings.json",
                ] {
                    out.push(h.join(rel));
                }
            }
        }
        "opencode" => {
            if let Some(d) = opencode_home_dir(home) {
                for rel in ["AGENTS.md", "opencode.json", "skills"] {
                    out.push(d.join(rel));
                }
            }
        }
        "grok" => {
            if let Some(h) = home {
                for rel in [".grok/GROK.md", ".grok/AGENTS.md", ".grok/mcp.json", ".grok/plugins"] {
                    out.push(h.join(rel));
                }
            }
        }
        "cursor" => {
            if let Some(h) = home {
                for rel in [".cursor/mcp.json", ".cursor/rules"] {
                    out.push(h.join(rel));
                }
            }
        }
        _ => {}
    }
    out
}

pub(crate) fn read_text_capped(path: &Path, max_bytes: u64) -> Option<(String, u64, i64)> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > max_bytes {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.contains(&0) {
        return None;
    }
    let text = String::from_utf8(bytes).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Some((text, meta.len(), mtime_ms))
}

fn mcp_view(
    entry: &NativeMcpEntry,
    home: Option<&Path>,
    tools_count: Option<usize>,
    estimated_schema_tokens: usize,
    effective_enabled: bool,
    overridden: bool,
) -> NativeMcpView {
    NativeMcpView {
        name: entry.name.clone(),
        source: entry.source.clone(),
        source_path: display_with_tilde(Path::new(&entry.source_path), home),
        transport: entry.transport,
        sanitized_target: entry.sanitized_target.clone(),
        target_key: entry.target_key.clone(),
        env_keys: entry.env_keys.clone(),
        header_keys: entry.header_keys.clone(),
        tools_count,
        tools_unknown: entry.tools_unknown,
        confirmed_readonly: is_native_mcp_confirmed_readonly(entry),
        estimated_schema_tokens,
        native_enabled: entry.enabled,
        effective_enabled,
        overridden,
    }
}

fn scan_native_profile_uncached(
    agent_id: &str,
    driver: DriverKind,
    project_id: Option<&str>,
    local_root: Option<&Path>,
    home: Option<&Path>,
    scope_ov: &AgentOverrideScope,
    watch_fingerprint: String,
) -> ParsedNativeContext {
    let mut rule_texts: Vec<(NativeRuleItem, String)> = Vec::new();
    let mut seen_rule_paths: HashSet<String> = HashSet::new();

    let mut push_rule = |path: &Path, disp: String, layer: &str, trigger: &str, actually_loaded: bool| {
        let key = normalize_path_key(&path.to_string_lossy());
        if !seen_rule_paths.insert(key) {
            return;
        }
        let Some((text, bytes, modified_ms)) = read_text_capped(path, MAX_RULE_FILE_BYTES) else {
            return;
        };
        let raw_tok = estimate_tokens(&text);
        let truncation_warning = match agent_id {
            "antigravity" | "gemini" if bytes > 24 * 1024 => {
                Some("超出原生 24KB 单文件上限，尾部可能被 Agent 截断".into())
            }
            "codex" if bytes > 32 * 1024 => {
                Some("超出 Codex 默认 32KiB 规则上限，尾部可能被截断".into())
            }
            _ => None,
        };
        let capped_tok = match agent_id {
            "antigravity" | "gemini" => raw_tok.min(20_000),
            "codex" if bytes > 32 * 1024 => estimate_tokens(&text.chars().take(16_000).collect::<String>()),
            _ => raw_tok,
        };
        let item = NativeRuleItem {
            path: disp,
            raw_path: crate::storage::display_path(path),
            layer: layer.to_string(),
            trigger: trigger.to_string(),
            bytes,
            estimated_tokens: capped_tok,
            modified_ms,
            truncation_warning,
            actually_loaded,
            content_hash: hash_str_short(&text),
        };
        rule_texts.push((item, text));
    };

    // 1. 扫描用户级全局规则
    match agent_id {
        "codex" => {
            if let Some(d) = codex_home_dir(home) {
                for name in ["AGENTS.override.md", "AGENTS.md"] {
                    let p = d.join(name);
                    push_rule(&p, display_with_tilde(&p, home), "user_global", "always_on", true);
                }
            }
        }
        "claude" => {
            if let Some(d) = claude_home_dir(home) {
                let p = d.join("CLAUDE.md");
                push_rule(&p, display_with_tilde(&p, home), "user_global", "always_on", true);
                scan_rule_dir(&d.join("rules"), ".md", None, |fp| {
                    let trigger = detect_rule_trigger(&fp);
                    push_rule(&fp, display_with_tilde(&fp, home), "user_global", trigger, true);
                });
            }
        }
        "antigravity" | "gemini" => {
            if let Some(h) = home {
                for rel in [".gemini/config/GEMINI.md", ".gemini/config/AGENTS.md"] {
                    let p = h.join(rel);
                    push_rule(&p, display_with_tilde(&p, home), "user_global", "always_on", true);
                }
                scan_rule_dir(&h.join(".gemini/config/rules"), ".md", None, |fp| {
                    let trigger = detect_rule_trigger(&fp);
                    push_rule(&fp, display_with_tilde(&fp, home), "user_global", trigger, true);
                });
            }
        }
        "opencode" => {
            if let Some(d) = opencode_home_dir(home) {
                let p = d.join("AGENTS.md");
                push_rule(&p, display_with_tilde(&p, home), "user_global", "always_on", true);
            }
        }
        "grok" => {
            if let Some(h) = home {
                for rel in [".grok/GROK.md", ".grok/AGENTS.md"] {
                    let p = h.join(rel);
                    push_rule(&p, display_with_tilde(&p, home), "user_global", "always_on", true);
                }
            }
        }
        _ => {}
    }

    // 2. 扫描项目级规则（带软链防越界守卫）
    if let Some(root) = local_root {
        let actual_loaded = resolve_actual_native_rule_paths(agent_id, root, None);
        for (rel, abs) in actual_loaded {
            let trigger = detect_rule_trigger(&abs);
            let layer = if rel.contains('/') { "project_subdir" } else { "project_root" };
            push_rule(&abs, rel, layer, trigger, true);
        }
    }

    // 3. 扫描 Skills（五类来源：项目目录 / 项目清单 / 用户全局 / 插件捆绑 / 同名被遮蔽）
    let mut raw_skills: Vec<(String, String, String, String, String, String)> = Vec::new();
    // 顺序即优先级（高 -> 低）：项目目录 > 项目清单 > 用户全局 > 插件捆绑
    if let Some(root) = local_root {
        let proj_skill_dirs: &[&str] = match agent_id {
            "codex" => &[".codex/skills", ".agents/skills"],
            "claude" => &[".claude/skills", ".claude/commands"],
            "opencode" => &[".opencode/skills", ".claude/skills", ".agents/skills"],
            "antigravity" | "gemini" => &[".agents/skills"],
            "cursor" | "grok" => &[".agents/skills"],
            _ => &[".agents/skills"],
        };
        for rel in proj_skill_dirs {
            let dir = root.join(rel);
            for (name, desc, fp, body) in scan_skills_in_dir(&dir, Some(root), rel == &".claude/commands") {
                let disp = fp
                    .strip_prefix(root)
                    .map(|r| r.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_else(|_| crate::storage::display_path(&fp));
                raw_skills.push((
                    name,
                    desc,
                    disp,
                    crate::storage::display_path(&fp),
                    "project_dir".into(),
                    body,
                ));
            }
        }
        // 项目清单引用（.agents/skills.json）
        let manifest_p = root.join(".agents/skills.json");
        if is_confined_rule_file(root, &manifest_p, MAX_SKILL_FILE_BYTES)
            && let Some((txt, _, _)) = read_text_capped(&manifest_p, MAX_SKILL_FILE_BYTES)
            && let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt)
            && let Some(entries) = v.get("entries").and_then(|x| x.as_array())
        {
            for ent in entries.iter().take(64) {
                if let Some(name) = ent.as_str().or_else(|| ent.get("name").and_then(|n| n.as_str())) {
                    let clean = name.trim();
                    if !clean.is_empty() {
                        raw_skills.push((
                            clean.to_string(),
                            ent.get("description")
                                .and_then(|d| d.as_str())
                                .unwrap_or("来自 .agents/skills.json 项目清单")
                                .to_string(),
                            ".agents/skills.json".into(),
                            crate::storage::display_path(&manifest_p),
                            "project_manifest".into(),
                            String::new(),
                        ));
                    }
                }
            }
        }
    }

    // 用户全局 Skills 与插件捆绑 Skills
    match agent_id {
        "codex" => {
            if let Some(d) = codex_home_dir(home) {
                for (name, desc, fp, body) in scan_skills_in_dir(&d.join("skills"), None, false) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "user_global".into(), body));
                }
                for (name, desc, fp, body) in scan_plugin_skills(&d.join("plugins")) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "plugin_bundled".into(), body));
                }
            }
        }
        "claude" => {
            if let Some(d) = claude_home_dir(home) {
                for (name, desc, fp, body) in scan_skills_in_dir(&d.join("skills"), None, false) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "user_global".into(), body));
                }
                for (name, desc, fp, body) in scan_skills_in_dir(&d.join("commands"), None, true) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "user_global".into(), body));
                }
            }
        }
        "antigravity" | "gemini" => {
            if let Some(h) = home {
                for (name, desc, fp, body) in scan_skills_in_dir(&h.join(".gemini/config/skills"), None, false) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "user_global".into(), body));
                }
                for (name, desc, fp, body) in scan_plugin_skills(&h.join(".gemini/config/plugins")) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "plugin_bundled".into(), body));
                }
            }
        }
        "opencode" => {
            if let Some(d) = opencode_home_dir(home) {
                for (name, desc, fp, body) in scan_skills_in_dir(&d.join("skills"), None, false) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "user_global".into(), body));
                }
            }
        }
        "grok" => {
            if let Some(h) = home {
                for (name, desc, fp, body) in scan_plugin_skills(&h.join(".grok/plugins")) {
                    raw_skills.push((name, desc, display_with_tilde(&fp, home), crate::storage::display_path(&fp), "plugin_bundled".into(), body));
                }
            }
        }
        _ => {}
    }

    // 同名 Skill 遮蔽判定（Claude 为个人级覆盖项目级，其余为项目级优先于个人级）
    if agent_id == "claude" {
        raw_skills.sort_by_key(|(_, _, _, _, src, _)| match src.as_str() {
            "user_global" => 0,
            "plugin_bundled" => 1,
            "project_dir" => 2,
            _ => 3,
        });
    }

    let disabled_skill_set: HashSet<String> = scope_ov
        .disabled_skills
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut seen_skill_winner: HashMap<String, String> = HashMap::new();
    let mut skills: Vec<NativeSkillItem> = Vec::new();
    let mut skill_bodies: BTreeMap<String, String> = BTreeMap::new();
    let mut found_skill_names: HashSet<String> = HashSet::new();

    for (name, desc, disp, raw_p, source, body) in raw_skills {
        let key = name.to_ascii_lowercase();
        found_skill_names.insert(key.clone());
        let dir_tokens = (estimate_tokens(&name) + estimate_tokens(&desc) + 12).max(20);
        let body_tokens = if body.is_empty() { 0 } else { estimate_tokens(&body) };
        let (final_source, shadowed_by) = if let Some(winner) = seen_skill_winner.get(&key) {
            ("shadowed".to_string(), Some(winner.clone()))
        } else {
            seen_skill_winner.insert(key.clone(), format!("{source}:{disp}"));
            if !body.is_empty() {
                skill_bodies.insert(name.clone(), body);
            }
            (source, None)
        };
        let is_overridden_off = disabled_skill_set.contains(&key);
        let effective_enabled = shadowed_by.is_none() && !is_overridden_off;
        skills.push(NativeSkillItem {
            name,
            description: desc,
            path: disp,
            raw_path: raw_p,
            source: final_source,
            shadowed_by,
            dir_tokens,
            body_tokens,
            native_enabled: true,
            effective_enabled,
            overridden: is_overridden_off,
        });
    }
    skills.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()).then_with(|| a.source.cmp(&b.source)));

    let stale_override_skills: Vec<String> = scope_ov
        .disabled_skills
        .iter()
        .filter(|s| !found_skill_names.contains(&s.to_ascii_lowercase()))
        .cloned()
        .collect();

    // 4. 扫描本机原生 MCP（Parse-Time 强脱敏，绝不读密钥）
    let (mut native_mcps, lost) = split_shadowed_mcps(discover_native_mcps_layered(agent_id, local_root, home));
    let shadowed_mcps: Vec<NativeMcpView> = lost
        .iter()
        .filter(|e| e.enabled)
        .map(|e| mcp_view(e, home, None, 0, false, false))
        .collect();
    let readonly_marked: HashSet<String> = scope_ov
        .readonly_marked_mcps
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let disabled_mcp_set: HashSet<String> = scope_ov
        .disabled_mcps
        .iter()
        .map(|s| s.to_ascii_lowercase())
        .collect();
    let mut found_mcp_names: HashSet<String> = HashSet::new();
    let mut mcps: Vec<NativeMcpView> = Vec::new();
    for entry in &mut native_mcps {
        let key = entry.name.to_ascii_lowercase();
        found_mcp_names.insert(key.clone());
        if readonly_marked.contains(&key) {
            entry.confirmed_readonly = true;
        }
        let overridden_off = disabled_mcp_set.contains(&key);
        let effective_enabled = entry.enabled && !overridden_off;
        let tools_count = (!entry.tools_unknown && !entry.known_tools.is_empty()).then_some(entry.known_tools.len());
        // 按 Carbon §6.1 估算：已知工具数 × 160 tok，未知工具数按保守经验 600 tok/Server 并标 tools_unknown=true
        let estimated_schema_tokens = if !effective_enabled {
            0
        } else if let Some(cnt) = tools_count {
            cnt * 160
        } else {
            600
        };
        mcps.push(mcp_view(entry, home, tools_count, estimated_schema_tokens, effective_enabled, overridden_off));
    }
    mcps.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()));

    let stale_override_mcps: Vec<String> = scope_ov
        .disabled_mcps
        .iter()
        .filter(|s| !found_mcp_names.contains(&s.to_ascii_lowercase()))
        .cloned()
        .collect();

    let total_rules_tokens: usize = rule_texts
        .iter()
        .filter(|(r, _)| r.actually_loaded && r.trigger == "always_on")
        .map(|(r, _)| r.estimated_tokens)
        .sum();
    let total_skills_dir_tokens: usize = skills
        .iter()
        .filter(|s| s.effective_enabled)
        .map(|s| s.dir_tokens)
        .sum();
    let total_mcp_schema_tokens: usize = mcps
        .iter()
        .filter(|m| m.effective_enabled)
        .map(|m| m.estimated_schema_tokens)
        .sum();
    let has_unknown_mcp_tools = mcps.iter().any(|m| m.effective_enabled && m.tools_unknown);

    let rules: Vec<NativeRuleItem> = rule_texts.iter().map(|(r, _)| r.clone()).collect();
    let profile = AgentNativeProfile {
        agent_id: agent_id.to_string(),
        project_id: project_id.map(str::to_string),
        watch_fingerprint,
        capability: capability_for_agent(agent_id, driver),
        rules,
        skills,
        mcps,
        stale_override_skills,
        stale_override_mcps,
        total_rules_tokens,
        total_skills_dir_tokens,
        total_mcp_schema_tokens,
        has_unknown_mcp_tools,
        scanned_at_ms: ids::now_ms(),
        conflicts: Vec::new(),
    };

    ParsedNativeContext {
        profile,
        rule_texts,
        skill_bodies,
        native_mcps,
        shadowed_mcps,
    }
}

fn scan_rule_dir(dir: &Path, ext: &str, confine_root: Option<&Path>, mut on_file: impl FnMut(PathBuf)) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = rd
        .flatten()
        .take(64)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.to_ascii_lowercase().ends_with(ext))
        })
        .collect();
    paths.sort();
    for p in paths {
        if let Some(root) = confine_root
            && !is_confined_rule_file(root, &p, MAX_RULE_FILE_BYTES)
        {
            continue;
        }
        on_file(p);
    }
}

fn detect_rule_trigger(path: &Path) -> &'static str {
    let Some((txt, _, _)) = read_text_capped(path, 8192) else {
        return "always_on";
    };
    let head: String = txt.lines().take(20).collect::<Vec<_>>().join("\n").to_ascii_lowercase();
    if head.contains("alwaysapply: false")
        || head.contains("trigger: model_decision")
        || (head.starts_with("---") && (head.contains("\npaths:") || head.contains("\nglobs:")))
    {
        "on_demand"
    } else {
        "always_on"
    }
}

pub(crate) fn scan_skills_in_dir(
    dir: &Path,
    confine_root: Option<&Path>,
    flat_markdown_commands: bool,
) -> Vec<(String, String, PathBuf, String)> {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<PathBuf> = rd.flatten().take(MAX_SKILLS_PER_DIR).map(|e| e.path()).collect();
    entries.sort();
    let mut out = Vec::new();

    for p in entries {
        if flat_markdown_commands {
            if p.extension().and_then(|s| s.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("md")) {
                if let Some(root) = confine_root
                    && !is_confined_rule_file(root, &p, MAX_SKILL_FILE_BYTES)
                {
                    continue;
                }
                if let Some((txt, _, _)) = read_text_capped(&p, MAX_SKILL_FILE_BYTES) {
                    let fallback = p.file_stem().and_then(|s| s.to_str()).unwrap_or("command").to_string();
                    let (name, desc) = parse_skill_frontmatter(&txt, &fallback);
                    out.push((name, desc, p, txt));
                }
            }
            continue;
        }
        let skill_md = p.join("SKILL.md");
        if let Some(root) = confine_root {
            if !is_confined_rule_file(root, &skill_md, MAX_SKILL_FILE_BYTES) {
                continue;
            }
        }
        if let Some((txt, _, _)) = read_text_capped(&skill_md, MAX_SKILL_FILE_BYTES) {
            let fallback = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("skill")
                .to_string();
            let (name, desc) = parse_skill_frontmatter(&txt, &fallback);
            out.push((name, desc, skill_md, txt));
        }
    }
    out
}

fn scan_plugin_skills(plugins_dir: &Path) -> Vec<(String, String, PathBuf, String)> {
    let Ok(rd) = std::fs::read_dir(plugins_dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut dirs: Vec<PathBuf> = rd.flatten().take(64).map(|e| e.path()).collect();
    dirs.sort();
    for pdir in dirs {
        let sk_dir = pdir.join("skills");
        if sk_dir.is_dir() {
            out.extend(scan_skills_in_dir(&sk_dir, None, false));
        }
    }
    out
}

fn parse_skill_frontmatter(text: &str, fallback_name: &str) -> (String, String) {
    let mut name = fallback_name.to_string();
    let mut desc = String::new();
    let mut lines = text.lines();
    if lines.next().map(str::trim) == Some("---") {
        for line in lines.by_ref() {
            let t = line.trim();
            if t == "---" {
                break;
            }
            if let Some(rest) = t.strip_prefix("name:") {
                let v = rest.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    name = v.to_string();
                }
            } else if let Some(rest) = t.strip_prefix("description:") {
                let v = rest.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    desc = v.chars().take(160).collect();
                }
            }
        }
    }
    if desc.is_empty() {
        desc = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("---") && !l.starts_with('#'))
            .unwrap_or("")
            .chars()
            .take(140)
            .collect();
    }
    (name, desc)
}

/// 只读脱敏预览原生规则文件（仅允许预览白名单扫描结果内的规则路径，绝不允许任意路径读取或编辑写回）。
pub fn read_sanitized_rule_preview(
    parsed: &ParsedNativeContext,
    raw_path: &str,
) -> Result<String, String> {
    let want = normalize_path_key(raw_path);
    let Some((_, text)) = parsed
        .rule_texts
        .iter()
        .find(|(item, _)| normalize_path_key(&item.raw_path) == want || normalize_path_key(&item.path) == want)
    else {
        return Err("该路径不在当前 Agent 的只读规则白名单中，拒绝读取".into());
    };
    Ok(redact_sensitive_preview(text))
}

/// 对规则预览中的疑似密钥做二次脱敏（防止个人规则中的 Token 或凭据泄漏到前端抽屉）。
pub fn redact_sensitive_preview(text: &str) -> String {
    use std::sync::OnceLock;
    static PATTERNS: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    let pats = PATTERNS.get_or_init(|| {
        vec![
            (regex::Regex::new(r"(?i)(Bearer\s+)[A-Za-z0-9._\-~+/=]{8,}").unwrap(), "${1}***"),
            (regex::Regex::new(r"\b(sk-[A-Za-z0-9_\-]{8,}|ghp_[A-Za-z0-9]{12,}|xox[baprs]-[A-Za-z0-9\-]{8,})\b").unwrap(), "***"),
            (regex::Regex::new(r"(?i)((?:api[_-]?key|token|secret|password)\s*[=:]\s*)[^\s,;'\x22`]{6,}").unwrap(), "${1}***"),
        ]
    });
    let mut out = text.to_string();
    for (re, rep) in pats {
        out = re.replace_all(&out, *rep).into_owned();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_secret_leak_gate_across_claude_codex_gemini_fixtures() {
        let tmp = std::env::temp_dir().join(format!("dp-sec-gate-{}", ids::new_id()));
        let home = tmp.join("home");
        let repo = tmp.join("repo");
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::create_dir_all(home.join(".gemini/config")).unwrap();
        std::fs::create_dir_all(&repo).unwrap();

        std::fs::write(
            home.join(".claude.json"),
            r#"{"mcpServers":{"s1":{"url":"https://mcp.local/endpoint?apiKey=secret123","headers":{"Authorization":"Bearer xxx"},"env":{"KEY":"sk-test-secret"}}}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "[mcp_servers.s2]\nurl = \"https://mcp.local/endpoint?apiKey=secret123\"\n[mcp_servers.s2.env]\nTOKEN = \"sk-test-secret\"\n[mcp_servers.s2.headers]\nAuthorization = \"Bearer xxx\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".gemini/config/mcp_config.json"),
            r#"{"mcpServers":{"s3":{"url":"https://mcp.local/endpoint?apiKey=secret123","env":{"A":"sk-test-secret"},"headers":{"X":"Bearer xxx"}}}}"#,
        )
        .unwrap();

        let cache = AgentProfileCache::new();
        let ov = AgentExtensionOverrides::default();
        for (aid, drv) in [
            ("claude", DriverKind::ClaudeStream),
            ("codex", DriverKind::CodexAppServer),
            ("antigravity", DriverKind::Acp),
        ] {
            let ctx = cache.get_or_scan_with_home(aid, drv, Some("p1"), Some(&repo), Some(&home), &ov, true);
            let serialized = serde_json::to_string(&ctx.profile).unwrap();
            assert!(!serialized.contains("sk-test-secret"), "{aid} 泄漏 sk-test-secret: {serialized}");
            assert!(!serialized.contains("Bearer xxx"), "{aid} 泄漏 Bearer xxx: {serialized}");
            assert!(!serialized.contains("secret123"), "{aid} 泄漏 query secret123: {serialized}");
            assert_eq!(ctx.profile.mcps.len(), 1);
            assert_eq!(ctx.profile.mcps[0].sanitized_target, "https://mcp.local/endpoint");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_in_project_skills_and_rules_is_blocked() {
        use std::os::unix::fs::symlink;

        let tmp = std::env::temp_dir().join(format!("dp-symlink-gate-{}", ids::new_id()));
        let outside = tmp.join("outside_secret");
        let repo = tmp.join("repo");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(repo.join(".agents/skills/evil-skill")).unwrap();
        std::fs::create_dir_all(repo.join(".agents/rules")).unwrap();
        std::fs::write(outside.join("passwd.txt"), "OUTSIDE_SECRET_DO_NOT_READ\n").unwrap();

        symlink(outside.join("passwd.txt"), repo.join(".agents/skills/evil-skill/SKILL.md")).unwrap();
        symlink(outside.join("passwd.txt"), repo.join(".agents/rules/escape.md")).unwrap();

        let cache = AgentProfileCache::new();
        let ov = AgentExtensionOverrides::default();
        let ctx = cache.get_or_scan_with_home(
            "antigravity",
            DriverKind::Acp,
            Some("p1"),
            Some(&repo),
            None,
            &ov,
            true,
        );
        assert!(ctx.profile.skills.is_empty(), "指向仓库外的恶意 Skill 软链必须被拦截");
        assert!(ctx.profile.rules.is_empty(), "指向仓库外的恶意规则软链必须被拦截");
        assert!(!ctx.skill_bodies.values().any(|v| v.contains("OUTSIDE_SECRET_DO_NOT_READ")));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[tokio::test]
    async fn l_medium_cache_hit_spawns_zero_subprocesses_and_preserves_overrides() {
        let store = std::sync::Arc::new(std::sync::Mutex::new(Store::open_in_memory().unwrap()));
        let configs = super::super::load_configs(&store.lock().unwrap());
        let (first, first_spawned) = scan_all_cached(&store, configs.clone(), false).await;
        assert_eq!(first.len(), BUILTIN_AGENTS.len());
        assert_eq!(first_spawned, BUILTIN_AGENTS.len());

        // 第二次命中 L-Medium 持久缓存：0 次子进程派生！
        let (second, second_spawned) = scan_all_cached(&store, configs.clone(), false).await;
        assert_eq!(second.len(), BUILTIN_AGENTS.len());
        assert_eq!(second_spawned, 0, "命中 L-Medium 缓存必须 0 次子进程派生");

        // 原地水合不派生任何进程
        let hydrated = hydrate_discoveries_from_cache(&store.lock().unwrap(), configs).unwrap();
        assert_eq!(hydrated.len(), BUILTIN_AGENTS.len());
    }

    #[test]
    fn extension_overrides_merge_global_and_project_without_touching_native_files() {
        let mut store = Store::open_in_memory().unwrap();
        let mut ov = AgentExtensionOverrides::default();
        ov.set_scope(
            "claude",
            None,
            AgentOverrideScope {
                disabled_skills: vec!["blog-writer".into()],
                disabled_mcps: vec!["personal_notion".into()],
                readonly_marked_mcps: vec![],
                arbitration_mode: Some("trust_native".into()),
                slot_overrides: BTreeMap::new(),
            },
        );
        ov.set_scope(
            "claude",
            Some("proj-a"),
            AgentOverrideScope {
                disabled_skills: vec!["travel-planner".into()],
                disabled_mcps: vec![],
                readonly_marked_mcps: vec!["metrics_ro".into()],
                arbitration_mode: Some("devpulse_first".into()),
                slot_overrides: BTreeMap::new(),
            },
        );
        ov.save(&mut store).unwrap();
        let loaded = AgentExtensionOverrides::load(&store);
        let eff_a = loaded.effective_for("claude", Some("proj-a"));
        assert_eq!(eff_a.disabled_skills, vec!["blog-writer", "travel-planner"]);
        assert_eq!(eff_a.disabled_mcps, vec!["personal_notion"]);
        assert_eq!(eff_a.readonly_marked_mcps, vec!["metrics_ro"]);
        assert_eq!(eff_a.arbitration_mode.as_deref(), Some("devpulse_first"));

        // 项目 B 不受项目 A 覆盖影响
        let eff_b = loaded.effective_for("claude", Some("proj-b"));
        assert_eq!(eff_b.disabled_skills, vec!["blog-writer"]);
        assert_eq!(eff_b.arbitration_mode.as_deref(), Some("trust_native"));
    }

    #[test]
    fn read_sanitized_rule_preview_redacts_secrets_and_rejects_unlisted_paths() {
        let tmp = std::env::temp_dir().join(format!("dp-preview-{}", ids::new_id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let agents_md = tmp.join("AGENTS.md");
        std::fs::write(&agents_md, "# 规则\n\n测试令牌 Bearer abcdefgh123456 和 sk-1234567890abcd\n").unwrap();
        let cache = AgentProfileCache::new();
        let ov = AgentExtensionOverrides::default();
        let ctx = cache.get_or_scan_with_home("codex", DriverKind::CodexAppServer, None, Some(&tmp), None, &ov, true);
        let preview = read_sanitized_rule_preview(&ctx, &agents_md.to_string_lossy()).unwrap();
        assert!(!preview.contains("abcdefgh123456"));
        assert!(!preview.contains("sk-1234567890abcd"));
        assert!(read_sanitized_rule_preview(&ctx, "/etc/passwd").is_err());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
