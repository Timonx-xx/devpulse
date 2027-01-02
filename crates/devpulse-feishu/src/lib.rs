//! DevPulse 飞书机器人协议共享库：
//! - 扫码一步创建企业自建应用（设备流 `init` -> `begin` -> `poll` + `addons` 打包 + 本地 SVG 二维码）
//! - 纯 Rust `pbbp2.Frame` Protobuf 编解码与 WebSocket 长连接收事件/卡片回调（无需公网回调 URL）
//! - 飞书开放平台 IM API 客户端（`tenant_access_token` 自动刷新、错误码分类、发卡/改卡/引用回复/GLANCE 表情回应）
//! - 卡片 JSON 2.0 构造器与代码块围栏安全分片

pub mod api;
pub mod card;
pub mod collab;
pub mod intake_fields;
pub mod parser;
pub mod proto;
pub mod register;
pub mod ws;

use serde::{Deserialize, Serialize};

/// 飞书 / Lark 平台品牌。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Brand {
    #[default]
    Feishu,
    Lark,
}

impl Brand {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Feishu => "feishu",
            Self::Lark => "lark",
        }
    }

    pub fn parse(raw: &str) -> Self {
        if raw.trim().eq_ignore_ascii_case("lark") {
            Self::Lark
        } else {
            Self::Feishu
        }
    }

    /// 返回 `(open_api_base, accounts_base)`。
    pub fn bases(&self) -> (&'static str, &'static str) {
        match self {
            Self::Lark => ("https://open.larksuite.com", "https://accounts.larksuite.com"),
            Self::Feishu => ("https://open.feishu.cn", "https://accounts.feishu.cn"),
        }
    }

    /// 返回开放平台应用「版本管理与发布（可用范围）」直达链接；无 `app_id` 时回退到应用列表页。
    pub fn app_console_url(&self, app_id: Option<&str>) -> String {
        let base = self.bases().0;
        match app_id.map(str::trim).filter(|s| !s.is_empty()) {
            Some(id) => format!("{base}/app/{id}/version"),
            None => format!("{base}/app"),
        }
    }
}

/// 飞书长连接运行态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BotConnectionState {
    #[default]
    Disconnected,
    Connecting,
    Connected,
    Reconnecting,
    NotReady,
    Unauthorized,
    Failed,
}

/// 飞书长连接建连阶段（用于「连接中」过程可见：取令牌 / 建长连接 / 等首帧）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotConnectionStage {
    /// 获取租户令牌并校验机器人身份。
    FetchToken,
    /// 申请长连接地址并建立 WebSocket 握手。
    DialWs,
    /// 等待飞书首帧/心跳确认长连接可用。
    WaitFirstFrame,
}

impl BotConnectionStage {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::FetchToken => "fetch_token",
            Self::DialWs => "dial_ws",
            Self::WaitFirstFrame => "wait_first_frame",
        }
    }
}

/// 面向 UI / Hub API 的飞书长连接实时快照。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct BotStatusSnapshot {
    pub state: BotConnectionState,
    pub reason: Option<String>,
    /// 连接中/重连中当前阶段：`fetch_token` | `dial_ws` | `wait_first_frame`。
    #[serde(default)]
    pub stage: Option<BotConnectionStage>,
    pub brand: Brand,
    pub bot_open_id: Option<String>,
    pub bot_name: Option<String>,
    pub connected_at: Option<i64>,
    /// 最近一次发起连接尝试的时间（毫秒 Unix 时间戳）。
    #[serde(default)]
    pub last_attempt_at: Option<i64>,
    /// 最近一次连接失败的人话原因（连接成功后自动清空；未启动态不为失败）。
    #[serde(default)]
    pub last_error: Option<String>,
    /// 最近一次连接失败的错误码（飞书业务码 / HTTP 状态码 / 网络错误码，不含密钥）。
    #[serde(default)]
    pub last_error_code: Option<String>,
    /// 下次自动重试的时间点（毫秒 Unix 时间戳，前端据此显示倒计时）。
    #[serde(default)]
    pub next_retry_at: Option<i64>,
    pub last_event_at: Option<i64>,
    pub events_received: u64,
    pub reconnects: u64,
    /// 最近一次拉群/发消息失败的可读错误提示（含可用范围排查指引与开放平台直达链接）；发送成功后自动清除。
    #[serde(default)]
    pub last_send_error: Option<String>,
    #[serde(default)]
    pub last_send_error_at: Option<i64>,
}

/// 聊天的场所类型（单聊 / 群聊）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatKind {
    Dm,
    Group,
}

impl ChatKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Dm => "dm",
            Self::Group => "group",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s.eq_ignore_ascii_case("p2p") || s.eq_ignore_ascii_case("dm") {
            Self::Dm
        } else {
            Self::Group
        }
    }
}

/// 聊天的投放目标（单聊用 `open_id` 或 `chat_id`，群聊用 `chat_id`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatPlace {
    pub id: String,
    pub kind: ChatKind,
    #[serde(default)]
    pub name: Option<String>,
}

/// 毫秒级 Unix 时间戳。
pub fn now_ms() -> i64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 判断飞书消息是否**显式**要求跳过只读分析直接改代码（管理员本人未写明时同样默认先只读分析定位）。
pub fn is_direct_execute_prompt(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let low = trimmed.to_ascii_lowercase();
    for prefix in ["/fix", "/exec", "/execute", "/do", "/run"] {
        if low == prefix || low.starts_with(&format!("{prefix} ")) || low.starts_with(&format!("{prefix}\n")) {
            return true;
        }
    }
    const DIRECT_PHRASES: &[&str] = &[
        "直接修",
        "直接改",
        "直接执行",
        "直接动手",
        "立刻修",
        "马上修",
        "无需确认",
        "不用确认",
        "跳过分析",
        "免确认",
        "直接开修",
    ];
    DIRECT_PHRASES.iter().any(|kw| trimmed.contains(kw))
}

/// 剥离显式执行前缀（`/fix`、`/exec`、`/execute`、`/do`、`/run`），返回干净的任务正文。
pub fn strip_direct_execute_prefix(raw: &str) -> String {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    for prefix in ["/execute", "/exec", "/fix", "/run", "/do"] {
        if low == prefix {
            return String::new();
        }
        if low.starts_with(&format!("{prefix} ")) || low.starts_with(&format!("{prefix}\n")) {
            return trimmed[prefix.len()..].trim().to_string();
        }
    }
    trimmed.to_string()
}

/// 判断分析阶段后续回复是否为确认开始执行的短指令。
pub fn is_confirm_execute_reply(raw: &str) -> bool {
    let trimmed = raw.trim();
    if is_direct_execute_prompt(trimmed) {
        return true;
    }
    const CONFIRM_PHRASES: &[&str] = &[
        "开始执行",
        "确认执行",
        "确认修改",
        "同意执行",
        "可以改了",
        "可以修了",
        "开修",
        "动手吧",
        "按方案执行",
        "按这个改",
        "按这个修",
    ];
    CONFIRM_PHRASES.iter().any(|kw| trimmed.contains(kw))
}

/// 启发式判断分析摘要是否指出“信息不足 / 页面或组件不存在 / 需要追问补充”。
pub fn analysis_needs_more_info(summary: &str) -> bool {
    let s = summary.trim();
    if s.is_empty() {
        return true;
    }
    const INFO_SIGNALS: &[&str] = &[
        "信息不足",
        "请补充",
        "需要补充",
        "请确认以下",
        "待确认问题",
        "追问",
        "未找到对应",
        "不存在对应",
        "项目中不存在",
        "没有找到该页面",
        "没有找到对应",
        "未指明",
        "哪个页面",
        "哪个按钮",
    ];
    INFO_SIGNALS.iter().any(|kw| s.contains(kw))
}

/// 解码常见 HTML 实体（含命名实体与十进制/十六进制数字字符引用）。
fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(rel_semi) = s[i..].find(';')
            && rel_semi >= 2
            && rel_semi <= 12
        {
            let ent = &s[i + 1..i + rel_semi];
            let decoded = match ent {
                "nbsp" => Some(" ".to_string()),
                "amp" => Some("&".to_string()),
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|c| c.to_string())
                }
                _ if ent.starts_with('#') => ent[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(|c| c.to_string()),
                _ => None,
            };
            if let Some(d) = decoded {
                out.push_str(&d);
                i += rel_semi + 1;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 剥离非代码块中的原始 HTML 标签（如飞书富文本粘贴/转发残留的 `<p>`、`<div>`、`<br>`、`<a href="...">`），
/// 解码 HTML 实体并保留可读换行与链接文本；代码块围栏内的原始内容原样保留。
pub fn sanitize_feishu_text(raw: &str) -> String {
    use regex::Regex;
    use std::sync::LazyLock;

    static ANCHOR_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)<a\b[^>]*\bhref\s*=\s*["']([^"']+)["'][^>]*>(.*?)</a>"#).unwrap()
    });
    static BLOCK_BREAK_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)<\s*(?:br\s*/?|/\s*(?:p|div|li|tr|h[1-6]|blockquote))\s*>"#).unwrap()
    });
    static HTML_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?is)</?[a-z][a-z0-9:-]*(?:\s[^<>]*)?/?>"#).unwrap()
    });

    fn clean_segment(seg: &str) -> String {
        if !seg.contains('<') && !seg.contains('&') {
            return seg.to_string();
        }
        // 先保留 <a href="url">label</a> 中的语义文本与链接
        let with_links = ANCHOR_RE.replace_all(seg, |caps: &regex::Captures| {
            let href = caps[1].trim();
            let inner = HTML_TAG_RE.replace_all(&caps[2], "");
            let inner = decode_html_entities(inner.trim());
            let inner = inner.trim();
            if inner.is_empty() || inner == href {
                href.to_string()
            } else {
                format!("{inner} ({href})")
            }
        });
        let with_breaks = BLOCK_BREAK_RE.replace_all(&with_links, "\n");
        let stripped = HTML_TAG_RE.replace_all(&with_breaks, "");
        decode_html_entities(&stripped)
    }

    let mut out_lines: Vec<String> = Vec::new();
    let mut in_fence = false;
    let mut buf = String::new();

    let flush_buf = |buf: &mut String, out: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let cleaned = clean_segment(buf);
        for line in cleaned.lines() {
            out.push(line.trim_end().to_string());
        }
        buf.clear();
    };

    for line in raw.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if !in_fence {
                flush_buf(&mut buf, &mut out_lines);
                in_fence = true;
                out_lines.push(line.trim_end().to_string());
            } else {
                in_fence = false;
                out_lines.push(line.trim_end().to_string());
            }
            continue;
        }
        if in_fence {
            out_lines.push(line.to_string());
        } else {
            if !buf.is_empty() {
                buf.push('\n');
            }
            buf.push_str(line);
        }
    }
    flush_buf(&mut buf, &mut out_lines);

    // 折叠连续空行（最多保留 1 个空行）
    let mut final_lines: Vec<String> = Vec::new();
    let mut blank_run = 0usize;
    for l in out_lines {
        if l.trim().is_empty() {
            blank_run += 1;
            if blank_run <= 1 && !final_lines.is_empty() {
                final_lines.push(String::new());
            }
        } else {
            blank_run = 0;
            final_lines.push(l);
        }
    }
    while final_lines.last().is_some_and(|l| l.trim().is_empty()) {
        final_lines.pop();
    }
    final_lines.join("\n").trim().to_string()
}

/// 剥离任务标题开头的旧版来源方括号前缀（如 `[团队飞书]`、`[飞书]`、`[飞书提单]`、`[团队飞书群「…」· 来自 …]`）。
pub fn strip_feishu_title_prefix(raw: &str) -> &str {
    let mut s = raw.trim();
    loop {
        if let Some(rest) = s.strip_prefix("[团队飞书]") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("[飞书]") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("[飞书提单]") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("[飞书评论]") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("[飞书@提及]") {
            s = rest.trim_start();
            continue;
        }
        if let Some(rest) = s.strip_prefix("【飞书提单】") {
            s = rest.trim_start();
            continue;
        }
        if (s.starts_with("[团队飞书群") || s.starts_with("[团队飞书单聊") || s.starts_with("[飞书群") || s.starts_with("[飞书单聊"))
            && let Some(end) = s.find(']')
        {
            s = s[end + 1..].trim_start();
            continue;
        }
        break;
    }
    s
}

/// 为纯 URL 场景生成可读短标题（不含原始协议头与冗长查询参数）。
fn readable_url_fallback(raw_url: &str) -> String {
    let Ok(parsed) = url::Url::parse(raw_url.trim()) else {
        return "飞书分享链接".into();
    };
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    let path = parsed.path().trim_matches('/');
    if host.contains("feishu.cn") || host.contains("larksuite.com") || host.contains("larkoffice.com") {
        if path.starts_with("base/") {
            return "飞书多维表链接".into();
        }
        if path.starts_with("docx/") || path.starts_with("docs/") {
            return "飞书云文档链接".into();
        }
        if path.starts_with("wiki/") {
            return "飞书知识库链接".into();
        }
        if path.starts_with("sheets/") {
            return "飞书电子表格链接".into();
        }
        return "飞书链接".into();
    }
    let seg = path
        .split('/')
        .rfind(|s| !s.is_empty())
        .filter(|s| s.len() <= 32)
        .map(|s| format!("{host}/{s}"))
        .unwrap_or_else(|| host.clone());
    if seg.is_empty() {
        "外部链接".into()
    } else {
        format!("链接：{seg}")
    }
}

/// 从飞书消息或历史脏标题生成干净的任务/胶囊标题：
/// - 剥离原始 HTML 标签与实体；
/// - 剥离 `[团队飞书]` / `[飞书]` 等旧文本前缀（来源改由图标与元数据承载）；
/// - 跳过仅含裸 URL 的首行，优先选取有业务语义的正文行，并移除标题中冗余的裸 URL（完整 URL 仍保留在正文/prompt 中）；
/// - 若全文只有裸 URL，则转为可读短摘要（如「飞书云文档链接」）。
pub fn clean_feishu_title(raw: &str, max_chars: usize) -> String {
    use regex::Regex;
    use std::sync::LazyLock;

    static PAREN_URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\s*[\(（]https?://[^\s\)）]+[\)）]"#).unwrap());
    static BARE_URL_RE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"https?://[^\s<>'"`\)）]+"#).unwrap());

    let sanitized = sanitize_feishu_text(raw);
    let mut first_url: Option<String> = None;
    let mut capsule_prefix: Option<String> = None;
    let mut chosen = String::new();

    for raw_line in sanitized.lines() {
        let mut line = devpulse_core::title::strip_model_prefix(strip_feishu_title_prefix(raw_line))
            .trim()
            .to_string();
        if line.is_empty() {
            continue;
        }
        // 提取并保留首行胶囊编号（如 #H-12），以便即使后半段是裸 URL 也不丢失编号
        if capsule_prefix.is_none() && line.starts_with("#H-") {
            let after = &line[3..];
            let digits_len = after.bytes().take_while(|b| b.is_ascii_digit()).count();
            if digits_len > 0 {
                let prefix_end = 3 + digits_len;
                let rest = line[prefix_end..].trim_start();
                if rest.is_empty() || line[prefix_end..].starts_with(char::is_whitespace) {
                    capsule_prefix = Some(line[..prefix_end].to_string());
                    line = devpulse_core::title::strip_model_prefix(rest).trim().to_string();
                }
            }
        }
        if first_url.is_none()
            && let Some(m) = BARE_URL_RE.find(&line)
        {
            first_url = Some(m.as_str().to_string());
        }
        // 移除括号内 URL 与裸 URL，判断本行是否还有有效业务文本
        let no_paren = PAREN_URL_RE.replace_all(&line, " ");
        let no_url = BARE_URL_RE.replace_all(&no_paren, " ");
        let candidate: String = no_url
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .trim_matches(|c: char| matches!(c, '-' | ':' | '：' | '|' | '/' | '·'))
            .trim()
            .to_string();
        if !candidate.is_empty() {
            chosen = candidate;
            break;
        }
    }

    if chosen.is_empty() {
        chosen = match first_url.as_deref() {
            Some(u) => readable_url_fallback(u),
            None => "飞书任务".into(),
        };
    }

    let full = match capsule_prefix {
        Some(ref p) if !chosen.starts_with(p) => format!("{p} {chosen}"),
        _ => chosen,
    };

    let limit = max_chars.max(8);
    let mut chars = full.chars();
    let head: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_html_entities_and_cleans_feishu_titles_with_bare_urls() {
        assert_eq!(
            sanitize_feishu_text("<p>https://acme.feishu.cn/docx/abc123</p><p>订单页 &amp; 支付超时&nbsp;需要修复</p>"),
            "https://acme.feishu.cn/docx/abc123\n订单页 & 支付超时 需要修复"
        );
        assert_eq!(
            clean_feishu_title("[团队飞书] <p>https://acme.feishu.cn/docx/abc123</p>\n登录按钮点击无响应", 48),
            "登录按钮点击无响应"
        );
        assert_eq!(
            clean_feishu_title("[团队飞书] <p>https://acme.feishu.cn/docx/abc123</p>", 48),
            "飞书云文档链接"
        );
        assert_eq!(
            clean_feishu_title("[团队飞书] #H-42 <p>https://example.com/issue/1</p> 修复导出卡死", 48),
            "#H-42 修复导出卡死"
        );
        assert_eq!(
            clean_feishu_title("[飞书] [gpt-5.4] 修复登录页白屏", 48),
            "修复登录页白屏"
        );
        assert_eq!(
            clean_feishu_title("[团队飞书] #H-42 [Claude Opus 4.6] 修复导出卡死", 48),
            "#H-42 修复导出卡死"
        );
        assert_eq!(
            clean_feishu_title(r#"<a href="https://acme.feishu.cn/base/B1">结算缺陷单</a> 回调超时"#, 48),
            "结算缺陷单 回调超时"
        );
        // 代码块内的尖括号与 HTML 原样保留
        let code = "报错如下：\n```html\n<div class=\"err\">boom</div>\n```";
        assert!(sanitize_feishu_text(code).contains("<div class=\"err\">boom</div>"));
    }

    #[test]
    fn builds_console_version_url_for_feishu_and_lark() {
        assert_eq!(
            Brand::Feishu.app_console_url(Some("cli_abc123")),
            "https://open.feishu.cn/app/cli_abc123/version"
        );
        assert_eq!(
            Brand::Lark.app_console_url(Some("cli_xyz")),
            "https://open.larksuite.com/app/cli_xyz/version"
        );
        assert_eq!(Brand::Feishu.app_console_url(None), "https://open.feishu.cn/app");
        assert_eq!(Brand::Lark.app_console_url(Some("   ")), "https://open.larksuite.com/app");
    }

    #[test]
    fn detects_direct_execute_and_confirm_phrases_accurately() {
        assert!(!is_direct_execute_prompt("登录页按钮点不了，帮我看看"));
        assert!(!is_direct_execute_prompt("修复导出按钮样式问题"));
        assert!(is_direct_execute_prompt("登录页按钮点不了，直接修"));
        assert!(is_direct_execute_prompt("/fix 登录页按钮点不了"));
        assert!(is_direct_execute_prompt("跳过分析，直接改代码"));
        assert_eq!(strip_direct_execute_prefix("/fix 登录页按钮点不了"), "登录页按钮点不了");
        assert!(is_confirm_execute_reply("确认修改，按方案执行"));
        assert!(!is_confirm_execute_reply("是订单列表页右上角的导出按钮"));
        assert!(analysis_needs_more_info("信息不足：项目中不存在「导出设置」页面，请补充具体页面和按钮名称。"));
        assert!(!analysis_needs_more_info("定位完成：src/pages/OrderPage.tsx 第 42 行导出按钮缺少防抖。"));
    }
}
