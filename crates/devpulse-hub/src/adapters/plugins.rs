//! Hub 团队端 `channel-provider` 标准插件托管（进程外 `stdio` JSON-RPC 2.0 + 授权 HTTP 桥接）。
//!
//! 严格对齐飞书群聊安全基线与胶囊瘦身 v2：
//! 1. 团队群聊未明确指定有效项目成员 `assignee_user_id` 时，**强制入待认领池（`status = 'pool'`、`to_user = NULL`），绝不自动启动任何成员本机 Agent**；
//! 2. 外部单据关联仅以 `CapsulePluginRef` 轻量指针写入 `capsules.context_json`（`version = 2`，`≤ 2 KiB` 且经 `scan_and_redact_text` 脱敏）；
//! 3. 支持未绑定团队账号的原外部提单人凭 `external_id` 免绑取消 / 停止 / 补充本人提单；
//! 4. 出站回传给渠道插件的 `channel/render_card` 与 `channel/update_card` 强制先经 `scan_and_redact_text` 脱敏；
//! 5. Hub SSE 总线仅发 `capsules.updated` 信号，零正文、零标题、零密钥上总线。

use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::{HeaderMap, StatusCode};
use devpulse_core::capsule::{CapsuleContext, CapsulePluginRef};
use devpulse_core::ids::{new_id, now_ms};
use devpulse_core::plugin_pkg::{
    HOST_PLUGIN_API_MAJOR, HOST_PLUGIN_API_VERSION, is_valid_plugin_slug, parse_api_version,
};
use devpulse_core::sanitize::scan_and_redact_text;
use rusqlite::{OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::Mutex;

use crate::{ApiError, ApiResult, Hub, audit, bad, projects::is_project_member};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamChannelIntakeReq {
    pub channel_id: String,
    /// 外部平台发送人唯一 ID（如钉钉 staffId / Slack user_id / GitHub login）
    pub external_id: String,
    #[serde(default)]
    pub sender_name: String,
    pub project_id: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    /// 可选：明确指派的项目成员 `user_id`；为空或非项目成员时强制入 `status='pool'` 待认领池
    #[serde(default)]
    pub assignee_user_id: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub target_env: Option<String>,
    #[serde(default)]
    pub external_ref: Option<CapsulePluginRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TeamChannelCardActionReq {
    pub capsule_id: String,
    /// `"cancel"` | `"stop"` | `"supplement"`
    pub action: String,
    pub actor_external_id: String,
    #[serde(default)]
    pub note: String,
}

fn reporter_tag(plugin_slug: &str, external_id: &str) -> String {
    format!("plugin:{plugin_slug}:{}", external_id.trim())
}

/// 校验 HTTP 渠道插件是否已在团队共享中心注册、处于上架启用态、未触发安全停用、作用域匹配且具备 `channel-provider` 能力。
fn ensure_registered_channel_plugin(
    db: &rusqlite::Connection,
    plugin_slug: &str,
    project_id: Option<&str>,
) -> Result<(), ApiError> {
    if !is_valid_plugin_slug(plugin_slug) {
        return Err(bad("渠道插件 slug 不合法"));
    }
    let mut stmt = db.prepare(
        "SELECT i.project_id, i.status, i.security_flag, v.manifest_json
         FROM store_items i
         JOIN store_versions v ON v.item_id = i.id AND v.version = i.latest_version
         WHERE i.kind = 'plugin' AND i.slug = ?1",
    )?;
    let rows: Vec<(Option<String>, String, bool, String)> = stmt
        .query_map([plugin_slug], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<Result<_, _>>()?;
    if rows.is_empty() {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("渠道插件「{plugin_slug}」尚未在团队共享中心注册或上架"),
        ));
    }

    let scoped: Vec<_> = match project_id {
        Some(pid) => rows
            .into_iter()
            .filter(|(p, _, _, _)| p.is_none() || p.as_deref() == Some(pid))
            .collect(),
        None => rows,
    };
    if scoped.is_empty() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("渠道插件「{plugin_slug}」未授权给目标项目"),
        ));
    }
    if scoped.iter().any(|(_, _, sec, _)| *sec) {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("渠道插件「{plugin_slug}」存在安全风险已被强制停用，拒绝处理渠道请求"),
        ));
    }
    let active: Vec<_> = scoped
        .into_iter()
        .filter(|(_, status, _, _)| status == "listed")
        .collect();
    if active.is_empty() {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("渠道插件「{plugin_slug}」当前已下架或停用"),
        ));
    }
    let has_channel_cap = active.iter().any(|(_, _, _, manifest_json)| {
        serde_json::from_str::<devpulse_core::store_pkg::Manifest>(manifest_json)
            .ok()
            .and_then(|m| m.plugin)
            .is_some_and(|p| p.capabilities.iter().any(|c| c == "channel-provider"))
    });
    if !has_channel_cap {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("插件「{plugin_slug}」未声明 channel-provider 消息渠道能力"),
        ));
    }
    Ok(())
}

/// 将第三方渠道提单写入团队 `capsules`（默认入待认领池 `pool`，绝不自动启动本机 Agent）。
pub fn ingest_team_channel_intake(
    hub: &Hub,
    plugin_slug: &str,
    actor_user_id_hint: Option<&str>,
    req: &TeamChannelIntakeReq,
) -> Result<Value, ApiError> {
    if !is_valid_plugin_slug(plugin_slug) {
        return Err(bad("渠道插件 slug 不合法"));
    }
    let ext_id = req.external_id.trim();
    if ext_id.is_empty() || ext_id.len() > 128 {
        return Err(bad("缺少有效的发送人 external_id"));
    }
    let project_id = req.project_id.trim();
    if project_id.is_empty() {
        return Err(bad("请指定目标项目 project_id"));
    }

    let clean_title: String = scan_and_redact_text(req.title.trim())
        .redacted
        .chars()
        .take(160)
        .collect();
    if clean_title.trim().is_empty() {
        return Err(bad("提单标题不能为空"));
    }
    let clean_body = scan_and_redact_text(req.body.trim()).redacted;
    let clean_sender: String = scan_and_redact_text(req.sender_name.trim())
        .redacted
        .chars()
        .take(64)
        .collect();

    let mut ctx = CapsuleContext::new_v2();
    if let Some(env) = req
        .target_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        ctx.environment = Some(env.chars().take(24).collect());
    }
    if let Some(mut pr) = req.external_ref.clone() {
        pr.slug = plugin_slug.to_string();
        ctx.plugin_refs.push(pr);
    }
    ctx.normalize_for_v2_write().map_err(|e| bad(&e))?;
    let context_json_str = serde_json::to_string(&ctx).map_err(|e| bad(&e.to_string()))?;

    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let security_blocked: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM store_items WHERE kind='plugin' AND slug=?1 AND security_flag=1 AND (project_id IS NULL OR project_id=?2))",
        params![plugin_slug, project_id],
        |r| r.get(0),
    )?;
    if security_blocked {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            format!("渠道插件「{plugin_slug}」存在安全风险已被强制停用，拒绝入站提单"),
        ));
    }
    let proj_active: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM hub_projects WHERE id=?1 AND archived_at IS NULL)",
        [project_id],
        |r| r.get(0),
    )?;
    if !proj_active {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            "目标团队项目不存在或已归档".into(),
        ));
    }

    // 确定胶囊发起账号（优先调用者，否则回退团队 owner/首位管理员作为渠道机器人记账主体）
    let from_user: String = if let Some(uid) = actor_user_id_hint {
        uid.to_string()
    } else {
        tx.query_row(
            "SELECT COALESCE((SELECT owner_user_id FROM team_meta WHERE id=1), (SELECT id FROM users ORDER BY created_at ASC LIMIT 1))",
            [],
            |r| r.get::<_, Option<String>>(0),
        )?
        .ok_or_else(|| bad("团队中心尚未初始化任何成员"))?
    };

    // 核心安全红线：未明确指定且属于该项目有效成员的 assignee 时，一律入待认领池 status='pool'，绝不回落或自动派活
    let valid_assignee: Option<String> = match req
        .assignee_user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(uid) if is_project_member(&tx, uid, project_id)? => Some(uid.to_string()),
        _ => None,
    };
    let status = if valid_assignee.is_some() {
        "open"
    } else {
        "pool"
    };

    let next_no: i64 = tx.query_row("SELECT COALESCE(MAX(no), 0) + 1 FROM capsules", [], |r| {
        r.get(0)
    })?;
    let cap_id = new_id();
    let now = now_ms();
    let rep_open_id = reporter_tag(plugin_slug, ext_id);
    let source_kind = format!("plugin:{plugin_slug}");
    let source_meta = json!({
        "plugin_slug": plugin_slug,
        "channel_id": req.channel_id,
        "external_id": ext_id,
        "sender_name": clean_sender,
    })
    .to_string();
    let category = req
        .category
        .as_deref()
        .filter(|c| matches!(*c, "bug" | "feature" | "question" | "handoff" | "review"))
        .unwrap_or("bug");

    tx.execute(
        "INSERT INTO capsules(
           id, no, from_user, to_user, title, body, project_id, context_json,
           status, source_kind, source_meta_json, reporter_open_id, reporter_name,
           created_at, updated_at, category
         ) VALUES (
           ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
           ?9, ?10, ?11, ?12, ?13,
           ?14, ?14, ?15
         )",
        params![
            cap_id,
            next_no,
            from_user,
            valid_assignee,
            clean_title,
            clean_body,
            project_id,
            context_json_str,
            status,
            source_kind,
            source_meta,
            rep_open_id,
            (!clean_sender.is_empty()).then_some(clean_sender.as_str()),
            now,
            category,
        ],
    )?;
    tx.execute("INSERT OR IGNORE INTO external_entity_links VALUES(?,?,?)",params![source_kind,cap_id,req.channel_id])?;
    tx.commit()?;

    // SSE 仅按项目成员广播轻量信号，绝不把标题/正文放上总线
    hub.stream
        .notify_projects(vec![project_id.to_string()], "capsules.updated", &from_user);

    let card = build_sanitized_card_payload(
        &req.channel_id,
        &cap_id,
        next_no,
        status,
        &clean_title,
        if status == "pool" {
            "已进入项目待认领池（#H-单号），等待研发成员认领"
        } else {
            "已生成定向待接手协作单，等待指派成员接手"
        },
    );

    Ok(json!({
        "ok": true,
        "capsule_id": cap_id,
        "no": next_no,
        "status": status,
        "auto_dispatch_agent": false,
        "card": card,
    }))
}

/// 处理第三方渠道交互卡片动作（支持未绑定团队账号的原提单人凭 `external_id` 免绑取消 / 停止 / 补充）。
pub fn apply_team_channel_card_action(
    hub: &Hub,
    plugin_slug: &str,
    authed_user: Option<&crate::User>,
    req: &TeamChannelCardActionReq,
) -> Result<Value, ApiError> {
    if !is_valid_plugin_slug(plugin_slug) {
        return Err(bad("渠道插件 slug 不合法"));
    }
    let actor_ext = req.actor_external_id.trim();
    if actor_ext.is_empty() && authed_user.is_none() {
        return Err(bad("缺少操作人身份标识"));
    }

    let mut conn = hub.db();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<(i64, String, Option<String>, Option<String>, String, Option<String>, String)> =
        tx.query_row(
            "SELECT no, from_user, to_user, project_id, status, reporter_open_id, title
             FROM capsules WHERE id=?1",
            [req.capsule_id.trim()],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .optional()?;
    let (no, from_user, to_user, project_id, cur_status, reporter_open_id, title) =
        row.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "协作单不存在".into()))?;

    let expected_tag = reporter_tag(plugin_slug, actor_ext);
    let is_original_external_requester = !actor_ext.is_empty()
        && reporter_open_id.as_deref() == Some(expected_tag.as_str());
    let is_bound_authorized = authed_user.is_some_and(|u| {
        u.role == "admin" || u.id == from_user || to_user.as_deref() == Some(u.id.as_str())
    });

    if !is_original_external_requester && !is_bound_authorized {
        return Err(ApiError(
            StatusCode::FORBIDDEN,
            "仅原提单人、当前负责人或管理员可执行该卡片操作".into(),
        ));
    }

    let now = now_ms();
    let clean_note = scan_and_redact_text(req.note.trim()).redacted;
    let next_status = match req.action.as_str() {
        "cancel" | "stop" => {
            if matches!(cur_status.as_str(), "done" | "declined") {
                cur_status.as_str()
            } else {
                tx.execute(
                    "UPDATE capsules SET status='declined', updated_at=?1 WHERE id=?2",
                    params![now, req.capsule_id.trim()],
                )?;
                "declined"
            }
        }
        "supplement" => {
            if clean_note.is_empty() {
                return Err(bad("补充说明不能为空"));
            }
            tx.execute(
                "UPDATE capsules SET body = CASE WHEN body='' THEN ?1 ELSE body || char(10) || char(10) || '[渠道补充] ' || ?1 END, updated_at=?2 WHERE id=?3",
                params![clean_note, now, req.capsule_id.trim()],
            )?;
            cur_status.as_str()
        }
        _ => return Err(bad("不支持的卡片动作（仅支持 cancel / stop / supplement）")),
    };

    if let Some(u) = authed_user {
        let _ = audit::log(
            &tx,
            u,
            "plugin.channel_action",
            ("capsule", req.capsule_id.trim()),
            project_id.as_deref(),
            json!({ "plugin": plugin_slug, "action": req.action }),
        );
    }
    tx.commit()?;

    if let Some(pid) = &project_id {
        hub.stream
            .notify_projects(vec![pid.clone()], "capsules.updated", &from_user);
    }

    let card = build_sanitized_card_payload(
        plugin_slug,
        req.capsule_id.trim(),
        no,
        next_status,
        &title,
        if next_status == "declined" {
            "单据已由提单人或负责人取消/停止"
        } else {
            "已追加补充说明"
        },
    );

    Ok(json!({
        "ok": true,
        "capsule_id": req.capsule_id.trim(),
        "status": next_status,
        "card": card,
    }))
}

/// 构造出站给渠道插件渲染卡片的脱敏载荷（强制 `scan_and_redact_text`）。
pub fn build_sanitized_card_payload(
    channel_id: &str,
    capsule_id: &str,
    no: i64,
    status: &str,
    title: &str,
    summary: &str,
) -> Value {
    json!({
        "channel_id": channel_id,
        "card_id": format!("cap-{capsule_id}"),
        "capsule_id": capsule_id,
        "code": format!("#H-{no}"),
        "status": status,
        "title": scan_and_redact_text(title).redacted,
        "summary": scan_and_redact_text(summary).redacted,
    })
}

/// HTTP 路由：`POST /api/plugins/channels/{slug}/intake`（需有效成员/Bot Bearer 令牌、已上架启用的渠道插件且具备目标项目成员资格）。
pub async fn http_channel_intake(
    State(hub): State<Hub>,
    headers: HeaderMap,
    AxumPath(slug): AxumPath<String>,
    Json(req): Json<TeamChannelIntakeReq>,
) -> ApiResult {
    let user = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        if u.role != "admin" && !is_project_member(&db, &u.id, req.project_id.trim())? {
            return Err(ApiError(
                StatusCode::NOT_FOUND,
                "项目不存在或无权投递".into(),
            ));
        }
        ensure_registered_channel_plugin(&db, &slug, Some(req.project_id.trim()))?;
        u
    };
    let out = ingest_team_channel_intake(&hub, &slug, Some(&user.id), &req)?;
    Ok(Json(out))
}

/// HTTP 路由：`POST /api/plugins/channels/{slug}/card-action`。
pub async fn http_channel_card_action(
    State(hub): State<Hub>,
    headers: HeaderMap,
    AxumPath(slug): AxumPath<String>,
    Json(req): Json<TeamChannelCardActionReq>,
) -> ApiResult {
    let user = {
        let db = hub.db();
        let u = hub.auth_db(&db, &headers)?;
        let cap_project: Option<String> = db
            .query_row(
                "SELECT project_id FROM capsules WHERE id=?1",
                [req.capsule_id.trim()],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        ensure_registered_channel_plugin(&db, &slug, cap_project.as_deref())?;
        u
    };
    let out = apply_team_channel_card_action(&hub, &slug, Some(&user), &req)?;
    Ok(Json(out))
}

/// Hub 托管的进程外 `stdio` JSON-RPC 2.0 `channel-provider` 子进程网桥。
///
/// 子进程经 `env_clear()` 启动，通过 `stdio` 推送 `channel/intake` 与 `channel/card_action` 反向请求，
/// Hub 落库后也可主动调用子进程的 `channel/render_card` 与 `channel/update_card`（自动脱敏）。
pub struct HubChannelPluginBridge {
    pub slug: String,
    hub:Hub,
    stdin: Mutex<ChildStdin>,
    child: Mutex<Child>,
    next_id: AtomicI64,
}

impl HubChannelPluginBridge {
    pub async fn spawn(
        hub: Hub,
        slug: &str,
        program: &Path,
        args: &[String],
        work_dir: &Path,
        env_slots: &[(String, String)],
    ) -> Result<Arc<Self>, String> {
        if !is_valid_plugin_slug(slug) {
            return Err("无效的插件 slug".into());
        }
        std::fs::create_dir_all(work_dir).map_err(|e| e.to_string())?;
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .args(args)
            .current_dir(work_dir)
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into()),
            )
            .env("NO_PROXY", "127.0.0.1,localhost,::1")
            .env("MIAOMO_PLUGIN_SLUG", slug)
            .env("MIAOMO_PLUGIN_API_VERSION", HOST_PLUGIN_API_VERSION)
            .env("DEVPULSE_PLUGIN_SLUG", slug)
            .env("DEVPULSE_PLUGIN_API_VERSION", HOST_PLUGIN_API_VERSION)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for (k, v) in env_slots {
            cmd.env(k, v);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动 Hub 渠道插件 {slug} 失败：{e}"))?;
        let mut stdin = child.stdin.take().ok_or("无法打开 stdin")?;
        let stdout = child.stdout.take().ok_or("无法打开 stdout")?;
        let mut reader = BufReader::new(stdout).lines();

        // 1. 首条固定 miaomo/initialize 握手
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "miaomo/initialize",
            "params": {
                "api_version": HOST_PLUGIN_API_VERSION,
                "host": "miaomo-hub",
                "plugin_slug": slug,
            }
        });
        let mut init_bytes = serde_json::to_vec(&init_req).map_err(|e| e.to_string())?;
        init_bytes.push(b'\n');
        stdin
            .write_all(&init_bytes)
            .await
            .map_err(|e| format!("发送握手失败：{e}"))?;
        stdin.flush().await.map_err(|e| e.to_string())?;

        let first_line = tokio::time::timeout(Duration::from_secs(10), reader.next_line())
            .await
            .map_err(|_| "Hub 渠道插件握手超时".to_string())?
            .map_err(|e| e.to_string())?
            .ok_or("Hub 渠道插件在握手前退出")?;
        let init_resp: Value =
            serde_json::from_str(first_line.trim()).map_err(|e| format!("握手 JSON 无效：{e}"))?;
        if let Some(ver) = init_resp
            .pointer("/result/api_version")
            .and_then(Value::as_str)
        {
            match parse_api_version(ver) {
                Some((maj, _)) if maj == HOST_PLUGIN_API_MAJOR => {}
                _ => return Err(format!("渠道插件协议主版本不兼容：{ver}")),
            }
        }

        let bridge = Arc::new(Self {
            slug: slug.to_string(),
            hub:hub.clone(),
            stdin: Mutex::new(stdin),
            child: Mutex::new(child),
            next_id: AtomicI64::new(2),
        });

        let weak=Arc::downgrade(&bridge);
        tokio::spawn(async move{
            while let Some(adapter)=weak.upgrade(){
                crate::adapters::ChannelAdapter::drain(adapter.as_ref(),&adapter.hub).await;
                drop(adapter);
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
        let bridge_c = bridge.clone();
        let slug_c = slug.to_string();
        tokio::spawn(async move {
            while let Ok(Some(line)) = reader.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let Some(method) = msg.get("method").and_then(Value::as_str) else {
                    continue;
                };
                let rpc_id = msg.get("id").cloned();
                let params = msg.get("params").cloned().unwrap_or(Value::Null);

                let res: Result<Value, String> = match method {
                    "channel/intake" => serde_json::from_value::<TeamChannelIntakeReq>(params)
                        .map_err(|e| e.to_string())
                        .and_then(|r| {
                            ingest_team_channel_intake(&hub, &slug_c, None, &r)
                                .map_err(|e| e.1)
                        }),
                    "channel/card_action" => {
                        serde_json::from_value::<TeamChannelCardActionReq>(params)
                            .map_err(|e| e.to_string())
                            .and_then(|r| {
                                apply_team_channel_card_action(&hub, &slug_c, None, &r)
                                    .map_err(|e| e.1)
                            })
                    }
                    _ => Err(format!("不支持的方法：{method}")),
                };

                if let Some(id_val) = rpc_id {
                    let reply = match res {
                        Ok(val) => json!({ "jsonrpc": "2.0", "id": id_val, "result": val }),
                        Err(err) => json!({
                            "jsonrpc": "2.0",
                            "id": id_val,
                            "error": { "code": -32602, "message": scan_and_redact_text(&err).redacted }
                        }),
                    };
                    let _ = bridge_c.send_raw(&reply).await;
                }
            }
        });

        Ok(bridge)
    }

    async fn send_raw(&self, frame: &Value) -> Result<(), String> {
        let mut bytes = serde_json::to_vec(frame).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        let mut stdin = self.stdin.lock().await;
        stdin.write_all(&bytes).await.map_err(|e| e.to_string())?;
        stdin.flush().await.map_err(|e| e.to_string())
    }

    /// 向渠道插件下发已脱敏的 `channel/render_card` 或 `channel/update_card` 通知。
    pub async fn push_sanitized_card(
        &self,
        is_update: bool,
        channel_id: &str,
        capsule_id: &str,
        no: i64,
        status: &str,
        title: &str,
        summary: &str,
    ) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let card =
            build_sanitized_card_payload(channel_id, capsule_id, no, status, title, summary);
        let method = if is_update {
            "channel/update_card"
        } else {
            "channel/render_card"
        };
        let message=json!({"jsonrpc":"2.0","id":id,"method":method,"params":card});
        let pending=new_id();
        let now=now_ms();
        self.hub.db().execute("INSERT INTO adapter_outbox(id,capsule_id,source_ref,app_token,table_id,record_id,stage,payload_json,next_retry_at,created_at,updated_at,adapter,lease_until)
        VALUES(?1,?2,?3,'','','',?4,?5,?6,?6,?6,?7,?6+60000)",params![pending,capsule_id,channel_id,method,message.to_string(),now,format!("plugin:{}",self.slug)]).map_err(|e|e.to_string())?;
        self.deliver(&pending,&message).await
    }
    async fn deliver(&self,oid:&str,message:&Value)->Result<(),String>{
        let result=self.send_raw(message).await;
        let db=self.hub.db();
        if result.is_ok(){
            db.execute("DELETE FROM adapter_outbox WHERE id=?",[oid])
        }else{
            db.execute("UPDATE adapter_outbox SET attempts=attempts+1,lease_until=0,next_retry_at=?1+30000,blocked_at=CASE WHEN attempts>=7 THEN ?1 END WHERE id=?2",params![now_ms(),oid])
        }.map_err(|e|e.to_string())?;
        result
    }

    pub async fn shutdown(&self) {
        let mut child = self.child.lock().await;
        let _ = child.kill().await;
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::owner;
    use std::os::unix::fs::PermissionsExt;

    #[tokio::test]
    async fn stdio_channel_plugin_creates_pool_capsule_supports_unbound_cancel_and_sanitizes_cards() {
        let tmp = tempfile::tempdir().unwrap();
        let hub = Hub::open(Path::new(":memory:")).unwrap();
        {
            let db = hub.db();
            db.execute(
                "INSERT INTO users VALUES ('u_admin','admin','管理员','x','admin',0,NULL)",
                [],
            )
            .unwrap();
            owner::set_owner(&db, "u_admin").unwrap();
            db.execute_batch(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES ('p_order','order','订单中心','team','u_admin',1,1);
                 INSERT INTO hub_project_members VALUES ('p_order','u_admin','maintainer',1);",
            )
            .unwrap();
        }

        // 编写一个钉钉/Webhook 极简 stdio 渠道插件样板：
        // 1. 响应 miaomo/initialize；
        // 2. 主动发起无指派群提单 channel/intake（夹带明文 sk-proj-... 测试脱敏）；
        // 3. 接收 Hub 回推的脱敏卡片并落盘到 card_out.json 供断言；
        // 4. 校验陌生人取消失败、原外部提单人 staff_ding_01 免绑取消成功。
        let out_file = tmp.path().join("card_out.jsonl");
        let plugin_sh = tmp.path().join("dingtalk_sample.sh");
        let script = format!(
            r#"#!/bin/sh
OUT="{}"
IFS= read -r init_line
init_id=$(printf '%s' "$init_line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
printf '{{"jsonrpc":"2.0","id":%s,"result":{{"api_version":"1.0","capabilities":["channel"]}}}}\n' "$init_id"

# 1. 入站提单（未传 assignee_user_id，须入待认领池 pool）
printf '{{"jsonrpc":"2.0","id":101,"method":"channel/intake","params":{{"channel_id":"dingtalk-grp","external_id":"staff_ding_01","sender_name":"产品小王","project_id":"p_order","title":"退款回调 500 api_key=sk-proj-1234567890abcdefghijklmnop","body":"请排查测试环境","target_env":"test","external_ref":{{"slug":"dingtalk-sample","ref_id":"DT-1001","title":"钉钉群消息","url":"https://applink.dingtalk.com/msg/1001"}}}}}}\n'
IFS= read -r intake_resp
printf '%s\n' "$intake_resp" >> "$OUT"
cap_id=$(printf '%s' "$intake_resp" | sed -n 's/.*"capsule_id":"\([^"]*\)".*/\1/p')

# 2. 陌生人企图取消 -> 必须失败
printf '{{"jsonrpc":"2.0","id":102,"method":"channel/card_action","params":{{"capsule_id":"%s","action":"cancel","actor_external_id":"stranger_99"}}}}\n' "$cap_id"
IFS= read -r stranger_resp
printf '%s\n' "$stranger_resp" >> "$OUT"

# 3. 原外部提单人免绑取消 -> 必须成功
printf '{{"jsonrpc":"2.0","id":103,"method":"channel/card_action","params":{{"capsule_id":"%s","action":"cancel","actor_external_id":"staff_ding_01"}}}}\n' "$cap_id"
IFS= read -r cancel_resp
printf '%s\n' "$cancel_resp" >> "$OUT"

# 4. 等待一条宿主下发的脱敏卡片通知
IFS= read -r render_line
printf '%s\n' "$render_line" >> "$OUT"
"#,
            out_file.display()
        );
        std::fs::write(&plugin_sh, script).unwrap();
        std::fs::set_permissions(&plugin_sh, std::fs::Permissions::from_mode(0o755)).unwrap();

        let bridge = HubChannelPluginBridge::spawn(
            hub.clone(),
            "dingtalk-sample",
            Path::new("/bin/sh"),
            &[plugin_sh.to_string_lossy().into_owned()],
            tmp.path(),
            &[],
        )
        .await
        .unwrap();

        // 等待脚本完成前 3 步交互
        for _ in 0..40 {
            if out_file.is_file()
                && std::fs::read_to_string(&out_file)
                    .unwrap_or_default()
                    .lines()
                    .count()
                    >= 3
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        // Hub 主动回推一张夹带敏感 DSN 的状态更新卡，验证发给插件前已被强制脱敏
        bridge
            .push_sanitized_card(
                true,
                "dingtalk-grp",
                "cap-demo",
                1,
                "done",
                "排查结论",
                "原因见 postgres://root:supersecret@10.0.0.9:5432/orders 已修复",
            )
            .await
            .unwrap();

        for _ in 0..40 {
            if std::fs::read_to_string(&out_file)
                .unwrap_or_default()
                .lines()
                .count()
                >= 4
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let log = std::fs::read_to_string(&out_file).unwrap();
        let lines: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);

        // 断言 1：群提单默认入待认领池 pool，绝不自动启动本机 Agent，且标题中密钥已脱敏
        assert_eq!(lines[0]["result"]["status"], json!("pool"));
        assert_eq!(lines[0]["result"]["auto_dispatch_agent"], json!(false));
        assert!(!lines[0].to_string().contains("sk-proj-"));

        // 断言 2：陌生外部用户取消被拒绝（返回 error）
        assert!(lines[1].get("error").is_some());

        // 断言 3：未绑定团队账号的原外部提单人本人取消成功（状态置为 declined）
        assert_eq!(lines[2]["result"]["status"], json!("declined"));

        // 断言 4：出站回卡中的数据库密码被强制脱敏
        assert_eq!(lines[3]["method"], json!("channel/update_card"));
        assert!(!lines[3].to_string().contains("supersecret"));
        assert!(lines[3]["params"]["summary"].as_str().unwrap().contains("[REDACTED]"));

        // 数据库内核验胶囊 context_json 包含 plugin_refs 轻量指针
        let ctx_raw: String = hub
            .db()
            .query_row("SELECT context_json FROM capsules WHERE no=1", [], |r| r.get(0))
            .unwrap();
        let ctx_val: Value = serde_json::from_str(&ctx_raw).unwrap();
        assert_eq!(ctx_val["plugin_refs"][0]["ref_id"], json!("DT-1001"));

        bridge.shutdown().await;
    }

    #[tokio::test]
    async fn http_channel_intake_requires_listed_active_channel_plugin() {
        let hub = Hub::open(Path::new(":memory:")).unwrap();
        let token = {
            let db = hub.db();
            db.execute(
                "INSERT INTO users VALUES ('u_admin','admin','管理员','x','admin',0,NULL)",
                [],
            )
            .unwrap();
            owner::set_owner(&db, "u_admin").unwrap();
            db.execute_batch(
                "INSERT INTO hub_projects(id,slug,name,visibility,created_by,created_at,updated_at)
                 VALUES ('p_order','order','订单中心','team','u_admin',1,1),
                        ('p_other','other','其他项目','team','u_admin',1,1);
                 INSERT INTO hub_project_members VALUES ('p_order','u_admin','maintainer',1);
                 INSERT INTO hub_project_members VALUES ('p_other','u_admin','maintainer',1);",
            )
            .unwrap();
            hub.issue_token(&db, "u_admin", None).unwrap()
        };
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        let mk_req = |project_id: &str| TeamChannelIntakeReq {
            channel_id: "grp-1".into(),
            external_id: "ext-user-1".into(),
            sender_name: "测试同学".into(),
            project_id: project_id.into(),
            title: "渠道提单校验测试".into(),
            body: "正文".into(),
            assignee_user_id: None,
            category: None,
            target_env: None,
            external_ref: None,
        };

        // 1. 未注册插件必须返回 404，绝不创建胶囊
        let err = http_channel_intake(
            State(hub.clone()),
            headers.clone(),
            AxumPath("unregistered".into()),
            Json(mk_req("p_order")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::NOT_FOUND);

        // 辅助插入不同状态的插件条目
        let insert_plugin = |id: &str, slug: &str, scope: &str, pid: Option<&str>, status: &str, sec: i64, caps: &[&str]| {
            let manifest = json!({
                "agents": [],
                "files": [],
                "format": 1,
                "kind": "plugin",
                "plugin": {
                    "api_version": "1.0",
                    "author": "QA",
                    "author_pubkey": "pk",
                    "capabilities": caps,
                    "has_process": false,
                    "jcs_digest": "d",
                    "permissions": { "fs": [], "net": [], "secrets": [] },
                    "plugin_version": "0.1.0",
                    "slug": slug
                }
            })
            .to_string();
            let db = hub.db();
            db.execute(
                "INSERT INTO store_items(id,kind,scope,project_id,slug,name,summary,author_id,author_name,latest_version,status,security_flag,created_at,updated_at)
                 VALUES (?1,'plugin',?2,?3,?4,?4,'','u_admin','管理员',1,?5,?6,1,1)",
                params![id, scope, pid, slug, status, sec],
            )
            .unwrap();
            db.execute(
                "INSERT INTO store_versions(item_id,version,manifest_json,digest,changelog,published_by,published_at)
                 VALUES (?1,1,?2,'dig','','u_admin',1)",
                params![id, manifest],
            )
            .unwrap();
        };

        // 2. 非渠道插件（仅 kb-source）返回 403
        insert_plugin("it-kb", "kb-only", "general", None, "listed", 0, &["kb-source"]);
        let err = http_channel_intake(
            State(hub.clone()),
            headers.clone(),
            AxumPath("kb-only".into()),
            Json(mk_req("p_order")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);

        // 3. 项目专属渠道插件跨项目调用返回 403
        insert_plugin("it-scoped", "proj-chan", "project", Some("p_other"), "listed", 0, &["channel-provider"]);
        let err = http_channel_intake(
            State(hub.clone()),
            headers.clone(),
            AxumPath("proj-chan".into()),
            Json(mk_req("p_order")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);

        // 4. 下架或标记安全风险的渠道插件返回 403
        insert_plugin("it-off", "off-chan", "general", None, "withdrawn", 0, &["channel-provider"]);
        let err = http_channel_intake(
            State(hub.clone()),
            headers.clone(),
            AxumPath("off-chan".into()),
            Json(mk_req("p_order")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);

        insert_plugin("it-sec", "sec-chan", "general", None, "listed", 1, &["channel-provider"]);
        let err = http_channel_intake(
            State(hub.clone()),
            headers.clone(),
            AxumPath("sec-chan".into()),
            Json(mk_req("p_order")),
        )
        .await
        .unwrap_err();
        assert_eq!(err.0, StatusCode::FORBIDDEN);

        // 5. 已上架且启用的 channel-provider 插件允许入站提单
        insert_plugin("it-ok", "dingtalk-ok", "general", None, "listed", 0, &["channel-provider"]);
        let ok = http_channel_intake(
            State(hub.clone()),
            headers.clone(),
            AxumPath("dingtalk-ok".into()),
            Json(mk_req("p_order")),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(ok["ok"], json!(true));
        assert_eq!(ok["status"], json!("pool"));
    }
}

impl crate::adapters::ChannelAdapter for HubChannelPluginBridge {
    async fn drain(&self,hub:&Hub)->usize{
        let name=format!("plugin:{}",self.slug);
        let item={
            let db=hub.db();
            if crate::ensure_open(&db).is_err()||crate::migration::is_write_frozen(&db){return 0;}
            db.query_row("UPDATE adapter_outbox SET lease_until=?1+60000 WHERE id=(SELECT id FROM adapter_outbox WHERE adapter=?2 AND blocked_at IS NULL AND lease_until<=?1 AND next_retry_at<=?1 ORDER BY created_at LIMIT 1) RETURNING id,payload_json",params![now_ms(),name],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))
        };
        if let Ok((id,raw))=item && let Ok(frame)=serde_json::from_str(&raw){
            let _=self.deliver(&id,&frame).await;
            return 1;
        }
        0
    }
}
