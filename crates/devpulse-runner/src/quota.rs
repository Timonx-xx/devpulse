//! 多 Agent 额度状态查询（Codex / Antigravity / Claude Code 等）。
//!
//! 【凭据面红线】本模块是除登录探活外唯一触及账号额度信息的地方，边界如下：
//! - 所有查询均由各官方 CLI / App-Server 用其自身登录态发出，DevPulse 绝不接触令牌，也不读取任何凭据文件；
//! - 只保留下方结构体白名单列出的字段：窗口剩余/已用比例、窗口时长、重置时间、套餐等级、额外点数/重置券计数；
//!   账号标识（email/accountId/orgId/orgName）、推广文案、重置券编号等其余字段全部丢弃，
//!   不进日志、不落库、不参与同步，也不上报团队中心；
//! - 全部只读：不兑换重置券，不修改任何账号设置。

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Value, json};

use crate::appserver::{AppServer, RpcError};
use crate::env::{quiet_tokio, tool_path};

// ------------------------------------------------------------------ Codex 单体兼容结构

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

// ------------------------------------------------------------------ 统一多 Agent 额度卡片结构

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentQuotaWindow {
    /// 窗口所属模型分组（如 Antigravity 的 "Gemini Models" / Codex 多配额组）；单组时为空。
    pub group: Option<String>,
    /// 窗口长度（分钟），例如 300（5 小时）、10080（每周）。
    pub minutes: i64,
    /// 已用百分比（0..=100）。
    pub used_percent: f64,
    /// 剩余百分比（0..=100），由官方已用/剩余比例换算。
    pub left_percent: i64,
    /// 重置时间（毫秒 Unix 时间戳）；未开始计时时为空。
    pub resets_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaStatus {
    /// 已读取到真实额度窗口
    Ok,
    /// 上次读取到的窗口均已过重置时间，待下次查询或运行后刷新
    Stale,
    /// 协议支持额度上报，但当前尚未读取到（例如未登录订阅或尚未运行过会话）
    NotYet,
    /// 暂无官方合规余量查询支持（如 Gemini CLI）
    NoCompliantQuery,
    /// 该 Agent 不提供官方额度查询
    Unsupported,
    /// 查询过程出错（仅展示精简报错，不含凭据）
    Error,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AgentQuotaCard {
    pub agent: String,
    pub name: String,
    pub plan: Option<String>,
    pub allowed: Option<bool>,
    pub reached: Option<String>,
    pub status: QuotaStatus,
    pub error: Option<String>,
    pub windows: Vec<AgentQuotaWindow>,
    pub credits_unlimited: bool,
    pub credits: Option<String>,
    pub resets: i64,
    pub observed_at: Option<i64>,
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
    v.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn limit(id: &str, v: &Value) -> Limit {
    let credits = v.get("credits").filter(|c| !c.is_null());
    Limit {
        id: id.into(),
        name: text(v, "limitName"),
        windows: ["primary", "secondary"].iter().filter_map(|k| window(v.get(*k))).collect(),
        reached: text(v, "rateLimitReachedType").or_else(|| {
            (v.get("spendControlReached").and_then(Value::as_bool) == Some(true)).then(|| "spend_control".into())
        }),
        credits_unlimited: credits.and_then(|c| c.get("unlimited")).and_then(Value::as_bool).unwrap_or(false),
        credits: credits
            .filter(|c| c.get("hasCredits").and_then(Value::as_bool) == Some(true))
            .and_then(|c| text(c, "balance")),
    }
}

fn parse_codex(v: &Value) -> Quota {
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
    Ok(parse_codex(&server.request("account/rateLimits/read", json!(null)).await?))
}

/// 将 Codex `Quota` 转换为统一的多 Agent 额度卡片。
pub fn codex_to_card(q: &Quota, name: &str, now_ms: i64) -> AgentQuotaCard {
    let multi_group = q.limits.len() > 1;
    let mut raw_windows = Vec::new();
    let mut reached = None;
    let mut credits_unlimited = false;
    let mut credits = None;

    for l in &q.limits {
        if reached.is_none() && l.reached.is_some() {
            reached = l.reached.clone();
        }
        if l.credits_unlimited {
            credits_unlimited = true;
        }
        if credits.is_none() && l.credits.is_some() {
            credits = l.credits.clone();
        }
        let grp = if multi_group {
            Some(l.name.clone().unwrap_or_else(|| if l.id == "codex" { "Codex".into() } else { l.id.clone() }))
        } else {
            None
        };
        for w in &l.windows {
            let used = w.used_percent.clamp(0.0, 100.0);
            let left = (100.0 - used).round().clamp(0.0, 100.0) as i64;
            raw_windows.push(AgentQuotaWindow {
                group: grp.clone(),
                minutes: w.minutes.unwrap_or(300),
                used_percent: used,
                left_percent: left,
                resets_at: w.resets_at,
            });
        }
    }

    let had_any = !raw_windows.is_empty();
    let mut windows: Vec<AgentQuotaWindow> =
        raw_windows.into_iter().filter(|w| w.resets_at.is_none_or(|ts| ts > now_ms)).collect();
    sort_windows(&mut windows);

    let status = if !windows.is_empty() {
        QuotaStatus::Ok
    } else if had_any {
        QuotaStatus::Stale
    } else {
        QuotaStatus::NotYet
    };

    AgentQuotaCard {
        agent: "codex".into(),
        name: name.into(),
        plan: q.plan.clone(),
        allowed: q.allowed,
        reached,
        status,
        error: None,
        windows,
        credits_unlimited,
        credits,
        resets: q.resets,
        observed_at: Some(q.fetched_at),
    }
}

/// 解析官方 `agy usage --json` 输出（严格白名单：只取模型分组名、窗口类型、剩余比例与重置时间）。
pub fn parse_agy_usage_json(raw: &str, name: &str, now_ms: i64) -> Result<AgentQuotaCard, String> {
    let v: Value = serde_json::from_str(raw.trim()).map_err(|e| format!("解析 agy usage 输出失败：{e}"))?;
    let groups = v
        .pointer("/command/data/groups")
        .or_else(|| v.pointer("/data/groups"))
        .or_else(|| v.get("groups"))
        .and_then(Value::as_array)
        .ok_or_else(|| "agy usage 未返回额度分组数据".to_string())?;

    let mut raw_windows = Vec::new();
    for g in groups {
        let gname = text(g, "name");
        let Some(buckets) = g.get("buckets").and_then(Value::as_array) else { continue };
        for b in buckets {
            let Some(rem) = b.get("remaining_fraction").and_then(Value::as_f64) else { continue };
            let win_str = b.get("window").and_then(Value::as_str).unwrap_or("");
            let minutes = match win_str {
                "5h" | "five_hour" => 300,
                "weekly" | "7d" | "seven_day" => 10_080,
                "daily" | "24h" | "1d" => 1_440,
                "monthly" | "30d" => 43_200,
                _ => {
                    let id = b.get("id").and_then(Value::as_str).unwrap_or("");
                    if id.contains("5h") {
                        300
                    } else if id.contains("weekly") || id.contains("7d") {
                        10_080
                    } else {
                        300
                    }
                }
            };
            let resets_at = b.get("reset_time").and_then(Value::as_str).and_then(parse_rfc3339_ms);
            let rem_clamped = rem.clamp(0.0, 1.0);
            let used = ((1.0 - rem_clamped) * 100.0).clamp(0.0, 100.0);
            let left = (rem_clamped * 100.0).round().clamp(0.0, 100.0) as i64;
            raw_windows.push(AgentQuotaWindow {
                group: gname.clone(),
                minutes,
                used_percent: used,
                left_percent: left,
                resets_at,
            });
        }
    }

    let had_any = !raw_windows.is_empty();
    let mut windows: Vec<AgentQuotaWindow> =
        raw_windows.into_iter().filter(|w| w.resets_at.is_none_or(|ts| ts > now_ms)).collect();
    sort_windows(&mut windows);

    let status = if !windows.is_empty() {
        QuotaStatus::Ok
    } else if had_any {
        QuotaStatus::Stale
    } else {
        QuotaStatus::NotYet
    };

    Ok(AgentQuotaCard {
        agent: "antigravity".into(),
        name: name.into(),
        plan: None,
        allowed: None,
        reached: None,
        status,
        error: None,
        windows,
        credits_unlimited: false,
        credits: None,
        resets: 0,
        observed_at: Some(now_ms),
    })
}

/// 通过官方 `agy usage --json` 查询 Antigravity 额度（只读，绝不触碰凭据文件）。
pub async fn read_agy_quota(bin: &Path, name: &str) -> AgentQuotaCard {
    let now = devpulse_core::ids::now_ms();
    let fut = async {
        let mut cmd = tokio::process::Command::new(bin);
        quiet_tokio(&mut cmd);
        cmd.args(["usage", "--json"])
            .env("PATH", tool_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let out = cmd.output().await.map_err(|e| format!("启动 agy usage 失败：{e}"))?;
        let stdout = String::from_utf8_lossy(&out.stdout).to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if !out.status.success() {
            let msg = if !stderr.is_empty() {
                stderr.lines().next().unwrap_or("查询失败").chars().take(180).collect()
            } else {
                format!("agy usage 退出码 {:?}", out.status.code())
            };
            return Err(msg);
        }
        parse_agy_usage_json(&stdout, name, now)
    };
    match tokio::time::timeout(Duration::from_secs(10), fut).await {
        Ok(Ok(card)) => card,
        Ok(Err(err)) => error_card("antigravity", name, err),
        Err(_) => error_card("antigravity", name, "查询 Antigravity 额度超时".into()),
    }
}

/// 解析官方 `claude auth status` 输出（严格白名单：仅取 `loggedIn` 与 `planTier`/`subscriptionType`，丢弃邮箱/组织 ID）。
pub fn parse_claude_auth_plan(raw: &str) -> Option<(bool, Option<String>)> {
    let v: Value = serde_json::from_str(raw.trim()).ok()?;
    let logged_in = v.get("loggedIn").and_then(Value::as_bool).unwrap_or(false);
    let plan = text(&v, "planTier").or_else(|| text(&v, "subscriptionType"));
    Some((logged_in, plan))
}

/// 通过官方 `claude auth status` 查询套餐级别（只读，不读凭据文件、不留存邮箱与组织信息），并合并内存中观测到的真实窗口。
pub async fn read_claude_quota(
    bin: &Path,
    name: &str,
    observed: Option<(Vec<AgentQuotaWindow>, i64)>,
) -> AgentQuotaCard {
    let now = devpulse_core::ids::now_ms();
    let plan = match tokio::time::timeout(Duration::from_secs(6), async {
        let mut cmd = tokio::process::Command::new(bin);
        quiet_tokio(&mut cmd);
        cmd.args(["auth", "status"])
            .env("PATH", tool_path())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let out = cmd.output().await.ok()?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_claude_auth_plan(&stdout)
    })
    .await
    {
        Ok(Some((true, p))) => p,
        _ => None,
    };

    let (raw_windows, observed_at) = match observed {
        Some((ws, at)) => (ws, Some(at)),
        None => (Vec::new(), None),
    };
    let had_any = !raw_windows.is_empty();
    let mut windows: Vec<AgentQuotaWindow> =
        raw_windows.into_iter().filter(|w| w.resets_at.is_none_or(|ts| ts > now)).collect();
    sort_windows(&mut windows);

    let status = if !windows.is_empty() {
        QuotaStatus::Ok
    } else if had_any {
        QuotaStatus::Stale
    } else {
        QuotaStatus::NotYet
    };

    AgentQuotaCard {
        agent: "claude".into(),
        name: name.into(),
        plan,
        allowed: None,
        reached: None,
        status,
        error: None,
        windows,
        credits_unlimited: false,
        credits: None,
        resets: 0,
        observed_at,
    }
}

pub fn static_status_card(agent: &str, name: &str, status: QuotaStatus) -> AgentQuotaCard {
    AgentQuotaCard {
        agent: agent.into(),
        name: name.into(),
        plan: None,
        allowed: None,
        reached: None,
        status,
        error: None,
        windows: Vec::new(),
        credits_unlimited: false,
        credits: None,
        resets: 0,
        observed_at: None,
    }
}

pub fn error_card(agent: &str, name: &str, err: String) -> AgentQuotaCard {
    AgentQuotaCard {
        agent: agent.into(),
        name: name.into(),
        plan: None,
        allowed: None,
        reached: None,
        status: QuotaStatus::Error,
        error: Some(err),
        windows: Vec::new(),
        credits_unlimited: false,
        credits: None,
        resets: 0,
        observed_at: None,
    }
}

/// 窗口按分组出现顺序 + 时长升序排列（5 小时在前，每周在后）。
fn sort_windows(windows: &mut [AgentQuotaWindow]) {
    let mut group_order: Vec<Option<String>> = Vec::new();
    for w in windows.iter() {
        if !group_order.contains(&w.group) {
            group_order.push(w.group.clone());
        }
    }
    windows.sort_by_key(|w| {
        let gi = group_order.iter().position(|g| g == &w.group).unwrap_or(usize::MAX);
        (gi, w.minutes)
    });
}

/// 卡片排序：有窗口的按最低剩余百分比升序排在最前，其余保持原顺序。
pub fn sort_cards(cards: &mut [AgentQuotaCard]) {
    cards.sort_by_key(|c| c.windows.iter().map(|w| w.left_percent).min().unwrap_or(101));
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuggestedAgent {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct QuotaExhaustedInfo {
    pub current_agent: String,
    pub current_agent_name: String,
    pub headline: String,
    pub detail: String,
    pub reset_hint: Option<String>,
    pub raw_error: String,
}

fn extract_reset_hint(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    for needle in ["resets at ", "reset at ", "try again in ", "retry after ", "retry-after:", "重置时间", "恢复时间"] {
        if let Some(pos) = lower.find(needle) {
            let slice = raw.get(pos..).unwrap_or("");
            let snippet: String = slice
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .chars()
                .take(80)
                .collect();
            if !snippet.is_empty() {
                return Some(snippet);
            }
        }
    }
    None
}

/// 识别各 Agent（Codex / Claude / Antigravity / Gemini / Grok / OpenCode / ACP）因额度耗尽或触及用量上限导致的失败。
/// 注意避免把普通代码报错（如行号含 429、变量名含 limit）误判为额度耗尽。
pub fn detect_quota_exhaustion(agent_id: &str, agent_name: &str, err_msg: &str) -> Option<QuotaExhaustedInfo> {
    let trimmed = err_msg.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();

    const STRONG_PATTERNS: &[&str] = &[
        "usage_limit_reached",
        "rate_limit_exceeded",
        "rate_limit_reached",
        "insufficient_quota",
        "quota_exceeded",
        "quota exceeded",
        "exceeded your current quota",
        "resource_exhausted",
        "hit your usage limit",
        "hit your limit",
        "usage cap reached",
        "credit balance is too low",
        "insufficient credits",
        "credits exhausted",
        "out of extra usage",
        "billing hard limit",
        "too many requests",
        "ratelimitexceeded",
        "额度已用完",
        "额度耗尽",
        "额度已耗尽",
        "额度不足",
        "配额已用尽",
        "配额不足",
        "达到用量上限",
        "用量上限",
        "触发限流",
    ];

    let is_strong = STRONG_PATTERNS.iter().any(|p| lower.contains(p));
    let has_http_429_token = [
        "http 429",
        "http/1.1 429",
        "http/2 429",
        "status 429",
        "status: 429",
        "status=429",
        "status_code: 429",
        "statuscode 429",
        "code 429",
        "code: 429",
        "error 429",
        "429 too many",
        "429 rate",
        "429 resource",
        "429 quota",
    ]
    .iter()
    .any(|p| lower.contains(p));
    let is_http_429 = has_http_429_token
        || (lower.contains("429") && (lower.contains("rate") || lower.contains("quota") || lower.contains("too many")))
        || (lower.contains("rate limit")
            && (lower.contains("exceed") || lower.contains("reach") || lower.contains("hit") || lower.contains("limit")))
        || (lower.contains("usage limit")
            && (lower.contains("exceed") || lower.contains("reach") || lower.contains("hit") || lower.contains("reset")));

    if !is_strong && !is_http_429 {
        return None;
    }

    let display_name = if agent_name.trim().is_empty() { agent_id } else { agent_name.trim() };
    let reset_hint = extract_reset_hint(trimmed);
    let headline = format!("{display_name} 额度已耗尽（触发用量或频率上限）");
    let detail = match &reset_hint {
        Some(h) => format!("{display_name} 当前无法继续执行（{h}），建议切换其他 Agent 或更换模型继续。"),
        None => format!("{display_name} 当前无法继续执行，建议切换其他已启用的 Agent 或更换模型继续。"),
    };
    let raw_error: String = trimmed.chars().take(400).collect();

    Some(QuotaExhaustedInfo {
        current_agent: agent_id.to_string(),
        current_agent_name: display_name.to_string(),
        headline,
        detail,
        reset_hint,
        raw_error,
    })
}

/// 无额外依赖解析 RFC 3339 UTC/偏移时间戳（如 `2026-12-28T09:43:40Z`）为毫秒 Unix 时间戳。
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    if !s.is_ascii() || s.len() < 20 {
        return None;
    }
    let b = s.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b't' && b[10] != b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = s[0..4].parse().ok()?;
    let month: u32 = s[5..7].parse().ok()?;
    let day: u32 = s[8..10].parse().ok()?;
    let hour: i64 = s[11..13].parse().ok()?;
    let min: i64 = s[14..16].parse().ok()?;
    let sec: i64 = s[17..19].parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec) {
        return None;
    }
    let mut rest = &s[19..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let frac_len = after_dot.bytes().take_while(|c| c.is_ascii_digit()).count();
        let frac = &after_dot[..frac_len];
        if !frac.is_empty() {
            let mut m = 0i64;
            for i in 0..3 {
                m = m * 10 + frac.as_bytes().get(i).map(|c| (c - b'0') as i64).unwrap_or(0);
            }
            millis = m;
        }
        rest = &after_dot[frac_len..];
    }
    let tz_offset_secs: i64 = if rest.eq_ignore_ascii_case("z") {
        0
    } else if rest.len() >= 6 && (rest.starts_with('+') || rest.starts_with('-')) && rest.as_bytes()[3] == b':' {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let th: i64 = rest[1..3].parse().ok()?;
        let tm: i64 = rest[4..6].parse().ok()?;
        sign * (th * 3600 + tm * 60)
    } else {
        return None;
    };
    let days = days_from_civil(year, month as i64, day as i64);
    let secs = days * 86_400 + hour * 3600 + min * 60 + sec - tz_offset_secs;
    Some(secs * 1000 + millis)
}

/// Howard Hinnant 算法：公历 (y, m, d) → 距 1970-01-01 的天数。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_listed_fields() {
        let snap = json!({"limitId": "codex", "limitName": null, "primary": {"usedPercent": 7, "windowDurationMins": 300, "resetsAt": 1798006007}, "secondary": null,
            "credits": {"hasCredits": false, "unlimited": false, "balance": "0"}, "spendControlReached": false, "planType": "team", "rateLimitReachedType": null});
        let q = parse_codex(&json!({"ordinaryUsageAllowed": true, "accountId": "acct-SECRET", "rateLimitUpsell": {"x": "SECRET"}, "rateLimits": snap,
            "rateLimitsByLimitId": {"a_other": {"primary": {"usedPercent": 100}, "rateLimitReachedType": "rate_limit_reached"}, "codex": snap},
            "rateLimitResetCredits": {"availableCount": 1, "credits": [{"id": "SECRET"}]}}));
        assert_eq!((q.plan.as_deref(), q.allowed, q.resets, q.limits.len()), (Some("team"), Some(true), 1, 2));
        let c = &q.limits[0];
        assert_eq!((c.id.as_str(), c.windows.len(), c.windows[0].resets_at, c.credits.as_deref(), c.reached.as_deref()), ("codex", 1, Some(1_798_006_007_000), None, None));
        assert_eq!(q.limits[1].reached.as_deref(), Some("rate_limit_reached"));
        assert!(!serde_json::to_string(&q).unwrap().contains("SECRET"));
        assert_eq!(parse_codex(&json!({"rateLimits": snap})).limits.len(), 1);
    }

    #[test]
    fn parses_agy_usage_json_with_groups_and_order() {
        let raw = r#"{
          "status":"SUCCESS",
          "command":{"name":"usage","data":{"groups":[
            {"name":"Gemini Models","buckets":[
              {"id":"gemini-weekly","window":"weekly","remaining_fraction":0.78179,"reset_time":"2026-12-28T09:43:40Z"},
              {"id":"gemini-5h","window":"5h","remaining_fraction":0.84287,"reset_time":"2026-12-23T12:34:13Z"}
            ]},
            {"name":"Claude and GPT models","buckets":[
              {"id":"3p-weekly","window":"weekly","remaining_fraction":1},
              {"id":"3p-5h","window":"5h","remaining_fraction":1}
            ]}
          ]}}
        }"#;
        let now = parse_rfc3339_ms("2026-12-23T09:00:00Z").unwrap();
        let card = parse_agy_usage_json(raw, "Antigravity", now).unwrap();
        assert_eq!(card.status, QuotaStatus::Ok);
        assert_eq!(card.windows.len(), 4);
        // 第一组内 5h 在 weekly 前
        assert_eq!(card.windows[0].group.as_deref(), Some("Gemini Models"));
        assert_eq!(card.windows[0].minutes, 300);
        assert_eq!(card.windows[0].left_percent, 84);
        assert_eq!(card.windows[1].minutes, 10_080);
        assert_eq!(card.windows[1].left_percent, 78);
        // 第二组未开始计时：resets_at 为 None，left 为 100
        assert_eq!(card.windows[2].group.as_deref(), Some("Claude and GPT models"));
        assert_eq!(card.windows[2].minutes, 300);
        assert_eq!(card.windows[2].left_percent, 100);
        assert_eq!(card.windows[2].resets_at, None);
    }

    #[test]
    fn claude_auth_whitelist_drops_email_and_org() {
        let raw = r#"{"loggedIn":true,"email":"SECRET@example.com","orgId":"org-SECRET","orgName":"SECRET Org","planTier":"pro"}"#;
        let (logged_in, plan) = parse_claude_auth_plan(raw).unwrap();
        assert!(logged_in);
        assert_eq!(plan.as_deref(), Some("pro"));
        let card = AgentQuotaCard {
            agent: "claude".into(),
            name: "Claude Code".into(),
            plan,
            allowed: None,
            reached: None,
            status: QuotaStatus::NotYet,
            error: None,
            windows: vec![],
            credits_unlimited: false,
            credits: None,
            resets: 0,
            observed_at: None,
        };
        assert!(!serde_json::to_string(&card).unwrap().contains("SECRET"));
    }

    #[test]
    fn rfc3339_parser_handles_utc_and_offset() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("1970-01-01T08:00:00+08:00"), Some(0));
        assert_eq!(parse_rfc3339_ms("2026-12-23T12:34:13.25Z"), Some(1_798_029_253_250));
        // 多字节 UTF-8 异常输入绝不触发字节切片 Panic
        assert_eq!(parse_rfc3339_ms("2026-12-23T12:34:13中文"), None);
        assert_eq!(parse_rfc3339_ms("2026-12-23T12:34:13+08:中文"), None);
    }

    #[test]
    fn sorts_cards_lowest_remaining_first() {
        let mut cards = vec![
            static_status_card("grok", "Grok", QuotaStatus::Unsupported),
            AgentQuotaCard {
                agent: "antigravity".into(),
                name: "Antigravity".into(),
                plan: None,
                allowed: None,
                reached: None,
                status: QuotaStatus::Ok,
                error: None,
                windows: vec![AgentQuotaWindow { group: None, minutes: 300, used_percent: 16.0, left_percent: 84, resets_at: None }],
                credits_unlimited: false,
                credits: None,
                resets: 0,
                observed_at: Some(1),
            },
            AgentQuotaCard {
                agent: "codex".into(),
                name: "Codex".into(),
                plan: Some("team".into()),
                allowed: Some(true),
                reached: None,
                status: QuotaStatus::Ok,
                error: None,
                windows: vec![AgentQuotaWindow { group: None, minutes: 300, used_percent: 88.0, left_percent: 12, resets_at: None }],
                credits_unlimited: false,
                credits: None,
                resets: 0,
                observed_at: Some(1),
            },
        ];
        sort_cards(&mut cards);
        assert_eq!(cards[0].agent, "codex");
        assert_eq!(cards[1].agent, "antigravity");
        assert_eq!(cards[2].agent, "grok");
    }

    #[test]
    fn detects_quota_exhaustion_across_agents_without_false_positives() {
        let codex = detect_quota_exhaustion("codex", "Codex", "You have hit your usage limit. Resets at 2026-12-25 09:00").unwrap();
        assert_eq!(codex.current_agent, "codex");
        assert!(codex.headline.contains("Codex") && codex.headline.contains("额度已耗尽"));
        assert!(codex.reset_hint.as_deref().unwrap_or("").contains("Resets at"));

        let claude = detect_quota_exhaustion("claude", "Claude Code", "API Error: credit balance is too low to access the Anthropic API").unwrap();
        assert!(claude.headline.contains("Claude Code"));

        let agy = detect_quota_exhaustion("antigravity", "Antigravity", "HTTP status 429: RESOURCE_EXHAUSTED quota exceeded").unwrap();
        assert!(agy.headline.contains("Antigravity"));

        let zh = detect_quota_exhaustion("grok", "Grok", "请求失败：当前账号额度已用完，请稍后再试").unwrap();
        assert!(zh.headline.contains("Grok"));

        // 普通编译错误（含行号 429 或普通报错）不应误判为额度耗尽
        assert!(detect_quota_exhaustion("codex", "Codex", "error[E0308]: src/main.rs:429: mismatched types").is_none());
        assert!(detect_quota_exhaustion("claude", "Claude Code", "command exited with code 1: cargo test failed").is_none());
    }
}
