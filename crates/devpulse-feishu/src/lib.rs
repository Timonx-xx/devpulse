//! DevPulse 飞书机器人协议共享库：
//! - 扫码一步创建企业自建应用（设备流 `init` -> `begin` -> `poll` + `addons` 打包 + 本地 SVG 二维码）
//! - 纯 Rust `pbbp2.Frame` Protobuf 编解码与 WebSocket 长连接收事件/卡片回调（无需公网回调 URL）
//! - 飞书开放平台 IM API 客户端（`tenant_access_token` 自动刷新、错误码分类、发卡/改卡/引用回复/GLANCE 表情回应）
//! - 卡片 JSON 2.0 构造器与代码块围栏安全分片

pub mod api;
pub mod card;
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

/// 面向 UI / Hub API 的飞书长连接实时快照。
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
pub struct BotStatusSnapshot {
    pub state: BotConnectionState,
    pub reason: Option<String>,
    pub brand: Brand,
    pub bot_open_id: Option<String>,
    pub bot_name: Option<String>,
    pub connected_at: Option<i64>,
    pub last_event_at: Option<i64>,
    pub events_received: u64,
    pub reconnects: u64,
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
