//! 远程 MCP、设备互管与手机签批的端到端测试：真实 HTTP + 模拟桌面端。
use super::*;
use base64::Engine as _;
use devpulse_core::bot::{Frame, Identity};
use devpulse_core::phone;

struct Env {
    hub: Hub,
    base: String,
    http: reqwest::Client,
    token: String,
    _dir: tempfile::TempDir,
}

async fn start() -> Env {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::open(&dir.path().join("hub.db")).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let served = hub.clone();
    tokio::spawn(async move { axum::serve(listener, app(served)).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let token = {
        let db = hub.db();
        db.execute("INSERT INTO users(id,username,display_name,password_hash,role,created_at) VALUES('u1','owner','主人','x','admin',0)", []).unwrap();
        hub.issue_token(&db, "u1", None).unwrap()
    };
    Env { hub, base, http, token, _dir: dir }
}

impl Env {
    async fn bridge(&self, op: &str, body: Value) -> (u16, Value) {
        let r = self.http.post(format!("{}/api/bot/v2/bridge/{op}", self.base)).bearer_auth(&self.token).json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }
    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = self.http.post(format!("{}{path}", self.base)).json(&body).send().await.unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or_default())
    }
    async fn form(&self, path: &str, body: &[(&str, &str)]) -> reqwest::Response {
        let mut u = reqwest::Url::parse("http://x/").unwrap();
        u.query_pairs_mut().extend_pairs(body);
        self.http
            .post(format!("{}{path}", self.base))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(u.query().unwrap_or_default().to_string())
            .send()
            .await
            .unwrap()
    }
    async fn upsert(&self, name: &str, key: &str) {
        assert_eq!(self.bridge("device/upsert", json!({"device_id": name, "device_slug": name, "device_pub_key": key, "os": "macos"})).await.0, 200);
    }
}

#[tokio::test]
async fn remote_mcp_connects_with_pkce_and_dispatches_through_granted_device_only() {
    let t = start().await;
    let desk = Identity::generate().unwrap();
    t.upsert("mac", &desk.public()).await;
    let (_, made) = t.bridge("mcp/create", json!({"name": "Claude", "device_id": "mac", "device_pub_key": desk.public()})).await;
    let (bot, peer) = (made["bot"].as_str().unwrap().to_string(), made["bot_pub_key"].as_str().unwrap().to_string());
    let stored: String = t.hub.db().query_row("SELECT identity_enc FROM hub_mcp_connectors", [], |r| r.get(0)).unwrap();
    assert!(!stored.contains("exchange"));

    // 未授权请求给出资源元数据
    let r = t.http.post(format!("{}/mcp", t.base)).json(&json!({})).send().await.unwrap();
    assert!(r.status() == 401 && r.headers()["www-authenticate"].to_str().unwrap().contains("/.well-known/oauth-protected-resource"));
    let meta: Value = t.http.get(format!("{}/.well-known/oauth-authorization-server", t.base)).send().await.unwrap().json().await.unwrap();
    assert_eq!(meta["code_challenge_methods_supported"], json!(["S256"]));

    let cb = "https://claude.ai/api/mcp/auth_callback";
    for bad in ["http://evil.test/cb", "javascript:alert(1)", "https://a.test/#x"] {
        assert_eq!(t.post("/oauth/register", json!({"redirect_uris": [bad]})).await.0, 400);
    }
    let (_, client) = t.post("/oauth/register", json!({"client_name": "<b>Claude</b>", "redirect_uris": [cb]})).await;
    let cid = client["client_id"].as_str().unwrap().to_string();
    let verifier = "v".repeat(50);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let query = |redirect: &str, code: &str| {
        vec![
            ("response_type", "code".to_string()), ("client_id", cid.clone()), ("redirect_uri", redirect.to_string()),
            ("code_challenge", challenge.clone()), ("code_challenge_method", "S256".into()), ("state", "s&1".into()), ("connect_code", code.to_string()),
        ]
    };
    let submit = |q: Vec<(&'static str, String)>| {
        let t = &t;
        async move { t.form("/oauth/authorize", &q.iter().map(|(k, v)| (*k, v.as_str())).collect::<Vec<_>>()).await }
    };
    let mut u = reqwest::Url::parse(&format!("{}/oauth/authorize", t.base)).unwrap();
    u.query_pairs_mut().extend_pairs(query(cb, ""));
    let html = t.http.get(u).send().await.unwrap().text().await.unwrap();
    assert!(html.contains("&lt;b&gt;Claude") && !html.contains("<b>Claude"));
    assert_eq!(submit(query(cb, "wrong")).await.status(), 403);
    let connect = t.bridge("mcp/code", json!({"bot": bot})).await.1["code"].as_str().unwrap().to_string();
    // 回调被篡改时不跳转，也不消耗连接码
    let r = submit(query("https://evil.test/cb", &connect)).await;
    assert!(r.status() == 400 && r.headers().get("location").is_none());
    let r = submit(query(cb, &connect)).await;
    assert_eq!(r.status(), 303);
    let loc = reqwest::Url::parse(r.headers()["location"].to_str().unwrap()).unwrap();
    let got: std::collections::HashMap<_, _> = loc.query_pairs().into_owned().collect();
    assert!(loc.as_str().starts_with(cb) && got["state"] == "s&1" && got["iss"] == t.base);
    assert_eq!(submit(query(cb, &connect)).await.status(), 403, "连接码只能用一次");

    let code = got["code"].clone();
    let exchange = |v: String, code: String| {
        let (t, cid) = (&t, cid.clone());
        async move { t.form("/oauth/token", &[("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", cb), ("client_id", &cid), ("code_verifier", &v)]).await }
    };
    let tok: Value = exchange(verifier.clone(), code.clone()).await.json().await.unwrap();
    assert_eq!(exchange(verifier.clone(), code).await.status(), 400, "授权码只能用一次");
    let refresh = tok["refresh_token"].as_str().unwrap().to_string();
    let renew = || async { t.form("/oauth/token", &[("grant_type", "refresh_token"), ("refresh_token", &refresh), ("client_id", &cid)]).await };
    let next: Value = renew().await.json().await.unwrap();
    assert_eq!(renew().await.status(), 400, "刷新令牌轮换后旧的失效");
    let access = next["access_token"].as_str().unwrap().to_string();

    let rpc = |method: &str, params: Value| {
        let req = t.http.post(format!("{}/mcp", t.base)).bearer_auth(&access).json(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
        async move { req.send().await.unwrap().json::<Value>().await.unwrap() }
    };
    assert_eq!(rpc("initialize", json!({"protocolVersion": "2025-06-18"})).await["result"]["protocolVersion"], "2025-06-18");
    let names = rpc("tools/list", json!({})).await["result"]["tools"].to_string();
    assert!(names.contains("start_task") && names.contains("\"title\"") && !names.contains("approve"));
    let start = json!({"name": "start_task", "arguments": {"project": "demo", "title": "独立任务标题", "text": "修复"}});
    assert!(rpc("tools/call", start.clone()).await["result"]["content"][0]["text"].as_str().unwrap().contains("还没有电脑授权"));

    let catalog = desk.seal_v2(&bot, "mac", &peer, "catalog", &json!({"projects": [{"id": "p", "name": "demo", "remote": true}, {"id": "q", "name": "secret", "remote": false}], "agents": ["codex"]})).unwrap();
    assert_eq!(t.bridge("bot/grant", json!({"bot": bot, "device_id": "mac", "device_slug": "mac", "device_pub_key": desk.public(), "sealed_catalog": catalog})).await.0, 200);
    let listed = rpc("tools/call", json!({"name": "list_devices", "arguments": {}})).await["result"]["content"][0]["text"].to_string();
    assert!(listed.contains("demo") && !listed.contains("secret"));

    // 模拟桌面端取信并答复
    let desktop = async {
        for _ in 0..100 {
            let (_, mail) = t.bridge("mail/pull", json!({"bot": bot, "device_id": "mac"})).await;
            if let Some(item) = mail["items"].as_array().and_then(|a| a.first()) {
                let raw = if item["frame"].is_object() { &item["frame"] } else { &item["e2ee_frame"] };
                let f: Frame = serde_json::from_value(raw.clone()).unwrap();
                let req = desk.open_v2(&f, "mac", &peer, 60_000).unwrap();
                assert_eq!(
                    (req["action"].as_str(), req["project"].as_str(), req["title"].as_str()),
                    (Some("owner/start"), Some("demo"), Some("独立任务标题"))
                );
                let reply = desk.seal_v2(&bot, "mac", &peer, "reply", &json!({"request": f.id, "result": {"task_id": "t1"}})).unwrap();
                assert_eq!(t.bridge("mail/push", json!({"bot": bot, "device_id": "mac", "frame": reply})).await.0, 200);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        panic!("桌面端没有收到请求");
    };
    let (out, ()) = tokio::join!(rpc("tools/call", start.clone()), desktop);
    assert!(out["result"]["isError"] == false && out.to_string().contains("t1"), "{out}");

    let (_, bots) = t.bridge("bot/list", json!({})).await;
    assert_eq!(bots["bots"][0]["hosted"], true);
    t.bridge("mcp/enable", json!({"bot": bot, "enabled": false})).await;
    let r = t.http.post(format!("{}/mcp", t.base)).bearer_auth(&access).json(&json!({})).send().await.unwrap();
    assert_eq!(r.status(), 401, "停用后立即失效");
    assert_eq!(t.bridge("bot/revoke", json!({"bot": bot})).await.0, 200);
    let left: i64 = t.hub.db().query_row("SELECT count(*) FROM hub_mcp_connectors", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn relay_only_serves_own_devices_and_phone_requests_need_valid_signatures() {
    use p256::ecdsa::{Signature, SigningKey, signature::Signer};
    let t = start().await;
    let (a, b, x) = (Identity::generate().unwrap(), Identity::generate().unwrap(), Identity::generate().unwrap());
    t.upsert("mac", &a.public()).await;
    t.upsert("pc", &b.public()).await;
    assert_eq!(t.bridge("device/list", json!({})).await.1["devices"].as_array().unwrap().len(), 2);

    let send = |from: &Identity, to: &str| {
        let f = from.seal_v2("device", to, &b.public(), "device/rpc", &json!({"action": "status"})).unwrap();
        json!({"device_id": to, "frame": f})
    };
    assert_eq!(t.bridge("rpc/send", send(&x, "pc")).await.0, 400, "未登记设备不能发送");
    assert_eq!(t.bridge("rpc/send", send(&a, "mac")).await.0, 400, "收件人与目标设备不符");
    let wait = t.bridge("relay/pull", json!({"device_id": "pc", "wait_ms": 5000}));
    let push = async {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        t.bridge("rpc/send", send(&a, "pc")).await
    };
    let ((_, got), (code, _)) = tokio::join!(wait, push);
    assert!(code == 200 && got["items"].as_array().unwrap().len() == 1);
    assert!(t.bridge("relay/pull", json!({"device_id": "pc"})).await.1["items"].as_array().unwrap().is_empty());

    let html = t.http.get(format!("{}/phone", t.base)).send().await.unwrap();
    assert!(html.headers()["content-security-policy"].to_str().unwrap().contains("connect-src 'self'"));
    let desk = phone::generate_secret().unwrap();
    let (sign, seal) = (phone::generate_secret().unwrap(), phone::generate_secret().unwrap());
    let (sk, xk) = (phone::public_of(&sign).unwrap(), phone::public_of(&seal).unwrap());
    let signer = SigningKey::from_slice(&hex::decode(sign.as_str()).unwrap()).unwrap();
    let sig = |m: String| { let s: Signature = signer.sign(m.as_bytes()); hex::encode(s.to_bytes()) };
    let pair = "ab".repeat(16);
    let claim = json!({"pair": pair, "sign_key": sk, "seal_key": xk, "name": "iPhone", "mac": phone::pair_mac("k", &sk, &xk, "iPhone")});
    assert_eq!(t.post("/api/phone/claim", claim.clone()).await.0, 404);
    assert_eq!(t.bridge("phone/offer", json!({"pair": pair, "device_id": "mac"})).await.0, 200);
    assert_eq!(t.post("/api/phone/claim", claim.clone()).await.0, 200);
    assert_eq!(t.post("/api/phone/claim", claim).await.0, 404, "二维码只能用一次");
    let (_, got) = t.bridge("relay/pull", json!({"device_id": "mac"})).await;
    assert_eq!(got["items"][0]["kind"], "claim");

    let id = phone::phone_id(&sk);
    let now = now_ms();
    let pull = json!({"phone": id, "sent": now, "sig": sig(phone::pull_message(&id, now))});
    assert_eq!(t.post("/api/phone/pull", pull.clone()).await.0, 404);
    let sealed = phone::seal(&desk, &xk, &format!("mac/{id}"), "{\"items\":[]}").unwrap();
    assert_eq!(t.bridge("phone/publish", json!({"device_id": "mac", "sign_key": sk, "sealed": sealed})).await.0, 200);
    let (_, got) = t.post("/api/phone/pull", pull).await;
    assert_eq!(phone::open(&seal, &phone::public_of(&desk).unwrap(), &format!("mac/{id}"), got["sealed"].as_str().unwrap()).unwrap(), "{\"items\":[]}");
    assert_eq!(t.post("/api/phone/pull", json!({"phone": id, "sent": now + 1, "sig": sig(phone::pull_message(&id, now))})).await.0, 403);
    let old = now - 600_000;
    assert_eq!(t.post("/api/phone/pull", json!({"phone": id, "sent": old, "sig": sig(phone::pull_message(&id, old))})).await.0, 400);

    let digest = "cd".repeat(32);
    let good = sig(phone::decision_message("mac", "i1", &digest, "accept", now));
    let decide = |d: &str| json!({"phone": id, "item": "i1", "digest": digest, "decision": d, "sent": now, "sig": good});
    assert_eq!(t.post("/api/phone/decide", decide("decline")).await.0, 403, "改动决定后签名失效");
    assert_eq!(t.post("/api/phone/decide", decide("accept")).await.0, 200);
    assert_eq!(t.bridge("relay/pull", json!({"device_id": "mac"})).await.1["items"][0]["decision"], "accept");
    t.bridge("phone/revoke", json!({"phone": id})).await;
    assert_eq!(t.post("/api/phone/decide", decide("accept")).await.0, 404);
}

#[tokio::test]
async fn wake_update_keeps_hub_authorization_and_actually_sends_it() {
    let t = start().await;
    let bot = devpulse_core::ids::new_id();
    let key = Identity::generate().unwrap().public();
    t.hub.db().execute(
        "INSERT INTO hub_account_bots(id,owner_user_id,creator_device_id,creator_device_pub,bot_pub_key,expires,token_hash,confirmed,created_at) VALUES(?1,'u1','d','p',?2,0,'x',1,0)",
        rusqlite::params![bot, key],
    ).unwrap();
    // 接收端：只认正确 token，返回 202
    let sink = axum::Router::new().route("/wake", axum::routing::post(|h: axum::http::HeaderMap| async move {
        if h.get("authorization").is_some_and(|v| v == "Bearer good-token") { StatusCode::ACCEPTED } else { StatusCode::UNAUTHORIZED }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/wake", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, sink).await.unwrap() });
    let test = |role: &'static str| { let (t, bot) = (&t, bot.clone()); async move { t.bridge("wake/test", json!({"bot": bot, "as_role": role})).await.1 } };

    // 在 Hub 一次性网页填写裸 token
    let (_, k) = t.bridge("wake/ticket", json!({"bot": bot})).await;
    let (code, _) = t.post(&format!("/wake/{}", k["ticket"].as_str().unwrap()), json!({"url": url, "auth_header": "good-token", "allow_private": true})).await;
    assert_eq!(code, 200);
    assert_eq!(test("").await["status_code"], 202);

    // 直接 POST 一次性链接时用 authorization 字段名，同样保存并随唤醒发出
    let (_, k) = t.bridge("wake/ticket", json!({"bot": bot})).await;
    let link = format!("/wake/{}", k["ticket"].as_str().unwrap());
    // 类型不对返回 400，且不消耗链接
    assert_eq!(t.post(&link, json!({"url": url, "authorization": {"token": "x"}, "allow_private": true})).await.0, 400);
    let (code, r) = t.post(&link, json!({"url": url, "authorization": "Bearer good-token"})).await;
    assert_eq!((code, &r["has_auth_header"]), (200, &json!(true)));
    assert_eq!(test("").await["status_code"], 202);

    // 桌面端改角色并沿用鉴权与密钥
    let (code, r) = t.bridge("wake/update", json!({"bot": bot, "prev_role": "", "as_role": "ops", "url": url, "keep_auth": true, "allow_private": true})).await;
    assert_eq!((code, &r["has_auth_header"]), (200, &json!(true)));
    assert_eq!(test("ops").await["status_code"], 202);
    // 只有一条带角色的配置时，无角色的信件也能唤醒
    assert_eq!(test("").await["status_code"], 202);
    assert_eq!(t.bridge("wake/list", json!({"bot": bot})).await.1["wakes"].as_array().unwrap().len(), 1);

    // 明确清除后不再携带，并说明原因
    t.bridge("wake/update", json!({"bot": bot, "prev_role": "ops", "as_role": "ops", "url": url, "keep_auth": false, "allow_private": true})).await;
    let r = test("ops").await;
    assert_eq!(r["status_code"], 401);
    assert!(r["error"].as_str().unwrap().contains("未配置 Authorization"));
    // 密文损坏时报错而不是静默发出无鉴权请求
    t.hub.db().execute("UPDATE hub_bot_wakes SET auth_header_enc='broken'", []).unwrap();
    let r = test("ops").await;
    assert!(r["status_code"].is_null() && r["error"].as_str().unwrap().contains("解密失败"), "{r}");
}

async fn drain(h: &Hub) {
    let due = kernel::due_wakes(&h.db());
    for w in due {
        kernel::deliver(h.clone(), w).await;
    }
}

#[tokio::test]
async fn wake_link_tries_first_keeps_one_config_and_retries_with_history() {
    use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
    let t = start().await;
    let (bot, other) = (devpulse_core::ids::new_id(), devpulse_core::ids::new_id());
    for id in [&bot, &other] {
        t.hub.db().execute(
            "INSERT INTO hub_account_bots(id,owner_user_id,creator_device_id,creator_device_pub,bot_pub_key,bot_name,expires,confirmed,created_at) VALUES(?1,'u1','d','p',?2,'Muse',0,1,0)",
            rusqlite::params![id, Identity::generate().unwrap().public()],
        ).unwrap();
    }
    let (up, hits) = (Arc::new(AtomicBool::new(true)), Arc::new(AtomicI64::new(0)));
    let (u, n) = (up.clone(), hits.clone());
    let sink = axum::Router::new().route("/wake", axum::routing::post(move |h: axum::http::HeaderMap, Json(b): Json<Value>| {
        let (u, n) = (u.clone(), n.clone());
        async move {
            n.fetch_add(1, Ordering::SeqCst);
            assert!(b["text"].is_string() && b["wake_id"].is_string() && b["waiting_count"] == b["pending_count"]);
            if !u.load(Ordering::SeqCst) { return StatusCode::SERVICE_UNAVAILABLE; }
            if h.get("authorization").is_some_and(|v| v == "Bearer good-token") { StatusCode::OK } else { StatusCode::UNAUTHORIZED }
        }
    }));
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/wake", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, sink).await.unwrap() });
    let list = || async { t.bridge("wake/list", json!({"bot": bot})).await.1 };

    // 旧版按角色留下的第二份配置
    t.bridge("wake/set", json!({"bot": bot, "as_role": "old", "url": url, "secret": "0123456789abcdef", "allow_private": true})).await;
    let (_, k) = t.bridge("wake/ticket", json!({"bot": bot})).await;
    let link = format!("/wake/{}", k["ticket"].as_str().unwrap());
    // 试响失败：原配置不变，链接可再用
    let (code, r) = t.post(&link, json!({"url": url, "key": "bad-token"})).await;
    assert_eq!((code, &r["tested"]), (422, &json!(false)));
    assert_eq!(list().await["wakes"][0]["as_role"], "old");
    // 粘贴整段内容也能拆出地址与鉴权；保存后只剩一份
    let (code, r) = t.post(&link, json!({"url": format!("curl -X POST '{url}' -H 'Authorization: Bearer good-token'")})).await;
    assert_eq!((code, &r["has_auth_header"], &r["url"]), (200, &json!(true), &json!(url)));
    assert_eq!(t.post(&link, json!({"url": url})).await.0, 410);
    let v = list().await;
    assert_eq!((v["wakes"].as_array().unwrap().len(), &v["shared"]), (1, &json!(true)));
    assert_eq!(t.bridge("wake/test", json!({"bot": bot, "as_role": "old"})).await.1["ok"], true);

    // 对方不可用时退避重试，恢复后送达
    up.store(false, Ordering::SeqCst);
    let ring = || t.hub.db().execute("INSERT OR REPLACE INTO wake_tickets VALUES(?1,'mesh','',1,0,'w1')", [&bot]).unwrap();
    ring();
    let left = |sql: &str| t.hub.db().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
    drain(&t.hub).await;
    assert_eq!(left("SELECT failed FROM hub_wake_retries WHERE ticket='w1'"), 1);
    assert!(kernel::due_wakes(&t.hub.db()).is_empty(), "退避期内不重发");
    t.hub.db().execute("UPDATE hub_wake_retries SET next_at=0", []).unwrap();
    up.store(true, Ordering::SeqCst);
    drain(&t.hub).await;
    assert_eq!(left("SELECT (SELECT count(*) FROM wake_tickets)+(SELECT count(*) FROM hub_wake_retries)"), 0);
    let h = list().await["history"].clone();
    assert_eq!((&h[0]["ok"], &h[1]["ok"], &h[1]["status_code"]), (&json!(1), &json!(0), &json!(503)));

    // 重试用尽后停止并提醒主人
    up.store(false, Ordering::SeqCst);
    ring();
    t.hub.db().execute("INSERT INTO hub_wake_retries VALUES('w1',9,0)", []).unwrap();
    drain(&t.hub).await;
    assert_eq!(left("SELECT count(*) FROM wake_tickets"), 0);
    assert_eq!(left("SELECT count(*) FROM events WHERE user_id='u1' AND kind='bot_wake_failed'"), 1);
    // 没配地址的 Bot 直接出队，不重试也不打扰
    let before = hits.load(Ordering::SeqCst);
    t.hub.db().execute("INSERT INTO wake_tickets VALUES(?1,'mesh','',1,0,'w2')", [&other]).unwrap();
    drain(&t.hub).await;
    assert_eq!((left("SELECT count(*) FROM wake_tickets"), hits.load(Ordering::SeqCst)), (0, before));

    // 改名：列表立即可见，不能改别人的或改成空
    assert_eq!(t.bridge("bot/rename", json!({"bot": bot, "bot_name": " 小缪 "})).await.1["bot_name"], "小缪");
    assert!(t.bridge("bot/list", json!({})).await.1["bots"].as_array().unwrap().iter().any(|b| b["bot_name"] == "小缪"));
    assert_eq!(t.bridge("bot/rename", json!({"bot": bot, "bot_name": " "})).await.0, 400);
    assert_eq!(t.bridge("bot/rename", json!({"bot": devpulse_core::ids::new_id(), "bot_name": "x"})).await.0, 404);
}

#[tokio::test]
async fn members_can_bind_private_bots_but_mcp_requires_admin() {
    let t = start().await;
    let key = Identity::generate().unwrap().public();
    let hash = || devpulse_core::bot::hash(&devpulse_core::ids::new_id());
    let v2 = || json!({"bot": devpulse_core::ids::new_id(), "device_id": "mac", "device_pub_key": key, "ticket_hash": hash()});
    let mcp = || json!({"name": "Claude", "device_id": "mac", "device_pub_key": key});
    let v1 = || async {
        let body = json!({"bot": devpulse_core::ids::new_id(), "owner_key": key, "ticket_hash": hash()});
        t.http.post(format!("{}/api/bot/v1/bridge/register", t.base)).bearer_auth(&t.token).json(&body).send().await.unwrap().status().as_u16()
    };
    assert_eq!((t.bridge("bot/register", v2()).await.0, t.bridge("mcp/create", mcp()).await.0, v1().await), (200, 200, 200));
    t.hub.db().execute("UPDATE users SET role='member'", []).unwrap();
    let (code, body) = t.bridge("bot/register", v2()).await;
    assert_eq!(code,200,"{body}");
    assert_eq!((t.bridge("mcp/create", mcp()).await.0, v1().await), (403, 200));
    // 已有的 Bot 仍可查看
    assert_eq!(t.bridge("bot/list", json!({})).await.0, 200);
}
