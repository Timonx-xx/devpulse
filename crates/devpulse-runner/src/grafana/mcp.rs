//! 按任务隔离的回环只读 Grafana/Loki MCP 端点（L2 按需检索）。
//!
//! 安全边界：
//! - Agent 仅连接到本机回环地址 `http://127.0.0.1:<port>/grafana/<random>`，绝不接触 Grafana URL 或令牌；
//! - 每次工具调用都实时校验连接器开关、项目范围与系统凭据库中的凭据，关闭开关或清除令牌立即失效；
//! - 仅暴露 3 个只读工具：`loki_list_labels`、`loki_label_values`、`loki_query_logs`，
//!   严格执行条数上限、时间窗上限与 L2 Token 预算截断。

use std::sync::Weak;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use devpulse_core::ids;
use serde_json::{Value, json};

use super::loki::{self, LokiQueryParams};
use super::{GRAFANA_MCP_SERVER_NAME, GrafanaQueryAudit, GrafanaService};

pub(super) struct EndpointHandle {
    pub url: String,
    pub fingerprint: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for EndpointHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct EndpointState {
    service: Weak<GrafanaService>,
    task_id: String,
    project_id: Option<String>,
    target_env: Option<String>,
    require_explicit_env: bool,
}

pub const READONLY_TOOL_NAMES: &[&str] = &[
    "loki_list_labels",
    "loki_label_values",
    "loki_query_logs",
];

impl GrafanaService {
    /// 为指定任务挂载（或复用）本机回环只读 Grafana/Loki MCP 端点。
    pub async fn ensure_mcp_url(
        self: &std::sync::Arc<Self>,
        task_id: &str,
        project_id: Option<&str>,
    ) -> Option<String> {
        self.ensure_mcp_url_scoped(task_id, project_id, None, false)
            .await
    }

    /// 按任务与目标环境挂载只读 Grafana/Loki MCP 端点（提单/胶囊任务强制环境对齐、禁止默认生产）。
    pub async fn ensure_mcp_url_scoped(
        self: &std::sync::Arc<Self>,
        task_id: &str,
        project_id: Option<&str>,
        target_env: Option<&str>,
        require_explicit_env: bool,
    ) -> Option<String> {
        let inj = self.prepare_for_project(project_id)?;
        let norm_env = target_env.and_then(crate::env_guard::normalize_env);
        let scoped_fp = format!(
            "{}|env={}|req={}",
            inj.fingerprint,
            norm_env.as_deref().unwrap_or(""),
            require_explicit_env
        );
        let mut map = self.endpoints.lock().await;
        if let Some(existing) = map.get(task_id)
            && existing.fingerprint == scoped_fp
        {
            return Some(existing.url.clone());
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
        let addr = listener.local_addr().ok()?;
        let mut random = [0u8; 24];
        getrandom::fill(&mut random).ok()?;
        let path = format!("/grafana/{}", hex::encode(random));
        let state = EndpointState {
            service: std::sync::Arc::downgrade(self),
            task_id: task_id.to_string(),
            project_id: project_id.map(str::to_string),
            target_env: norm_env,
            require_explicit_env,
        };
        let app = Router::new().route(&path, post(handle_rpc)).with_state(state);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let url = format!("http://{addr}{path}");
        map.insert(
            task_id.to_string(),
            EndpointHandle {
                url: url.clone(),
                fingerprint: scoped_fp,
                task,
            },
        );
        Some(url)
    }

    pub async fn remove_task(&self, task_id: &str) {
        self.endpoints.lock().await.remove(task_id);
    }

    pub async fn shutdown(&self) {
        self.endpoints.lock().await.clear();
    }

    /// 返回 Codex `thread/start` 的 `mcp_servers` 条目配置。
    pub fn codex_server_entry(url: &str) -> Value {
        json!({
            "enabled": true,
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 25,
            "url": url,
            "enabled_tools": READONLY_TOOL_NAMES,
        })
    }

    /// 返回 ACP `session/new` / `session/load` 的 `mcpServers` 条目配置。
    pub fn acp_server_entry(url: &str) -> Value {
        json!({
            "name": GRAFANA_MCP_SERVER_NAME,
            "type": "http",
            "url": url,
            "headers": [],
        })
    }

    /// 返回 Claude Code `--mcp-config` 单个服务条目配置。
    pub fn claude_server_entry(url: &str) -> Value {
        json!({
            "type": "http",
            "url": url,
        })
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "loki_list_labels",
            "description": "只读列出当前 Grafana Loki 数据源在指定时间窗内的可用日志标签名（如 app、service、env、namespace）。建议先查标签再构造精准 LogQL。",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "since_minutes": {
                        "type": "integer",
                        "description": "回看分钟数（可选，默认使用连接器默认时间窗，受最大时间窗上限限制）",
                        "minimum": 1,
                        "maximum": 1440
                    }
                }
            }
        },
        {
            "name": "loki_label_values",
            "description": "只读列出指定 Loki 标签在时间窗内的取值（如查看有哪些服务名或环境名），按条数上限截断。",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "label": {
                        "type": "string",
                        "description": "标签名（如 app、service、env）"
                    },
                    "since_minutes": {
                        "type": "integer",
                        "description": "回看分钟数（可选，受最大时间窗上限限制）",
                        "minimum": 1,
                        "maximum": 1440
                    },
                    "limit": {
                        "type": "integer",
                        "description": "最多返回取值个数（默认 30，最大 50）",
                        "minimum": 1,
                        "maximum": 50
                    }
                },
                "required": ["label"]
            }
        },
        {
            "name": "loki_query_logs",
            "description": "按需只读查询 Grafana Loki 日志（L2 按需检索口径）。受单次最大条数、最大时间窗与 Token 预算硬限制；务必使用精准标签选择器与关键词过滤（如 `{service=\"pay\"} |= \"error\"`）。",
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true
            },
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "LogQL 查询语句（必须包含标签选择器，且须与提单/任务目标环境对齐，例如 `{app=\"order-api\", env=\"test\"} |= \"ERROR\"`；严禁默认查询生产环境 prod）"
                    },
                    "environment": {
                        "type": "string",
                        "description": "可选显式目标环境（如 test/gray/prod），须与提单或胶囊目标环境一致"
                    },
                    "since_minutes": {
                        "type": "integer",
                        "description": "相对当前的回看分钟数（默认使用连接器默认窗口，超出最大时间窗会自动截断）",
                        "minimum": 1,
                        "maximum": 1440
                    },
                    "start": {
                        "type": "string",
                        "description": "可选起始时间（RFC3339 如 2026-12-24T14:00:00+08:00 或 Unix 毫秒）"
                    },
                    "end": {
                        "type": "string",
                        "description": "可选结束时间（RFC3339 或 Unix 毫秒；与 start 跨度超出最大时间窗会被截断）"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "最大返回条数（默认 50，受连接器单次条数上限硬限制）",
                        "minimum": 1,
                        "maximum": 200
                    },
                    "direction": {
                        "type": "string",
                        "enum": ["backward", "forward"],
                        "description": "排序方向：backward（最新优先，默认）或 forward（最早优先）"
                    }
                },
                "required": ["query"]
            }
        }
    ])
}

async fn handle_rpc(
    State(state): State<EndpointState>,
    Json(payload): Json<Value>,
) -> Result<Response, StatusCode> {
    let id = payload.get("id").cloned();
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");

    if method == "notifications/initialized" || (id.is_none() && method.starts_with("notifications/")) {
        return Ok(StatusCode::ACCEPTED.into_response());
    }

    let Some(service) = state.service.upgrade() else {
        return Err(StatusCode::GONE);
    };

    let id = id.unwrap_or(Value::Null);
    let resp = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": GRAFANA_MCP_SERVER_NAME, "version": "2.0.0" }
            }
        }),
        "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        "tools/list" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": { "tools": tool_definitions() }
        }),
        "tools/call" => {
            let params = payload.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match execute_tool(&service, &state, name, &args).await {
                Ok(text) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": false
                    }
                }),
                Err(msg) => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": msg }],
                        "isError": true
                    }
                }),
            }
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("unsupported method: {method}") }
        }),
    };

    Ok(Json(resp).into_response())
}

async fn execute_tool(
    service: &GrafanaService,
    state: &EndpointState,
    name: &str,
    args: &Value,
) -> Result<String, String> {
    // 每次调用实时校验启用状态、项目范围与系统凭据库凭据（关闭连接器或清令牌后立即拒绝）
    let active = service
        .resolve_active_target(state.project_id.as_deref())
        .ok_or_else(|| "Grafana/Loki 连接器未启用、未配置完整凭据或不在当前项目授权范围内".to_string())?;
    let timeout = Duration::from_secs(18);
    let now_ms = ids::now_ms();

    match name {
        "loki_list_labels" => {
            let since = args.get("since_minutes").and_then(Value::as_u64);
            loki::list_labels(
                &service.http,
                &active.creds.url,
                &active.creds.token,
                &active.datasource_uid,
                since,
                active.limits,
                now_ms,
                timeout,
            )
            .await
        }
        "loki_label_values" => {
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let since = args.get("since_minutes").and_then(Value::as_u64);
            let limit = args.get("limit").and_then(Value::as_u64).map(|n| n as usize);
            loki::list_label_values(
                &service.http,
                &active.creds.url,
                &active.creds.token,
                &active.datasource_uid,
                label,
                since,
                limit,
                active.limits,
                now_ms,
                timeout,
            )
            .await
        }
        "loki_query_logs" => {
            let query_str = args
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let explicit_env = args
                .get("environment")
                .or_else(|| args.get("env"))
                .and_then(Value::as_str);
            crate::env_guard::guard_loki_query_env(
                &query_str,
                explicit_env,
                state.target_env.as_deref(),
                state.require_explicit_env,
            )?;
            let params = LokiQueryParams {
                query: query_str,
                since_minutes: args.get("since_minutes").and_then(Value::as_u64),
                start: args.get("start").and_then(Value::as_str).map(str::to_string),
                end: args.get("end").and_then(Value::as_str).map(str::to_string),
                limit: args.get("limit").and_then(Value::as_u64).map(|n| n as usize),
                direction: args.get("direction").and_then(Value::as_str).map(str::to_string),
            };
            let out = loki::query_logs(
                &service.http,
                &active.creds.url,
                &active.creds.token,
                &active.datasource_uid,
                &params,
                active.limits,
                now_ms,
                timeout,
            )
            .await?;
            service.notify_query(GrafanaQueryAudit {
                task_id: state.task_id.clone(),
                datasource_name: active.datasource_name,
                query: params.query.trim().chars().take(160).collect(),
                window_minutes: out.effective_window_minutes,
                returned_lines: out.returned_lines,
                truncated: out.truncated_by_budget || out.window_clamped || out.limit_clamped,
                estimated_tokens: out.estimated_tokens,
            });
            Ok(out.rendered)
        }
        _ => Err(format!("不支持的 Grafana/Loki 只读工具：{name}")),
    }
}
