//! 行为熔断与推理强度策略（替代 Token 预算闸门）。
//!
//! 核心原则：
//! - **Token 只做账单展示，不做闸门**：不因 Token 计数拦截或中断任务；
//! - **行为熔断三件套**：
//!   1. **无进展检测**：连续多轮同文件改后持续报错、连续同报错或工具打转（重复相同调用 / A-B 乒乓）时暂停并询问用户；
//!   2. **只读分析调用上限**：默认 25 次工具调用要求收尾（Codex 走 `turn/steer`，其他驱动发提醒），40 次停止并保留已有分析结论；
//!   3. **单任务时长上限**：累计运行超限时发超时提醒（不强杀，由用户决定继续或停止）。
//! - **模型策略**：只按阶段默认降低推理强度（只读分析 `low`、新任务默认 `medium`），绝不自动切换为小模型。

use std::collections::HashSet;

pub const DEFAULT_READONLY_WRAP_UP_CALLS: u32 = 25;
pub const DEFAULT_READONLY_STOP_CALLS: u32 = 40;
pub const DEFAULT_TASK_TIMEOUT_MINS: u32 = 20;
pub const MAX_TASK_TIMEOUT_MINS: u32 = 240;
/// 命令或工具执行中没有输出时，最长等待多久才判定卡死。
pub const DEFAULT_TOOL_TIMEOUT_MINS: u32 = 60;
pub const MAX_TOOL_TIMEOUT_MINS: u32 = 720;

pub const DEFAULT_STALL_ERROR_REPEAT: u32 = 3;
pub const DEFAULT_STALL_FILE_LOOP_REPEAT: u32 = 3;
pub const DEFAULT_STALL_TOOL_REPEAT: u32 = 4;
pub const DEFAULT_STALL_PINGPONG_CYCLES: usize = 3;

/// 随用户消息注入的阶段说明标签，落库用户消息时自动滤除，避免污染对话气泡。
pub const PHASE_PROMPT_TAG: &str = "<!-- devpulse:phase -->";

pub const READ_ONLY_ANALYSIS_INSTRUCTIONS: &str = "\n\n## 当前阶段：只读分析定位（严禁修改任何文件）\n\
- 本轮处于**只读分析与问题定位阶段**：严禁修改、新建、删除任何源码或配置文件，严禁执行写操作命令或 git commit/checkout/reset。\n\
- 请先只读查阅项目代码结构、路由/页面/组件/接口与知识库，核实提单中提到的页面、按钮、功能或报错在当前项目中是否真实存在。\n\
- 若信息不足（例如未说明具体是哪个页面/哪个按钮/哪个端，或项目中不存在对应页面/按钮/接口），请明确指出缺失或矛盾之处，并列出最多 3 个具体、可勾选或简短回答的追问问题，等待用户补充。\n\
- 若定位清晰，请输出简洁结构化结论：① 问题定位（涉及文件与位置）② 拟改动方案 ③ 影响与验证点，最后提示用户确认无误后点击「开始执行」再进入改代码阶段。";

pub const EXECUTION_RESUME_INSTRUCTIONS: &str = "\n\n## 当前阶段：正式执行（已解除只读限制）\n\
- 已从上一轮只读分析切换至正式执行阶段：现在允许按已确认方案修改文件、运行构建与测试并完成验证。";

pub const READONLY_WRAP_UP_STEER_TEXT: &str = "【系统提示】当前只读分析已调用大量只读工具。请立即停止发散排查，基于目前已掌握的代码与文档线索收尾，直接输出结构化结论：① 问题定位（涉及文件与位置）② 拟改动方案 ③ 影响与验证点（如信息仍不足，列出最多 3 个关键追问问题）。";

/// 普通只读任务：给出结论即结束，不存在后续「开始执行」环节。
pub const READ_ONLY_INSTRUCTIONS: &str = "\n\n## 当前为只读模式（严禁修改任何文件）\n\
- 严禁修改、新建、删除任何源码或配置文件，严禁执行写操作命令或 git commit/checkout/reset。\n\
- 完成用户要求的查阅或分析后，直接给出完整结论并结束；不要请求开始修改，也不要等待确认。\n\
- 信息不足时，明确指出缺失之处，并列出最多 3 个关键问题。";

/// 生成附带在用户消息上的只读阶段说明（带隐藏标记，不写入系统提示词，避免 Claude 等 CLI 永久残留）。
pub fn format_read_only_phase_prompt(needs_confirm: bool) -> String {
    let text = if needs_confirm { READ_ONLY_ANALYSIS_INSTRUCTIONS } else { READ_ONLY_INSTRUCTIONS };
    format!("{PHASE_PROMPT_TAG}{text}\n</devpulse-phase>")
}

/// 生成从只读分析切换至正式执行阶段的用户消息提示（消除历史对话中只读约束的惯性）。
pub fn format_execution_resume_prompt() -> String {
    format!("{PHASE_PROMPT_TAG}{EXECUTION_RESUME_INSTRUCTIONS}\n</devpulse-phase>")
}

/// 行为熔断配置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardrailConfig {
    pub stall_detection_enabled: bool,
    pub readonly_wrap_up_calls: u32,
    pub readonly_stop_calls: u32,
    pub task_timeout_mins: u32,
    pub tool_timeout_mins: u32,
}

impl Default for GuardrailConfig {
    fn default() -> Self {
        Self {
            stall_detection_enabled: true,
            readonly_wrap_up_calls: DEFAULT_READONLY_WRAP_UP_CALLS,
            readonly_stop_calls: DEFAULT_READONLY_STOP_CALLS,
            task_timeout_mins: DEFAULT_TASK_TIMEOUT_MINS,
            tool_timeout_mins: DEFAULT_TOOL_TIMEOUT_MINS,
        }
    }
}

impl GuardrailConfig {
    pub fn clamped(mut self) -> Self {
        self.task_timeout_mins = self.task_timeout_mins.min(MAX_TASK_TIMEOUT_MINS);
        self.tool_timeout_mins = self.tool_timeout_mins.min(MAX_TOOL_TIMEOUT_MINS);
        self.readonly_stop_calls = self.readonly_stop_calls.min(200);
        self.readonly_wrap_up_calls = self.readonly_wrap_up_calls.min(200);
        if self.readonly_stop_calls > 0 && self.readonly_wrap_up_calls >= self.readonly_stop_calls {
            self.readonly_wrap_up_calls = self.readonly_stop_calls.saturating_sub(1);
        }
        self
    }
}

/// 归一化后的单次工具/命令/文件事件观测。
#[derive(Debug, Clone)]
pub enum ToolObservation {
    Command {
        command: String,
        exit_code: Option<i64>,
        output_excerpt: String,
    },
    FileChange {
        paths: Vec<String>,
    },
    ToolCall {
        name: String,
        target: String,
        is_error: bool,
        error_excerpt: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StallKind {
    SameError,
    SameFileLoop,
    ToolLoop,
}

impl StallKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SameError => "same_error",
            Self::SameFileLoop => "same_file_loop",
            Self::ToolLoop => "tool_loop",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::SameError => "连续出现相同报错",
            Self::SameFileLoop => "同一文件反复修改仍报错",
            Self::ToolLoop => "工具调用重复打转",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardrailAction {
    /// 只读分析达到软上限（默认 25 次），要求收尾
    ReadOnlyWrapUp { tool_calls: u32, limit: u32 },
    /// 只读分析达到硬上限（默认 40 次），自动停止并保留已有结论
    ReadOnlyHardStop { tool_calls: u32, limit: u32 },
    /// 无进展检测命中，暂停并询问用户
    StallPause { kind: StallKind, detail: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ErrorSource {
    Command,
    Tool(String),
}

/// 单回合实时行为熔断状态机。
#[derive(Debug, Clone)]
pub struct TurnGuardState {
    read_only: bool,
    cfg: GuardrailConfig,
    tool_calls: u32,
    wrap_up_triggered: bool,
    hard_stop_triggered: bool,
    stall_triggered: bool,
    last_error_sig: Option<String>,
    last_error_source: Option<ErrorSource>,
    same_error_streak: u32,
    pending_edited_files: HashSet<String>,
    last_failed_file_key: Option<String>,
    same_file_fail_streak: u32,
    recent_signatures: Vec<String>,
}

impl TurnGuardState {
    pub fn new(read_only: bool, cfg: GuardrailConfig) -> Self {
        Self {
            read_only,
            cfg: cfg.clamped(),
            tool_calls: 0,
            wrap_up_triggered: false,
            hard_stop_triggered: false,
            stall_triggered: false,
            last_error_sig: None,
            last_error_source: None,
            same_error_streak: 0,
            pending_edited_files: HashSet::new(),
            last_failed_file_key: None,
            same_file_fail_streak: 0,
            recent_signatures: Vec::new(),
        }
    }

    pub fn tool_calls(&self) -> u32 {
        self.tool_calls
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// 喂入一次工具/命令/文件事件，返回需要立即执行的行为熔断动作。
    pub fn observe(&mut self, obs: ToolObservation) -> Vec<GuardrailAction> {
        self.tool_calls = self.tool_calls.saturating_add(1);
        let mut actions = Vec::new();

        match obs {
            ToolObservation::Command { command, exit_code, output_excerpt } => {
                let norm_cmd = normalize_signature_token(&command);
                if !norm_cmd.is_empty() {
                    self.push_sig(format!("cmd:{norm_cmd}"));
                }
                if exit_code.is_some_and(|c| c != 0) {
                    let err_sig = normalize_error_signature(&output_excerpt, &format!("exit:{}:{norm_cmd}", exit_code.unwrap_or(-1)));
                    self.record_error(ErrorSource::Command, &err_sig);
                    self.record_file_cycle_failure();
                } else if exit_code == Some(0) {
                    // 命令执行成功：清零命令报错连击，若此前有改文件则视为本轮修改通过验证
                    if self.last_error_source == Some(ErrorSource::Command) {
                        self.last_error_sig = None;
                        self.last_error_source = None;
                        self.same_error_streak = 0;
                    }
                    if !self.pending_edited_files.is_empty() {
                        self.pending_edited_files.clear();
                        self.last_failed_file_key = None;
                        self.same_file_fail_streak = 0;
                    }
                }
            }
            ToolObservation::FileChange { paths } => {
                for p in paths {
                    let clean = p.trim().replace('\\', "/");
                    if !clean.is_empty() {
                        self.pending_edited_files.insert(clean);
                    }
                }
            }
            ToolObservation::ToolCall { name, target, is_error, error_excerpt } => {
                let norm_name = name.trim().to_ascii_lowercase();
                let norm_target = normalize_signature_token(&target);
                self.push_sig(format!("tool:{norm_name}:{norm_target}"));
                if is_error {
                    let err_sig = normalize_error_signature(&error_excerpt, &format!("tool:{norm_name}"));
                    self.record_error(ErrorSource::Tool(norm_name), &err_sig);
                    self.record_file_cycle_failure();
                } else if self.last_error_source.as_ref() == Some(&ErrorSource::Tool(norm_name)) {
                    self.last_error_sig = None;
                    self.last_error_source = None;
                    self.same_error_streak = 0;
                }
            }
        }

        // 1. 只读分析工具调用次数熔断（25 要求收尾 / 40 停止）
        if self.read_only {
            if self.cfg.readonly_stop_calls > 0
                && self.tool_calls >= self.cfg.readonly_stop_calls
                && !self.hard_stop_triggered
            {
                self.hard_stop_triggered = true;
                actions.push(GuardrailAction::ReadOnlyHardStop {
                    tool_calls: self.tool_calls,
                    limit: self.cfg.readonly_stop_calls,
                });
                return actions;
            }
            if self.cfg.readonly_wrap_up_calls > 0
                && self.tool_calls >= self.cfg.readonly_wrap_up_calls
                && !self.wrap_up_triggered
            {
                self.wrap_up_triggered = true;
                actions.push(GuardrailAction::ReadOnlyWrapUp {
                    tool_calls: self.tool_calls,
                    limit: self.cfg.readonly_wrap_up_calls,
                });
            }
        }

        // 2. 无进展检测（同文件改后持续报错 / 连续同报错 / 工具打转）
        if self.cfg.stall_detection_enabled && !self.stall_triggered && !self.hard_stop_triggered {
            if self.same_file_fail_streak >= DEFAULT_STALL_FILE_LOOP_REPEAT {
                self.stall_triggered = true;
                let files = self.last_failed_file_key.as_deref().unwrap_or("同一文件");
                actions.push(GuardrailAction::StallPause {
                    kind: StallKind::SameFileLoop,
                    detail: format!(
                        "连续 {} 轮修改「{}」后仍持续报错，疑似陷入反复试错",
                        self.same_file_fail_streak, files
                    ),
                });
            } else if self.same_error_streak >= DEFAULT_STALL_ERROR_REPEAT {
                self.stall_triggered = true;
                let excerpt: String = self
                    .last_error_sig
                    .as_deref()
                    .unwrap_or("相同错误")
                    .chars()
                    .take(100)
                    .collect();
                actions.push(GuardrailAction::StallPause {
                    kind: StallKind::SameError,
                    detail: format!(
                        "连续 {} 次出现相同报错（{}），未能取得新进展",
                        self.same_error_streak, excerpt
                    ),
                });
            } else if let Some(loop_desc) = self.detect_tool_loop() {
                self.stall_triggered = true;
                actions.push(GuardrailAction::StallPause {
                    kind: StallKind::ToolLoop,
                    detail: loop_desc,
                });
            }
        }

        actions
    }

    fn record_error(&mut self, source: ErrorSource, err_sig: &str) {
        if self.last_error_sig.as_deref() == Some(err_sig) {
            self.same_error_streak = self.same_error_streak.saturating_add(1);
        } else {
            self.last_error_sig = Some(err_sig.to_string());
            self.same_error_streak = 1;
        }
        self.last_error_source = Some(source);
    }

    fn record_file_cycle_failure(&mut self) {
        if self.pending_edited_files.is_empty() {
            return;
        }
        let mut files: Vec<String> = self.pending_edited_files.drain().collect();
        files.sort();
        let key = files.join(", ");
        if self.last_failed_file_key.as_deref() == Some(key.as_str()) {
            self.same_file_fail_streak = self.same_file_fail_streak.saturating_add(1);
        } else {
            self.last_failed_file_key = Some(key);
            self.same_file_fail_streak = 1;
        }
    }

    fn push_sig(&mut self, sig: String) {
        self.recent_signatures.push(sig);
        if self.recent_signatures.len() > 16 {
            let drop_n = self.recent_signatures.len() - 16;
            self.recent_signatures.drain(0..drop_n);
        }
    }

    fn detect_tool_loop(&self) -> Option<String> {
        let len = self.recent_signatures.len();
        let rep = DEFAULT_STALL_TOOL_REPEAT as usize;
        if len >= rep {
            let tail = &self.recent_signatures[len - rep..];
            if tail.iter().all(|s| s == &tail[0]) {
                let sample: String = tail[0].chars().take(80).collect();
                return Some(format!("连续 {} 次重复执行相同调用（{}）", rep, sample));
            }
        }
        let pp_len = DEFAULT_STALL_PINGPONG_CYCLES * 2;
        if len >= pp_len {
            let tail = &self.recent_signatures[len - pp_len..];
            let (a, b) = (&tail[0], &tail[1]);
            if a != b && tail.chunks_exact(2).all(|pair| &pair[0] == a && &pair[1] == b) {
                let sa: String = a.chars().take(48).collect();
                let sb: String = b.chars().take(48).collect();
                return Some(format!(
                    "连续 {} 轮在两个调用间来回打转（{} ⇄ {}）",
                    DEFAULT_STALL_PINGPONG_CYCLES, sa, sb
                ));
            }
        }
        None
    }
}

/// 归一化工具/命令签名（折叠连续空白、限制长度，便于识别重复打转）。
fn normalize_signature_token(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(120)
        .collect()
}

/// 归一化报错特征：优先抓取含错误关键词的行，抹除数字/行号/时间戳后做稳定比对。
pub fn normalize_error_signature(raw: &str, fallback: &str) -> String {
    let lines: Vec<&str> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let prioritized: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| {
            let low = l.to_ascii_lowercase();
            low.contains("error")
                || low.contains("failed")
                || low.contains("fail ")
                || low.contains("panic")
                || low.contains("exception")
                || low.contains("cannot ")
                || low.contains("not found")
                || low.contains("undefined")
                || low.contains("no such file")
                || low.contains("denied")
        })
        .take(3)
        .collect();
    let chosen: Vec<&str> = if !prioritized.is_empty() {
        prioritized
    } else {
        lines.iter().rev().take(2).copied().collect()
    };
    let joined = chosen.join(" | ");
    let normalized = strip_volatile_numbers(&joined);
    if normalized.is_empty() {
        strip_volatile_numbers(fallback)
    } else {
        normalized
    }
}

fn strip_volatile_numbers(s: &str) -> String {
    let mut out = String::with_capacity(s.len().min(160));
    let mut in_num = false;
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_ascii_digit() {
            if !in_num {
                out.push('#');
                in_num = true;
                prev_space = false;
            }
            continue;
        }
        in_num = false;
        if ch.is_whitespace() {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
            continue;
        }
        prev_space = false;
        out.push(ch.to_ascii_lowercase());
        if out.len() >= 160 {
            break;
        }
    }
    out.trim().to_string()
}

/// 模型策略（先只降推理强度，不换小模型）：
/// - 始终不替换 `model`，仅决定本回合应传的推理强度 `effort`；
/// - 优先级：本轮显式指定 > 同会话锁定首轮生效强度（切只读/执行不改档，保 Prompt Cache 与 Claude 长驻进程）
///   > 首轮/新上下文只读分析默认降为 `low` > 配置默认强度 > 新任务默认 `medium`；
/// - 若模型支持列表明确为空（如 Antigravity 不支持独立 effort 参数），返回 `None`。
pub fn resolve_turn_effort(
    explicit_override: Option<&str>,
    configured_default: Option<&str>,
    session_effort: Option<&str>,
    read_only: bool,
    _was_prev_read_only: bool,
    is_fresh_or_first: bool,
    supported_efforts: Option<&[String]>,
) -> Option<String> {
    let clean = |v: Option<&str>| v.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);

    // 若明确知道该模型不支持 effort 参数，直接返回 None
    if let Some(sup) = supported_efforts
        && sup.is_empty()
    {
        return None;
    }

    // 1. 用户本轮显式选择了强度：完全尊重
    if let Some(ov) = clean(explicit_override) {
        return pick_supported_effort(&ov, supported_efforts).or(Some(ov));
    }

    // 2. P0 缓存保护：同一会话内锁定首轮已生效 effort（无论只读↔执行切换，均不自动改档，
    //    避免触发 Claude 进程重启或打碎推理/前缀缓存；仅用户显式切换或开启新上下文时重算）
    if !is_fresh_or_first
        && let Some(prev) = clean(session_effort)
    {
        return pick_supported_effort(&prev, supported_efforts).or(Some(prev));
    }

    // 3. 首轮 / 新上下文的只读分析阶段：默认降推理强度到 low（不换小模型）
    if read_only {
        return pick_supported_effort("low", supported_efforts);
    }

    // 4. 用户在 Agent / 全局设置里明确配置了默认强度：执行阶段遵循该配置
    if let Some(cfg) = clean(configured_default) {
        return pick_supported_effort(&cfg, supported_efforts).or(Some(cfg));
    }

    // 5. 未配置默认强度的新任务 / 执行阶段：默认使用 medium（不沿用 CLI 全局 high/xhigh）
    pick_supported_effort("medium", supported_efforts)
}

fn pick_supported_effort(desired: &str, supported: Option<&[String]>) -> Option<String> {
    let Some(list) = supported else {
        return Some(desired.to_string());
    };
    if list.is_empty() {
        return None;
    }
    if let Some(hit) = list.iter().find(|e| e.eq_ignore_ascii_case(desired)) {
        return Some(hit.clone());
    }
    let fallbacks: &[&str] = match desired {
        "low" => &["low", "minimal", "medium", "high"],
        "medium" => &["medium", "low", "high"],
        "high" => &["high", "medium", "low"],
        _ => &["medium", "low", "high"],
    };
    for fb in fallbacks {
        if let Some(hit) = list.iter().find(|e| e.eq_ignore_ascii_case(fb)) {
            return Some(hit.clone());
        }
    }
    list.first().cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_call_limits_trigger_wrap_up_at_25_and_stop_at_40() {
        let mut g = TurnGuardState::new(true, GuardrailConfig::default());
        let mut wrap_at = None;
        let mut stop_at = None;
        for i in 1..=45 {
            let acts = g.observe(ToolObservation::ToolCall {
                name: "read_file".into(),
                target: format!("src/file_{i}.rs"),
                is_error: false,
                error_excerpt: String::new(),
            });
            for a in acts {
                match a {
                    GuardrailAction::ReadOnlyWrapUp { tool_calls, limit } => {
                        assert!(wrap_at.is_none(), "软上限只应触发一次");
                        assert_eq!((tool_calls, limit), (25, 25));
                        wrap_at = Some(i);
                    }
                    GuardrailAction::ReadOnlyHardStop { tool_calls, limit } => {
                        assert!(stop_at.is_none(), "硬上限只应触发一次");
                        assert_eq!((tool_calls, limit), (40, 40));
                        stop_at = Some(i);
                    }
                    other => panic!("非预期动作：{other:?}"),
                }
            }
        }
        assert_eq!(wrap_at, Some(25));
        assert_eq!(stop_at, Some(40));
    }

    #[test]
    fn write_mode_does_not_trigger_readonly_call_limit() {
        let mut g = TurnGuardState::new(false, GuardrailConfig::default());
        for i in 1..=50 {
            let acts = g.observe(ToolObservation::ToolCall {
                name: "read_file".into(),
                target: format!("src/file_{i}.rs"),
                is_error: false,
                error_excerpt: String::new(),
            });
            assert!(acts.is_empty(), "执行阶段不应触发只读调用次数限制");
        }
    }

    #[test]
    fn stall_detects_same_error_even_with_interleaved_reads() {
        let mut g = TurnGuardState::new(false, GuardrailConfig::default());
        for round in 1..=3 {
            // 穿插不同的只读工具，不应重置失败计数
            let r = g.observe(ToolObservation::ToolCall {
                name: "read_file".into(),
                target: format!("src/mod_{round}.rs"),
                is_error: false,
                error_excerpt: String::new(),
            });
            assert!(r.is_empty());

            let acts = g.observe(ToolObservation::Command {
                command: format!("cargo test --test case_{round}"),
                exit_code: Some(101),
                output_excerpt: format!("error[E0308]: mismatched types at src/lib.rs:{}:12", 10 + round),
            });
            if round < 3 {
                assert!(acts.is_empty());
            } else {
                assert!(matches!(acts.as_slice(), [GuardrailAction::StallPause { kind: StallKind::SameError, .. }]));
            }
        }
    }

    #[test]
    fn stall_detects_same_file_edit_fail_loop_and_resets_on_success() {
        let mut g = TurnGuardState::new(false, GuardrailConfig::default());
        // 连续 2 轮改同一文件失败，然后第 3 轮成功 -> 不应触发
        for round in 1..=2 {
            assert!(g.observe(ToolObservation::FileChange { paths: vec!["src/auth.rs".into()] }).is_empty());
            assert!(g.observe(ToolObservation::Command {
                command: "cargo test".into(),
                exit_code: Some(1),
                output_excerpt: format!("error: assertion failed round {round} distinct_{round}"),
            }).is_empty());
        }
        assert!(g.observe(ToolObservation::FileChange { paths: vec!["src/auth.rs".into()] }).is_empty());
        assert!(g.observe(ToolObservation::Command {
            command: "cargo test".into(),
            exit_code: Some(0),
            output_excerpt: "ok".into(),
        }).is_empty());

        // 再连续 3 轮改同一文件并报不同错 -> 命中 SameFileLoop
        for round in 1..=3 {
            assert!(g.observe(ToolObservation::FileChange { paths: vec!["src/pay.rs".into()] }).is_empty());
            let acts = g.observe(ToolObservation::Command {
                command: format!("cargo check --bin b{round}"),
                exit_code: Some(1),
                output_excerpt: format!("error: case_{}", ["alpha", "beta", "gamma"][round - 1]),
            });
            if round < 3 {
                assert!(acts.is_empty());
            } else {
                assert!(matches!(acts.as_slice(), [GuardrailAction::StallPause { kind: StallKind::SameFileLoop, .. }]));
            }
        }
    }

    #[test]
    fn stall_detects_repeated_and_pingpong_tool_loops() {
        // 连续 4 次相同调用
        let mut g1 = TurnGuardState::new(false, GuardrailConfig::default());
        for i in 1..=4 {
            let acts = g1.observe(ToolObservation::ToolCall {
                name: "rg".into(),
                target: "login src/".into(),
                is_error: false,
                error_excerpt: String::new(),
            });
            if i < 4 {
                assert!(acts.is_empty());
            } else {
                assert!(matches!(acts.as_slice(), [GuardrailAction::StallPause { kind: StallKind::ToolLoop, .. }]));
            }
        }

        // A-B-A-B-A-B 乒乓打转 3 轮
        let mut g2 = TurnGuardState::new(false, GuardrailConfig::default());
        let mut hit = false;
        for i in 0..6 {
            let acts = g2.observe(ToolObservation::ToolCall {
                name: "read_file".into(),
                target: if i % 2 == 0 { "a.rs".into() } else { "b.rs".into() },
                is_error: false,
                error_excerpt: String::new(),
            });
            if acts.iter().any(|a| matches!(a, GuardrailAction::StallPause { kind: StallKind::ToolLoop, .. })) {
                hit = true;
            }
        }
        assert!(hit);
    }

    #[test]
    fn effort_policy_lowers_effort_without_swapping_model_and_preserves_cache() {
        let sup: Vec<String> = ["low", "medium", "high"].iter().map(|s| s.to_string()).collect();

        // 只读分析默认降为 low（即使全局配置了 high）
        assert_eq!(
            resolve_turn_effort(None, Some("high"), None, true, false, true, Some(&sup)).as_deref(),
            Some("low")
        );
        // 用户本轮显式选了 high：尊重用户选择
        assert_eq!(
            resolve_turn_effort(Some("high"), None, None, true, false, true, Some(&sup)).as_deref(),
            Some("high")
        );
        // 新任务普通执行未配置默认强度：默认 medium
        assert_eq!(
            resolve_turn_effort(None, None, None, false, false, true, Some(&sup)).as_deref(),
            Some("medium")
        );
        // 同会话追问：沿用上次会话强度（不中途改动破坏缓存）
        assert_eq!(
            resolve_turn_effort(None, Some("medium"), Some("high"), false, false, false, Some(&sup)).as_deref(),
            Some("high")
        );
        // P0：从只读分析（low）切回正式执行时，同会话锁定首轮 effort，保住前缀缓存与 Claude 长驻进程
        assert_eq!(
            resolve_turn_effort(None, None, Some("low"), false, true, false, Some(&sup)).as_deref(),
            Some("low")
        );
        assert_eq!(
            resolve_turn_effort(None, Some("high"), Some("low"), false, true, false, Some(&sup)).as_deref(),
            Some("low")
        );
        // 同会话内从执行（medium）切到只读分析，同样锁定首轮 effort 不自动降档
        assert_eq!(
            resolve_turn_effort(None, None, Some("medium"), true, false, false, Some(&sup)).as_deref(),
            Some("medium")
        );
        // 用户显式手动改档时覆盖锁定值
        assert_eq!(
            resolve_turn_effort(Some("high"), None, Some("low"), false, true, false, Some(&sup)).as_deref(),
            Some("high")
        );
        // 开启新上下文（is_fresh_or_first=true）时重新按阶段与配置决定 effort
        assert_eq!(
            resolve_turn_effort(None, Some("high"), Some("low"), false, true, true, Some(&sup)).as_deref(),
            Some("high")
        );
        // 不支持 effort 参数的模型（空列表）：返回 None
        assert_eq!(resolve_turn_effort(None, None, None, true, false, true, Some(&[])), None);
    }
}
