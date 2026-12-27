//! 沙箱 Hub 进程管理器（启动真实 `devpulse-hub` 二进制 + 独立 SQLite WAL 临时目录 + 停启/强杀重启 + 自动清理）。

#![allow(dead_code)]

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use axum::http::StatusCode;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use tempfile::TempDir;

pub struct SandboxHub {
    _temp_dir: TempDir,
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub listen_addr: SocketAddr,
    pub base_url: String,
    feishu_open_base: String,
    child: Option<Child>,
    http: reqwest::Client,
}

impl Drop for SandboxHub {
    fn drop(&mut self) {
        self.kill_process();
        // TempDir 在此处自动删除全部 hub-data（hub.db / -wal / -shm / .hub-secret.key / objects）
    }
}

impl SandboxHub {
    pub async fn start(feishu_open_base: &str) -> Self {
        let temp_dir = tempfile::Builder::new()
            .prefix("dp-e2e-hub-")
            .tempdir()
            .expect("create sandbox hub temp dir");
        let data_dir = temp_dir.path().join("hub-data");
        std::fs::create_dir_all(&data_dir).expect("create sandbox hub-data dir");
        let db_path = data_dir.join("hub.db");

        let listen_addr = pick_ephemeral_addr();
        let base_url = format!("http://{listen_addr}");
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("sandbox hub http client");

        let mut hub = Self {
            _temp_dir: temp_dir,
            data_dir,
            db_path,
            listen_addr,
            base_url,
            feishu_open_base: feishu_open_base.to_string(),
            child: None,
            http,
        };
        hub.spawn_process().await;
        hub
    }

    async fn spawn_process(&mut self) {
        let bin = resolve_hub_binary();
        let child = Command::new(bin)
            .arg("--listen")
            .arg(self.listen_addr.to_string())
            .arg("--data")
            .arg(&self.data_dir)
            .env("DEVPULSE_FEISHU_OPEN_BASE", &self.feishu_open_base)
            .env("DEVPULSE_FEISHU_OUTBOX_TICK_MS", "80")
            .env("DEVPULSE_FEISHU_OUTBOX_BACKOFF_MS", "120,250,500")
            .env("DEVPULSE_FEISHU_OUTBOX_LEASE_MS", "350")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn sandbox devpulse-hub binary");
        self.child = Some(child);
        self.wait_healthy(Duration::from_secs(30)).await;
    }

    async fn wait_healthy(&mut self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(child) = self.child.as_mut()
                && let Ok(Some(status)) = child.try_wait()
            {
                let mut err_buf = String::new();
                if let Some(mut se) = child.stderr.take() {
                    use std::io::Read;
                    let _ = se.read_to_string(&mut err_buf);
                }
                panic!("沙箱 devpulse-hub 启动即退出（status={status}）：{err_buf}");
            }
            if let Ok(resp) = self
                .http
                .get(format!("{}/api/health", self.base_url))
                .send()
                .await
                && resp.status().is_success()
            {
                return;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "等待沙箱 devpulse-hub 健康检查超时（{}）",
                self.base_url
            );
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    }

    /// 立即强杀沙箱 Hub 进程（模拟进程崩溃/机器重启，保留磁盘 `--data` 目录）。
    pub fn kill_process(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }

    /// 在同一 `--data` 目录上重启沙箱 Hub 进程，验证 SQLite WAL 持久化、长连接重连与 Outbox 续传。
    pub async fn restart(&mut self) {
        self.kill_process();
        tokio::time::sleep(Duration::from_millis(80)).await;
        self.spawn_process().await;
    }

    /// 以只读模式打开沙箱 Hub 的 SQLite 文件，用于断言内部表不变量（如 Outbox 已清空、旧令牌全消费）。
    pub fn open_readonly_db(&self) -> Connection {
        let conn = Connection::open_with_flags(
            &self.db_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .expect("open sandbox hub.db read-only");
        let _ = conn.pragma_update(None, "query_only", "ON");
        let _ = conn.pragma_update(None, "busy_timeout", 5000);
        conn
    }

    /// 把沙箱库里该项目胶囊的创建时间整体拨早，用于验证时间窗口而无需真实等待。
    pub fn backdate_capsules(&self, project_id: &str, ms: i64) {
        let conn = Connection::open(&self.db_path).expect("open sandbox hub.db");
        conn.pragma_update(None, "busy_timeout", 5000).expect("busy_timeout");
        conn.execute(
            "UPDATE capsules SET created_at=created_at-?1 WHERE project_id=?2",
            rusqlite::params![ms, project_id],
        )
        .expect("backdate capsules");
    }

    pub async fn call_json(
        &self,
        method: &str,
        uri: &str,
        token: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let m = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
        let mut req = self.http.request(m, format!("{}{}", self.base_url, uri));
        if let Some(t) = token {
            req = req.bearer_auth(t);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req
            .send()
            .await
            .unwrap_or_else(|e| panic!("请求沙箱 Hub {method} {uri} 失败：{e}"));
        let status = StatusCode::from_u16(resp.status().as_u16()).unwrap();
        let val = resp.json::<Value>().await.unwrap_or_else(|_| json!({}));
        (status, val)
    }

    pub async fn setup(&self, username: &str, display_name: &str, password: &str, team_name: &str) -> (String, String) {
        let (st, v) = self
            .call_json(
                "POST",
                "/api/setup",
                None,
                Some(json!({
                    "username": username,
                    "display_name": display_name,
                    "password": password,
                    "team_name": team_name
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "setup failed: {v}");
        (
            v["token"].as_str().unwrap().to_string(),
            v["user"]["id"].as_str().unwrap().to_string(),
        )
    }

    pub async fn create_invite(&self, admin_token: &str, role: &str, max_uses: i64) -> String {
        let (st, v) = self
            .call_json(
                "POST",
                "/api/invites",
                Some(admin_token),
                Some(json!({"role": role, "max_uses": max_uses, "ttl_hours": 24})),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "create_invite failed: {v}");
        v["invite"]["code"].as_str().unwrap().to_string()
    }

    pub async fn register(
        &self,
        invite_code: &str,
        username: &str,
        display_name: &str,
        password: &str,
    ) -> (String, String) {
        let (st, v) = self
            .call_json(
                "POST",
                "/api/register",
                None,
                Some(json!({
                    "invite_code": invite_code,
                    "username": username,
                    "display_name": display_name,
                    "password": password
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "register {username} failed: {v}");
        (
            v["token"].as_str().unwrap().to_string(),
            v["user"]["id"].as_str().unwrap().to_string(),
        )
    }

    pub async fn create_project(
        &self,
        admin_token: &str,
        slug: &str,
        name: &str,
        visibility: &str,
    ) -> String {
        let (st, v) = self
            .call_json(
                "POST",
                "/api/projects",
                Some(admin_token),
                Some(json!({
                    "slug": slug,
                    "name": name,
                    "visibility": visibility
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "create_project {slug} failed: {v}");
        v["project"]["id"].as_str().unwrap().to_string()
    }

    pub async fn add_project_member(
        &self,
        admin_token: &str,
        project_id: &str,
        user_id: &str,
        role: &str,
    ) {
        let (st, v) = self
            .call_json(
                "POST",
                &format!("/api/projects/{project_id}/members"),
                Some(admin_token),
                Some(json!({"user_id": user_id, "role": role})),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "add_project_member failed: {v}");
    }

    pub async fn remove_project_member(&self, admin_token: &str, project_id: &str, user_id: &str) {
        let (st, v) = self
            .call_json(
                "DELETE",
                &format!("/api/projects/{project_id}/members/{user_id}"),
                Some(admin_token),
                None,
            )
            .await;
        assert_eq!(st, StatusCode::OK, "remove_project_member failed: {v}");
    }

    pub async fn update_member(&self, admin_token: &str, user_id: &str, body: Value) {
        let (st, v) = self
            .call_json(
                "POST",
                &format!("/api/members/{user_id}"),
                Some(admin_token),
                Some(body),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "update_member failed: {v}");
    }

    pub async fn save_feishu_config(
        &self,
        admin_token: &str,
        app_id: &str,
        app_secret: &str,
        ws_enabled: bool,
    ) {
        let (st, v) = self
            .call_json(
                "PUT",
                "/api/feishu/config",
                Some(admin_token),
                Some(json!({
                    "app_id": app_id,
                    "app_secret": app_secret,
                    "ws_enabled": ws_enabled,
                    "brand": "feishu"
                })),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "save_feishu_config failed: {v}");
    }

    pub async fn pair_start(&self, user_token: &str) -> String {
        let (st, v) = self
            .call_json("POST", "/api/feishu/binding/pair/start", Some(user_token), None)
            .await;
        assert_eq!(st, StatusCode::OK, "pair_start failed: {v}");
        v["code"].as_str().unwrap().to_string()
    }

    pub async fn create_bitable_binding(
        &self,
        admin_token: &str,
        project_id: &str,
        app_token: &str,
        table_id: &str,
        title: &str,
        intake_form_url: Option<&str>,
    ) -> String {
        let doc_url = format!("https://sandbox.feishu.cn/base/{app_token}?table={table_id}");
        let mut body = json!({
            "doc_url": doc_url,
            "kind": "buglist",
            "title": title,
            "writeback_enabled": true,
            "poll_enabled": false
        });
        if let Some(form) = intake_form_url {
            body["intake_form_url"] = json!(form);
        }
        let (st, v) = self
            .call_json(
                "POST",
                &format!("/api/projects/{project_id}/feishu-bindings"),
                Some(admin_token),
                Some(body),
            )
            .await;
        assert_eq!(st, StatusCode::OK, "create_bitable_binding failed: {v}");
        v["binding"]["id"].as_str().unwrap().to_string()
    }

    pub async fn bot_status(&self, token: &str) -> Value {
        let (st, v) = self
            .call_json("GET", "/api/feishu/bot/status", Some(token), None)
            .await;
        assert_eq!(st, StatusCode::OK, "bot_status failed: {v}");
        v
    }

    pub async fn list_capsules(&self, token: &str, box_name: &str, project_id: Option<&str>) -> Value {
        let mut uri = format!("/api/capsules?box={box_name}");
        if let Some(pid) = project_id {
            uri.push_str(&format!("&project_id={pid}"));
        }
        let (st, v) = self.call_json("GET", &uri, Some(token), None).await;
        assert_eq!(st, StatusCode::OK, "list_capsules failed: {v}");
        v
    }

    pub async fn get_capsule(&self, token: &str, capsule_id: &str) -> (StatusCode, Value) {
        self.call_json("GET", &format!("/api/capsules/{capsule_id}"), Some(token), None)
            .await
    }

    pub async fn claim_capsule(&self, token: &str, capsule_id: &str) -> (StatusCode, Value) {
        self.call_json(
            "POST",
            &format!("/api/capsules/{capsule_id}/claim"),
            Some(token),
            None,
        )
        .await
    }

    pub async fn release_capsule(&self, token: &str, capsule_id: &str) -> (StatusCode, Value) {
        self.call_json(
            "POST",
            &format!("/api/capsules/{capsule_id}/release"),
            Some(token),
            None,
        )
        .await
    }

    pub async fn cancel_capsule(
        &self,
        token: &str,
        capsule_id: &str,
        reason: Option<&str>,
    ) -> (StatusCode, Value) {
        let body = reason.map(|r| json!({"reason": r}));
        self.call_json(
            "POST",
            &format!("/api/capsules/{capsule_id}/cancel"),
            Some(token),
            body,
        )
        .await
    }

    pub async fn list_audit(&self, admin_token: &str, action: Option<&str>) -> Value {
        let uri = match action {
            Some(a) => format!("/api/audit?action={a}"),
            None => "/api/audit".to_string(),
        };
        let (st, v) = self.call_json("GET", &uri, Some(admin_token), None).await;
        assert_eq!(st, StatusCode::OK, "list_audit failed: {v}");
        v
    }
}

fn pick_ephemeral_addr() -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    l.local_addr().unwrap()
}

fn resolve_hub_binary() -> PathBuf {
    if let Ok(p) = std::env::var("DEVPULSE_HUB_BIN")
        && !p.trim().is_empty()
    {
        return PathBuf::from(p);
    }
    if let Some(p) = option_env!("CARGO_BIN_EXE_devpulse-hub") {
        return PathBuf::from(p);
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent().and_then(|p| p.parent())
    {
        let cand = dir.join(format!("devpulse-hub{}", std::env::consts::EXE_SUFFIX));
        if cand.is_file() {
            return cand;
        }
    }
    PathBuf::from("devpulse-hub")
}
