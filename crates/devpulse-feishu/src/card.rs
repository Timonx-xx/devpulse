//! 飞书卡片 JSON 2.0 构造器与代码块围栏安全分片（参考 Hermesh `card.go`）。

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{ChatKind, ChatPlace};

/// 单张卡片 Markdown 正文上限（飞书单卡总计上限 30KB，预留 10KB 给卡片结构与按钮）。
pub const MAX_CARD_MARKDOWN_BYTES: usize = 20 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonStyle {
    Default,
    Primary,
    Danger,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CardButton {
    pub label: String,
    pub style: ButtonStyle,
    /// 不透明短令牌（动作与验权全由本地/Hub 保管，不信任回调体里的明文参数）。
    pub token: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CardTemplate {
    #[default]
    Default,
    Blue,
    Green,
    Orange,
    Red,
    Grey,
}

impl CardTemplate {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Blue => "blue",
            Self::Green => "green",
            Self::Orange => "orange",
            Self::Red => "red",
            Self::Grey => "grey",
        }
    }
}

/// 要发送的飞书卡片消息。
#[derive(Debug, Clone, Default)]
pub struct CardOut {
    pub title: Option<String>,
    pub template: CardTemplate,
    pub markdown: String,
    pub buttons: Vec<CardButton>,
    pub muted: bool,
}

/// 卡片按钮回调携带的精简载荷。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonCallbackValue {
    pub t: String,
    #[serde(default)]
    pub p: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub dm: bool,
}

/// 容错解析飞书卡片按钮回传的 `action.value`：
/// 兼容对象或 JSON 字符串，兼容 `dm` 为 bool / `"true"` / `"false"` / `1` / `0`，兼容缺省 `p`。
pub fn parse_button_callback_value(raw: &Value) -> Result<ButtonCallbackValue, String> {
    let owned;
    let obj = match raw {
        Value::Object(m) => m,
        Value::String(s) => {
            owned = serde_json::from_str::<Value>(s)
                .map_err(|e| format!("按钮 value 字符串不是合法 JSON：{e}"))?;
            owned
                .as_object()
                .ok_or_else(|| "按钮 value 解析后不是 JSON 对象".to_string())?
        }
        _ => return Err("按钮 value 必须是 JSON 对象".into()),
    };
    let token = obj
        .get("t")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "按钮回调缺少有效令牌 t".to_string())?
        .to_string();
    let place_id = obj
        .get("p")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let dm = match obj.get("dm") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
        Some(Value::String(s)) => matches!(s.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"),
        Some(other) => return Err(format!("按钮回调 dm 字段类型非法：{other}")),
    };
    Ok(ButtonCallbackValue { t: token, p: place_id, dm })
}

/// 构造飞书卡片 JSON 2.0 `Value`（`update_multi: true`，超长正文自动按上限安全截断）。
pub fn build_card_value(card: &CardOut, place: &ChatPlace) -> Value {
    let mut elements: Vec<Value> = Vec::new();
    let clamped = if card.markdown.len() > MAX_CARD_MARKDOWN_BYTES {
        split_markdown(&card.markdown, MAX_CARD_MARKDOWN_BYTES)
            .into_iter()
            .next()
            .unwrap_or_default()
    } else {
        card.markdown.clone()
    };
    let trimmed = clamped.trim();
    if !trimmed.is_empty() {
        let content = if card.muted && card.title.as_deref().is_none_or(str::is_empty) {
            format!("<font color='grey'>{trimmed}</font>")
        } else {
            trimmed.to_string()
        };
        elements.push(json!({
            "tag": "markdown",
            "content": content,
        }));
    }

    if !card.buttons.is_empty() {
        let cols: Vec<Value> = card
            .buttons
            .iter()
            .map(|b| {
                let kind = match b.style {
                    ButtonStyle::Primary => "primary_filled",
                    ButtonStyle::Danger => "danger",
                    ButtonStyle::Default => "default",
                };
                let val = ButtonCallbackValue {
                    t: b.token.clone(),
                    p: place.id.clone(),
                    dm: place.kind == ChatKind::Dm,
                };
                json!({
                    "tag": "column",
                    "width": "auto",
                    "elements": [{
                        "tag": "button",
                        "type": kind,
                        "width": "default",
                        "text": { "tag": "plain_text", "content": b.label },
                        "behaviors": [{
                            "type": "callback",
                            "value": val,
                        }]
                    }]
                })
            })
            .collect();
        elements.push(json!({
            "tag": "column_set",
            "flex_mode": "flow",
            "horizontal_spacing": "small",
            "columns": cols,
        }));
    }

    let mut root = json!({
        "schema": "2.0",
        "config": {
            "update_multi": true,
            "width_mode": "fill",
        },
        "body": {
            "elements": elements,
        }
    });

    if let Some(title) = card.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        let tpl = if card.muted {
            CardTemplate::Grey.as_str()
        } else {
            card.template.as_str()
        };
        root["header"] = json!({
            "title": { "tag": "plain_text", "content": title },
            "template": tpl,
        });
    }

    root
}

/// 构造飞书卡片 JSON 2.0 字符串（`update_multi: true`，支持后续原位改卡）。
pub fn build_card_json(card: &CardOut, place: &ChatPlace) -> String {
    serde_json::to_string(&build_card_value(card, place)).unwrap_or_else(|_| "{}".into())
}

/// 构造 `card.action.trigger` 同步回调响应（弹出 toast，并可选立即原位刷新卡片 2.0 内容）。
pub fn card_callback_response(
    toast_type: &str,
    toast_content: &str,
    card: Option<(&CardOut, &ChatPlace)>,
) -> Value {
    let mut resp = json!({
        "toast": {
            "type": toast_type,
            "content": toast_content,
        }
    });
    if let Some((c, place)) = card {
        resp["card"] = json!({
            "type": "raw",
            "data": build_card_value(c, place),
        });
    }
    resp
}

/// 按字节上限切分 Markdown，保证 UTF-8 字符边界完整且代码块围栏（```` ``` ````）在每一段都正确闭合与续开。
pub fn split_markdown(md: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(64);
    if md.len() <= limit {
        return vec![md.to_string()];
    }

    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut open_fence = String::new();

    let flush = |out: &mut Vec<String>, cur: &mut String, fence: &str| {
        if !fence.is_empty() {
            if !cur.ends_with('\n') {
                cur.push('\n');
            }
            cur.push_str("```");
        }
        if !cur.trim().is_empty() {
            out.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
        if !fence.is_empty() {
            cur.push_str(fence);
            cur.push('\n');
        }
    };

    for raw_line in md.split_inclusive('\n') {
        let mut line = raw_line;
        let max_slice = limit.saturating_sub(16).max(32);
        while line.len() > max_slice {
            let mut cut = max_slice;
            while cut > 0 && !line.is_char_boundary(cut) {
                cut -= 1;
            }
            if cut == 0 {
                cut = line.chars().next().map(char::len_utf8).unwrap_or(line.len());
            }
            if !cur.is_empty() {
                flush(&mut out, &mut cur, &open_fence);
            }
            cur.push_str(&line[..cut]);
            flush(&mut out, &mut cur, &open_fence);
            line = &line[cut..];
        }

        if cur.len() + line.len() + 8 > limit {
            flush(&mut out, &mut cur, &open_fence);
        }
        cur.push_str(line);

        let trimmed = line.trim();
        if trimmed.starts_with("```") {
            if open_fence.is_empty() {
                open_fence = trimmed.to_string();
            } else {
                open_fence.clear();
            }
        }
    }

    open_fence.clear();
    flush(&mut out, &mut cur, &open_fence);
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// 构造任务完成/失败/中止的结果卡片。
pub fn task_result_card(
    status: &str,
    task_title: &str,
    project_name: Option<&str>,
    branch: Option<&str>,
    agent: Option<&str>,
    summary: &str,
) -> CardOut {
    let (badge, template) = match status {
        "completed" => ("任务完成", CardTemplate::Green),
        "failed" => ("任务失败", CardTemplate::Red),
        "cancelled" => ("任务已取消", CardTemplate::Grey),
        "interrupted" | "stopped" => ("任务已停止", CardTemplate::Grey),
        _ => ("任务进展", CardTemplate::Blue),
    };
    let is_cancelled = status == "cancelled";
    let is_stopped = matches!(status, "interrupted" | "cancelled" | "stopped");
    let mut meta = Vec::new();
    if let Some(p) = project_name.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("项目：**{p}**"));
    }
    if let Some(b) = branch.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("分支：`{b}`"));
    }
    if let Some(a) = agent.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("Agent：`{a}`"));
    }
    let body = summary.trim();
    let mut md = String::new();
    if !meta.is_empty() {
        md.push_str(&format!("<font color='grey'>{}</font>\n\n", meta.join(" · ")));
    }
    if body.is_empty() {
        md.push_str(match status {
            "completed" => "本轮执行已完成（无正文回复）。",
            "failed" => "执行失败，请在 DevPulse 桌面端查看详细日志。",
            _ if is_cancelled => "任务已取消。",
            _ if is_stopped => "任务已手动停止。",
            _ => "本轮执行已结束。",
        });
    } else {
        md.push_str(body);
        if is_cancelled {
            md.push_str("\n\n<font color='grey'>（任务已取消）</font>");
        } else if is_stopped {
            md.push_str("\n\n<font color='grey'>（任务已手动停止）</font>");
        }
    }

    CardOut {
        title: Some(format!("{badge} · {}", truncate_title(task_title, 48))),
        template,
        markdown: md,
        buttons: Vec::new(),
        muted: is_stopped,
    }
}

/// 构造只读分析结果卡片：支持追问补充信息，并附「开始执行」/「取消」按钮确认后才进入改代码阶段。
#[allow(clippy::too_many_arguments)]
pub fn analysis_result_card(
    task_title: &str,
    project_name: Option<&str>,
    branch: Option<&str>,
    agent: Option<&str>,
    summary: &str,
    needs_info: bool,
    execute_token: String,
    cancel_token: String,
) -> CardOut {
    let (badge, template) = if needs_info {
        ("待补充信息", CardTemplate::Orange)
    } else {
        ("分析完成 · 待确认执行", CardTemplate::Blue)
    };
    let mut meta = Vec::new();
    if let Some(p) = project_name.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("项目：**{p}**"));
    }
    if let Some(b) = branch.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("分支：`{b}`"));
    }
    if let Some(a) = agent.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("Agent：`{a}`"));
    }
    meta.push("只读分析（未改文件）".into());

    let mut md = format!("<font color='grey'>{}</font>\n\n", meta.join(" · "));
    let body = summary.trim();
    if body.is_empty() {
        md.push_str("只读分析已完成，请在 DevPulse 桌面端查看详情。");
    } else {
        md.push_str(body);
    }
    let foot = if needs_info {
        "当前为只读分析阶段（未修改任何文件）。请直接**引用回复本卡片**补充缺失信息；若仍要按现有信息改动，可点击下方「开始执行」。"
    } else {
        "当前为只读分析阶段（未修改任何文件）。确认定位与方案无误后，点击下方「开始执行」进入改代码阶段；如需补充或调整，直接**引用回复本卡片**。"
    };
    md.push_str(&format!("\n\n<font color='grey'>{foot}</font>"));

    CardOut {
        title: Some(format!("{badge} · {}", truncate_title(task_title, 40))),
        template,
        markdown: md,
        buttons: vec![
            CardButton {
                label: "开始执行".into(),
                style: ButtonStyle::Primary,
                token: execute_token,
            },
            CardButton {
                label: "停止 / 取消".into(),
                style: ButtonStyle::Default,
                token: cancel_token,
            },
        ],
        muted: false,
    }
}

/// 构造审批请求卡片（橙色头 + 允许/拒绝按钮）。
pub fn approval_card(
    task_title: &str,
    action_desc: &str,
    allow_token: String,
    deny_token: String,
) -> CardOut {
    CardOut {
        title: Some(format!("等待审批 · {}", truncate_title(task_title, 42))),
        template: CardTemplate::Orange,
        markdown: format!("{action_desc}\n\n<font color='grey'>请确认是否允许继续执行（仅授权成员可操作）。</font>"),
        buttons: vec![
            CardButton {
                label: "允许执行".into(),
                style: ButtonStyle::Primary,
                token: allow_token,
            },
            CardButton {
                label: "拒绝".into(),
                style: ButtonStyle::Danger,
                token: deny_token,
            },
        ],
        muted: false,
    }
}

fn truncate_title(s: &str, max_chars: usize) -> String {
    let clean: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else if head.is_empty() {
        "DevPulse 任务".into()
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_card_json_v2_with_buttons_and_update_multi() {
        let place = ChatPlace { id: "oc_group1".into(), kind: ChatKind::Group, name: None };
        let c = approval_card("修复登录异常", "请求执行命令：`cargo test`", "tok_allow".into(), "tok_deny".into());
        let raw = build_card_json(&c, &place);
        let v: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["schema"], "2.0");
        assert_eq!(v["config"]["update_multi"], true);
        assert_eq!(v["header"]["template"], "orange");
        let cols = v["body"]["elements"][1]["columns"].as_array().unwrap();
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0]["elements"][0]["behaviors"][0]["value"]["t"], "tok_allow");
        assert_eq!(cols[0]["elements"][0]["behaviors"][0]["value"]["p"], "oc_group1");
    }

    #[test]
    fn splits_markdown_preserving_code_fences_and_utf8() {
        let mut md = String::from("前缀说明中文测试\n```rust\n");
        for i in 0..40 {
            md.push_str(&format!("let line_{i} = \"中文代码行测试\";\n"));
        }
        md.push_str("```\n结束语");
        let parts = split_markdown(&md, 220);
        assert!(parts.len() > 2);
        for part in &parts {
            assert!(part.len() <= 240);
            // 每段内 ``` 数量必为偶数（围栏完整闭合）
            let fence_count = part.matches("```").count();
            assert_eq!(fence_count % 2, 0, "unclosed fence in chunk:\n{part}");
        }
        assert!(parts[1].starts_with("```rust\n"));
    }

    #[test]
    fn parses_lenient_button_callback_values_and_builds_callback_response() {
        let v1 = json!({"t": "hcan_1", "p": "ou_1", "dm": true});
        let p1 = parse_button_callback_value(&v1).unwrap();
        assert_eq!(p1, ButtonCallbackValue { t: "hcan_1".into(), p: "ou_1".into(), dm: true });

        // 兼容飞书回传 dm 字符串与缺省 p
        let v2 = json!({"t": "hcan_2", "dm": "true"});
        let p2 = parse_button_callback_value(&v2).unwrap();
        assert_eq!(p2, ButtonCallbackValue { t: "hcan_2".into(), p: String::new(), dm: true });

        // 兼容 JSON 字符串形式 value
        let v3 = json!(r#"{"t":"hcan_3","p":"oc_grp","dm":"0"}"#);
        let p3 = parse_button_callback_value(&v3).unwrap();
        assert_eq!(p3, ButtonCallbackValue { t: "hcan_3".into(), p: "oc_grp".into(), dm: false });

        // 缺令牌必须显式报错
        assert!(parse_button_callback_value(&json!({"p": "oc_grp"})).is_err());

        let place = ChatPlace { id: "oc_grp".into(), kind: ChatKind::Group, name: None };
        let cancelled = task_result_card("cancelled", "登录按钮无响应", Some("devpulse"), None, Some("codex"), "分析摘要");
        let resp = card_callback_response("info", "已停止并取消任务", Some((&cancelled, &place)));
        assert_eq!(resp["toast"]["type"], "info");
        assert_eq!(resp["toast"]["content"], "已停止并取消任务");
        assert_eq!(resp["card"]["type"], "raw");
        assert_eq!(resp["card"]["data"]["schema"], "2.0");
        assert_eq!(resp["card"]["data"]["header"]["template"], "grey");
        assert!(resp["card"]["data"]["header"]["title"]["content"].as_str().unwrap().starts_with("任务已取消"));
        assert_eq!(resp["card"]["data"]["body"]["elements"].as_array().unwrap().len(), 1);
    }
}
