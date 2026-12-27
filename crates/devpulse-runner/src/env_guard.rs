//! 运行态日志查询环境对齐与防默认生产（prod）守卫（P0 风险修复）。
//!
//! 规则：
//! - 严禁在未指定目标环境时默认查询生产环境（`prod`）；
//! - 提单或协作胶囊明确指定目标环境（如 `test` / `gray` / `staging`）时，日志查询必须与该环境对齐；
//! - `test` 等非生产单据对 `prod` 日志的查询默认拦截（返回明确错误，0 次穿透到上游），
//!   除非调用方显式声明 `cross_env_authorized: true` 的受控跨环境对照。

use serde_json::{Map, Value};

const ENV_ARG_KEYS: &[&str] = &[
    "environment",
    "env",
    "environment_key",
    "env_key",
    "stage",
];

/// 将环境名称归一化为规范标识（`prod` / `test` / `gray` / `staging` / `dev` 或小写安全串）。
pub fn normalize_env(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| matches!(c, '`' | '"' | '\'' | '(' | ')' | '[' | ']' | '（' | '）' | '：' | ':' | ',' | '，' | '。' | ';'));
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let mapped = match lower.as_str() {
        "prod" | "production" | "prd" | "online" | "release" | "live" => "prod",
        "test" | "testing" | "qa" | "sit" => "test",
        "gray" | "grey" | "canary" | "pre" | "preprod" => "gray",
        "staging" | "stg" | "uat" => "staging",
        "dev" | "develop" | "development" | "local" => "dev",
        _ => match trimmed {
            "生产" | "生产环境" | "线上" | "线上环境" => "prod",
            "测试" | "测试环境" => "test",
            "灰度" | "灰度环境" | "预发" | "预发环境" => "gray",
            "开发" | "开发环境" => "dev",
            _ => {
                if lower.len() <= 24
                    && lower
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
                {
                    return Some(lower);
                }
                return None;
            }
        },
    };
    Some(mapped.to_string())
}

pub fn is_prod_env(raw: &str) -> bool {
    normalize_env(raw).as_deref() == Some("prod")
}

/// 从任务标题、提单正文或胶囊上下文摘要中提取显式声明的目标环境；未声明返回 `None`（绝不默认 `prod`）。
pub fn extract_target_env_from_text(text: &str) -> Option<String> {
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        // 形如「目标环境：test」「环境：test」「部署：test · ...」「environment: test」「env=test」
        let prefixes = [
            "目标环境：",
            "目标环境:",
            "问题环境：",
            "问题环境:",
            "环境：",
            "环境:",
            "部署环境：",
            "部署环境:",
            "部署：",
            "部署:",
            "environment:",
            "environment=",
            "environment_key:",
            "environment_key=",
            "env:",
            "env=",
        ];
        let lower = line.to_ascii_lowercase();
        for p in prefixes {
            let stripped = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .unwrap_or(line)
                .trim();
            let s_lower = stripped.to_ascii_lowercase();
            if s_lower.starts_with(p) {
                let rest = stripped[p.len()..].trim();
                let first_token = rest
                    .split(|c: char| c.is_whitespace() || matches!(c, '·' | '|' | ',' | '，' | ';' | '；' | '/' | '（' | '('))
                    .next()
                    .unwrap_or("");
                if let Some(norm) = normalize_env(first_token) {
                    return Some(norm);
                }
            }
        }
        // 形如 `#H-42 · BUG-123 · test · 标题` 或 `[env:test]`
        if let Some(pos) = lower.find("[env:")
            && let Some(end) = lower[pos + 5..].find(']')
            && let Some(norm) = normalize_env(&line[pos + 5..pos + 5 + end])
        {
            return Some(norm);
        }
        if line.contains('·') {
            for seg in line.split('·').skip(1) {
                let candidate = seg.trim();
                if matches!(
                    candidate.to_ascii_lowercase().as_str(),
                    "test" | "testing" | "qa" | "sit" | "gray" | "canary" | "staging" | "stg" | "uat" | "dev" | "prod" | "production"
                ) && let Some(norm) = normalize_env(candidate)
                {
                    return Some(norm);
                }
            }
        }
    }
    None
}

/// 判断 MCP 工具名是否属于运行态日志 / 错误快照查询类工具。
pub fn is_log_or_error_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    let tokens: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    tokens.iter().any(|t| {
        matches!(
            *t,
            "log" | "logs" | "error" | "errors" | "loki" | "trace" | "traces" | "exception" | "exceptions"
        )
    }) || lower.contains("recent_error")
        || lower.contains("error_log")
}

/// 校验并按提单环境对齐 PDS / 外部 MCP 日志工具调用参数。
///
/// 返回 `Ok(true)` 表示参数已对齐或放行；`Err(msg)` 表示已拦截（严禁穿透到上游）。
pub fn guard_pds_tool_call(
    tool_name: &str,
    payload: &mut Value,
    ticket_env: Option<&str>,
) -> Result<(), String> {
    if !is_log_or_error_tool(tool_name) {
        return Ok(());
    }
    let ticket_norm = ticket_env.and_then(normalize_env);
    let params = payload
        .as_object_mut()
        .and_then(|o| o.get_mut("params"))
        .and_then(Value::as_object_mut);
    let Some(params) = params else {
        return Err("日志查询缺少调用参数".into());
    };
    if !params.get("arguments").is_some_and(Value::is_object) {
        params.insert("arguments".into(), Value::Object(Map::new()));
    }
    let args = params
        .get_mut("arguments")
        .and_then(Value::as_object_mut)
        .expect("arguments object");

    let cross_env_authorized = args
        .get("cross_env_authorized")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut found_key: Option<&'static str> = None;
    let mut found_val: Option<String> = None;
    for &k in ENV_ARG_KEYS {
        if let Some(s) = args.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
            found_key = Some(k);
            found_val = Some(s.to_string());
            break;
        }
    }

    match (found_val, ticket_norm) {
        (Some(raw_req), Some(expected)) => {
            let Some(req_norm) = normalize_env(&raw_req) else {
                return Err(format!("目标环境参数 `{raw_req}` 非法，请显式指定有效环境（如 `{expected}`）"));
            };
            if req_norm != expected && !cross_env_authorized {
                return Err(format!(
                    "已拦截跨环境日志查询：当前提单/任务目标环境为 `{expected}`，禁止未经授权查询 `{req_norm}` 日志；如需跨环境对照请先确认授权并分别查询。"
                ));
            }
            if let Some(k) = found_key {
                args.insert(k.to_string(), Value::String(req_norm));
            }
            Ok(())
        }
        (None, Some(expected)) => {
            // 调用方省略环境参数时，严格按提单环境自动对齐，防止上游默认回落 prod
            args.insert("environment".into(), Value::String(expected));
            Ok(())
        }
        (Some(raw_req), None) => {
            let Some(req_norm) = normalize_env(&raw_req) else {
                return Err(format!("目标环境参数 `{raw_req}` 非法，请显式指定有效环境（如 test/gray/prod）"));
            };
            if let Some(k) = found_key {
                args.insert(k.to_string(), Value::String(req_norm));
            }
            Ok(())
        }
        (None, None) => Err(
            "查询错误日志必须显式指定目标环境（如 `environment=\"test\"`），禁止省略环境参数或默认查询生产环境（prod）；若单据未指明环境，请先向提单人澄清。".into(),
        ),
    }
}

/// 从 LogQL 标签选择器 `{...}` 中提取环境类标签取值（`env` / `environment` / `stage` / `env_key`）。
pub fn extract_logql_env_matchers(query: &str) -> Vec<(String, String, String)> {
    let Some(start) = query.find('{') else {
        return Vec::new();
    };
    let rest = &query[start + 1..];
    let Some(end) = rest.find('}') else {
        return Vec::new();
    };
    let selector = &rest[..end];
    let mut out = Vec::new();
    for part in selector.split(',') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        for op in ["=~", "!~", "!=", "="] {
            if let Some(idx) = p.find(op) {
                let key = p[..idx].trim().to_ascii_lowercase();
                if matches!(key.as_str(), "env" | "environment" | "stage" | "env_key") {
                    let val = p[idx + op.len()..]
                        .trim()
                        .trim_matches(|c| c == '"' || c == '\'' || c == '`')
                        .to_string();
                    out.push((key, op.to_string(), val));
                }
                break;
            }
        }
    }
    out
}

/// 校验 Grafana/Loki 日志查询是否与提单/任务目标环境对齐，拦截默认或跨环境 `prod` 查询。
pub fn guard_loki_query_env(
    query: &str,
    explicit_env: Option<&str>,
    ticket_env: Option<&str>,
    require_explicit_env: bool,
) -> Result<(), String> {
    let ticket_norm = ticket_env.and_then(normalize_env);
    let explicit_norm = explicit_env
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            normalize_env(raw)
                .ok_or_else(|| format!("目标环境参数 `{raw}` 非法，请指定有效环境（如 test/gray/prod）"))
        })
        .transpose()?;
    let matchers = extract_logql_env_matchers(query);

    // 若同时传了 explicit_env 与 LogQL 标签，检查是否存在冲突
    if let Some(ref exp_arg) = explicit_norm {
        for (_, op, val) in &matchers {
            if op == "="
                && let Some(m_norm) = normalize_env(val)
                && &m_norm != exp_arg
            {
                return Err(format!(
                    "参数 `environment=\"{exp_arg}\"` 与 LogQL 中的环境标签 `{val}` 不一致，请对齐后再查。"
                ));
            }
        }
    }

    if let Some(ref expected) = ticket_norm {
        if let Some(ref exp_arg) = explicit_norm
            && exp_arg != expected
        {
            return Err(format!(
                "已拦截跨环境日志查询：当前提单/任务目标环境为 `{expected}`，禁止查询 `{exp_arg}` 日志。"
            ));
        }

        let mut has_positive_env_matcher = false;
        for (_, op, val) in &matchers {
            if matches!(op.as_str(), "=" | "=~") {
                has_positive_env_matcher = true;
                let low = val.to_ascii_lowercase();
                let mentions_prod = low.contains("prod") || low.contains("prd");
                if expected != "prod" && mentions_prod {
                    return Err(format!(
                        "已拦截生产日志查询：当前提单/任务目标环境为 `{expected}`，禁止在 LogQL 中查询生产环境（`{val}`）。"
                    ));
                }
                if op == "="
                    && let Some(m_norm) = normalize_env(val)
                    && &m_norm != expected
                {
                    return Err(format!(
                        "已拦截跨环境日志查询：当前提单/任务目标环境为 `{expected}`，LogQL 指定了 `{m_norm}`。"
                    ));
                }
            }
        }
        if !has_positive_env_matcher && explicit_norm.is_none() {
            return Err(format!(
                "当前提单/任务目标环境为 `{expected}`，请在 LogQL 中显式限定环境标签（如 `env=\"{expected}\"`）或传入 `environment=\"{expected}\"`，避免混入生产日志。"
            ));
        }
        return Ok(());
    }

    if require_explicit_env {
        let has_positive_env_matcher = matchers
            .iter()
            .any(|(_, op, val)| matches!(op.as_str(), "=" | "=~") && !val.is_empty());
        if explicit_norm.is_none() && !has_positive_env_matcher {
            return Err(
                "协作胶囊/提单任务查询日志必须显式指定目标环境（在 LogQL 中加 `env=\"...\"` 或传 `environment` 参数），禁止无环境约束查询或默认查生产环境（prod）。".into(),
            );
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalizes_and_extracts_ticket_env() {
        assert_eq!(normalize_env("TEST").as_deref(), Some("test"));
        assert_eq!(normalize_env("production").as_deref(), Some("prod"));
        assert_eq!(normalize_env("灰度").as_deref(), Some("gray"));
        assert!(is_prod_env("prod"));
        assert!(is_prod_env("生产环境"));
        assert!(!is_prod_env("test"));

        assert_eq!(
            extract_target_env_from_text("#H-42 · BUG-123 · test · 导出超时\n请排查").as_deref(),
            Some("test")
        );
        assert_eq!(
            extract_target_env_from_text("- 目标环境：gray\n- 服务：orders").as_deref(),
            Some("gray")
        );
        assert_eq!(extract_target_env_from_text("普通代码重构任务，无环境描述"), None);
    }

    #[test]
    fn pds_guard_aligns_ticket_env_and_forbids_default_prod() {
        // 1. 无环境且调用省略 env -> 拒绝（禁止默认 prod）
        let mut req = json!({"method": "tools/call", "params": {"name": "pds_error_logs", "arguments": {"minutes": 15}}});
        assert!(guard_pds_tool_call("pds_error_logs", &mut req, None).is_err());

        // 2. test 单据调用省略 env -> 自动对齐为 test（0 次 prod）
        let mut req_align = json!({"method": "tools/call", "params": {"name": "pds_error_logs", "arguments": {"minutes": 15}}});
        guard_pds_tool_call("pds_error_logs", &mut req_align, Some("test")).unwrap();
        assert_eq!(req_align["params"]["arguments"]["environment"], "test");

        // 3. test 单据试图显式查 prod -> 拦截
        let mut req_prod = json!({"method": "tools/call", "params": {"name": "pds_error_logs", "arguments": {"environment": "prod"}}});
        let err = guard_pds_tool_call("pds_error_logs", &mut req_prod, Some("test")).unwrap_err();
        assert!(err.contains("test") && err.contains("prod"), "{err}");

        // 4. 非日志类只读工具（如项目列表/版本）放行
        let mut req_ver = json!({"method": "tools/call", "params": {"name": "pds_list_projects", "arguments": {}}});
        guard_pds_tool_call("pds_list_projects", &mut req_ver, Some("test")).unwrap();
    }

    #[test]
    fn loki_guard_blocks_prod_on_test_ticket_and_unscoped_capsule() {
        // test 单据查 prod -> 拒
        assert!(
            guard_loki_query_env("{service=\"order-api\", env=\"prod\"} |= \"ERROR\"", None, Some("test"), true)
                .is_err()
        );
        // test 单据不带 env 标签 -> 拒
        assert!(
            guard_loki_query_env("{service=\"order-api\"} |= \"ERROR\"", None, Some("test"), true)
                .is_err()
        );
        // test 单据带 env="test" -> 放行
        assert!(
            guard_loki_query_env("{service=\"order-api\", env=\"test\"} |= \"ERROR\"", None, Some("test"), true)
                .is_ok()
        );
        // 无环境胶囊任务不带 env -> 拒
        assert!(
            guard_loki_query_env("{service=\"order-api\"} |= \"ERROR\"", None, None, true)
                .is_err()
        );
        // 显式传 environment="test" 且无冲突 -> 放行
        assert!(
            guard_loki_query_env("{service=\"order-api\"} |= \"ERROR\"", Some("test"), Some("test"), true)
                .is_ok()
        );
    }
}
