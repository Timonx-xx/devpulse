//! 统一回环 MCP 单端口网关（P2 缓存优化）。
//!
//! 设计目标：
//! - 整个 Runner 实例共享**单个固定回环端口**（默认 `127.0.0.1:43917`，支持 `DEVPULSE_MCP_PORT` 覆盖，端口被占时自动回退系统分配端口）；
//! - 各服务（`kb_mcp` / `grafana` / `pds` / `connectors`）通过确定性作用域哈希路径挂载（如 `/mcp/kb/<16hex>`），
//!   不再为每个任务绑定随机端口或拼接随机路径，从而稳定跨任务与重启后的 `mcp_servers.*.url` 前缀缓存；
//! - 任务级审计与去重标识通过 HTTP 请求头 `X-DevPulse-Task-Id` 传递，绝不进入 URL。

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use axum::extract::{OriginalUri, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::post;
use axum::{Json, Router};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// 跨任务复用同一确定性 MCP 端点时，用于区分审计/去重归属的 HTTP Header 名（新增契约使用 `x-miaomo-task-id`，同时兼容读取 `x-devpulse-task-id`）。
pub const HEADER_MIAOMO_TASK_ID: &str = "x-miaomo-task-id";
pub const HEADER_TASK_ID: &str = "x-devpulse-task-id";

/// DevPulse 默认固定回环 MCP 端口（仅绑定 `127.0.0.1`，不对外监听）。
pub const DEFAULT_LOOPBACK_MCP_PORT: u16 = 43917;

pub type BoxedMcpFuture = Pin<Box<dyn Future<Output = Result<Response, StatusCode>> + Send>>;
pub type BoxedMcpHandler = Arc<dyn Fn(HeaderMap, Value) -> BoxedMcpFuture + Send + Sync>;

struct GatewayServer {
    addr: SocketAddr,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for GatewayServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// 进程内共享的回环 MCP 单端口网关。
pub struct LoopbackMcpGateway {
    preferred_port: Option<u16>,
    routes: Arc<RwLock<HashMap<String, BoxedMcpHandler>>>,
    server: tokio::sync::Mutex<Option<GatewayServer>>,
}

impl LoopbackMcpGateway {
    /// 创建优先绑定固定端口（`DEVPULSE_MCP_PORT` 或 `43917`）的共享网关；端口被占用时优雅回退到 `127.0.0.1:0`。
    pub fn new_preferred() -> Arc<Self> {
        let port = std::env::var("DEVPULSE_MCP_PORT")
            .ok()
            .and_then(|s| s.trim().parse::<u16>().ok())
            .filter(|&p| p > 0)
            .unwrap_or(DEFAULT_LOOPBACK_MCP_PORT);
        Self::with_preferred_port(port)
    }

    /// 创建优先绑定指定端口的共享网关（端口冲突时回退 `127.0.0.1:0`）。
    pub fn with_preferred_port(port: u16) -> Arc<Self> {
        Arc::new(Self {
            preferred_port: Some(port),
            routes: Arc::new(RwLock::new(HashMap::new())),
            server: tokio::sync::Mutex::new(None),
        })
    }

    /// 创建独立单端口网关（首次注册路由时绑定一次 `127.0.0.1:0`，后续所有路由复用该端口，适合独立单测实例）。
    pub fn new_ephemeral() -> Arc<Self> {
        Arc::new(Self {
            preferred_port: None,
            routes: Arc::new(RwLock::new(HashMap::new())),
            server: tokio::sync::Mutex::new(None),
        })
    }

    async fn ensure_bound(&self) -> Option<SocketAddr> {
        let mut guard = self.server.lock().await;
        if let Some(ref srv) = *guard {
            return Some(srv.addr);
        }
        let listener = match self.preferred_port {
            Some(port) => match tokio::net::TcpListener::bind(("127.0.0.1", port)).await {
                Ok(l) => l,
                Err(_) => tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?,
            },
            None => tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?,
        };
        let addr = listener.local_addr().ok()?;
        let routes = self.routes.clone();
        let app = Router::new()
            .fallback(post(dispatch_mcp_request))
            .with_state(routes);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        *guard = Some(GatewayServer { addr, task });
        Some(addr)
    }

    /// 在共享单端口网关上注册确定性路径并返回完整回环 URL（`http://127.0.0.1:<port><path>`）。
    pub async fn register_route(&self, path: &str, handler: BoxedMcpHandler) -> Option<String> {
        let addr = self.ensure_bound().await?;
        let norm_path = if path.starts_with('/') {
            path.to_string()
        } else {
            format!("/{path}")
        };
        self.routes
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(norm_path.clone(), handler);
        Some(format!("http://{addr}{norm_path}"))
    }

    /// 注销指定确定性路径。
    pub fn unregister_route(&self, path: &str) {
        self.routes
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(path);
    }

    /// 当前已绑定的回环端口（尚未注册任何路由前为 `None`）。
    pub async fn bound_port(&self) -> Option<u16> {
        self.server.lock().await.as_ref().map(|s| s.addr.port())
    }

    /// 关闭网关监听并清空所有路由。
    pub async fn shutdown(&self) {
        self.routes.write().unwrap_or_else(|e| e.into_inner()).clear();
        let _ = self.server.lock().await.take();
    }
}

async fn dispatch_mcp_request(
    State(routes): State<Arc<RwLock<HashMap<String, BoxedMcpHandler>>>>,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Result<Response, StatusCode> {
    let handler = routes
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(uri.path())
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)?;
    handler(headers, payload).await
}

/// 生成确定性回环路径 `/mcp/<prefix>/<16-hex-scope-hash>`（不含随机字节，也不含 `task_id`）。
pub fn deterministic_route_path(prefix: &str, scope_parts: &[&str]) -> String {
    let mut h = Sha256::new();
    h.update(prefix.as_bytes());
    for part in scope_parts {
        h.update(b"\0");
        h.update(part.as_bytes());
    }
    let digest = hex::encode(h.finalize());
    format!("/mcp/{prefix}/{}", &digest[..16])
}

/// 从 HTTP Header 中提取任务标识（优先读取 `X-Miaomo-Task-Id`，兼容回退 `X-DevPulse-Task-Id` 及默认任务 ID）。
pub fn extract_task_id<'a>(headers: &'a HeaderMap, fallback: &'a str) -> &'a str {
    headers
        .get(HEADER_MIAOMO_TASK_ID)
        .or_else(|| headers.get(HEADER_TASK_ID))
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(fallback)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::response::IntoResponse;
    use serde_json::json;

    #[tokio::test]
    async fn gateway_reuses_fixed_port_and_deterministic_paths_across_restarts() {
        // 先找一个本机空闲端口模拟固定端口
        let probe = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let fixed_port = probe.local_addr().unwrap().port();
        drop(probe);

        let path = deterministic_route_path("kb", &["/repo/demo", "false", ""]);
        assert_eq!(path, deterministic_route_path("kb", &["/repo/demo", "false", ""]));
        assert!(path.starts_with("/mcp/kb/"));

        let gw1 = LoopbackMcpGateway::with_preferred_port(fixed_port);
        let handler: BoxedMcpHandler = Arc::new(|headers, _payload| {
            Box::pin(async move {
                let tid = extract_task_id(&headers, "fallback").to_string();
                Ok(Json(json!({"task_id": tid})).into_response())
            })
        });
        let url1 = gw1.register_route(&path, handler.clone()).await.unwrap();
        assert_eq!(gw1.bound_port().await, Some(fixed_port));
        assert_eq!(url1, format!("http://127.0.0.1:{fixed_port}{path}"));

        // 任务标识通过 Header 传递，同一 URL 服务多个任务
        let http = reqwest::Client::new();
        let r1: Value = http
            .post(&url1)
            .header(HEADER_TASK_ID, "task-alpha")
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"ping"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let r2: Value = http
            .post(&url1)
            .header(HEADER_TASK_ID, "task-beta")
            .json(&json!({"jsonrpc":"2.0","id":2,"method":"ping"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(r1["task_id"], json!("task-alpha"));
        assert_eq!(r2["task_id"], json!("task-beta"));

        // 模拟应用重启：关闭后以同一固定端口重建，URL 字节级完全不变
        gw1.shutdown().await;
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        let gw2 = LoopbackMcpGateway::with_preferred_port(fixed_port);
        let url2 = gw2.register_route(&path, handler).await.unwrap();
        assert_eq!(url1, url2);
        gw2.shutdown().await;
    }
}
