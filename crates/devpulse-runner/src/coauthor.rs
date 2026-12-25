//! Agent → Git `Co-authored-by` 署名映射表、解析与提交信息尾行工具。
//!
//! 规则：
//! - 厂商有公开 noreply 邮箱的（如 Anthropic `noreply@anthropic.com`、OpenAI `noreply@openai.com`、
//!   GitHub `noreply@github.com`），默认使用公开 noreply 邮箱；
//! - 无公开 noreply 邮箱的（如 Antigravity 各模型、Grok、OpenCode、自定义 Agent 等），
//!   默认使用 `<agent标识>@devpulse.local` 本地标识，绝不冒充真人邮箱；
//! - 用户可在设置页自由编辑、新增（支持按 `agent_id` 或 `agent_id + model` 细分）或恢复默认，
//!   自定义覆盖持久化于本机 SQLite `meta["agent_coauthors"]`。

use std::collections::{HashMap, HashSet};

use devpulse_core::model::valid_engine_id;
use devpulse_core::{Store, StoreError};
use serde::{Deserialize, Serialize};

use crate::agents;

pub const COAUTHOR_META_KEY: &str = "agent_coauthors";
pub const LOCAL_EMAIL_DOMAIN: &str = "devpulse.local";
/// 随用户消息尾部注入的提交署名提示标签（不进 `developerInstructions` 以保系统前缀跨模型稳定；落库 userMessage 时自动滤除）。
pub const COAUTHOR_PROMPT_TAG: &str = "<!-- devpulse:coauthor -->";

/// 生成附带在用户消息尾部的 Agent 提交署名提示（仅在非只读执行阶段注入，不污染 `developerInstructions`）。
pub fn format_coauthor_user_tail_hint(resolved: &ResolvedCoAuthor) -> String {
    format!(
        "{COAUTHOR_PROMPT_TAG}\n## 提交署名约束（当前执行 Agent）\n\
         - 当前执行 Agent 为「{}」；每次执行 `git commit` 时，必须在提交信息末尾空一行后附带以下署名尾行（如已有则不重复添加）：\n  `{}`\n</devpulse-coauthor>",
        resolved.display_name, resolved.trailer
    )
}

/// 单条 Agent（或 Agent + 模型）→ `Co-authored-by` 映射项。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CoAuthorEntry {
    /// 唯一键：`agent_id` 或 `agent_id/model`（均为小写归一化形式）。
    pub key: String,
    /// 关联的 Agent ID（如 `codex`、`claude`、`antigravity`、`grok`、`opencode` 或自定义 ID）。
    pub agent_id: String,
    /// 可选：模型 ID 或家族名（留空表示该 Agent 的默认署名）。
    #[serde(default)]
    pub model: Option<String>,
    /// 署名显示名，如 `Codex`、`Claude`、`Antigravity / Gemini Neon (High)`。
    pub display_name: String,
    /// 署名邮箱，如 `noreply@openai.com`、`antigravity-neon@devpulse.local`。
    pub email: String,
    /// 是否属于系统内置项。
    #[serde(default)]
    pub builtin: bool,
    /// 是否已被用户修改或新增（内置项被用户改写后为 `true`，可一键恢复默认）。
    #[serde(default)]
    pub customized: bool,
    /// 可选说明（展示邮箱来源或用途）。
    #[serde(default)]
    pub note: String,
}

impl CoAuthorEntry {
    pub fn trailer(&self) -> String {
        format_trailer(&self.display_name, &self.email)
    }
}

/// 解析后的最终 `Co-authored-by` 署名结果。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedCoAuthor {
    pub agent_id: String,
    pub model: Option<String>,
    pub matched_key: Option<String>,
    pub display_name: String,
    pub email: String,
    pub trailer: String,
}

struct BuiltinCoAuthorSpec {
    agent_id: &'static str,
    model: Option<&'static str>,
    display_name: &'static str,
    email: &'static str,
    note: &'static str,
}

/// 内置 Agent → 署名映射表（覆盖 Codex / Claude / Antigravity 各模型 / Grok / OpenCode 及常用内置 Agent）。
const BUILTIN_COAUTHORS: &[BuiltinCoAuthorSpec] = &[
    BuiltinCoAuthorSpec {
        agent_id: "codex",
        model: None,
        display_name: "Codex",
        email: "noreply@openai.com",
        note: "OpenAI 公开 noreply 邮箱",
    },
    BuiltinCoAuthorSpec {
        agent_id: "claude",
        model: None,
        display_name: "Claude",
        email: "noreply@anthropic.com",
        note: "Anthropic 公开 noreply 邮箱",
    },
    BuiltinCoAuthorSpec {
        agent_id: "antigravity",
        model: None,
        display_name: "Antigravity",
        email: "antigravity@devpulse.local",
        note: "无公开 noreply 邮箱，使用 DevPulse 本地标识（不冒充真人）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "antigravity",
        model: Some("gemini-4-neon-high"),
        display_name: "Antigravity / Gemini Neon (High)",
        email: "antigravity-neon@devpulse.local",
        note: "Antigravity Neon 模型（DevPulse 本地标识）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "antigravity",
        model: Some("gemini-4-carbon-high"),
        display_name: "Antigravity / Gemini Carbon (High)",
        email: "antigravity-carbon@devpulse.local",
        note: "Antigravity Carbon 模型（DevPulse 本地标识）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "antigravity",
        model: Some("gemini-helium-medium"),
        display_name: "Antigravity / Gemini Helium (Medium)",
        email: "antigravity-helium@devpulse.local",
        note: "Antigravity Helium 模型（DevPulse 本地标识）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "antigravity",
        model: Some("gemini-hydrogen"),
        display_name: "Antigravity / Gemini Hydrogen",
        email: "antigravity-hydrogen@devpulse.local",
        note: "Antigravity Hydrogen 模型（DevPulse 本地标识）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "antigravity",
        model: Some("orchestrator"),
        display_name: "Antigravity / Orchestrator",
        email: "antigravity-orchestrator@devpulse.local",
        note: "Antigravity Orchestrator（DevPulse 本地标识）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "grok",
        model: None,
        display_name: "Grok",
        email: "grok@devpulse.local",
        note: "无公开 noreply 邮箱，使用 DevPulse 本地标识（不冒充真人）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "opencode",
        model: None,
        display_name: "OpenCode",
        email: "opencode@devpulse.local",
        note: "无公开 noreply 邮箱，使用 DevPulse 本地标识（不冒充真人）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "gemini",
        model: None,
        display_name: "Gemini CLI",
        email: "gemini@devpulse.local",
        note: "无公开 noreply 邮箱，使用 DevPulse 本地标识（不冒充真人）",
    },
    BuiltinCoAuthorSpec {
        agent_id: "copilot",
        model: None,
        display_name: "GitHub Copilot",
        email: "noreply@github.com",
        note: "GitHub 公开 noreply 邮箱",
    },
    BuiltinCoAuthorSpec {
        agent_id: "cursor",
        model: None,
        display_name: "Cursor Agent",
        email: "cursor@devpulse.local",
        note: "无公开 noreply 邮箱，使用 DevPulse 本地标识（不冒充真人）",
    },
];

pub fn canonical_key(agent_id: &str, model: Option<&str>) -> String {
    let aid = agent_id.trim().to_ascii_lowercase();
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("{aid}/{}", m.to_ascii_lowercase()),
        None => aid,
    }
}

pub fn slugify_local_part(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "agent".to_string()
    } else {
        trimmed.chars().take(48).collect()
    }
}

/// 生成不冒充真人的 DevPulse 本地标识邮箱，例如 `antigravity-neon@devpulse.local`。
pub fn default_local_email(agent_id: &str, model: Option<&str>) -> String {
    let a = slugify_local_part(agent_id);
    match model.map(str::trim).filter(|m| !m.is_empty()) {
        Some(m) => format!("{a}-{}@{LOCAL_EMAIL_DOMAIN}", slugify_local_part(m)),
        None => format!("{a}@{LOCAL_EMAIL_DOMAIN}"),
    }
}

pub fn format_trailer(display_name: &str, email: &str) -> String {
    let clean_name = sanitize_name(display_name);
    let clean_email = sanitize_email(email);
    format!("Co-authored-by: {clean_name} <{clean_email}>")
}

fn sanitize_name(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '<' && c != '>')
        .collect::<String>()
        .trim()
        .to_string()
}

fn sanitize_email(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_whitespace() && c != '<' && c != '>')
        .collect::<String>()
}

fn is_valid_email(email: &str) -> bool {
    if email.is_empty() || email.len() > 254 {
        return false;
    }
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    if !domain.contains('.') || domain.starts_with('.') || domain.ends_with('.') {
        return false;
    }
    local
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

pub fn builtin_entries() -> Vec<CoAuthorEntry> {
    BUILTIN_COAUTHORS
        .iter()
        .map(|s| CoAuthorEntry {
            key: canonical_key(s.agent_id, s.model),
            agent_id: s.agent_id.to_string(),
            model: s.model.map(str::to_string),
            display_name: s.display_name.to_string(),
            email: s.email.to_string(),
            builtin: true,
            customized: false,
            note: s.note.to_string(),
        })
        .collect()
}

fn load_saved_overrides(store: &Store) -> Vec<CoAuthorEntry> {
    store
        .meta_get(COAUTHOR_META_KEY)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Vec<CoAuthorEntry>>(&raw).ok())
        .unwrap_or_default()
}

fn save_overrides(store: &mut Store, overrides: &[CoAuthorEntry]) -> Result<(), StoreError> {
    if overrides.is_empty() {
        store.meta_set(COAUTHOR_META_KEY, None)
    } else {
        let raw = serde_json::to_string(overrides)?;
        store.meta_set(COAUTHOR_META_KEY, Some(&raw))
    }
}

/// 读取完整 Agent → 署名映射表：内置默认项 + 用户已保存的覆盖/自定义项 + 已配置的自定义 Agent 兜底项。
pub fn load_table(store: &Store) -> Vec<CoAuthorEntry> {
    let overrides = load_saved_overrides(store);
    let override_map: HashMap<String, CoAuthorEntry> = overrides
        .iter()
        .cloned()
        .map(|e| (canonical_key(&e.agent_id, e.model.as_deref()), e))
        .collect();

    let mut result = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    for mut b in builtin_entries() {
        let key = b.key.clone();
        seen.insert(key.clone());
        if let Some(ov) = override_map.get(&key) {
            b.display_name = ov.display_name.clone();
            b.email = ov.email.clone();
            if !ov.note.trim().is_empty() {
                b.note = ov.note.clone();
            }
            b.customized = true;
        }
        result.push(b);
    }

    // 把用户新增的自定义映射项附在后面
    for mut ov in overrides {
        let key = canonical_key(&ov.agent_id, ov.model.as_deref());
        if seen.insert(key.clone()) {
            ov.key = key;
            ov.builtin = false;
            ov.customized = true;
            result.push(ov);
        }
    }

    // 若用户添加了自定义 Agent（且尚未单独建署名项），自动展示其默认本地署名条目，方便在设置页直接修改
    for cfg in agents::load_configs(store) {
        if !cfg.builtin {
            let key = canonical_key(&cfg.id, None);
            if seen.insert(key.clone()) {
                result.push(CoAuthorEntry {
                    key,
                    agent_id: cfg.id.clone(),
                    model: None,
                    display_name: cfg.name.clone(),
                    email: default_local_email(&cfg.id, None),
                    builtin: false,
                    customized: false,
                    note: "自定义 Agent 默认本地标识（可修改）".into(),
                });
            }
        }
    }

    result
}

/// 校验并归一化一条映射项。
pub fn validate_and_normalize(mut entry: CoAuthorEntry) -> Result<CoAuthorEntry, String> {
    entry.agent_id = entry.agent_id.trim().to_ascii_lowercase();
    if !valid_engine_id(&entry.agent_id) {
        return Err("Agent ID 需以小写字母或数字开头，仅允许小写字母、数字、-、_、:（最长 64 字符）".into());
    }
    entry.model = entry
        .model
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty());
    entry.display_name = sanitize_name(&entry.display_name);
    if entry.display_name.is_empty() {
        return Err("署名显示名不能为空".into());
    }
    entry.email = sanitize_email(&entry.email);
    if entry.email.is_empty() {
        entry.email = default_local_email(&entry.agent_id, entry.model.as_deref());
    }
    if !is_valid_email(&entry.email) {
        return Err(format!(
            "署名邮箱格式无效（{}），请填写公开 noreply 邮箱或 `<agent>@{LOCAL_EMAIL_DOMAIN}`",
            entry.email
        ));
    }
    entry.note = entry.note.trim().to_string();
    entry.key = canonical_key(&entry.agent_id, entry.model.as_deref());
    Ok(entry)
}

/// 保存（新增或覆盖）一条 Agent → 署名映射项。
pub fn upsert_entry(store: &mut Store, entry: CoAuthorEntry) -> Result<Vec<CoAuthorEntry>, String> {
    let mut normalized = validate_and_normalize(entry)?;
    let builtin_map: HashMap<String, CoAuthorEntry> =
        builtin_entries().into_iter().map(|b| (b.key.clone(), b)).collect();
    normalized.builtin = builtin_map.contains_key(&normalized.key);
    normalized.customized = true;

    let mut overrides = load_saved_overrides(store);
    // 若与内置默认值完全一致，清除覆盖记录即可
    let matches_default = builtin_map.get(&normalized.key).is_some_and(|b| {
        b.display_name == normalized.display_name
            && b.email.eq_ignore_ascii_case(&normalized.email)
            && (normalized.note.is_empty() || normalized.note == b.note)
    });

    overrides.retain(|x| canonical_key(&x.agent_id, x.model.as_deref()) != normalized.key);
    if !matches_default {
        overrides.push(normalized);
    }
    save_overrides(store, &overrides).map_err(|e| e.to_string())?;
    Ok(load_table(store))
}

/// 删除一条自定义映射项（内置项不可删除，请使用重置恢复默认）。
pub fn delete_entry(store: &mut Store, key: &str) -> Result<Vec<CoAuthorEntry>, String> {
    let k = key.trim().to_ascii_lowercase();
    if builtin_entries().iter().any(|b| b.key == k) {
        return Err("内置署名映射不可删除，如需还原请点击「恢复默认」".into());
    }
    let mut overrides = load_saved_overrides(store);
    let before = overrides.len();
    overrides.retain(|x| canonical_key(&x.agent_id, x.model.as_deref()) != k);
    if overrides.len() == before {
        return Err(format!("未找到自定义署名项：{key}"));
    }
    save_overrides(store, &overrides).map_err(|e| e.to_string())?;
    Ok(load_table(store))
}

/// 恢复单条内置映射（`Some(key)`）或全部内置映射（`None`）为默认值。
pub fn reset_defaults(store: &mut Store, key: Option<&str>) -> Result<Vec<CoAuthorEntry>, String> {
    let mut overrides = load_saved_overrides(store);
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(k) => {
            let low = k.to_ascii_lowercase();
            overrides.retain(|x| canonical_key(&x.agent_id, x.model.as_deref()) != low);
        }
        None => {
            // 重置全部内置覆盖，同时保留用户为自定义 Agent 新建的映射？
            // 用户点“全部恢复默认”时清空所有自定义覆盖，回到干净默认映射表。
            overrides.clear();
        }
    }
    save_overrides(store, &overrides).map_err(|e| e.to_string())?;
    Ok(load_table(store))
}

fn model_family_token(raw: &str) -> Option<&'static str> {
    let low = raw.to_ascii_lowercase();
    for tok in ["neon", "carbon", "helium", "hydrogen", "orchestrator", "opus", "sonnet", "haiku"] {
        if low.contains(tok) {
            return Some(tok);
        }
    }
    None
}

/// 基于给定映射表解析指定 Agent（及可选模型）的最终 `Co-authored-by` 署名。
///
/// 匹配优先级：
/// 1. 精确命中 `(agent_id, model)`；
/// 2. 同一 `agent_id` 下命中模型家族（如 `Gemini Neon (Medium)` / `neon` 命中 `antigravity/gemini-4-neon-high`）；
/// 3. 命中 `agent_id` 默认映射（如传入具体模型且显示名未含模型名，自动展示 `<显示名> / <模型>`）；
/// 4. 未登记的内置或自定义 Agent 自动合成 `<显示名>` + `<agent-id>@devpulse.local`，不冒充真人。
pub fn resolve_from_table(
    table: &[CoAuthorEntry],
    agent_id: &str,
    model: Option<&str>,
    fallback_name: Option<&str>,
) -> ResolvedCoAuthor {
    let aid = agent_id.trim().to_ascii_lowercase();
    let aid = if aid.is_empty() { "agent".to_string() } else { aid };
    let clean_model = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(str::to_string);

    // 1. 精确匹配 (agent_id, model)
    if let Some(ref m) = clean_model {
        let exact_key = canonical_key(&aid, Some(m));
        if let Some(entry) = table.iter().find(|e| e.key == exact_key) {
            return ResolvedCoAuthor {
                agent_id: aid,
                model: clean_model,
                matched_key: Some(entry.key.clone()),
                display_name: entry.display_name.clone(),
                email: entry.email.clone(),
                trailer: entry.trailer(),
            };
        }
        // 也允许按 display_name 精确匹配（例如 Antigravity UI 传入 "Gemini Neon (High)"）
        let m_low = m.to_ascii_lowercase();
        if let Some(entry) = table.iter().find(|e| {
            e.agent_id == aid
                && e.model.is_some()
                && e.display_name.to_ascii_lowercase().contains(&m_low)
        }) {
            return ResolvedCoAuthor {
                agent_id: aid,
                model: clean_model,
                matched_key: Some(entry.key.clone()),
                display_name: entry.display_name.clone(),
                email: entry.email.clone(),
                trailer: entry.trailer(),
            };
        }

        // 2. 同 Agent 模型家族匹配（例如 gemini-4-neon-medium / Gemini Neon (Low) -> antigravity-neon@devpulse.local）
        if let Some(fam) = model_family_token(m)
            && let Some(entry) = table.iter().find(|e| {
                e.agent_id == aid
                    && e.model
                        .as_deref()
                        .and_then(model_family_token)
                        == Some(fam)
            })
        {
            let base_name = table
                .iter()
                .find(|e| e.agent_id == aid && e.model.is_none())
                .map(|e| e.display_name.as_str())
                .or(fallback_name)
                .unwrap_or(&aid);
            // 若传入的是简短别名（如 "neon"），直接用映射表规范名；若传入具体变体名（如 "Gemini Neon (Medium)"），保留变体
            let display_name = if m_low == fam {
                entry.display_name.clone()
            } else if m_low.contains(&base_name.to_ascii_lowercase()) {
                sanitize_name(m)
            } else {
                format!("{} / {}", sanitize_name(base_name), sanitize_name(m))
            };
            let trailer = format_trailer(&display_name, &entry.email);
            return ResolvedCoAuthor {
                agent_id: aid,
                model: clean_model,
                matched_key: Some(entry.key.clone()),
                display_name,
                email: entry.email.clone(),
                trailer,
            };
        }
    }

    // 3. 命中 Agent 默认项
    if let Some(entry) = table.iter().find(|e| e.agent_id == aid && e.model.is_none()) {
        let display_name = match clean_model.as_deref() {
            Some(m) if !entry.display_name.to_ascii_lowercase().contains(&m.to_ascii_lowercase()) => {
                format!("{} / {}", entry.display_name, sanitize_name(m))
            }
            _ => entry.display_name.clone(),
        };
        let trailer = format_trailer(&display_name, &entry.email);
        return ResolvedCoAuthor {
            agent_id: aid,
            model: clean_model,
            matched_key: Some(entry.key.clone()),
            display_name,
            email: entry.email.clone(),
            trailer,
        };
    }

    // 4. 兜底：从内置 Agent 规格或自定义名称合成 DevPulse 本地标识
    let base_name = fallback_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| agents::builtin_spec(&aid).map(|s| s.name.to_string()))
        .unwrap_or_else(|| aid.clone());
    let display_name = match clean_model.as_deref() {
        Some(m) if !base_name.to_ascii_lowercase().contains(&m.to_ascii_lowercase()) => {
            format!("{} / {}", sanitize_name(&base_name), sanitize_name(m))
        }
        _ => sanitize_name(&base_name),
    };
    let email = default_local_email(&aid, None);
    let trailer = format_trailer(&display_name, &email);
    ResolvedCoAuthor {
        agent_id: aid,
        model: clean_model,
        matched_key: None,
        display_name,
        email,
        trailer,
    }
}

/// 直接从 SQLite Store 读取映射表并解析指定 Agent 的署名。
pub fn resolve(
    store: &Store,
    agent_id: &str,
    model: Option<&str>,
    fallback_name: Option<&str>,
) -> ResolvedCoAuthor {
    let table = load_table(store);
    resolve_from_table(&table, agent_id, model, fallback_name)
}

// ------------------------------------------------------------------ 提交信息检测与追加工具

/// 剥离 Git 提交信息中的 `#` 注释行与剪刀线（`# ------------------------ >8 ------------------------`）之后内容。
pub fn strip_git_comments(raw: &str) -> String {
    let mut kept = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("# ------------------------ >8 ------------------------") {
            break;
        }
        if trimmed.starts_with('#') {
            continue;
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_string()
}

/// 判断单行是否为有效的 `Co-authored-by: <name> <email>` 署名尾行（大小写不敏感）。
pub fn is_co_authored_by_line(line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.len() < "co-authored-by:".len() {
        return false;
    }
    let Some(rest) = trimmed
        .get(.."co-authored-by:".len())
        .filter(|prefix| prefix.eq_ignore_ascii_case("co-authored-by:"))
        .map(|_| trimmed["co-authored-by:".len()..].trim())
    else {
        return false;
    };
    let Some((name, after_lt)) = rest.split_once('<') else {
        return false;
    };
    let Some(email) = after_lt.strip_suffix('>') else {
        return false;
    };
    !name.trim().is_empty() && is_valid_email(email.trim())
}

/// 判断提交信息是否已包含至少一行有效的 `Co-authored-by` 署名。
pub fn has_co_authored_by(message: &str) -> bool {
    let clean = strip_git_comments(message);
    clean.lines().any(is_co_authored_by_line)
}

fn is_trailer_line(line: &str) -> bool {
    let trimmed = line.trim();
    let Some((key, val)) = trimmed.split_once(':') else {
        return false;
    };
    if key.is_empty() || val.trim().is_empty() {
        return false;
    }
    key.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && key.contains('-')
}

fn extract_trailer_email(line: &str) -> Option<String> {
    let (_, after_lt) = line.trim().split_once('<')?;
    let email = after_lt.strip_suffix('>')?.trim();
    (!email.is_empty()).then(|| email.to_ascii_lowercase())
}

/// 幂等追加 `Co-authored-by` 尾行到提交信息末尾：
/// - 若已存在相同尾行或相同邮箱的 `Co-authored-by` 行，直接原样返回（不重复追加）；
/// - 若末尾已有其他 Git trailer（如 `Signed-off-by:` / 另一条 `Co-authored-by:`），紧接下一行追加；
/// - 否则空一行后追加，符合 Git trailer 规范。
pub fn append_co_authored_by(message: &str, trailer: &str) -> String {
    let base = message.trim_end();
    let clean_trailer = trailer.trim();
    if base.is_empty() || clean_trailer.is_empty() {
        return base.to_string();
    }

    let target_email = extract_trailer_email(clean_trailer);
    for line in base.lines() {
        let lt = line.trim();
        if lt.eq_ignore_ascii_case(clean_trailer) {
            return base.to_string();
        }
        if is_co_authored_by_line(lt)
            && target_email.is_some()
            && extract_trailer_email(lt) == target_email
        {
            return base.to_string();
        }
    }

    let last_line = base.lines().last().unwrap_or("");
    if is_trailer_line(last_line) {
        format!("{base}\n{clean_trailer}")
    } else {
        format!("{base}\n\n{clean_trailer}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::{AgentConfig, DriverKind};

    #[test]
    fn builtin_table_covers_codex_claude_antigravity_models_grok_opencode() {
        let store = Store::open_in_memory().unwrap();
        let table = load_table(&store);
        for key in [
            "codex",
            "claude",
            "antigravity",
            "antigravity/gemini-4-neon-high",
            "antigravity/gemini-4-carbon-high",
            "antigravity/gemini-helium-medium",
            "antigravity/gemini-hydrogen",
            "antigravity/orchestrator",
            "grok",
            "opencode",
        ] {
            assert!(
                table.iter().any(|e| e.key == key),
                "内置映射表缺少关键项：{key}"
            );
        }
        assert_eq!(
            resolve(&store, "claude", None, None).trailer,
            "Co-authored-by: Claude <noreply@anthropic.com>"
        );
        assert_eq!(
            resolve(&store, "codex", None, None).trailer,
            "Co-authored-by: Codex <noreply@openai.com>"
        );
        assert_eq!(
            resolve(&store, "grok", None, None).trailer,
            "Co-authored-by: Grok <grok@devpulse.local>"
        );
        assert_eq!(
            resolve(&store, "opencode", None, None).trailer,
            "Co-authored-by: OpenCode <opencode@devpulse.local>"
        );
    }

    #[test]
    fn resolve_handles_exact_model_family_agent_default_and_custom_fallback() {
        let store = Store::open_in_memory().unwrap();

        // 精确命中 Antigravity 模型
        let neon = resolve(&store, "antigravity", Some("gemini-4-neon-high"), Some("Antigravity"));
        assert_eq!(neon.email, "antigravity-neon@devpulse.local");
        assert_eq!(
            neon.trailer,
            "Co-authored-by: Antigravity / Gemini Neon (High) <antigravity-neon@devpulse.local>"
        );

        // 家族匹配变体模型（Gemini Carbon Medium）
        let carbon_med = resolve(&store, "antigravity", Some("Gemini Carbon (Medium)"), Some("Antigravity"));
        assert_eq!(carbon_med.email, "antigravity-carbon@devpulse.local");
        assert_eq!(
            carbon_med.trailer,
            "Co-authored-by: Antigravity / Gemini Carbon (Medium) <antigravity-carbon@devpulse.local>"
        );

        // Agent 默认项附带具体模型
        let claude_opus = resolve(&store, "claude", Some("claude-opus-4-6"), Some("Claude Code"));
        assert_eq!(
            claude_opus.trailer,
            "Co-authored-by: Claude / claude-opus-4-6 <noreply@anthropic.com>"
        );

        // 未登记的自定义 Agent 使用 devpulse.local 本地标识，绝不冒充真人
        let custom = resolve(&store, "my-acp", Some("team-v1"), Some("My ACP"));
        assert_eq!(custom.email, "my-acp@devpulse.local");
        assert_eq!(
            custom.trailer,
            "Co-authored-by: My ACP / team-v1 <my-acp@devpulse.local>"
        );
    }

    #[test]
    fn settings_crud_overrides_custom_and_reset_work() {
        let mut store = Store::open_in_memory().unwrap();

        // 1. 修改内置项（Grok）
        let list = upsert_entry(
            &mut store,
            CoAuthorEntry {
                key: "grok".into(),
                agent_id: "grok".into(),
                model: None,
                display_name: "Grok Team".into(),
                email: "grok-bot@devpulse.local".into(),
                builtin: true,
                customized: true,
                note: "团队自定义".into(),
            },
        )
        .unwrap();
        let grok = list.iter().find(|e| e.key == "grok").unwrap();
        assert!(grok.builtin && grok.customized);
        assert_eq!(grok.display_name, "Grok Team");
        assert_eq!(grok.email, "grok-bot@devpulse.local");

        // 内置项不可直接删除，只能恢复默认
        assert!(delete_entry(&mut store, "grok").is_err());

        // 2. 新增自定义 Agent + 模型映射（空邮箱自动补 @devpulse.local）
        let list = upsert_entry(
            &mut store,
            CoAuthorEntry {
                key: String::new(),
                agent_id: "my-bot".into(),
                model: Some("v2".into()),
                display_name: "My Bot v2".into(),
                email: String::new(),
                builtin: false,
                customized: true,
                note: String::new(),
            },
        )
        .unwrap();
        let custom = list.iter().find(|e| e.key == "my-bot/v2").unwrap();
        assert_eq!(custom.email, "my-bot-v2@devpulse.local");
        assert_eq!(
            resolve(&store, "my-bot", Some("v2"), None).trailer,
            "Co-authored-by: My Bot v2 <my-bot-v2@devpulse.local>"
        );

        // 3. 删除自定义映射
        let list = delete_entry(&mut store, "my-bot/v2").unwrap();
        assert!(!list.iter().any(|e| e.key == "my-bot/v2"));

        // 4. 恢复内置默认
        let list = reset_defaults(&mut store, Some("grok")).unwrap();
        let grok = list.iter().find(|e| e.key == "grok").unwrap();
        assert!(!grok.customized);
        assert_eq!(grok.email, "grok@devpulse.local");

        // 5. 校验非法邮箱与自定义 Agent 自动出现在映射表中
        assert!(
            upsert_entry(
                &mut store,
                CoAuthorEntry {
                    key: "bad".into(),
                    agent_id: "bad".into(),
                    model: None,
                    display_name: "Bad".into(),
                    email: "not-an-email".into(),
                    builtin: false,
                    customized: true,
                    note: String::new(),
                },
            )
            .is_err()
        );
        agents::upsert_config(
            &mut store,
            AgentConfig {
                id: "team-cli".into(),
                name: "Team CLI".into(),
                vendor: "自定义".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::Acp,
                explorer_tier: None,
                command: Some("/usr/local/bin/team-cli".into()),
                args: vec!["acp".into()],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            },
        )
        .unwrap();
        let list = load_table(&store);
        assert!(list.iter().any(|e| e.key == "team-cli" && e.email == "team-cli@devpulse.local"));
    }

    #[test]
    fn detect_and_append_co_authored_by_is_idempotent_and_trailer_aware() {
        let trailer = "Co-authored-by: Codex <noreply@openai.com>";

        // 单行消息：空一行后追加
        let m1 = append_co_authored_by("feat(core): 新增署名映射", trailer);
        assert_eq!(m1, "feat(core): 新增署名映射\n\nCo-authored-by: Codex <noreply@openai.com>");
        assert!(has_co_authored_by(&m1));

        // 幂等：重复追加不会多写一行
        assert_eq!(append_co_authored_by(&m1, trailer), m1);
        // 大小写不同或同邮箱不同显示名也不重复追加
        assert_eq!(
            append_co_authored_by(
                "feat(core): x\n\nco-authored-by: Codex / gpt-5 <noreply@openai.com>",
                trailer
            ),
            "feat(core): x\n\nco-authored-by: Codex / gpt-5 <noreply@openai.com>"
        );

        // 已有其他 trailer（如另一 Agent 署名或 Signed-off-by）：紧接下一行追加
        let with_other = "feat: dual\n\nCo-authored-by: Claude <noreply@anthropic.com>";
        assert_eq!(
            append_co_authored_by(with_other, trailer),
            "feat: dual\n\nCo-authored-by: Claude <noreply@anthropic.com>\nCo-authored-by: Codex <noreply@openai.com>"
        );

        // 注释中的 Co-authored-by 不算有效署名
        let only_comment = "feat: no real trailer\n# Co-authored-by: Fake <fake@example.com>\n";
        assert!(!has_co_authored_by(only_comment));
        assert!(!has_co_authored_by("feat: plain commit message"));
    }
}
