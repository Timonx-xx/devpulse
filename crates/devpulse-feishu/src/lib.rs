//! DevPulse 飞书机器人协议共享库：
//! - 扫码一步创建企业自建应用（设备流 `init` -> `begin` -> `poll` + `addons` 打包 + 本地 SVG 二维码）
//! - 纯 Rust `pbbp2.Frame` Protobuf 编解码与 WebSocket 长连接收事件/卡片回调（无需公网回调 URL）
//! - 飞书开放平台 IM API 客户端（`tenant_access_token` 自动刷新、错误码分类、发卡/改卡/引用回复/GLANCE 表情回应）
//! - 卡片 JSON 2.0 构造器与代码块围栏安全分片

pub mod api;
pub mod card;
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

#[cfg(test)]
mod tests {
    use super::*;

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
