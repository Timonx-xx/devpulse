use super::*;
use devpulse_core::bot::hmac_sha256_hex;
use devpulse_core::ids::new_id;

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

/// 由主人在桌面端直接图形化配置 Wake 2.0（支持本机/LAN/Tailscale 显式开关与可选 Authorization 头）。
pub fn configure_direct(
    bot: &str,
    url_raw: &str,
    secret: &str,
    auth_header: Option<&str>,
    allow_private: bool,
    as_role: Option<&str>,
) -> std::result::Result<(), String> {
    let url = validate_url(url_raw, allow_private).map_err(|_| {
        if allow_private {
            "唤醒地址格式无效（支持 http/https 与自定义端口）".to_string()
        } else {
            "公网唤醒需使用 HTTPS 域名；若目标为本机或局域网/Tailscale，请勾选允许内网唤醒".to_string()
        }
    })?;
    if secret.len() < 16 {
        return Err("签名密钥至少需要 16 个字符".into());
    }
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
}
