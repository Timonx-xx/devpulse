use super::*;
use axum::http::header;
use devpulse_core::bot::{hmac_sha256_hex, random};
use devpulse_core::ids::new_id;
use devpulse_core::wake_page::{auth_from_json, http_error, retry_delay_ms, split_webhook, wake_payload};
use std::collections::HashSet;

static PENDING_HUB_SYNC: std::sync::LazyLock<Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

/// 生成 48 位随机十六进制 HMAC-SHA256 签名密钥。
pub fn generate_secret() -> std::result::Result<String, String> {
    let bytes = random::<24>().map_err(|_| "随机源不可用".to_string())?;
    Ok(hex::encode(bytes))
}

/// 判断目标唤醒地址是否指向本机回环、内网或 Tailscale（用于自动放行内网开关，减少用户手填）。
pub fn is_likely_private_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw.trim()) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.trim_matches(['[', ']']).to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".local") || lower.ends_with(".localhost") {
        return true;
    }
    if let Ok(ip) = lower.parse::<IpAddr>() {
        return is_private_or_tailscale(ip);
    }
    false
}

/// 暂存 Bot 在 `pair/claim` 时随配对自动携带的通知配置（仅存 `0600` 凭据文件，确认 6 位码前绝不激活）。
pub fn stage_pending(bot_id: &str, wake: &Value) -> std::result::Result<Option<Value>, String> {
    let Some(obj) = wake.as_object() else {
        return Ok(None);
    };
    let pasted = split_webhook(wake["url"].as_str().unwrap_or("")).0;
    let Some(url_raw) = Some(pasted.as_str()).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let allow_private = obj
        .get("allow_private")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| is_likely_private_url(url_raw));
    let secret = match obj
        .get("secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(s) => s.to_owned(),
        None => generate_secret()?,
    };
    let url = validate_direct_input(url_raw, &secret, allow_private)?;
    let auth_header = auth_from_json(wake)?;
    let as_role: String = obj
        .get("as_role")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .chars()
        .take(80)
        .collect();
    let cfg = json!({
        "url": url.as_str(),
        "secret": secret,
        "auth_header": auth_header,
        "allow_private": allow_private,
        "as_role": as_role,
    });
    save_secret_0600(&format!("pending-wake-{bot_id}"), &Zeroizing::new(cfg.to_string()))
        .map_err(|_| "无法暂存配对携带的通知配置".to_string())?;
    Ok(Some(json!({
        "url": url.as_str(),
        "allow_private": allow_private,
        "has_auth_header": auth_header.is_some(),
        "as_role": as_role,
    })))
}

/// 读取配对暂存通知配置的非敏感摘要（供桌面端第 3 步确认弹窗展示，绝不暴露密钥与 Auth 原文）。
pub fn pending_summary(bot_id: &str) -> Option<Value> {
    let raw = read_secret_compat(&format!("pending-wake-{bot_id}")).ok()?;
    let cfg: Value = serde_json::from_str(&Zeroizing::new(raw)).ok()?;
    let url = cfg["url"].as_str()?.trim();
    if url.is_empty() {
        return None;
    }
    Some(json!({
        "url": url,
        "allow_private": cfg["allow_private"].as_bool().unwrap_or(false),
        "has_auth_header": cfg["auth_header"].as_str().is_some_and(|s| !s.trim().is_empty()),
        "as_role": cfg["as_role"].as_str().unwrap_or(""),
    }))
}

/// 取出并删除配对暂存通知配置（供桌面端 6 位确认码通过后激活）。
pub fn take_pending(bot_id: &str) -> Option<Value> {
    let key = format!("pending-wake-{bot_id}");
    let raw = read_secret_compat(&key).ok()?;
    delete_secret_compat(&key);
    serde_json::from_str(&Zeroizing::new(raw)).ok()
}

/// 清理未使用的配对暂存通知配置（取消邀请、吊销或停用时调用）。
pub fn clear_pending(bot_id: &str) {
    delete_secret_compat(&format!("pending-wake-{bot_id}"));
}

/// 标记某 Bot 通过本机一次性链接更新了唤醒配置，供桌面端在 Hub v2 降级场景下自动同步到 Hub。
pub fn mark_pending_hub_sync(bot_id: &str) {
    PENDING_HUB_SYNC
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(bot_id.to_owned());
}

/// 取出并清除某 Bot 的待同步到 Hub 标记。
pub fn take_pending_hub_sync(bot_id: &str) -> bool {
    PENDING_HUB_SYNC
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .remove(bot_id)
}

/// 读取本机保存的完整唤醒配置 JSON（仅供桌面端向 Hub v2 同步加密副本使用，严禁下发给前端）。
pub fn read_raw_config(bot_id: &str) -> Option<Value> {
    let raw = read_secret_compat(&format!("wake-{bot_id}")).ok()?;
    serde_json::from_str(&Zeroizing::new(raw)).ok()
}

fn is_private_or_tailscale(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
        }
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00,
    }
}

fn is_global_unicast(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_multicast()
                && !v4.is_unspecified()
                && !v4.is_broadcast()
                && v4.octets()[0] != 0
                && !(v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]))
        }
        IpAddr::V6(v6) => {
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && (v6.segments()[0] & 0xfe00) != 0xfc00
                && (v6.segments()[0] & 0xffc0) != 0xfe80
        }
    }
}

fn validate_url(raw: &str, allow_private: bool) -> Result<url::Url> {
    let url = url::Url::parse(raw.trim())?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err("url credentials not allowed".into());
    }
    if allow_private {
        if !matches!(url.scheme(), "http" | "https") {
            return Err("scheme".into());
        }
    } else if url.scheme() != "https" || url.domain().is_none() {
        return Err("https".into());
    }
    Ok(url)
}

/// 配置已由 Hub 保管时删除本机旧副本，避免之后误用过期的鉴权或密钥。
pub fn forget_local(bot_id: &str) {
    delete_secret_compat(&format!("wake-{bot_id}"));
}

/// 检查指定私人 Bot 是否已配置唤醒 Webhook（仅探测凭据存在性，不返回密钥内容）。
pub fn is_configured(bot_id: &str) -> bool {
    read_secret_compat(&format!("wake-{bot_id}"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&Zeroizing::new(raw)).ok())
        .is_some_and(|cfg| {
            cfg["url"].as_str().is_some_and(|u| !u.trim().is_empty())
                && cfg["secret"].as_str().is_some_and(|s| s.len() >= 16)
        })
}

/// 返回非敏感唤醒配置摘要（供桌面设置页回显）。
pub fn summary(bot_id: &str) -> Option<Value> {
    let raw = read_secret_compat(&format!("wake-{bot_id}")).ok()?;
    let cfg: Value = serde_json::from_str(&Zeroizing::new(raw)).ok()?;
    let url = cfg["url"].as_str()?.trim();
    if url.is_empty() {
        return None;
    }
    Some(json!({
        "url": url,
        "allow_private": cfg["allow_private"].as_bool().unwrap_or(false),
        "has_auth_header": cfg["auth_header"].as_str().is_some_and(|s| !s.trim().is_empty()),
        "as_role": cfg["as_role"].as_str().unwrap_or(""),
    }))
}

/// 校验桌面端或一次性网页表单提交的唤醒参数（先校验，避免输入错误误消费一次性票据）。
pub fn validate_direct_input(
    url_raw: &str,
    secret: &str,
    allow_private: bool,
) -> std::result::Result<url::Url, String> {
    let url = validate_url(url_raw, allow_private).map_err(|_| {
        if allow_private {
            "唤醒地址格式无效（支持 http/https 与自定义端口）".to_string()
        } else {
            "公网唤醒需使用 HTTPS 域名；若目标为本机或局域网/Tailscale，请勾选允许内网唤醒"
                .to_string()
        }
    })?;
    if secret.len() < 16 {
        return Err("签名密钥至少需要 16 个字符".into());
    }
    if secret.len() > 256 {
        return Err("签名密钥长度不能超过 256 个字符".into());
    }
    Ok(url)
}

/// 由主人在桌面端直接图形化配置 Wake 2.0（支持本机/LAN/Tailscale 显式开关与可选 Authorization 头）。
pub fn configure_direct(
    bot: &str,
    url_raw: &str,
    secret: &str,
    auth_header: Option<&str>,
    allow_private: bool,
    as_role: Option<&str>,
) -> std::result::Result<(), String> {
    let url = validate_direct_input(url_raw, secret, allow_private)?;
    let auth = auth_header
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let role = as_role.map(str::trim).unwrap_or("");
    let cfg = json!({
        "url": url.as_str(),
        "secret": secret,
        "auth_header": auth,
        "allow_private": allow_private,
        "as_role": role,
    });
    save_secret_0600(&format!("wake-{bot}"), &Zeroizing::new(cfg.to_string()))
        .map_err(|_| "无法保存唤醒配置到 0600 凭据文件".into())
}

/// 由主人在桌面端直接图形化配置 Wake 2.0（支持省略密钥时自动沿用旧密钥或自动生成，减少填写项）。
pub fn configure_direct_ex(
    bot: &str,
    url_raw: &str,
    secret_opt: Option<&str>,
    auth_header: Option<&str>,
    keep_existing_auth: bool,
    allow_private: bool,
    as_role: Option<&str>,
) -> std::result::Result<(String, Option<String>, bool), String> {
    let existing = read_raw_config(bot);
    let trimmed_secret = secret_opt.map(str::trim).filter(|s| !s.is_empty());
    let (effective_secret, secret_generated) = match trimmed_secret {
        Some(s) => (s.to_owned(), false),
        None => {
            if let Some(prev) = existing
                .as_ref()
                .and_then(|c| c["secret"].as_str().map(str::to_owned))
                .filter(|s| s.len() >= 16)
            {
                (prev, false)
            } else {
                (generate_secret()?, true)
            }
        }
    };
    let effective_auth = match auth_header.map(str::trim).filter(|s| !s.is_empty()) {
        Some(a) => Some(a.to_owned()),
        None if keep_existing_auth => existing
            .as_ref()
            .and_then(|c| c["auth_header"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        None => None,
    };
    configure_direct(
        bot,
        url_raw,
        &effective_secret,
        effective_auth.as_deref(),
        allow_private,
        as_role,
    )?;
    Ok((effective_secret, effective_auth, secret_generated))
}

/// 通过 30 分钟一次性网页票据保存唤醒配置：先试响，对方确认收到后才原子消费票据并落盘；参数不合法或试响失败时链接仍可用。
pub async fn submit_via_ticket(
    e: &Engine,
    ticket: &str,
    payload: &Value,
) -> std::result::Result<Value, (StatusCode, String)> {
    let trimmed = ticket.trim();
    let found = db(e)
        .bot_wake_ticket_lookup(trimmed)
        .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "读取票据失败".into()))?;
    let Some((target, ..)) = found else {
        return Err((
            StatusCode::GONE,
            "此一次性唤醒链接已过期、无效或已被使用".into(),
        ));
    };
    let pasted = split_webhook(payload["url"].as_str().unwrap_or("")).0;
    let url_raw = Some(pasted.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "请填写唤醒 Webhook 地址".into()))?;
    let (secret, secret_generated) = match payload["secret"].as_str().map(str::trim) {
        Some(s) if !s.is_empty() => (s.to_owned(), false),
        _ => (
            generate_secret()
                .map_err(|msg| (StatusCode::INTERNAL_SERVER_ERROR, msg))?,
            true,
        ),
    };
    let allow_private = payload["allow_private"]
        .as_bool()
        .unwrap_or_else(|| is_likely_private_url(url_raw));
    let auth_header = auth_from_json(payload)
        .map_err(|msg| (StatusCode::BAD_REQUEST, msg))?;
    let as_role = payload["as_role"]
        .as_str()
        .map(str::trim)
        .unwrap_or("");
    let url = validate_direct_input(url_raw, &secret, allow_private)
        .map_err(|msg| (StatusCode::BAD_REQUEST, msg))?;

    let cfg = json!({"url": url.as_str(), "secret": secret, "auth_header": auth_header, "allow_private": allow_private});
    let device = db(e).device_id().to_string();
    let latency = ring(&cfg, &target, Some(&device), &json!({"as_role": as_role, "intent": "test"}))
        .await
        .map_err(|f| {
            (StatusCode::UNPROCESSABLE_ENTITY, format!("试响失败，配置未保存：{}。修改后可用同一链接重新提交", f.reason))
        })?;

    // 原子消费一次性票据，确保并发重放至多成功一次
    let bot_id = db(e)
        .bot_wake_ticket_consume(trimmed)
        .map_err(|_| (StatusCode::GONE, "此一次性唤醒链接已被使用或已过期".into()))?;
    configure_direct(
        &bot_id,
        url.as_str(),
        &secret,
        auth_header.as_deref(),
        allow_private,
        Some(as_role),
    )
    .map_err(|msg| (StatusCode::INTERNAL_SERVER_ERROR, msg))?;
    mark_pending_hub_sync(&bot_id);
    notify_inbox();
    Ok(json!({
        "ok": true,
        "bot_id": bot_id,
        "url": url.as_str(),
        "allow_private": allow_private,
        "as_role": as_role,
        "has_auth_header": auth_header.is_some(),
        "tested": true,
        "latency_ms": latency.1 as i64,
        "secret": secret,
        "secret_generated": secret_generated,
    }))
}

fn html_response(status: StatusCode, html: String) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
            (header::X_FRAME_OPTIONS, "DENY"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'; connect-src 'self'; form-action 'self'",
            ),
        ],
        html,
    )
        .into_response()
}

pub(super) async fn page_handler(
    State(g): State<Gateway>,
    Path(ticket): Path<String>,
) -> Response {
    let found = db(&g.engine).bot_wake_ticket_lookup(&ticket).ok().flatten();
    match found {
        Some((_bot_id, bot_name, fp, expires_at)) => {
            let remain_sec = ((expires_at - now_ms()).max(0) + 999) / 1000;
            let channel_label = if g.host == "127.0.0.1" {
                "本机回环网关 · 127.0.0.1"
            } else {
                "局域网 / Tailscale 网关"
            };
            html_response(
                StatusCode::OK,
                devpulse_core::wake_page::render_wake_setup_page(
                    &bot_name,
                    fp.as_deref(),
                    expires_at,
                    remain_sec,
                    channel_label,
                ),
            )
        }
        None => html_response(
            StatusCode::GONE,
            devpulse_core::wake_page::render_wake_invalid_page(
                "该一次性链接已过期（30 分钟有效）、已被使用或已被作废",
            ),
        ),
    }
}

pub(super) async fn submit_handler(
    State(g): State<Gateway>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Path(ticket): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let ip = addr.ip();
    if g.fails
        .lock()
        .unwrap()
        .get(&ip)
        .is_some_and(|(n, until)| *n >= 10 && *until > now_ms())
    {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({"error": "请求过于频繁，请稍后再试"})),
        )
            .into_response();
    }
    match submit_via_ticket(&g.engine, &ticket, &body).await {
        Ok(v) => {
            g.fails.lock().unwrap().remove(&ip);
            (StatusCode::OK, Json(v)).into_response()
        }
        Err((code, msg)) => {
            if code == StatusCode::GONE {
                let mut fails = g.fails.lock().unwrap();
                fails.retain(|_, (_, t)| *t > now_ms());
                let entry = fails.entry(ip).or_insert((0, now_ms() + 60_000));
                entry.0 = entry.0.saturating_add(1);
            }
            (code, Json(json!({"error": msg}))).into_response()
        }
    }
}

pub(super) async fn configure(e: &Engine, bot: &str, v: &Value) -> Result<Value> {
    // 远程 CLI 默认禁止私网地址，防止 SSRF；仅当桌面端主人显式通过 GUI 勾选时开放本机/Tailscale
    let url = validate_url(&split_webhook(field(v, "url")?).0, false)?;
    let secret = field(v, "secret")?;
    if secret.len() < 16 {
        return Err("secret".into());
    }
    let auth = auth_from_json(v)?;
    let ticket = field(v, "ticket")?;
    if db(e).bot_wake_ticket_lookup(ticket)?.is_none_or(|t| t.0 != bot) {
        return Err("ticket".into());
    }
    let cfg = json!({"url": url.as_str(), "secret": secret, "auth_header": auth});
    let device = db(e).device_id().to_string();
    ring(&cfg, bot, Some(&device), &json!({"as_role": v["as_role"], "intent": "test"}))
        .await
        .map_err(|f| format!("试响失败，配置未保存：{}", f.reason))?;
    db(e).bot_use_ticket(bot, ticket)?;
    save_secret_0600(
        &format!("wake-{bot}"),
        &Zeroizing::new(
            json!({
                "url": url.as_str(),
                "secret": secret,
                "auth_header": auth,
                "allow_private": false,
                "as_role": v["as_role"].as_str().unwrap_or("")
            })
            .to_string(),
        ),
    )?;
    Ok(json!({"ok": true, "has_auth_header": auth.is_some()}))
}

struct RingFailure {
    code: Option<i64>,
    latency_ms: u128,
    reason: String,
}

/// 按给定配置发出一次唤醒，不读写凭据与历史。成功返回（状态码，耗时毫秒）。
async fn ring(cfg: &Value, bot: &str, device: Option<&str>, v: &Value) -> std::result::Result<(i64, u128), RingFailure> {
    let start = std::time::Instant::now();
    let fail = |code: Option<i64>, reason: String| RingFailure { code, latency_ms: start.elapsed().as_millis(), reason };
    let allow_private = cfg["allow_private"].as_bool().unwrap_or(false);
    let url = validate_url(cfg["url"].as_str().unwrap_or(""), allow_private).map_err(|_| fail(None, "唤醒地址不合法".into()))?;
    let host = url.host_str().ok_or_else(|| fail(None, "缺少主机名".into()))?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addr = tokio::net::lookup_host((host.trim_matches(['[', ']']), port))
        .await
        .map_err(|_| fail(None, "无法解析目标域名".into()))?
        .find(|a| is_global_unicast(a.ip()) || (allow_private && is_private_or_tailscale(a.ip())))
        .ok_or_else(|| fail(None, "目标地址未通过安全校验".into()))?;
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8));
    if url.domain().is_some() {
        builder = builder.resolve(host, addr);
    }
    let client = builder.build().map_err(|_| fail(None, "创建 HTTP 客户端失败".into()))?;
    let (ts, wake_id) = (now_ms(), new_id());
    let mut body = wake_payload(
        bot,
        device,
        v["as_role"].as_str().unwrap_or(""),
        v["intent"].as_str().unwrap_or("unknown"),
        v["pending_count"].as_i64().unwrap_or(0),
        &wake_id,
        ts,
    );
    // 本机直连额外附带的定位字段，旧接收端仍可使用
    for k in ["route_slot", "target_kind", "latest_seq"] {
        if !v[k].is_null() {
            body[k] = v[k].clone();
        }
    }
    let bytes = body.to_string().into_bytes();
    let sig_hex = hmac_sha256_hex(cfg["secret"].as_str().unwrap_or(""), &bytes);
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .header("x-miaomo-signature", &sig_hex)
        .header("x-devpulse-signature", &sig_hex)
        .header("x-miaomo-timestamp", ts.to_string())
        .header("x-miaomo-wake-id", &wake_id);
    let auth = cfg["auth_header"].as_str().filter(|s| !s.trim().is_empty());
    if let Some(auth) = auth {
        req = req.header("authorization", auth);
    }
    match req.body(bytes).send().await {
        Ok(r) if r.status().is_success() => Ok((r.status().as_u16() as i64, start.elapsed().as_millis())),
        Ok(r) => {
            let code = r.status().as_u16() as i64;
            Err(fail(Some(code), http_error(code, auth.is_some())))
        }
        // 错误文本可能带完整地址（含查询参数里的密钥），只保留原因
        Err(e) => Err(fail(None, if e.is_timeout() { "对方响应超时".into() } else { e.without_url().to_string() })),
    }
}

pub async fn send_with_record(e: Option<&Engine>, v: &Value) -> Result<u128> {
    let id = field(v, "bot_id")?;
    let cfg: Value = serde_json::from_str(&Zeroizing::new(read_secret_compat(&format!("wake-{id}"))?))?;
    let device = e.map(|e| db(e).device_id().to_string());
    let res = ring(&cfg, id, device.as_deref(), v).await;
    if let Some(eng) = e {
        let (code, ms, error) = match &res {
            Ok((code, ms)) => (Some(*code), *ms, None),
            Err(f) => (f.code, f.latency_ms, Some(f.reason.as_str())),
        };
        let _ = db(eng).bot_record_wake_ring(
            id,
            v["as_role"].as_str(),
            v["intent"].as_str().unwrap_or("unknown"),
            code,
            Some(ms as i64),
            res.is_ok(),
            error,
        );
    }
    res.map(|r| r.1).map_err(|f| f.reason.into())
}

pub async fn send(v: &Value) -> Result<u128> {
    send_with_record(None, v).await
}

#[derive(Default)]
struct WakeRetryTracker {
    entries: HashMap<(String, String), (i64, usize, i64)>,
}

impl WakeRetryTracker {
    fn should_attempt(&mut self, bot_id: &str, intent: &str, latest_seq: i64, now: i64) -> bool {
        let key = (bot_id.to_owned(), intent.to_owned());
        let (next, index, last_seq) = self.entries.entry(key).or_insert((0, 0, 0));
        if latest_seq > *last_seq {
            *last_seq = latest_seq;
            *index = 0;
            *next = 0;
            return true;
        }
        *next <= now
    }

    fn record_ok(&mut self, bot_id: &str, intent: &str, latest_seq: i64, now: i64) {
        self.entries
            .insert((bot_id.to_owned(), intent.to_owned()), (now + 1000, 0, latest_seq));
    }

    fn record_fail(&mut self, bot_id: &str, intent: &str, latest_seq: i64, now: i64) {
        let key = (bot_id.to_owned(), intent.to_owned());
        let (next, index, last_seq) = self.entries.entry(key).or_insert((0, 0, latest_seq));
        *last_seq = latest_seq;
        *index += 1;
        *next = now + retry_delay_ms(*index);
    }
}

pub async fn run(e: Arc<Engine>) {
    let mut retry = WakeRetryTracker::default();
    loop {
        let _ = tokio::time::timeout(Duration::from_secs(2), INBOX_NOTIFY.notified()).await;
        // 500ms 突发合并窗口，避免连续事件触发响铃风暴
        tokio::time::sleep(Duration::from_millis(500)).await;
        let wakes = db(&e).bot_wakes().unwrap_or_default();
        if wakes.is_empty() {
            continue;
        }
        // Hub v2 由 Hub 统一唤醒；本机再发会重复，且本机副本可能缺少 Hub 上的鉴权。
        // 本机副本带角色时仍代发：旧版 Hub 不会为无角色的信件唤醒带角色的配置
        let via_hub: HashSet<String> = db(&e)
            .bots()
            .unwrap_or_default()
            .iter()
            .filter(|b| b["mode"] == "hub_v2")
            .filter_map(|b| b["id"].as_str().map(str::to_owned))
            .filter(|id| read_raw_config(id).is_none_or(|c| c["as_role"].as_str().unwrap_or("").is_empty()))
            .collect();
        for w in wakes {
            let id = w["bot_id"].as_str().unwrap_or_default().to_string();
            let intent = w["intent"].as_str().unwrap_or("unknown").to_string();
            let latest_seq = w["latest_seq"].as_i64().unwrap_or(0);
            if via_hub.contains(&id) || !is_configured(&id) {
                continue;
            }
            let now = now_ms();
            if !retry.should_attempt(&id, &intent, latest_seq, now) {
                continue;
            }
            if send_with_record(Some(&e), &w).await.is_ok() {
                let _ = db(&e).bot_woken(&w);
                retry.record_ok(&id, &intent, latest_seq, now_ms());
            } else {
                retry.record_fail(&id, &intent, latest_seq, now_ms());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, routing::post};
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn wake_v2_allows_loopback_with_bearer_and_hmac_and_records_history() {
        tokio::time::timeout(
            Duration::from_secs(20),
            wake_v2_allows_loopback_with_bearer_and_hmac_and_records_history_inner(),
        )
        .await
        .expect("wake_v2 test timed out");
    }

    async fn wake_v2_allows_loopback_with_bearer_and_hmac_and_records_history_inner() {
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_c = hits.clone();
        let app = Router::new().route(
            "/hook",
            post(move |headers: HeaderMap, body: axum::body::Bytes| {
                let hits_c = hits_c.clone();
                async move {
                    assert_eq!(
                        headers.get("authorization").and_then(|v| v.to_str().ok()),
                        Some("Bearer demo-token-123")
                    );
                    let expected = hmac_sha256_hex("0123456789abcdef0123456789abcdef", &body);
                    assert_eq!(
                        headers.get("x-miaomo-signature").and_then(|v| v.to_str().ok()),
                        Some(expected.as_str())
                    );
                    assert!(headers.get("x-miaomo-timestamp").is_some());
                    assert!(headers.get("x-miaomo-wake-id").is_some());
                    hits_c.fetch_add(1, Ordering::SeqCst);
                    StatusCode::OK
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let dir = tempfile::tempdir().unwrap();
        let e = Engine::new(
            Arc::new(Mutex::new(Store::open_in_memory().unwrap())),
            dir.path().to_owned(),
            Arc::new(|_| {}),
        );
        let bot_id = new_id();
        // 未勾选允许私网时拒绝 127.0.0.1
        assert!(
            configure_direct(
                &bot_id,
                &format!("http://{addr}/hook"),
                "0123456789abcdef0123456789abcdef",
                Some("Bearer demo-token-123"),
                false,
                None,
            )
            .is_err()
        );
        // 显式允许本机/内网后成功保存、送达并写入唤醒历史
        configure_direct(
            &bot_id,
            &format!("http://{addr}/hook"),
            "0123456789abcdef0123456789abcdef",
            Some("Bearer demo-token-123"),
            true,
            Some("ops"),
        )
        .unwrap();
        let ms = send_with_record(
            Some(&e),
            &json!({"bot_id": bot_id, "as_role": "ops", "intent": "news.turn_done"}),
        )
        .await
        .unwrap();
        assert!(ms < 5000);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let hist = db(&e).bot_wake_history(&bot_id, 5).unwrap();
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0]["status_code"], 200);
        assert_eq!(hist[0]["ok"], 1);
        server.abort();
    }

    #[tokio::test]
    async fn one_time_wake_link_page_and_single_use_submit() {
        tokio::time::timeout(
            Duration::from_secs(20),
            one_time_wake_link_page_and_single_use_submit_inner(),
        )
        .await
        .expect("one_time_wake_link test timed out");
    }

    async fn one_time_wake_link_page_and_single_use_submit_inner() {
        use devpulse_core::bot::hash;

        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let pid = s.add_project("p", "/tmp/p", None).unwrap().project.id;
        let bot_id = new_id();
        let owner = Identity::generate().unwrap();
        let peer = Identity::generate().unwrap();
        s.bot_invite(
            &bot_id,
            "127.0.0.1",
            None,
            &owner.public(),
            "pair-ticket",
            std::slice::from_ref(&pid),
            false,
        )
        .unwrap();
        let code = s
            .bot_claim(
                &bot_id,
                "pair-ticket",
                &peer.public(),
                &hash("tok"),
                &json!({"name": "MuseWake"}),
            )
            .unwrap();
        s.bot_confirm(&bot_id, &code).unwrap();
        let raw_ticket = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        s.bot_wake_ticket(&bot_id, raw_ticket).unwrap();

        let e = Engine::new(
            Arc::new(Mutex::new(s)),
            dir.path().to_owned(),
            Arc::new(|_| {}),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = super::super::serve(e.clone(), listener).unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let link = format!("http://{addr}/wake/{raw_ticket}");

        // 1. GET 返回 200 HTML 表单并带安全头与 Bot 名
        let r1 = client.get(&link).send().await.unwrap();
        assert_eq!(r1.status(), StatusCode::OK);
        assert_eq!(
            r1.headers().get("x-frame-options").and_then(|v| v.to_str().ok()),
            Some("DENY")
        );
        let html = r1.text().await.unwrap();
        assert!(html.contains("MuseWake"));
        assert!(html.contains("id=\"wakeForm\""));

        // 2. 参数不合法（密钥过短）返回 400 且不消费票据
        let r_bad = client
            .post(&link)
            .json(&json!({
                "url": "http://127.0.0.1:8787/hook",
                "secret": "short",
                "allow_private": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_bad.status(), StatusCode::BAD_REQUEST);
        assert!(db(&e).bot_wake_ticket_lookup(raw_ticket).unwrap().is_some());

        // 接收端只认正确的 token
        let sink = Router::new().route("/hook", post(|h: HeaderMap| async move {
            if h.get("authorization").is_some_and(|v| v == "Bearer one-time-demo") { StatusCode::OK } else { StatusCode::UNAUTHORIZED }
        }));
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hook = format!("http://{}/hook", l.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(l, sink).await.unwrap() });
        // 试响失败：不保存，链接仍可用
        let r_401 = client.post(&link).json(&json!({"url": hook, "key": "wrong-token"})).send().await.unwrap();
        assert_eq!(r_401.status(), StatusCode::UNPROCESSABLE_ENTITY);
        assert!(r_401.json::<Value>().await.unwrap()["error"].as_str().unwrap().contains("401"));
        assert!(!is_configured(&bot_id));
        assert!(db(&e).bot_wake_ticket_lookup(raw_ticket).unwrap().is_some());

        // 3. 合法提交返回 200、落盘配置并原子消费票据
        let r_ok = client
            .post(&link)
            .json(&json!({
                "url": hook,
                "secret": "0123456789abcdef0123456789abcdef",
                "authorization": "Bearer one-time-demo",
                "as_role": "ops",
                "allow_private": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), StatusCode::OK);
        assert_eq!(r_ok.json::<Value>().await.unwrap()["has_auth_header"], true);
        assert!(is_configured(&bot_id));
        let sum = summary(&bot_id).unwrap();
        assert_eq!(sum["url"], hook);
        assert_eq!(sum["allow_private"], true);
        assert_eq!(sum["has_auth_header"], true);
        assert_eq!(sum["as_role"], "ops");
        assert!(take_pending_hub_sync(&bot_id));

        // 4. 重放 GET 与 POST 均返回 410 Gone
        let r_replay_get = client.get(&link).send().await.unwrap();
        assert_eq!(r_replay_get.status(), StatusCode::GONE);
        let r_replay_post = client
            .post(&link)
            .json(&json!({
                "url": "https://example.com/wake",
                "secret": "0123456789abcdef0123456789abcdef",
                "allow_private": false
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_replay_post.status(), StatusCode::GONE);
        server.abort();
    }

    #[test]
    fn wake_retry_isolates_intents_and_resets_on_new_seq() {
        let mut tracker = WakeRetryTracker::default();
        assert!(tracker.should_attempt("muse", "news.approval_needed", 10, 1000));
        for _ in 0..5 {
            tracker.record_fail("muse", "news.approval_needed", 10, 1000);
        }
        // 旧 intent 进入 5 分钟退避，但新的 room.speak 不应被阻塞
        assert!(!tracker.should_attempt("muse", "news.approval_needed", 10, 2000));
        assert!(tracker.should_attempt("muse", "room.speak", 98, 2000));
        tracker.record_fail("muse", "room.speak", 98, 2000);
        // 同一 seq 仍在退避期
        assert!(!tracker.should_attempt("muse", "room.speak", 98, 2500));
        // 新消息到达（seq 递增）立即触发，不等 5 分钟
        assert!(tracker.should_attempt("muse", "room.speak", 99, 2500));
    }

    #[test]
    fn pair_claim_stages_pending_wake_safely_and_configure_ex_reuses_secret() {
        let bot_id = new_id();
        // 1. 配对时自动暂存（未传 secret 与 allow_private），应自动生成 48 位密钥并识别本机回环
        let staged = stage_pending(
            &bot_id,
            &json!({
                "url": "http://127.0.0.1:8787/wake",
                "auth_header": "Bearer pair-token",
                "as_role": "ops"
            }),
        )
        .unwrap()
        .expect("staged summary");
        assert_eq!(staged["url"], "http://127.0.0.1:8787/wake");
        assert_eq!(staged["allow_private"], true);
        assert_eq!(staged["has_auth_header"], true);
        assert_eq!(staged["as_role"], "ops");
        // 确认前绝不提前生效，且摘要绝不泄露 secret/auth 原文
        assert!(!is_configured(&bot_id));
        let preview = pending_summary(&bot_id).expect("pending summary");
        assert!(preview.get("secret").is_none());
        assert!(preview.get("auth_header").is_none());

        // 2. 确认阶段原子取出并激活
        let raw_pending = take_pending(&bot_id).expect("take pending");
        assert!(pending_summary(&bot_id).is_none());
        let staged_secret = raw_pending["secret"].as_str().unwrap();
        assert_eq!(staged_secret.len(), 48);
        configure_direct(
            &bot_id,
            raw_pending["url"].as_str().unwrap(),
            staged_secret,
            raw_pending["auth_header"].as_str(),
            raw_pending["allow_private"].as_bool().unwrap(),
            raw_pending["as_role"].as_str(),
        )
        .unwrap();
        assert!(is_configured(&bot_id));

        // 3. 桌面端后续仅修改 URL（省略 secret 且保留原 auth），沿用已有密钥与 Authorization 头
        let (reused_sec, reused_auth, generated) = configure_direct_ex(
            &bot_id,
            "http://127.0.0.1:9000/wake",
            None,
            None,
            true,
            true,
            Some("ops"),
        )
        .unwrap();
        assert!(!generated);
        assert_eq!(reused_sec, staged_secret);
        assert_eq!(reused_auth.as_deref(), Some("Bearer pair-token"));
        assert_eq!(summary(&bot_id).unwrap()["url"], "http://127.0.0.1:9000/wake");
        assert_eq!(summary(&bot_id).unwrap()["has_auth_header"], true);

        // 4. 首次无密钥直接配置时自动生成 48 位密钥
        let fresh_bot = new_id();
        let (auto_sec, _, auto_gen) = configure_direct_ex(
            &fresh_bot,
            "https://example.com/wake",
            None,
            None,
            false,
            false,
            None,
        )
        .unwrap();
        assert!(auto_gen);
        assert_eq!(auto_sec.len(), 48);
        assert!(is_configured(&fresh_bot));
    }
}
