use super::*;
use axum::http::header;
use devpulse_core::bot::hmac_sha256_hex;
use devpulse_core::ids::new_id;
use std::collections::HashSet;

static PENDING_HUB_SYNC: std::sync::LazyLock<Mutex<HashSet<String>>> =
    std::sync::LazyLock::new(Default::default);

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

/// 通过 30 分钟一次性网页票据保存唤醒配置：参数不合法时不消费票据，合法时原子消费并落盘。
pub fn submit_via_ticket(
    e: &Engine,
    ticket: &str,
    payload: &Value,
) -> std::result::Result<Value, (StatusCode, String)> {
    let trimmed = ticket.trim();
    if trimmed.is_empty()
        || db(e)
            .bot_wake_ticket_lookup(trimmed)
            .map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "读取票据失败".into()))?
            .is_none()
    {
        return Err((
            StatusCode::GONE,
            "此一次性唤醒链接已过期、无效或已被使用".into(),
        ));
    }
    let url_raw = payload["url"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "请填写唤醒 Webhook 地址".into()))?;
    let secret = payload["secret"]
        .as_str()
        .map(str::trim)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "请填写至少 16 位签名密钥".into()))?;
    let allow_private = payload["allow_private"].as_bool().unwrap_or(false);
    let auth_header = payload["auth_header"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let as_role = payload["as_role"]
        .as_str()
        .map(str::trim)
        .unwrap_or("");
    let url = validate_direct_input(url_raw, secret, allow_private)
        .map_err(|msg| (StatusCode::BAD_REQUEST, msg))?;

    // 先原子消费一次性票据，确保并发重放至多成功一次
    let bot_id = db(e)
        .bot_wake_ticket_consume(trimmed)
        .map_err(|_| (StatusCode::GONE, "此一次性唤醒链接已被使用或已过期".into()))?;
    configure_direct(
        &bot_id,
        url.as_str(),
        secret,
        auth_header,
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
    match submit_via_ticket(&g.engine, &ticket, &body) {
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

pub(super) fn configure(e: &Engine, bot: &str, v: &Value) -> Result<Value> {
    // 远程 CLI 默认禁止私网地址，防止 SSRF；仅当桌面端主人显式通过 GUI 勾选时开放本机/Tailscale
    let url = validate_url(field(v, "url")?, false)?;
    let secret = field(v, "secret")?;
    if secret.len() < 16 {
        return Err("secret".into());
    }
    let auth = v["auth_header"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    db(e).bot_use_ticket(bot, field(v, "ticket")?)?;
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
    Ok(json!({"ok":true}))
}

pub async fn send_with_record(e: Option<&Engine>, v: &Value) -> Result<u128> {
    let id = field(v, "bot_id")?;
    let as_role = v["as_role"].as_str();
    let intent = v["intent"].as_str().unwrap_or("unknown");
    let cfg: Value = serde_json::from_str(&Zeroizing::new(
        read_secret_compat(&format!("wake-{id}"))?,
    ))?;
    let allow_private = cfg["allow_private"].as_bool().unwrap_or(false);
    let url = validate_url(field(&cfg, "url")?, allow_private)?;
    let host = url.host_str().ok_or("host")?;
    let port = url.port_or_known_default().unwrap_or(443);
    let addr = tokio::net::lookup_host((host, port))
        .await?
        .find(|a| {
            if allow_private {
                is_global_unicast(a.ip()) || is_private_or_tailscale(a.ip())
            } else {
                is_global_unicast(a.ip())
            }
        })
        .ok_or("target host blocked by security policy")?;
    let mut builder = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8));
    if url.domain().is_some() {
        builder = builder.resolve(host, addr);
    }
    let client = builder.build()?;
    let ts = now_ms();
    let wake_id = new_id();
    let mut body = v.clone();
    body["timestamp"] = json!(ts);
    let bytes = serde_json::to_vec(&body)?;
    let sig_hex = hmac_sha256_hex(field(&cfg, "secret")?, &bytes);
    let mut req = client
        .post(url)
        .header("content-type", "application/json")
        .header("x-miaomo-signature", &sig_hex)
        .header("x-devpulse-signature", &sig_hex)
        .header("x-miaomo-timestamp", ts.to_string())
        .header("x-miaomo-wake-id", &wake_id);
    if let Some(auth) = cfg["auth_header"].as_str().filter(|s| !s.trim().is_empty()) {
        req = req.header("authorization", auth);
    }
    let start = std::time::Instant::now();
    match req.body(bytes).send().await {
        Ok(r) => {
            let ms = start.elapsed().as_millis();
            let code = r.status().as_u16() as i64;
            let ok = r.status().is_success();
            if let Some(eng) = e {
                let err_msg = (!ok).then(|| format!("HTTP {code}"));
                let _ = db(eng).bot_record_wake_ring(
                    id,
                    as_role,
                    intent,
                    Some(code),
                    Some(ms as i64),
                    ok,
                    err_msg.as_deref(),
                );
            }
            if !ok {
                return Err(format!("wake HTTP {code}").into());
            }
            Ok(ms)
        }
        Err(err) => {
            let ms = start.elapsed().as_millis();
            if let Some(eng) = e {
                let _ = db(eng).bot_record_wake_ring(
                    id,
                    as_role,
                    intent,
                    None,
                    Some(ms as i64),
                    false,
                    Some(&err.to_string()),
                );
            }
            Err(err.into())
        }
    }
}

pub async fn send(v: &Value) -> Result<u128> {
    send_with_record(None, v).await
}

pub async fn run(e: Arc<Engine>) {
    let mut retry: HashMap<String, (i64, usize)> = HashMap::new();
    loop {
        let _ = tokio::time::timeout(Duration::from_secs(2), INBOX_NOTIFY.notified()).await;
        // 500ms 突发合并窗口，避免连续事件触发响铃风暴
        tokio::time::sleep(Duration::from_millis(500)).await;
        let wakes = db(&e).bot_wakes().unwrap_or_default();
        for w in wakes {
            let id = w["bot_id"].as_str().unwrap_or_default().to_string();
            if !is_configured(&id) {
                continue;
            }
            let (next, index) = retry.entry(id.clone()).or_insert((0, 0usize));
            if *next > now_ms() {
                continue;
            }
            if send_with_record(Some(&e), &w).await.is_ok() {
                let _ = db(&e).bot_woken(&w);
                *index = 0;
                *next = now_ms() + 1000;
            } else {
                *next = now_ms() + [2000, 5000, 15000, 60000, 300000][*index];
                *index = (*index + 1).min(4);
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

        // 3. 合法提交返回 200、落盘配置并原子消费票据
        let r_ok = client
            .post(&link)
            .json(&json!({
                "url": "http://127.0.0.1:8787/hook",
                "secret": "0123456789abcdef0123456789abcdef",
                "auth_header": "Bearer one-time-demo",
                "as_role": "ops",
                "allow_private": true
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r_ok.status(), StatusCode::OK);
        assert!(is_configured(&bot_id));
        let sum = summary(&bot_id).unwrap();
        assert_eq!(sum["url"], "http://127.0.0.1:8787/hook");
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
}
