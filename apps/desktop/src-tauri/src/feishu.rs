//! 桌面端飞书文档绑定命令层与后台本地轮询任务。

use std::sync::Arc;
use std::time::Duration;

use devpulse_core::feishu::*;
use devpulse_feishu::api::{FeishuDiagnosticsReport, FeishuDocProbe, FeishuVerifyPingView};
use devpulse_feishu::register::RegistrationView;
use devpulse_feishu::{BotStatusSnapshot, Brand};
use devpulse_runner::feishu::bot::{
    FeishuBotConfigView, FeishuBotService, PairingCodeView, PingKind, QrPollResponse, SaveFeishuBotConfig,
};
use devpulse_runner::feishu::single_app::{AppLinkView, MergeDocCheck};
use devpulse_runner::feishu::{
    FeishuOAuthStart, FeishuService, FeishuSyncReport, FeishuTaskDraft, FeishuTestResult, SaveFeishuConfig,
};
use serde_json::json;
use tauri::{Emitter, State};

pub type Handle = Arc<FeishuService>;
pub type BotHandle = Arc<FeishuBotService>;
type CmdResult<T> = Result<T, String>;

/// 后台本地轮询：按用户配置的间隔定期感知绑定文档的评论、`@提及` 与条目变更，并同步知识库。
pub fn spawn_poll_loop(app: tauri::AppHandle, svc: Handle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(12)).await;
        loop {
            let interval = svc
                .config_view()
                .map(|c| c.poll_interval_secs.clamp(60, 3600))
                .unwrap_or(300);

            if let Ok(reports) = svc.poll_all_enabled().await
                && !reports.is_empty()
            {
                let mut total_new = 0usize;
                let mut total_changed = 0usize;
                let mut mentions: Vec<FeishuItem> = Vec::new();
                for r in &reports {
                    total_new += r.new_items;
                    total_changed += r.changed_items + r.closed_items;
                    mentions.extend(r.new_mentions.iter().cloned());
                }
                if total_new > 0 || total_changed > 0 || reports.iter().any(|r| r.kb_synced) {
                    let _ = app.emit("dp-feishu-updated", json!({
                        "new_items": total_new,
                        "changed_items": total_changed,
                        "mentions": mentions.len(),
                    }));
                }
                if let Some(first) = mentions.first() {
                    let title = if mentions.len() == 1 {
                        "飞书文档有新的 @提及 / 指派".to_string()
                    } else {
                        format!("飞书文档有 {} 条新的 @提及 / 指派", mentions.len())
                    };
                    let _ = app.emit("dp-feishu-notify", json!({
                        "title": title,
                        "body": first.title,
                        "project_id": first.project_id,
                    }));
                    crate::notify::send_system_notification(&app, &title, &first.title, None);
                }
            }

            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    });
}

#[tauri::command]
pub fn feishu_config(svc: State<'_, Handle>) -> CmdResult<FeishuConfigView> {
    svc.config_view()
}

#[tauri::command]
pub fn feishu_save_config(app: tauri::AppHandle, svc: State<'_, Handle>, req: SaveFeishuConfig) -> CmdResult<FeishuConfigView> {
    let cfg = svc.save_config(req)?;
    let _ = app.emit("dp-feishu-updated", json!({"config": true}));
    Ok(cfg)
}

#[tauri::command]
pub async fn feishu_test_connection(svc: State<'_, Handle>) -> CmdResult<FeishuTestResult> {
    svc.test_connection().await
}

#[tauri::command]
pub async fn feishu_oauth_start(app: tauri::AppHandle, svc: State<'_, Handle>) -> CmdResult<FeishuOAuthStart> {
    let handle = app.clone();
    let cb = Arc::new(move |res: Result<FeishuIdentity, String>| match res {
        Ok(id) => {
            let _ = handle.emit("dp-feishu-oauth", json!({"ok": true, "identity": id}));
            let _ = handle.emit("dp-feishu-updated", json!({"oauth": true}));
        }
        Err(e) => {
            let _ = handle.emit("dp-feishu-oauth", json!({"ok": false, "error": e}));
        }
    });
    svc.inner().start_oauth(Some(cb)).await
}

#[tauri::command]
pub async fn feishu_oauth_complete(app: tauri::AppHandle, svc: State<'_, Handle>, input: String) -> CmdResult<FeishuIdentity> {
    let id = svc.complete_oauth_code(&input, None).await?;
    let _ = app.emit("dp-feishu-oauth", json!({"ok": true, "identity": &id}));
    let _ = app.emit("dp-feishu-updated", json!({"oauth": true}));
    Ok(id)
}

#[tauri::command]
pub fn feishu_oauth_unbind(app: tauri::AppHandle, svc: State<'_, Handle>) -> CmdResult<()> {
    svc.unbind_oauth()?;
    let _ = app.emit("dp-feishu-updated", json!({"oauth": false}));
    Ok(())
}

#[tauri::command]
pub fn feishu_list_bindings(svc: State<'_, Handle>, project_id: Option<String>) -> CmdResult<Vec<FeishuBinding>> {
    svc.list_bindings(project_id.as_deref())
}

#[tauri::command]
pub fn feishu_add_binding(app: tauri::AppHandle, svc: State<'_, Handle>, input: NewFeishuBinding) -> CmdResult<FeishuBinding> {
    let b = svc.add_binding(input)?;
    let _ = app.emit("dp-feishu-updated", json!({"binding": b.id}));
    Ok(b)
}

#[tauri::command]
pub fn feishu_update_binding(
    app: tauri::AppHandle,
    svc: State<'_, Handle>,
    id: String,
    title: Option<String>,
    kind: Option<FeishuDocKind>,
    sync_to_kb: Option<bool>,
    poll_enabled: Option<bool>,
) -> CmdResult<FeishuBinding> {
    let b = svc.update_binding(&id, title.as_deref(), kind, sync_to_kb, poll_enabled)?;
    let _ = app.emit("dp-feishu-updated", json!({"binding": b.id}));
    Ok(b)
}

#[tauri::command]
pub fn feishu_remove_binding(app: tauri::AppHandle, svc: State<'_, Handle>, id: String) -> CmdResult<()> {
    svc.remove_binding(&id)?;
    let _ = app.emit("dp-feishu-updated", json!({"removed": id}));
    Ok(())
}

#[tauri::command]
pub fn feishu_list_items(
    svc: State<'_, Handle>,
    project_id: Option<String>,
    binding_id: Option<String>,
) -> CmdResult<Vec<FeishuItem>> {
    svc.list_items(project_id.as_deref(), binding_id.as_deref())
}

#[tauri::command]
pub async fn feishu_sync_binding(app: tauri::AppHandle, svc: State<'_, Handle>, id: String) -> CmdResult<FeishuSyncReport> {
    let r = svc.sync_binding(&id).await?;
    let _ = app.emit("dp-feishu-updated", json!({"synced": id}));
    Ok(r)
}

#[tauri::command]
pub fn feishu_prepare_task_draft(svc: State<'_, Handle>, item_id: String) -> CmdResult<FeishuTaskDraft> {
    svc.prepare_task_draft(&item_id)
}

#[tauri::command]
pub fn feishu_set_item_status(
    app: tauri::AppHandle,
    svc: State<'_, Handle>,
    id: String,
    status: FeishuItemStatus,
    linked_task_id: Option<String>,
) -> CmdResult<FeishuItem> {
    let item = svc.set_item_status(&id, status, linked_task_id.as_deref())?;
    let _ = app.emit("dp-feishu-updated", json!({"item": item.id}));
    Ok(item)
}

#[tauri::command]
pub fn feishu_mention_sources(svc: State<'_, Handle>) -> CmdResult<Vec<FeishuMentionSource>> {
    svc.mention_sources()
}

// ---------------------------------------------------------------- 个人版飞书机器人本地长连接派活

#[tauri::command]
pub fn feishu_bot_config(bot: State<'_, BotHandle>) -> CmdResult<FeishuBotConfigView> {
    bot.config_view()
}

#[tauri::command]
pub async fn feishu_bot_save_config(
    app: tauri::AppHandle,
    bot: State<'_, BotHandle>,
    req: SaveFeishuBotConfig,
) -> CmdResult<FeishuBotConfigView> {
    let cfg = bot.inner().save_config(req)?;
    let _ = app.emit("dp-feishu-bot-status", &cfg.status);
    Ok(cfg)
}

#[tauri::command]
pub async fn feishu_bot_qr_begin(
    bot: State<'_, BotHandle>,
    brand: Option<Brand>,
    name: Option<String>,
    desc: Option<String>,
) -> CmdResult<RegistrationView> {
    bot.begin_qr_register(brand, name, desc).await
}

#[tauri::command]
pub async fn feishu_bot_qr_poll(
    app: tauri::AppHandle,
    bot: State<'_, BotHandle>,
    session_id: String,
) -> CmdResult<QrPollResponse> {
    let res = bot.inner().poll_qr_register(&session_id).await?;
    if let Some(ref cfg) = res.config {
        let _ = app.emit("dp-feishu-bot-status", &cfg.status);
    }
    Ok(res)
}

#[tauri::command]
pub fn feishu_bot_qr_cancel(bot: State<'_, BotHandle>) -> CmdResult<()> {
    bot.cancel_qr_register();
    Ok(())
}

#[tauri::command]
pub fn feishu_bot_pairing_code(bot: State<'_, BotHandle>) -> CmdResult<PairingCodeView> {
    bot.generate_pairing_code()
}

#[tauri::command]
pub fn feishu_bot_unbind_owner(bot: State<'_, BotHandle>) -> CmdResult<FeishuBotConfigView> {
    bot.unbind_owner()
}

#[tauri::command]
pub async fn feishu_bot_reconnect(bot: State<'_, BotHandle>) -> CmdResult<BotStatusSnapshot> {
    bot.inner().sync_connection();
    Ok(bot.status())
}

#[tauri::command]
pub async fn feishu_bot_diagnostics(bot: State<'_, BotHandle>) -> CmdResult<FeishuDiagnosticsReport> {
    bot.inner().run_diagnostics().await
}

#[tauri::command]
pub async fn feishu_bot_verify_send(bot: State<'_, BotHandle>, demo: Option<bool>) -> CmdResult<FeishuVerifyPingView> {
    let kind = if demo.unwrap_or(false) { PingKind::Demo } else { PingKind::Verify };
    bot.inner().send_verify_ping(kind).await
}

// ---------------------------------------------------------------- 聊天与文档共用一个应用

#[tauri::command]
pub async fn feishu_probe_doc_url(
    svc: State<'_, Handle>,
    bot: State<'_, BotHandle>,
    url: String,
) -> CmdResult<FeishuDocProbe> {
    let name = bot.status().bot_name.unwrap_or_default();
    svc.probe_doc_url(&url, &name).await
}

#[tauri::command]
pub fn feishu_app_link(svc: State<'_, Handle>) -> CmdResult<AppLinkView> {
    svc.app_link()
}

#[tauri::command]
pub fn feishu_dismiss_reuse(svc: State<'_, Handle>) -> CmdResult<AppLinkView> {
    svc.dismiss_reuse()
}

#[tauri::command]
pub async fn feishu_merge_preview(svc: State<'_, Handle>) -> CmdResult<Vec<MergeDocCheck>> {
    svc.merge_preview().await
}

#[tauri::command]
pub async fn feishu_merge_apply(app: tauri::AppHandle, svc: State<'_, Handle>) -> CmdResult<AppLinkView> {
    let view = svc.merge_apply().await?;
    let _ = app.emit("dp-feishu-updated", json!({"config": true}));
    Ok(view)
}

#[tauri::command]
pub async fn feishu_merge_rollback(app: tauri::AppHandle, svc: State<'_, Handle>) -> CmdResult<AppLinkView> {
    let view = svc.merge_rollback().await?;
    let _ = app.emit("dp-feishu-updated", json!({"config": true}));
    Ok(view)
}

#[tauri::command]
pub fn feishu_bot_verify_status(
    bot: State<'_, BotHandle>,
    ping_id: Option<String>,
) -> CmdResult<FeishuVerifyPingView> {
    Ok(bot.inner().verify_ping_status(ping_id.as_deref()))
}
