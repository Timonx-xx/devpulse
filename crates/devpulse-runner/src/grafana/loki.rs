//! Grafana / Loki 只读 HTTP 客户端与 L2 按需检索格式化器。
//!
//! 严格约束：
//! - 全程仅发起 HTTP `GET` 只读查询（数据源枚举、Loki `labels`、`label/{name}/values`、`query_range`），
//!   绝不调用任何写/推送/管理接口。
//! - 严格限条数、限时间窗、限单行长度与 L2 总 Token 预算（默认 ≤ 2,400 tokens），避免日志刷爆上下文。
//! - 所有返回日志与错误信息均经过脱敏处理，绝不泄露 Grafana 只读令牌。

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::secrets::redact_grafana_text;
use crate::knowledge::estimate_tokens;

pub const DEFAULT_MAX_LINES: usize = 100;
pub const MIN_MAX_LINES: usize = 10;
pub const HARD_MAX_LINES: usize = 200;
pub const DEFAULT_QUERY_LIMIT: usize = 50;

pub const DEFAULT_WINDOW_MINUTES: u64 = 30;
pub const DEFAULT_MAX_WINDOW_MINUTES: u64 = 360; // 6h
pub const MIN_WINDOW_MINUTES: u64 = 5;
pub const HARD_MAX_WINDOW_MINUTES: u64 = 1440; // 24h

pub const MAX_LOGQL_LEN: usize = 2048;
pub const MAX_LINE_CHARS: usize = 500;
pub const DEFAULT_L2_LOG_MAX_TOKENS: usize = 2_400;
pub const MAX_LABEL_VALUES: usize = 50;
pub const MAX_LABELS_DISPLAY: usize = 100;

/// Grafana 中发现的 Loki 数据源。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GrafanaDatasource {
    pub uid: String,
    #[serde(default)]
    pub id: Option<i64>,
    pub name: String,
    #[serde(default = "default_loki_type")]
    pub ds_type: String,
    #[serde(default)]
    pub is_default: bool,
}

fn default_loki_type() -> String {
    "loki".to_string()
}

/// 生效的 L2 日志查询限额配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LokiQueryLimits {
    pub default_window_minutes: u64,
    pub max_window_minutes: u64,
    pub max_lines: usize,
}

impl Default for LokiQueryLimits {
    fn default() -> Self {
        Self {
            default_window_minutes: DEFAULT_WINDOW_MINUTES,
            max_window_minutes: DEFAULT_MAX_WINDOW_MINUTES,
            max_lines: DEFAULT_MAX_LINES,
        }
    }
}

impl LokiQueryLimits {
    pub fn clamped(default_window_minutes: u64, max_window_minutes: u64, max_lines: usize) -> Self {
        let max_w = max_window_minutes.clamp(MIN_WINDOW_MINUTES, HARD_MAX_WINDOW_MINUTES);
        let def_w = default_window_minutes.clamp(MIN_WINDOW_MINUTES, max_w);
        let max_l = max_lines.clamp(MIN_MAX_LINES, HARD_MAX_LINES);
        Self {
            default_window_minutes: def_w,
            max_window_minutes: max_w,
            max_lines: max_l,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LokiQueryParams {
    pub query: String,
    pub since_minutes: Option<u64>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub limit: Option<usize>,
    pub direction: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LokiQueryOutput {
    pub rendered: String,
    pub returned_lines: usize,
    pub total_fetched: usize,
    pub truncated_by_budget: bool,
    pub window_clamped: bool,
    pub limit_clamped: bool,
    pub effective_window_minutes: u64,
    pub effective_limit: usize,
    pub estimated_tokens: usize,
}

/// 校验 Loki 数据源 UID（避免路径穿越或注入）。
pub fn is_valid_datasource_uid(uid: &str) -> bool {
    let s = uid.trim();
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// 校验 Loki 标签名（Prometheus/Loki 标签规则：`[a-zA-Z_][a-zA-Z0-9_]*`）。
pub fn is_valid_label_name(label: &str) -> bool {
    let mut chars = label.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && label.len() <= 128
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// 发现 Grafana 中的所有 Loki 数据源。
///
/// 优先请求 `GET /api/datasources`；若只读 Viewer 令牌收到 403，则自动回退至
/// `GET /api/frontend/settings` 解析 `datasources` 映射，确保最小只读权限令牌也能选数据源。
pub async fn discover_loki_datasources(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    timeout: Duration,
) -> Result<Vec<GrafanaDatasource>, String> {
    let ds_url = format!("{}/api/datasources", base_url.trim_end_matches('/'));
    let resp = http
        .get(&ds_url)
        .timeout(timeout)
        .bearer_auth(token)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("无法连接 Grafana 服务：{}", redact_grafana_text(&e.to_string(), Some(token), Some(base_url))))?;

    let status = resp.status();
    if status.as_u16() == 401 {
        return Err("Grafana 鉴权失败（HTTP 401）：请检查只读令牌是否有效或已过期".into());
    }
    if status.as_u16() == 403 {
        // Viewer 权限常见：无 /api/datasources 列表权限，回退 /api/frontend/settings
        return discover_from_frontend_settings(http, base_url, token, timeout).await;
    }
    let body = resp
        .text()
        .await
        .map_err(|e| format!("读取 Grafana 数据源列表失败：{}", redact_grafana_text(&e.to_string(), Some(token), Some(base_url))))?;
    if !status.is_success() {
        let preview: String = redact_grafana_text(body.trim(), Some(token), Some(base_url))
            .chars()
            .take(240)
            .collect();
        return Err(if preview.is_empty() {
            format!("Grafana 返回异常状态 HTTP {}", status.as_u16())
        } else {
            format!("Grafana 返回 HTTP {}：{}", status.as_u16(), preview)
        });
    }
    let val: Value = serde_json::from_str(&body)
        .map_err(|e| format!("Grafana /api/datasources 响应不是合法 JSON：{e}"))?;
    let arr = val
        .as_array()
        .ok_or_else(|| "Grafana /api/datasources 响应格式异常（预期数组）".to_string())?;
    Ok(extract_loki_datasources_from_array(arr))
}

async fn discover_from_frontend_settings(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    timeout: Duration,
) -> Result<Vec<GrafanaDatasource>, String> {
    let settings_url = format!("{}/api/frontend/settings", base_url.trim_end_matches('/'));
    let resp = http
        .get(&settings_url)
        .timeout(timeout)
        .bearer_auth(token)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("无法连接 Grafana 服务：{}", redact_grafana_text(&e.to_string(), Some(token), Some(base_url))))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("读取 Grafana 前端配置失败：{}", redact_grafana_text(&e.to_string(), Some(token), Some(base_url))))?;
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(format!(
            "Grafana 令牌权限不足（HTTP {}）：需至少具备只读 Viewer 与数据源读取权限",
            status.as_u16()
        ));
    }
    if !status.is_success() {
        let preview: String = redact_grafana_text(body.trim(), Some(token), Some(base_url))
            .chars()
            .take(240)
            .collect();
        return Err(format!("Grafana 返回 HTTP {}：{}", status.as_u16(), preview));
    }
    let val: Value = serde_json::from_str(&body)
        .map_err(|e| format!("Grafana /api/frontend/settings 响应不是合法 JSON：{e}"))?;
    let map = val
        .get("datasources")
        .and_then(Value::as_object)
        .ok_or_else(|| "Grafana 响应中未找到 datasources 字段".to_string())?;
    let items: Vec<Value> = map.values().cloned().collect();
    Ok(extract_loki_datasources_from_array(&items))
}

fn extract_loki_datasources_from_array(items: &[Value]) -> Vec<GrafanaDatasource> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let ds_type = item.get("type").and_then(Value::as_str).unwrap_or("");
        if !ds_type.eq_ignore_ascii_case("loki") {
            continue;
        }
        let Some(uid) = item.get("uid").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        if !seen.insert(uid.to_string()) {
            continue;
        }
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(uid)
            .to_string();
        let id = item.get("id").and_then(Value::as_i64);
        let is_default = item.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
        out.push(GrafanaDatasource {
            uid: uid.to_string(),
            id,
            name,
            ds_type: "loki".to_string(),
            is_default,
        });
    }
    out.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.name.cmp(&b.name)));
    out
}

fn proxy_loki_url(base_url: &str, datasource_uid: &str, subpath: &str) -> Result<url::Url, String> {
    let uid = datasource_uid.trim();
    if !is_valid_datasource_uid(uid) {
        return Err("Loki 数据源 UID 不合法".into());
    }
    let raw = format!(
        "{}/api/datasources/proxy/uid/{uid}/loki/api/v1/{subpath}",
        base_url.trim_end_matches('/')
    );
    url::Url::parse(&raw).map_err(|e| format!("构造 Loki 查询地址失败：{e}"))
}

async fn loki_get_json(
    http: &reqwest::Client,
    url: url::Url,
    token: &str,
    base_url: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let resp = http
        .get(url)
        .timeout(timeout)
        .bearer_auth(token)
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| format!("请求 Grafana/Loki 失败：{}", redact_grafana_text(&e.to_string(), Some(token), Some(base_url))))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .map_err(|e| format!("读取 Loki 响应失败：{}", redact_grafana_text(&e.to_string(), Some(token), Some(base_url))))?;
    if status.as_u16() == 401 || status.as_u16() == 403 {
        return Err(format!(
            "Grafana/Loki 鉴权或权限不足（HTTP {}）：请确认只读令牌有权查询该 Loki 数据源",
            status.as_u16()
        ));
    }
    if !status.is_success() {
        let preview: String = redact_grafana_text(body.trim(), Some(token), Some(base_url))
            .chars()
            .take(300)
            .collect();
        return Err(if preview.is_empty() {
            format!("Loki 返回错误状态 HTTP {}", status.as_u16())
        } else {
            format!("Loki 返回 HTTP {}：{}", status.as_u16(), preview)
        });
    }
    let val: Value = serde_json::from_str(&body)
        .map_err(|e| format!("Loki 响应不是合法 JSON：{e}"))?;
    if let Some(st) = val.get("status").and_then(Value::as_str)
        && st != "success"
    {
        let err = val
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("未知错误");
        return Err(format!(
            "Loki 查询失败：{}",
            redact_grafana_text(err, Some(token), Some(base_url))
        ));
    }
    Ok(val)
}

/// 探测指定 Loki 数据源是否可达并返回示例标签（最近 15 分钟）。
pub async fn probe_loki_datasource(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    datasource_uid: &str,
    now_ms: i64,
    timeout: Duration,
) -> Result<Vec<String>, String> {
    let mut url = proxy_loki_url(base_url, datasource_uid, "labels")?;
    let end_ns = ms_to_ns(now_ms);
    let start_ns = ms_to_ns(now_ms - 15 * 60 * 1000);
    url.query_pairs_mut()
        .append_pair("start", &start_ns.to_string())
        .append_pair("end", &end_ns.to_string());
    let val = loki_get_json(http, url, token, base_url, timeout).await?;
    let labels: Vec<String> = val
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .take(24)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(labels)
}

/// L2 工具：`loki_list_labels` — 列出指定时间窗内可用标签名。
pub async fn list_labels(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    datasource_uid: &str,
    since_minutes: Option<u64>,
    limits: LokiQueryLimits,
    now_ms: i64,
    timeout: Duration,
) -> Result<String, String> {
    let requested = since_minutes.unwrap_or(limits.default_window_minutes).max(1);
    let clamped = requested > limits.max_window_minutes;
    let eff_mins = requested.min(limits.max_window_minutes);
    let start_ms = now_ms - (eff_mins as i64) * 60_000;

    let mut url = proxy_loki_url(base_url, datasource_uid, "labels")?;
    url.query_pairs_mut()
        .append_pair("start", &ms_to_ns(start_ms).to_string())
        .append_pair("end", &ms_to_ns(now_ms).to_string());
    let val = loki_get_json(http, url, token, base_url, timeout).await?;
    let all: Vec<String> = val
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default();

    let total = all.len();
    let shown: Vec<&str> = all.iter().take(MAX_LABELS_DISPLAY).map(String::as_str).collect();
    let mut out = format!(
        "Loki 可用标签（数据源 `{datasource_uid}`，近 {eff_mins} 分钟{}，共 {total} 个）：\n",
        if clamped {
            format!("，已按上限 {} 分钟截断", limits.max_window_minutes)
        } else {
            String::new()
        }
    );
    if shown.is_empty() {
        out.push_str("（该时间窗内无日志标签）");
    } else {
        out.push_str(&shown.iter().map(|s| format!("`{s}`")).collect::<Vec<_>>().join("、"));
        if total > shown.len() {
            out.push_str(&format!("\n（仅展示前 {} 个，共 {total} 个）", shown.len()));
        }
    }
    Ok(out)
}

/// L2 工具：`loki_label_values` — 列出单个标签在时间窗内的取值。
pub async fn list_label_values(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    datasource_uid: &str,
    label: &str,
    since_minutes: Option<u64>,
    limit: Option<usize>,
    limits: LokiQueryLimits,
    now_ms: i64,
    timeout: Duration,
) -> Result<String, String> {
    let label = label.trim();
    if !is_valid_label_name(label) {
        return Err("参数 label 不合法：需以字母或下划线开头，仅含字母、数字与下划线".into());
    }
    let requested = since_minutes.unwrap_or(limits.default_window_minutes).max(1);
    let clamped = requested > limits.max_window_minutes;
    let eff_mins = requested.min(limits.max_window_minutes);
    let eff_limit = limit.unwrap_or(30).clamp(1, MAX_LABEL_VALUES);
    let start_ms = now_ms - (eff_mins as i64) * 60_000;

    let mut url = proxy_loki_url(base_url, datasource_uid, &format!("label/{label}/values"))?;
    url.query_pairs_mut()
        .append_pair("start", &ms_to_ns(start_ms).to_string())
        .append_pair("end", &ms_to_ns(now_ms).to_string());
    let val = loki_get_json(http, url, token, base_url, timeout).await?;
    let all: Vec<String> = val
        .get("data")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(|s| redact_grafana_text(s, Some(token), Some(base_url)))
                .collect()
        })
        .unwrap_or_default();

    let total = all.len();
    let shown: Vec<&str> = all.iter().take(eff_limit).map(String::as_str).collect();
    let mut out = format!(
        "Loki 标签 `{label}` 取值（近 {eff_mins} 分钟{}，共 {total} 个，展示前 {} 个）：\n",
        if clamped {
            format!("，已按上限 {} 分钟截断", limits.max_window_minutes)
        } else {
            String::new()
        },
        shown.len()
    );
    if shown.is_empty() {
        out.push_str("（该时间窗内无匹配取值）");
    } else {
        for v in shown {
            out.push_str("- ");
            out.push_str(&truncate_chars(v, 120));
            out.push('\n');
        }
        if total > eff_limit {
            out.push_str(&format!("（已按上限 {eff_limit} 条截断，共 {total} 个取值）"));
        }
    }
    Ok(out.trim_end().to_string())
}

/// L2 工具：`loki_query_logs` — 只读查询日志，严格执行时间窗、条数与 L2 Token 预算上限。
pub async fn query_logs(
    http: &reqwest::Client,
    base_url: &str,
    token: &str,
    datasource_uid: &str,
    params: &LokiQueryParams,
    limits: LokiQueryLimits,
    now_ms: i64,
    timeout: Duration,
) -> Result<LokiQueryOutput, String> {
    let query = params.query.trim();
    if query.is_empty() {
        return Err("参数 query（LogQL）不能为空，例如 `{app=\"api\"} |= \"error\"`".into());
    }
    if query.len() > MAX_LOGQL_LEN {
        return Err(format!("LogQL 查询长度超过上限（{MAX_LOGQL_LEN} 字符）"));
    }
    if !query.contains('{') || !query.contains('}') {
        return Err("LogQL 必须包含至少一个标签选择器，例如 `{service=\"order\"} |= \"timeout\"`".into());
    }

    let (start_ms, end_ms, window_clamped) = resolve_time_window(
        params.since_minutes,
        params.start.as_deref(),
        params.end.as_deref(),
        limits,
        now_ms,
    )?;
    let eff_window_minutes = ((end_ms - start_ms + 59_999) / 60_000).max(1) as u64;

    let default_limit = DEFAULT_QUERY_LIMIT.min(limits.max_lines);
    let req_limit = params.limit.unwrap_or(default_limit).max(1);
    let limit_clamped = req_limit > limits.max_lines;
    let eff_limit = req_limit.min(limits.max_lines);

    let direction = match params.direction.as_deref().map(str::trim) {
        None | Some("") | Some("backward") | Some("BACKWARD") => "backward",
        Some("forward") | Some("FORWARD") => "forward",
        Some(other) => {
            return Err(format!("不支持的 direction `{other}`，仅支持 `backward`（最新优先）或 `forward`"));
        }
    };

    let mut url = proxy_loki_url(base_url, datasource_uid, "query_range")?;
    url.query_pairs_mut()
        .append_pair("query", query)
        .append_pair("start", &ms_to_ns(start_ms).to_string())
        .append_pair("end", &ms_to_ns(end_ms).to_string())
        .append_pair("limit", &eff_limit.to_string())
        .append_pair("direction", direction);

    let val = loki_get_json(http, url, token, base_url, timeout).await?;
    let result_type = val
        .pointer("/data/resultType")
        .and_then(Value::as_str)
        .unwrap_or("streams");
    let results = val
        .pointer("/data/result")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut notes = Vec::new();
    if window_clamped {
        notes.push(format!("时间窗已按上限 {} 分钟截断", limits.max_window_minutes));
    }
    if limit_clamped {
        notes.push(format!("条数已按上限 {} 条截断", limits.max_lines));
    }
    let note_suffix = if notes.is_empty() {
        String::new()
    } else {
        format!("（{}）", notes.join("；"))
    };

    if result_type == "matrix" {
        return Ok(render_matrix_output(
            datasource_uid,
            query,
            start_ms,
            end_ms,
            eff_window_minutes,
            eff_limit,
            window_clamped,
            limit_clamped,
            &note_suffix,
            &results,
            token,
            base_url,
        ));
    }

    let mut entries: Vec<(i128, String, String)> = Vec::new();
    for stream_obj in &results {
        let labels_str = format_stream_labels(stream_obj.get("stream"));
        let Some(values) = stream_obj.get("values").and_then(Value::as_array) else {
            continue;
        };
        for pair in values {
            let Some(arr) = pair.as_array() else { continue };
            if arr.len() < 2 {
                continue;
            }
            let ts_ns = arr[0]
                .as_str()
                .and_then(|s| s.parse::<i128>().ok())
                .unwrap_or(0);
            let raw_line = arr[1].as_str().unwrap_or("");
            let clean_line = redact_grafana_text(raw_line, Some(token), Some(base_url))
                .replace('\r', "")
                .replace('\n', " ↵ ");
            let line = truncate_chars(clean_line.trim(), MAX_LINE_CHARS);
            entries.push((ts_ns, labels_str.clone(), line));
        }
    }

    if direction == "backward" {
        entries.sort_by(|a, b| b.0.cmp(&a.0));
    } else {
        entries.sort_by(|a, b| a.0.cmp(&b.0));
    }
    if entries.len() > eff_limit {
        entries.truncate(eff_limit);
    }

    let total_fetched = entries.len();
    let header = format!(
        "### Grafana/Loki 日志检索结果{note_suffix}\n\
         - 数据源：`{datasource_uid}`\n\
         - 查询：`{}`\n\
         - 时间窗：`{}` ~ `{}`（约 {eff_window_minutes} 分钟，方向：{direction}）\n\
         - 上限：最多 {eff_limit} 条，实际命中 {total_fetched} 条\n\n",
        truncate_chars(query, 240),
        format_utc_ms(start_ms),
        format_utc_ms(end_ms),
    );

    if entries.is_empty() {
        let rendered = format!("{header}（当前时间窗与查询条件下未命中日志；可尝试调整标签选择器或扩大时间窗）");
        let estimated_tokens = estimate_tokens(&rendered);
        return Ok(LokiQueryOutput {
            rendered,
            returned_lines: 0,
            total_fetched: 0,
            truncated_by_budget: false,
            window_clamped,
            limit_clamped,
            effective_window_minutes: eff_window_minutes,
            effective_limit: eff_limit,
            estimated_tokens,
        });
    }

    let mut rendered = header;
    let mut used_tokens = estimate_tokens(&rendered);
    let mut returned_lines = 0usize;
    let mut truncated_by_budget = false;

    for (ts_ns, labels, line) in &entries {
        let ts_ms = (*ts_ns / 1_000_000) as i64;
        let row = if labels.is_empty() {
            format!("[{}] {}\n", format_utc_ms(ts_ms), line)
        } else {
            format!("[{}] {} {}\n", format_utc_ms(ts_ms), labels, line)
        };
        let row_tokens = estimate_tokens(&row);
        if returned_lines > 0 && used_tokens + row_tokens > DEFAULT_L2_LOG_MAX_TOKENS {
            truncated_by_budget = true;
            break;
        }
        rendered.push_str(&row);
        used_tokens += row_tokens;
        returned_lines += 1;
    }

    if truncated_by_budget {
        let omitted = total_fetched.saturating_sub(returned_lines);
        rendered.push_str(&format!(
            "\n> [L2 预算截断] 已展示 {returned_lines}/{total_fetched} 条（省略 {omitted} 条，单次预算 ≤ {DEFAULT_L2_LOG_MAX_TOKENS} tokens）。建议追加关键词过滤（如 `|= \"err\"`）或缩短时间窗后再查。"
        ));
    }

    let estimated_tokens = estimate_tokens(&rendered);
    Ok(LokiQueryOutput {
        rendered,
        returned_lines,
        total_fetched,
        truncated_by_budget,
        window_clamped,
        limit_clamped,
        effective_window_minutes: eff_window_minutes,
        effective_limit: eff_limit,
        estimated_tokens,
    })
}

#[allow(clippy::too_many_arguments)]
fn render_matrix_output(
    datasource_uid: &str,
    query: &str,
    start_ms: i64,
    end_ms: i64,
    eff_window_minutes: u64,
    eff_limit: usize,
    window_clamped: bool,
    limit_clamped: bool,
    note_suffix: &str,
    results: &[Value],
    token: &str,
    base_url: &str,
) -> LokiQueryOutput {
    let mut rendered = format!(
        "### Grafana/Loki 指标聚合结果（matrix）{note_suffix}\n\
         - 数据源：`{datasource_uid}`\n\
         - 查询：`{}`\n\
         - 时间窗：`{}` ~ `{}`（约 {eff_window_minutes} 分钟）\n\
         - 命中序列数：{}\n\n",
        truncate_chars(query, 240),
        format_utc_ms(start_ms),
        format_utc_ms(end_ms),
        results.len()
    );
    let mut used = estimate_tokens(&rendered);
    let mut shown = 0usize;
    let mut truncated = false;

    for series in results.iter().take(eff_limit) {
        let metric = format_stream_labels(series.get("metric"));
        let pts = series.get("values").and_then(Value::as_array);
        let summary = match pts {
            Some(arr) if !arr.is_empty() => {
                let last = arr.last().and_then(Value::as_array);
                let latest_val = last
                    .and_then(|p| p.get(1))
                    .and_then(Value::as_str)
                    .unwrap_or("-");
                format!("{} 个采样点，最新值 {}", arr.len(), redact_grafana_text(latest_val, Some(token), Some(base_url)))
            }
            _ => "0 个采样点".to_string(),
        };
        let row = format!("- {metric}: {summary}\n");
        let rt = estimate_tokens(&row);
        if shown > 0 && used + rt > DEFAULT_L2_LOG_MAX_TOKENS {
            truncated = true;
            break;
        }
        rendered.push_str(&row);
        used += rt;
        shown += 1;
    }
    if truncated {
        rendered.push_str(&format!("\n> [L2 预算截断] 已展示 {shown}/{} 条序列。", results.len()));
    }
    let estimated_tokens = estimate_tokens(&rendered);
    LokiQueryOutput {
        rendered,
        returned_lines: shown,
        total_fetched: results.len(),
        truncated_by_budget: truncated,
        window_clamped,
        limit_clamped,
        effective_window_minutes: eff_window_minutes,
        effective_limit: eff_limit,
        estimated_tokens,
    }
}

fn format_stream_labels(stream: Option<&Value>) -> String {
    let Some(obj) = stream.and_then(Value::as_object) else {
        return String::new();
    };
    let mut ordered = BTreeMap::new();
    for (k, v) in obj {
        if let Some(s) = v.as_str() {
            ordered.insert(k.as_str(), s);
        }
    }
    if ordered.is_empty() {
        return String::new();
    }
    // 优先展示常用定位标签，最多 5 个，避免每行重复冗余标签消耗上下文预算
    const PRIORITY: &[&str] = &[
        "service", "service_name", "app", "env", "namespace", "container", "pod", "level", "severity", "job",
    ];
    let mut picked = Vec::new();
    for key in PRIORITY {
        if let Some(val) = ordered.remove(key) {
            picked.push(format!("{key}={}", truncate_chars(val, 40)));
            if picked.len() >= 5 {
                break;
            }
        }
    }
    if picked.len() < 5 {
        for (k, v) in ordered {
            picked.push(format!("{k}={}", truncate_chars(v, 40)));
            if picked.len() >= 5 {
                break;
            }
        }
    }
    format!("{{{}}}", picked.join(", "))
}

fn resolve_time_window(
    since_minutes: Option<u64>,
    start: Option<&str>,
    end: Option<&str>,
    limits: LokiQueryLimits,
    now_ms: i64,
) -> Result<(i64, i64, bool), String> {
    let max_span_ms = (limits.max_window_minutes as i64) * 60_000;
    let start_trimmed = start.map(str::trim).filter(|s| !s.is_empty());
    let end_trimmed = end.map(str::trim).filter(|s| !s.is_empty());

    let (mut start_ms, end_ms) = match (start_trimmed, end_trimmed) {
        (Some(s), Some(e)) => (parse_timestamp_ms(s)?, parse_timestamp_ms(e)?),
        (Some(s), None) => {
            let st = parse_timestamp_ms(s)?;
            let en = since_minutes
                .map(|m| st.saturating_add((m.max(1) as i64) * 60_000))
                .unwrap_or(now_ms)
                .min(now_ms);
            (st, en)
        }
        (None, Some(e)) => {
            let en = parse_timestamp_ms(e)?;
            let mins = since_minutes.unwrap_or(limits.default_window_minutes).max(1);
            (en.saturating_sub((mins as i64) * 60_000), en)
        }
        (None, None) => {
            let mins = since_minutes.unwrap_or(limits.default_window_minutes).max(1);
            (now_ms.saturating_sub((mins as i64) * 60_000), now_ms)
        }
    };

    if end_ms <= start_ms {
        return Err("结束时间必须晚于开始时间".into());
    }
    let mut clamped = false;
    if end_ms - start_ms > max_span_ms {
        start_ms = end_ms - max_span_ms;
        clamped = true;
    }
    Ok((start_ms, end_ms, clamped))
}

fn ms_to_ns(ms: i64) -> i128 {
    (ms as i128) * 1_000_000
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut chars = s.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…[截断]")
    } else {
        taken
    }
}

/// 解析时间戳：支持 RFC3339（如 `2026-12-24T06:00:00Z` / `2026-12-24T14:00:00+08:00`）、
/// Unix 秒（10 位）、毫秒（13 位）或纳秒（19 位）。
pub fn parse_timestamp_ms(raw: &str) -> Result<i64, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("时间戳不能为空".into());
    }
    if s.chars().all(|c| c.is_ascii_digit()) {
        let n: i128 = s.parse().map_err(|_| format!("无效的时间戳：{s}"))?;
        let ms = if n >= 1_000_000_000_000_000 {
            n / 1_000_000 // ns -> ms
        } else if n >= 1_000_000_000_000 {
            n // ms
        } else {
            n * 1_000 // s -> ms
        };
        return i64::try_from(ms).map_err(|_| format!("时间戳超出范围：{s}"));
    }
    parse_rfc3339_ms(s).ok_or_else(|| format!("无效的时间格式 `{s}`：请使用 RFC3339（如 2026-12-24T14:00:00+08:00）或 Unix 毫秒"))
}

fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    // YYYY-MM-DD[T| ]HH:MM:SS(.fff)?(Z|+HH:MM|-HH:MM)
    let b = s.as_bytes();
    if b.len() < 20 {
        return None;
    }
    if b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i32 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: u32 = s[11..13].parse().ok()?;
    let minute: u32 = s[14..16].parse().ok()?;
    let second: u32 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let mut rest = &s[19..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits_len == 0 {
            return None;
        }
        let frac = &after_dot[..digits_len];
        let mut padded = String::with_capacity(3);
        for ch in frac.chars().take(3) {
            padded.push(ch);
        }
        while padded.len() < 3 {
            padded.push('0');
        }
        millis = padded.parse().ok()?;
        rest = &after_dot[digits_len..];
    }
    let offset_secs: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else if rest.len() == 6 && (rest.starts_with('+') || rest.starts_with('-')) && rest.as_bytes()[3] == b':' {
        let sign: i64 = if rest.starts_with('+') { 1 } else { -1 };
        let oh: i64 = rest[1..3].parse().ok()?;
        let om: i64 = rest[4..6].parse().ok()?;
        if oh > 23 || om > 59 {
            return None;
        }
        sign * (oh * 3600 + om * 60)
    } else {
        return None;
    };

    let days = days_from_civil(year, month, day)?;
    let secs = days * 86_400 + (hour as i64) * 3600 + (minute as i64) * 60 + (second as i64) - offset_secs;
    Some(secs * 1000 + millis)
}

/// Howard Hinnant 算法：公历年月日 -> 距 1970-01-01 天数。
fn days_from_civil(y: i32, m: u32, d: u32) -> Option<i64> {
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if d < 1 || d > max_d {
        return None;
    }
    let y = (y as i64) - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m as i64) + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + (d as i64) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}

/// 格式化 Unix 毫秒为 `YYYY-MM-DD HH:MM:SS.mmmZ`。
pub fn format_utc_ms(ms: i64) -> String {
    let total_secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let y = y + if m <= 2 { 1 } else { 0 };
    format!("{y:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc3339_and_unix_timestamp_roundtrip() {
        let ms = parse_timestamp_ms("2026-12-24T14:30:00.125+08:00").unwrap();
        assert_eq!(format_utc_ms(ms), "2026-12-24 06:30:00.125Z");
        assert_eq!(parse_timestamp_ms("2026-12-24T06:30:00.125Z").unwrap(), ms);
        assert_eq!(parse_timestamp_ms("1700000000").unwrap(), 1_700_000_000_000);
        assert_eq!(parse_timestamp_ms("1700000000123").unwrap(), 1_700_000_000_123);
        assert!(parse_timestamp_ms("invalid").is_err());
    }

    #[test]
    fn clamps_time_window_to_configured_max() {
        let now = parse_timestamp_ms("2026-12-24T10:00:00Z").unwrap();
        let limits = LokiQueryLimits::clamped(30, 120, 50);
        let (s, e, clamped) = resolve_time_window(Some(999), None, None, limits, now).unwrap();
        assert!(clamped);
        assert_eq!(e - s, 120 * 60_000);

        let (s2, e2, clamped2) = resolve_time_window(Some(15), None, None, limits, now).unwrap();
        assert!(!clamped2);
        assert_eq!(e2 - s2, 15 * 60_000);
    }

    #[test]
    fn validates_datasource_uid_and_label_names() {
        assert!(is_valid_datasource_uid("loki-prod_01.main"));
        assert!(!is_valid_datasource_uid("../admin"));
        assert!(!is_valid_datasource_uid("uid?foo=bar"));
        assert!(is_valid_label_name("service_name"));
        assert!(!is_valid_label_name("123bad"));
        assert!(!is_valid_label_name("../etc"));
    }
}
