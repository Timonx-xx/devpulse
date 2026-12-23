//! 按项目隔离的回环 MCP 端点。只有 Runner 读取上游令牌。
use super::*;
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};

pub(super) struct Relay {
    pub url: String,
    pub fingerprint: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct Endpoint {
    service: std::sync::Weak<PdsMcpService>,
    project: String,
    upstream: String,
    env: String,
    tools: Vec<String>,
}

impl PdsMcpService {
    pub async fn thread_config(self: &Arc<Self>, project: &str, injection: &PdsThreadInjection) -> Option<Value> {
        if injection.tools.is_empty() {
            return None;
        }
        let mut relays = self.relays.lock().await;
        if !relays.get(project).is_some_and(|r| r.fingerprint == injection.fingerprint) {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
            let addr = listener.local_addr().ok()?;
            let mut random = [0u8; 32];
            getrandom::fill(&mut random).ok()?;
            let path = format!("/{}", hex::encode(random));
            let state = Endpoint {
                service: Arc::downgrade(self),
                project: project.into(),
                upstream: injection.upstream.clone(),
                env: injection.env.clone(),
                tools: injection.tools.clone(),
            };
            let app = Router::new().route(&path, post(forward)).with_state(state);
            let task = tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });
            relays.insert(
                project.into(),
                Relay { url: format!("http://{addr}{path}"), fingerprint: injection.fingerprint.clone(), task },
            );
        }
        let url = &relays.get(project)?.url;
        Some(json!({"mcp_servers": {PDS_SERVER_NAME: {
            "enabled":true, "startup_timeout_sec":10, "tool_timeout_sec":30,
            "url":url, "enabled_tools":injection.tools
        }}}))
    }
}

fn allowed(payload: &Value, tools: &[String]) -> bool {
    match payload["method"].as_str() {
        Some("initialize" | "notifications/initialized" | "ping" | "tools/list") => true,
        Some("tools/call") => payload["params"]["name"].as_str().is_some_and(|name| tools.iter().any(|t| t == name)),
        _ => false,
    }
}

async fn forward(
    State(endpoint): State<Endpoint>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Result<Response, StatusCode> {
    let service = endpoint.service.upgrade().ok_or(StatusCode::GONE)?;
    let cfg = service.load_config();
    if !cfg.is_project_enabled(Some(&endpoint.project))
        || cfg.url != endpoint.upstream
        || cfg.normalized_env_var() != endpoint.env
        || cfg.last_error.is_some()
        || resolve_readonly_tools(&cfg).as_ref() != Some(&endpoint.tools)
        || !allowed(&payload, &endpoint.tools)
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let token = tokio::task::spawn_blocking(move || lookup_env_var(&endpoint.env)).await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let mut req = service.http.post(&cfg.url).json(&payload).header("accept", "application/json, text/event-stream");
    if let Some(t) = token {
        req = req.bearer_auth(t.expose());
    }
    for name in ["mcp-session-id", "mcp-protocol-version"] {
        if let Some(h) = headers.get(name) {
            req = req.header(name, h);
        }
    }
    let resp = req.send().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let mut out = HeaderMap::new();
    for name in ["content-type", "mcp-session-id"] {
        if let Some(h) = resp.headers().get(name) {
            out.insert(name, h.clone());
        }
    }
    Ok((resp.status(), out, axum::body::Body::from_stream(resp.bytes_stream())).into_response())
}

#[test]
fn restricts_calls_even_if_client_ignores_filters() {
    let tools = vec!["list_projects".into()];
    for (name, ok) in [("list_projects", true), ("deploy", false)] {
        assert_eq!(allowed(&json!({"method":"tools/call","params":{"name":name}}), &tools), ok);
    }
    assert!(!allowed(&json!([{"method":"tools/call"}]), &tools));
}
