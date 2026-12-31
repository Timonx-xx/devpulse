//! 插件 `mcp-provider` 挂载层：将插件声明的远程 HTTP 或受管 Stdio MCP 统一挂载至
//! `LoopbackMcpGateway`（`http://127.0.0.1:43917/mcp/plugin/<16hex>`）。
//!
//! 安全红线：
//! 1. HTTP MCP 凭据优先由回环网关按 `inject_header` 代注入请求头，零明文下发任何子进程；
//! 2. 按项目生效范围按需挂载，无关项目零挂载、零 Schema Token 税；
//! 3. 每次请求实时校验插件仍处于启用、未标安全问题、未挂起权限确认且匹配当前项目；
//! 4. 默认开启 `env_guard::guard_pds_tool_call` 拦截非生产单据穿透查询 `prod` 日志。

use std::sync::{Arc, Weak};
use std::time::Duration;

use axum::Json;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use devpulse_core::plugin_pkg::PluginMcpContrib;
use devpulse_core::sanitize::scan_and_redact_text;
use serde_json::{Value, json};

use super::PluginManager;
use crate::connectors::MountedConnector;
use crate::env_guard::guard_pds_tool_call;
use crate::mcp_loopback::{BoxedMcpHandler, deterministic_route_path};
use crate::pds::classify_tool_readonly;
use crate::pds::relay::shape_relay_body;

pub fn plugin_mcp_route_path(slug: &str, mcp_id: &str, project_id: Option<&str>) -> String {
    deterministic_route_path("plugin", &[slug, mcp_id, project_id.unwrap_or("")])
}

#[derive(Clone)]
struct PluginMcpRouteState {
    manager: Weak<PluginManager>,
    slug: String,
    mcp: PluginMcpContrib,
    project_id: Option<String>,
    target_env: Option<String>,
}

impl PluginManager {
    /// 为当前任务与项目按需挂载所有已启用插件声明的 MCP 端点。
    pub async fn mount_mcps_for_project(
        self: &Arc<Self>,
        project_id: Option<&str>,
        target_env: Option<&str>,
    ) -> Vec<MountedConnector> {
        let records = {
            let st = self.store.lock().unwrap_or_else(|e| e.into_inner());
            st.list_plugins().unwrap_or_default()
        };
        let mut mounted = Vec::new();
        for rec in records {
            if !rec.matches_project(project_id) || rec.manifest.contributes.mcp.is_empty() {
                continue;
            }
            for mcp in &rec.manifest.contributes.mcp {
                let path = plugin_mcp_route_path(&rec.slug, &mcp.id, project_id);
                let state = PluginMcpRouteState {
                    manager: Arc::downgrade(self),
                    slug: rec.slug.clone(),
                    mcp: mcp.clone(),
                    project_id: project_id.map(str::to_string),
                    target_env: target_env.map(str::to_string),
                };
                let handler: BoxedMcpHandler = Arc::new(move |_headers: HeaderMap, payload: Value| {
                    let st = state.clone();
                    Box::pin(async move { handle_plugin_mcp_rpc(st, payload).await })
                });
                if let Some(url) = self.gateway.register_route(&path, handler).await {
                    self.track_registered_route(&rec.slug, path).await;
                    let server_name = format!("plugin_{}_{}", rec.slug.replace('-', "_"), mcp.id.replace('-', "_"));
                    let target_key = if mcp.transport == "http" && !mcp.url.is_empty() {
                        let tk = crate::agents::mcp_merge::normalize_target_key_http(&mcp.url);
                        (!tk.is_empty()).then_some(tk)
                    } else {
                        None
                    };
                    mounted.push(MountedConnector {
                        id: format!("plugin:{}:{}", rec.slug, mcp.id),
                        server_name,
                        url,
                        enabled_tools: None,
                        target_key,
                        readonly_only: mcp.readonly_only,
                    });
                }
            }
        }
        mounted
    }
}

async fn handle_plugin_mcp_rpc(
    st: PluginMcpRouteState,
    mut payload: Value,
) -> Result<Response, StatusCode> {
    let mgr = st.manager.upgrade().ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let rec = {
        let store = mgr.store.lock().unwrap_or_else(|e| e.into_inner());
        store
            .get_plugin(&st.slug)
            .ok()
            .flatten()
            .ok_or(StatusCode::FORBIDDEN)?
    };
    if !rec.matches_project(st.project_id.as_deref()) {
        return Err(StatusCode::FORBIDDEN);
    }

    let method = payload
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let rpc_id = payload.get("id").cloned().unwrap_or(Value::Null);

    // 1. 工具调用前执行只读约束与 env_guard 防穿透生产日志检查
    if method == "tools/call" {
        let tool_name = payload
            .pointer("/params/name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if st.mcp.readonly_only {
            let (is_ro, reason) = classify_tool_readonly(&tool_name, "", None);
            if !is_ro {
                return Ok(Json(json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "error": {
                        "code": -32600,
                        "message": format!("插件只读 MCP 已拦截疑似写工具 `{tool_name}`（{reason}）")
                    }
                }))
                .into_response());
            }
        }
        if st.mcp.env_guard
            && let Err(block_msg) =
                guard_pds_tool_call(&tool_name, &mut payload, st.target_env.as_deref())
        {
            return Ok(Json(json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "error": {
                    "code": -32602,
                    "message": block_msg,
                }
            }))
            .into_response());
        }
    }

    // 2. 分流至远程 HTTP（回环网关代注入凭据头）或受管 Stdio 子进程
    let raw_resp = if st.mcp.transport == "http" {
        let mut req = mgr.http.post(&st.mcp.url).json(&payload);
        // 由宿主网关直接从系统凭据库读取并代注入 Header，零明文下发给任何子进程
        for sec in &rec.manifest.permissions.secrets {
            if let Some(val) = mgr.load_secret_value(&rec.slug, &sec.key) {
                if let Some(hdr) = &sec.inject_header {
                    let header_val = if hdr.eq_ignore_ascii_case("authorization")
                        && !val.expose().contains(' ')
                    {
                        format!("Bearer {}", val.expose())
                    } else {
                        val.expose().to_string()
                    };
                    req = req.header(hdr.as_str(), header_val);
                } else if sec.key.ends_with("_TOKEN") || sec.key.ends_with("_KEY") {
                    req = req.header("Authorization", format!("Bearer {}", val.expose()));
                }
            }
        }
        match req.send().await {
            Ok(resp) => {
                if !resp.status().is_success() {
                    return Ok(Json(json!({
                        "jsonrpc": "2.0",
                        "id": rpc_id,
                        "error": {
                            "code": -32001,
                            "message": format!("插件上游 HTTP MCP 返回状态 {}", resp.status().as_u16())
                        }
                    }))
                    .into_response());
                }
                resp.json::<Value>().await.map_err(|_| StatusCode::BAD_GATEWAY)?
            }
            Err(e) => {
                let clean = scan_and_redact_text(&e.to_string()).redacted;
                return Ok(Json(json!({
                    "jsonrpc": "2.0",
                    "id": rpc_id,
                    "error": { "code": -32002, "message": format!("请求插件 HTTP MCP 失败：{clean}") }
                }))
                .into_response());
            }
        }
    } else {
        // Stdio MCP：懒唤醒受管插件进程（不走 miaomo/initialize，直接透传标准 MCP JSON-RPC）
        match mgr
            .call_mcp_stdio_plugin(&rec, &method, payload.get("params").cloned().unwrap_or(Value::Null), Duration::from_secs(25))
            .await
        {
            Ok(result) => json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "result": result,
            }),
            Err(err_msg) => json!({
                "jsonrpc": "2.0",
                "id": rpc_id,
                "error": {
                    "code": -32003,
                    "message": scan_and_redact_text(&err_msg).redacted,
                }
            }),
        }
    };

    // 3. 若是 tools/list 且开启 readonly_only，过滤非只读工具；若是 tools/call，执行 ~2,000 token 裁剪
    let mut final_resp = raw_resp;
    if method == "tools/list"
        && st.mcp.readonly_only
        && let Some(tools) = final_resp
            .pointer_mut("/result/tools")
            .and_then(Value::as_array_mut)
    {
        tools.retain(|t| {
            let name = t.get("name").and_then(Value::as_str).unwrap_or("");
            let desc = t.get("description").and_then(Value::as_str).unwrap_or("");
            classify_tool_readonly(name, desc, t.get("annotations")).0
        });
    } else if method == "tools/call"
        && final_resp.get("result").is_some()
        && let Ok(bytes) = serde_json::to_vec(&final_resp)
    {
        let shaped = shape_relay_body(Some("tools/call"), true, "application/json", &bytes, false);
        if let Ok(v) = serde_json::from_slice::<Value>(&shaped) {
            final_resp = v;
        }
    }

    Ok(Json(final_resp).into_response())
}
