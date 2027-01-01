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

/// 单张卡片最多拆出的正文元素数；超出后余下内容留在最后一个元素里（飞书限制单卡元素总数）。
const MAX_MARKDOWN_BLOCKS: usize = 20;

fn is_list_or_quote(line: &str) -> bool {
    let l = line.trim_start();
    let ordered = l.trim_start_matches(|c: char| c.is_ascii_digit());
    l.starts_with('>')
        || ["- ", "* ", "+ "].iter().any(|m| l.starts_with(m))
        || (ordered.len() < l.len() && (ordered.starts_with(". ") || ordered.starts_with(") ")))
}

/// 在列表或引用结束处拆开正文：飞书会把空行后的普通段落并进最后一个列表项，
/// 例如「- 迭代版本：v1.1」与后面的「主指派：…」连成一行。代码块内不拆。
fn split_after_lists(md: &str) -> Vec<String> {
    let lines: Vec<&str> = md.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let (mut start, mut in_fence, mut last) = (0, false, "");
    for (i, line) in lines.iter().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let after_blank = i > start && lines[i - 1].trim().is_empty();
        let own_paragraph = !line.starts_with([' ', '\t']) && !is_list_or_quote(line);
        if !in_fence && after_blank && own_paragraph && is_list_or_quote(last) && out.len() + 1 < MAX_MARKDOWN_BLOCKS {
            out.push(lines[start..i].join("\n").trim_end().to_string());
            start = i;
        }
        if line.trim_start().starts_with("```") {
            in_fence = !in_fence;
        }
        last = line;
    }
    out.push(lines[start..].join("\n"));
    out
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
        let grey = card.muted && card.title.as_deref().is_none_or(str::is_empty);
        for block in split_after_lists(trimmed) {
            let content = if grey { format!("<font color='grey'>{block}</font>") } else { block };
            elements.push(json!({
                "tag": "markdown",
                "content": content,
            }));
        }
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

/// 个人版首次接通后的欢迎卡：点「确认收到」即完成绑定向导第 2 步。
pub fn welcome_ping_card(bot_name: &str, token: String) -> CardOut {
    let mut card = verify_ping_card(bot_name, "个人版", token);
    card.title = Some("机器人已接通".into());
    card.template = CardTemplate::Green;
    card.markdown = "以后在这里直接发消息，就能让你电脑上的 DevPulse 干活。\n\n点一下「确认收到」，电脑上的设置就完成了。".into();
    card
}

/// 只读交互示例卡：让用户体验点卡片联动，不会启动任何任务。
pub fn demo_card(token: String) -> CardOut {
    CardOut {
        title: Some("示例 · 导出订单报 502".into()),
        template: CardTemplate::Blue,
        markdown: "群里提单后，你会收到类似这样的卡片。点下方按钮，看看卡片怎么变。\n\n这是演示，不会启动任何任务。".into(),
        buttons: vec![CardButton {
            label: "认领并分析（演示）".into(),
            style: ButtonStyle::Primary,
            token,
        }],
        muted: false,
    }
}

/// 示例卡点击后的结果卡。
pub fn demo_done_card() -> CardOut {
    CardOut {
        title: Some("示例 · 已认领，分析完成".into()),
        template: CardTemplate::Green,
        markdown: "**真实任务里会这样进行：**\n1. 你电脑上的 AI 先只读分析，不改代码\n2. 分析结论回到这张卡片\n3. 你点「开始执行」后才会动手改\n\n这是演示，没有启动任何任务。".into(),
        buttons: Vec::new(),
        muted: false,
    }
}

/// 构造飞书绑定「双向验证测试」交互卡片（带 5 分钟有效的一次性确认按钮）。
pub fn verify_ping_card(bot_name: &str, scope_label: &str, token: String) -> CardOut {
    let name = if bot_name.trim().is_empty() { "DevPulse 机器人" } else { bot_name.trim() };
    CardOut {
        title: Some("DevPulse 飞书连接验证".into()),
        template: CardTemplate::Blue,
        markdown: format!(
            "看到这条消息，说明 **{name}**（{scope_label}）能给你发消息了。\n\n点一下「确认收到」，DevPulse 里会马上变绿。"
        ),
        buttons: vec![CardButton {
            label: "确认收到（完成验证）".into(),
            style: ButtonStyle::Primary,
            token,
        }],
        muted: false,
    }
}

/// 构造飞书绑定「双向验证已通过」原位更新卡片。
pub fn verify_confirmed_card(bot_name: &str, operator_name: Option<&str>) -> CardOut {
    let name = if bot_name.trim().is_empty() { "DevPulse 机器人" } else { bot_name.trim() };
    let who = operator_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| format!("（操作人：{s}）"))
        .unwrap_or_default();
    CardOut {
        title: Some("DevPulse 飞书双向验证已通过".into()),
        template: CardTemplate::Green,
        markdown: format!(
            "已收到你的点击回执{who}，**{name}** 的发送与实时回调通道均已验证正常，现在可以放心使用飞书派活与卡片交互。"
        ),
        buttons: Vec::new(),
        muted: false,
    }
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
    analysis_result_card_with_release(
        task_title,
        project_name,
        branch,
        agent,
        summary,
        needs_info,
        execute_token,
        None,
        cancel_token,
    )
}

/// 构造只读分析结果卡片（支持可选「释放回池」按钮，供团队版胶囊关联任务使用）。
#[allow(clippy::too_many_arguments)]
pub fn analysis_result_card_with_release(
    task_title: &str,
    project_name: Option<&str>,
    branch: Option<&str>,
    agent: Option<&str>,
    summary: &str,
    needs_info: bool,
    execute_token: String,
    release_token: Option<String>,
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
        "当前为只读分析阶段（未修改任何文件）。原提单人或执行人可直接**引用回复本卡片**补充缺失信息；若仍要按现有信息改动，仅执行人本人可点击下方「开始执行」。"
    } else {
        "当前为只读分析阶段（未修改任何文件）。确认定位与方案无误后，由执行人本人点击下方「开始执行」进入改代码阶段；原提单人或执行人可直接**引用回复本卡片**补充信息。"
    };
    md.push_str(&format!("\n\n<font color='grey'>{foot}</font>"));

    let mut buttons = vec![CardButton {
        label: "开始执行".into(),
        style: ButtonStyle::Primary,
        token: execute_token,
    }];
    if let Some(rtok) = release_token.filter(|s| !s.is_empty()) {
        buttons.push(CardButton {
            label: "释放回池".into(),
            style: ButtonStyle::Default,
            token: rtok,
        });
    }
    buttons.push(CardButton {
        label: "停止 / 取消".into(),
        style: ButtonStyle::Default,
        token: cancel_token,
    });

    CardOut {
        title: Some(format!("{badge} · {}", truncate_title(task_title, 40))),
        template,
        markdown: md,
        buttons,
        muted: false,
    }
}

/// S1：待认领提单卡（Blue，按钮：认领并分析 / 仅认领 / 取消提单）。
#[allow(clippy::too_many_arguments)]
pub fn pool_intake_card(
    capsule_no: i64,
    project_name: &str,
    title: &str,
    preview: &str,
    reporter_name: &str,
    source_url: Option<&str>,
    claim_analyze_token: String,
    claim_only_token: String,
    cancel_token: String,
) -> CardOut {
    pool_intake_card_with_group(
        capsule_no,
        project_name,
        title,
        preview,
        reporter_name,
        source_url,
        None,
        None,
        claim_analyze_token,
        claim_only_token,
        cancel_token,
    )
}

/// S1：待认领提单卡（支持展示已写入的分组/版本与未自动填充回退提示）。
#[allow(clippy::too_many_arguments)]
pub fn pool_intake_card_with_group(
    capsule_no: i64,
    project_name: &str,
    title: &str,
    preview: &str,
    reporter_name: &str,
    source_url: Option<&str>,
    group_label: Option<&str>,
    group_notice: Option<&str>,
    claim_analyze_token: String,
    claim_only_token: String,
    cancel_token: String,
) -> CardOut {
    let mut lines = vec![format!("**{}**", truncate_title(title, 64))];
    let p = preview.trim();
    if !p.is_empty() && p != title.trim() {
        lines.push(truncate_preview_markdown(p, 240));
    }
    let mut meta = vec![format!("提单人：{reporter_name}")];
    if let Some(g) = group_label.map(str::trim).filter(|s| !s.is_empty()) {
        meta.push(g.to_string());
    }
    if let Some(url) = source_url.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("[查看飞书源记录]({url})"));
    }
    lines.push(format!("<font color='grey'>{}</font>", meta.join(" · ")));
    if let Some(notice) = group_notice.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("<font color='orange'>提示：{notice}</font>"));
    }
    lines.push("<font color='grey'>已入待认领池（未自动启动任何本机 Agent）。原提单人或项目成员可直接引用回复本卡补充信息。</font>".into());

    CardOut {
        title: Some(format!("待认领 · #H-{capsule_no} · {}", truncate_title(project_name, 24))),
        template: CardTemplate::Blue,
        markdown: lines.join("\n\n"),
        buttons: vec![
            CardButton { label: "认领并分析".into(), style: ButtonStyle::Primary, token: claim_analyze_token },
            CardButton { label: "仅认领".into(), style: ButtonStyle::Default, token: claim_only_token },
            CardButton { label: "取消提单".into(), style: ButtonStyle::Default, token: cancel_token },
        ],
        muted: false,
    }
}

/// S2：定向待接手卡（Blue，按钮：接手并分析 / 仅接手 / 退回待认领池 / 取消提单）。
#[allow(clippy::too_many_arguments)]
pub fn directed_intake_card(
    capsule_no: i64,
    project_name: &str,
    assignee_name: &str,
    assignee_unbound: bool,
    title: &str,
    preview: &str,
    reporter_name: &str,
    source_url: Option<&str>,
    accept_analyze_token: String,
    accept_only_token: String,
    return_pool_token: String,
    cancel_token: String,
) -> CardOut {
    directed_intake_card_with_group(
        capsule_no,
        project_name,
        assignee_name,
        assignee_unbound,
        title,
        preview,
        reporter_name,
        source_url,
        None,
        None,
        accept_analyze_token,
        accept_only_token,
        return_pool_token,
        cancel_token,
    )
}

/// S2：定向待接手卡（支持展示已写入的分组/版本与未自动填充回退提示）。
#[allow(clippy::too_many_arguments)]
pub fn directed_intake_card_with_group(
    capsule_no: i64,
    project_name: &str,
    assignee_name: &str,
    assignee_unbound: bool,
    title: &str,
    preview: &str,
    reporter_name: &str,
    source_url: Option<&str>,
    group_label: Option<&str>,
    group_notice: Option<&str>,
    accept_analyze_token: String,
    accept_only_token: String,
    return_pool_token: String,
    cancel_token: String,
) -> CardOut {
    let mut lines = vec![format!("**{}**", truncate_title(title, 64))];
    let p = preview.trim();
    if !p.is_empty() && p != title.trim() {
        lines.push(truncate_preview_markdown(p, 240));
    }
    let assign_hint = if assignee_unbound {
        format!("主指派：**@{assignee_name}**（尚未绑定 DevPulse 飞书账号，请先在桌面端绑定飞书后点击接手，或由本人/提单人退回待认领池）")
    } else {
        format!("主指派：**@{assignee_name}**（接手按钮仅限本人点击，未点接手前不会自动唤醒本机 Agent）")
    };
    lines.push(assign_hint);
    let mut meta = vec![format!("提单人：{reporter_name}")];
    if let Some(g) = group_label.map(str::trim).filter(|s| !s.is_empty()) {
        meta.push(g.to_string());
    }
    if let Some(url) = source_url.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("[查看飞书源记录]({url})"));
    }
    lines.push(format!("<font color='grey'>{}</font>", meta.join(" · ")));
    if let Some(notice) = group_notice.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("<font color='orange'>提示：{notice}</font>"));
    }

    CardOut {
        title: Some(format!(
            "待 @{assignee_name} 接手 · #H-{capsule_no} · {}",
            truncate_title(project_name, 20)
        )),
        template: CardTemplate::Blue,
        markdown: lines.join("\n\n"),
        buttons: vec![
            CardButton { label: "接手并分析".into(), style: ButtonStyle::Primary, token: accept_analyze_token },
            CardButton { label: "仅接手".into(), style: ButtonStyle::Default, token: accept_only_token },
            CardButton { label: "退回待认领池".into(), style: ButtonStyle::Default, token: return_pool_token },
            CardButton { label: "取消提单".into(), style: ButtonStyle::Default, token: cancel_token },
        ],
        muted: false,
    }
}

/// S3：已认领待启动卡（Blue，按钮：开始只读分析 / 释放回池 / 取消提单）。
#[allow(clippy::too_many_arguments)]
pub fn claimed_idle_card(
    capsule_no: i64,
    claimer_name: &str,
    title: &str,
    preview: &str,
    source_url: Option<&str>,
    start_analyze_token: String,
    return_pool_token: String,
    cancel_token: String,
) -> CardOut {
    let mut lines = vec![format!("**{}**", truncate_title(title, 64))];
    let p = preview.trim();
    if !p.is_empty() && p != title.trim() {
        lines.push(truncate_preview_markdown(p, 200));
    }
    let mut meta = vec![format!("认领人：**{claimer_name}**（桌面端处理中，或点下方启动只读分析）")];
    if let Some(url) = source_url.filter(|s| !s.trim().is_empty()) {
        meta.push(format!("[查看飞书源记录]({url})"));
    }
    lines.push(format!("<font color='grey'>{}</font>", meta.join(" · ")));

    CardOut {
        title: Some(format!("处理中（已认领）· #H-{capsule_no} · {claimer_name}")),
        template: CardTemplate::Blue,
        markdown: lines.join("\n\n"),
        buttons: vec![
            CardButton { label: "开始只读分析".into(), style: ButtonStyle::Primary, token: start_analyze_token },
            CardButton { label: "释放回池".into(), style: ButtonStyle::Default, token: return_pool_token },
            CardButton { label: "取消提单".into(), style: ButtonStyle::Default, token: cancel_token },
        ],
        muted: false,
    }
}

/// S4：只读分析中卡（Blue，按钮：停止 / 取消、释放回池）。
pub fn analyzing_card(
    capsule_no: i64,
    executor_name: &str,
    title: &str,
    substate: &str,
    cancel_token: String,
    return_pool_token: String,
) -> CardOut {
    let md = format!(
        "**{}**\n\n<font color='grey'>{substate}</font>",
        truncate_title(title, 64)
    );
    CardOut {
        title: Some(format!("只读分析中 · #H-{capsule_no} · {executor_name}")),
        template: CardTemplate::Blue,
        markdown: md,
        buttons: vec![
            CardButton { label: "停止 / 取消".into(), style: ButtonStyle::Default, token: cancel_token },
            CardButton { label: "释放回池".into(), style: ButtonStyle::Default, token: return_pool_token },
        ],
        muted: false,
    }
}

/// S6a：代码执行中卡（Blue，按钮：停止 / 取消）。
pub fn executing_capsule_card(
    capsule_no: i64,
    executor_name: &str,
    title: &str,
    cancel_token: String,
) -> CardOut {
    let md = format!(
        "**{}**\n\n<font color='grey'>已确认方案，正在 {executor_name} 本机隔离工作区修改代码并验证…</font>",
        truncate_title(title, 64)
    );
    CardOut {
        title: Some(format!("执行中 · #H-{capsule_no} · {executor_name}")),
        template: CardTemplate::Blue,
        markdown: md,
        buttons: vec![CardButton {
            label: "停止 / 取消".into(),
            style: ButtonStyle::Default,
            token: cancel_token,
        }],
        muted: false,
    }
}

/// 派活挂起卡（Orange，非终态）：护栏暂停、本机中断或设备失联时使用，保留取消入口，绝不显示为「已取消」。
pub fn hold_card(
    capsule_no: Option<i64>,
    executor_name: &str,
    title: &str,
    hold_reason: &str,
    note: &str,
    cancel_token: Option<String>,
    return_pool_token: Option<String>,
) -> CardOut {
    let (label, hint) = match hold_reason {
        "paused" => ("已暂停", format!("等待 {executor_name} 在 DevPulse 桌面端确认后继续，单据未取消。")),
        "lost" => ("设备失联", format!("长时间没有收到 {executor_name} 桌面端的状态，任务可能仍在执行；请先联系执行人确认，再决定是否重新派发。")),
        _ => ("已中断", format!("本机执行已中断，等待 {executor_name} 在 DevPulse 桌面端继续或停止，单据未取消。")),
    };
    let mut lines = vec![format!("**{}**", truncate_title(title, 64))];
    if !note.trim().is_empty() {
        lines.push(truncate_title(note.trim(), 240));
    }
    lines.push(format!("<font color='grey'>{hint}</font>"));
    let no = capsule_no.map(|n| format!(" · #H-{n}")).unwrap_or_default();
    CardOut {
        title: Some(format!("{label}{no} · {executor_name}")),
        template: CardTemplate::Orange,
        markdown: lines.join("\n\n"),
        buttons: cancel_token
            .map(|token| CardButton { label: "停止 / 取消".into(), style: ButtonStyle::Default, token })
            .into_iter()
            .chain(return_pool_token.map(|token| CardButton { label: "释放回池".into(), style: ButtonStyle::Default, token }))
            .collect(),
        muted: false,
    }
}

/// S7a：完成回执卡（Green，无按钮终态收敛）。
#[allow(clippy::too_many_arguments)]
pub fn done_capsule_card(
    capsule_no: i64,
    executor_name: &str,
    project_name: Option<&str>,
    branch: Option<&str>,
    agent: Option<&str>,
    summary: &str,
    source_url: Option<&str>,
) -> CardOut {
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
    let mut md = String::new();
    if !meta.is_empty() {
        md.push_str(&format!("<font color='grey'>{}</font>\n\n", meta.join(" · ")));
    }
    let body = summary.trim();
    if body.is_empty() {
        md.push_str("任务已完成，等待验收。");
    } else {
        md.push_str(body);
    }
    if let Some(url) = source_url.filter(|s| !s.trim().is_empty()) {
        md.push_str(&format!("\n\n<font color='grey'>[查看飞书源记录]({url})</font>"));
    }
    CardOut {
        title: Some(format!("已完成（待验收）· #H-{capsule_no} · {executor_name}")),
        template: CardTemplate::Green,
        markdown: md,
        buttons: Vec::new(),
        muted: false,
    }
}

/// S7b：失败回执卡（Red，按钮：重试只读分析 / 释放回池）。
pub fn failed_capsule_card(
    capsule_no: i64,
    executor_name: &str,
    title: &str,
    reason: &str,
    retry_token: String,
    return_pool_token: String,
) -> CardOut {
    let detail = if reason.trim().is_empty() {
        "执行失败，请在 DevPulse 桌面端查看详细日志。"
    } else {
        reason.trim()
    };
    let md = format!("**{}**\n\n{detail}", truncate_title(title, 64));
    CardOut {
        title: Some(format!("执行失败 · #H-{capsule_no} · {executor_name}")),
        template: CardTemplate::Red,
        markdown: md,
        buttons: vec![
            CardButton { label: "重试只读分析".into(), style: ButtonStyle::Primary, token: retry_token },
            CardButton { label: "释放回池".into(), style: ButtonStyle::Default, token: return_pool_token },
        ],
        muted: false,
    }
}

/// S7c：已取消/已停止卡（Grey muted，无按钮终态收敛）。
pub fn cancelled_capsule_card(
    capsule_no: i64,
    project_name: &str,
    title: &str,
    summary: &str,
    actor_name: &str,
) -> CardOut {
    let mut lines = vec![format!("**{}**", truncate_title(title, 64))];
    let s = summary.trim();
    if !s.is_empty() && s != title.trim() {
        lines.push(truncate_title(s, 240));
    }
    lines.push(format!("<font color='grey'>已由 {actor_name} 取消</font>"));
    CardOut {
        title: Some(format!("已取消 · #H-{capsule_no} · {}", truncate_title(project_name, 24))),
        template: CardTemplate::Grey,
        markdown: lines.join("\n\n"),
        buttons: Vec::new(),
        muted: true,
    }
}

/// 需先绑定 Agent 提示卡（Orange，用于个人/团队直接飞书派活：不创建失败任务，先引导打开桌面端绑定并登录 Agent）。
pub fn need_agent_card(
    title: &str,
    executor_name: Option<&str>,
    reason: &str,
) -> CardOut {
    let who = executor_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|n| format!("**{n}** "))
        .unwrap_or_default();
    let detail = reason.trim();
    let body = if detail.is_empty() {
        format!(
            "{who}本机暂未检测到已就绪的 Agent，本次任务尚未启动。\n\n请打开本机 **DevPulse 桌面端 →「设置 → Agent」** 启用并登录任意已安装的 Agent（如 Codex、Claude Code、Gemini CLI、OpenCode 等）后，再重新发送消息。"
        )
    } else {
        format!(
            "{who}本机暂未检测到已就绪的 Agent，本次任务尚未启动。\n\n{detail}\n\n<font color='grey'>请打开本机 DevPulse 桌面端 →「设置 → Agent」启用并完成登录后，再重新发送消息。</font>"
        )
    };
    CardOut {
        title: Some(format!("需先绑定 Agent · {}", truncate_title(title, 38))),
        template: CardTemplate::Orange,
        markdown: body,
        buttons: Vec::new(),
        muted: false,
    }
}

/// 认领胶囊/待认领池但本机暂无已就绪 Agent 提示卡（Orange，保留认领态，提供「已就绪，开始分析 / 释放回池 / 取消提单」按钮）。
#[allow(clippy::too_many_arguments)]
pub fn capsule_need_agent_card(
    capsule_no: i64,
    claimer_name: &str,
    title: &str,
    reason: &str,
    start_analyze_token: String,
    return_pool_token: String,
    cancel_token: String,
) -> CardOut {
    let detail = if reason.trim().is_empty() {
        format!("{claimer_name} 本机暂未检测到已就绪的 Agent（需在 DevPulse 桌面端「设置 → Agent」启用并登录任意 CLI）。")
    } else {
        reason.trim().to_string()
    };
    let md = format!(
        "**{}**\n\n{detail}\n\n<font color='grey'>已保留 {claimer_name} 的认领状态，暂未启动分析。请在 DevPulse 桌面端「设置 → Agent」绑定并登录后点击「已就绪，开始分析」，或将任务释放回待认领池。</font>",
        truncate_title(title, 64)
    );
    CardOut {
        title: Some(format!("需先绑定 Agent · #H-{capsule_no} · {claimer_name}")),
        template: CardTemplate::Orange,
        markdown: md,
        buttons: vec![
            CardButton { label: "已就绪，开始分析".into(), style: ButtonStyle::Primary, token: start_analyze_token },
            CardButton { label: "释放回池".into(), style: ButtonStyle::Default, token: return_pool_token },
            CardButton { label: "取消提单".into(), style: ButtonStyle::Default, token: cancel_token },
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

/// 截断卡片正文预览：保留换行与引用块（`> ...`）段落结构，避免多行引用被压成单行。
fn truncate_preview_markdown(s: &str, max_chars: usize) -> String {
    let mut normalized = Vec::new();
    let mut prev_empty = false;
    for raw_line in s.replace("\r\n", "\n").replace('\r', "\n").lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            if !normalized.is_empty() && !prev_empty {
                normalized.push(String::new());
                prev_empty = true;
            }
            continue;
        }
        prev_empty = false;
        let line = if let Some(rest) = trimmed.strip_prefix('>') {
            let body: String = rest.split_whitespace().collect::<Vec<_>>().join(" ");
            if body.is_empty() {
                ">".to_string()
            } else {
                format!("> {body}")
            }
        } else {
            trimmed.split_whitespace().collect::<Vec<_>>().join(" ")
        };
        normalized.push(line);
    }
    while normalized.last().is_some_and(String::is_empty) {
        normalized.pop();
    }
    let clean = normalized.join("\n");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{}…", head.trim_end())
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 子卡正文以「- 迭代版本」结尾时，主指派必须另起一段，不能并进列表项。
    #[test]
    fn paragraph_after_list_becomes_its_own_element() {
        let t = || "tok".to_string();
        let body = "负责：接口\n\n需求单 H-7《导出》原文：\n- 优先级：P1\n- 迭代版本：v1.1";
        let card = directed_intake_card(8, "支付", "小博", false, "导出接口", body, "小美", None, t(), t(), t(), t());
        let place = ChatPlace { id: "oc".into(), kind: ChatKind::Group, name: None };
        let v = build_card_value(&card, &place);
        let texts: Vec<&str> = v["body"]["elements"].as_array().unwrap().iter().filter_map(|e| e["content"].as_str()).collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(texts[0].ends_with("- 迭代版本：v1.1"));
        assert!(texts[1].starts_with("主指派：**@小博**"));
    }

    #[test]
    fn list_split_keeps_lists_fences_and_content_intact() {
        // 相邻列表项、列表项的缩进续行、代码块内的内容都不拆
        for md in ["- a\n\n- b", "1. a\n\n   续行", "```\n- a\n\nb\n```", "普通\n\n段落", "**- 不是列表**\n\nx"] {
            assert_eq!(split_after_lists(md), [md]);
        }
        assert_eq!(split_after_lists("> 引用\n\n正文\n\n2) b\n\n尾"), ["> 引用", "正文\n\n2) b", "尾"]);
        let many = "- a\n\nb\n\n".repeat(60);
        let parts = split_after_lists(many.trim());
        assert_eq!(parts.len(), MAX_MARKDOWN_BLOCKS);
        assert_eq!(parts.join("\n\n"), many.trim());
    }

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

    #[test]
    fn builds_s1_to_s7_intake_lifecycle_cards_with_exact_colors_and_buttons() {
        let place = ChatPlace { id: "oc_g".into(), kind: ChatKind::Group, name: None };
        let s1 = pool_intake_card(
            12,
            "支付网关",
            "结算页白屏",
            "点击结算后接口 502",
            "产品小美",
            Some("https://acme.feishu.cn/base/App1"),
            "hca_1".into(),
            "hca_2".into(),
            "hca_3".into(),
        );
        let j1 = build_card_value(&s1, &place);
        assert_eq!(j1["header"]["template"], "blue");
        assert!(j1["header"]["title"]["content"].as_str().unwrap().contains("待认领 · #H-12"));
        assert_eq!(j1["body"]["elements"][1]["columns"].as_array().unwrap().len(), 3);

        let s2 = directed_intake_card(
            13,
            "支付网关",
            "小博",
            false,
            "导出报错",
            "大表导出超时",
            "产品小美",
            None,
            "hca_a1".into(),
            "hca_a2".into(),
            "hca_a3".into(),
            "hca_a4".into(),
        );
        let j2 = build_card_value(&s2, &place);
        assert_eq!(j2["header"]["template"], "blue");
        assert!(j2["header"]["title"]["content"].as_str().unwrap().contains("待 @小博 接手 · #H-13"));
        assert_eq!(j2["body"]["elements"][1]["columns"].as_array().unwrap().len(), 4);

        let s3 = claimed_idle_card(12, "小博", "结算页白屏", "", None, "hca_s1".into(), "hca_s2".into(), "hca_s3".into());
        assert_eq!(s3.buttons.len(), 3);

        let s4 = analyzing_card(12, "小博", "结算页白屏", "分析中…", "hca_c".into(), "hca_r".into());
        assert_eq!(s4.buttons.len(), 2);

        let s5 = analysis_result_card_with_release(
            "#H-12 结算页白屏",
            Some("支付网关"),
            Some("main"),
            Some("codex"),
            "定位完成",
            false,
            "hexec_1".into(),
            Some("hca_rel".into()),
            "hcan_1".into(),
        );
        assert_eq!(s5.buttons.len(), 3);
        assert_eq!(s5.buttons[1].label, "释放回池");

        let s7c = cancelled_capsule_card(12, "支付网关", "结算页白屏", "", "产品小美（飞书）");
        let j7c = build_card_value(&s7c, &place);
        assert_eq!(j7c["header"]["template"], "grey");
        assert!(s7c.buttons.is_empty());
        assert!(s7c.muted);

        let s1_with_notice = pool_intake_card_with_group(
            14,
            "支付网关",
            "v1.9 结算页白屏",
            "v1.9 结算页白屏",
            "产品小美",
            None,
            Some("版本：v1.1"),
            Some("版本「v1.9」在「版本」列中无对应选项，已留空"),
            "hca_1".into(),
            "hca_2".into(),
            "hca_3".into(),
        );
        assert!(s1_with_notice.markdown.contains("版本：v1.1"));
        assert!(s1_with_notice.markdown.contains("提示：版本「v1.9」在「版本」列中无对应选项，已留空"));

        let s1_with_quote = pool_intake_card_with_group(
            15,
            "支付网关",
            "结算页点击支付报 502",
            "> 张三：结算页点击支付报 502\n\n帮我看下",
            "产品小美",
            None,
            None,
            None,
            "hca_1".into(),
            "hca_2".into(),
            "hca_3".into(),
        );
        assert!(s1_with_quote.markdown.contains("> 张三：结算页点击支付报 502\n\n帮我看下"));

        let dm_place = ChatPlace { kind: ChatKind::Dm, id: "ou_user".into(), name: None };
        let ping = verify_ping_card("团队助手", "团队版", "verify_tok_1".into());
        let jp = build_card_value(&ping, &dm_place);
        assert_eq!(jp["header"]["template"], "blue");
        assert_eq!(ping.buttons.len(), 1);
        assert_eq!(ping.buttons[0].token, "verify_tok_1");

        let ok_card = verify_confirmed_card("团队助手", Some("张三"));
        let jo = build_card_value(&ok_card, &dm_place);
        assert_eq!(jo["header"]["template"], "green");
        assert!(ok_card.buttons.is_empty());
        assert!(ok_card.markdown.contains("张三"));

        let na = need_agent_card("修复登录异常", Some("小博"), "本机暂未启用任何 Agent");
        let jna = build_card_value(&na, &place);
        assert_eq!(jna["header"]["template"], "orange");
        assert!(na.title.as_deref().unwrap().contains("需先绑定 Agent"));
        assert!(na.markdown.contains("设置 → Agent"));

        let cna = capsule_need_agent_card(
            18,
            "小博",
            "结算页白屏",
            "本机已安装 Claude Code，但尚未登录",
            "hca_start".into(),
            "hca_pool".into(),
            "hca_cancel".into(),
        );
        let jcna = build_card_value(&cna, &place);
        assert_eq!(jcna["header"]["template"], "orange");
        assert_eq!(cna.buttons.len(), 3);
        assert_eq!(cna.buttons[0].label, "已就绪，开始分析");
        assert_eq!(cna.buttons[1].label, "释放回池");
        assert!(cna.markdown.contains("已保留 小博 的认领状态"));
    }
}
