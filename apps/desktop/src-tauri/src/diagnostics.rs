//! 诊断与反馈采集引擎：
//! - 统一自动脱敏（密钥/令牌/JWT/查询串凭据/路径用户名/UNC/私网 IP/内网域名）；
//! - 内存环形缓冲 + 有界滚动日志文件（`<data_dir>/logs/diagnostics.log`，上限 512 KiB），解决 Windows 发布版无 stderr 问题；
//! - 全链路诊断快照采集（版本提交号、OS、Agent 与模型、任务/会话 ID、原始报错、日志尾部、Hub 健康与版本、飞书连接状态、配置自检、最近状态流转）；
//! - 结构化诊断包文件导出（`.json` / `.md`，支持原生保存对话框与直接导出）。

use std::collections::{HashMap, VecDeque};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use devpulse_core::ids::now_ms;
use devpulse_core::model::{TaskDetail, TurnStatus};
use devpulse_feishu::BotStatusSnapshot;
use devpulse_runner::{EngineEvent, codex_config, git, kb_qa, storage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, State};
use tauri_plugin_dialog::DialogExt;

use crate::{AppState, feishu, hub::HubStreamStatus, updater};

const MAX_LOG_ENTRIES: usize = 200;
const MAX_TRANSITIONS: usize = 80;
/// 同一条告警在此时间内只记一次，之后再出现时补上省略次数。
const REPEAT_WINDOW_MS: i64 = 10 * 60_000;
const MAX_LOG_FILE_BYTES: u64 = 512 * 1024;
const REMOTE_PROBE_TIMEOUT: Duration = Duration::from_secs(4);

// ---------------------------------------------------------------- 数据结构

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiagnosticLogEntry {
    pub ts_ms: i64,
    /// `info` | `warn` | `error`
    pub level: String,
    pub source: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatusTransition {
    pub ts_ms: i64,
    /// `task` | `session` | `turn` | `progress` | `hub_stream` | `feishu_bot` | `engine`
    pub entity: String,
    pub entity_id: String,
    pub from_status: Option<String>,
    pub to_status: String,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticAppInfo {
    pub version: String,
    pub build_tag: Option<String>,
    pub build_commit: Option<String>,
    pub os: String,
    pub arch: String,
    pub schema_version: i64,
    pub protocol_version: u32,
    pub device_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticTurnBrief {
    pub turn_id: String,
    pub ordinal: i64,
    pub intent: String,
    pub status: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub failure_kind: Option<String>,
    pub failure_message: Option<String>,
    pub started_at: Option<i64>,
    pub ended_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticTaskContext {
    pub task_id: String,
    pub task_status: String,
    pub task_scratch: bool,
    pub space_id: String,
    pub space_kind: String,
    pub session_id: Option<String>,
    pub session_status: Option<String>,
    pub engine: Option<String>,
    pub engine_thread_id: Option<String>,
    pub workspace_mode: Option<String>,
    pub turn_id: Option<String>,
    pub turn_ordinal: Option<i64>,
    pub turn_status: Option<String>,
    pub failure_kind: Option<String>,
    pub failure_message: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub recent_turns: Vec<DiagnosticTurnBrief>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticAgentBrief {
    pub id: String,
    pub name: String,
    pub driver: String,
    pub found: bool,
    pub enabled: bool,
    pub version: Option<String>,
    pub default_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticAgentsSummary {
    pub default_agent: String,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub runtime_mode: String,
    pub installed_count: usize,
    pub enabled_count: usize,
    pub items: Vec<DiagnosticAgentBrief>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticConfigCheck {
    pub git_ok: bool,
    pub git_version: Option<String>,
    pub git_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_longpaths_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_longpaths_state: Option<String>,
    pub codex_config_status: String,
    pub codex_config_exists: bool,
    pub codex_config_issue_keys: Vec<String>,
    pub codex_config_can_auto_repair: bool,
    pub codex_config_summary: String,
    pub data_dir_source: String,
    pub data_dir_on_c_drive: bool,
    pub exec_dir_separate: bool,
    pub should_prompt_location: bool,
    pub hub_migration_pending: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticHubStatus {
    pub space_id: String,
    pub team_name: String,
    pub url_masked: String,
    pub connected: bool,
    pub reachable: bool,
    pub latency_ms: Option<u64>,
    pub version: Option<String>,
    pub commit: Option<String>,
    pub schema: Option<i64>,
    pub protocol_ok: Option<bool>,
    pub protocol_error: Option<String>,
    pub initialized: Option<bool>,
    pub closed: Option<bool>,
    pub migration_status: Option<String>,
    pub features: Vec<String>,
    pub health_error: Option<String>,
    pub stream_mode: Option<String>,
    pub stream_connected: Option<bool>,
    pub stream_last_seq: Option<i64>,
    pub stream_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticFeishuBotStatus {
    pub configured: bool,
    pub enabled: bool,
    pub brand: String,
    pub state: String,
    pub stage: Option<String>,
    pub last_attempt_at: Option<i64>,
    pub connected_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_error_code: Option<String>,
    pub next_retry_at: Option<i64>,
    pub reconnects: u64,
    pub events_received: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticFeishuDocsStatus {
    pub configured: bool,
    pub oauth_bound: bool,
    pub poll_enabled: bool,
    pub poll_interval_secs: u64,
    pub binding_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticHubFeishuStatus {
    pub space_id: String,
    pub team_name: String,
    pub configured: bool,
    pub enabled: bool,
    pub brand: Option<String>,
    pub state: String,
    pub stage: Option<String>,
    pub last_attempt_at: Option<i64>,
    pub connected_at: Option<i64>,
    pub last_error: Option<String>,
    pub last_error_code: Option<String>,
    pub next_retry_at: Option<i64>,
    pub reconnects: Option<u64>,
    pub events_received: Option<u64>,
    pub probe_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticFeishuSummary {
    pub personal_bot: DiagnosticFeishuBotStatus,
    pub personal_docs: DiagnosticFeishuDocsStatus,
    pub hub_bots: Vec<DiagnosticHubFeishuStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticErrorItem {
    pub source: String,
    pub message: String,
    pub ts_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticSnapshot {
    pub format: u32,
    pub collected_at_ms: i64,
    pub app: DiagnosticAppInfo,
    pub active_context: Option<DiagnosticTaskContext>,
    pub agents: DiagnosticAgentsSummary,
    pub config_check: DiagnosticConfigCheck,
    pub hubs: Vec<DiagnosticHubStatus>,
    pub feishu: DiagnosticFeishuSummary,
    pub raw_errors: Vec<DiagnosticErrorItem>,
    pub recent_transitions: Vec<StatusTransition>,
    pub log_tail: Vec<DiagnosticLogEntry>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct DiagnosticCollectRequest {
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub space_id: Option<String>,
    #[serde(default)]
    pub error_raw: Option<String>,
    #[serde(default)]
    pub stage: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct FeedbackPayload {
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub phenomenon: Option<String>,
    #[serde(default)]
    pub expected: Option<String>,
    #[serde(default)]
    pub repro_steps: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExportDiagnosticsBundleRequest {
    #[serde(default)]
    pub task_id: Option<String>,
    #[serde(default)]
    pub space_id: Option<String>,
    #[serde(default)]
    pub error_raw: Option<String>,
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub feedback: Option<FeedbackPayload>,
    #[serde(default)]
    pub markdown: Option<String>,
    /// `"json"` | `"markdown"`
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default = "default_true")]
    pub save_with_dialog: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportDiagnosticsResult {
    pub path: String,
    pub dir: String,
    pub bytes: usize,
    pub format: String,
}

// ---------------------------------------------------------------- 自动脱敏引擎

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=' | b'~')
}

fn is_path_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'/' | b'\\' | b'"' | b'\'' | b'`' | b'<' | b'>' | b')' | b']' | b'}' | b',' | b';')
}

fn is_word_boundary_before(s: &str, idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = s.as_bytes()[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_')
}

fn redact_pem_blocks(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("-----BEGIN ") {
        let after = &rest[start..];
        let Some(header_end) = after.find("-----") else {
            out.push_str(rest);
            return out;
        };
        let rest_after_first = &after[header_end + 5..];
        let Some(second_dashes) = rest_after_first.find("-----") else {
            out.push_str(rest);
            return out;
        };
        let label = &rest_after_first[..second_dashes];
        if !label.contains("PRIVATE KEY") {
            out.push_str(&rest[..start + header_end + 5]);
            rest = rest_after_first;
            continue;
        }
        out.push_str(&rest[..start]);
        out.push_str("[REDACTED_KEY]");
        let body_start = header_end + 5 + second_dashes + 5;
        let tail = &after[body_start..];
        if let Some(end_marker) = tail.find("-----END ") {
            let after_end = &tail[end_marker + 9..];
            if let Some(close) = after_end.find("-----") {
                rest = &after_end[close + 5..];
                continue;
            }
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn redact_url_inline_creds(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let authority_start = pos + 3;
        let after = &rest[authority_start..];
        let seg_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '`' | '<' | '>' | ')'))
            .unwrap_or(after.len());
        let authority = &after[..seg_end];
        if let Some(at) = authority.rfind('@') {
            out.push_str(&rest[..authority_start]);
            out.push_str("[REDACTED]@");
            out.push_str(&authority[at + 1..]);
            rest = &after[seg_end..];
        } else {
            out.push_str(&rest[..authority_start]);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_bearer_basic(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &input[i..];
        let rem_b = rem.as_bytes();
        let matched = if rem_b.len() >= 7
            && rem_b[..6].eq_ignore_ascii_case(b"Bearer")
            && is_word_boundary_before(input, i)
        {
            Some(("Bearer", 6))
        } else if rem_b.len() >= 6
            && rem_b[..5].eq_ignore_ascii_case(b"Basic")
            && is_word_boundary_before(input, i)
        {
            Some(("Basic", 5))
        } else {
            None
        };
        if let Some((scheme, slen)) = matched {
            let mut j = i + slen;
            let ws_start = j;
            while j < bytes.len() && (bytes[j] == b' ' || bytes[j] == b'\t') {
                j += 1;
            }
            if j > ws_start {
                let tok_start = j;
                while j < bytes.len() && is_token_char(bytes[j]) {
                    j += 1;
                }
                if j - tok_start >= 6 {
                    out.push_str(scheme);
                    out.push_str(" [REDACTED]");
                    i = j;
                    continue;
                }
            }
        }
        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_jwt_and_known_tokens(input: &str) -> String {
    const PREFIXES: &[(&str, usize)] = &[
        ("github_pat_", 10),
        ("dp_runner_", 8),
        ("sk-proj-", 10),
        ("sk-ant-", 10),
        ("glpat-", 10),
        ("xoxb-", 10),
        ("xoxp-", 10),
        ("xoxa-", 10),
        ("xoxr-", 10),
        ("xoxs-", 10),
        ("ghp_", 12),
        ("gho_", 12),
        ("ghu_", 12),
        ("ghs_", 12),
        ("ghr_", 12),
        ("dph_", 8),
        ("cli_", 10),
        ("AKIA", 16),
        ("sk-", 12),
        ("t-g", 12),
    ];

    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &input[i..];
        if is_word_boundary_before(input, i) {
            // JWT: eyJ<base64>.eyJ<base64>.<sig>
            if rem.starts_with("eyJ") {
                let mut j = i;
                while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'_' | b'.')) {
                    j += 1;
                }
                let cand = &input[i..j];
                let parts: Vec<&str> = cand.split('.').collect();
                if parts.len() == 3 && parts[0].len() >= 8 && parts[1].starts_with("eyJ") && parts[1].len() >= 8 && parts[2].len() >= 8 {
                    out.push_str("[REDACTED_JWT]");
                    i = j;
                    continue;
                }
            }
            // Known token prefixes
            let mut hit = None;
            for &(prefix, min_tail) in PREFIXES {
                if rem.starts_with(prefix) {
                    let mut j = i + prefix.len();
                    while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'_' | b'-')) {
                        j += 1;
                    }
                    if j - (i + prefix.len()) >= min_tail {
                        hit = Some(j);
                        break;
                    }
                }
            }
            if let Some(end) = hit {
                out.push_str("[REDACTED_TOKEN]");
                i = end;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_kv_and_query_secrets(input: &str) -> String {
    const KEYS: &[&str] = &[
        "verification_token",
        "refresh_token",
        "access_token",
        "authorization",
        "encrypt_key",
        "setup_token",
        "app_secret",
        "set-cookie",
        "x-api-key",
        "signature",
        "password",
        "api_key",
        "api-key",
        "apikey",
        "passwd",
        "secret",
        "cookie",
        "ticket",
        "token",
        "auth",
        "pwd",
        "sig",
    ];
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &input[i..];
        let rem_b = rem.as_bytes();
        let mut matched_key: Option<usize> = None;
        if is_word_boundary_before(input, i) {
            for &key in KEYS {
                if rem_b.len() > key.len() && rem_b[..key.len()].eq_ignore_ascii_case(key.as_bytes()) {
                    // Check separator (= or :) with optional whitespace and optional JSON quotes
                    let mut k = i + key.len();
                    if k < bytes.len() && matches!(bytes[k], b'"' | b'\'') {
                        k += 1;
                    }
                    while k < bytes.len() && bytes[k] == b' ' {
                        k += 1;
                    }
                    if k < bytes.len() && matches!(bytes[k], b'=' | b':') {
                        // Avoid mangling normal prose like "token: 1234" or "token=0" when short pure integer
                        let sep_end = k + 1;
                        let mut v_start = sep_end;
                        while v_start < bytes.len() && bytes[v_start] == b' ' {
                            v_start += 1;
                        }
                        let quote = if v_start < bytes.len() && matches!(bytes[v_start], b'"' | b'\'') {
                            let q = bytes[v_start];
                            v_start += 1;
                            Some(q)
                        } else {
                            None
                        };
                        let mut v_end = v_start;
                        while v_end < bytes.len() {
                            let b = bytes[v_end];
                            if let Some(q) = quote {
                                if b == q {
                                    break;
                                }
                            } else if b.is_ascii_whitespace() || matches!(b, b',' | b';' | b'"' | b'\'' | b'&' | b')' | b']' | b'}' | b'>') {
                                break;
                            }
                            v_end += 1;
                        }
                        let val = &input[v_start..v_end];
                        let is_already_redacted = val.starts_with("[REDACTED");
                        let is_trivial_number = val.bytes().all(|b| b.is_ascii_digit()) && val.len() <= 5 && key.eq_ignore_ascii_case("token");
                        let is_bool_or_null = matches!(val.to_ascii_lowercase().as_str(), "true" | "false" | "null" | "none" | "required" | "invalid");
                        if !val.is_empty() && !is_already_redacted && !is_trivial_number && !is_bool_or_null {
                            out.push_str(&input[i..v_start]);
                            out.push_str("[REDACTED]");
                            if let Some(q) = quote
                                && v_end < bytes.len()
                                && bytes[v_end] == q
                            {
                                out.push(q as char);
                                matched_key = Some(v_end + 1);
                            } else {
                                matched_key = Some(v_end);
                            }
                            break;
                        }
                    }
                }
            }
        }
        if let Some(next_i) = matched_key {
            i = next_i;
            continue;
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn redact_user_paths_and_unc(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &input[i..];
        // macOS /Users/<name> or Linux /home/<name>
        for prefix in ["/Users/", "/home/"] {
            if rem.starts_with(prefix) {
                let name_start = i + prefix.len();
                let mut name_end = name_start;
                while name_end < bytes.len() && !is_path_delim(bytes[name_end]) {
                    name_end += 1;
                }
                if name_end > name_start {
                    out.push('~');
                    i = name_end;
                    continue;
                }
            }
        }
        if i >= bytes.len() {
            break;
        }
        let rem = &input[i..];
        let rem_b = rem.as_bytes();
        // Windows C:\Users\<name> or C:/Users/<name>
        if rem_b.len() >= 10 && bytes[i].is_ascii_alphabetic() && bytes[i + 1] == b':' {
            let sep = bytes[i + 2];
            if (sep == b'\\' && rem_b[3..9].eq_ignore_ascii_case(b"users\\"))
                || (sep == b'/' && rem_b[3..9].eq_ignore_ascii_case(b"users/"))
            {
                let name_start = i + 9;
                let mut name_end = name_start;
                while name_end < bytes.len() && !is_path_delim(bytes[name_end]) {
                    name_end += 1;
                }
                if name_end > name_start {
                    out.push_str("%USERPROFILE%");
                    i = name_end;
                    continue;
                }
            }
        }
        // UNC \\server\share
        if rem.starts_with("\\\\") && (i == 0 || bytes[i - 1] != b'\\') {
            let host_start = i + 2;
            let mut host_end = host_start;
            while host_end < bytes.len() && !is_path_delim(bytes[host_end]) {
                host_end += 1;
            }
            if host_end > host_start && host_end < bytes.len() && bytes[host_end] == b'\\' {
                out.push_str("\\\\<private-host>");
                i = host_end;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn is_private_ipv4(octets: [u8; 4]) -> bool {
    match octets {
        [10, _, _, _] => true,
        [192, 168, _, _] => true,
        [172, b, _, _] if (16..=31).contains(&b) => true,
        [100, b, _, _] if (64..=127).contains(&b) => true,
        [169, 254, _, _] => true,
        _ => false,
    }
}

fn parse_ipv4_at(s: &str) -> Option<(usize, [u8; 4])> {
    let bytes = s.as_bytes();
    let mut pos = 0usize;
    let mut octets = [0u8; 4];
    for (idx, slot) in octets.iter_mut().enumerate() {
        let start = pos;
        let mut val: u16 = 0;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() && pos - start < 3 {
            val = val * 10 + (bytes[pos] - b'0') as u16;
            pos += 1;
        }
        if pos == start || val > 255 {
            return None;
        }
        *slot = val as u8;
        if idx < 3 {
            if pos >= bytes.len() || bytes[pos] != b'.' {
                return None;
            }
            pos += 1;
        }
    }
    // Reject if followed by digit or dot (e.g. version string 10.0.1.2.3)
    if pos < bytes.len() && (bytes[pos].is_ascii_digit() || bytes[pos] == b'.') {
        return None;
    }
    // Optional :port
    if pos < bytes.len() && bytes[pos] == b':' {
        let p_start = pos + 1;
        let mut p_end = p_start;
        while p_end < bytes.len() && bytes[p_end].is_ascii_digit() && p_end - p_start < 5 {
            p_end += 1;
        }
        if p_end > p_start {
            pos = p_end;
        }
    }
    Some((pos, octets))
}

fn is_internal_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() || h == "localhost" || h == "127.0.0.1" || h == "::1" {
        return false;
    }
    if h.ends_with(".local")
        || h.ends_with(".internal")
        || h.ends_with(".lan")
        || h.ends_with(".corp")
        || h.ends_with(".intranet")
        || h.ends_with(".home.arpa")
    {
        return true;
    }
    false
}

fn redact_private_network(input: &str) -> String {
    // Pass 1: URLs with internal hosts (e.g. http://hub.corp.internal:7878/api, ws://my-hub:7878)
    let mut step1 = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find("://") {
        let scheme_ok = pos >= 2 && matches!(
            rest[..pos].rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '+' && c != '-' && c != '.').next().unwrap_or("").to_ascii_lowercase().as_str(),
            "http" | "https" | "ws" | "wss"
        );
        let auth_start = pos + 3;
        let after = &rest[auth_start..];
        let seg_end = after
            .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '`' | '<' | '>' | ')' | ','))
            .unwrap_or(after.len());
        let host_port = &after[..seg_end];
        if scheme_ok && !host_port.is_empty() {
            let host_only = if host_port.starts_with('[') {
                host_port.split(']').next().unwrap_or("").trim_start_matches('[')
            } else {
                host_port.split(':').next().unwrap_or(host_port)
            };
            let single_label_internal = !host_only.contains('.') && !host_only.contains(':') && !host_only.eq_ignore_ascii_case("localhost") && host_only.len() >= 2 && host_only.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
            let is_priv_v6 = {
                let low = host_only.to_ascii_lowercase();
                low.starts_with("fe80:") || low.starts_with("fc") && low.contains(':') || low.starts_with("fd") && low.contains(':')
            };
            if is_priv_v6 {
                step1.push_str(&rest[..auth_start]);
                step1.push_str("<private-ipv6>");
                rest = &after[seg_end..];
                continue;
            }
            if is_internal_host(host_only) || single_label_internal {
                step1.push_str(&rest[..auth_start]);
                step1.push_str("<private-host>");
                rest = &after[seg_end..];
                continue;
            }
        }
        step1.push_str(&rest[..auth_start]);
        rest = after;
    }
    step1.push_str(rest);

    // Pass 2: bare private IPv4, bare private IPv6, and bare *.local/*.internal/*.corp/*.lan/*.intranet
    let mut out = String::with_capacity(step1.len());
    let bytes = step1.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &step1[i..];
        if (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'.'))
            && bytes[i].is_ascii_digit()
            && let Some((len, octets)) = parse_ipv4_at(rem)
            && is_private_ipv4(octets)
        {
            out.push_str("<private-ip>");
            i += len;
            continue;
        }
        // Bracketed or bare private IPv6 (fe80:: / fc00:: / fd00::)
        if rem.starts_with("[fe80:") || rem.starts_with("[FE80:") || rem.starts_with("[fd") || rem.starts_with("[FD") || rem.starts_with("[fc") || rem.starts_with("[FC") {
            if let Some(close) = rem.find(']') {
                let inner = &rem[1..close];
                if inner.contains(':') && inner.bytes().all(|b| b.is_ascii_hexdigit() || matches!(b, b':' | b'%' | b'.')) {
                    let mut end = i + close + 1;
                    if end < bytes.len() && bytes[end] == b':' {
                        let p0 = end + 1;
                        let mut p1 = p0;
                        while p1 < bytes.len() && bytes[p1].is_ascii_digit() {
                            p1 += 1;
                        }
                        if p1 > p0 {
                            end = p1;
                        }
                    }
                    out.push_str("<private-ipv6>");
                    i = end;
                    continue;
                }
            }
        }
        if is_word_boundary_before(&step1, i) && bytes[i].is_ascii_alphanumeric() {
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || matches!(bytes[j], b'-' | b'.')) {
                j += 1;
            }
            let token = &step1[i..j];
            if token.contains('.') && is_internal_host(token) {
                // Include optional :port
                let mut end = j;
                if end < bytes.len() && bytes[end] == b':' {
                    let p0 = end + 1;
                    let mut p1 = p0;
                    while p1 < bytes.len() && bytes[p1].is_ascii_digit() {
                        p1 += 1;
                    }
                    if p1 > p0 {
                        end = p1;
                    }
                }
                out.push_str("<private-host>");
                i = end;
                continue;
            }
        }
        let ch = rem.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 严格脱敏任意诊断文本：清除私钥、Token、JWT、凭据、本机路径用户名、UNC 及内网 IP/主机名。
pub fn sanitize_text(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }
    let s = redact_pem_blocks(raw);
    let s = redact_url_inline_creds(&s);
    let s = redact_bearer_basic(&s);
    let s = redact_jwt_and_known_tokens(&s);
    let s = redact_kv_and_query_secrets(&s);
    let s = redact_user_paths_and_unc(&s);
    let s = redact_private_network(&s);
    s.trim().to_string()
}

/// 始终对团队中心 URL 的主机名与端口打码，避免公司内网域名或 IP 外泄。
pub fn mask_hub_url(raw: &str) -> String {
    match url::Url::parse(raw.trim()) {
        Ok(u) => format!("{}://<hub-host>", u.scheme()),
        Err(_) => "<hub-url>".to_string(),
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------- 运行日志环缓冲与状态流转记录器

struct RecorderInner {
    log_dir: PathBuf,
    logs: VecDeque<DiagnosticLogEntry>,
    transitions: VecDeque<StatusTransition>,
    last_states: HashMap<String, String>,
    /// 告警去重：内容 → (首次时间, 已省略次数)
    repeats: HashMap<String, (i64, u32)>,
}

pub struct DiagnosticsRecorder {
    inner: Mutex<RecorderInner>,
}

static GLOBAL_RECORDER: OnceLock<Arc<DiagnosticsRecorder>> = OnceLock::new();

/// 注册全局诊断日志记录器（供审计 I17 及桌面各模块统一复用，避免另起一套环缓冲/日志文件）。
pub fn install_global(recorder: Arc<DiagnosticsRecorder>) {
    let _ = GLOBAL_RECORDER.set(recorder);
    devpulse_runner::oplog::set_sink(log_global);
    // 只记位置：崩溃信息里可能带有正在处理的文本
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let (Some(rec), Some(at)) = (GLOBAL_RECORDER.get(), info.location()) {
            rec.log_panic(at.file(), at.line());
        }
        prev(info);
    }));
}

/// 获取已安装的全局诊断日志记录器（供审计 I17 及桌面各模块复用）。
#[allow(dead_code)]
pub fn global() -> Option<Arc<DiagnosticsRecorder>> {
    GLOBAL_RECORDER.get().cloned()
}

/// 全局脱敏日志入口：已初始化记录器时写入环缓冲与滚动文件，否则静默忽略。
#[allow(dead_code)]
pub fn log_global(level: &str, source: &str, message: &str) {
    if let Some(rec) = GLOBAL_RECORDER.get() {
        rec.log(level, source, message);
    }
}

impl DiagnosticsRecorder {
    pub fn new(data_dir: &Path) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(RecorderInner {
                log_dir: data_dir.join("logs"),
                logs: VecDeque::with_capacity(MAX_LOG_ENTRIES),
                transitions: VecDeque::with_capacity(MAX_TRANSITIONS),
                last_states: HashMap::new(),
                repeats: HashMap::new(),
            }),
        })
    }

    pub fn set_data_dir(&self, data_dir: &Path) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.log_dir = data_dir.join("logs");
    }

    #[allow(dead_code)]
    pub fn log_file_path(&self) -> PathBuf {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.log_dir.join("diagnostics.log")
    }

    /// 按派活编号记录状态流转与脱敏日志。
    pub fn log_dispatch(&self, dispatch_id: &str, task_id: Option<&str>, status: &str, detail: Option<&str>) {
        let mut parts = Vec::new();
        if let Some(tid) = task_id {
            parts.push(format!("task={}", short_id(tid)));
        }
        if let Some(d) = detail {
            let clean = sanitize_text(d);
            if !clean.is_empty() {
                parts.push(clean);
            }
        }
        let joined = if parts.is_empty() { None } else { Some(parts.join(" ")) };
        self.push_transition("dispatch", dispatch_id, status, joined.as_deref());
        let level = if matches!(status, "failed" | "error" | "lost" | "rejected" | "claim_failed") { "error" } else { "info" };
        self.log(
            level,
            "dispatch",
            &format!(
                "dispatch={} status={}{}",
                short_id(dispatch_id),
                status,
                joined.as_deref().map(|s| format!(" {s}")).unwrap_or_default()
            ),
        );
    }

    pub fn log(&self, level: &str, source: &str, message: &str) {
        let clean = truncate_chars(&sanitize_text(message), 600);
        if clean.is_empty() {
            return;
        }
        let level_norm = match level.trim().to_ascii_lowercase().as_str() {
            "error" | "err" => "error",
            "warn" | "warning" => "warn",
            _ => "info",
        };
        let mut entry = DiagnosticLogEntry {
            ts_ms: now_ms(),
            level: level_norm.to_string(),
            source: truncate_chars(source.trim(), 32),
            message: clean,
        };
        let log_dir = {
            let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if level_norm != "info" {
                let now = entry.ts_ms;
                let key = format!("{level_norm}|{}|{}", entry.source, entry.message);
                if let Some((first, skipped)) = g.repeats.get_mut(&key)
                    && now - *first < REPEAT_WINDOW_MS
                {
                    *skipped += 1;
                    return;
                }
                if let Some((_, n @ 1..)) = g.repeats.insert(key, (now, 0)) {
                    entry.message.push_str(&format!("（此前重复 {n} 次已省略）"));
                }
                if g.repeats.len() > MAX_LOG_ENTRIES {
                    g.repeats.retain(|_, (first, _)| now - *first < REPEAT_WINDOW_MS);
                }
            }
            if g.logs.len() >= MAX_LOG_ENTRIES {
                g.logs.pop_front();
            }
            g.logs.push_back(entry.clone());
            g.log_dir.clone()
        };
        append_log_file(&log_dir, &entry);
    }

    /// 记录状态变化并写入滚动日志，应用崩溃或重启后仍可追溯。
    pub fn record_transition(&self, entity: &str, entity_id: &str, to_status: &str, detail: Option<&str>) {
        let Some((from, detail)) = self.push_transition(entity, entity_id, to_status, detail) else {
            return;
        };
        // 进度提示频繁且可能带命令内容，只留在内存
        if entity == "progress" || from.as_deref() == Some(to_status) {
            return;
        }
        let message = format!(
            "{}{}→{to_status}{}",
            short_id(entity_id),
            from.map(|f| format!(" {f}")).unwrap_or_default(),
            detail.map(|d| format!(" {d}")).unwrap_or_default()
        );
        let log_dir = self.inner.lock().unwrap_or_else(|e| e.into_inner()).log_dir.clone();
        let entry = DiagnosticLogEntry { ts_ms: now_ms(), level: "info".into(), source: entity.to_string(), message };
        append_log_file(&log_dir, &entry);
    }

    fn log_panic(&self, file: &str, line: u32) {
        // 崩溃可能发生在持锁期间，拿不到锁就放弃，不能卡死
        let Ok(g) = self.inner.try_lock() else { return };
        let log_dir = g.log_dir.clone();
        drop(g);
        let message = sanitize_text(&format!("程序内部错误，位置 {file}:{line}"));
        append_log_file(&log_dir, &DiagnosticLogEntry { ts_ms: now_ms(), level: "error".into(), source: "panic".into(), message });
    }

    /// 返回（原状态，脱敏后的说明）；没有变化时返回 `None`。
    fn push_transition(
        &self,
        entity: &str,
        entity_id: &str,
        to_status: &str,
        detail: Option<&str>,
    ) -> Option<(Option<String>, Option<String>)> {
        let key = format!("{entity}:{entity_id}");
        let clean_detail = detail.map(|d| truncate_chars(&sanitize_text(d), 240)).filter(|d| !d.is_empty());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let prev = g.last_states.get(&key).cloned();
        if prev.as_deref() == Some(to_status) && clean_detail.is_none() {
            return None;
        }
        g.last_states.insert(key, to_status.to_string());
        if g.transitions.len() >= MAX_TRANSITIONS {
            g.transitions.pop_front();
        }
        g.transitions.push_back(StatusTransition {
            ts_ms: now_ms(),
            entity: entity.to_string(),
            entity_id: entity_id.to_string(),
            from_status: prev.clone(),
            to_status: to_status.to_string(),
            detail: clean_detail.clone(),
        });
        Some((prev, clean_detail))
    }

    pub fn record_engine_event(&self, event: &EngineEvent) {
        match event {
            EngineEvent::TaskUpdated { task } => {
                self.record_transition("task", &task.id, task.status.as_str(), None);
            }
            EngineEvent::SessionUpdated { task_id, session } => {
                let detail = format!("task={} engine={} mode={}", short_id(task_id), session.engine, session.workspace_mode.as_str());
                self.record_transition("session", &session.id, session.status.as_str(), Some(&detail));
            }
            EngineEvent::TurnUpdated { task_id, turn } => {
                let mut detail = format!("task={} #{} intent={}", short_id(task_id), turn.ordinal, turn.intent.as_str());
                if let Some(ref k) = turn.failure_kind {
                    detail.push_str(&format!(" kind={k}"));
                }
                self.record_transition("turn", &turn.id, turn.status.as_str(), Some(&detail));
                if turn.status == TurnStatus::Failed {
                    let msg = turn
                        .failure_message
                        .as_deref()
                        .unwrap_or("回合执行失败");
                    self.log("error", "engine", &format!("turn {} (task {}) failed: {msg}", short_id(&turn.id), short_id(task_id)));
                } else if turn.status == TurnStatus::Interrupted {
                    let msg = turn.failure_message.as_deref().unwrap_or("已停止");
                    self.log("warn", "engine", &format!("turn {} (task {}) interrupted: {msg}", short_id(&turn.id), short_id(task_id)));
                }
            }
            EngineEvent::TaskProgress { task_id, stage, label, model, effort, .. } => {
                let mut detail = sanitize_text(label);
                if let Some(m) = model {
                    detail.push_str(&format!(" [model={m}"));
                    if let Some(ef) = effort {
                        detail.push_str(&format!("/{ef}"));
                    }
                    detail.push(']');
                }
                self.record_transition("progress", task_id, stage, Some(&detail));
            }
            // 正文带任务标题（多由提示词生成），不写入日志；失败原因已随回合记录
            EngineEvent::Notify { task_id, title, level, .. } => {
                if matches!(level.as_str(), "error" | "warn" | "warning") {
                    self.log(level, "notify", &format!("task={} {title}", short_id(task_id)));
                }
            }
            EngineEvent::AgentSetupRequired { source, title, reason, .. } => {
                self.record_transition("agent", source, "need_agent", Some(title));
                self.log("warn", "agent", &format!("{title}: {reason}"));
            }
            EngineEvent::EngineStatus { running, message } => {
                let st = if *running { "running" } else { "idle" };
                self.record_transition("engine", "local", st, message.as_deref());
                if let Some(msg) = message {
                    self.log("warn", "engine", msg);
                }
            }
            // 高频流式事件不记日志，避免刷爆缓冲区与泄漏对话正文
            EngineEvent::Delta { .. }
            | EngineEvent::ItemLive { .. }
            | EngineEvent::ItemAppended { .. }
            | EngineEvent::UsageUpdated { .. }
            | EngineEvent::QuotaChanged
            | EngineEvent::RaceUpdated { .. }
            | EngineEvent::RelayUpdated { .. }
            | EngineEvent::AcceptanceUpdated { .. }
            | EngineEvent::JobUpdated { .. }
            | EngineEvent::PlanUpdated { .. }
            | EngineEvent::DiffUpdated { .. }
            | EngineEvent::TaskRemoved { .. } => {}
        }
    }

    pub fn record_hub_stream(&self, status: &HubStreamStatus) {
        self.record_transition("hub_stream", &status.space_id, &status.mode, status.error.as_deref());
        if let Some(ref e) = status.error {
            self.log(
                if status.mode == "expired" { "error" } else { "warn" },
                "hub_stream",
                &format!("space={} mode={} err={e}", short_id(&status.space_id), status.mode),
            );
        } else if status.connected && status.mode == "sse" {
            self.log("info", "hub_stream", &format!("space={} connected mode=sse seq={}", short_id(&status.space_id), status.last_seq));
        }
    }

    pub fn record_feishu_bot(&self, scope: &str, snap: &BotStatusSnapshot) {
        let state_str = format!("{:?}", snap.state).to_ascii_lowercase();
        let detail = snap
            .last_error
            .as_deref()
            .or(snap.reason.as_deref())
            .map(|m| {
                if let Some(ref code) = snap.last_error_code {
                    format!("[{code}] {m}")
                } else {
                    m.to_string()
                }
            });
        self.record_transition("feishu_bot", scope, &state_str, detail.as_deref());
        if let Some(ref err) = snap.last_error {
            let code = snap.last_error_code.as_deref().unwrap_or("-");
            self.log("warn", "feishu_bot", &format!("scope={scope} state={state_str} code={code} err={err}"));
        }
    }

    pub fn recent_logs(&self, limit: usize) -> Vec<DiagnosticLogEntry> {
        let (mem, log_dir) = {
            let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (g.logs.iter().cloned().collect::<Vec<_>>(), g.log_dir.clone())
        };
        if mem.len() >= limit {
            return mem[mem.len() - limit..].to_vec();
        }
        // 启动初期内存缓冲不足时，从滚动日志文件尾部补齐（保留上次崩溃/重启前日志）
        let mut disk = read_log_file_tail(&log_dir, limit);
        if disk.is_empty() {
            return mem;
        }
        if let Some(first_mem_ts) = mem.first().map(|e| e.ts_ms) {
            disk.retain(|e| e.ts_ms < first_mem_ts);
        }
        disk.extend(mem);
        if disk.len() > limit {
            disk = disk[disk.len() - limit..].to_vec();
        }
        disk
    }

    pub fn recent_transitions(&self, limit: usize) -> Vec<StatusTransition> {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let len = g.transitions.len();
        let skip = len.saturating_sub(limit);
        g.transitions.iter().skip(skip).cloned().collect()
    }
}

fn short_id(id: &str) -> &str {
    if id.len() > 12 {
        &id[..12]
    } else {
        id
    }
}

fn append_log_file(log_dir: &Path, entry: &DiagnosticLogEntry) {
    if fs::create_dir_all(log_dir).is_err() {
        return;
    }
    let path = log_dir.join("diagnostics.log");
    if let Ok(meta) = fs::metadata(&path)
        && meta.len() >= MAX_LOG_FILE_BYTES
    {
        let backup = log_dir.join("diagnostics.log.1");
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&path, &backup);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        if let Ok(line) = serde_json::to_string(entry) {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn read_log_file_tail(log_dir: &Path, limit: usize) -> Vec<DiagnosticLogEntry> {
    // 刚轮转时当前文件很短，连同上一份一起读
    let text: String = ["diagnostics.log.1", "diagnostics.log"]
        .iter()
        .filter_map(|f| fs::read_to_string(log_dir.join(f)).ok())
        .collect();
    let mut entries = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(mut e) = serde_json::from_str::<DiagnosticLogEntry>(trimmed) {
            e.message = sanitize_text(&e.message);
            entries.push(e);
        } else {
            entries.push(DiagnosticLogEntry {
                ts_ms: 0,
                level: "info".into(),
                source: "log".into(),
                message: truncate_chars(&sanitize_text(trimmed), 600),
            });
        }
    }
    if entries.len() > limit {
        entries.drain(..entries.len() - limit);
    }
    entries
}

// ---------------------------------------------------------------- 全链路快照采集

fn build_task_context(detail: &TaskDetail, space_kind: &str) -> DiagnosticTaskContext {
    let last_session = detail.sessions.last();
    let last_turn = detail.turns.last();
    let usage_by_turn: HashMap<&str, (&Option<String>, &Option<String>)> = detail
        .usage
        .iter()
        .map(|u| (u.turn_id.as_str(), (&u.model, &u.effort)))
        .collect();

    let (model, effort) = last_turn
        .and_then(|t| usage_by_turn.get(t.id.as_str()).copied())
        .map(|(m, e)| (m.clone(), e.clone()))
        .or_else(|| detail.usage.last().map(|u| (u.model.clone(), u.effort.clone())))
        .unwrap_or((None, None));

    let recent_turns: Vec<DiagnosticTurnBrief> = detail
        .turns
        .iter()
        .rev()
        .take(6)
        .rev()
        .map(|t| {
            let (tm, te) = usage_by_turn
                .get(t.id.as_str())
                .map(|(m, e)| ((*m).clone(), (*e).clone()))
                .unwrap_or((None, None));
            DiagnosticTurnBrief {
                turn_id: t.id.clone(),
                ordinal: t.ordinal,
                intent: t.intent.as_str().to_string(),
                status: t.status.as_str().to_string(),
                model: tm,
                effort: te,
                failure_kind: t.failure_kind.clone(),
                failure_message: t.failure_message.as_deref().map(sanitize_text).filter(|s| !s.is_empty()),
                started_at: t.started_at,
                ended_at: t.ended_at,
            }
        })
        .collect();

    DiagnosticTaskContext {
        task_id: detail.task.id.clone(),
        task_status: detail.task.status.as_str().to_string(),
        task_scratch: detail.task.scratch,
        space_id: detail.task.space_id.clone(),
        space_kind: space_kind.to_string(),
        session_id: last_session.map(|s| s.id.clone()),
        session_status: last_session.map(|s| s.status.as_str().to_string()),
        engine: last_session.map(|s| s.engine.clone()),
        engine_thread_id: last_session.and_then(|s| s.engine_thread_id.clone()),
        workspace_mode: last_session.map(|s| s.workspace_mode.as_str().to_string()),
        turn_id: last_turn.map(|t| t.id.clone()),
        turn_ordinal: last_turn.map(|t| t.ordinal),
        turn_status: last_turn.map(|t| t.status.as_str().to_string()),
        failure_kind: last_turn.and_then(|t| t.failure_kind.clone()),
        failure_message: last_turn
            .and_then(|t| t.failure_message.as_deref())
            .map(sanitize_text)
            .filter(|s| !s.is_empty()),
        model,
        effort,
        recent_turns,
    }
}

pub async fn collect_snapshot_internal(
    st: &AppState,
    feishu_svc: &feishu::Handle,
    feishu_bot: &feishu::BotHandle,
    req: &DiagnosticCollectRequest,
) -> DiagnosticSnapshot {
    let collected_at_ms = now_ms();

    // 1. 本地 SQLite 元数据（短锁读取，不含代码/对话正文）
    let (device_id, active_context, hub_spaces, space_tokens) = {
        let s = st.engine.store().lock().unwrap_or_else(|e| e.into_inner());
        let device_id = s.device_id().to_string();
        let spaces = s.list_spaces().unwrap_or_default();
        let space_kind_map: HashMap<String, String> = spaces
            .iter()
            .map(|sp| (sp.id.clone(), sp.kind.as_str().to_string()))
            .collect();

        // 优先显式 task_id；否则选取当前空间或全局最近一条活跃/异常任务
        let chosen_task_id = req.task_id.clone().or_else(|| {
            let tasks = s.list_tasks().ok()?;
            let mut filtered: Vec<_> = tasks
                .into_iter()
                .filter(|t| req.space_id.as_deref().is_none_or(|sid| t.space_id == sid))
                .collect();
            filtered.sort_by(|a, b| b.last_activity_at.cmp(&a.last_activity_at));
            filtered.into_iter().next().map(|t| t.id)
        });

        let active_ctx = chosen_task_id.and_then(|tid| {
            let detail = s.task_detail(&tid).ok()?;
            let kind = space_kind_map
                .get(&detail.task.space_id)
                .cloned()
                .unwrap_or_else(|| "local".to_string());
            Some(build_task_context(&detail, &kind))
        });

        let hub_spaces = st.hub.list_spaces(&s);
        let mut tokens: HashMap<String, (String, String)> = HashMap::new();
        for hs in &hub_spaces {
            if let Ok(Some(pair)) = st.hub.token_for(&s, &hs.space_id) {
                tokens.insert(hs.space_id.clone(), pair);
            }
        }
        (device_id, active_ctx, hub_spaces, tokens)
    };

    // 2. 设置与已发现 Agent（复用缓存扫描）
    let settings = st.engine.settings();
    let discovered = st.engine.agents_scan_cached(false).await;
    let installed_count = discovered.iter().filter(|a| a.found).count();
    let enabled_count = discovered.iter().filter(|a| a.enabled).count();
    let default_agent_str = settings
        .default_agent
        .clone()
        .filter(|s| !s.trim().is_empty() && discovered.iter().any(|a| a.id == *s && a.enabled))
        .or_else(|| discovered.iter().find(|a| a.enabled && a.found).map(|a| a.id.clone()))
        .or_else(|| discovered.iter().find(|a| a.enabled).map(|a| a.id.clone()))
        .unwrap_or_default();
    let (resolved_default_model, resolved_default_effort) = {
        let store = st.engine.store();
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        resolve_agent_default_model_effort(&s, &settings, &default_agent_str)
    };
    let agents_summary = DiagnosticAgentsSummary {
        default_agent: default_agent_str.clone(),
        default_model: resolved_default_model,
        default_effort: resolved_default_effort,
        runtime_mode: format!("{:?}", settings.mode).to_ascii_lowercase(),
        installed_count,
        enabled_count,
        items: discovered
            .into_iter()
            .filter(|a| a.found || a.enabled || a.id == default_agent_str)
            .map(|a| DiagnosticAgentBrief {
                id: a.id,
                name: a.name,
                driver: a.driver_label,
                found: a.found,
                enabled: a.enabled,
                version: a.version,
                default_model: a.default_model,
            })
            .collect(),
    };

    // 3. 本地配置自检（Git + Codex config.toml + 数据/执行目录 + 凭据迁移状态）
    let config_dir = st.config_dir.clone();
    let default_dir = st.default_data_dir.clone();
    let active_dir = st.engine.data_dir();
    let from_env = st.from_env;
    let git_and_storage_fut = tauri::async_runtime::spawn_blocking(move || {
        let g = git::probe();
        let st_info = storage::storage_info(&config_dir, &default_dir, &active_dir, from_env);
        (g, st_info)
    });
    let codex_diag_fut = tokio::time::timeout(REMOTE_PROBE_TIMEOUT, codex_config::diagnose());

    // 4. Hub 健康探测与团队飞书状态并发采集（严格超时保护）
    let stream_map: HashMap<String, HubStreamStatus> = st
        .hub_streams
        .statuses()
        .into_iter()
        .map(|s| (s.space_id.clone(), s))
        .collect();

    let mut hub_tasks = Vec::with_capacity(hub_spaces.len());
    for hs in hub_spaces {
        let hub = st.hub.clone();
        let stream = stream_map.get(&hs.space_id).cloned();
        let token_pair = space_tokens.get(&hs.space_id).cloned();
        hub_tasks.push(tokio::spawn(async move {
            let url_masked = mask_hub_url(&hs.url);
            let probe = tokio::time::timeout(
                REMOTE_PROBE_TIMEOUT,
                hub.probe(&hs.url, hs.team_id.as_deref()),
            )
            .await;

            let hub_status = match probe {
                Ok(Ok(p)) => DiagnosticHubStatus {
                    space_id: hs.space_id.clone(),
                    team_name: hs.name.clone(),
                    url_masked,
                    connected: hs.connected,
                    reachable: true,
                    latency_ms: Some(p.latency_ms),
                    version: Some(p.version),
                    commit: p.commit,
                    schema: Some(p.schema),
                    protocol_ok: Some(p.protocol_ok),
                    protocol_error: p.protocol_error.as_deref().map(sanitize_text),
                    initialized: Some(p.initialized),
                    closed: Some(p.closed),
                    migration_status: Some(p.migration_status),
                    features: p.features,
                    health_error: None,
                    stream_mode: stream.as_ref().map(|s| s.mode.clone()),
                    stream_connected: stream.as_ref().map(|s| s.connected),
                    stream_last_seq: stream.as_ref().map(|s| s.last_seq),
                    stream_error: stream.as_ref().and_then(|s| s.error.as_deref()).map(sanitize_text),
                },
                Ok(Err(e)) => DiagnosticHubStatus {
                    space_id: hs.space_id.clone(),
                    team_name: hs.name.clone(),
                    url_masked,
                    connected: hs.connected,
                    reachable: false,
                    latency_ms: None,
                    version: None,
                    commit: None,
                    schema: None,
                    protocol_ok: None,
                    protocol_error: None,
                    initialized: None,
                    closed: None,
                    migration_status: None,
                    features: Vec::new(),
                    health_error: Some(sanitize_text(&e)),
                    stream_mode: stream.as_ref().map(|s| s.mode.clone()),
                    stream_connected: stream.as_ref().map(|s| s.connected),
                    stream_last_seq: stream.as_ref().map(|s| s.last_seq),
                    stream_error: stream.as_ref().and_then(|s| s.error.as_deref()).map(sanitize_text),
                },
                Err(_) => DiagnosticHubStatus {
                    space_id: hs.space_id.clone(),
                    team_name: hs.name.clone(),
                    url_masked,
                    connected: hs.connected,
                    reachable: false,
                    latency_ms: None,
                    version: None,
                    commit: None,
                    schema: None,
                    protocol_ok: None,
                    protocol_error: None,
                    initialized: None,
                    closed: None,
                    migration_status: None,
                    features: Vec::new(),
                    health_error: Some("健康探测超时（>4s）".to_string()),
                    stream_mode: stream.as_ref().map(|s| s.mode.clone()),
                    stream_connected: stream.as_ref().map(|s| s.connected),
                    stream_last_seq: stream.as_ref().map(|s| s.last_seq),
                    stream_error: stream.as_ref().and_then(|s| s.error.as_deref()).map(sanitize_text),
                },
            };

            let hub_feishu = if let Some((url, tok)) = token_pair {
                match tokio::time::timeout(
                    REMOTE_PROBE_TIMEOUT,
                    hub.request(&url, &tok, "GET", "/api/feishu/bot/status", None),
                )
                .await
                {
                    Ok(Ok(v)) => parse_hub_feishu_status(&hs.space_id, &hs.name, &v),
                    Ok(Err(e)) => DiagnosticHubFeishuStatus {
                        space_id: hs.space_id.clone(),
                        team_name: hs.name.clone(),
                        configured: false,
                        enabled: false,
                        brand: None,
                        state: "unreachable".into(),
                        stage: None,
                        last_attempt_at: None,
                        connected_at: None,
                        last_error: None,
                        last_error_code: None,
                        next_retry_at: None,
                        reconnects: None,
                        events_received: None,
                        probe_error: Some(sanitize_text(&e)),
                    },
                    Err(_) => DiagnosticHubFeishuStatus {
                        space_id: hs.space_id.clone(),
                        team_name: hs.name.clone(),
                        configured: false,
                        enabled: false,
                        brand: None,
                        state: "timeout".into(),
                        stage: None,
                        last_attempt_at: None,
                        connected_at: None,
                        last_error: None,
                        last_error_code: None,
                        next_retry_at: None,
                        reconnects: None,
                        events_received: None,
                        probe_error: Some("获取团队飞书机器人状态超时（>4s）".into()),
                    },
                }
            } else {
                DiagnosticHubFeishuStatus {
                    space_id: hs.space_id.clone(),
                    team_name: hs.name.clone(),
                    configured: false,
                    enabled: false,
                    brand: None,
                    state: "not_logged_in".into(),
                    stage: None,
                    last_attempt_at: None,
                    connected_at: None,
                    last_error: None,
                    last_error_code: None,
                    next_retry_at: None,
                    reconnects: None,
                    events_received: None,
                    probe_error: None,
                }
            };

            (hub_status, hub_feishu)
        }));
    }

    // 5. 本机个人飞书状态
    let personal_bot = match feishu_bot.config_view() {
        Ok(cfg) => DiagnosticFeishuBotStatus {
            configured: !cfg.app_id.trim().is_empty() && cfg.has_app_secret,
            enabled: cfg.enabled,
            brand: cfg.brand.as_str().to_string(),
            state: format!("{:?}", cfg.status.state).to_ascii_lowercase(),
            stage: cfg.status.stage.map(|s| format!("{s:?}").to_ascii_lowercase()),
            last_attempt_at: cfg.status.last_attempt_at,
            connected_at: cfg.status.connected_at,
            last_error: cfg.status.last_error.as_deref().map(sanitize_text).filter(|s| !s.is_empty()),
            last_error_code: cfg.status.last_error_code,
            next_retry_at: cfg.status.next_retry_at,
            reconnects: cfg.status.reconnects,
            events_received: cfg.status.events_received,
        },
        Err(e) => DiagnosticFeishuBotStatus {
            configured: false,
            enabled: false,
            brand: "feishu".into(),
            state: "error".into(),
            stage: None,
            last_attempt_at: None,
            connected_at: None,
            last_error: Some(sanitize_text(&e)),
            last_error_code: None,
            next_retry_at: None,
            reconnects: 0,
            events_received: 0,
        },
    };
    let personal_docs = match feishu_svc.config_view() {
        Ok(cfg) => DiagnosticFeishuDocsStatus {
            configured: !cfg.app_id.trim().is_empty() && cfg.has_app_secret,
            oauth_bound: cfg.identity.is_some(),
            poll_enabled: cfg.poll_enabled,
            poll_interval_secs: cfg.poll_interval_secs,
            binding_count: feishu_svc.list_bindings(None).map(|v| v.len()).unwrap_or(0),
        },
        Err(_) => DiagnosticFeishuDocsStatus {
            configured: false,
            oauth_bound: false,
            poll_enabled: false,
            poll_interval_secs: 0,
            binding_count: 0,
        },
    };

    // 汇总并发任务结果
    let (git_probe, st_info) = git_and_storage_fut.await.unwrap_or_else(|_| {
        (
            git::GitProbe {
                found: false,
                ok: false,
                version: None,
                raw_output: None,
                error: Some("Git 自检线程异常".into()),
                longpaths_enabled: None,
                longpaths_state: None,
            },
            storage::storage_info(&st.config_dir, &st.default_data_dir, &st.engine.data_dir(), st.from_env),
        )
    });
    let codex_diag = match codex_diag_fut.await {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => codex_config::CodexConfigDiagnosis {
            config_path: String::new(),
            config_dir: String::new(),
            exists: false,
            status: "other_error".into(),
            issue_keys: Vec::new(),
            can_auto_repair: false,
            can_choose_repair: false,
            summary: sanitize_text(&e),
            issues: Vec::new(),
            error_line: None,
            error_column: None,
            error_key_path: None,
            raw_error: None,
            context_lines: Vec::new(),
        },
        Err(_) => codex_config::CodexConfigDiagnosis {
            config_path: String::new(),
            config_dir: String::new(),
            exists: false,
            status: "timeout".into(),
            issue_keys: Vec::new(),
            can_auto_repair: false,
            can_choose_repair: false,
            summary: "Codex config.toml 自检超时（>4s）".into(),
            issues: Vec::new(),
            error_line: None,
            error_column: None,
            error_key_path: None,
            raw_error: None,
            context_lines: Vec::new(),
        },
    };

    let mut hubs = Vec::new();
    let mut hub_bots = Vec::new();
    for t in hub_tasks {
        if let Ok((h, b)) = t.await {
            hubs.push(h);
            hub_bots.push(b);
        }
    }

    let data_dir_source = if st_info.from_env {
        "env"
    } else if st_info.configured_dir.is_some() {
        "custom"
    } else {
        "default"
    };
    let config_check = DiagnosticConfigCheck {
        git_ok: git_probe.ok,
        git_version: git_probe.version,
        git_error: git_probe.error.as_deref().map(sanitize_text).filter(|s| !s.is_empty()),
        git_longpaths_enabled: git_probe.longpaths_enabled,
        git_longpaths_state: git_probe.longpaths_state,
        codex_config_status: codex_diag.status,
        codex_config_exists: codex_diag.exists,
        codex_config_issue_keys: codex_diag.issue_keys,
        codex_config_can_auto_repair: codex_diag.can_auto_repair,
        codex_config_summary: sanitize_text(&codex_diag.summary),
        data_dir_source: data_dir_source.to_string(),
        data_dir_on_c_drive: st_info.on_c_drive,
        exec_dir_separate: st_info.exec_configured,
        should_prompt_location: st_info.should_prompt_location,
        hub_migration_pending: st.hub.is_migration_pending(),
    };

    // 6. 汇总脱敏原始报错
    let mut raw_errors: Vec<DiagnosticErrorItem> = Vec::new();
    if let Some(ref raw) = req.error_raw {
        let clean = sanitize_text(raw);
        if !clean.is_empty() {
            raw_errors.push(DiagnosticErrorItem {
                source: req.stage.clone().unwrap_or_else(|| "context".into()),
                message: truncate_chars(&clean, 1500),
                ts_ms: Some(collected_at_ms),
            });
        }
    }
    if let Some(ref ctx) = active_context
        && let Some(ref err_msg) = ctx.failure_message
        && !raw_errors.iter().any(|e| e.message == *err_msg)
    {
        raw_errors.push(DiagnosticErrorItem {
            source: format!("turn:{}", ctx.turn_id.as_deref().unwrap_or("-")),
            message: truncate_chars(err_msg, 1500),
            ts_ms: ctx.recent_turns.last().and_then(|t| t.ended_at.or(t.started_at)),
        });
    }
    for h in &hubs {
        if let Some(ref e) = h.health_error {
            raw_errors.push(DiagnosticErrorItem {
                source: format!("hub:{}", h.team_name),
                message: e.clone(),
                ts_ms: Some(collected_at_ms),
            });
        }
        if let Some(ref e) = h.stream_error {
            raw_errors.push(DiagnosticErrorItem {
                source: format!("hub_stream:{}", h.team_name),
                message: e.clone(),
                ts_ms: Some(collected_at_ms),
            });
        }
    }
    if let Some(ref e) = personal_bot.last_error {
        raw_errors.push(DiagnosticErrorItem {
            source: "feishu_bot:personal".into(),
            message: e.clone(),
            ts_ms: personal_bot.last_attempt_at,
        });
    }
    for hb in &hub_bots {
        if let Some(ref e) = hb.last_error {
            raw_errors.push(DiagnosticErrorItem {
                source: format!("feishu_bot:{}", hb.team_name),
                message: e.clone(),
                ts_ms: hb.last_attempt_at,
            });
        }
        if let Some(ref e) = hb.probe_error {
            raw_errors.push(DiagnosticErrorItem {
                source: format!("feishu_probe:{}", hb.team_name),
                message: e.clone(),
                ts_ms: Some(collected_at_ms),
            });
        }
    }

    // 7. 最近状态流转（运行时缓冲 + 刚启动时用活跃任务历史回合补充）
    let mut recent_transitions = st.diagnostics.recent_transitions(30);
    if recent_transitions.is_empty()
        && let Some(ref ctx) = active_context
    {
        for t in &ctx.recent_turns {
            recent_transitions.push(StatusTransition {
                ts_ms: t.ended_at.or(t.started_at).unwrap_or(collected_at_ms),
                entity: "turn".into(),
                entity_id: t.turn_id.clone(),
                from_status: None,
                to_status: t.status.clone(),
                detail: Some(format!("#{} intent={}", t.ordinal, t.intent)),
            });
        }
    }

    let log_tail = st.diagnostics.recent_logs(60);

    DiagnosticSnapshot {
        format: 2,
        collected_at_ms,
        app: DiagnosticAppInfo {
            version: env!("DEVPULSE_VERSION").to_string(),
            build_tag: updater::build_tag().map(str::to_string),
            build_commit: updater::build_commit().map(str::to_string),
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            schema_version: devpulse_core::SCHEMA_VERSION,
            protocol_version: devpulse_core::protocol::CURRENT,
            device_id,
        },
        active_context,
        agents: agents_summary,
        config_check,
        hubs,
        feishu: DiagnosticFeishuSummary {
            personal_bot,
            personal_docs,
            hub_bots,
        },
        raw_errors,
        recent_transitions,
        log_tail,
    }
}

fn resolve_agent_default_model_effort(
    store: &devpulse_core::Store,
    settings: &devpulse_runner::engine::EngineSettings,
    agent_id: &str,
) -> (Option<String>, Option<String>) {
    let cfg = devpulse_runner::agents::resolve_config(store, agent_id);
    let model = cfg
        .as_ref()
        .and_then(|c| c.default_model.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            // 全局 settings.model 仅属于 Codex，切默认 Agent 后不得残留串用到 Antigravity / Grok 等引擎
            if agent_id.eq_ignore_ascii_case("codex") {
                settings.model.clone().filter(|s| !s.trim().is_empty())
            } else {
                None
            }
        });
    let effort = cfg
        .as_ref()
        .and_then(|c| c.default_effort.clone())
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if agent_id.eq_ignore_ascii_case("codex") {
                settings.effort.clone().filter(|s| !s.trim().is_empty())
            } else {
                None
            }
        });
    (model, effort)
}

fn parse_hub_feishu_status(space_id: &str, team_name: &str, v: &Value) -> DiagnosticHubFeishuStatus {
    let cfg = v.get("config");
    let caps = v.get("capabilities");
    let st = v.get("status");
    // 兼容真实 `/api/feishu/bot/status`（顶层 `ws_enabled` / `capabilities.mode` / `brand`）及旧版 `config` 嵌套结构
    let configured = caps
        .and_then(|c| c.get("mode"))
        .and_then(Value::as_str)
        .map(|m| m == "configured")
        .or_else(|| {
            caps.and_then(|c| c.get("bot_ws").or_else(|| c.get("oauth_configured")))
                .and_then(Value::as_bool)
        })
        .or_else(|| {
            cfg.and_then(|c| c.get("configured").or_else(|| c.get("has_secret")))
                .and_then(Value::as_bool)
        })
        .unwrap_or_else(|| {
            cfg.and_then(|c| c.get("app_id"))
                .and_then(Value::as_str)
                .is_some_and(|s| !s.is_empty())
        });
    let enabled = v
        .get("ws_enabled")
        .and_then(Value::as_bool)
        .or_else(|| cfg.and_then(|c| c.get("enabled")).and_then(Value::as_bool))
        .unwrap_or(false)
        && configured;
    let brand = v
        .get("brand")
        .or_else(|| cfg.and_then(|c| c.get("brand")))
        .or_else(|| st.and_then(|s| s.get("brand")))
        .and_then(Value::as_str)
        .map(str::to_string);
    let raw_state = st
        .and_then(|s| s.get("state"))
        .and_then(Value::as_str)
        .unwrap_or(if enabled { "unknown" } else { "disabled" });
    // 未配置飞书应用或未启用长连接时，绝不自相矛盾地报 `connected`
    let state = if !configured {
        "disabled".to_string()
    } else if !enabled && raw_state == "connected" {
        "disabled".to_string()
    } else {
        raw_state.to_string()
    };
    let stage = st
        .and_then(|s| s.get("stage"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let last_attempt_at = st
        .and_then(|s| s.get("last_attempt_at"))
        .or_else(|| v.get("last_attempt_at"))
        .and_then(Value::as_i64);
    let connected_at = st.and_then(|s| s.get("connected_at")).and_then(Value::as_i64);
    let last_error = st
        .and_then(|s| s.get("last_error"))
        .or_else(|| v.get("last_error"))
        .or_else(|| st.and_then(|s| s.get("reason")))
        .and_then(Value::as_str)
        .map(sanitize_text)
        .filter(|s| !s.is_empty());
    let last_error_code = st
        .and_then(|s| s.get("last_error_code"))
        .or_else(|| v.get("last_error_code"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let next_retry_at = st
        .and_then(|s| s.get("next_retry_at"))
        .or_else(|| v.get("next_retry_at"))
        .and_then(Value::as_i64);
    let reconnects = st.and_then(|s| s.get("reconnects")).and_then(Value::as_u64);
    let events_received = st.and_then(|s| s.get("events_received")).and_then(Value::as_u64);

    DiagnosticHubFeishuStatus {
        space_id: space_id.to_string(),
        team_name: team_name.to_string(),
        configured,
        enabled,
        brand,
        state,
        stage,
        last_attempt_at,
        connected_at,
        last_error,
        last_error_code,
        next_retry_at,
        reconnects,
        events_received,
        probe_error: None,
    }
}

fn sanitize_feedback(fb: Option<FeedbackPayload>) -> Option<FeedbackPayload> {
    fb.map(|f| FeedbackPayload {
        category: f.category,
        title: f.title.as_deref().map(sanitize_text).filter(|s| !s.is_empty()),
        phenomenon: f.phenomenon.as_deref().map(sanitize_text).filter(|s| !s.is_empty()),
        expected: f.expected.as_deref().map(sanitize_text).filter(|s| !s.is_empty()),
        repro_steps: f.repro_steps.as_deref().map(sanitize_text).filter(|s| !s.is_empty()),
    })
}

fn write_bundle_to_path(
    path: &Path,
    snapshot: &DiagnosticSnapshot,
    feedback: &Option<FeedbackPayload>,
    markdown: Option<&str>,
) -> Result<(usize, String), String> {
    let is_md = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"));

    let (bytes, fmt) = if is_md {
        let md = markdown
            .map(sanitize_text)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| render_fallback_markdown(snapshot, feedback.as_ref()));
        (md.into_bytes(), "markdown".to_string())
    } else {
        let clean_md = markdown.map(sanitize_text).filter(|s| !s.is_empty());
        let payload = json!({
            "format": 2,
            "exported_at_ms": now_ms(),
            "feedback": feedback,
            "markdown": clean_md,
            "snapshot": snapshot,
        });
        let b = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
        (b, "json".to_string())
    };

    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
        .map_err(|e| format!("写入诊断文件失败：{e}"))?;
    f.write_all(&bytes)
        .map_err(|e| format!("写入诊断文件失败：{e}"))?;
    Ok((bytes.len(), fmt))
}

fn render_fallback_markdown(snapshot: &DiagnosticSnapshot, feedback: Option<&FeedbackPayload>) -> String {
    let mut lines = vec![
        "## Miaomo 诊断反馈".to_string(),
        String::new(),
    ];
    if let Some(fb) = feedback {
        lines.push("### 1. 问题反馈".into());
        if let Some(ref t) = fb.title {
            lines.push(format!("- **标题**：{t}"));
        }
        if let Some(ref p) = fb.phenomenon {
            lines.push(format!("- **现象**：{p}"));
        }
        if let Some(ref e) = fb.expected {
            lines.push(format!("- **期望**：{e}"));
        }
        if let Some(ref r) = fb.repro_steps {
            lines.push(format!("- **复现步骤**：{r}"));
        }
        lines.push(String::new());
    }
    let commit = snapshot.app.build_commit.as_deref().unwrap_or("unknown");
    lines.push("### 2. 环境与版本".into());
    lines.push(format!(
        "- **App 版本**：`{}` (`{commit}`)",
        snapshot.app.build_tag.as_deref().unwrap_or(&snapshot.app.version)
    ));
    lines.push(format!("- **操作系统**：{} ({})", snapshot.app.os, snapshot.app.arch));
    lines.push(format!(
        "- **Schema / 协议**：SQLite v{} · Protocol v{}",
        snapshot.app.schema_version, snapshot.app.protocol_version
    ));
    if !snapshot.raw_errors.is_empty() {
        lines.push(String::new());
        lines.push("### 3. 脱敏报错摘要".into());
        lines.push("```text".into());
        for e in &snapshot.raw_errors {
            lines.push(format!("[{}] {}", e.source, e.message));
        }
        lines.push("```".into());
    }
    lines.join("\n")
}

// ---------------------------------------------------------------- Tauri 命令

#[tauri::command]
pub async fn collect_diagnostics_snapshot(
    st: State<'_, AppState>,
    feishu_svc: State<'_, feishu::Handle>,
    feishu_bot: State<'_, feishu::BotHandle>,
    req: Option<DiagnosticCollectRequest>,
) -> Result<DiagnosticSnapshot, String> {
    let req = req.unwrap_or_default();
    Ok(collect_snapshot_internal(&st, &feishu_svc, &feishu_bot, &req).await)
}

#[tauri::command]
pub fn diagnostics_record_client_event(
    st: State<'_, AppState>,
    level: String,
    source: String,
    message: String,
) {
    st.diagnostics.log(&level, &source, &message);
}

#[tauri::command]
pub async fn export_diagnostics_bundle(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    feishu_svc: State<'_, feishu::Handle>,
    feishu_bot: State<'_, feishu::BotHandle>,
    req: Option<ExportDiagnosticsBundleRequest>,
) -> Result<ExportDiagnosticsResult, String> {
    let req = req.unwrap_or_default();
    let collect_req = DiagnosticCollectRequest {
        task_id: req.task_id.clone(),
        space_id: req.space_id.clone(),
        error_raw: req.error_raw.clone(),
        stage: req.stage.clone(),
    };
    let snapshot = collect_snapshot_internal(&st, &feishu_svc, &feishu_bot, &collect_req).await;
    let feedback = sanitize_feedback(req.feedback);
    let want_md = req.format.as_deref().is_some_and(|f| f.eq_ignore_ascii_case("markdown") || f.eq_ignore_ascii_case("md"));
    let ts = now_ms();
    let default_name = if want_md {
        format!("miaomo-diagnostics-{ts}.md")
    } else {
        format!("miaomo-diagnostics-{ts}.json")
    };

    let target_path = if req.save_with_dialog {
        let app_c = app.clone();
        let name_c = default_name.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let mut dialog = app_c.dialog().file().set_file_name(&name_c);
            dialog = if want_md {
                dialog
                    .add_filter("Markdown 诊断报告", &["md"])
                    .add_filter("Miaomo 诊断包 (JSON)", &["json"])
            } else {
                dialog
                    .add_filter("Miaomo 诊断包 (JSON)", &["json"])
                    .add_filter("Markdown 诊断报告", &["md"])
            };
            dialog
                .blocking_save_file()
                .ok_or_else(|| "已取消导出".to_string())?
                .into_path()
                .map_err(|_| "请选择本地文件路径".to_string())
        })
        .await
        .map_err(|_| "保存对话框异常".to_string())??
    } else {
        let dir = app
            .path()
            .download_dir()
            .unwrap_or_else(|_| std::env::temp_dir());
        dir.join(&default_name)
    };

    let (bytes, fmt) = write_bundle_to_path(&target_path, &snapshot, &feedback, req.markdown.as_deref())?;
    let dir_str = target_path
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    st.diagnostics
        .log("info", "diagnostics", &format!("exported {fmt} diagnostics bundle ({bytes} bytes)"));
    Ok(ExportDiagnosticsResult {
        path: target_path.display().to_string(),
        dir: dir_str,
        bytes,
        format: fmt,
    })
}

/// 兼容旧命令：直接导出全量脱敏 JSON 诊断包至下载目录，返回文件路径。
#[tauri::command]
pub async fn export_diagnostics(
    app: tauri::AppHandle,
    st: State<'_, AppState>,
    feishu_svc: State<'_, feishu::Handle>,
    feishu_bot: State<'_, feishu::BotHandle>,
) -> Result<String, String> {
    let res = export_diagnostics_bundle(
        app,
        st,
        feishu_svc,
        feishu_bot,
        Some(ExportDiagnosticsBundleRequest {
            save_with_dialog: false,
            format: Some("json".into()),
            ..Default::default()
        }),
    )
    .await?;
    Ok(res.path)
}

#[cfg(windows)]
fn write_os_clipboard(text: &str) -> Result<(), String> {
    use std::ptr;
    use std::thread::sleep;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    const CF_UNICODETEXT: u32 = 13;

    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len().saturating_mul(std::mem::size_of::<u16>());

    let mut opened = false;
    for _ in 0..10 {
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        sleep(Duration::from_millis(15));
    }
    if !opened {
        return Err("系统剪贴板正被其他程序占用，请稍后重试".into());
    }

    let result = (|| -> Result<(), String> {
        if unsafe { EmptyClipboard() } == 0 {
            return Err("清空系统剪贴板失败".into());
        }
        let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
        if hmem.is_null() {
            return Err("申请系统剪贴板内存失败".into());
        }
        let dst = unsafe { GlobalLock(hmem) } as *mut u16;
        if dst.is_null() {
            unsafe { GlobalFree(hmem) };
            return Err("锁定系统剪贴板内存失败".into());
        }
        unsafe {
            ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            GlobalUnlock(hmem);
        }
        let set_res = unsafe { SetClipboardData(CF_UNICODETEXT, hmem) };
        if set_res.is_null() {
            unsafe { GlobalFree(hmem) };
            return Err("写入系统剪贴板失败".into());
        }
        Ok(())
    })();

    unsafe { CloseClipboard() };
    result
}

#[cfg(target_os = "macos")]
fn write_os_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    // 从访达启动时没有 LANG，pbcopy 会按非 UTF-8 解码，中文会丢失
    let mut child = Command::new("pbcopy")
        .env("LC_CTYPE", "UTF-8")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("启动 pbcopy 失败：{e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| format!("写入 pbcopy 失败：{e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("等待 pbcopy 失败：{e}"))?;
    if !out.status.success() {
        return Err(format!("pbcopy 返回错误：{}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn write_os_clipboard(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::process::{Command, Stdio};
    for (bin, args) in [
        ("wl-copy", &[][..]),
        ("xclip", &["-selection", "clipboard"][..]),
        ("xsel", &["--clipboard", "--input"][..]),
    ] {
        let Ok(mut child) = Command::new(bin)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take()
            && stdin.write_all(text.as_bytes()).is_ok()
            && child.wait().is_ok_and(|s| s.success())
        {
            return Ok(());
        }
    }
    Err("未找到可用的系统剪贴板工具（wl-copy / xclip / xsel）".into())
}

/// 原生写入系统剪贴板：规避 Windows WebView2 异步采集后用户激活态过期导致的 `navigator.clipboard` 拒绝写入。
#[tauri::command]
pub async fn copy_to_clipboard(text: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || write_os_clipboard(&text))
        .await
        .map_err(|e| format!("写入剪贴板任务中断：{e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::model::{NewTask, SessionStatus, TaskStatus};

    #[test]
    fn sanitize_text_redacts_secrets_paths_and_private_networks() {
        let raw = concat!(
            "Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijk12345\n",
            "token=dph_secret1234567890 api_key=sk-proj-abcdef1234567890 app_secret: mySuperSecretValue\n",
            "feishu cli_a1b2c3d4e5f60708 https://admin:s3cr3t@192.168.10.22:7878/api?ticket=abc999&code=xyz\n",
            "hub=http://dev-hub.corp.internal:7878/api/health and http://hub-srv:7878/api\n",
            "ipv4 10.20.30.40:8080 172.16.5.9 100.64.1.2 ipv6 [fe80::1]:7878\n",
            "mac=/Users/alice/dev/app linux=/home/bob/work win=C:\\Users\\charlie\\proj unc=\\\\filesrv01\\share\n",
            "-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA\n-----END RSA PRIVATE KEY-----"
        );
        let clean = sanitize_text(raw);
        for forbidden in [
            "eyJhbGci",
            "dph_secret",
            "sk-proj-abcdef",
            "mySuperSecretValue",
            "cli_a1b2c3d4",
            "admin:s3cr3t",
            "192.168.10.22",
            "abc999",
            "dev-hub.corp.internal",
            "hub-srv",
            "10.20.30.40",
            "172.16.5.9",
            "100.64.1.2",
            "fe80::1",
            "alice",
            "bob",
            "charlie",
            "filesrv01",
            "MIIEowIBAAKCAQEA",
        ] {
            assert!(!clean.contains(forbidden), "leaked `{forbidden}` in:\n{clean}");
        }
        assert!(clean.contains("[REDACTED]"));
        assert!(clean.contains("[REDACTED_KEY]"));
        assert!(clean.contains("[REDACTED_TOKEN]"));
        assert!(clean.contains("<private-ip>"));
        assert!(clean.contains("<private-host>"));
        assert!(clean.contains("<private-ipv6>"));
        assert!(clean.contains("~/dev/app"));
        assert!(clean.contains("~/work"));
        assert!(clean.contains("%USERPROFILE%\\proj"));
        assert!(clean.contains("\\\\<private-host>\\share"));
    }

    #[test]
    fn mask_hub_url_hides_corporate_domain_and_ip() {
        assert_eq!(mask_hub_url("https://hub.internal.company.com:8443/prefix"), "https://<hub-host>");
        assert_eq!(mask_hub_url("http://192.168.1.99:7878"), "http://<hub-host>");
        assert_eq!(mask_hub_url("not a url"), "<hub-url>");
    }

    #[test]
    fn recorder_sanitizes_persists_rotates_and_tracks_transitions() {
        let dir = std::env::temp_dir().join(format!("dp-diag-rec-{}", devpulse_core::ids::new_id()));
        let rec = DiagnosticsRecorder::new(&dir);

        rec.log("error", "engine", "failed at /Users/secretuser/repo with Bearer secretTokenValue12345 on 10.0.1.9:7878");
        rec.record_transition("turn", "turn-1", "queued", Some("task=t1"));
        rec.record_transition("turn", "turn-1", "running", Some("model=gpt-5"));
        rec.record_transition("turn", "turn-1", "failed", Some("err=/Users/secretuser/x"));

        let logs = rec.recent_logs(10);
        assert_eq!(logs.len(), 1);
        assert!(!logs[0].message.contains("secretuser"));
        assert!(!logs[0].message.contains("secretTokenValue"));
        assert!(!logs[0].message.contains("10.0.1.9"));

        let tr = rec.recent_transitions(10);
        assert_eq!(tr.len(), 3);
        assert_eq!(tr[0].from_status, None);
        assert_eq!(tr[1].from_status.as_deref(), Some("queued"));
        assert_eq!(tr[1].to_status, "running");
        assert_eq!(tr[2].from_status.as_deref(), Some("running"));
        assert_eq!(tr[2].to_status, "failed");
        assert!(!tr[2].detail.as_deref().unwrap_or("").contains("secretuser"));

        // 重启后新实例仍能从磁盘读取上次日志尾部
        let rec2 = DiagnosticsRecorder::new(&dir);
        let recovered = rec2.recent_logs(10);
        assert_eq!(recovered.len(), 4);
        assert_eq!(recovered[0].source, "engine");
        // 状态变化也已落盘
        assert_eq!(recovered[2].message, "turn-1 queued→running model=gpt-5");
        assert!(!recovered[3].message.contains("secretuser"));

        // 进度提示与通知正文不落盘；轮转后仍能读到上一份
        rec2.record_transition("progress", "t1", "tool", Some("cargo build --secret-flag"));
        rec2.record_engine_event(&EngineEvent::notify(
            "t1",
            "任务失败",
            "把登录页改成蓝色：超时",
            "error",
        ));
        rec2.log_panic("src/x.rs", 7);
        let dir_logs = dir.join("logs");
        fs::rename(dir_logs.join("diagnostics.log"), dir_logs.join("diagnostics.log.1")).unwrap();
        let text = fs::read_to_string(dir_logs.join("diagnostics.log.1")).unwrap();
        assert!(!text.contains("secret-flag") && !text.contains("登录页"), "{text}");
        assert!(text.contains("任务失败") && text.contains("src/x.rs:7"));
        assert_eq!(DiagnosticsRecorder::new(&dir).recent_logs(10).len(), 6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_bundle_supports_json_and_markdown_and_sanitizes_edited_text() {
        let dir = std::env::temp_dir().join(format!("dp-diag-bundle-{}", devpulse_core::ids::new_id()));
        let snap = DiagnosticSnapshot {
            format: 2,
            collected_at_ms: now_ms(),
            app: DiagnosticAppInfo {
                version: "0.2.75".into(),
                build_tag: Some("v0.2.75-v2-rust.03623308".into()),
                build_commit: Some("0362330".into()),
                os: "macos".into(),
                arch: "aarch64".into(),
                schema_version: devpulse_core::SCHEMA_VERSION,
                protocol_version: devpulse_core::protocol::CURRENT,
                device_id: "dev-1".into(),
            },
            active_context: None,
            agents: DiagnosticAgentsSummary {
                default_agent: "codex".into(),
                default_model: Some("gpt-5.4".into()),
                default_effort: Some("high".into()),
                runtime_mode: "auto".into(),
                installed_count: 1,
                enabled_count: 1,
                items: vec![],
            },
            config_check: DiagnosticConfigCheck {
                git_ok: true,
                git_version: Some("2.47.0".into()),
                git_error: None,
                git_longpaths_enabled: None,
                git_longpaths_state: None,
                codex_config_status: "ok".into(),
                codex_config_exists: true,
                codex_config_issue_keys: vec![],
                codex_config_can_auto_repair: false,
                codex_config_summary: "正常".into(),
                data_dir_source: "default".into(),
                data_dir_on_c_drive: false,
                exec_dir_separate: false,
                should_prompt_location: false,
                hub_migration_pending: false,
            },
            hubs: vec![],
            feishu: DiagnosticFeishuSummary {
                personal_bot: DiagnosticFeishuBotStatus {
                    configured: false,
                    enabled: false,
                    brand: "feishu".into(),
                    state: "disabled".into(),
                    stage: None,
                    last_attempt_at: None,
                    connected_at: None,
                    last_error: None,
                    last_error_code: None,
                    next_retry_at: None,
                    reconnects: 0,
                    events_received: 0,
                },
                personal_docs: DiagnosticFeishuDocsStatus {
                    configured: false,
                    oauth_bound: false,
                    poll_enabled: false,
                    poll_interval_secs: 300,
                    binding_count: 0,
                },
                hub_bots: vec![],
            },
            raw_errors: vec![],
            recent_transitions: vec![],
            log_tail: vec![],
        };
        let fb = sanitize_feedback(Some(FeedbackPayload {
            category: Some("dispatch".into()),
            title: Some("派活失败 /Users/tom/app".into()),
            phenomenon: Some("报错 token=dph_999988887777".into()),
            expected: Some("正常执行".into()),
            repro_steps: Some("1. 点发送".into()),
        }));

        let json_path = dir.join("diag.json");
        let (jbytes, jfmt) = write_bundle_to_path(&json_path, &snap, &fb, Some("## 报告\nBearer secret_abc123456")).unwrap();
        assert_eq!(jfmt, "json");
        assert!(jbytes > 50);
        let jtext = fs::read_to_string(&json_path).unwrap();
        assert!(!jtext.contains("tom"));
        assert!(!jtext.contains("dph_999988887777"));
        assert!(!jtext.contains("secret_abc123456"));

        let md_path = dir.join("diag.md");
        let (_, mfmt) = write_bundle_to_path(&md_path, &snap, &fb, Some("## 自定义\n192.168.1.50:7878")).unwrap();
        assert_eq!(mfmt, "markdown");
        let mtext = fs::read_to_string(&md_path).unwrap();
        assert!(!mtext.contains("192.168.1.50"));
        assert!(mtext.contains("<private-ip>"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_task_context_omits_prompt_and_sanitizes_failure_message() {
        let dir = std::env::temp_dir().join(format!("dp-diag-ctx-{}", devpulse_core::ids::new_id()));
        fs::create_dir_all(&dir).unwrap();
        let mut store = devpulse_core::Store::open(dir.join("devpulse.db")).unwrap();
        let sp = store.list_spaces().unwrap().into_iter().next().unwrap();
        let created = store
            .create_task(&NewTask {
                source: None,
                space_id: Some(sp.id.clone()),
                project_id: None,
                title: Some("敏感项目名称".into()),
                scratch: true,
                in_place: false,
                engine: Some("codex".into()),
                base_ref: None,
            })
            .unwrap();
        let task_id = created.task.id.clone();
        let sess = created.sessions[0].clone();
        let turn = store
            .start_turn(&sess.id, devpulse_core::model::TurnIntent::Start, "这里包含用户的绝密源码和需求提示词")
            .unwrap();
        store
            .finish_turn(
                &turn.id,
                TurnStatus::Failed,
                Some(("boot_failed", "failed at /Users/privateuser/repo Bearer topsecret123456")),
            )
            .unwrap();
        store.set_session_status(&sess.id, SessionStatus::Idle).unwrap();
        store.set_task_status(&task_id, TaskStatus::Attention).unwrap();

        let detail = store.task_detail(&task_id).unwrap();
        let ctx = build_task_context(&detail, "local");
        let serialized = serde_json::to_string(&ctx).unwrap();
        assert_eq!(ctx.task_id, task_id);
        assert_eq!(ctx.session_id.as_deref(), Some(sess.id.as_str()));
        assert_eq!(ctx.engine.as_deref(), Some("codex"));
        assert_eq!(ctx.failure_kind.as_deref(), Some("boot_failed"));
        assert!(!serialized.contains("绝密源码"));
        assert!(!serialized.contains("privateuser"));
        assert!(!serialized.contains("topsecret123456"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_hub_feishu_status_and_log_dispatch_sanitize_properly() {
        let dir = std::env::temp_dir().join(format!("dp-diag-feishu-{}", devpulse_core::ids::new_id()));
        let rec = DiagnosticsRecorder::new(&dir);
        rec.log_dispatch("disp-1234567890", Some("task-abcdef123456"), "failed", Some("回写失败 http://hub.corp.local:7878 token=dph_99998888"));
        assert!(rec.log_file_path().ends_with("diagnostics.log"));
        let logs = rec.recent_logs(5);
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].level, "error");
        assert!(!logs[0].message.contains("hub.corp.local"));
        assert!(!logs[0].message.contains("dph_99998888"));
        let tr = rec.recent_transitions(5);
        assert_eq!(tr.len(), 1);
        assert_eq!(tr[0].entity, "dispatch");
        assert_eq!(tr[0].to_status, "failed");

        let parsed = parse_hub_feishu_status(
            "sp-1",
            "研发团队",
            &json!({
                "ws_enabled": true,
                "brand": "feishu",
                "capabilities": { "mode": "configured", "bot_ws": true, "oauth_configured": true },
                "status": {
                    "state": "failed",
                    "stage": "dial_ws",
                    "last_attempt_at": 1700000000000i64,
                    "last_error": "握手失败 https://bot:pwd@10.1.2.3:7878/ws?ticket=sec12345",
                    "last_error_code": "10003",
                    "reconnects": 3,
                    "events_received": 9
                }
            }),
        );
        assert!(parsed.configured);
        assert!(parsed.enabled);
        assert_eq!(parsed.brand.as_deref(), Some("feishu"));
        assert_eq!(parsed.state, "failed");
        assert_eq!(parsed.stage.as_deref(), Some("dial_ws"));
        assert_eq!(parsed.last_error_code.as_deref(), Some("10003"));
        assert_eq!(parsed.reconnects, Some(3));
        let err = parsed.last_error.as_deref().unwrap_or("");
        assert!(!err.contains("10.1.2.3"));
        assert!(!err.contains("sec12345"));
        assert!(!err.contains("bot:pwd"));

        // 未配置团队空间的 Hub 即使底层返回残留态也不得报假「已连接」
        let uncfg = parse_hub_feishu_status(
            "sp-old",
            "我的团队",
            &json!({
                "ws_enabled": false,
                "brand": "feishu",
                "capabilities": { "mode": "unconfigured", "bot_ws": false, "oauth_configured": false },
                "status": { "state": "connected", "events_received": 0 }
            }),
        );
        assert!(!uncfg.configured);
        assert!(!uncfg.enabled);
        assert_eq!(uncfg.state, "disabled");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_directory_rw_handles_writable_and_missing_dirs() {
        let base = std::env::temp_dir().join(format!("devpulse-diag-test-{}", devpulse_core::ids::new_id()));
        fs::create_dir_all(&base).expect("create temp test dir");
        let ok = check_directory_rw("data_dir", "数据目录", &base, false);
        assert!(ok.ok);
        assert!(ok.exists);
        assert!(ok.readable);
        assert!(ok.writable);
        assert!(ok.warning.is_none());

        let missing_path = base.join("does-not-exist-dir");
        let miss = check_directory_rw("missing", "缺失目录", &missing_path, true);
        assert!(!miss.ok);
        assert!(!miss.exists);
        assert_eq!(miss.is_git_repo, Some(false));
        assert!(miss.fix_hint.is_some());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolve_agent_default_model_effort_never_leaks_codex_model_to_other_agents() {
        let store = devpulse_core::Store::open_in_memory().unwrap();
        let mut settings = devpulse_runner::engine::EngineSettings::default();
        settings.model = Some("gpt-6.3-astra".into());
        settings.effort = Some("low".into());

        let (cm, ce) = resolve_agent_default_model_effort(&store, &settings, "codex");
        assert_eq!(cm.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(ce.as_deref(), Some("low"));

        let (am, ae) = resolve_agent_default_model_effort(&store, &settings, "antigravity");
        assert!(am.is_none(), "切换默认 Agent 为 Antigravity 时不得残留 Codex 模型: {am:?}");
        assert!(ae.is_none(), "切换默认 Agent 为 Antigravity 时不得残留 Codex 推理强度: {ae:?}");
    }
}

// ---------------------------------------------------------------- 环境自检中心 & 5 秒 AI 连通实测

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirPermissionCheck {
    pub id: String,
    pub label: String,
    pub path: String,
    pub exists: bool,
    pub readable: bool,
    pub writable: bool,
    pub is_git_repo: Option<bool>,
    pub ok: bool,
    pub warning: Option<String>,
    pub fix_hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeishuLocalSummary {
    pub bot_enabled: bool,
    pub bot_configured: bool,
    pub bot_state: String,
    pub bot_name: Option<String>,
    pub bot_owner_name: Option<String>,
    pub bot_reason: Option<String>,
    pub doc_configured: bool,
    pub doc_oauth_bound: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HubCheckItem {
    pub space_id: String,
    pub name: String,
    pub url: String,
    pub connected: bool,
    pub stream_mode: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvSelfCheckReport {
    pub checked_at: i64,
    pub app_version: String,
    pub os: String,
    pub arch: String,
    pub git: git::GitProbe,
    pub default_agent: String,
    pub default_model: Option<String>,
    pub default_effort: Option<String>,
    pub codex_config: Option<codex_config::CodexConfigDiagnosis>,
    pub data_dir: String,
    pub exec_dir: String,
    pub data_dir_on_c_drive: bool,
    pub directories: Vec<DirPermissionCheck>,
    pub feishu_local: FeishuLocalSummary,
    pub hub_spaces: Vec<HubCheckItem>,
}

/// 实测目标目录是否存在、可读、可写（通过创建后即删的隐藏探测文件验证写权限，不留残余）。
pub fn check_directory_rw(id: &str, label: &str, path: &Path, check_git: bool) -> DirPermissionCheck {
    let display = storage::strip_verbatim_prefix(&path.to_string_lossy());
    if !path.exists() {
        return DirPermissionCheck {
            id: id.into(),
            label: label.into(),
            path: display,
            exists: false,
            readable: false,
            writable: false,
            is_git_repo: check_git.then_some(false),
            ok: false,
            warning: Some("目录不存在或尚未挂载".into()),
            fix_hint: Some("请检查磁盘/移动硬盘是否连接，或在设置中重新选择有效目录。".into()),
        };
    }
    let readable = fs::read_dir(path).is_ok();
    let probe_name = format!(".devpulse-rw-probe-{}.tmp", devpulse_core::ids::new_id());
    let probe_path = path.join(probe_name);
    let writable = match OpenOptions::new().create_new(true).write(true).open(&probe_path) {
        Ok(_) => {
            let _ = fs::remove_file(&probe_path);
            true
        }
        Err(_) => false,
    };
    let is_git_repo = if check_git {
        Some(path.join(".git").exists())
    } else {
        None
    };
    let ok = readable && writable;
    let (warning, fix_hint) = if !readable {
        (
            Some("无目录读取权限".into()),
            Some("请检查操作系统文件夹访问权限，或将目录迁至当前用户有权限的路径。".into()),
        )
    } else if !writable {
        (
            Some("目录只读，无法写入数据或临时文件".into()),
            Some("请授予当前用户写权限，或在「设置 → 数据目录」更换到可写目录。".into()),
        )
    } else {
        (None, None)
    };
    DirPermissionCheck {
        id: id.into(),
        label: label.into(),
        path: display,
        exists: true,
        readable,
        writable,
        is_git_repo,
        ok,
        warning,
        fix_hint,
    }
}

#[tauri::command]
pub async fn env_self_check(
    st: State<'_, AppState>,
    feishu_svc: State<'_, feishu::Handle>,
    feishu_bot: State<'_, feishu::BotHandle>,
) -> Result<EnvSelfCheckReport, String> {
    let config_dir = st.config_dir.clone();
    let default_dir = st.default_data_dir.clone();
    let active_dir = st.engine.data_dir();
    let from_env = st.from_env;
    let settings = st.engine.settings();
    let enabled_agents = st.engine.agents_list();
    let default_agent = settings
        .default_agent
        .clone()
        .filter(|s| !s.trim().is_empty() && enabled_agents.iter().any(|a| a.id == *s && a.enabled))
        .or_else(|| enabled_agents.iter().find(|a| a.enabled).map(|a| a.id.clone()))
        .unwrap_or_default();

    let local_projects: Vec<(String, String, String)> = {
        let store = st.engine.store();
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        s.list_projects()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| p.local_path.map(|lp| (p.project.id, p.project.name, lp)))
            .take(5)
            .collect()
    };

    let (git_probe, st_info, directories) = tauri::async_runtime::spawn_blocking(move || {
        let git_probe = git::probe();
        let st_info = storage::storage_info(&config_dir, &default_dir, &active_dir, from_env);
        let mut dirs = Vec::new();
        let data_path = PathBuf::from(&st_info.data_dir);
        let mut data_chk = check_directory_rw("data_dir", "数据目录", &data_path, false);
        if st_info.on_c_drive && data_chk.warning.is_none() {
            data_chk.warning = Some("当前位于 Windows C 盘，建议迁至非系统盘".into());
            data_chk.fix_hint = Some("前往「设置 → 数据目录」一键安全迁移到 D 盘或其他非系统盘。".into());
        }
        dirs.push(data_chk);

        let exec_path = PathBuf::from(&st_info.exec_dir);
        if st_info.exec_dir != st_info.data_dir {
            dirs.push(check_directory_rw("exec_dir", "执行区目录", &exec_path, false));
        }

        for (pid, pname, lp) in local_projects {
            dirs.push(check_directory_rw(
                &format!("project:{pid}"),
                &format!("项目目录 · {pname}"),
                Path::new(&lp),
                true,
            ));
        }
        (git_probe, st_info, dirs)
    })
    .await
    .map_err(|e| e.to_string())?;

    let codex_cfg = codex_config::diagnose().await.ok();

    let bot_view = feishu_bot.config_view().ok();
    let doc_view = feishu_svc.config_view().ok();
    let feishu_local = FeishuLocalSummary {
        bot_enabled: bot_view.as_ref().is_some_and(|b| b.enabled),
        bot_configured: bot_view.as_ref().is_some_and(|b| !b.app_id.is_empty() && b.has_app_secret),
        bot_state: bot_view
            .as_ref()
            .map(|b| serde_json::to_value(b.status.state).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "disconnected".into()))
            .unwrap_or_else(|| "disconnected".into()),
        bot_name: bot_view.as_ref().and_then(|b| b.status.bot_name.clone()),
        bot_owner_name: bot_view.as_ref().and_then(|b| b.owner_name.clone()),
        bot_reason: bot_view.as_ref().and_then(|b| b.status.reason.clone()),
        doc_configured: doc_view.as_ref().is_some_and(|d| !d.app_id.is_empty() && d.has_app_secret),
        doc_oauth_bound: doc_view.as_ref().is_some_and(|d| d.identity.is_some()),
    };

    let streams = st.hub_streams.statuses();
    let hub_spaces = {
        let store = st.engine.store();
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        s.list_spaces()
            .unwrap_or_default()
            .into_iter()
            .filter(|sp| sp.kind == devpulse_core::model::SpaceKind::Team)
            .map(|sp| {
                let st_item = streams.iter().find(|x| x.space_id == sp.id);
                HubCheckItem {
                    space_id: sp.id.clone(),
                    name: sp.name.clone(),
                    url: sp.hub_url.unwrap_or_default(),
                    connected: st_item.is_some_and(|x| x.connected),
                    stream_mode: st_item.map(|x| x.mode.clone()).unwrap_or_else(|| "disconnected".into()),
                    error: st_item.and_then(|x| x.error.clone()),
                }
            })
            .collect()
    };

    let (default_model, default_effort) = {
        let store = st.engine.store();
        let s = store.lock().unwrap_or_else(|e| e.into_inner());
        resolve_agent_default_model_effort(&s, &settings, &default_agent)
    };

    Ok(EnvSelfCheckReport {
        checked_at: now_ms(),
        app_version: env!("DEVPULSE_VERSION").to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
        git: git_probe,
        default_agent,
        default_model,
        default_effort,
        codex_config: codex_cfg,
        data_dir: st_info.data_dir,
        exec_dir: st_info.exec_dir,
        data_dir_on_c_drive: st_info.on_c_drive,
        directories,
        feishu_local,
        hub_spaces,
    })
}

#[tauri::command]
pub async fn agent_connectivity_test(
    qa: State<'_, Arc<kb_qa::KbQaService>>,
    agent_id: String,
    model: Option<String>,
    effort: Option<String>,
    timeout_ms: Option<u64>,
) -> Result<kb_qa::AgentConnectivityResult, String> {
    Ok(qa
        .connectivity_ping(&agent_id, model, effort, timeout_ms)
        .await)
}
