//! 运维日志出口：后台告警除了打到标准错误，也交给桌面端写入本机滚动日志（Windows 正式版没有控制台）。
//! 只传状态、编号和错误原因，不要传提示词、代码或对话内容；落盘前由接收方脱敏。

use std::sync::OnceLock;

type Sink = fn(level: &str, source: &str, message: &str);

static SINK: OnceLock<Sink> = OnceLock::new();

/// 注册接收方；只有第一次生效。
pub fn set_sink(sink: Sink) {
    let _ = SINK.set(sink);
}

pub fn warn(source: &str, message: &str) {
    eprintln!("[{source}] {message}");
    if let Some(sink) = SINK.get() {
        sink("warn", source, message);
    }
}

/// 取末尾不超过 `max` 个字符：进程输出最有用的是最后一段。
pub fn tail_chars(text: &str, max: usize) -> String {
    let text = text.trim();
    let skip = text.chars().count().saturating_sub(max);
    if skip == 0 { text.to_string() } else { format!("…{}", text.chars().skip(skip).collect::<String>()) }
}
