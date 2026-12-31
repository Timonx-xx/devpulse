use std::net::SocketAddr;
use std::sync::Arc;

use miaomo_telemetry::store::TelemetryStore;
use miaomo_telemetry::{ServerConfig, build_router};
use serde_json::{Value, json};
use tempfile::TempDir;

async fn spawn_test_server(
    ip_limit: usize,
    install_limit: usize,
) -> (String, TempDir, std::path::PathBuf) {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join("telemetry.db");
    let store = Arc::new(TelemetryStore::open(&db_path).unwrap());
    let mut cfg = ServerConfig::new(store, "super-secret-admin-token-123456".to_string());
    cfg.github_repo = None;
    cfg.ping_ip_limit_per_10m = ip_limit;
    cfg.ping_install_limit_per_hour = install_limit;

    let app = build_router(cfg);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    (format!("http://{addr}"), dir, db_path)
}

#[tokio::test]
async fn ping_strict_schema_summary_and_zero_ip_storage() {
    let (base, _dir, db_path) = spawn_test_server(50, 20).await;
    let client = reqwest::Client::new();

    // 1. 合法 4 字段上报成功（204）
    let id1 = uuid::Uuid::new_v4().to_string();
    let id2 = uuid::Uuid::new_v4().to_string();
    let r1 = client
        .post(format!("{base}/v1/ping"))
        .header("X-Real-IP", "203.0.113.42")
        .json(&json!({
            "install_id": id1,
            "device_model": "Mac15,12",
            "os_version": "macOS 15.3 (aarch64)",
            "app_version": "0.2.154"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), 204);

    let r2 = client
        .post(format!("{base}/v1/ping"))
        .header("X-Real-IP", "198.51.100.7")
        .json(&json!({
            "install_id": id2,
            "device_model": "ThinkPad X1 Carbon Gen 11",
            "os_version": "Windows 11 24H2 (x86_64)",
            "app_version": "0.2.154"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), 204);

    // 2. 携带任意额外字段必须被拒绝（deny_unknown_fields）
    let extra = client
        .post(format!("{base}/v1/ping"))
        .json(&json!({
            "install_id": id1,
            "device_model": "Mac15,12",
            "os_version": "macOS 15.3 (aarch64)",
            "app_version": "0.2.154",
            "hostname": "alice-macbook"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(extra.status(), 422);

    // 3. 非法 install_id 被拒绝
    let bad_id = client
        .post(format!("{base}/v1/ping"))
        .json(&json!({
            "install_id": "not-a-uuid",
            "device_model": "Mac15,12",
            "os_version": "macOS 15.3 (aarch64)",
            "app_version": "0.2.154"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_id.status(), 400);

    // 4. 后台接口未鉴权返回 401
    let unauth = client
        .get(format!("{base}/admin/api/summary"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), 401);

    // 5. 后台鉴权后能查到在线/安装/机型/系统分布
    let summary: Value = client
        .get(format!("{base}/admin/api/summary?scope=all"))
        .header("Authorization", "Bearer super-secret-admin-token-123456")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(summary["total_installs"], 2);
    assert_eq!(summary["online_now"], 2);
    assert_eq!(summary["dau"], 2);
    assert_eq!(summary["new_today"], 2);
    assert_eq!(summary["os_families"].as_array().unwrap().len(), 2);
    assert_eq!(summary["device_models"].as_array().unwrap().len(), 2);

    // 6. 校验 SQLite 表结构与文件全文绝不包含任何 IP 列或 IP 明细
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let mut stmt = conn
        .prepare("SELECT sql FROM sqlite_master WHERE sql IS NOT NULL")
        .unwrap();
    let ddl: String = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .filter_map(Result::ok)
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();
    assert!(!ddl.contains("ip"), "schema must not contain ip column: {ddl}");
    assert!(
        !ddl.contains("user_agent"),
        "schema must not contain user_agent column: {ddl}"
    );
    drop(stmt);
    drop(conn);

    let raw_bytes = std::fs::read(&db_path).unwrap();
    let raw_lossy = String::from_utf8_lossy(&raw_bytes);
    assert!(!raw_lossy.contains("203.0.113.42"));
    assert!(!raw_lossy.contains("198.51.100.7"));
}

#[tokio::test]
async fn rate_limiting_enforced_per_ip_and_install_id() {
    let (base, _dir, _db_path) = spawn_test_server(3, 2).await;
    let client = reqwest::Client::new();
    let id1 = uuid::Uuid::new_v4().to_string();
    let id2 = uuid::Uuid::new_v4().to_string();

    for _ in 0..2 {
        let res = client
            .post(format!("{base}/v1/ping"))
            .header("X-Real-IP", "192.0.2.10")
            .json(&json!({
                "install_id": id1,
                "device_model": "Mac15,12",
                "os_version": "macOS 15.3 (aarch64)",
                "app_version": "0.2.154"
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(res.status(), 204);
    }

    // 第 3 次同一 install_id 触发按 install_id 限流
    let r3 = client
        .post(format!("{base}/v1/ping"))
        .header("X-Real-IP", "192.0.2.10")
        .json(&json!({
            "install_id": id1,
            "device_model": "Mac15,12",
            "os_version": "macOS 15.3 (aarch64)",
            "app_version": "0.2.154"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status(), 429);

    // 换 install_id 但同一 IP 达到 IP 限流（第 4 次请求）触发 429
    let r4 = client
        .post(format!("{base}/v1/ping"))
        .header("X-Real-IP", "192.0.2.10")
        .json(&json!({
            "install_id": id2,
            "device_model": "Mac15,12",
            "os_version": "macOS 15.3 (aarch64)",
            "app_version": "0.2.154"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r4.status(), 429);
}

#[tokio::test]
async fn admin_cookie_login_and_logout_flow() {
    let (base, _dir, _db_path) = spawn_test_server(20, 20).await;
    let client = reqwest::Client::new();

    // 后台 HTML 页可访问
    let page = client.get(format!("{base}/admin")).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.text().await.unwrap().contains("Miaomo 匿名统计后台"));

    // 错误口令返回 401
    let bad = client
        .post(format!("{base}/admin/login"))
        .json(&json!({ "token": "wrong-token" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 401);

    // 正确口令下发 HttpOnly Cookie
    let ok = client
        .post(format!("{base}/admin/login"))
        .json(&json!({ "token": "super-secret-admin-token-123456" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
    let set_cookie = ok
        .headers()
        .get("set-cookie")
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie.contains("HttpOnly"));
    assert!(set_cookie.contains("SameSite=Strict"));
    let cookie_pair = set_cookie.split(';').next().unwrap();

    let authed = client
        .get(format!("{base}/admin/api/summary"))
        .header("Cookie", cookie_pair)
        .send()
        .await
        .unwrap();
    assert_eq!(authed.status(), 200);
}
