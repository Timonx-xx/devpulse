//! 飞书 WebSocket 长连接客户端与事件解析器（参考 Hermesh `ws.go` & `feishu.go`）。
//!
//! 特性：
//! - 无需公网回调 URL、无需配置 AES Encrypt Key 与签名校验
//! - 自动拉取 `/callback/ws/endpoint`、按服务端 `ClientConfig` 发送 protobuf `ping` 并响应 `pong` 动态调参
//! - 支持按 `sum`/`seq`/`message_id` 分片重组（上限 1024 片）
//! - 每条数据帧必回 `{"code":200}` + `biz_rt` 应答帧；卡片按钮回调可将 `toast` JSON 经 base64 放入 `data` 字段即时回显
//! - 鉴权失败（Unauthorized）立即停止重试；未发布/未开长连接（NotReady）每 60s 重试；断网指数退避重连

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as WsMessage;

use crate::collab::MessageSegment;
use crate::api::{FeishuApiError, FeishuBotApi, WsClientConfig};
use crate::card::{card_callback_response, parse_button_callback_value};
use crate::proto::{PbFrame, decode_frame, encode_frame};
use crate::{BotConnectionStage, BotConnectionState, BotStatusSnapshot, ChatKind, ChatPlace, now_ms};

/// 入站 `@提及` 信息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MentionInfo {
    pub key: String,
    pub open_id: String,
    pub name: String,
}

/// 标准化后的飞书入站消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundMessage {
    pub event_id: String,
    pub message_id: String,
    pub parent_id: Option<String>,
    pub place: ChatPlace,
    pub sender_open_id: String,
    pub sender_name: Option<String>,
    pub sender_type: String,
    pub from_self: bool,
    pub text: String,
    pub mentions_bot: bool,
    pub reply_to_bot: bool,
    pub other_mentions: Vec<MentionInfo>,
    /// 按原文顺序切分的文字与 @，用于多人协作单拆分。
    #[serde(default)]
    pub segments: Vec<MessageSegment>,
    pub create_time_ms: i64,
}

/// 标准化后的卡片按钮点击回调。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboundCardAction {
    pub event_id: String,
    pub operator_open_id: String,
    pub operator_name: Option<String>,
    pub message_id: String,
    pub place: ChatPlace,
    pub token: String,
}

/// 长连接解析出的高阶事件。
#[derive(Debug, Clone)]
pub enum InboundEvent {
    Message(InboundMessage),
    BotAdded {
        chat_id: String,
        chat_name: Option<String>,
        operator_open_id: Option<String>,
    },
    BotDeleted {
        chat_id: String,
        chat_name: Option<String>,
    },
    CardAction(InboundCardAction),
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 上层业务处理回调（返回可选的卡片回调 JSON，如 `{"toast":{"type":"info","content":"已批准"}}`）。
pub trait EventHandler: Send + Sync + 'static {
    fn on_event(&self, event: InboundEvent) -> BoxFuture<'_, Option<Value>>;
    fn on_connected(&self, _bot_open_id: &str, _bot_name: &str) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

struct Timing {
    ping: Duration,
    reconnect_interval: Duration,
    reconnect_nonce: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            ping: Duration::from_secs(120),
            reconnect_interval: Duration::from_secs(120),
            reconnect_nonce: Duration::from_secs(30),
        }
    }
}

impl Timing {
    fn apply(&mut self, cfg: &WsClientConfig) {
        if let Some(p) = cfg.ping_interval
            && (1.0..=3600.0).contains(&p)
        {
            self.ping = Duration::from_secs_f64(p);
        }
        if let Some(r) = cfg.reconnect_interval
            && (0.0..=3600.0).contains(&r)
        {
            self.reconnect_interval = Duration::from_secs_f64(r);
        }
        if let Some(n) = cfg.reconnect_nonce
            && (0.0..=3600.0).contains(&n)
        {
            self.reconnect_nonce = Duration::from_secs_f64(n);
        }
    }
}

/// 从原始错误串中提取飞书业务码或 HTTP 状态码（仅数字/短标识，绝不含密钥）。
fn extract_numeric_code(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    for prefix in ["code ", "code=", "code:", "http "] {
        if let Some(pos) = lower.find(prefix) {
            let rest = &raw[pos + prefix.len()..];
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_digit() || *c == '-')
                .collect();
            if !digits.is_empty() && digits != "-" {
                return Some(if prefix.starts_with("http") {
                    format!("HTTP_{digits}")
                } else {
                    digits
                });
            }
        }
    }
    None
}

/// 剥离日志或报错中的 URL 查询参数（防 WSS ticket / token 泄漏）。
fn strip_url_queries(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(idx) = rest.find("://") {
        let end = rest[idx..]
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ')' | '）' | ',' | ';'))
            .map(|rel| idx + rel)
            .unwrap_or(rest.len());
        let url_part = &rest[..end];
        if let Some(q) = url_part.find('?') {
            out.push_str(&url_part[..q]);
            out.push_str("?***");
        } else {
            out.push_str(url_part);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// 将底层长连接/接口错误映射为 `(错误码, 人话原因)`；严禁输出任何密钥或令牌。
pub fn classify_ws_error(err: &FeishuApiError) -> (String, String) {
    match err {
        FeishuApiError::Unauthorized(raw) => {
            let code = extract_numeric_code(raw).unwrap_or_else(|| "AUTH_INVALID".into());
            (
                code,
                "应用凭据（App ID / App Secret）无效或已失效，请在飞书开放平台核对凭据后重新保存".into(),
            )
        }
        FeishuApiError::NotReady(raw) => {
            let code = extract_numeric_code(raw).unwrap_or_else(|| "NOT_READY".into());
            (
                code,
                "飞书尚未开启长连接或应用版本未发布，请前往开放平台开启「使用长连接接收事件」、检查可用范围并发布版本".into(),
            )
        }
        FeishuApiError::RateLimited(d) => (
            "HTTP_429".into(),
            format!("触发飞书接口限流，将在约 {} 秒后自动重试", d.as_secs().max(1)),
        ),
        FeishuApiError::NotAllowed(raw) => {
            let code = extract_numeric_code(raw).unwrap_or_else(|| "FORBIDDEN".into());
            (
                code,
                "应用权限不足或可用范围受限，请前往飞书开放平台核对权限与可用范围并发布版本".into(),
            )
        }
        FeishuApiError::Other(raw) => {
            let clean = strip_url_queries(raw);
            let low = clean.to_ascii_lowercase();
            if low.contains("first_frame_timeout") || clean.contains("等待飞书首帧确认超时") {
                return (
                    "FIRST_FRAME_TIMEOUT".into(),
                    "长连接已握手但等待飞书首帧确认超时，请检查服务器出网链路或稍后重试".into(),
                );
            }
            if low.contains("timed out") || low.contains("timeout") || clean.contains("超时") {
                return (
                    "TIMEOUT".into(),
                    "连接飞书服务器超时，请检查 Hub 服务器出网、防火墙或代理设置".into(),
                );
            }
            if low.contains("dns") || low.contains("failed to lookup") || low.contains("name or service") {
                return (
                    "DNS_ERROR".into(),
                    "无法解析飞书服务器域名，请检查 Hub 服务器 DNS 配置".into(),
                );
            }
            if low.contains("tls") || low.contains("certificate") || low.contains("ssl") {
                return (
                    "TLS_ERROR".into(),
                    "飞书 TLS/证书校验失败，请检查服务器系统时间与根证书配置".into(),
                );
            }
            if low.contains("connection refused") || low.contains("connection reset") || low.contains("broken pipe") {
                return (
                    "NET_CONN".into(),
                    "无法连接到飞书长连接网关，连接被拒绝或中断，请检查服务器出网连通性".into(),
                );
            }
            let code = extract_numeric_code(&clean).unwrap_or_else(|| {
                if clean.contains("WebSocket") || clean.contains("长连接") {
                    "WS_ERROR".into()
                } else {
                    "CONNECT_FAILED".into()
                }
            });
            (code, clean)
        }
    }
}

/// 启动并维护飞书 WebSocket 长连接直至收到 `shutdown_rx` 信号或鉴权永久失效。
pub async fn run_long_connection(
    api: FeishuBotApi,
    handler: Arc<dyn EventHandler>,
    status_tx: watch::Sender<BotStatusSnapshot>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let timing = Arc::new(Mutex::new(Timing::default()));
    let mut fails: u32 = 0;
    let mut attempt_no: u64 = 0;

    let update_status = |f: &dyn Fn(&mut BotStatusSnapshot)| {
        status_tx.send_modify(|s| f(s));
    };

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        attempt_no = attempt_no.saturating_add(1);
        let attempt_at = now_ms();
        let is_reconnecting = fails > 0 || status_tx.borrow().connected_at.is_some();
        update_status(&|s| {
            s.brand = api.brand();
            s.state = if is_reconnecting {
                BotConnectionState::Reconnecting
            } else {
                BotConnectionState::Connecting
            };
            s.stage = Some(BotConnectionStage::FetchToken);
            s.last_attempt_at = Some(attempt_at);
            s.next_retry_at = None;
            s.reason = None;
        });
        eprintln!(
            "[feishu-ws] 开始第 {attempt_no} 次连接尝试（brand={}, stage=fetch_token）",
            api.brand().as_str()
        );

        let res = connect_once(&api, &handler, &timing, &status_tx, &mut shutdown_rx, &mut fails).await;
        if *shutdown_rx.borrow() {
            break;
        }
        match res {
            Ok(()) => {
                // 正常关闭
                break;
            }
            Err(err @ FeishuApiError::Unauthorized(_)) => {
                let (code, human) = classify_ws_error(&err);
                eprintln!(
                    "[feishu-ws] 第 {attempt_no} 次连接失败（brand={}, state=unauthorized, code={code}, 自动重试=已停止, reason={human}）",
                    api.brand().as_str()
                );
                update_status(&|s| {
                    s.state = BotConnectionState::Unauthorized;
                    s.stage = None;
                    s.reason = Some(human.clone());
                    s.last_error = Some(human.clone());
                    s.last_error_code = Some(code.clone());
                    s.next_retry_at = None;
                });
                return;
            }
            Err(err @ FeishuApiError::NotReady(_)) => {
                let (code, human) = classify_ws_error(&err);
                let delay = Duration::from_secs(60);
                let retry_at = now_ms() + delay.as_millis() as i64;
                eprintln!(
                    "[feishu-ws] 第 {attempt_no} 次连接未就绪（brand={}, state=not_ready, code={code}, 下次自动重试={}s, reason={human}）",
                    api.brand().as_str(),
                    delay.as_secs()
                );
                update_status(&|s| {
                    s.state = BotConnectionState::NotReady;
                    s.stage = None;
                    s.reason = Some(human.clone());
                    s.last_error = Some(human.clone());
                    s.last_error_code = Some(code.clone());
                    s.next_retry_at = Some(retry_at);
                });
                fails = fails.saturating_add(1);
                if !sleep_or_shutdown(&mut shutdown_rx, delay).await {
                    break;
                }
            }
            Err(err) => {
                let (code, human) = classify_ws_error(&err);
                let delay = {
                    let t = timing.lock().unwrap_or_else(|e| e.into_inner());
                    if fails == 0 {
                        let max_ms = t.reconnect_nonce.min(Duration::from_secs(5)).as_millis() as u64;
                        let jitter = rand_u64() % (max_ms.max(1));
                        Duration::from_millis(jitter.max(1_000))
                    } else {
                        let exp = Duration::from_secs(1u64 << fails.min(7));
                        exp.min(t.reconnect_interval.max(Duration::from_secs(2)))
                    }
                };
                let retry_at = now_ms() + delay.as_millis() as i64;
                eprintln!(
                    "[feishu-ws] 第 {attempt_no} 次连接失败（brand={}, state=failed, code={code}, 下次自动重试={}s, reason={human}）",
                    api.brand().as_str(),
                    delay.as_secs().max(1)
                );
                update_status(&|s| {
                    s.state = BotConnectionState::Failed;
                    s.stage = None;
                    s.reason = Some(human.clone());
                    s.last_error = Some(human.clone());
                    s.last_error_code = Some(code.clone());
                    s.next_retry_at = Some(retry_at);
                    s.reconnects = s.reconnects.saturating_add(1);
                });
                fails = fails.saturating_add(1);
                if !sleep_or_shutdown(&mut shutdown_rx, delay).await {
                    break;
                }
            }
        }
    }

    eprintln!("[feishu-ws] 长连接已停止（brand={}）", api.brand().as_str());
    update_status(&|s| {
        s.state = BotConnectionState::Disconnected;
        s.stage = None;
        s.reason = None;
        s.next_retry_at = None;
    });
}

async fn connect_once(
    api: &FeishuBotApi,
    handler: &Arc<dyn EventHandler>,
    timing: &Arc<Mutex<Timing>>,
    status_tx: &watch::Sender<BotStatusSnapshot>,
    shutdown_rx: &mut watch::Receiver<bool>,
    fails: &mut u32,
) -> Result<(), FeishuApiError> {
    // 阶段 1：取令牌并校验机器人身份
    status_tx.send_modify(|s| {
        s.stage = Some(BotConnectionStage::FetchToken);
    });
    let bot = api.bot_info().await?;

    // 阶段 2：申请长连接地址并建立 WebSocket 握手
    status_tx.send_modify(|s| {
        s.stage = Some(BotConnectionStage::DialWs);
    });
    let ep = api.ws_endpoint().await?;
    {
        timing.lock().unwrap_or_else(|e| e.into_inner()).apply(&ep.client_config);
    }

    let (ws_stream, _) = tokio::time::timeout(
        Duration::from_secs(30),
        tokio_tungstenite::connect_async(&ep.url),
    )
    .await
    .map_err(|_| FeishuApiError::Other("连接飞书长连接超时".into()))?
    .map_err(|e| FeishuApiError::Other(format!("建立飞书 WebSocket 失败：{e}")))?;

    let (mut sink, mut stream) = ws_stream.split();

    // 阶段 3：等待首帧（优先接收服务端已推首帧；若 150ms 无入站帧则主动发 ping 并等待首帧/pong 确认）
    status_tx.send_modify(|s| {
        s.stage = Some(BotConnectionStage::WaitFirstFrame);
    });
    let mut initial_msg: Option<WsMessage> = None;
    let mut ping_sent = false;
    let first_frame_deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let probe_ping_at = tokio::time::Instant::now() + Duration::from_millis(150);
    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = sink.close().await;
                    return Ok(());
                }
            }
            _ = tokio::time::sleep_until(probe_ping_at), if !ping_sent => {
                ping_sent = true;
                let ping_bytes = encode_frame(&PbFrame::ping(ep.service_id));
                sink.send(WsMessage::Binary(ping_bytes.into()))
                    .await
                    .map_err(|e| FeishuApiError::Other(format!("发送首帧心跳探测失败：{e}")))?;
            }
            _ = tokio::time::sleep_until(first_frame_deadline) => {
                let _ = sink.close().await;
                return Err(FeishuApiError::Other("等待飞书首帧确认超时（FIRST_FRAME_TIMEOUT）".into()));
            }
            maybe_msg = stream.next() => {
                let Some(msg_res) = maybe_msg else {
                    return Err(FeishuApiError::Other("飞书长连接在首帧确认前已断开".into()));
                };
                let msg = msg_res.map_err(|e| FeishuApiError::Other(format!("等待首帧时读取失败：{e}")))?;
                match msg {
                    WsMessage::Close(_) => {
                        return Err(FeishuApiError::Other("服务端在首帧确认前关闭了长连接".into()));
                    }
                    WsMessage::Ping(p) => {
                        let _ = sink.send(WsMessage::Pong(p)).await;
                        break;
                    }
                    WsMessage::Pong(_) => {
                        break;
                    }
                    WsMessage::Binary(data) => {
                        if let Ok(frame) = decode_frame(&data) {
                            if frame.method == 0 {
                                if frame.header("type") == Some("pong") && !frame.payload.is_empty()
                                    && let Ok(cfg) = serde_json::from_slice::<WsClientConfig>(&frame.payload)
                                {
                                    timing.lock().unwrap_or_else(|e| e.into_inner()).apply(&cfg);
                                }
                                break;
                            }
                            initial_msg = Some(WsMessage::Binary(data));
                            break;
                        }
                    }
                    WsMessage::Text(_) | WsMessage::Frame(_) => {}
                }
            }
        }
    }

    *fails = 0;
    let connected_at = now_ms();
    status_tx.send_modify(|s| {
        s.state = BotConnectionState::Connected;
        s.stage = None;
        s.reason = None;
        s.last_error = None;
        s.last_error_code = None;
        s.next_retry_at = None;
        s.brand = api.brand();
        s.bot_open_id = Some(bot.open_id.clone());
        s.bot_name = Some(bot.app_name.clone());
        s.connected_at = Some(connected_at);
    });
    eprintln!(
        "[feishu-ws] 飞书长连接已就绪（brand={}, bot={}）",
        api.brand().as_str(),
        bot.app_name
    );
    handler.on_connected(&bot.open_id, &bot.app_name).await;

    let mut parts: HashMap<String, Vec<Option<Vec<u8>>>> = HashMap::new();
    let mut next_ping = Instant::now() + timing.lock().unwrap_or_else(|e| e.into_inner()).ping;

    loop {
        let incoming = if let Some(m) = initial_msg.take() {
            Some(Ok(m))
        } else {
            let ping_sleep = tokio::time::sleep_until(tokio::time::Instant::from_std(next_ping));
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        let _ = sink.close().await;
                        return Ok(());
                    }
                    continue;
                }
                _ = ping_sleep => {
                    let ping_bytes = encode_frame(&PbFrame::ping(ep.service_id));
                    sink.send(WsMessage::Binary(ping_bytes.into()))
                        .await
                        .map_err(|e| FeishuApiError::Other(format!("发送长连接心跳失败：{e}")))?;
                    let every = timing.lock().unwrap_or_else(|e| e.into_inner()).ping;
                    next_ping = Instant::now() + every;
                    continue;
                }
                maybe_msg = stream.next() => maybe_msg,
            }
        };
        let Some(msg_res) = incoming else {
            return Err(FeishuApiError::Other("飞书长连接已断开".into()));
        };
        let msg = msg_res.map_err(|e| FeishuApiError::Other(format!("读取长连接帧失败：{e}")))?;
        match msg {
                    WsMessage::Binary(data) => {
                        let Ok(mut frame) = decode_frame(&data) else {
                            continue;
                        };
                        if frame.method == 0 {
                            if frame.header("type") == Some("pong") && !frame.payload.is_empty()
                                && let Ok(cfg) = serde_json::from_slice::<WsClientConfig>(&frame.payload)
                            {
                                timing.lock().unwrap_or_else(|e| e.into_inner()).apply(&cfg);
                            }
                            continue;
                        }
                        // 分片重组（最多 1024 片，并限制并发未完成消息数防内存泄漏）
                        let payload = if let Some(sum) = frame.header("sum").and_then(|s| s.parse::<usize>().ok())
                            && sum > 1
                            && sum <= 1024
                        {
                            let mid = frame.header("message_id").unwrap_or("").to_string();
                            let seq = frame.header("seq").and_then(|s| s.parse::<usize>().ok()).unwrap_or(0);
                            if parts.len() > 256 && !parts.contains_key(&mid) {
                                parts.clear();
                            }
                            let entry = parts.entry(mid.clone()).or_insert_with(|| vec![None; sum]);
                            if seq >= entry.len() {
                                continue;
                            }
                            entry[seq] = Some(frame.payload.clone());
                            if !entry.iter().all(Option::is_some) {
                                continue;
                            }
                            let chunks = parts.remove(&mid).unwrap_or_default();
                            chunks.into_iter().flatten().flatten().collect::<Vec<u8>>()
                        } else {
                            frame.payload.clone()
                        };

                        let started = Instant::now();
                        let is_card_frame = frame.header("type") == Some("card")
                            || payload_is_card_action(&payload);
                        let answer = match parse_ws_payload_checked(api, &payload).await {
                            Ok(Some(ev)) => {
                                let is_card_event = matches!(ev, InboundEvent::CardAction(_));
                                status_tx.send_modify(|s| {
                                    s.last_event_at = Some(now_ms());
                                    s.events_received = s.events_received.saturating_add(1);
                                });
                                match handler.on_event(ev).await {
                                    Some(ans) => Some(ans),
                                    None if is_card_event || is_card_frame => {
                                        let msg = "卡片操作回调未返回处理结果，请刷新状态后重试".to_string();
                                        eprintln!("[devpulse-feishu] {msg}");
                                        api.record_callback_error(msg.clone());
                                        Some(card_callback_response("error", &msg, None))
                                    }
                                    None => None,
                                }
                            }
                            Ok(None) => {
                                if is_card_frame {
                                    let msg = "收到未识别的卡片回调事件，请升级服务端或重新发起任务".to_string();
                                    eprintln!("[devpulse-feishu] {msg}");
                                    api.record_callback_error(msg.clone());
                                    Some(card_callback_response("error", &msg, None))
                                } else {
                                    None
                                }
                            }
                            Err(err) => {
                                let msg = format!("卡片回调解析失败：{err}");
                                eprintln!("[devpulse-feishu] {msg}");
                                api.record_callback_error(msg.clone());
                                if is_card_frame {
                                    Some(card_callback_response("error", &msg, None))
                                } else {
                                    None
                                }
                            }
                        };
                        let mut ack = json!({ "code": 200 });
                        if let Some(ans) = answer
                            && let Ok(raw) = serde_json::to_vec(&ans)
                        {
                            ack["data"] = Value::String(base64::engine::general_purpose::STANDARD.encode(raw));
                        }
                        frame.headers.push(("biz_rt".into(), started.elapsed().as_millis().to_string()));
                        frame.payload = serde_json::to_vec(&ack).unwrap_or_else(|_| br#"{"code":200}"#.to_vec());
                        sink.send(WsMessage::Binary(encode_frame(&frame).into()))
                            .await
                            .map_err(|e| FeishuApiError::Other(format!("回写长连接应答帧失败：{e}")))?;
                    }
                    WsMessage::Ping(p) => {
                        let _ = sink.send(WsMessage::Pong(p)).await;
                    }
                    WsMessage::Close(_) => {
                        return Err(FeishuApiError::Other("服务端关闭了长连接".into()));
                    }
                    _ => {}
                }
    }
}

async fn sleep_or_shutdown(shutdown_rx: &mut watch::Receiver<bool>, dur: Duration) -> bool {
    tokio::select! {
        _ = shutdown_rx.changed() => !*shutdown_rx.borrow(),
        _ = tokio::time::sleep(dur) => !*shutdown_rx.borrow(),
    }
}

fn rand_u64() -> u64 {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    u64::from_le_bytes(b)
}

fn payload_is_card_action(payload: &[u8]) -> bool {
    let Ok(root) = serde_json::from_slice::<Value>(payload) else {
        return false;
    };
    root.pointer("/header/event_type")
        .and_then(Value::as_str)
        == Some("card.action.trigger")
        || root.pointer("/event/action").is_some()
        || root.get("action").is_some()
}

/// 将飞书长连接事件 JSON 载荷解析为标准化 `InboundEvent`；卡片回调字段异常时返回明确错误原因，禁止静默丢弃。
pub async fn parse_ws_payload_checked(api: &FeishuBotApi, payload: &[u8]) -> Result<Option<InboundEvent>, String> {
    let root: Value = serde_json::from_slice(payload).map_err(|e| format!("事件 JSON 损坏：{e}"))?;
    let header = root.get("header");
    let event_type = header
        .and_then(|h| h.get("event_type"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| {
            if root.get("action").is_some() {
                "card.action.trigger"
            } else {
                ""
            }
        });
    if event_type.is_empty() {
        return Ok(None);
    }
    let event_id = header
        .and_then(|h| h.get("event_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let event = root.get("event").unwrap_or(&root);
    let bot_open_id = api.cached_bot().map(|b| b.open_id).unwrap_or_default();

    match event_type {
        "im.message.receive_v1" => {
            let Some(msg) = event.get("message") else {
                return Ok(None);
            };
            let Some(message_id) = msg.get("message_id").and_then(Value::as_str).map(str::to_string) else {
                return Ok(None);
            };
            if message_id.is_empty() {
                return Ok(None);
            }
            let sender = event.get("sender");
            let sender_open_id = sender
                .and_then(|s| s.pointer("/sender_id/open_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let sender_type = sender
                .and_then(|s| s.get("sender_type"))
                .and_then(Value::as_str)
                .unwrap_or("user")
                .to_string();
            let from_self = sender_type == "app"
                || (!bot_open_id.is_empty() && sender_open_id == bot_open_id);

            let chat_id = msg.get("chat_id").and_then(Value::as_str).unwrap_or("").to_string();
            let chat_type = msg.get("chat_type").and_then(Value::as_str).unwrap_or("group");
            let kind = ChatKind::parse(chat_type);
            let place = if kind == ChatKind::Dm {
                let id = if !sender_open_id.is_empty() {
                    sender_open_id.clone()
                } else {
                    chat_id.clone()
                };
                ChatPlace { id, kind: ChatKind::Dm, name: None }
            } else {
                let cname = api.resolve_chat_name(&chat_id).await;
                ChatPlace { id: chat_id.clone(), kind: ChatKind::Group, name: cname }
            };

            let mut mentions = Vec::new();
            let mut other_mentions = Vec::new();
            let mut mentions_bot = false;
            if let Some(arr) = msg.get("mentions").and_then(Value::as_array) {
                for m in arr {
                    let key = m.get("key").and_then(Value::as_str).unwrap_or("").to_string();
                    let oid = m
                        .pointer("/id/open_id")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let name = m.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                    let info = MentionInfo { key, open_id: oid.clone(), name: name.clone() };
                    if !bot_open_id.is_empty() && oid == bot_open_id {
                        mentions_bot = true;
                    } else if !oid.is_empty() {
                        api.cache_user_name(&oid, &name);
                        other_mentions.push(info.clone());
                    }
                    mentions.push(info);
                }
            }

            let msg_type = msg.get("message_type").and_then(Value::as_str).unwrap_or("text");
            let raw_content = msg.get("content").and_then(Value::as_str).unwrap_or("");
            let text = extract_message_text(msg_type, raw_content, &mentions, &bot_open_id);
            let segments = message_segments(&raw_message_text(msg_type, raw_content), &mentions, &bot_open_id);

            let parent_id = msg
                .get("parent_id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let reply_to_bot = match parent_id.as_deref() {
                Some(pid) => api.is_our_message(pid).await,
                None => false,
            };

            let create_time_ms = msg
                .get("create_time")
                .and_then(Value::as_str)
                .and_then(|s| s.parse::<i64>().ok())
                .unwrap_or_else(now_ms);
            let group_chat = (kind == ChatKind::Group).then_some(chat_id.as_str());
            let sender_name = api.resolve_member_name(group_chat, &sender_open_id).await;

            Ok(Some(InboundEvent::Message(InboundMessage {
                event_id,
                message_id,
                parent_id,
                place,
                sender_open_id,
                sender_name,
                sender_type,
                from_self,
                text,
                mentions_bot,
                reply_to_bot,
                other_mentions,
                segments,
                create_time_ms,
            })))
        }
        "im.chat.member.bot.added_v1" => {
            let Some(chat_id) = event.get("chat_id").and_then(Value::as_str).map(str::to_string) else {
                return Ok(None);
            };
            let chat_name = event.get("name").and_then(Value::as_str).map(str::to_string);
            if let Some(ref name) = chat_name {
                api.cache_chat_name(&chat_id, name);
            }
            let operator_open_id = event
                .pointer("/operator_id/open_id")
                .and_then(Value::as_str)
                .map(str::to_string);
            Ok(Some(InboundEvent::BotAdded { chat_id, chat_name, operator_open_id }))
        }
        "im.chat.member.bot.deleted_v1" => {
            let Some(chat_id) = event.get("chat_id").and_then(Value::as_str).map(str::to_string) else {
                return Ok(None);
            };
            let chat_name = event.get("name").and_then(Value::as_str).map(str::to_string);
            Ok(Some(InboundEvent::BotDeleted { chat_id, chat_name }))
        }
        "card.action.trigger" => {
            let operator_open_id = event
                .pointer("/operator/open_id")
                .or_else(|| event.get("open_id"))
                .or_else(|| event.pointer("/operator/user_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "缺少操作人 open_id".to_string())?
                .to_string();
            let raw_val = event
                .pointer("/action/value")
                .ok_or_else(|| "缺少按钮回调 action.value".to_string())?;
            let val = parse_button_callback_value(raw_val)?;
            let message_id = event
                .pointer("/context/open_message_id")
                .or_else(|| event.get("open_message_id"))
                .or_else(|| event.get("message_id"))
                .or_else(|| event.get("host_message_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let fallback_chat = event
                .pointer("/context/open_chat_id")
                .or_else(|| event.get("open_chat_id"))
                .or_else(|| event.get("chat_id"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let place = if val.dm {
                ChatPlace {
                    id: if !val.p.is_empty() { val.p } else { operator_open_id.clone() },
                    kind: ChatKind::Dm,
                    name: None,
                }
            } else {
                let cid = if !val.p.is_empty() { val.p } else { fallback_chat };
                ChatPlace { id: cid, kind: ChatKind::Group, name: None }
            };
            // 卡片回调须在 3 秒内回包，严禁在此发起阻塞 HTTP 查群成员请求，仅读本地缓存
            let operator_name = api.cached_user_name(&operator_open_id);
            Ok(Some(InboundEvent::CardAction(InboundCardAction {
                event_id,
                operator_open_id,
                operator_name,
                message_id,
                place,
                token: val.t,
            })))
        }
        _ => Ok(None),
    }
}

/// 消息原文，@ 仍为占位符。
fn raw_message_text(msg_type: &str, raw_content: &str) -> String {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    match msg_type {
        "text" => v.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
        "post" => extract_post_text(&v),
        "interactive" => extract_interactive_text(&v),
        "image" => "[图片]".into(),
        "file" | "media" => {
            let name = v.get("file_name").and_then(Value::as_str).unwrap_or("文件");
            format!("[文件：{name}]")
        }
        _ => String::new(),
    }
}

/// 按原文顺序切成文字与 @，去掉机器人自身的 @。
fn message_segments(raw: &str, mentions: &[MentionInfo], bot_open_id: &str) -> Vec<MessageSegment> {
    split_mentions(raw, mentions)
        .into_iter()
        .filter_map(|part| match part {
            MentionPart::Text(t) => Some(MessageSegment::Text(crate::sanitize_feishu_text(t))),
            MentionPart::Mention(m) if !bot_open_id.is_empty() && m.open_id == bot_open_id => None,
            MentionPart::Mention(m) => Some(MessageSegment::Mention { open_id: m.open_id.clone(), name: m.name.clone() }),
        })
        .collect()
}

enum MentionPart<'a> {
    Text(&'a str),
    Mention(&'a MentionInfo),
}

/// 按完整占位符切分文本。同一位置取最长的 key：`@_user_1` 是 `@_user_10` 的前缀，
/// 逐个做全文替换会在 @ 满 10 人时把后者改错。
fn split_mentions<'a>(text: &'a str, mentions: &'a [MentionInfo]) -> Vec<MentionPart<'a>> {
    let mut parts = Vec::new();
    let (mut start, mut pos) = (0, 0);
    while pos < text.len() {
        let hit = mentions
            .iter()
            .filter(|m| !m.key.is_empty() && text[pos..].starts_with(m.key.as_str()))
            .max_by_key(|m| m.key.len());
        if let Some(m) = hit {
            if start < pos {
                parts.push(MentionPart::Text(&text[start..pos]));
            }
            parts.push(MentionPart::Mention(m));
            pos += m.key.len();
            start = pos;
        } else {
            pos += text[pos..].chars().next().map_or(1, char::len_utf8);
        }
    }
    if start < text.len() {
        parts.push(MentionPart::Text(&text[start..]));
    }
    parts
}

/// 把占位符换成 `@人名`；`keep` 返回 false 或没有名字的提及直接移除。
fn render_mentions(text: &str, mentions: &[MentionInfo], keep: impl Fn(&MentionInfo) -> bool) -> String {
    split_mentions(text, mentions)
        .into_iter()
        .map(|part| match part {
            MentionPart::Text(t) => t.to_string(),
            MentionPart::Mention(m) if keep(m) && !m.name.is_empty() => format!("@{}", m.name),
            MentionPart::Mention(_) => String::new(),
        })
        .collect()
}

/// 从飞书 `text` / `post` / `interactive` 原始内容提取可读文本，移除机器人自身 `@` 占位符并将其他人 `@` 替换为 `@人名`。
pub fn extract_message_text(
    msg_type: &str,
    raw_content: &str,
    mentions: &[MentionInfo],
    bot_open_id: &str,
) -> String {
    let mut text = raw_message_text(msg_type, raw_content);

    text = render_mentions(&text, mentions, |mn| bot_open_id.is_empty() || mn.open_id != bot_open_id);

    if !mentions.is_empty() {
        text = text
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n");
    }
    crate::sanitize_feishu_text(&text)
}

fn extract_post_text_with_images(v: &Value) -> (String, usize) {
    let node = if v.get("content").is_some() {
        v
    } else if let Some(zh) = v.get("zh_cn") {
        zh
    } else if let Some(en) = v.get("en_us") {
        en
    } else {
        v
    };
    let mut lines = Vec::new();
    let mut image_count = 0usize;
    if let Some(title) = node.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        lines.push(title.trim().to_string());
    }
    if let Some(rows) = node.get("content").and_then(Value::as_array) {
        for row in rows {
            let Some(elems) = row.as_array() else { continue };
            let mut line = String::new();
            for el in elems {
                match el.get("tag").and_then(Value::as_str).unwrap_or("") {
                    "text" | "md" => {
                        if let Some(t) = el.get("text").and_then(Value::as_str) {
                            line.push_str(t);
                        }
                    }
                    "a" => {
                        let t = el.get("text").and_then(Value::as_str).unwrap_or("");
                        let h = el.get("href").and_then(Value::as_str).unwrap_or("");
                        if !t.is_empty() && t != h {
                            line.push_str(&format!("{t} ({h})"));
                        } else {
                            line.push_str(h);
                        }
                    }
                    "at" => {
                        let uid = el.get("user_id").and_then(Value::as_str).unwrap_or("");
                        let uname = el.get("user_name").and_then(Value::as_str).unwrap_or("");
                        if uid.starts_with("@_") {
                            line.push_str(uid);
                        } else if !uname.is_empty() {
                            line.push_str(&format!("@{uname}"));
                        }
                    }
                    "img" => {
                        image_count += 1;
                        let desc = el
                            .get("alt")
                            .or_else(|| el.get("text"))
                            .or_else(|| el.get("title"))
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if !line.is_empty() && !line.ends_with(char::is_whitespace) {
                            line.push(' ');
                        }
                        if let Some(d) = desc {
                            line.push_str(&format!("[图片：{d}]"));
                        } else {
                            line.push_str("[图片]");
                        }
                    }
                    "media" => {
                        let name = el
                            .get("file_name")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        if !line.is_empty() && !line.ends_with(char::is_whitespace) {
                            line.push(' ');
                        }
                        match name {
                            Some(n) => line.push_str(&format!("[视频：{n}]")),
                            None => line.push_str("[视频]"),
                        }
                    }
                    "code_block" => {
                        let lang = el.get("language").and_then(Value::as_str).unwrap_or("");
                        let body = el.get("text").and_then(Value::as_str).unwrap_or("");
                        line.push_str(&format!("```{lang}\n{body}\n```"));
                    }
                    "hr" => {
                        line.push_str("---");
                    }
                    _ => {}
                }
            }
            lines.push(line);
        }
    }
    (lines.join("\n"), image_count)
}

fn extract_post_text(v: &Value) -> String {
    extract_post_text_with_images(v).0
}

fn collect_card_json2_lines(elems: &[Value], lines: &mut Vec<String>) {
    for el in elems {
        let tag = el.get("tag").and_then(Value::as_str).unwrap_or("");
        match tag {
            "markdown" | "lark_md" | "plain_text" => {
                if let Some(t) = el.get("content").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                    lines.push(t.to_string());
                }
            }
            "div" => {
                if let Some(t) = el
                    .pointer("/text/content")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    lines.push(t.to_string());
                }
                if let Some(fields) = el.get("fields").and_then(Value::as_array) {
                    for f in fields {
                        if let Some(t) = f
                            .pointer("/text/content")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            lines.push(t.to_string());
                        }
                    }
                }
            }
            "column_set" => {
                if let Some(cols) = el.get("columns").and_then(Value::as_array) {
                    for col in cols {
                        if let Some(sub) = col.get("elements").and_then(Value::as_array) {
                            collect_card_json2_lines(sub, lines);
                        }
                    }
                }
            }
            "note" => {
                if let Some(sub) = el.get("elements").and_then(Value::as_array) {
                    collect_card_json2_lines(sub, lines);
                }
            }
            _ => {}
        }
    }
}

fn extract_interactive_text(v: &Value) -> String {
    let mut lines = Vec::new();
    // 兼容飞书 IM 拉取返回的简化卡片结构（title + elements[][]）
    if let Some(t) = v.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty()) {
        lines.push(t.trim().to_string());
    }
    if let Some(rows) = v.get("elements").and_then(Value::as_array) {
        for row in rows {
            if let Some(elems) = row.as_array() {
                let mut line = String::new();
                for el in elems {
                    if let Some(t) = el.get("text").and_then(Value::as_str) {
                        line.push_str(t);
                    }
                }
                if !line.trim().is_empty() {
                    lines.push(line.trim().to_string());
                }
            }
        }
        if lines.is_empty() {
            collect_card_json2_lines(rows, &mut lines);
        }
    }
    // 兼容卡片 JSON 2.0 结构（header.title.content + body.elements[]）
    if let Some(t) = v
        .pointer("/header/title/content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if !lines.iter().any(|l| l == t) {
            lines.push(t.to_string());
        }
    }
    if let Some(body_elems) = v.pointer("/body/elements").and_then(Value::as_array) {
        collect_card_json2_lines(body_elems, &mut lines);
    }
    if lines.is_empty() {
        "[卡片消息]".into()
    } else {
        lines.join("\n")
    }
}

/// 从 `GET /open-apis/im/v1/messages/{message_id}` 拉取到的单条被引用消息内容提取可读文本与图片数量。
/// 与入站事件不同，引用原文保留全部 `@人名` 替换结果（不删除被引用消息里的 `@机器人` 语义），
/// 并对纯图片、富文本图文、文件、音视频、卡片、合并转发等给出清晰说明。
pub fn extract_quoted_message_text(
    msg_type: &str,
    raw_content: &str,
    mentions: &[MentionInfo],
) -> (String, usize) {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let mut image_count = 0usize;
    let mut text = match msg_type {
        "text" => v.get("text").and_then(Value::as_str).unwrap_or("").to_string(),
        "post" => {
            let (raw_post, imgs) = extract_post_text_with_images(&v);
            image_count = imgs;
            let stripped_imgs = raw_post.replace("[图片]", "").trim().to_string();
            if imgs > 0 && stripped_imgs.is_empty() {
                if imgs == 1 {
                    "[图片（原图见飞书群消息）]".into()
                } else {
                    format!("[共 {imgs} 张图片（原图见飞书群消息）]")
                }
            } else {
                raw_post
            }
        }
        "image" => {
            image_count = 1;
            let desc = v
                .get("alt")
                .or_else(|| v.get("description"))
                .or_else(|| v.get("title"))
                .or_else(|| v.get("caption"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match desc {
                Some(d) => format!("[图片：{d}（原图见飞书群消息）]"),
                None => "[图片（原图见飞书群消息）]".into(),
            }
        }
        "file" => {
            let name = v
                .get("file_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match name {
                Some(n) => format!("[文件：{n}]"),
                None => "[文件]".into(),
            }
        }
        "media" => {
            let name = v
                .get("file_name")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match name {
                Some(n) => format!("[视频：{n}]"),
                None => "[视频]".into(),
            }
        }
        "audio" => "[语音消息]".into(),
        "interactive" => extract_interactive_text(&v),
        "merge_forward" => "[合并转发消息（请在飞书群查看详情）]".into(),
        "share_chat" => "[分享群聊]".into(),
        "share_user" => "[分享名片]".into(),
        "sticker" => "[表情包]".into(),
        other => {
            if let Some(t) = v.get("text").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
                t.to_string()
            } else if !other.trim().is_empty() {
                format!("[飞书消息（类型：{other}）]")
            } else {
                String::new()
            }
        }
    };

    text = render_mentions(&text, mentions, |_| true);

    if !mentions.is_empty() {
        text = text
            .lines()
            .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
            .collect::<Vec<_>>()
            .join("\n");
    }
    (crate::sanitize_feishu_text(&text), image_count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Brand;
    use axum::{Json, Router, routing::{get, post}};

    struct CaptureHandler {
        events: Arc<Mutex<Vec<String>>>,
    }

    impl EventHandler for CaptureHandler {
        fn on_event(&self, event: InboundEvent) -> BoxFuture<'_, Option<Value>> {
            let events = self.events.clone();
            Box::pin(async move {
                match event {
                    InboundEvent::Message(m) => {
                        events.lock().unwrap().push(format!("msg:{}:{}", m.mentions_bot, m.text));
                        None
                    }
                    InboundEvent::CardAction(c) => {
                        events.lock().unwrap().push(format!("card:{}", c.token));
                        Some(json!({"toast": {"type": "info", "content": "已处理"}}))
                    }
                    _ => None,
                }
            })
        }
    }

    #[test]
    fn extracts_group_mention_text_stripping_bot() {
        let mentions = vec![
            MentionInfo { key: "@_user_1".into(), open_id: "ou_bot".into(), name: "DevPulse".into() },
            MentionInfo { key: "@_user_2".into(), open_id: "ou_alice".into(), name: "小周".into() },
        ];
        let cleaned = extract_message_text(
            "text",
            r#"{"text":"@_user_1 帮我看下 @_user_2 提的登录报错"}"#,
            &mentions,
            "ou_bot",
        );
        assert_eq!(cleaned, "帮我看下 @小周 提的登录报错");
    }

    #[test]
    fn ten_or_more_mentions_keep_every_name_in_place() {
        // 机器人占 @_user_1，另有 11 人：@_user_10 ~ @_user_12 都以 @_user_1 开头
        let mut mentions = vec![MentionInfo { key: "@_user_1".into(), open_id: "ou_bot".into(), name: "DevPulse".into() }];
        let mut raw = String::from("@_user_1 联调");
        let mut want = String::from("联调");
        for n in 2..=12 {
            mentions.push(MentionInfo { key: format!("@_user_{n}"), open_id: format!("ou_{n}"), name: format!("成员{n}") });
            raw.push_str(&format!(" @_user_{n} 任务{n}"));
            want.push_str(&format!(" @成员{n} 任务{n}"));
        }
        let content = json!({ "text": raw }).to_string();
        assert_eq!(extract_message_text("text", &content, &mentions, "ou_bot"), want);
        assert_eq!(extract_quoted_message_text("text", &content, &mentions).0, format!("@DevPulse {want}"));
        let split = crate::collab::split_collab(&message_segments(&raw, &mentions, "ou_bot"), str::to_string);
        assert_eq!(split.goal, "联调");
        let got: Vec<_> = split.parts.iter().map(|p| (p.open_id.clone(), p.work.clone())).collect();
        assert_eq!(got, (2..=12).map(|n| (format!("ou_{n}"), format!("任务{n}"))).collect::<Vec<_>>());
    }

    #[test]
    fn extracts_quoted_message_text_for_text_post_image_and_card_json2() {
        let mentions = vec![MentionInfo {
            key: "@_user_1".into(),
            open_id: "ou_bob".into(),
            name: "小博".into(),
        }];
        let (txt, imgs) = extract_quoted_message_text(
            "text",
            r#"{"text":"@_user_1 结算页点击支付报 502"}"#,
            &mentions,
        );
        assert_eq!(txt, "@小博 结算页点击支付报 502");
        assert_eq!(imgs, 0);

        let (img_txt, img_cnt) = extract_quoted_message_text(
            "image",
            r#"{"image_key":"img_v3_01"}"#,
            &[],
        );
        assert_eq!(img_txt, "[图片（原图见飞书群消息）]");
        assert_eq!(img_cnt, 1);

        let (post_txt, post_imgs) = extract_quoted_message_text(
            "post",
            r#"{"title":"支付超时报错","content":[[{"tag":"text","text":"订单页一直转圈"},{"tag":"img","image_key":"img_1"}]]}"#,
            &[],
        );
        assert_eq!(post_imgs, 1);
        assert!(post_txt.contains("支付超时报错"));
        assert!(post_txt.contains("订单页一直转圈 [图片]"));

        let (post_only_imgs, only_cnt) = extract_quoted_message_text(
            "post",
            r#"{"content":[[{"tag":"img","image_key":"img_1"},{"tag":"img","image_key":"img_2"}]]}"#,
            &[],
        );
        assert_eq!(only_cnt, 2);
        assert_eq!(post_only_imgs, "[共 2 张图片（原图见飞书群消息）]");

        let (card_txt, _) = extract_quoted_message_text(
            "interactive",
            r#"{"schema":"2.0","header":{"title":{"content":"监控告警"}},"body":{"elements":[{"tag":"markdown","content":"订单服务 5xx 飙升"}]}}"#,
            &[],
        );
        assert!(card_txt.contains("监控告警"));
        assert!(card_txt.contains("订单服务 5xx 飙升"));
    }

    #[tokio::test]
    async fn long_connection_reassembles_chunks_and_sends_ack_with_card_toast() {
        // 1. Mock WebSocket server sending a 2-chunk message event + a card callback event
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let acked = Arc::new(Mutex::new(Vec::<PbFrame>::new()));
        let acked_srv = acked.clone();

        let ws_task = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();

            // 发送一个分 2 片的 im.message.receive_v1 事件
            let msg_payload = serde_json::to_vec(&json!({
                "header": {"event_id": "ev_1", "event_type": "im.message.receive_v1"},
                "event": {
                    "sender": {"sender_id": {"open_id": "ou_u1"}, "sender_type": "user"},
                    "message": {
                        "message_id": "om_1",
                        "chat_id": "oc_grp1",
                        "chat_type": "group",
                        "message_type": "text",
                        "content": "{\"text\":\"@_user_1 修一下构建\"}",
                        "mentions": [{"key": "@_user_1", "id": {"open_id": "ou_bot1"}, "name": "DevPulse"}]
                    }
                }
            }))
            .unwrap();
            let mid = msg_payload.len() / 2;
            for (seq, part) in [(&msg_payload[..mid]), (&msg_payload[mid..])].into_iter().enumerate() {
                let f = PbFrame {
                    seq: (seq + 1) as u64,
                    service: 7,
                    method: 1,
                    headers: vec![
                        ("type".into(), "event".into()),
                        ("message_id".into(), "chunk_msg_1".into()),
                        ("sum".into(), "2".into()),
                        ("seq".into(), seq.to_string()),
                    ],
                    payload: part.to_vec(),
                    ..Default::default()
                };
                ws.send(WsMessage::Binary(encode_frame(&f).into())).await.unwrap();
            }
            if let Some(Ok(WsMessage::Binary(b))) = ws.next().await {
                acked_srv.lock().unwrap().push(decode_frame(&b).unwrap());
            }

            // 发送一个 card.action.trigger 回调帧
            let card_payload = serde_json::to_vec(&json!({
                "header": {"event_id": "ev_2", "event_type": "card.action.trigger"},
                "event": {
                    "operator": {"open_id": "ou_u1"},
                    "action": {"value": {"t": "approve_xyz", "p": "oc_grp1"}},
                    "context": {"open_message_id": "om_card1", "open_chat_id": "oc_grp1"}
                }
            }))
            .unwrap();
            let cf = PbFrame {
                seq: 3,
                service: 7,
                method: 1,
                headers: vec![("type".into(), "card".into())],
                payload: card_payload,
                ..Default::default()
            };
            ws.send(WsMessage::Binary(encode_frame(&cf).into())).await.unwrap();
            if let Some(Ok(WsMessage::Binary(b))) = ws.next().await {
                acked_srv.lock().unwrap().push(decode_frame(&b).unwrap());
            }
        });

        // 2. Mock Feishu Open API server
        let ws_url = format!("ws://{ws_addr}/ws?service_id=7");
        let http_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_ws", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|| async { Json(json!({"code": 0, "bot": {"open_id": "ou_bot1", "app_name": "DevPulse"}})) }),
            )
            .route(
                "/open-apis/im/v1/chats/{id}",
                get(|| async { Json(json!({"code": 0, "data": {"name": "研发群"}})) }),
            )
            .route(
                "/open-apis/im/v1/chats/{id}/members",
                get(|| async { Json(json!({"code": 0, "data": {"items": [{"member_id": "ou_u1", "name": "小张"}]}})) }),
            )
            .route(
                "/callback/ws/endpoint",
                post(move || {
                    let ws_url = ws_url.clone();
                    async move {
                        Json(json!({
                            "code": 0,
                            "data": {
                                "URL": ws_url,
                                "ClientConfig": {"PingInterval": 60, "ReconnectInterval": 30, "ReconnectNonce": 1}
                            }
                        }))
                    }
                }),
            );
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_srv = tokio::spawn(async move { axum::serve(http_listener, http_app).await.unwrap() });

        let api = FeishuBotApi::with_base("cli_1", "sec_1", Brand::Feishu, format!("http://{http_addr}"));
        let events = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(CaptureHandler { events: events.clone() });
        let (status_tx, status_rx) = watch::channel(BotStatusSnapshot::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let runner = tokio::spawn(run_long_connection(api, handler, status_tx, shutdown_rx));
        ws_task.await.unwrap();
        let _ = shutdown_tx.send(true);
        let _ = runner.await;
        http_srv.abort();
        let _ = http_srv.await;

        assert_eq!(status_rx.borrow().events_received, 2);
        let evs = events.lock().unwrap().clone();
        assert_eq!(evs, vec!["msg:true:修一下构建", "card:approve_xyz"]);

        let ack_frames = acked.lock().unwrap();
        assert_eq!(ack_frames.len(), 2);
        let ack1: Value = serde_json::from_slice(&ack_frames[0].payload).unwrap();
        assert_eq!(ack1["code"], 200);
        assert!(ack_frames[0].header("biz_rt").is_some());

        let ack2: Value = serde_json::from_slice(&ack_frames[1].payload).unwrap();
        assert_eq!(ack2["code"], 200);
        let toast_raw = base64::engine::general_purpose::STANDARD
            .decode(ack2["data"].as_str().unwrap())
            .unwrap();
        let toast_json: Value = serde_json::from_slice(&toast_raw).unwrap();
        assert_eq!(toast_json["toast"]["content"], "已处理");
    }

    #[tokio::test]
    async fn card_callback_parse_failure_and_string_dm_are_handled_without_silence() {
        let api = FeishuBotApi::with_base("cli_err", "sec_err", Brand::Feishu, "http://127.0.0.1:9");
        api.cache_user_name("ou_u1", "小周");

        // 1. 兼容 dm="true" 与顶层 message_id/chat_id 字段
        let ok_payload = serde_json::to_vec(&json!({
            "header": {"event_id": "ev_dm_str", "event_type": "card.action.trigger"},
            "event": {
                "operator": {"open_id": "ou_u1"},
                "action": {"value": {"t": "hcan_abc", "dm": "true"}},
                "message_id": "om_top_1",
                "chat_id": "oc_top_1"
            }
        }))
        .unwrap();
        let ev = parse_ws_payload_checked(&api, &ok_payload).await.unwrap().unwrap();
        match ev {
            InboundEvent::CardAction(act) => {
                assert_eq!(act.token, "hcan_abc");
                assert_eq!(act.message_id, "om_top_1");
                assert_eq!(act.place.kind, ChatKind::Dm);
                assert_eq!(act.place.id, "ou_u1");
                assert_eq!(act.operator_name.as_deref(), Some("小周"));
            }
            other => panic!("expected CardAction, got {other:?}"),
        }

        // 2. 缺失令牌的坏卡片帧在长连接里必须回传 error toast 并记录 last_send_error（禁止静默）
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let acked = Arc::new(Mutex::new(Vec::<PbFrame>::new()));
        let acked_srv = acked.clone();

        let ws_task = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            let bad_card = serde_json::to_vec(&json!({
                "header": {"event_id": "ev_bad_1", "event_type": "card.action.trigger"},
                "event": {
                    "operator": {"open_id": "ou_u1"},
                    "action": {"value": {"p": "oc_grp1"}}
                }
            }))
            .unwrap();
            let f = PbFrame {
                seq: 1,
                service: 7,
                method: 1,
                headers: vec![("type".into(), "card".into())],
                payload: bad_card,
                ..Default::default()
            };
            ws.send(WsMessage::Binary(encode_frame(&f).into())).await.unwrap();
            if let Some(Ok(WsMessage::Binary(b))) = ws.next().await {
                acked_srv.lock().unwrap().push(decode_frame(&b).unwrap());
            }
        });

        let ws_url = format!("ws://{ws_addr}/ws?service_id=7");
        let http_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_ws", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|| async { Json(json!({"code": 0, "bot": {"open_id": "ou_bot1", "app_name": "DevPulse"}})) }),
            )
            .route(
                "/callback/ws/endpoint",
                post(move || {
                    let ws_url = ws_url.clone();
                    async move { Json(json!({"code": 0, "data": {"URL": ws_url}})) }
                }),
            );
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_srv = tokio::spawn(async move { axum::serve(http_listener, http_app).await.unwrap() });

        let ws_api = FeishuBotApi::with_base("cli_2", "sec_2", Brand::Feishu, format!("http://{http_addr}"));
        let events = Arc::new(Mutex::new(Vec::new()));
        let handler = Arc::new(CaptureHandler { events });
        let (status_tx, _status_rx) = watch::channel(BotStatusSnapshot::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);

        let runner = tokio::spawn(run_long_connection(ws_api.clone(), handler, status_tx, shutdown_rx));
        ws_task.await.unwrap();
        let _ = shutdown_tx.send(true);
        let _ = runner.await;
        http_srv.abort();
        let _ = http_srv.await;

        let frames = acked.lock().unwrap();
        assert_eq!(frames.len(), 1);
        let ack: Value = serde_json::from_slice(&frames[0].payload).unwrap();
        assert_eq!(ack["code"], 200);
        let data_raw = base64::engine::general_purpose::STANDARD
            .decode(ack["data"].as_str().expect("坏卡片帧必须返回可见错误 toast"))
            .unwrap();
        let data_json: Value = serde_json::from_slice(&data_raw).unwrap();
        assert_eq!(data_json["toast"]["type"], "error");
        assert!(data_json["toast"]["content"].as_str().unwrap().contains("卡片回调解析失败"));
        assert!(ws_api.last_send_error().is_some());
    }

    #[tokio::test]
    async fn ws_first_frame_ping_pong_and_failure_report_code_attempt_and_retry_countdown() {
        // 1. 错误分类提取错误码并脱敏 URL 查询参数（不泄密钥/ticket）
        let (code_u, reason_u) = classify_ws_error(&FeishuApiError::Unauthorized("code 99991663: bad secret".into()));
        assert_eq!(code_u, "99991663");
        assert!(reason_u.contains("凭据"));
        let (code_nr, reason_nr) = classify_ws_error(&FeishuApiError::NotReady("code 1000040343 not enabled".into()));
        assert_eq!(code_nr, "1000040343");
        assert!(reason_nr.contains("开启长连接"));
        let (_, reason_q) = classify_ws_error(&FeishuApiError::Other(
            "建立飞书 WebSocket 失败：wss://msg.feishu.cn/ws?ticket=SECRET_TICKET_123".into(),
        ));
        assert!(!reason_q.contains("SECRET_TICKET_123"));

        // 2. 空闲服务端：客户端在 150ms 后发 ping，服务端回 pong 确认首帧 -> 状态转为 Connected 且清空错误
        let ws_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ws_addr = ws_listener.local_addr().unwrap();
        let ws_task = tokio::spawn(async move {
            let (stream, _) = ws_listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            if let Some(Ok(WsMessage::Binary(b))) = ws.next().await {
                let ping = decode_frame(&b).unwrap();
                assert_eq!(ping.method, 0);
                assert_eq!(ping.header("type"), Some("ping"));
                let pong = PbFrame {
                    seq: ping.seq,
                    log_id: ping.log_id,
                    service: ping.service,
                    method: 0,
                    headers: vec![("type".into(), "pong".into())],
                    payload: br#"{"PingInterval":60}"#.to_vec(),
                    ..Default::default()
                };
                ws.send(WsMessage::Binary(encode_frame(&pong).into())).await.unwrap();
                // 保持连接直到客户端主动关闭
                let _ = ws.next().await;
            }
        });

        let ws_url = format!("ws://{ws_addr}/ws?service_id=9");
        let http_app = Router::new()
            .route(
                "/open-apis/auth/v3/tenant_access_token/internal",
                post(|| async { Json(json!({"code": 0, "tenant_access_token": "tok_ok", "expire": 7200})) }),
            )
            .route(
                "/open-apis/bot/v3/info",
                get(|| async { Json(json!({"code": 0, "bot": {"open_id": "ou_ping", "app_name": "PingBot"}})) }),
            )
            .route(
                "/callback/ws/endpoint",
                post(move || {
                    let ws_url = ws_url.clone();
                    async move { Json(json!({"code": 0, "data": {"URL": ws_url}})) }
                }),
            );
        let http_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let http_addr = http_listener.local_addr().unwrap();
        let http_srv = tokio::spawn(async move { axum::serve(http_listener, http_app).await.unwrap() });

        let api_ok = FeishuBotApi::with_base("cli_ping", "sec_ping", Brand::Feishu, format!("http://{http_addr}"));
        let handler = Arc::new(CaptureHandler { events: Arc::new(Mutex::new(Vec::new())) });
        let (status_tx, mut status_rx) = watch::channel(BotStatusSnapshot::default());
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let runner = tokio::spawn(run_long_connection(api_ok, handler.clone(), status_tx, shutdown_rx));

        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if status_rx.borrow().state == BotConnectionState::Connected {
                    break;
                }
                status_rx.changed().await.unwrap();
            }
        })
        .await
        .expect("首帧 pong 确认后应进入 Connected");

        let snap = status_rx.borrow().clone();
        assert_eq!(snap.state, BotConnectionState::Connected);
        assert_eq!(snap.stage, None);
        assert!(snap.connected_at.is_some());
        assert!(snap.last_attempt_at.is_some());
        assert!(snap.last_error.is_none());
        assert!(snap.next_retry_at.is_none());

        let _ = shutdown_tx.send(true);
        let _ = runner.await;
        let _ = ws_task.await;
        http_srv.abort();
        let _ = http_srv.await;

        // 3. 连接失败：进入 Failed（非 Disconnected），带人话原因、错误码、最近尝试时间与下次重试倒计时
        let api_fail = FeishuBotApi::with_base("cli_fail", "sec_fail", Brand::Feishu, "http://127.0.0.1:1");
        let (ftx, mut frx) = watch::channel(BotStatusSnapshot::default());
        let (fshut_tx, fshut_rx) = watch::channel(false);
        let fail_runner = tokio::spawn(run_long_connection(api_fail, handler, ftx, fshut_rx));
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                if frx.borrow().state == BotConnectionState::Failed {
                    break;
                }
                frx.changed().await.unwrap();
            }
        })
        .await
        .expect("连接失败后应进入 Failed 状态");
        let fsnap = frx.borrow().clone();
        assert_eq!(fsnap.state, BotConnectionState::Failed);
        assert_eq!(fsnap.stage, None);
        assert!(fsnap.last_attempt_at.is_some());
        assert!(fsnap.last_error.as_deref().is_some_and(|s| !s.is_empty()));
        assert!(fsnap.last_error_code.as_deref().is_some_and(|s| !s.is_empty()));
        assert!(fsnap.next_retry_at.unwrap() > fsnap.last_attempt_at.unwrap());
        let _ = fshut_tx.send(true);
        let _ = fail_runner.await;
    }
}
