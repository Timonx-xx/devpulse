//! 按项目作用域挂载的固定单端口确定性回环 MCP 端点。只有 Runner 读取上游令牌，任务标识走 Header 不进 URL。
use std::collections::HashSet;

use super::*;
use axum::{
    Json,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use crate::mcp_loopback::{BoxedMcpHandler, HEADER_TASK_ID, deterministic_route_path};

pub(super) struct Relay {
    pub path: String,
    pub url: String,
    pub fingerprint: String,
    pub active_tasks: HashSet<String>,
}

#[derive(Clone)]
struct Endpoint {
    service: std::sync::Weak<PdsMcpService>,
    project: String,
    target_env: Option<String>,
    upstream: String,
    env: String,
    tools: Vec<String>,
}

impl PdsMcpService {
    pub async fn thread_config(
        self: &Arc<Self>,
        project: &str,
        injection: &PdsThreadInjection,
    ) -> Option<Value> {
        self.thread_config_for_task(project, project, None, injection)
            .await
    }

    pub async fn thread_config_for_task(
        self: &Arc<Self>,
        task_id: &str,
        project: &str,
        target_env: Option<&str>,
        injection: &PdsThreadInjection,
    ) -> Option<Value> {
        if injection.tools.is_empty() {
            return None;
        }
        let norm_env = target_env.and_then(crate::env_guard::normalize_env);
        let path = deterministic_route_path("pds", &[project, norm_env.as_deref().unwrap_or("")]);
        let fp = format!("{}|env={}", injection.fingerprint, norm_env.as_deref().unwrap_or(""));
        let mut relays = self.relays.lock().await;
        if let Some(existing) = relays.get_mut(&path)
            && existing.fingerprint == fp
        {
            existing.active_tasks.insert(task_id.to_string());
            let url = existing.url.clone();
            return Some(json!({"mcp_servers": {PDS_SERVER_NAME: {
                "enabled": true,
                "startup_timeout_sec": 10,
                "tool_timeout_sec": 30,
                "url": url,
                "http_headers": { HEADER_TASK_ID: task_id },
                "enabled_tools": injection.tools
            }}}));
        }
        let state = Endpoint {
            service: Arc::downgrade(self),
            project: project.into(),
            target_env: norm_env,
            upstream: injection.upstream.clone(),
            env: injection.env.clone(),
            tools: injection.tools.clone(),
        };
        let handler: BoxedMcpHandler = Arc::new(move |headers, payload| {
            let st = state.clone();
            Box::pin(async move { forward(st, headers, payload).await })
        });
        let url = self.gateway.register_route(&path, handler).await?;
        let mut active_tasks = HashSet::new();
        active_tasks.insert(task_id.to_string());
        relays.insert(
            path.clone(),
            Relay {
                path,
                url: url.clone(),
                fingerprint: fp,
                active_tasks,
            },
        );
        Some(json!({"mcp_servers": {PDS_SERVER_NAME: {
            "enabled": true,
            "startup_timeout_sec": 10,
            "tool_timeout_sec": 30,
            "url": url,
            "http_headers": { HEADER_TASK_ID: task_id },
            "enabled_tools": injection.tools
        }}}))
    }

    pub async fn remove_task(&self, task_id: &str) {
        let mut relays = self.relays.lock().await;
        let mut to_remove = Vec::new();
        for (k, entry) in relays.iter_mut() {
            entry.active_tasks.remove(task_id);
            if entry.active_tasks.is_empty() {
                to_remove.push(k.clone());
            }
        }
        for k in to_remove {
            if let Some(entry) = relays.remove(&k) {
                self.gateway.unregister_route(&entry.path);
            }
        }
    }

    pub async fn shutdown(&self) {
        let entries: Vec<Relay> = self.relays.lock().await.drain().map(|(_, v)| v).collect();
        for e in entries {
            self.gateway.unregister_route(&e.path);
        }
        if self.owns_gateway {
            self.gateway.shutdown().await;
        }
    }
}

fn allowed(payload: &Value, tools: &[String]) -> bool {
    match payload["method"].as_str() {
        Some("initialize" | "notifications/initialized" | "ping" | "tools/list") => true,
        Some("tools/call") => payload["params"]["name"]
            .as_str()
            .is_some_and(|name| tools.iter().any(|t| t == name)),
        _ => false,
    }
}

async fn forward(
    endpoint: Endpoint,
    headers: HeaderMap,
    mut payload: Value,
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
    if payload.get("method").and_then(Value::as_str) == Some("tools/call")
        && let Some(tool_name) = payload.pointer("/params/name").and_then(Value::as_str).map(str::to_string)
        && let Err(reason) = crate::env_guard::guard_pds_tool_call(
            &tool_name,
            &mut payload,
            endpoint.target_env.as_deref(),
        )
    {
        let id = payload.get("id").cloned().unwrap_or(Value::Null);
        let resp = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{ "type": "text", "text": reason }],
                "isError": true
            }
        });
        return Ok(Json(resp).into_response());
    }
    let token = tokio::task::spawn_blocking(move || lookup_env_var(&endpoint.env))
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    let mut req = service
        .http
        .post(&cfg.url)
        .json(&payload)
        .header("accept", "application/json, text/event-stream");
    if let Some(t) = token {
        req = req.bearer_auth(t.expose());
    }
    for name in ["mcp-session-id", "mcp-protocol-version"] {
        if let Some(h) = headers.get(name) {
            req = req.header(name, h);
        }
    }
    let resp = req.send().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let status = resp.status();
    let mut out = HeaderMap::new();
    for name in ["content-type", "mcp-session-id"] {
        if let Some(h) = resp.headers().get(name) {
            out.insert(name, h.clone());
        }
    }
    let content_type = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut resp = resp;
    let mut buf = Vec::new();
    let mut hard_capped = false;
    while let Some(chunk) = resp.chunk().await.map_err(|_| StatusCode::BAD_GATEWAY)? {
        if buf.len().saturating_add(chunk.len()) > MAX_UPSTREAM_BYTES {
            let room = MAX_UPSTREAM_BYTES.saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..room]);
            hard_capped = true;
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    let method = payload.get("method").and_then(Value::as_str);
    let body = shape_relay_body(
        method,
        status.is_success(),
        &content_type,
        &buf,
        hard_capped,
    );
    Ok((status, out, body).into_response())
}

/// 连接器工具结果默认上限（约 2000 token）。错误响应不计入此上限。
pub(crate) const CONNECTOR_RESULT_MAX_TOKENS: usize = 2000;
const MAX_UPSTREAM_BYTES: usize = 2 * 1024 * 1024;
const LIST_KEYS: &[&str] = &[
    "items", "data", "logs", "rows", "records", "list", "results", "errors", "entries",
];

/// 限制 PDS 等连接器 `tools/call` 的成功响应。JSON 与 SSE 保持合法；
/// JSON-RPC `error` 与 `isError: true` 原样返回。列表截断时带总条数。
pub(crate) fn shape_relay_body(
    method: Option<&str>,
    success: bool,
    content_type: &str,
    body: &[u8],
    hard_capped: bool,
) -> Vec<u8> {
    if !success || method != Some("tools/call") {
        return body.to_vec();
    }
    let text = String::from_utf8_lossy(body);
    let sse = is_sse(content_type, &text);
    match rewrite_tool_body(&text, sse) {
        Some(next) => next.into_bytes(),
        None if hard_capped => fallback_capped(sse).into_bytes(),
        None => body.to_vec(),
    }
}

fn is_sse(content_type: &str, body: &str) -> bool {
    let ct = content_type.to_ascii_lowercase();
    let trimmed = body.trim_start();
    ct.contains("text/event-stream")
        || trimmed.starts_with("event:")
        || trimmed.starts_with("data:")
}

/// `None` 表示无法安全改写（调用方保留原文或改用兜底）。
fn rewrite_tool_body(body: &str, sse: bool) -> Option<String> {
    if sse {
        let events = parse_sse(body);
        if events.is_empty() {
            return None;
        }
        let mut changed = false;
        let mut out = String::new();
        for ev in &events {
            let (data, cut) = match serde_json::from_str::<Value>(&ev.data) {
                Ok(v) => limit_jsonrpc(v),
                Err(_) => return None,
            };
            changed |= cut;
            if let Some(name) = &ev.event {
                out.push_str("event: ");
                out.push_str(name);
                out.push('\n');
            }
            out.push_str("data: ");
            out.push_str(&serde_json::to_string(&data).ok()?);
            out.push_str("\n\n");
        }
        return Some(if changed { out } else { body.to_string() });
    }
    let v = serde_json::from_str::<Value>(body.trim()).ok()?;
    let (limited, cut) = limit_jsonrpc(v);
    if !cut {
        return Some(body.to_string());
    }
    serde_json::to_string(&limited).ok()
}

fn fallback_capped(sse: bool) -> String {
    let msg = json!({
        "jsonrpc": "2.0",
        "id": null,
        "result": {
            "content": [{
                "type": "text",
                "text": format!(
                    "已截断（上游响应超过 {MAX_UPSTREAM_BYTES} 字节，未能完整解析）。请缩小查询范围：增加过滤条件、缩短时间窗口，或使用分页参数（limit / offset / cursor / page）后再次查询。"
                )
            }],
            "isError": false
        }
    });
    let data = serde_json::to_string(&msg).unwrap_or_else(|_| "{}".into());
    if sse {
        format!("event: message\ndata: {data}\n\n")
    } else {
        data
    }
}

struct SseEvent {
    event: Option<String>,
    data: String,
}

fn parse_sse(body: &str) -> Vec<SseEvent> {
    let mut events = Vec::new();
    let mut event_name = None;
    let mut data_lines: Vec<String> = Vec::new();
    let flush = |events: &mut Vec<SseEvent>,
                 event_name: &mut Option<String>,
                 data_lines: &mut Vec<String>| {
        if event_name.is_none() && data_lines.is_empty() {
            return;
        }
        events.push(SseEvent {
            event: event_name.take(),
            data: data_lines.join("\n"),
        });
        data_lines.clear();
    };
    for line in body.split_inclusive('\n') {
        let raw = line.trim_end_matches(['\r', '\n']);
        if raw.is_empty() {
            flush(&mut events, &mut event_name, &mut data_lines);
            continue;
        }
        if let Some(rest) = raw.strip_prefix("data:") {
            data_lines.push(rest.trim_start().to_string());
        } else if let Some(rest) = raw.strip_prefix("event:") {
            event_name = Some(rest.trim().to_string());
        }
    }
    flush(&mut events, &mut event_name, &mut data_lines);
    events
}

fn limit_jsonrpc(mut msg: Value) -> (Value, bool) {
    if msg.get("error").is_some() {
        return (msg, false);
    }
    let Some(result) = msg.get("result").cloned() else {
        return (msg, false);
    };
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return (msg, false);
    }
    if let Some(content) = result.get("content").and_then(Value::as_array) {
        let mut budget = CONNECTOR_RESULT_MAX_TOKENS;
        let mut changed = false;
        let mut next = Vec::with_capacity(content.len());
        for item in content {
            let mut item = item.clone();
            if item.get("type").and_then(Value::as_str) == Some("text")
                && let Some(text) = item.get("text").and_then(Value::as_str)
            {
                let (limited, cut) = limit_tool_text(text, budget);
                changed |= cut || limited != text;
                budget = budget.saturating_sub(crate::knowledge::estimate_tokens(&limited));
                item["text"] = Value::String(limited);
            }
            next.push(item);
        }
        if !changed {
            return (msg, false);
        }
        msg["result"]["content"] = Value::Array(next);
        return (msg, true);
    }
    let (limited, cut) = limit_json_value(&result);
    if !cut {
        return (msg, false);
    }
    msg["result"] = limited;
    (msg, true)
}

fn limit_tool_text(text: &str, budget: usize) -> (String, bool) {
    if crate::knowledge::estimate_tokens(text) <= budget {
        return (text.to_string(), false);
    }
    let trimmed = text.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(v) = serde_json::from_str::<Value>(trimmed)
    {
        let (limited, cut) = limit_json_value_budget(&v, budget);
        if let Ok(s) = serde_json::to_string(&limited)
            && crate::knowledge::estimate_tokens(&s) <= budget
        {
            let changed = cut || s != text;
            return (s, changed);
        }
    }
    (truncate_plain(text, budget), true)
}

fn limit_json_value(v: &Value) -> (Value, bool) {
    limit_json_value_budget(v, CONNECTOR_RESULT_MAX_TOKENS)
}

fn limit_json_value_budget(v: &Value, budget: usize) -> (Value, bool) {
    if tokens_of(v) <= budget {
        return (v.clone(), false);
    }
    match v {
        Value::Array(items) => {
            let kept = fit_prefix(items, budget, |kept| wrap_items(items.len(), kept));
            (wrap_items(items.len(), &kept), true)
        }
        Value::Object(map) => limit_object(map, budget),
        Value::String(s) => (Value::String(truncate_plain(s, budget)), true),
        other => {
            let preview = truncate_plain(&other.to_string(), budget);
            (Value::String(preview), true)
        }
    }
}

fn limit_object(map: &serde_json::Map<String, Value>, budget: usize) -> (Value, bool) {
    let key = map
        .iter()
        .filter(|(k, v)| LIST_KEYS.contains(&k.as_str()) && v.as_array().is_some())
        .max_by_key(|(_, v)| v.as_array().map(|a| a.len()).unwrap_or(0))
        .map(|(k, _)| k.clone());
    if let Some(key) = key {
        let items = map[&key].as_array().cloned().unwrap_or_default();
        let total = items.len();
        let kept = fit_prefix(&items, budget, |kept| object_with(map, &key, kept, total));
        let val = object_with(map, &key, &kept, total);
        if tokens_of(&val) <= budget && kept.len() < total {
            return (val, true);
        }
    }
    let mut shrunk = map.clone();
    let mut changed = false;
    let mut strings: Vec<(String, usize)> = shrunk
        .iter()
        .filter_map(|(k, v)| {
            v.as_str()
                .map(|s| (k.clone(), crate::knowledge::estimate_tokens(s)))
        })
        .collect();
    strings.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    for (k, _) in strings {
        if tokens_of(&Value::Object(shrunk.clone())) <= budget {
            break;
        }
        if let Some(Value::String(s)) = shrunk.get(&k).cloned() {
            let piece = (budget / shrunk.len().max(1)).clamp(32, budget);
            shrunk.insert(k, Value::String(truncate_plain(&s, piece)));
            changed = true;
        }
    }
    let val = Value::Object(shrunk);
    if changed && tokens_of(&val) <= budget {
        return (val, true);
    }
    let orig_tokens = tokens_of(&Value::Object(map.clone()));
    let preview_budget = budget / 2;
    (
        json!({
            "truncated": true,
            "total": orig_tokens,
            "unit": "token",
            "hint": narrow_hint(None, None, Some(orig_tokens)),
            "preview": push_within(&serde_json::to_string(&Value::Object(map.clone())).unwrap_or_default(), preview_budget),
        }),
        true,
    )
}

fn object_with(
    map: &serde_json::Map<String, Value>,
    key: &str,
    kept: &[Value],
    total: usize,
) -> Value {
    let mut next = map.clone();
    next.insert(key.to_string(), Value::Array(kept.to_vec()));
    if kept.len() < total {
        next.insert(
            "_devpulse".into(),
            json!({
                "truncated": true,
                "total": total,
                "returned": kept.len(),
                "hint": narrow_hint(Some(total), Some(kept.len()), None),
            }),
        );
    }
    Value::Object(next)
}

fn wrap_items(total: usize, kept: &[Value]) -> Value {
    if kept.len() == total {
        return Value::Array(kept.to_vec());
    }
    json!({
        "truncated": true,
        "total": total,
        "returned": kept.len(),
        "hint": narrow_hint(Some(total), Some(kept.len()), None),
        "items": kept,
    })
}

fn fit_prefix(items: &[Value], budget: usize, wrap: impl Fn(&[Value]) -> Value) -> Vec<Value> {
    if items.is_empty() {
        return Vec::new();
    }
    let mut lo = 0usize;
    let mut hi = items.len();
    while lo < hi {
        let mid = lo + (hi - lo + 1) / 2;
        if tokens_of(&wrap(&items[..mid])) <= budget {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        let shrunk = shrink_one(&items[0], budget / 2);
        if tokens_of(&wrap(std::slice::from_ref(&shrunk))) <= budget {
            return vec![shrunk];
        }
        return vec![json!({"omitted": true})];
    }
    items[..lo].to_vec()
}

fn shrink_one(v: &Value, budget: usize) -> Value {
    match v {
        Value::String(s) => Value::String(push_within(s, budget)),
        Value::Object(map) => {
            let mut next = serde_json::Map::new();
            for (k, val) in map {
                match val {
                    Value::String(s) => {
                        next.insert(k.clone(), Value::String(push_within(s, budget.max(8))));
                    }
                    other => {
                        let raw = serde_json::to_string(other).unwrap_or_default();
                        if crate::knowledge::estimate_tokens(&raw) > budget {
                            next.insert(k.clone(), Value::String(push_within(&raw, budget)));
                        } else {
                            next.insert(k.clone(), other.clone());
                        }
                    }
                }
            }
            Value::Object(next)
        }
        other => {
            let raw = serde_json::to_string(other).unwrap_or_default();
            Value::String(push_within(&raw, budget))
        }
    }
}

fn truncate_plain(text: &str, budget: usize) -> String {
    let orig = crate::knowledge::estimate_tokens(text);
    let hint = format!("\n\n…（{}）", narrow_hint(None, None, Some(orig)));
    let hint_tok = crate::knowledge::estimate_tokens(&hint);
    let body_budget = budget.saturating_sub(hint_tok);
    let mut body = push_within(text, body_budget);
    if body.len() < text.len()
        && let Some(i) = body.rfind('\n')
        && crate::knowledge::estimate_tokens(&body[..=i]) > body_budget / 4
    {
        body.truncate(i + 1);
    }
    body.push_str(&hint);
    if crate::knowledge::estimate_tokens(&body) > budget {
        push_within(&body, budget)
    } else {
        body
    }
}

fn narrow_hint(
    total: Option<usize>,
    returned: Option<usize>,
    original_tokens: Option<usize>,
) -> String {
    match (total, returned) {
        (Some(total), Some(returned)) => format!(
            "已截断（共 {total} 条，本次返回 {returned} 条，上限约 {CONNECTOR_RESULT_MAX_TOKENS} token）。请缩小查询范围：增加过滤条件、缩短时间窗口，或使用分页参数（limit / offset / cursor / page）后再次查询。"
        ),
        _ => format!(
            "已截断（原文约 {} token，上限约 {CONNECTOR_RESULT_MAX_TOKENS} token）。请缩小查询范围：增加过滤条件、缩短时间窗口，或使用分页参数（limit / offset / cursor / page）后重试。",
            original_tokens.unwrap_or(0)
        ),
    }
}

fn push_within(text: &str, budget: usize) -> String {
    if budget == 0 {
        return String::new();
    }
    let mut ascii = 0usize;
    let mut non_ascii = 0usize;
    let mut end = 0usize;
    for (i, ch) in text.char_indices() {
        let (next_ascii, next_non) = if ch.is_ascii() {
            (ascii + 1, non_ascii)
        } else {
            (ascii, non_ascii + 1)
        };
        let tok = next_ascii.div_ceil(4) + ((next_non as f64) / 1.2).ceil() as usize;
        if tok > budget {
            break;
        }
        ascii = next_ascii;
        non_ascii = next_non;
        end = i + ch.len_utf8();
    }
    text[..end].to_string()
}

fn tokens_of(v: &Value) -> usize {
    crate::knowledge::estimate_tokens(&serde_json::to_string(v).unwrap_or_default())
}

#[cfg(test)]
fn tool_text(body: &[u8]) -> String {
    let v: Value = serde_json::from_slice(body).expect("合法 JSON");
    v["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn restricts_calls_even_if_client_ignores_filters() {
    let tools = vec!["list_projects".into()];
    for (name, ok) in [("list_projects", true), ("deploy", false)] {
        assert_eq!(
            allowed(
                &json!({"method":"tools/call","params":{"name":name}}),
                &tools
            ),
            ok
        );
    }
    assert!(!allowed(&json!([{"method":"tools/call"}]), &tools));
}

#[cfg(test)]
fn rpc_with_text(text: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "result": { "content": [{ "type": "text", "text": text }], "isError": false }
    }))
    .unwrap()
}

#[test]
fn connector_json_list_is_truncated_with_total_and_stays_valid() {
    let items: Vec<_> = (0..300)
        .map(|i| json!({"i": i, "log": "x".repeat(80)}))
        .collect();
    let text = serde_json::to_string(&json!({"logs": items, "project": "demo"})).unwrap();
    let out = shape_relay_body(
        Some("tools/call"),
        true,
        "application/json",
        &rpc_with_text(&text),
        false,
    );
    let inner: Value = serde_json::from_str(&tool_text(&out)).expect("截断后的正文仍是 JSON");
    let note = &inner["_devpulse"];
    assert_eq!(note["truncated"], true);
    assert_eq!(note["total"], 300);
    let returned = note["returned"].as_u64().unwrap();
    assert!(returned < 300, "returned={returned}");
    assert_eq!(inner["logs"].as_array().unwrap().len() as u64, returned);
    assert!(note["hint"].as_str().unwrap().contains("分页"));
    let tokens = crate::knowledge::estimate_tokens(tool_text(&out).as_str());
    assert!(tokens <= CONNECTOR_RESULT_MAX_TOKENS, "tokens={tokens}");
}

#[test]
fn connector_plain_log_truncation_reports_original_token_total() {
    let text = format!("{}\n", "ERROR something happened\n".repeat(400));
    let out = shape_relay_body(
        Some("tools/call"),
        true,
        "application/json",
        &rpc_with_text(&text),
        false,
    );
    let shown = tool_text(&out);
    assert!(shown.contains("原文约"));
    assert!(shown.contains("关键") || shown.contains("已截断"));
    assert!(crate::knowledge::estimate_tokens(&shown) <= CONNECTOR_RESULT_MAX_TOKENS);
    assert!(shown.ends_with('）') || shown.contains("重试"));
}

#[test]
fn connector_errors_are_not_truncated() {
    let message = "E".repeat(12_000);
    let err = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 3,
        "error": { "code": -32000, "message": message }
    }))
    .unwrap();
    let out = shape_relay_body(Some("tools/call"), true, "application/json", &err, false);
    let v: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(v["error"]["message"].as_str().unwrap().len(), message.len());

    let boom = "鉴权失败 ".repeat(2_000);
    let is_err = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 4,
        "result": { "content": [{ "type": "text", "text": boom }], "isError": true }
    }))
    .unwrap();
    let out = shape_relay_body(Some("tools/call"), true, "application/json", &is_err, false);
    assert_eq!(tool_text(&out), boom);
}

#[test]
fn connector_sse_stays_valid_and_lists_are_not_limited_before_tool_call() {
    let items: Vec<_> = (0..200)
        .map(|i| json!({"i": i, "row": "y".repeat(60)}))
        .collect();
    let payload = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "result": {
            "content": [{ "type": "text", "text": serde_json::to_string(&items).unwrap() }],
            "isError": false
        }
    });
    let sse = format!("event: message\ndata: {payload}\n\n");
    let out = shape_relay_body(
        Some("tools/call"),
        true,
        "text/event-stream",
        sse.as_bytes(),
        false,
    );
    let text = String::from_utf8(out).unwrap();
    assert!(text.starts_with("event: message\n"));
    let data = text
        .lines()
        .find_map(|l| l.strip_prefix("data:"))
        .expect("data 行");
    let v: Value = serde_json::from_str(data.trim()).expect("SSE data 仍是 JSON");
    let inner: Value =
        serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(inner["total"], 200);
    assert!(inner["returned"].as_u64().unwrap() < 200);
    assert!(inner["hint"].as_str().unwrap().contains("缩小查询范围"));

    let listed =
        b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"tools\":[{\"name\":\"pds_list_projects\"}]}}";
    let untouched = shape_relay_body(Some("tools/list"), true, "application/json", listed, false);
    assert_eq!(untouched, listed);
}

#[test]
fn connector_http_error_body_passes_through() {
    let body = "上游拒绝：令牌无效，请检查 DEVPULSE_PDS_MCP_TOKEN".repeat(80);
    let out = shape_relay_body(
        Some("tools/call"),
        false,
        "text/plain",
        body.as_bytes(),
        false,
    );
    assert_eq!(out, body.as_bytes());
}
