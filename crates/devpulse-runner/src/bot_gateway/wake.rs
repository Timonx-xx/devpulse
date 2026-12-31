use super::*;
use hmac::{Hmac, Mac};
use sha2::Sha256;

/// 检查指定私人 Bot 是否已配置唤醒 Webhook（仅探测凭据存在性，不返回密钥内容）。
pub fn is_configured(bot_id: &str) -> bool {
    read_secret_compat(&format!("wake-{bot_id}"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&Zeroizing::new(raw)).ok())
        .is_some_and(|cfg| {
            cfg["url"].as_str().is_some_and(|u| !u.trim().is_empty())
                && cfg["secret"].as_str().is_some_and(|s| s.len() >= 32)
        })
}

pub(super) fn configure(e: &Engine, bot: &str, v: &Value) -> Result<Value> {
    let url = url::Url::parse(field(v, "url")?)?;
    if url.scheme() != "https"
        || url.port_or_known_default() != Some(443)
        || url.domain().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("https".into());
    }
    let secret = field(v, "secret")?;
    if secret.len() < 32 {
        return Err("secret".into());
    }
    db(e).bot_use_ticket(bot, field(v, "ticket")?)?;
    entry(&format!("wake-{bot}"))?.set_password(&Zeroizing::new(
        json!({"url":url.as_str(),"secret":secret}).to_string(),
    ))?;
    Ok(json!({"ok":true}))
}
pub async fn send(v: &Value) -> Result<u128> {
    let id = field(v, "bot_id")?;
    let cfg: Value = serde_json::from_str(&Zeroizing::new(
        read_secret_compat(&format!("wake-{id}"))?,
    ))?;
    let url = url::Url::parse(field(&cfg, "url")?)?;
    let domain = url.domain().ok_or("domain")?;
    let addr=tokio::net::lookup_host((domain,443)).await?.find(|a|matches!(a.ip(),IpAddr::V4(ip) if !ip.is_private()&&!ip.is_loopback()&&!ip.is_link_local()&&!ip.is_multicast()&&!ip.is_unspecified()&&ip.octets()[0]!=0&&ip.octets()[0]!=100)).ok_or("public host")?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .resolve(domain, addr)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()?;
    let mut body = v.clone();
    body["timestamp"] = json!(now_ms());
    let bytes = serde_json::to_vec(&body)?;
    let mut mac = Hmac::<Sha256>::new_from_slice(field(&cfg, "secret")?.as_bytes())?;
    mac.update(&bytes);
    let sig_hex = hex::encode(mac.finalize().into_bytes());
    let start = std::time::Instant::now();
    let r = client
        .post(url)
        .header("content-type", "application/json")
        .header("x-miaomo-signature", &sig_hex)
        .header("x-devpulse-signature", &sig_hex)
        .body(bytes)
        .send()
        .await?;
    if !r.status().is_success() {
        return Err("wake".into());
    }
    Ok(start.elapsed().as_millis())
}
pub async fn run(e: Arc<Engine>) {
    let mut retry = HashMap::new();
    loop {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let wakes = db(&e).bot_wakes().unwrap_or_default();
        for w in wakes {
            let id = w["bot_id"].to_string();
            let (next, index) = retry.entry(id).or_insert((0, 0usize));
            if *next > now_ms() {
                continue;
            }
            if send(&w).await.is_ok() {
                let _ = db(&e).bot_woken(&w);
                *index = 0;
                *next = now_ms() + 1000;
            } else {
                *next = now_ms() + [2000, 5000, 15000, 60000][*index];
                *index = (*index + 1).min(3);
            }
        }
    }
}
