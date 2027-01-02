//! 按项目/会话隔离的只读知识库与增量 Diff 回环 MCP 服务（L2/L3 按需目录钻取、检索与分页读取）。
//!
//! 暴露四个严格只读工具：
//! - `list_project_docs(prefix?, category?, scope?, limit?)`：按目录前缀/分类/作用域钻取知识库标题目录（承接超大库折叠目录，≤ 2,000 tokens）；
//! - `search_project_docs(query, category?, limit?)`：跨本机 `docs/`、`.ai/` 与共享叠加层词法检索，返回 Top-N 命中片段与行号（≤ 2,000 tokens）；
//! - `read_project_doc(path, start_line?, max_lines?)`：安全只读分页读取文档，单次硬限 2,500 tokens，超限返回 `next_start_line`；
//! - `read_incremental_diff(base_ref?, head_ref?, path?, stat_only?, start_line?, max_lines?, max_chars?)`：按需分页拉取增量 Git Diff（支持仅拉文件清单，自动跳过敏感文件并受行数/字符/Token 硬限）。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{Value, json};

use crate::capsule::{self, IncrementalDiffRequest};
use crate::knowledge::{self, DEFAULT_L2_READ_MAX_TOKENS, KbOverlay};
use crate::mcp_loopback::{
    BoxedMcpHandler, LoopbackMcpGateway, deterministic_route_path, extract_task_id,
};

pub const KB_MCP_SERVER_NAME: &str = "devpulse_kb";

pub type ExpandCallback = Arc<dyn Fn(&str, &str, &str, usize) + Send + Sync>;
/// 审计回调：`(task_id, tool_name, query_or_path, estimated_tokens)`，覆盖 `search_project_docs` / `read_incremental_diff`（INJ-03）。
pub type ToolCallCallback = Arc<dyn Fn(&str, &str, &str, usize) + Send + Sync>;

struct RouteEntry {
    path: String,
    url: String,
    state: Arc<KbEndpointState>,
    active_tasks: HashSet<String>,
}

struct KbEndpointState {
    default_task_id: Mutex<String>,
    local_root: Option<PathBuf>,
    overlays: Vec<KbOverlay>,
    /// 纯本地胶囊增量 Diff 模式：仅暴露 `read_incremental_diff` 单工具（Schema 从 ~750 tok 压至 ~240 tok）。
    diff_only: bool,
    on_expand: Option<ExpandCallback>,
    on_tool_call: Option<ToolCallCallback>,
    /// 按任务隔离的按需补读去重表 `(task_id, dedup_key)`（多任务共享同一确定性 URL 时互不干扰）。
    seen_reads: Mutex<HashSet<(String, String)>>,
}

/// 管理共享单端口、确定性路径的回环只读知识库 MCP 端点（任务标识走 `X-DevPulse-Task-Id` Header）。
pub struct KbMcpService {
    gateway: Arc<LoopbackMcpGateway>,
    owns_gateway: bool,
    routes: tokio::sync::Mutex<HashMap<String, RouteEntry>>,
    on_expand: Mutex<Option<ExpandCallback>>,
    on_tool_call: Mutex<Option<ToolCallCallback>>,
}

impl Default for KbMcpService {
    fn default() -> Self {
        Self::new()
    }
}

impl KbMcpService {
    pub fn new() -> Self {
        Self {
            gateway: LoopbackMcpGateway::new_ephemeral(),
            owns_gateway: true,
            routes: tokio::sync::Mutex::new(HashMap::new()),
            on_expand: Mutex::new(None),
            on_tool_call: Mutex::new(None),
        }
    }

    pub fn with_gateway(gateway: Arc<LoopbackMcpGateway>) -> Self {
        Self {
            gateway,
            owns_gateway: false,
            routes: tokio::sync::Mutex::new(HashMap::new()),
            on_expand: Mutex::new(None),
            on_tool_call: Mutex::new(None),
        }
    }

    pub fn set_expand_callback(&self, cb: ExpandCallback) {
        *self.on_expand.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    pub fn set_tool_call_callback(&self, cb: ToolCallCallback) {
        *self.on_tool_call.lock().unwrap_or_else(|e| e.into_inner()) = Some(cb);
    }

    /// 确保给定任务已挂载只读回环 MCP 端点并返回其确定性 URL。
    pub async fn ensure_endpoint(
        &self,
        task_id: &str,
        local_root: Option<PathBuf>,
        overlays: Vec<KbOverlay>,
    ) -> Option<String> {
        self.ensure_endpoint_scoped(task_id, local_root, overlays, false).await
    }

    /// 按需裁剪模式挂载只读回环 MCP 端点：`diff_only=true` 时仅暴露 `read_incremental_diff` 单工具。
    /// 同一 `(local_root, overlays, diff_only)` 跨任务共享同一固定单端口与确定性路径（不含 `task_id` 与随机字节）。
    pub async fn ensure_endpoint_scoped(
        &self,
        task_id: &str,
        local_root: Option<PathBuf>,
        overlays: Vec<KbOverlay>,
        diff_only: bool,
    ) -> Option<String> {
        let local_key = local_root
            .as_ref()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let mut overlay_keys: Vec<String> = overlays
            .iter()
            .map(|o| {
                format!(
                    "{}:{}:{}",
                    o.source_kind,
                    o.dir.to_string_lossy().replace('\\', "/"),
                    o.scope
                )
            })
            .collect();
        overlay_keys.sort();
        let overlay_joined = overlay_keys.join(",");
        let diff_str = if diff_only { "diff_only" } else { "full" };
        let path = deterministic_route_path("kb", &[&local_key, diff_str, &overlay_joined]);

        let mut map = self.routes.lock().await;
        if let Some(existing) = map.get_mut(&path) {
            existing.active_tasks.insert(task_id.to_string());
            *existing
                .state
                .default_task_id
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = task_id.to_string();
            return Some(existing.url.clone());
        }

        let on_expand = self.on_expand.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let on_tool_call = self.on_tool_call.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let state = Arc::new(KbEndpointState {
            default_task_id: Mutex::new(task_id.to_string()),
            local_root,
            overlays,
            diff_only,
            on_expand,
            on_tool_call,
            seen_reads: Mutex::new(HashSet::new()),
        });
        let handler_state = state.clone();
        let handler: BoxedMcpHandler = Arc::new(move |headers, payload| {
            let st = handler_state.clone();
            Box::pin(async move { handle_rpc(st, headers, payload).await })
        });
        let url = self.gateway.register_route(&path, handler).await?;
        let mut active_tasks = HashSet::new();
        active_tasks.insert(task_id.to_string());
        map.insert(
            path.clone(),
            RouteEntry {
                path,
                url: url.clone(),
                state,
                active_tasks,
            },
        );
        Some(url)
    }

    /// 返回 Codex `thread/start` 的 `mcp_servers` 条目配置（ASCII 字典序排序工具列表）。
    pub fn codex_server_entry(url: &str) -> Value {
        Self::codex_server_entry_scoped(url, false)
    }

    pub fn codex_server_entry_scoped(url: &str, diff_only: bool) -> Value {
        let enabled_tools = if diff_only {
            vec!["read_incremental_diff"]
        } else {
            vec![
                "list_project_docs",
                "read_incremental_diff",
                "read_project_doc",
                "search_project_docs",
            ]
        };
        json!({
            "enabled": true,
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 20,
            "url": url,
            "enabled_tools": enabled_tools,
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
        let mut map = self.routes.lock().await;
        let mut to_remove = Vec::new();
        for (k, entry) in map.iter_mut() {
            if entry.active_tasks.remove(task_id) {
                entry
                    .state
                    .seen_reads
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|(tid, _)| tid != task_id);
            }
            if entry.active_tasks.is_empty() {
                to_remove.push(k.clone());
            }
        }
        for k in to_remove {
            if let Some(entry) = map.remove(&k) {
                self.gateway.unregister_route(&entry.path);
            }
        }
    }

    pub async fn shutdown(&self) {
        let entries: Vec<RouteEntry> = self.routes.lock().await.drain().map(|(_, v)| v).collect();
        for e in entries {
            self.gateway.unregister_route(&e.path);
        }
        if self.owns_gateway {
            self.gateway.shutdown().await;
        }
    }
}

fn tool_definitions() -> Value {
    // 严格按工具名 ASCII 字典序排列（list_project_docs < read_incremental_diff < read_project_doc < search_project_docs）
    json!([
        {
            "name": "list_project_docs",
            "description": "只读列出项目知识库目录标题（承接折叠目录与远端/免仓库二级钻取，按路径字典序返回，单次 ≤ 2000 tokens）。支持按路径前缀、分类或子项目作用域过滤。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prefix": {
                        "type": "string",
                        "description": "可选路径前缀，如 docs/guides、@apifox、@feishu、apps/web/.ai"
                    },
                    "category": {
                        "type": "string",
                        "description": "可选分类过滤：rule / sop / decision / architecture / pitfall / contract / guide"
                    },
                    "scope": {
                        "type": "string",
                        "description": "可选子项目作用域过滤，如 apps/web 或 backend"
                    },
                    "limit": {
                        "type": "integer",
                        "description": "返回条数上限（默认 40，最大 80）",
                        "minimum": 1,
                        "maximum": 80
                    }
                }
            }
        },
        {
            "name": "read_incremental_diff",
            "description": "只读按需分页拉取当前 Git 工作区或指定提交区间的增量 Diff（自动跳过敏感文件，单页受行数/字符/Token 硬限，超限返回 next_start_line）。推荐先传 stat_only=true 看文件清单，再按 path 逐文件拉取。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "base_ref": {
                        "type": "string",
                        "description": "基线提交或分支引用（如胶囊给出的 Diff 基线或 HEAD~1；省略时自动取 HEAD 或 HEAD~1）"
                    },
                    "head_ref": {
                        "type": "string",
                        "description": "目标提交或分支引用（如 HEAD 或胶囊提交哈希；省略时对比工作区含未提交改动）"
                    },
                    "path": {
                        "type": "string",
                        "description": "可选单文件相对路径（推荐按文件清单逐文件按需拉取）"
                    },
                    "stat_only": {
                        "type": "boolean",
                        "description": "仅返回改动文件清单与增删行统计，不返回 Diff 正文（默认 false）"
                    },
                    "start_line": {
                        "type": "integer",
                        "description": "起始行号（从 1 开始，默认 1）",
                        "minimum": 1
                    },
                    "max_lines": {
                        "type": "integer",
                        "description": "单页最多返回行数（默认 120，范围 10-250）",
                        "minimum": 10,
                        "maximum": 250
                    },
                    "max_chars": {
                        "type": "integer",
                        "description": "单页最大字符数上限（默认 6000，范围 500-12000）",
                        "minimum": 500,
                        "maximum": 12000
                    }
                }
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
        },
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
        }
    ])
}

fn tool_definitions_for(diff_only: bool) -> Value {
    let all = tool_definitions();
    if !diff_only {
        return all;
    }
    let filtered: Vec<Value> = all
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.get("name").and_then(Value::as_str) == Some("read_incremental_diff"))
        .collect();
    Value::Array(filtered)
}

async fn handle_rpc(
    state: Arc<KbEndpointState>,
    headers: HeaderMap,
    payload: Value,
) -> Result<Response, StatusCode> {
    let id = payload.get("id").cloned();
    let method = payload.get("method").and_then(Value::as_str).unwrap_or("");

    // JSON-RPC Notification（无 id）直接返回 202
    if method == "notifications/initialized" || (id.is_none() && method.starts_with("notifications/")) {
        return Ok(StatusCode::ACCEPTED.into_response());
    }

    let fallback_tid = state
        .default_task_id
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let task_id = extract_task_id(&headers, &fallback_tid).to_string();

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
            "result": { "tools": tool_definitions_for(state.diff_only) }
        }),
        "tools/call" => {
            let params = payload.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match execute_tool(&state, &task_id, name, &args).await {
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

async fn execute_tool(state: &KbEndpointState, task_id: &str, name: &str, args: &Value) -> Result<String, String> {
    let local_root = state.local_root.clone();
    let overlays = state.overlays.clone();
    match name {
        "list_project_docs" => {
            let prefix = args
                .get("prefix")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let category = args
                .get("category")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let scope = args
                .get("scope")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|n| n as usize)
                .unwrap_or(40)
                .clamp(1, 80);
            let desc_for_cb = prefix
                .clone()
                .or_else(|| category.clone())
                .or_else(|| scope.clone())
                .unwrap_or_else(|| "*".into());
            let res = tokio::task::spawn_blocking(move || {
                knowledge::list_docs_l2(
                    local_root.as_deref(),
                    &overlays,
                    prefix.as_deref(),
                    category.as_deref(),
                    scope.as_deref(),
                    limit,
                )
            })
            .await
            .map_err(|e| format!("列目录失败：{e}"))?;
            if let Some(ref cb) = state.on_tool_call {
                cb(task_id, "list_project_docs", &desc_for_cb, res.estimated_tokens);
            }
            Ok(res.rendered)
        }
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
            let query_for_cb = query.clone();
            let res = tokio::task::spawn_blocking(move || {
                knowledge::search_docs_l2(local_root.as_deref(), &overlays, &query, category.as_deref(), limit)
            })
            .await
            .map_err(|e| format!("检索失败：{e}"))?;
            if let Some(ref cb) = state.on_tool_call {
                cb(task_id, "search_project_docs", &query_for_cb, res.estimated_tokens);
            }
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
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
            let dedup_key = (task_id.to_string(), format!("doc:{path}:{start_line}:{max_lines}"));
            if !force && state.seen_reads.lock().unwrap_or_else(|e| e.into_inner()).contains(&dedup_key) {
                return Ok(format!(
                    "[已去重] 本次任务已读取过 `{path}` 第 L{start_line} 起（最多 {max_lines} 行），请直接复用前文内容；如需重读请传 `force=true` 或调整 `start_line`。"
                ));
            }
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
            state.seen_reads.lock().unwrap_or_else(|e| e.into_inner()).insert(dedup_key);
            if let Some(ref cb) = state.on_expand {
                cb(task_id, &res.path, &res.title, res.estimated_tokens);
            }
            Ok(res.rendered)
        }
        "read_incremental_diff" => {
            let Some(root) = local_root else {
                return Err("当前任务未绑定本地 Git 工作区，无法拉取增量 Diff".into());
            };
            let force = args.get("force").and_then(Value::as_bool).unwrap_or(false);
            let req = IncrementalDiffRequest {
                base_ref: args.get("base_ref").and_then(Value::as_str).map(str::to_string),
                head_ref: args.get("head_ref").and_then(Value::as_str).map(str::to_string),
                path: args.get("path").and_then(Value::as_str).map(str::to_string),
                stat_only: args.get("stat_only").and_then(Value::as_bool).unwrap_or(false),
                start_line: args.get("start_line").and_then(Value::as_u64).map(|n| n as usize),
                max_lines: args.get("max_lines").and_then(Value::as_u64).map(|n| n as usize),
                max_chars: args.get("max_chars").and_then(Value::as_u64).map(|n| n as usize),
            };
            // 仅对明确指定 head_ref 的不可变提交范围做同任务去重（工作区动态改动每次实读）
            let dedup_key = req.head_ref.as_deref().map(|h| {
                (
                    task_id.to_string(),
                    format!(
                        "diff:{}:{}:{}:{}:{}",
                        req.base_ref.as_deref().unwrap_or(""),
                        h,
                        req.path.as_deref().unwrap_or(""),
                        req.stat_only,
                        req.start_line.unwrap_or(1)
                    ),
                )
            });
            if !force
                && let Some(ref key) = dedup_key
                && state.seen_reads.lock().unwrap_or_else(|e| e.into_inner()).contains(key)
            {
                return Ok(
                    "[已去重] 本次任务已拉取过该提交区间与分页的增量 Diff，请直接复用前文结果；如需翻页请调整 `start_line` 或传 `force=true`。".into(),
                );
            }
            let target_desc = req
                .path
                .clone()
                .or_else(|| match (&req.base_ref, &req.head_ref) {
                    (Some(b), Some(h)) => Some(format!("{b}..{h}")),
                    (Some(b), None) => Some(b.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| if req.stat_only { "stat".into() } else { "working_tree".into() });
            let page = tokio::task::spawn_blocking(move || capsule::read_incremental_diff(&root, &req))
                .await
                .map_err(|e| format!("拉取增量 Diff 失败：{e}"))??;
            if let Some(key) = dedup_key {
                state.seen_reads.lock().unwrap_or_else(|e| e.into_inner()).insert(key);
            }
            if let Some(ref cb) = state.on_tool_call {
                cb(
                    task_id,
                    "read_incremental_diff",
                    &target_desc,
                    knowledge::estimate_tokens(&page.rendered),
                );
            }
            Ok(page.rendered)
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
        assert_eq!(tools.len(), 4);
        assert_eq!(tools[0]["name"], "list_project_docs");
        assert!(tools.iter().any(|t| t["name"] == "read_incremental_diff"));

        // list_project_docs（折叠目录二级钻取）
        let list_docs_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc":"2.0","id":10,"method":"tools/call",
                "params":{"name":"list_project_docs","arguments":{"prefix":"docs/contracts"}}
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let list_txt = list_docs_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(list_txt.contains("docs/contracts/pay.md"), "{list_txt}");
        assert!(list_txt.contains("支付接口契约"), "{list_txt}");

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

    #[tokio::test]
    async fn kb_mcp_serves_paginated_incremental_diff_and_blocks_sensitive_files() {
        let dir = std::env::temp_dir().join(format!("dp-kbmcp-diff-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        crate::git::run(&dir, &["init", "-q", "-b", "main"]).unwrap();
        crate::git::run(&dir, &["config", "user.email", "t@example.com"]).unwrap();
        crate::git::run(&dir, &["config", "user.name", "Tester"]).unwrap();
        std::fs::write(dir.join("mod.rs"), "pub fn init() {}\n").unwrap();
        crate::git::run(&dir, &["add", "."]).unwrap();
        crate::git::run(&dir, &["commit", "-qm", "chore: init"]).unwrap();
        let base = crate::git::head_commit(&dir).unwrap();

        let mut body = String::from("pub fn init() {}\n");
        for i in 1..=90 {
            body.push_str(&format!("pub fn step_{i:02}() -> usize {{ {i} }}\n"));
        }
        std::fs::write(dir.join("mod.rs"), &body).unwrap();
        std::fs::write(dir.join(".env"), "TOKEN=changeme_mcp_secret\n").unwrap();
        crate::git::run(&dir, &["add", "."]).unwrap();
        crate::git::run(&dir, &["commit", "-qm", "feat: add steps"]).unwrap();
        let head = crate::git::head_commit(&dir).unwrap();

        let svc = KbMcpService::new();
        let url = svc.ensure_endpoint("task-diff", Some(dir.clone()), Vec::new()).await.unwrap();
        let http = reqwest::Client::new();

        // 1) stat_only
        let stat_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc": "2.0", "id": 10, "method": "tools/call",
                "params": {
                    "name": "read_incremental_diff",
                    "arguments": { "base_ref": base, "head_ref": head, "stat_only": true }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(stat_resp["result"]["isError"], false);
        let stat_txt = stat_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(stat_txt.contains("mod.rs"), "{stat_txt}");
        assert!(stat_txt.contains(".env"), "{stat_txt}");
        assert!(!stat_txt.contains("changeme_mcp_secret"));

        // 2) 分页拉取第 1 页与第 2 页
        let p1_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc": "2.0", "id": 11, "method": "tools/call",
                "params": {
                    "name": "read_incremental_diff",
                    "arguments": { "base_ref": base, "head_ref": head, "path": "mod.rs", "start_line": 1, "max_lines": 20, "max_chars": 800 }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(p1_resp["result"]["isError"], false);
        let p1_txt = p1_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(p1_txt.contains("[已分页：第 L1-"), "{p1_txt}");
        assert!(p1_txt.contains("start_line="), "{p1_txt}");

        let p2_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc": "2.0", "id": 12, "method": "tools/call",
                "params": {
                    "name": "read_incremental_diff",
                    "arguments": { "base_ref": base, "head_ref": head, "path": "mod.rs", "start_line": 21, "max_lines": 20, "max_chars": 800 }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(p2_resp["result"]["isError"], false);
        let p2_txt = p2_resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(p2_txt.contains("step_"), "{p2_txt}");
        assert_ne!(p1_txt, p2_txt);

        // 3) 敏感文件与路径穿越返回 isError=true
        let sec_resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc": "2.0", "id": 13, "method": "tools/call",
                "params": {
                    "name": "read_incremental_diff",
                    "arguments": { "base_ref": base, "head_ref": head, "path": ".env" }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(sec_resp["result"]["isError"], true);

        // 4) 免仓库任务（local_root=None）返回友好错误
        let empty_url = svc.ensure_endpoint("task-empty", None, Vec::new()).await.unwrap();
        let no_repo_resp: Value = http
            .post(&empty_url)
            .json(&json!({
                "jsonrpc": "2.0", "id": 14, "method": "tools/call",
                "params": { "name": "read_incremental_diff", "arguments": {} }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(no_repo_resp["result"]["isError"], true);

        svc.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tool_call_callback_tracks_search_and_incremental_diff() {
        let dir = std::env::temp_dir().join(format!("dp-kbmcp-cb-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/pay.md"), "# 支付指南\n\n校验签名并幂等。\n").unwrap();

        let calls: Arc<Mutex<Vec<(String, String, String, usize)>>> = Arc::new(Mutex::new(Vec::new()));
        let cb_calls = calls.clone();
        let svc = KbMcpService::new();
        svc.set_tool_call_callback(Arc::new(move |tid, tool, target, tok| {
            cb_calls
                .lock()
                .unwrap()
                .push((tid.to_string(), tool.to_string(), target.to_string(), tok));
        }));
        let url = svc.ensure_endpoint("task-cb", Some(dir.clone()), Vec::new()).await.unwrap();
        let http = reqwest::Client::new();
        let _resp: Value = http
            .post(&url)
            .json(&json!({
                "jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": { "name": "search_project_docs", "arguments": { "query": "幂等" } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let logged = calls.lock().unwrap();
        assert_eq!(logged.len(), 1);
        assert_eq!(logged[0].0, "task-cb");
        assert_eq!(logged[0].1, "search_project_docs");
        assert_eq!(logged[0].2, "幂等");
        assert!(logged[0].3 > 0);

        svc.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn diff_only_mode_exposes_only_read_incremental_diff_tool() {
        let svc = KbMcpService::new();
        let url = svc
            .ensure_endpoint_scoped("task-diff-only", None, Vec::new(), true)
            .await
            .unwrap();
        let http = reqwest::Client::new();
        let resp: Value = http
            .post(&url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tools = resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], "read_incremental_diff");
        let schema_tokens = knowledge::estimate_tokens(&tools[0].to_string());
        let full_tokens = knowledge::estimate_tokens(&tool_definitions().to_string());
        assert!(schema_tokens <= 360 && schema_tokens * 2 < full_tokens, "单工具 schema 应较全套减半且 ≤360 tok，实际 {schema_tokens}/{full_tokens}");
        svc.shutdown().await;
    }

    #[tokio::test]
    async fn kb_mcp_shares_single_port_deterministic_url_and_routes_task_id_by_header() {
        let dir = std::env::temp_dir().join(format!("dp-kbmcp-p2-{}", devpulse_core::ids::new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/guide.md"), "# 指南\n\n第一段正文说明。\n").unwrap();

        let expanded: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let exp_cb = expanded.clone();
        let svc = KbMcpService::new();
        svc.set_expand_callback(Arc::new(move |tid, _path, _title, _tok| {
            exp_cb.lock().unwrap().push(tid.to_string());
        }));

        // 同一项目/工作区的两个不同任务必须复用完全相同的固定单端口与确定性 URL（不含 task_id）
        let url_a = svc.ensure_endpoint("task-a", Some(dir.clone()), Vec::new()).await.unwrap();
        let url_b = svc.ensure_endpoint("task-b", Some(dir.clone()), Vec::new()).await.unwrap();
        assert_eq!(url_a, url_b);
        assert!(!url_a.contains("task-a") && !url_a.contains("task-b"));
        assert!(url_a.contains("/mcp/kb/"));

        let http = reqwest::Client::new();
        // tools/list 严格按 ASCII 字典序排列
        let list_resp: Value = http
            .post(&url_a)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let names: Vec<&str> = list_resp["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["list_project_docs", "read_incremental_diff", "read_project_doc", "search_project_docs"]);

        // 通过 X-DevPulse-Task-Id Header 区分 task-a 与 task-b 的审计回调与按任务去重隔离
        let req_body = json!({
            "jsonrpc":"2.0","id":2,"method":"tools/call",
            "params":{"name":"read_project_doc","arguments":{"path":"docs/guide.md"}}
        });
        let ra: Value = http
            .post(&url_a)
            .header(crate::mcp_loopback::HEADER_TASK_ID, "task-a")
            .json(&req_body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!ra["result"]["content"][0]["text"].as_str().unwrap().contains("[已去重]"));

        // task-b 读取同一文档不受 task-a 去重影响，且回调归属 task-b
        let rb: Value = http
            .post(&url_b)
            .header(crate::mcp_loopback::HEADER_TASK_ID, "task-b")
            .json(&req_body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!rb["result"]["content"][0]["text"].as_str().unwrap().contains("[已去重]"));

        // task-a 再次重复读取则命中 task-a 自身去重
        let ra2: Value = http
            .post(&url_a)
            .header(crate::mcp_loopback::HEADER_TASK_ID, "task-a")
            .json(&req_body)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(ra2["result"]["content"][0]["text"].as_str().unwrap().contains("[已去重]"));

        assert_eq!(*expanded.lock().unwrap(), vec!["task-a".to_string(), "task-b".to_string()]);
        svc.shutdown().await;
        let _ = std::fs::remove_dir_all(&dir);
    }
}
