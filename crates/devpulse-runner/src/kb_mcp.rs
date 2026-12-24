//! 按项目/会话隔离的只读知识库回环 MCP 服务（L2 按需检索与分页读取）。
//!
//! 暴露两个严格只读工具：
//! - `search_project_docs(query, category?, limit?)`：跨本机 `docs/`、`.ai/` 与共享叠加层词法检索，返回 Top-N 命中片段与行号（≤ 2,000 tokens）；
//! - `read_project_doc(path, start_line?, max_lines?)`：安全只读分页读取文档，单次硬限 2,500 tokens，超限返回 `next_start_line`。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use serde_json::{Value, json};

use crate::knowledge::{self, DEFAULT_L2_READ_MAX_TOKENS, KbOverlay};

pub const KB_MCP_SERVER_NAME: &str = "devpulse_kb";

pub type ExpandCallback = Arc<dyn Fn(&str, &str, &str, usize) + Send + Sync>;

struct EndpointHandle {
    url: String,
    fingerprint: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for EndpointHandle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
struct KbEndpointState {
    task_id: String,
    local_root: Option<PathBuf>,
    overlays: Vec<KbOverlay>,
    on_expand: Option<ExpandCallback>,
}

/// 管理按任务/会话隔离的回环只读知识库 MCP 端点。
pub struct KbMcpService {
    endpoints: tokio::sync::Mutex<HashMap<String, EndpointHandle>>,
    on_expand: Mutex<Option<ExpandCallback>>,
}

impl Default for KbMcpService {
    fn default() -> Self {
        Self::new()
    }
}

impl KbMcpService {
    pub fn new() -> Self {
        Self {
            endpoints: tokio::sync::Mutex::new(HashMap::new()),
            on_expand: Mutex::new(None),
        }
    }

    pub fn set_expand_callback(&self, cb: ExpandCallback) {
        *self.on_expand.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    /// 确保给定任务已挂载只读回环 MCP 端点并返回其 URL。
    pub async fn ensure_endpoint(
        &self,
        task_id: &str,
        local_root: Option<PathBuf>,
        overlays: Vec<KbOverlay>,
    ) -> Option<String> {
        let fp = format!(
            "{:?}|{}",
            local_root,
            overlays
                .iter()
                .map(|o| format!("{}:{:?}:{}", o.source_kind, o.dir, o.scope))
                .collect::<Vec<_>>()
                .join(",")
        );
        let mut map = self.endpoints.lock().await;
        if let Some(existing) = map.get(task_id)
            && existing.fingerprint == fp
        {
            return Some(existing.url.clone());
        }

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.ok()?;
        let addr = listener.local_addr().ok()?;
        let mut random = [0u8; 24];
        getrandom::fill(&mut random).ok()?;
        let path = format!("/kb/{}", hex::encode(random));
        let on_expand = self.on_expand.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let state = KbEndpointState {
            task_id: task_id.to_string(),
            local_root,
            overlays,
            on_expand,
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
                fingerprint: fp,
                task,
            },
        );
        Some(url)
    }

    /// 返回 Codex `thread/start` 的 `mcp_servers` 条目配置。
    pub fn codex_server_entry(url: &str) -> Value {
        json!({
            "enabled": true,
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 20,
            "url": url,
            "enabled_tools": ["search_project_docs", "read_project_doc"],
        })
    }

    /// 返回 ACP `session/new` / `session/load` 的 `mcpServers` 条目配置。
    pub fn acp_server_entry(url: &str) -> Value {
        json!({
            "name": KB_MCP_SERVER_NAME,
            "type": "http",
            "url": url,
            "headers": [],
        })
    }

    pub async fn remove_task(&self, task_id: &str) {
        self.endpoints.lock().await.remove(task_id);
    }

    pub async fn shutdown(&self) {
        self.endpoints.lock().await.clear();
    }
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "search_project_docs",
            "description": "只读检索当前项目的知识库文档（涵盖 docs/、.ai/、故障复盘、接口文档、Apifox 接口与团队共享文档）。返回 Top-N 命中条目、匹配行号与 3 行上下文摘要（单次 ≤ 2000 tokens）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "检索关键词（支持空格分隔多词）"
                    },
                    "category": {
                        "type": "string",
                        "description": "可选分类过滤：rule / sop / decision / architecture / pitfall / contract / guide"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "返回条数上限（默认 5，最大 10）",
                        "minimum": 1,
                        "maximum": 10
                    }
                },
                "required": ["query"]
            }
        },
        {
            "name": "read_project_doc",
            "description": "只读分页读取项目知识库中的单篇文档（含本机与 @team/@hub/@feishu/@apifox 共享条目）。单次返回受预算限制（约 1500-2500 tokens），超出时返回 next_start_line 以便续读。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "L1 索引或 search_project_docs 返回的文档相对路径"
                    },
                    "start_line": {
                        "type": "integer",
                        "description": "起始行号（从 1 开始，默认 1）",
                        "minimum": 1
                    },
                    "max_lines": {
                        "type": "integer",
                        "description": "最多读取行数（默认 120，最大 200）",
                        "minimum": 10,
                        "maximum": 200
                    }
                },
                "required": ["path"]
            }
        }
    ])
}

async fn handle_rpc(
    State(state): State<KbEndpointState>,
    Json(payload): Json<Value>,
) -> Result<Response, StatusCode> {
    let id = payload.get("id").cloned();
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");

    // JSON-RPC Notification（无 id）直接返回 202
    if method == "notifications/initialized" || (id.is_none() && method.starts_with("notifications/")) {
        return Ok(StatusCode::ACCEPTED.into_response());
    }

    let id = id.unwrap_or(Value::Null);
    let resp = match method {
        "initialize" => json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": KB_MCP_SERVER_NAME, "version": "2.0.0" }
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
            match execute_tool(&state, name, &args).await {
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

async fn execute_tool(state: &KbEndpointState, name: &str, args: &Value) -> Result<String, String> {
    let local_root = state.local_root.clone();
    let overlays = state.overlays.clone();
    match name {
        "search_project_docs" => {
            let query = args.get("query").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if query.is_empty() {
                return Err("参数 query 不能为空".into());
            }
            let category = args
                .get("category")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(5)
                .clamp(1, 10);
            let res = tokio::task::spawn_blocking(move || {
                knowledge::search_docs_l2(local_root.as_deref(), &overlays, &query, category.as_deref(), limit)
            })
            .await
            .map_err(|e| format!("检索失败：{e}"))?;
            Ok(res.rendered)
        }
        "read_project_doc" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if path.is_empty() {
                return Err("参数 path 不能为空".into());
            }
            let start_line = args
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(1)
                .max(1);
            let max_lines = args
                .get("max_lines")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(120)
                .clamp(10, 200);
            let path_for_read = path.clone();
            let res = tokio::task::spawn_blocking(move || {
                knowledge::read_doc_paginated_l2(
                    local_root.as_deref(),
                    &overlays,
                    &path_for_read,
                    start_line,
                    max_lines,
                    DEFAULT_L2_READ_MAX_TOKENS,
                )
            })
            .await
            .map_err(|e| format!("读取失败：{e}"))??;
            if let Some(ref cb) = state.on_expand {
                cb(&state.task_id, &res.path, &res.title, res.estimated_tokens);
            }
            Ok(res.rendered)
        }
        _ => Err(format!("不支持的只读知识工具：{name}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn kb_mcp_serves_search_and_paginated_read_and_tracks_expansion() {
        let dir = std::env::temp_dir().join(format!("dp-kbmcp-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs/contracts")).unwrap();
        let mut long_doc = String::from("# 支付接口契约\n\n");
        for i in 1..=260 {
            long_doc.push_str(&format!("第 {i} 行：支付回调必须校验签名并按幂等键去重处理订单状态。\n"));
        }
        std::fs::write(dir.join("docs/contracts/pay.md"), &long_doc).unwrap();

        let expanded: Arc<Mutex<Vec<(String, String, usize)>>> = Arc::new(Mutex::new(Vec::new()));
        let exp_cb = expanded.clone();
        let svc = KbMcpService::new();
        svc.set_expand_callback(Arc::new(move |tid, path, _title, tok| {
            exp_cb.lock().unwrap().push((tid.to_string(), path.to_string(), tok));
        }));

        let url = svc.ensure_endpoint("task-1", Some(dir.clone()), Vec::new()).await.unwrap();
        let http = reqwest::Client::new();

        // tools/list
        let list_resp: Value = http
            .post(&url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tools = list_resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 2);

        // search_project_docs
        let search_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc":"2.0","id":2,"method":"tools/call",
                "params":{"name":"search_project_docs","arguments":{"query":"幂等键"}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let search_txt = search_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(search_txt.contains("docs/contracts/pay.md"), "{search_txt}");

        // read_project_doc paginated
        let read_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc":"2.0","id":3,"method":"tools/call",
                "params":{"name":"read_project_doc","arguments":{"path":"docs/contracts/pay.md","start_line":1,"max_lines":200}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let read_txt = read_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(read_txt.contains("继续阅读请调用"), "长文档应触发预算分页: {read_txt}");
        assert!(knowledge::estimate_tokens(read_txt) <= DEFAULT_L2_READ_MAX_TOKENS + 180);

        let exp = expanded.lock().unwrap();
        assert_eq!(exp.len(), 1);
        assert_eq!(exp[0].0, "task-1");
        assert_eq!(exp[0].1, "docs/contracts/pay.md");

        // 拒绝路径穿越
        let bad_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc":"2.0","id":4,"method":"tools/call",
                "params":{"name":"read_project_doc","arguments":{"path":"../etc/passwd"}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bad_resp["result"]["isError"], true);

        svc.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
