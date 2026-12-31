//! 进程外标准插件协议契约（JSON-RPC 2.0 over `stdio` + 单次 `oneshot` 钩子协议）：
//! - `kb/sync`：外部知识库源同步与落盘前安全扫描（单篇 ≤512 KiB、禁敏感密钥与隐藏控制符、只写本机虚拟层 `@plugin/<slug>/...`）；
//! - `hook/invoke`：4 个轻量挂载点（`before_turn_start`、`on_approval_request` 仅限收紧严禁放行、`before_commit`/`before_merge`、`before_outbound_share`）；
//! - `channel/*`：第三方消息渠道提单（无明确指派时团队模式强制入 `status='pool'` 待认领池）、免绑 `external_id` 取消/停止鉴权、出站卡片强制脱敏；
//! - `command/execute`：`Ctrl+K / ⌘K` 快捷命令触发。

use std::path::{Path, PathBuf};

use devpulse_core::capsule::{CapsuleContext, CapsulePluginRef};
use devpulse_core::plugin_pkg::check_rel_pkg_path;
use devpulse_core::sanitize::{detect_secret_reason, scan_and_redact_text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const MAX_PLUGIN_KB_DOC_BYTES: usize = 512 * 1024;
pub const MAX_PLUGIN_KB_DOCS_PER_SYNC: usize = 500;

// ==================== 1. 外部知识库源（kb-source） ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbSyncDoc {
    /// 相对虚拟子路径（如 `guide/onboarding.md`），落盘为 `@plugin/<slug>/guide/onboarding.md`
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default = "default_kb_category")]
    pub category: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(alias = "markdown")]
    pub body: String,
}

fn default_kb_category() -> String {
    "guide".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KbSyncResponse {
    #[serde(default)]
    pub docs: Vec<KbSyncDoc>,
}

fn has_hidden_directional_or_tag_char(text: &str) -> bool {
    let mut flag = false;
    text.chars().any(|c| match c {
        '\u{1F3F4}' => {
            flag = true;
            false
        }
        '\u{E0020}'..='\u{E007F}' => !flag,
        '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{E0000}'..='\u{E001F}' => true,
        _ => {
            flag = false;
            false
        }
    })
}

/// 校验并将 `kb/sync` 返回的 Markdown 文档原子落盘至本机虚拟叠加层目录（绝不写用户 Git 仓库）。
pub fn validate_and_persist_kb_docs(
    overlay_dir: &Path,
    slug: &str,
    docs: &[KbSyncDoc],
) -> Result<usize, String> {
    if docs.len() > MAX_PLUGIN_KB_DOCS_PER_SYNC {
        return Err(format!(
            "单次同步文档过多（{} 篇，上限 {} 篇）",
            docs.len(),
            MAX_PLUGIN_KB_DOCS_PER_SYNC
        ));
    }

    let mut prepared: Vec<(String, String)> = Vec::with_capacity(docs.len());
    for (idx, doc) in docs.iter().enumerate() {
        let mut rel = doc.path.trim().replace('\\', "/");
        rel = rel.trim_matches('/').to_string();
        if !rel.ends_with(".md") {
            rel.push_str(".md");
        }
        if check_rel_pkg_path(&rel).is_err() {
            return Err(format!("第 {} 篇文档路径不合法：{}", idx + 1, doc.path));
        }
        if doc.body.len() > MAX_PLUGIN_KB_DOC_BYTES {
            return Err(format!(
                "文档 {rel} 超过 512 KiB 单篇上限（{} 字节）",
                doc.body.len()
            ));
        }
        if doc.body.contains('\0') || has_hidden_directional_or_tag_char(&doc.body) || has_hidden_directional_or_tag_char(&doc.title) {
            return Err(format!(
                "文档 {rel} 含不可见方向/标签控制字符或二进制字节，已拦截落盘"
            ));
        }
        if let Some(secret_reason) = detect_secret_reason(&rel, &doc.body)
            .or_else(|| detect_secret_reason("", &doc.title))
        {
            return Err(format!(
                "文档 {rel} 命中敏感凭据扫描（{secret_reason}），已拦截落盘"
            ));
        }

        let rendered = render_plugin_kb_markdown(slug, doc);
        if rendered.len() > MAX_PLUGIN_KB_DOC_BYTES + 4096 {
            return Err(format!("文档 {rel} 渲染后超出大小上限"));
        }
        prepared.push((rel, rendered));
    }

    // 先写入同父目录临时目录后原子替换，避免半截状态，且绝不触碰用户 Git 仓库
    let parent = overlay_dir
        .parent()
        .ok_or("无法定位插件知识库缓存父目录")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("创建插件缓存目录失败：{e}"))?;
    let staging = tempfile::Builder::new()
        .prefix(&format!(".kb-{slug}-"))
        .tempdir_in(parent)
        .map_err(|e| format!("创建插件知识库暂存目录失败：{e}"))?;

    for (rel, content) in &prepared {
        let target = staging.path().join(rel);
        if let Some(p) = target.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        std::fs::write(&target, content).map_err(|e| format!("写入 {rel} 失败：{e}"))?;
    }

    if overlay_dir.exists() {
        let _ = std::fs::remove_dir_all(overlay_dir);
    }
    let staged_path = staging.keep();
    std::fs::rename(&staged_path, overlay_dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(&staged_path);
        format!("原子切换插件知识库缓存失败：{e}")
    })?;

    Ok(prepared.len())
}

fn render_plugin_kb_markdown(slug: &str, doc: &KbSyncDoc) -> String {
    let trimmed = doc.body.trim();
    if trimmed.starts_with("---\n") || trimmed.starts_with("---\r\n") {
        return format!("{trimmed}\n");
    }
    let cat = match doc.category.trim() {
        "rule" | "sop" | "decision" | "architecture" | "pitfall" | "contract" | "guide" => {
            doc.category.trim()
        }
        _ => "guide",
    };
    let mut tags: Vec<String> = doc
        .tags
        .iter()
        .map(|t| t.trim().replace(['"', '\'', '\n', '\r'], ""))
        .filter(|t| !t.is_empty())
        .take(8)
        .collect();
    if !tags.iter().any(|t| t == slug) {
        tags.insert(0, slug.to_string());
    }
    let tags_str = tags
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    let title = doc.title.trim();
    if title.is_empty() || trimmed.starts_with("# ") {
        format!("---\ncategory: {cat}\ntags: [{tags_str}]\n---\n{trimmed}\n")
    } else {
        format!("---\ncategory: {cat}\ntags: [{tags_str}]\n---\n# {title}\n\n{trimmed}\n")
    }
}

/// 定位插件在某项目下的虚拟知识库叠加层目录：`<data_dir>/plugin-data/<slug>/kb/<project_id>/`
pub fn plugin_kb_overlay_dir(data_dir: &Path, slug: &str, project_id: &str) -> PathBuf {
    let safe_pid: String = project_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let pid = if safe_pid.is_empty() {
        "_global"
    } else {
        &safe_pid
    };
    data_dir.join("plugin-data").join(slug).join("kb").join(pid)
}

// ==================== 2. 任务轻量钩子（task-hook） ====================

/// `on_approval_request` 裁决结果：**只能收紧（`Deny` / `ForceHuman`），严禁自动放行（`Allow`）**。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalTightenDecision {
    /// 不改变宿主原有审批策略
    Pass,
    /// 即使在 FullAccess / Auto 档位也强制弹出人工审批卡
    ForceHuman {
        plugin: String,
        reason: String,
    },
    /// 直接拦截拒绝该高危操作
    Deny {
        plugin: String,
        reason: String,
    },
}

/// 解析插件返回的审批钩子结果；任何企图返回 `allow` / `approve` / `accept` 的越权响应一律强制降为 `Pass` 并留痕警告。
pub fn parse_approval_hook_output(
    plugin_slug: &str,
    raw: &Value,
) -> (ApprovalTightenDecision, Option<String>) {
    let action = raw
        .get("action")
        .or_else(|| raw.get("decision"))
        .and_then(Value::as_str)
        .unwrap_or("pass")
        .trim()
        .to_ascii_lowercase();
    let reason = raw
        .get("reason")
        .or_else(|| raw.get("message"))
        .and_then(Value::as_str)
        .map(|s| scan_and_redact_text(s.trim()).redacted)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("插件 {plugin_slug} 安全策略拦截"));

    match action.as_str() {
        "deny" | "block" | "reject" => (
            ApprovalTightenDecision::Deny {
                plugin: plugin_slug.to_string(),
                reason,
            },
            None,
        ),
        "force_human" | "ask" | "confirm" | "require_approval" => (
            ApprovalTightenDecision::ForceHuman {
                plugin: plugin_slug.to_string(),
                reason,
            },
            None,
        ),
        "allow" | "approve" | "accept" | "allow_once" | "accept_for_session" => (
            ApprovalTightenDecision::Pass,
            Some(format!(
                "已忽略插件 {plugin_slug} 的越权自动放行请求（on_approval_request 仅允许收紧权限）"
            )),
        ),
        _ => (ApprovalTightenDecision::Pass, None),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BeforeTurnHookOutcome {
    pub injected_blocks: Vec<(String, String)>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GateHookFinding {
    pub plugin: String,
    /// `"warn"` | `"block"`
    pub level: String,
    pub message: String,
}

pub fn parse_gate_hook_output(plugin_slug: &str, raw: &Value) -> Option<GateHookFinding> {
    let status = raw
        .get("status")
        .or_else(|| raw.get("level"))
        .or_else(|| raw.get("action"))
        .and_then(Value::as_str)
        .unwrap_or("pass")
        .trim()
        .to_ascii_lowercase();
    let msg = raw
        .get("message")
        .or_else(|| raw.get("reason"))
        .and_then(Value::as_str)
        .map(|s| scan_and_redact_text(s.trim()).redacted)
        .filter(|s| !s.is_empty());
    match status.as_str() {
        "block" | "deny" | "fail" => Some(GateHookFinding {
            plugin: plugin_slug.to_string(),
            level: "block".into(),
            message: msg.unwrap_or_else(|| format!("插件 {plugin_slug} 门禁检查未通过")),
        }),
        "warn" | "warning" => Some(GateHookFinding {
            plugin: plugin_slug.to_string(),
            level: "warn".into(),
            message: msg.unwrap_or_else(|| format!("插件 {plugin_slug} 给出规范提示")),
        }),
        _ => None,
    }
}

/// 应用 `before_outbound_share` 企业私有词脱敏增补：
/// 1. 先执行宿主 `scan_and_redact_text` 硬脱敏；
/// 2. 应用插件返回的 `replace_terms` 或 `redacted_text`；
/// 3. **再次执行宿主 `scan_and_redact_text` 兜底**，确保恶意/缺陷插件无法还原或注入明文密钥。
pub fn apply_outbound_share_hook(base_redacted: &str, hook_res: &Value) -> String {
    let mut current = if let Some(custom) = hook_res.get("redacted_text").and_then(Value::as_str) {
        custom.to_string()
    } else {
        base_redacted.to_string()
    };
    if let Some(terms) = hook_res.get("replace_terms").and_then(Value::as_array) {
        for item in terms.iter().take(64) {
            if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                current = current.replace(s, "[REDACTED:CORP]");
            } else if let (Some(from), Some(to)) = (
                item.get("from").and_then(Value::as_str),
                item.get("to").and_then(Value::as_str),
            ) && !from.trim().is_empty()
            {
                current = current.replace(from, to);
            }
        }
    }
    scan_and_redact_text(&current).redacted
}

// ==================== 3. 第三方消息源渠道（channel-provider） ====================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChannelIntakePayload {
    pub channel_id: String,
    /// 外部平台发送人唯一标识（如钉钉 staffId / Slack user_id），支持免绑取消/停止鉴权
    pub external_id: String,
    #[serde(default)]
    pub sender_name: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub project_id: Option<String>,
    /// 显式指派的团队成员 user_id（为空时，团队模式**强制入 `status='pool'` 待认领池，绝不自动启动本机 Agent**）
    #[serde(default)]
    pub assignee_user_id: Option<String>,
    #[serde(default)]
    pub target_env: Option<String>,
    #[serde(default)]
    pub external_ref: Option<CapsulePluginRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NormalizedChannelIntake {
    /// `"pool"`（团队待认领池）| `"assigned"`（团队定向待接手）| `"personal_local"`（个人本机待确认单）
    pub routing: String,
    /// 团队胶囊初始状态：`pool` 或 `open`；**绝不自动启动任何成员本机 Agent**
    pub capsule_status: &'static str,
    pub auto_dispatch_agent: bool,
    pub clean_title: String,
    pub clean_body: String,
    pub requester_external_id: String,
    pub assignee_user_id: Option<String>,
    pub context_json: Value,
}

/// 归一化第三方渠道入站提单（复刻飞书安全红线）：
/// - 团队模式下无明确有效 `assignee_user_id` 时，100% 路由至待认领池（`status = "pool"`），`auto_dispatch_agent = false`；
/// - 附加外部单据关联指针 `plugin_refs` 严格经 `CapsuleContext::normalize_for_v2_write` 校验（≤2 KiB + 脱敏）。
pub fn normalize_channel_intake(
    plugin_slug: &str,
    is_team_mode: bool,
    payload: &ChannelIntakePayload,
) -> Result<NormalizedChannelIntake, String> {
    let ext_id = payload.external_id.trim();
    if ext_id.is_empty() || ext_id.len() > 128 {
        return Err("channel/intake 缺少有效的发送人 external_id".into());
    }
    let clean_title = scan_and_redact_text(payload.title.trim()).redacted;
    if clean_title.trim().is_empty() {
        return Err("channel/intake 提单标题不能为空".into());
    }
    let clean_body = scan_and_redact_text(payload.body.trim()).redacted;

    let mut ctx = CapsuleContext::new_v2();
    if let Some(env) = payload
        .target_env
        .as_deref()
        .and_then(crate::env_guard::normalize_env)
    {
        ctx.environment = Some(env);
    }
    if let Some(mut pr) = payload.external_ref.clone() {
        pr.slug = plugin_slug.to_string();
        ctx.plugin_refs.push(pr);
    }
    ctx.normalize_for_v2_write()?;
    let context_json = serde_json::to_value(&ctx).map_err(|e| e.to_string())?;

    let assignee = payload
        .assignee_user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (routing, capsule_status) = if !is_team_mode {
        ("personal_local".to_string(), "open")
    } else if assignee.is_some() {
        ("assigned".to_string(), "open")
    } else {
        ("pool".to_string(), "pool")
    };

    Ok(NormalizedChannelIntake {
        routing,
        capsule_status,
        auto_dispatch_agent: false,
        clean_title: clean_title.chars().take(160).collect(),
        clean_body,
        requester_external_id: ext_id.to_string(),
        assignee_user_id: if is_team_mode { assignee } else { None },
        context_json,
    })
}

/// 校验第三方渠道卡片动作权限（支持未绑定团队账号的原提单人凭 `external_id` 免绑取消/停止/补充）。
pub fn authorize_channel_card_action(
    action: &str,
    actor_external_id: &str,
    original_requester_external_id: &str,
    actor_is_bound_assignee_or_admin: bool,
) -> Result<(), String> {
    let actor = actor_external_id.trim();
    let orig = original_requester_external_id.trim();
    if actor.is_empty() {
        return Err("缺少操作人 external_id".into());
    }
    match action {
        "cancel" | "stop" | "supplement" => {
            if actor_is_bound_assignee_or_admin || (!orig.is_empty() && actor == orig) {
                Ok(())
            } else {
                Err("仅当前执行人、管理员或原提单人本人可执行取消/停止/补充操作".into())
            }
        }
        "claim" | "approve" | "execute" => {
            if actor_is_bound_assignee_or_admin {
                Ok(())
            } else {
                Err("认领或审批执行必须由已绑定账号的团队成员本人操作".into())
            }
        }
        other => Err(format!("不支持的渠道卡片动作：{other}")),
    }
}

/// 构造发往 `channel/render_card` 或 `channel/update_card` 的已脱敏出站载荷。
pub fn build_sanitized_outbound_card(
    channel_id: &str,
    card_id: Option<&str>,
    status: &str,
    title: &str,
    summary: &str,
    extra_sanitize: impl Fn(&str) -> String,
) -> Value {
    let clean_title = extra_sanitize(&scan_and_redact_text(title).redacted);
    let clean_summary = extra_sanitize(&scan_and_redact_text(summary).redacted);
    json!({
        "channel_id": channel_id,
        "card_id": card_id,
        "status": status,
        "title": clean_title,
        "summary": clean_summary,
    })
}
