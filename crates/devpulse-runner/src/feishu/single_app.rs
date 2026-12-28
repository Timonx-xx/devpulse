//! 个人版「一个飞书应用同时管聊天与文档」：两个历史凭据槽位的归一、兼容与迁移。
//!
//! 本机一直有两个槽位：聊天机器人（`feishu_bot_app_id`）与文档应用（`feishu_app_id`）。按二者关系分五种状态：
//! - S0 都为空：新扫码只写机器人槽位，文档直接共用；
//! - S1 同一应用：缺哪侧密钥补哪侧，地区设置对齐；
//! - S2 只有机器人：文档自动共用机器人，不写文档槽位；
//! - S3 只有文档应用：文档照常工作，由用户决定是否复用它收消息；
//! - S4 两个不同应用：各走各的，绝不自动合并；用户主动合并时逐篇核验通过才切换，并可回退。
//!
//! 约束：飞书的 `open_id` 与用户授权令牌都只在签发它的应用内有效，换应用时必须一起换。

use std::sync::Mutex;

use devpulse_core::Store;
use devpulse_core::feishu::{FeishuIdentity, parse_feishu_url};
use devpulse_core::ids::now_ms;
use devpulse_feishu::Brand;
use devpulse_feishu::api::{FeishuBotApi, FeishuDocProbe, FeishuDocTarget};
use serde::{Deserialize, Serialize};

use super::bot::{META_BOT_APP_ID, META_BOT_BRAND, META_BOT_OWNER_NAME, META_BOT_OWNER_OPEN_ID};
use super::secrets::{FeishuSecrets, SecretVault};
use super::{DEFAULT_API_BASE, FeishuService, META_API_BASE, META_APP_ID, META_IDENTITY};

/// 合并前的文档应用（App ID），存在即可回退。
const META_LEGACY_APP_ID: &str = "feishu_legacy_doc_app_id";
/// 合并前文档应用的接口地址与身份（JSON）。
const META_LEGACY_STATE: &str = "feishu_legacy_doc_state";
/// 用户已对哪个文档应用选择「暂不开启消息派活」。
const META_REUSE_DISMISSED: &str = "feishu_reuse_dismissed_app_id";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppLinkState {
    /// S0
    None,
    /// S1
    Single,
    /// S2
    BotOnly,
    /// S3
    DocOnly,
    /// S4
    Split,
}

/// 面向界面的应用关系（只含 App ID 尾号，不含密钥）。
#[derive(Debug, Clone, Serialize)]
pub struct AppLinkView {
    pub state: AppLinkState,
    pub doc_app_tail: Option<String>,
    pub can_rollback: bool,
    pub reuse_dismissed: bool,
}

/// 合并前对单篇已关联文档的核验结果。
#[derive(Debug, Clone, Serialize)]
pub struct MergeDocCheck {
    pub binding_id: String,
    pub title: String,
    pub url: String,
    pub probe: FeishuDocProbe,
}

#[derive(Default, Serialize, Deserialize)]
struct LegacyDocState {
    api_base: Option<String>,
    identity: Option<String>,
}

#[derive(Default, PartialEq)]
struct Slots {
    bot: String,
    doc: String,
    brand: Option<String>,
    api_base: Option<String>,
    owner_open_id: Option<String>,
    owner_name: Option<String>,
}

impl Slots {
    fn read(s: &Store) -> Result<Self, String> {
        let get = |k: &str| {
            s.meta_get(k)
                .map(|v| v.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))
                .map_err(|e| e.to_string())
        };
        Ok(Self {
            bot: get(META_BOT_APP_ID)?.unwrap_or_default(),
            doc: get(META_APP_ID)?.unwrap_or_default(),
            brand: get(META_BOT_BRAND)?,
            api_base: get(META_API_BASE)?,
            owner_open_id: get(META_BOT_OWNER_OPEN_ID)?,
            owner_name: get(META_BOT_OWNER_NAME)?,
        })
    }

    fn state(&self) -> AppLinkState {
        match (self.bot.is_empty(), self.doc.is_empty()) {
            (true, true) => AppLinkState::None,
            (false, true) => AppLinkState::BotOnly,
            (true, false) => AppLinkState::DocOnly,
            _ if self.bot == self.doc => AppLinkState::Single,
            _ => AppLinkState::Split,
        }
    }

    /// 文档是否与机器人共用一个应用。
    fn shared(&self) -> bool {
        matches!(self.state(), AppLinkState::Single | AppLinkState::BotOnly)
    }

    /// 机器人所在地区的接口地址；自定义地址（非官方域名）保持不变。
    fn bot_api_base(&self) -> String {
        match self.api_base.as_deref() {
            Some(b) if !is_official_base(b) => b.to_string(),
            _ => Brand::parse(self.brand.as_deref().unwrap_or_default()).bases().0.to_string(),
        }
    }
}

fn is_official_base(base: &str) -> bool {
    [Brand::Feishu, Brand::Lark].iter().any(|b| b.bases().0 == base.trim_end_matches('/'))
}

pub(super) fn brand_of_base(base: &str) -> Brand {
    if base.trim_end_matches('/') == Brand::Lark.bases().0 { Brand::Lark } else { Brand::Feishu }
}

fn filled(v: &Option<String>) -> bool {
    v.as_deref().is_some_and(|v| !v.trim().is_empty())
}

fn tail(id: &str) -> Option<String> {
    let chars: Vec<char> = id.chars().collect();
    (!chars.is_empty()).then(|| chars[chars.len().saturating_sub(4)..].iter().collect())
}

/// 读取文档实际使用的应用凭据。
pub(super) struct DocCredentials {
    pub app_id: String,
    pub app_secret: Option<String>,
    pub api_base: String,
    /// 与聊天机器人是同一个应用。
    pub shared: bool,
    /// 共用时可用的主人身份（扫码或口令绑定得到）。
    owner: Option<(String, String)>,
}

impl DocCredentials {
    pub fn resolve(s: &Store, sec: &FeishuSecrets) -> Result<Self, String> {
        let slots = Slots::read(s)?;
        let shared = slots.shared();
        let app_secret = match slots.state() {
            AppLinkState::BotOnly => sec.bot_app_secret.clone(),
            AppLinkState::Single => sec.app_secret.clone().filter(|v| !v.is_empty()).or_else(|| sec.bot_app_secret.clone()),
            _ => sec.app_secret.clone(),
        }
        .filter(|v| !v.trim().is_empty());
        let api_base = if slots.state() == AppLinkState::BotOnly {
            slots.bot_api_base()
        } else {
            slots.api_base.clone().unwrap_or_else(|| {
                if shared { slots.bot_api_base() } else { DEFAULT_API_BASE.to_string() }
            })
        };
        let owner = slots
            .owner_open_id
            .clone()
            .filter(|_| shared)
            .map(|id| (id, slots.owner_name.clone().unwrap_or_default()));
        Ok(Self {
            app_id: if slots.doc.is_empty() { slots.bot } else { slots.doc },
            app_secret,
            api_base,
            shared,
            owner,
        })
    }

    pub fn owner_identity(&self) -> Option<FeishuIdentity> {
        let (open_id, name) = self.owner.clone()?;
        Some(FeishuIdentity {
            open_id,
            union_id: None,
            tenant_key: None,
            name,
            avatar_url: None,
            bound_at: 0,
            token_expires_at: None,
            has_refresh_token: false,
        })
    }

    fn api(&self) -> Option<FeishuBotApi> {
        Some(FeishuBotApi::with_base(
            self.app_id.clone(),
            self.app_secret.clone()?,
            brand_of_base(&self.api_base),
            self.api_base.clone(),
        ))
    }
}

fn lock(store: &Mutex<Store>) -> std::sync::MutexGuard<'_, Store> {
    store.lock().unwrap_or_else(|e| e.into_inner())
}

/// 体检文档用的接口实例：与实际同步使用同一身份（有效的本人授权优先，否则用应用身份）。
pub(super) fn doc_check_api(store: &Mutex<Store>, vault: &SecretVault) -> Option<FeishuBotApi> {
    let sec = vault.load().ok()?;
    let api = DocCredentials::resolve(&lock(store), &sec).ok()?.api()?;
    match sec.user_access_token.clone().filter(|t| !t.is_empty()) {
        Some(t) if sec.token_expires_at.is_none_or(|at| at > now_ms()) => Some(api.with_user_token(t)),
        _ => Some(api),
    }
}

/// 启动或保存配置后调用：修复中断的合并，并让 S1 的两个槽位保持一致。可重复执行，不触碰 S4。
pub(super) fn reconcile(store: &Mutex<Store>, vault: &SecretVault) -> Result<(), String> {
    let sec = vault.load()?;
    let mut s = lock(store);
    // 合并或回退写到一半时退出：凭据已移走但没有回退记录，恢复到合并前
    if filled(&sec.legacy_doc_app_secret) && s.meta_get(META_LEGACY_APP_ID).map_err(|e| e.to_string())?.is_none() {
        vault.update(restore_legacy)?;
    }
    let slots = Slots::read(&s)?;
    if slots.state() != AppLinkState::Single {
        return Ok(());
    }
    if filled(&sec.app_secret) != filled(&sec.bot_app_secret) {
        vault.update(|v| {
            if filled(&v.app_secret) {
                v.bot_app_secret = v.app_secret.clone();
            } else {
                v.app_secret = v.bot_app_secret.clone();
            }
        })?;
    }
    match (&slots.brand, &slots.api_base) {
        // 机器人地区由飞书在扫码时返回，比文档侧的默认值可信
        (Some(_), base) if base.as_deref().is_none_or(is_official_base) => {
            let want = slots.bot_api_base();
            if base.as_deref() != Some(want.as_str()) {
                s.meta_set(META_API_BASE, Some(&want)).map_err(|e| e.to_string())?;
            }
        }
        (None, Some(base)) => {
            s.meta_set(META_BOT_BRAND, Some(brand_of_base(base).as_str())).map_err(|e| e.to_string())?;
        }
        _ => {}
    }
    Ok(())
}

/// 机器人即将换成另一个应用（或清空）前调用。
///
/// 文档原本与机器人共用、且已经关联文档或授权过时，把旧应用留在文档槽位继续读（转为 S4），
/// 避免新机器人还没被加进那些表格就导致同步全部失败；没有在用时直接跟随新机器人。
pub(super) fn before_bot_change(store: &Mutex<Store>, vault: &SecretVault, next_app_id: Option<&str>) -> Result<(), String> {
    let mut s = lock(store);
    let slots = Slots::read(&s)?;
    if !slots.shared() || next_app_id.map(str::trim) == Some(slots.bot.as_str()) {
        return Ok(());
    }
    let identity = s.meta_get(META_IDENTITY).map_err(|e| e.to_string())?;
    let in_use = identity.is_some() || !s.list_feishu_bindings(None).map_err(|e| e.to_string())?.is_empty();
    if in_use {
        let sec = vault.load()?;
        let creds = DocCredentials::resolve(&s, &sec)?;
        if identity.is_none()
            && let Some(id) = creds.owner_identity()
        {
            let raw = serde_json::to_string(&id).map_err(|e| e.to_string())?;
            s.meta_set(META_IDENTITY, Some(&raw)).map_err(|e| e.to_string())?;
        }
        vault.update(|v| v.app_secret = creds.app_secret.clone())?;
        s.meta_set(META_API_BASE, Some(&creds.api_base)).map_err(|e| e.to_string())?;
        s.meta_set(META_APP_ID, Some(&creds.app_id)).map_err(|e| e.to_string())?;
    } else {
        s.meta_set(META_APP_ID, None).map_err(|e| e.to_string())?;
        vault.update(|v| {
            v.app_secret = None;
            v.user_access_token = None;
            v.user_refresh_token = None;
            v.token_expires_at = None;
        })?;
    }
    Ok(())
}

fn restore_legacy(v: &mut FeishuSecrets) {
    v.app_secret = v.legacy_doc_app_secret.take();
    v.user_access_token = v.legacy_user_access_token.take();
    v.user_refresh_token = v.legacy_user_refresh_token.take();
    v.token_expires_at = v.legacy_token_expires_at.take();
}

impl FeishuService {
    /// 启动时把存量配置整理到位（不联网、不弹窗）。
    pub fn reconcile_apps(&self) -> Result<(), String> {
        reconcile(&self.store, &self.vault)
    }

    pub fn app_link(&self) -> Result<AppLinkView, String> {
        let s = self.lock_store();
        let slots = Slots::read(&s)?;
        let get = |k: &str| s.meta_get(k).map_err(|e| e.to_string());
        Ok(AppLinkView {
            state: slots.state(),
            doc_app_tail: tail(&slots.doc),
            can_rollback: slots.doc.is_empty() && get(META_LEGACY_APP_ID)?.is_some(),
            reuse_dismissed: get(META_REUSE_DISMISSED)?.is_some_and(|v| v == slots.doc),
        })
    }

    /// S3：用户选择只用文档、不开启消息派活。
    pub fn dismiss_reuse(&self) -> Result<AppLinkView, String> {
        {
            let mut s = self.lock_store();
            let doc = Slots::read(&s)?.doc;
            s.meta_set(META_REUSE_DISMISSED, Some(&doc)).map_err(|e| e.to_string())?;
        }
        self.app_link()
    }

    /// 关联前核验一条链接（不保存任何内容）。`bot_name` 只用于生成排查信息。
    pub async fn probe_doc_url(&self, raw_url: &str, bot_name: &str) -> Result<FeishuDocProbe, String> {
        let parsed = parse_feishu_url(raw_url)?;
        let sec = self.vault.load()?;
        let creds = DocCredentials::resolve(&self.lock_store(), &sec)?;
        let api = creds
            .api()
            .filter(|_| !creds.app_id.is_empty())
            .ok_or("还没有飞书机器人，请先到「设置 → 飞书」扫码创建")?;
        // 走一遍正式取令牌流程，保证核验与之后的同步是同一个身份
        let bearer = self.active_bearer_token().await?;
        let target = FeishuDocTarget {
            title: String::new(),
            url: raw_url.trim().to_string(),
            doc_type: parsed.doc_type.as_str().to_string(),
            doc_token: parsed.doc_token,
            table_id: parsed.table_id,
        };
        let mut probe = api.with_user_token(bearer).probe_doc(&target, bot_name).await;
        probe.detail = probe.detail.map(|d| self.vault.redact(&d));
        Ok(probe)
    }

    /// S4 合并预检：用聊天机器人的身份逐篇读取全部已关联文档，不修改任何配置。
    pub async fn merge_preview(&self) -> Result<Vec<MergeDocCheck>, String> {
        let sec = self.vault.load()?;
        let (slots, bindings) = {
            let s = self.lock_store();
            (Slots::read(&s)?, s.list_feishu_bindings(None).map_err(|e| e.to_string())?)
        };
        if slots.state() != AppLinkState::Split {
            return Err("聊天与文档已经在用同一个飞书应用，不需要合并".into());
        }
        let secret = sec
            .bot_app_secret
            .clone()
            .filter(|v| !v.is_empty())
            .ok_or("机器人密钥缺失，请先重新扫码")?;
        let base = slots.bot_api_base();
        let api = FeishuBotApi::with_base(slots.bot, secret, brand_of_base(&base), base);
        api.tenant_token(true).await.map_err(|e| self.vault.redact(&e.to_string()))?;
        let mut out = Vec::new();
        for b in bindings {
            let target = FeishuDocTarget {
                title: b.title.clone(),
                url: b.doc_url.clone(),
                doc_type: b.doc_type.as_str().to_string(),
                doc_token: b.doc_token,
                table_id: b.table_id,
            };
            let mut probe = api.probe_doc(&target, "").await;
            probe.detail = probe.detail.map(|d| self.vault.redact(&d));
            out.push(MergeDocCheck { binding_id: b.id, title: b.title, url: b.doc_url, probe });
        }
        Ok(out)
    }

    /// S4 合并：重新预检且全部通过才切换；旧文档应用完整备份，可一键回退。
    pub async fn merge_apply(&self) -> Result<AppLinkView, String> {
        let before = Slots::read(&self.lock_store())?;
        let checks = self.merge_preview().await?;
        let failed = checks.iter().filter(|c| !c.probe.ok).count();
        if failed > 0 {
            return Err(format!("还有 {failed} 篇表格或文档没有添加机器人，暂未切换"));
        }
        let _guard = self.refresh_gate.lock().await;
        {
            let mut s = self.lock_store();
            let mut now: Vec<String> =
                s.list_feishu_bindings(None).map_err(|e| e.to_string())?.into_iter().map(|b| b.id).collect();
            let mut seen: Vec<String> = checks.into_iter().map(|c| c.binding_id).collect();
            now.sort();
            seen.sort();
            if Slots::read(&s)? != before || now != seen {
                return Err("检查期间飞书设置有变化，请重新检查一次".into());
            }
            let legacy = LegacyDocState {
                api_base: before.api_base.clone(),
                identity: s.meta_get(META_IDENTITY).map_err(|e| e.to_string())?,
            };
            let legacy = serde_json::to_string(&legacy).map_err(|e| e.to_string())?;
            // 先备份凭据，再改配置；中途退出由 `reconcile` 还原
            self.vault.update(|v| {
                v.legacy_doc_app_secret = v.app_secret.take();
                v.legacy_user_access_token = v.user_access_token.take();
                v.legacy_user_refresh_token = v.user_refresh_token.take();
                v.legacy_token_expires_at = v.token_expires_at.take();
            })?;
            let mut set = |k: &str, v: Option<&str>| s.meta_set(k, v).map_err(|e| e.to_string());
            set(META_LEGACY_STATE, Some(&legacy))?;
            set(META_LEGACY_APP_ID, Some(&before.doc))?;
            set(META_APP_ID, None)?;
            set(META_IDENTITY, None)?;
        }
        self.app_link()
    }

    /// 撤销合并，恢复原来的文档应用、授权与身份。
    pub async fn merge_rollback(&self) -> Result<AppLinkView, String> {
        let _guard = self.refresh_gate.lock().await;
        {
            let mut s = self.lock_store();
            let app_id = s
                .meta_get(META_LEGACY_APP_ID)
                .map_err(|e| e.to_string())?
                .ok_or("没有可以恢复的文档应用")?;
            if !Slots::read(&s)?.doc.is_empty() {
                return Err("已经单独设置了文档应用，请先清除后再恢复".into());
            }
            let legacy: LegacyDocState = s
                .meta_get(META_LEGACY_STATE)
                .map_err(|e| e.to_string())?
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
            let mut set = |k: &str, v: Option<&str>| s.meta_set(k, v).map_err(|e| e.to_string());
            set(META_APP_ID, Some(&app_id))?;
            set(META_API_BASE, legacy.api_base.as_deref())?;
            set(META_IDENTITY, legacy.identity.as_deref())?;
            self.vault.update(restore_legacy)?;
            set(META_LEGACY_STATE, None)?;
            set(META_LEGACY_APP_ID, None)?;
        }
        self.app_link()
    }
}

/// 供机器人侧复用文档应用（S3 → S1）时读取地区与本人身份。
pub(super) fn doc_app_profile(s: &Store) -> Result<(Brand, Option<FeishuIdentity>), String> {
    let slots = Slots::read(s)?;
    let identity = s
        .meta_get(META_IDENTITY)
        .map_err(|e| e.to_string())?
        .and_then(|raw| serde_json::from_str(&raw).ok());
    Ok((brand_of_base(slots.api_base.as_deref().unwrap_or(DEFAULT_API_BASE)), identity))
}


#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use devpulse_core::feishu::{FeishuDocKind, NewFeishuBinding};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::feishu::SaveFeishuConfig;

    const OLD: &str = "cli_old_doc";
    const BOT: &str = "cli_new_bot";
    const DOC_URL: &str = "https://demo.feishu.cn/base/AppMock1?table=tblMock1";

    struct Env {
        _dir: tempfile::TempDir,
        store: Arc<Mutex<Store>>,
        svc: FeishuService,
    }

    impl Env {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let store = Arc::new(Mutex::new(Store::open_in_memory().unwrap()));
            let svc = FeishuService::new(store.clone(), dir.path());
            Self { _dir: dir, store, svc }
        }
        fn set(&self, k: &str, v: &str) {
            lock(&self.store).meta_set(k, Some(v)).unwrap();
        }
        fn get(&self, k: &str) -> Option<String> {
            lock(&self.store).meta_get(k).unwrap()
        }
        fn bot(&self) {
            self.set(META_BOT_APP_ID, BOT);
            self.set(META_BOT_BRAND, "lark");
            self.set(META_BOT_OWNER_OPEN_ID, "ou_in_bot");
            self.set(META_BOT_OWNER_NAME, "本人");
            self.svc.vault.update(|v| v.bot_app_secret = Some(format!("{BOT}-key"))).unwrap();
        }
        fn doc(&self) {
            self.set(META_APP_ID, OLD);
            let id = FeishuIdentity {
                open_id: "ou_in_doc".into(),
                union_id: None,
                tenant_key: None,
                name: "本人".into(),
                avatar_url: None,
                bound_at: 1,
                token_expires_at: None,
                has_refresh_token: false,
            };
            self.set(META_IDENTITY, &serde_json::to_string(&id).unwrap());
            self.svc
                .vault
                .update(|v| {
                    v.app_secret = Some(format!("{OLD}-key"));
                    v.user_access_token = Some(format!("u-{OLD}"));
                    v.token_expires_at = Some(now_ms() + 3_600_000);
                })
                .unwrap();
        }
        fn bind_doc(&self) {
            let mut s = lock(&self.store);
            let p = s.add_project("demo", &self._dir.path().to_string_lossy(), None).unwrap();
            s.add_feishu_binding(NewFeishuBinding {
                project_id: p.project.id,
                doc_url: DOC_URL.into(),
                kind: FeishuDocKind::Buglist,
                title: None,
                sync_to_kb: false,
                poll_enabled: true,
            })
            .unwrap();
        }
        fn state(&self) -> AppLinkState {
            self.svc.app_link().unwrap().state
        }
    }

    /// 每个应用拿到各自的令牌；只有 `allowed` 里的应用能读文档。
    async fn mock(allowed: Arc<Mutex<Vec<String>>>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = listener.accept().await {
                let allowed = allowed.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    // 请求头与请求体可能分两次到达
                    loop {
                        let n = s.read(&mut chunk).await.unwrap_or(0);
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        let done = text.split_once("\r\n\r\n").is_some_and(|(h, b)| {
                            let len = h
                                .lines()
                                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            b.len() >= len
                        });
                        if n == 0 || done {
                            break;
                        }
                    }
                    let req = String::from_utf8_lossy(&buf).to_string();
                    let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let body = if path.contains("tenant_access_token") {
                        let who = if req.contains(BOT) { BOT } else { OLD };
                        serde_json::json!({"code": 0, "tenant_access_token": format!("t-{who}"), "expire": 7200})
                    } else if !allowed.lock().unwrap().iter().any(|a| req.contains(&format!("-{a}"))) {
                        serde_json::json!({"code": 91403, "msg": "Forbidden"})
                    } else if path.contains("/tables") {
                        serde_json::json!({"code": 0, "data": {"has_more": false, "items": [{"table_id": "tblMock1", "name": "Bug"}]}})
                    } else if path.contains("/bitable/v1/apps/") {
                        serde_json::json!({"code": 0, "data": {"app": {"name": "缺陷表"}}})
                    } else {
                        serde_json::json!({"code": 0, "data": {"auth_result": true}})
                    };
                    let bytes = serde_json::to_vec(&body).unwrap();
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        bytes.len()
                    );
                    let _ = s.write_all(head.as_bytes()).await;
                    let _ = s.write_all(&bytes).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[test]
    fn s0_empty_install_stays_empty() {
        let e = Env::new();
        e.svc.reconcile_apps().unwrap();
        assert_eq!(e.state(), AppLinkState::None);
        let cfg = e.svc.config_view().unwrap();
        assert!(cfg.app_id.is_empty() && !cfg.has_app_secret && !cfg.shared_with_bot);
    }

    #[test]
    fn s1_same_app_fills_missing_secret_and_aligns_region() {
        let e = Env::new();
        e.bot();
        e.set(META_APP_ID, BOT);
        e.set(META_API_BASE, DEFAULT_API_BASE);
        e.svc.reconcile_apps().unwrap();
        assert_eq!(e.state(), AppLinkState::Single);
        let sec = e.svc.vault.load().unwrap();
        assert!(sec.app_secret.is_some() && sec.app_secret == sec.bot_app_secret);
        assert_eq!(e.get(META_API_BASE).as_deref(), Some(Brand::Lark.bases().0));
        // 自定义地址不覆盖
        e.set(META_API_BASE, "http://127.0.0.1:9");
        e.svc.reconcile_apps().unwrap();
        assert_eq!(e.get(META_API_BASE).as_deref(), Some("http://127.0.0.1:9"));
    }

    #[test]
    fn s2_docs_share_bot_and_saving_schedule_keeps_sharing() {
        let e = Env::new();
        e.bot();
        let cfg = e.svc.config_view().unwrap();
        assert_eq!(e.state(), AppLinkState::BotOnly);
        assert_eq!(cfg.app_id, BOT);
        assert!(cfg.has_app_secret && cfg.shared_with_bot && !cfg.user_authorized);
        assert_eq!(cfg.identity.unwrap().open_id, "ou_in_bot");
        assert_eq!(cfg.api_base, Brand::Lark.bases().0);

        let saved = e
            .svc
            .save_config(SaveFeishuConfig {
                app_id: BOT.into(),
                app_secret: None,
                clear_secret: false,
                api_base: None,
                oauth_port: None,
                poll_enabled: Some(true),
                poll_interval_secs: Some(600),
            })
            .unwrap();
        assert_eq!(saved.poll_interval_secs, 600);
        assert_eq!(e.state(), AppLinkState::BotOnly);
        assert_eq!(e.get(META_APP_ID), None);
    }

    #[test]
    fn s3_docs_keep_working_and_reuse_prompt_can_be_dismissed() {
        let e = Env::new();
        e.doc();
        e.svc.reconcile_apps().unwrap();
        assert_eq!(e.state(), AppLinkState::DocOnly);
        assert_eq!(e.svc.config_view().unwrap().app_id, OLD);
        assert!(e.get(META_BOT_APP_ID).is_none(), "不得擅自替用户开启机器人");
        assert!(!e.svc.app_link().unwrap().reuse_dismissed);
        assert!(e.svc.dismiss_reuse().unwrap().reuse_dismissed);
    }

    #[test]
    fn replacing_shared_bot_keeps_old_app_only_when_docs_are_in_use() {
        let e = Env::new();
        e.bot();
        before_bot_change(&e.store, &e.svc.vault, Some("cli_third")).unwrap();
        assert_eq!(e.state(), AppLinkState::BotOnly, "没有关联文档时直接跟随新机器人");

        e.bind_doc();
        before_bot_change(&e.store, &e.svc.vault, Some("cli_third")).unwrap();
        e.set(META_BOT_APP_ID, "cli_third");
        assert_eq!(e.state(), AppLinkState::Split);
        let cfg = e.svc.config_view().unwrap();
        assert_eq!(cfg.app_id, BOT);
        assert!(cfg.has_app_secret);
        assert_eq!(cfg.identity.unwrap().open_id, "ou_in_bot");
    }

    #[tokio::test]
    async fn s4_split_apps_merge_only_after_every_doc_passes_and_can_roll_back() {
        let allowed = Arc::new(Mutex::new(vec![OLD.to_string()]));
        let base = mock(allowed.clone()).await;
        let e = Env::new();
        e.bot();
        e.doc();
        e.set(META_API_BASE, &base);
        e.bind_doc();
        e.svc.reconcile_apps().unwrap();
        assert_eq!(e.state(), AppLinkState::Split);
        assert_eq!(e.svc.config_view().unwrap().app_id, OLD, "归一不得覆盖异源文档应用");
        assert!(e.svc.probe_doc_url(DOC_URL, "助手").await.unwrap().ok);

        let checks = e.svc.merge_preview().await.unwrap();
        assert_eq!(checks.len(), 1);
        assert!(!checks[0].probe.ok);
        assert!(e.svc.merge_apply().await.is_err());
        assert_eq!(e.state(), AppLinkState::Split);
        assert_eq!(e.svc.config_view().unwrap().identity.unwrap().open_id, "ou_in_doc");

        allowed.lock().unwrap().push(BOT.into());
        let view = e.svc.merge_apply().await.unwrap();
        assert_eq!(view.state, AppLinkState::BotOnly);
        assert!(view.can_rollback);
        let cfg = e.svc.config_view().unwrap();
        assert_eq!(cfg.app_id, BOT);
        assert_eq!(cfg.identity.unwrap().open_id, "ou_in_bot", "身份必须随应用一起更换");
        assert!(e.svc.vault.load().unwrap().user_access_token.is_none(), "旧应用的授权不得用于新应用");
        assert_eq!(lock(&e.store).list_feishu_bindings(None).unwrap().len(), 1);

        let view = e.svc.merge_rollback().await.unwrap();
        assert_eq!(view.state, AppLinkState::Split);
        assert!(!view.can_rollback);
        let cfg = e.svc.config_view().unwrap();
        assert_eq!(cfg.app_id, OLD);
        assert!(cfg.user_authorized);
        assert_eq!(cfg.identity.unwrap().open_id, "ou_in_doc");
        assert_eq!(e.get(META_API_BASE).as_deref(), Some(base.as_str()));
    }

    #[test]
    fn interrupted_merge_is_restored_on_next_start() {
        let e = Env::new();
        e.bot();
        e.doc();
        e.svc
            .vault
            .update(|v| {
                v.legacy_doc_app_secret = v.app_secret.take();
                v.legacy_user_access_token = v.user_access_token.take();
            })
            .unwrap();
        e.svc.reconcile_apps().unwrap();
        let sec = e.svc.vault.load().unwrap();
        assert!(sec.app_secret.is_some() && sec.user_access_token.is_some());
        assert!(sec.legacy_doc_app_secret.is_none());
        assert_eq!(e.state(), AppLinkState::Split);
    }
}
