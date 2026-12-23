//! codex 额度状态（`account/rateLimits/read`）。
//!
//! 【凭据面】本模块是除登录探活外唯一触及账号信息的地方，边界如下：
//! - 请求由官方 `codex app-server` 用它自己的登录态发出，DevPulse 不接触令牌，也不读取凭据文件；
//! - 只取下方结构体列出的字段：窗口用量、重置时间、套餐与额度余额；账号标识、推广内容、
//!   重置券编号等其余字段在此丢弃，不进日志、不落库、不参与同步，也不上报团队中心；
//! - 只读：不兑换重置券，不修改任何账号设置。

use serde::Serialize;
use serde_json::{Value, json};

use crate::appserver::{AppServer, RpcError};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Window {
    pub used_percent: f64,
    pub minutes: Option<i64>,
    /// 毫秒时间戳
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Limit {
    pub id: String,
    pub name: Option<String>,
    pub windows: Vec<Window>,
    /// 官方报告的触限原因；为空表示未触限
    pub reached: Option<String>,
    pub credits_unlimited: bool,
    /// 有额外点数时的余额
    pub credits: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Quota {
    pub plan: Option<String>,
    /// 官方判断当前能否使用；为空表示未提供，不自行推断
    pub allowed: Option<bool>,
    pub limits: Vec<Limit>,
    /// 可用的重置券张数
    pub resets: i64,
    pub fetched_at: i64,
}

fn window(v: Option<&Value>) -> Option<Window> {
    let v = v?;
    Some(Window {
        used_percent: v.get("usedPercent")?.as_f64()?,
        minutes: v.get("windowDurationMins").and_then(Value::as_i64),
        resets_at: v.get("resetsAt").and_then(Value::as_i64).map(|s| s * 1000),
    })
}

fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

fn limit(id: &str, v: &Value) -> Limit {
    let credits = v.get("credits").filter(|c| !c.is_null());
    Limit {
        id: id.into(),
        name: text(v, "limitName"),
        windows: ["primary", "secondary"].iter().filter_map(|k| window(v.get(*k))).collect(),
        reached: text(v, "rateLimitReachedType").or_else(|| (v.get("spendControlReached").and_then(Value::as_bool) == Some(true)).then(|| "spend_control".into())),
        credits_unlimited: credits.and_then(|c| c.get("unlimited")).and_then(Value::as_bool).unwrap_or(false),
        credits: credits.filter(|c| c.get("hasCredits").and_then(Value::as_bool) == Some(true)).and_then(|c| text(c, "balance")),
    }
}

fn parse(v: &Value) -> Quota {
    let main = v.get("rateLimits").cloned().unwrap_or(Value::Null);
    let mut limits: Vec<Limit> = match v.get("rateLimitsByLimitId").and_then(Value::as_object).filter(|m| !m.is_empty()) {
        Some(m) => m.iter().map(|(k, x)| limit(k, x)).collect(),
        None if main.is_object() => vec![limit(main.get("limitId").and_then(Value::as_str).unwrap_or("codex"), &main)],
        None => vec![],
    };
    limits.sort_by_key(|l| (l.id != "codex", l.id.clone()));
    Quota {
        plan: text(&main, "planType"),
        allowed: v.get("ordinaryUsageAllowed").and_then(Value::as_bool),
        limits,
        resets: v.pointer("/rateLimitResetCredits/availableCount").and_then(Value::as_i64).unwrap_or(0),
        fetched_at: devpulse_core::ids::now_ms(),
    }
}

pub async fn read(server: &AppServer) -> Result<Quota, RpcError> {
    Ok(parse(&server.request("account/rateLimits/read", json!(null)).await?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_listed_fields() {
        let snap = json!({"limitId": "codex", "limitName": null, "primary": {"usedPercent": 7, "windowDurationMins": 300, "resetsAt": 1798006007}, "secondary": null,
            "credits": {"hasCredits": false, "unlimited": false, "balance": "0"}, "spendControlReached": false, "planType": "team", "rateLimitReachedType": null});
        let q = parse(&json!({"ordinaryUsageAllowed": true, "accountId": "acct-SECRET", "rateLimitUpsell": {"x": "SECRET"}, "rateLimits": snap,
            "rateLimitsByLimitId": {"a_other": {"primary": {"usedPercent": 100}, "rateLimitReachedType": "rate_limit_reached"}, "codex": snap},
            "rateLimitResetCredits": {"availableCount": 1, "credits": [{"id": "SECRET"}]}}));
        assert_eq!((q.plan.as_deref(), q.allowed, q.resets, q.limits.len()), (Some("team"), Some(true), 1, 2));
        let c = &q.limits[0];
        assert_eq!((c.id.as_str(), c.windows.len(), c.windows[0].resets_at, c.credits.as_deref(), c.reached.as_deref()), ("codex", 1, Some(1_798_006_007_000), None, None));
        assert_eq!(q.limits[1].reached.as_deref(), Some("rate_limit_reached"));
        assert!(!serde_json::to_string(&q).unwrap().contains("SECRET"));
        // 旧版只返回单一快照
        assert_eq!(parse(&json!({"rateLimits": snap})).limits.len(), 1);
    }
}
