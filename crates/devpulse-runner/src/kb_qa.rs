//! 项目知识库问答（多 Agent 只读流式执行）。
//!
//! - 自动探测本机可用 CLI Agent（Codex / Claude Code / OpenCode / Gemini CLI），完全复用本机官方登录，不读不存任何凭据；
//! - 每次问答自动调用 `knowledge::retrieve_for_qa` 拼装知识库检索上下文与目录清单；
//! - `codex` 复用 `Engine` 共享 `codex app-server`（只读沙箱 `read-only` + `approvalPolicy: never` + `ephemeral: true`）；
//! - `claude` / `opencode` / `gemini` 通过受控异步子进程逐行解析流式 JSON 输出并实时推送 `KbQaEvent::Delta`，支持随时停止。

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex};

use devpulse_core::ids;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::sync::oneshot;

use crate::agents::{self, DriverKind, acp, stream_cli};
use crate::usage::CliUsage;
use devpulse_core::model::TurnUsage;
use devpulse_core::store::usage::{AuxUsage, UsageEvidence};
use crate::codex;
use crate::engine::{Engine, RuntimeMode};
use crate::env::{apply_agent_proxy_env_tokio, find_tool, home_dir, quiet_tokio, tool_path};
use crate::knowledge;

pub const QA_SYSTEM_PROMPT: &str = "\
你是 DevPulse 的项目知识库问答助手。请基于附带的项目知识库检索上下文与项目仓库事实回答用户问题。\n\
要求：\n\
1. 严格只读：不得修改、创建或删除项目中的任何文件，也不得执行有副作用的命令。\n\
2. 优先依据附带的知识库条目作答；若知识库未覆盖细节或条目标注「需复核」，请只读查阅仓库对应文件核实后再回答。\n\
3. 回答结构清晰、使用 Markdown 排版，并用反引号标明引用的文档或代码路径（如 `docs/overview.md`、`src/main.rs`）。\n\
4. 遇到未在知识库和代码中找到的信息，请如实说明，不要臆造。";

#[derive(Debug, Clone, Serialize)]
pub struct QaAgentInfo {
    /// `codex` / `claude` / `opencode` / `gemini`
    pub id: String,
    pub name: String,
    pub available: bool,
    pub binary_path: Option<String>,
    pub detail: String,
    pub supports_model: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QaHistoryTurn {
    pub question: String,
    pub answer: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct QaUsage {
    pub calls: i64,
    pub input: i64,
    pub cached: i64,
    pub output: i64,
    pub reasoning: i64,
    pub total: i64,
    #[serde(default)]
    pub cache_write: Option<i64>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(skip)]
    pub evidence: UsageEvidence,
}

/// 只读调用的来由，决定用量记到台账的哪个用途与归属下。
#[derive(Debug, Clone, Default)]
pub struct AuxOrigin {
    /// `kb_qa` / `side_chat` / `drift_audit` / `other`
    pub purpose: &'static str,
    pub project_id: Option<String>,
    pub task_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct KbQaRequest {
    pub origin: AuxOrigin,
    pub project_name: String,
    /// Agent 只读工作目录（已克隆时为本机仓库根；未克隆团队项目时为本地共享知识库镜像目录）
    pub project_root: PathBuf,
    /// 本机 Git 仓库根路径（未克隆时为 `None`，此时仅检索 `overlays` 共享镜像）
    pub local_root: Option<PathBuf>,
    /// 团队公共层 / 项目共享镜像 / 跨授权项目契约叠加层
    pub overlays: Vec<knowledge::KbOverlay>,
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub question: String,
    pub focus_path: Option<String>,
    /// 用户发送前编辑后的最终附带文档路径清单；`None` 表示自动检索，`Some(vec![])` 表示不附带任何文档正文。
    pub selected_paths: Option<Vec<String>>,
    /// 用户手动勾选添加的文档路径（用于标注来源为 `manual`）。
    pub manual_paths: Vec<String>,
    pub history: Vec<QaHistoryTurn>,
    /// 同话题追问复用 Codex `threadId`（INJ-04：避免重复发送附文与历史记录）。
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentConnectivityResult {
    pub ok: bool,
    pub agent_id: String,
    pub agent_name: String,
    pub model: Option<String>,
    pub elapsed_ms: u64,
    pub timed_out: bool,
    pub reply_preview: Option<String>,
    /// `live_turn`（真实只读对话回执）或 `rpc_handshake`（协议握手回执）
    pub mode: String,
    pub summary: String,
    pub error: Option<String>,
    pub fix_hint: Option<String>,
    /// `install` | `login` | `repair_codex_config` | `open_agents` | `retry`
    pub fix_action: Option<String>,
    pub checked_at: i64,
}

/// 将 5 秒 AI 连通实测的失败原因分类为结构化修复建议。
pub fn classify_connectivity_error(agent_id: &str, raw: &str) -> (String, Option<String>) {
    let low = raw.to_ascii_lowercase();
    if low.contains("config.toml")
        || low.contains("invalid type: string")
        || low.contains("invalid type: map")
        || low.contains("expected a boolean")
        || low.contains("expected boolean")
        || low.contains("bootstrap configuration")
        || low.contains("toml")
    {
        return (
            "检测到 ~/.codex/config.toml 开关配置类型异常，下方已定位报错行与具体开关，请直接选择「设为 true」或「设为 false」自动备份修复并重测。".into(),
            Some("repair_codex_config".into()),
        );
    }
    if low.contains("未检测到")
        || low.contains("not found")
        || low.contains("enoent")
        || low.contains("未在 path")
    {
        return (
            format!("本机尚未安装 {agent_id} CLI，请先安装后再重试。"),
            Some("install".into()),
        );
    }
    if low.contains("not logged in")
        || low.contains("not authenticated")
        || low.contains("未登录")
        || low.contains("auth_required")
        || low.contains("unauthorized")
        || low.contains("401")
        || low.contains("login")
    {
        return (
            format!("{agent_id} 登录已失效或尚未登录，请在终端重新登录后复测。"),
            Some("login".into()),
        );
    }
    if low.contains("timeout")
        || low.contains("timed out")
        || low.contains("超时")
        || low.contains("dns")
        || low.contains("connect")
        || low.contains("network")
    {
        return (
            "请求超时或网络受阻，请检查代理/网络连接，或切换响应更快的模型后重试。".into(),
            Some("retry".into()),
        );
    }
    (
        "请检查 Agent 配置、可用模型与本机网络后重试。".into(),
        Some("open_agents".into()),
    )
}

#[derive(Debug, Clone)]
pub struct CustomPromptRequest {
    pub origin: AuxOrigin,
    pub project_root: PathBuf,
    pub agent: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub system_prompt: String,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct KbQaStartResult {
    pub qa_id: String,
    pub agent: String,
    pub model: Option<String>,
    pub citations: Vec<knowledge::QaCitation>,
    pub total_entries: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum KbQaEvent {
    Started {
        qa_id: String,
        agent: String,
        model: Option<String>,
        citations: Vec<knowledge::QaCitation>,
        total_entries: usize,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thread_id: Option<String>,
    },
    Status {
        qa_id: String,
        text: String,
    },
    Delta {
        qa_id: String,
        /// `agent`（正文回复）或 `reasoning`（思考摘要）
        kind: String,
        delta: String,
    },
    Done {
        qa_id: String,
        /// `completed` / `interrupted` / `failed`
        status: String,
        error: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<QaUsage>,
    },
}

pub type QaEmit = Arc<dyn Fn(KbQaEvent) + Send + Sync>;

fn locate_cli(env_var: &str, name: &str, extra_home_rel: &[&str]) -> Option<PathBuf> {
    if let Some(p) = std::env::var_os(env_var).map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    if let Some(p) = find_tool(name) {
        return Some(p);
    }
    if let Some(h) = home_dir() {
        for rel in extra_home_rel {
            let cand = h.join(rel);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// 探测本机可用的问答 Agent（仅检查二进制路径，不读取任何凭据）。
pub fn discover_agents() -> Vec<QaAgentInfo> {
    let codex_bin = codex::locate().map(|b| b.path);
    let claude_bin = locate_cli("DEVPULSE_CLAUDE_BIN", "claude", &[".local/bin/claude", ".claude/local/claude"]);
    let opencode_bin = locate_cli("DEVPULSE_OPENCODE_BIN", "opencode", &[".local/bin/opencode", ".opencode/bin/opencode"]);
    let gemini_bin = locate_cli("DEVPULSE_GEMINI_BIN", "gemini", &[".local/bin/gemini"]);

    let fmt_path = |p: &Option<PathBuf>| p.as_ref().map(|x| crate::storage::display_path(x));
    vec![
        QaAgentInfo {
            id: "codex".into(),
            name: "Codex".into(),
            available: codex_bin.is_some(),
            binary_path: fmt_path(&codex_bin),
            detail: if codex_bin.is_some() {
                "复用本机 Codex 登录（只读沙箱，支持选模型与推理强度）".into()
            } else {
                "未检测到 codex 命令（npm i -g @openai/codex）".into()
            },
            supports_model: true,
        },
        QaAgentInfo {
            id: "claude".into(),
            name: "Claude Code".into(),
            available: claude_bin.is_some(),
            binary_path: fmt_path(&claude_bin),
            detail: if claude_bin.is_some() {
                "复用本机 Claude Code 登录（只读工具 + 流式输出）".into()
            } else {
                "未检测到 claude 命令".into()
            },
            supports_model: false,
        },
        QaAgentInfo {
            id: "opencode".into(),
            name: "OpenCode".into(),
            available: opencode_bin.is_some(),
            binary_path: fmt_path(&opencode_bin),
            detail: if opencode_bin.is_some() {
                "复用本机 OpenCode CLI（JSON 流式输出）".into()
            } else {
                "未检测到 opencode 命令".into()
            },
            supports_model: false,
        },
        QaAgentInfo {
            id: "gemini".into(),
            name: "Gemini CLI".into(),
            available: gemini_bin.is_some(),
            binary_path: fmt_path(&gemini_bin),
            detail: if gemini_bin.is_some() {
                "复用本机 Gemini CLI（stream-json 流式输出）".into()
            } else {
                "未检测到 gemini 命令".into()
            },
            supports_model: false,
        },
    ]
}

/// 组装发送给 Agent 的问答提示词（P1 缓存友好顺序：系统提示/项目头 → 静态字典序目录 → 动态检索节选 → 历史追问 → 用户问题最末）。
pub fn build_qa_prompt(project_name: &str, question: &str, ctx: &knowledge::QaContext, history: &[QaHistoryTurn], include_system: bool) -> String {
    build_qa_prompt_with_repo_mode(project_name, question, ctx, history, include_system, false)
}

pub fn build_qa_prompt_with_repo_mode(
    project_name: &str,
    question: &str,
    ctx: &knowledge::QaContext,
    history: &[QaHistoryTurn],
    include_system: bool,
    repo_free: bool,
) -> String {
    let mut out = String::new();
    if include_system {
        out.push_str(QA_SYSTEM_PROMPT);
        out.push_str("\n\n---\n\n");
    }
    out.push_str(&format!("当前项目：{project_name}\n\n"));
    if repo_free {
        out.push_str(&format!(
            "注：当前项目「{project_name}」为免仓库模式（未绑定本地 Git 代码目录），请基于共享知识库、飞书文档与 Apifox 接口摘要作答与粗定位，不要假装读取或编造本地源码路径。\n\n"
        ));
    }
    if !ctx.context_markdown.trim().is_empty() {
        out.push_str(ctx.context_markdown.trim());
        out.push_str("\n\n");
    } else {
        out.push_str("（当前项目暂未建立 `docs/` 或 `.ai/` 知识库条目，请直接只读查阅项目仓库文件作答。）\n\n");
    }

    let recent: Vec<&QaHistoryTurn> = history
        .iter()
        .filter(|h| !h.question.trim().is_empty() && !h.answer.trim().is_empty())
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if !recent.is_empty() {
        out.push_str("## 最近问答记录（供理解追问上下文）\n");
        for (idx, turn) in recent.iter().enumerate() {
            let q: String = turn.question.trim().chars().take(300).collect();
            let a: String = turn.answer.trim().chars().take(1200).collect();
            out.push_str(&format!("Q{}: {q}\nA{}: {a}\n\n", idx + 1, idx + 1));
        }
    }

    out.push_str("## 用户问题\n");
    out.push_str(question.trim());
    out.push('\n');
    out
}

enum ActiveQa {
    Codex { thread_id: String },
    Process { cancel: oneshot::Sender<()> },
}

pub struct KbQaService {
    engine: Arc<Engine>,
    active: Arc<Mutex<HashMap<String, ActiveQa>>>,
}

impl KbQaService {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine, active: Arc::new(Mutex::new(HashMap::new())) }
    }

    /// 结束时清理活跃集合，并把用量记入台账；所有只读调用都经由此处。
    fn wrap_emit(&self, qa_id: &str, agent: &str, origin: AuxOrigin, emit: QaEmit) -> QaEmit {
        let (active, engine) = (self.active.clone(), self.engine.clone());
        let (id, agent, started_at) = (qa_id.to_string(), agent.to_string(), ids::now_ms());
        Arc::new(move |ev: KbQaEvent| {
            if let KbQaEvent::Done { status, usage, .. } = &ev {
                let _ = active.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                if let Some(u) = usage {
                    engine.record_aux_usage(&AuxUsage {
                        purpose: origin.purpose.into(),
                        project_id: origin.project_id.clone(),
                        task_id: origin.task_id.clone(),
                        engine: agent.clone(),
                        status: status.clone(),
                        started_at,
                        ended_at: ids::now_ms(),
                        usage: TurnUsage {
                            model: u.model.clone(),
                            effort: u.effort.clone(),
                            input: u.input,
                            cached: u.cached,
                            cache_write: u.cache_write,
                            output: u.output,
                            reasoning: u.reasoning,
                            total: u.total,
                            calls: u.calls,
                            ..Default::default()
                        },
                        evidence: u.evidence,
                    });
                }
            }
            emit(ev);
        })
    }

    pub async fn start(&self, req: KbQaRequest, emit: QaEmit) -> Result<KbQaStartResult, String> {
        let question = req.question.trim().to_string();
        if question.is_empty() {
            return Err("请输入想查询的问题".into());
        }
        if !req.project_root.is_dir() {
            return Err(format!("项目目录不存在：{}", req.project_root.display()));
        }
        let agent = req.agent.trim().to_lowercase();
        if agent.is_empty() {
            return Err("请先选择已就绪的 Agent 后再提问".into());
        }
        if !matches!(agent.as_str(), "codex" | "claude" | "opencode" | "gemini") {
            return Err(format!("不支持的 Agent：{agent}"));
        }

        let local_for_kb = req.local_root.clone();
        let overlays_for_kb = req.overlays.clone();
        let q_for_kb = question.clone();
        let focus_for_kb = req.focus_path.clone();
        let selected_for_kb = req.selected_paths.clone();
        let manual_for_kb = req.manual_paths.clone();
        // INJ-04：Tier-A 本地问答附文收紧至 4,500 字（Top-3），Tier-B / 免仓库放宽至 7,500 字
        let tier = if req.local_root.is_none() {
            crate::agents::ExplorerTier::RepoFree
        } else {
            crate::agents::default_explorer_tier(&agent)
        };
        let char_budget = match tier {
            crate::agents::ExplorerTier::NativeExplorer => knowledge::QA_TOTAL_BUDGET,
            crate::agents::ExplorerTier::GuidedExplorer | crate::agents::ExplorerTier::RepoFree => {
                knowledge::QA_TOTAL_BUDGET_GUIDED
            }
        };
        let ctx = tokio::task::spawn_blocking(move || match selected_for_kb {
            Some(paths) => knowledge::retrieve_for_qa_selected_with_overlays_budgeted(
                local_for_kb.as_deref(),
                &overlays_for_kb,
                &paths,
                focus_for_kb.as_deref(),
                &manual_for_kb,
                &q_for_kb,
                char_budget,
            ),
            None => knowledge::retrieve_for_qa_with_overlays_budgeted(
                local_for_kb.as_deref(),
                &overlays_for_kb,
                &q_for_kb,
                focus_for_kb.as_deref(),
                knowledge::QA_AUTO_ATTACH_LIMIT,
                char_budget,
            ),
        })
        .await
        .map_err(|e| format!("检索知识库失败：{e}"))?;

        let qa_id = ids::new_id();
        let model = req.model.filter(|m| !m.trim().is_empty());
        let effort = req.effort.filter(|e| !e.trim().is_empty());

        let mut result = KbQaStartResult {
            qa_id: qa_id.clone(),
            agent: agent.clone(),
            model: model.clone(),
            citations: ctx.citations.clone(),
            total_entries: ctx.total_entries,
            thread_id: None,
        };

        let wrapped_emit = self.wrap_emit(&qa_id, &agent, req.origin.clone(), emit);

        if agent == "codex" {
            let full_prompt = build_qa_prompt_with_repo_mode(
                &req.project_name,
                &question,
                &ctx,
                &req.history,
                false,
                req.local_root.is_none(),
            );
            // INJ-04：同话题追问优先复用既有 Codex threadId，避免重复发送附文与历史记录
            let can_reuse_thread = req
                .thread_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .filter(|_| !req.history.is_empty() && req.selected_paths.is_none())
                .map(str::to_string);
            let followup_prompt = format!("## 追问\n{}\n", question.trim());

            wrapped_emit(KbQaEvent::Status { qa_id: qa_id.clone(), text: "正在连接 Codex 只读会话…".into() });
            let started_tid = if let Some(reuse_tid) = can_reuse_thread {
                match self
                    .engine
                    .continue_kb_qa(
                        qa_id.clone(),
                        &reuse_tid,
                        &followup_prompt,
                        model.clone(),
                        effort.clone(),
                        wrapped_emit.clone(),
                    )
                    .await
                {
                    Ok(tid) => Ok(tid),
                    Err(_) => {
                        self.engine
                            .start_kb_qa(
                                qa_id.clone(),
                                &req.project_root,
                                QA_SYSTEM_PROMPT,
                                &full_prompt,
                                model.clone(),
                                effort.clone(),
                                wrapped_emit.clone(),
                            )
                            .await
                    }
                }
            } else {
                self.engine
                    .start_kb_qa(
                        qa_id.clone(),
                        &req.project_root,
                        QA_SYSTEM_PROMPT,
                        &full_prompt,
                        model.clone(),
                        effort.clone(),
                        wrapped_emit.clone(),
                    )
                    .await
            };
            match started_tid {
                Ok(thread_id) => {
                    result.thread_id = Some(thread_id.clone());
                    wrapped_emit(KbQaEvent::Started {
                        qa_id: qa_id.clone(),
                        agent: agent.clone(),
                        model: model.clone(),
                        citations: ctx.citations.clone(),
                        total_entries: ctx.total_entries,
                        thread_id: Some(thread_id.clone()),
                    });
                    self.active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(qa_id, ActiveQa::Codex { thread_id });
                    Ok(result)
                }
                Err(e) => {
                    let msg = e.to_string();
                    wrapped_emit(KbQaEvent::Done { qa_id, status: "failed".into(), error: Some(msg.clone()), usage: None });
                    Err(msg)
                }
            }
        } else {
            let bin = match agent.as_str() {
                "claude" => locate_cli("DEVPULSE_CLAUDE_BIN", "claude", &[".local/bin/claude", ".claude/local/claude"])
                    .ok_or_else(|| "未检测到 claude 命令，请先安装并登录 Claude Code".to_string())?,
                "opencode" => locate_cli("DEVPULSE_OPENCODE_BIN", "opencode", &[".local/bin/opencode", ".opencode/bin/opencode"])
                    .ok_or_else(|| "未检测到 opencode 命令，请先安装 OpenCode CLI".to_string())?,
                "gemini" => locate_cli("DEVPULSE_GEMINI_BIN", "gemini", &[".local/bin/gemini"])
                    .ok_or_else(|| "未检测到 gemini 命令，请先安装 Gemini CLI".to_string())?,
                _ => unreachable!(),
            };
            let include_system = agent != "claude";
            let prompt = build_qa_prompt_with_repo_mode(
                &req.project_name,
                &question,
                &ctx,
                &req.history,
                include_system,
                req.local_root.is_none(),
            );
            wrapped_emit(KbQaEvent::Started {
                qa_id: qa_id.clone(),
                agent: agent.clone(),
                model: None,
                citations: ctx.citations.clone(),
                total_entries: ctx.total_entries,
                thread_id: None,
            });
            let status_label = match agent.as_str() {
                "claude" => "正在启动 Claude Code（只读模式）…",
                "opencode" => "正在启动 OpenCode…",
                _ => "正在启动 Gemini CLI…",
            };
            wrapped_emit(KbQaEvent::Status { qa_id: qa_id.clone(), text: status_label.into() });

            let (cancel_tx, cancel_rx) = oneshot::channel();
            self.active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(qa_id.clone(), ActiveQa::Process { cancel: cancel_tx });

            let cwd = req.project_root;
            tokio::spawn(async move {
                run_cli_qa(qa_id, agent, bin, cwd, QA_SYSTEM_PROMPT.to_string(), prompt, cancel_rx, wrapped_emit).await;
            });
            Ok(result)
        }
    }

    /// 复用同一套本机只读多 Agent 流式引擎执行自定义提示词任务（如项目历史演进记录总结）。
    pub async fn start_custom(&self, req: CustomPromptRequest, emit: QaEmit) -> Result<String, String> {
        if !req.project_root.is_dir() {
            return Err(format!("项目目录不存在：{}", req.project_root.display()));
        }
        let agent = req.agent.trim().to_lowercase();
        if agent.is_empty() {
            return Err("请先选择已就绪的 Agent 后再执行".into());
        }
        if !matches!(agent.as_str(), "codex" | "claude" | "opencode" | "gemini") {
            return Err(format!("不支持的 Agent：{agent}"));
        }
        let qa_id = ids::new_id();
        let model = req.model.filter(|m| !m.trim().is_empty());
        let effort = req.effort.filter(|e| !e.trim().is_empty());

        let wrapped_emit = self.wrap_emit(&qa_id, &agent, req.origin.clone(), emit);

        wrapped_emit(KbQaEvent::Started {
            qa_id: qa_id.clone(),
            agent: agent.clone(),
            model: if agent == "codex" { model.clone() } else { None },
            citations: Vec::new(),
            total_entries: 0,
            thread_id: None,
        });

        if agent == "codex" {
            wrapped_emit(KbQaEvent::Status { qa_id: qa_id.clone(), text: "正在连接 Codex 只读会话…".into() });
            match self
                .engine
                .start_kb_qa(qa_id.clone(), &req.project_root, &req.system_prompt, &req.prompt, model, effort, wrapped_emit.clone())
                .await
            {
                Ok(thread_id) => {
                    self.active
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(qa_id.clone(), ActiveQa::Codex { thread_id });
                    Ok(qa_id)
                }
                Err(e) => {
                    let msg = e.to_string();
                    wrapped_emit(KbQaEvent::Done { qa_id: qa_id.clone(), status: "failed".into(), error: Some(msg.clone()), usage: None });
                    Err(msg)
                }
            }
        } else {
            let bin = match agent.as_str() {
                "claude" => locate_cli("DEVPULSE_CLAUDE_BIN", "claude", &[".local/bin/claude", ".claude/local/claude"])
                    .ok_or_else(|| "未检测到 claude 命令，请先安装并登录 Claude Code".to_string())?,
                "opencode" => locate_cli("DEVPULSE_OPENCODE_BIN", "opencode", &[".local/bin/opencode", ".opencode/bin/opencode"])
                    .ok_or_else(|| "未检测到 opencode 命令，请先安装 OpenCode CLI".to_string())?,
                "gemini" => locate_cli("DEVPULSE_GEMINI_BIN", "gemini", &[".local/bin/gemini"])
                    .ok_or_else(|| "未检测到 gemini 命令，请先安装 Gemini CLI".to_string())?,
                _ => unreachable!(),
            };
            let full_prompt = if agent == "claude" {
                req.prompt
            } else {
                format!("{}\n\n---\n\n{}", req.system_prompt, req.prompt)
            };
            let status_label = match agent.as_str() {
                "claude" => "正在启动 Claude Code（只读模式）…",
                "opencode" => "正在启动 OpenCode…",
                _ => "正在启动 Gemini CLI…",
            };
            wrapped_emit(KbQaEvent::Status { qa_id: qa_id.clone(), text: status_label.into() });
            let (cancel_tx, cancel_rx) = oneshot::channel();
            self.active
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(qa_id.clone(), ActiveQa::Process { cancel: cancel_tx });
            let id_out = qa_id.clone();
            let sys = req.system_prompt;
            let cwd = req.project_root;
            tokio::spawn(async move {
                run_cli_qa(qa_id, agent, bin, cwd, sys, full_prompt, cancel_rx, wrapped_emit).await;
            });
            Ok(id_out)
        }
    }

    pub async fn stop(&self, qa_id: &str) -> Result<(), String> {
        let entry = self.active.lock().unwrap_or_else(|e| e.into_inner()).remove(qa_id);
        match entry {
            Some(ActiveQa::Codex { thread_id }) => self.engine.stop_kb_qa(&thread_id).await.map_err(|e| e.to_string()),
            Some(ActiveQa::Process { cancel }) => {
                let _ = cancel.send(());
                Ok(())
            }
            None => Ok(()),
        }
    }

    pub async fn stop_all(&self) {
        let entries: Vec<ActiveQa> = self.active.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, v)| v).collect();
        for e in entries {
            match e {
                ActiveQa::Codex { thread_id } => {
                    let _ = self.engine.stop_kb_qa(&thread_id).await;
                }
                ActiveQa::Process { cancel } => {
                    let _ = cancel.send(());
                }
            }
        }
    }

    /// 5 秒 AI 连通实测：发送极短只读探针（不写任务表、不改文件），返回往返耗时与回执/修复指引。
    pub async fn connectivity_ping(
        &self,
        agent_id: &str,
        model: Option<String>,
        effort: Option<String>,
        timeout_ms: Option<u64>,
    ) -> AgentConnectivityResult {
        let started = std::time::Instant::now();
        let timeout_ms = timeout_ms.unwrap_or(5_000).clamp(2_000, 60_000);
        let agent = agent_id.trim().to_ascii_lowercase();
        if agent.is_empty() {
            return AgentConnectivityResult {
                ok: false,
                agent_id: String::new(),
                agent_name: "未选择 Agent".into(),
                model: model.filter(|m| !m.trim().is_empty()),
                elapsed_ms: 0,
                timed_out: false,
                reply_preview: None,
                mode: "none".into(),
                summary: "请先绑定并选择一个已就绪的 Agent".into(),
                error: Some("尚未选择或绑定任何 Agent，请先前往「设置 → Agent」启用并登录".into()),
                fix_hint: Some("请在「设置 → Agent」启用并登录至少一个已安装的 Agent 后再试。".into()),
                fix_action: Some("open_agents".into()),
                checked_at: ids::now_ms(),
            };
        }
        let agent_name = self
            .engine
            .agents_list()
            .into_iter()
            .find(|a| a.id == agent)
            .map(|a| a.name)
            .unwrap_or_else(|| agent.clone());
        let model_clean = model.filter(|m| !m.trim().is_empty());
        let effort_clean = effort.filter(|e| !e.trim().is_empty());

        let fail = |elapsed_ms: u64, timed_out: bool, err: String, mode: &str| {
            let (fix_hint, fix_action) = if timed_out {
                (
                    format!(
                        "{} 秒内未收到回复：可能是网络代理较慢、模型首次冷启动或账号需重新登录。可点击延长复测，或前往「Agent 设置」核对登录状态。",
                        timeout_ms / 1000
                    ),
                    Some("retry".to_string()),
                )
            } else {
                classify_connectivity_error(&agent, &err)
            };
            AgentConnectivityResult {
                ok: false,
                agent_id: agent.clone(),
                agent_name: agent_name.clone(),
                model: model_clean.clone(),
                elapsed_ms,
                timed_out,
                reply_preview: None,
                mode: mode.to_string(),
                summary: if timed_out {
                    format!("超过 {:.0} 秒未收到回复", timeout_ms as f64 / 1000.0)
                } else {
                    "AI 连通测试未通过".to_string()
                },
                error: Some(err),
                fix_hint: Some(fix_hint),
                fix_action,
                checked_at: ids::now_ms(),
            }
        };

        // 对 GrokStream 与全部 ACP 驱动（Antigravity / CodeBuddy / DeepSeek / Cursor / Copilot / 自定义 ACP 等）
        // 发起真实只读单轮模型连通实测（`mode: "live_turn"`），不再用本地进程 `rpc_handshake` 冒充模型连通。
        if !matches!(agent.as_str(), "codex" | "claude" | "opencode" | "gemini") {
            let cfg_opt = {
                let store = self.engine.store();
                let s = store.lock().unwrap_or_else(|e| e.into_inner());
                agents::resolve_config(&s, &agent)
            };
            if let Some(cfg) = cfg_opt {
                match cfg.driver {
                    DriverKind::GrokStream => {
                        return self
                            .connectivity_ping_grok(
                                &cfg,
                                &agent,
                                &agent_name,
                                model_clean,
                                effort_clean,
                                timeout_ms,
                                started,
                            )
                            .await;
                    }
                    DriverKind::Acp => {
                        return self
                            .connectivity_ping_acp(
                                &cfg,
                                &agent,
                                &agent_name,
                                model_clean,
                                timeout_ms,
                                started,
                            )
                            .await;
                    }
                    _ => {}
                }
            }
            // 仅当驱动非内置 live_turn 支持类型时，退回本地探活并如实标注 `rpc_handshake`
            let fut = self.engine.agent_probe(&agent);
            return match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), fut).await {
                Ok(Ok(p)) if p.ok => {
                    let elapsed = started.elapsed().as_millis() as u64;
                    AgentConnectivityResult {
                        ok: true,
                        agent_id: agent,
                        agent_name,
                        model: model_clean,
                        elapsed_ms: elapsed,
                        timed_out: false,
                        reply_preview: p.account_summary.or(p.protocol_info),
                        mode: "rpc_handshake".into(),
                        summary: format!("仅本地协议握手通过（{:.1}s · 未发模型请求）", elapsed as f64 / 1000.0),
                        error: None,
                        fix_hint: None,
                        fix_action: None,
                        checked_at: ids::now_ms(),
                    }
                }
                Ok(Ok(p)) => fail(
                    started.elapsed().as_millis() as u64,
                    false,
                    p.error.unwrap_or_else(|| format!("{} 未就绪", p.name)),
                    "rpc_handshake",
                ),
                Ok(Err(e)) => fail(started.elapsed().as_millis() as u64, false, e.to_string(), "rpc_handshake"),
                Err(_) => fail(started.elapsed().as_millis() as u64, true, "协议握手超时".into(), "rpc_handshake"),
            };
        }

        // 先快速校验 CLI 可执行文件存在
        if agent == "codex" {
            if codex::locate().is_none() {
                return fail(
                    started.elapsed().as_millis() as u64,
                    false,
                    "未检测到 codex 命令，请先安装并登录 Codex".into(),
                    "live_turn",
                );
            }
        } else {
            let bin = match agent.as_str() {
                "claude" => locate_cli("DEVPULSE_CLAUDE_BIN", "claude", &[".local/bin/claude", ".claude/local/claude"]),
                "opencode" => locate_cli("DEVPULSE_OPENCODE_BIN", "opencode", &[".local/bin/opencode", ".opencode/bin/opencode"]),
                "gemini" => locate_cli("DEVPULSE_GEMINI_BIN", "gemini", &[".local/bin/gemini"]),
                _ => None,
            };
            if bin.is_none() {
                return fail(
                    started.elapsed().as_millis() as u64,
                    false,
                    format!("未检测到 {agent} 命令，请先安装并登录 {agent_name}"),
                    "live_turn",
                );
            }
        }

        let buf = Arc::new(Mutex::new(String::new()));
        let (done_tx, done_rx) = oneshot::channel::<(String, Option<String>)>();
        let done_tx = Arc::new(Mutex::new(Some(done_tx)));
        let buf_cb = buf.clone();
        let done_cb = done_tx.clone();

        let emit: QaEmit = Arc::new(move |ev: KbQaEvent| match ev {
            KbQaEvent::Delta { kind, delta, .. } if kind == "agent" => {
                let mut g = buf_cb.lock().unwrap_or_else(|e| e.into_inner());
                if g.len() < 512 {
                    g.push_str(&delta);
                }
            }
            KbQaEvent::Done { status, error, .. } => {
                if let Some(tx) = done_cb.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = tx.send((status, error));
                }
            }
            _ => {}
        });

        let req = CustomPromptRequest {
            origin: AuxOrigin { purpose: "other", ..Default::default() },
            project_root: std::env::temp_dir(),
            agent: agent.clone(),
            model: model_clean.clone(),
            effort: effort_clean,
            system_prompt: "You are running a connectivity health check. Reply with only OK. Do not call tools or modify files.".into(),
            prompt: "Reply with exactly: OK".into(),
        };

        let qa_id = match self.start_custom(req, emit).await {
            Ok(id) => id,
            Err(e) => return fail(started.elapsed().as_millis() as u64, false, e, "live_turn"),
        };

        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), done_rx).await {
            Ok(Ok((status, _error))) if status == "completed" => {
                let elapsed = started.elapsed().as_millis() as u64;
                let preview = buf
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .trim()
                    .chars()
                    .take(80)
                    .collect::<String>();
                let preview = if preview.is_empty() {
                    Some("OK".to_string())
                } else {
                    Some(preview)
                };
                AgentConnectivityResult {
                    ok: true,
                    agent_id: agent,
                    agent_name,
                    model: model_clean,
                    elapsed_ms: elapsed,
                    timed_out: false,
                    reply_preview: preview,
                    mode: "live_turn".into(),
                    summary: format!("AI 连通正常（响应 {:.1}s）", elapsed as f64 / 1000.0),
                    error: None,
                    fix_hint: None,
                    fix_action: None,
                    checked_at: ids::now_ms(),
                }
            }
            Ok(Ok((_status, error))) => {
                let _ = self.stop(&qa_id).await;
                fail(
                    started.elapsed().as_millis() as u64,
                    false,
                    error.unwrap_or_else(|| "模型未能返回有效回复".into()),
                    "live_turn",
                )
            }
            Ok(Err(_)) => {
                let _ = self.stop(&qa_id).await;
                fail(started.elapsed().as_millis() as u64, false, "探测通道意外中断".into(), "live_turn")
            }
            Err(_) => {
                let _ = self.stop(&qa_id).await;
                let partial = buf
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .trim()
                    .chars()
                    .take(80)
                    .collect::<String>();
                if !partial.is_empty() {
                    let elapsed = started.elapsed().as_millis() as u64;
                    return AgentConnectivityResult {
                        ok: true,
                        agent_id: agent,
                        agent_name,
                        model: model_clean,
                        elapsed_ms: elapsed,
                        timed_out: false,
                        reply_preview: Some(partial),
                        mode: "live_turn".into(),
                        summary: format!("AI 已响应首包（{:.1}s）", elapsed as f64 / 1000.0),
                        error: None,
                        fix_hint: None,
                        fix_action: None,
                        checked_at: ids::now_ms(),
                    };
                }
                fail(
                    started.elapsed().as_millis() as u64,
                    true,
                    format!("{} 秒内未收到模型回复", timeout_ms / 1000),
                    "live_turn",
                )
            }
        }
    }

    async fn connectivity_ping_grok(
        &self,
        cfg: &agents::AgentConfig,
        agent: &str,
        agent_name: &str,
        model: Option<String>,
        effort: Option<String>,
        timeout_ms: u64,
        started: std::time::Instant,
    ) -> AgentConnectivityResult {
        let make_fail = |elapsed_ms: u64, timed_out: bool, err: String| {
            let (fix_hint, fix_action) = if timed_out {
                (
                    format!(
                        "{} 秒内未收到 Grok 模型回复：可点击「延长至 60 秒复测」，或检查代理与 `grok login` 状态。",
                        timeout_ms / 1000
                    ),
                    Some("retry".to_string()),
                )
            } else {
                classify_connectivity_error(agent, &err)
            };
            AgentConnectivityResult {
                ok: false,
                agent_id: agent.to_string(),
                agent_name: agent_name.to_string(),
                model: model.clone(),
                elapsed_ms,
                timed_out,
                reply_preview: None,
                mode: "live_turn".into(),
                summary: if timed_out {
                    format!("超过 {:.0} 秒未收到回复", timeout_ms as f64 / 1000.0)
                } else {
                    "AI 连通测试未通过".into()
                },
                error: Some(err),
                fix_hint: Some(fix_hint),
                fix_action,
                checked_at: ids::now_ms(),
            }
        };

        let Some(bin) = agents::locate_binary(cfg) else {
            return make_fail(
                started.elapsed().as_millis() as u64,
                false,
                format!("未检测到 {agent} 命令，请先安装并登录 {agent_name}"),
            );
        };
        let req = stream_cli::StreamCliRequest {
            driver: DriverKind::GrokStream,
            binary: bin,
            extra_args: cfg.effective_args(),
            cwd: std::env::temp_dir(),
            prompt: "Reply with exactly: OK".into(),
            system_append: Some(
                "You are running a connectivity health check. Reply with only OK. Do not call tools or modify files."
                    .into(),
            ),
            resume_session_id: None,
            model: model.clone(),
            effort,
            mode: RuntimeMode::Supervised,
            read_only: true,
            mcp_config_json: None,
            disabled_mcp_servers: Vec::new(),
            disabled_skills: Vec::new(),
            extra_env: agents::proxy::env_for(&cfg.id),
        };
        let buf = Arc::new(Mutex::new(String::new()));
        let buf_cb = buf.clone();
        let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
        let fut = stream_cli::run_turn(req, cancel_rx, move |ev| match ev {
            stream_cli::StreamCliEvent::Delta { kind, text, .. } if kind == "agent" => {
                let mut g = buf_cb.lock().unwrap_or_else(|e| e.into_inner());
                if g.len() < 512 {
                    g.push_str(&text);
                }
            }
            stream_cli::StreamCliEvent::AgentText(t) => {
                let mut g = buf_cb.lock().unwrap_or_else(|e| e.into_inner());
                if g.is_empty() {
                    g.push_str(&t.chars().take(512).collect::<String>());
                }
            }
            _ => {}
        });

        match tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), fut).await {
            Ok(outcome) if outcome.error.is_none() => {
                let elapsed = started.elapsed().as_millis() as u64;
                let preview = outcome
                    .final_text
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| s.chars().take(80).collect::<String>())
                    .or_else(|| {
                        let b = buf.lock().unwrap_or_else(|e| e.into_inner()).trim().to_string();
                        (!b.is_empty()).then(|| b.chars().take(80).collect())
                    })
                    .unwrap_or_else(|| "OK".into());
                AgentConnectivityResult {
                    ok: true,
                    agent_id: agent.to_string(),
                    agent_name: agent_name.to_string(),
                    model,
                    elapsed_ms: elapsed,
                    timed_out: false,
                    reply_preview: Some(preview),
                    mode: "live_turn".into(),
                    summary: format!("AI 连通正常（响应 {:.1}s）", elapsed as f64 / 1000.0),
                    error: None,
                    fix_hint: None,
                    fix_action: None,
                    checked_at: ids::now_ms(),
                }
            }
            Ok(outcome) => make_fail(
                started.elapsed().as_millis() as u64,
                false,
                outcome.error.unwrap_or_else(|| "Grok 模型未能返回有效回复".into()),
            ),
            Err(_) => {
                let _ = cancel_tx.send(());
                let partial = buf
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .trim()
                    .chars()
                    .take(80)
                    .collect::<String>();
                if !partial.is_empty() {
                    let elapsed = started.elapsed().as_millis() as u64;
                    return AgentConnectivityResult {
                        ok: true,
                        agent_id: agent.to_string(),
                        agent_name: agent_name.to_string(),
                        model,
                        elapsed_ms: elapsed,
                        timed_out: false,
                        reply_preview: Some(partial),
                        mode: "live_turn".into(),
                        summary: format!("AI 已响应首包（{:.1}s）", elapsed as f64 / 1000.0),
                        error: None,
                        fix_hint: None,
                        fix_action: None,
                        checked_at: ids::now_ms(),
                    };
                }
                make_fail(
                    started.elapsed().as_millis() as u64,
                    true,
                    format!("{} 秒内未收到模型回复", timeout_ms / 1000),
                )
            }
        }
    }

    async fn connectivity_ping_acp(
        &self,
        cfg: &agents::AgentConfig,
        agent: &str,
        agent_name: &str,
        model: Option<String>,
        timeout_ms: u64,
        started: std::time::Instant,
    ) -> AgentConnectivityResult {
        let make_fail = |elapsed_ms: u64, timed_out: bool, err: String| {
            let (fix_hint, fix_action) = if timed_out {
                (
                    format!(
                        "{} 秒内未收到 {} 模型回复：ACP 首次冷启动或网络较慢时可点击「延长至 60 秒复测」。",
                        timeout_ms / 1000,
                        agent_name
                    ),
                    Some("retry".to_string()),
                )
            } else {
                classify_connectivity_error(agent, &err)
            };
            AgentConnectivityResult {
                ok: false,
                agent_id: agent.to_string(),
                agent_name: agent_name.to_string(),
                model: model.clone(),
                elapsed_ms,
                timed_out,
                reply_preview: None,
                mode: "live_turn".into(),
                summary: if timed_out {
                    format!("超过 {:.0} 秒未收到回复", timeout_ms as f64 / 1000.0)
                } else {
                    "AI 连通测试未通过".into()
                },
                error: Some(err),
                fix_hint: Some(fix_hint),
                fix_action,
                checked_at: ids::now_ms(),
            }
        };

        let Some(bin) = agents::locate_binary(cfg) else {
            return make_fail(
                started.elapsed().as_millis() as u64,
                false,
                format!("未检测到 {agent} 命令，请先安装并登录 {agent_name}"),
            );
        };
        let args = cfg.effective_args();
        let cwd = std::env::temp_dir();
        let deadline = started + std::time::Duration::from_millis(timeout_ms);
        let rem = || deadline.saturating_duration_since(std::time::Instant::now());

        let (client, mut inbound_rx) = match acp::AcpClient::spawn_with_timeout(&bin, &args, Some(&cwd), &agents::proxy::env_for(&cfg.id), rem()).await {
            Ok(pair) => pair,
            Err(acp::AcpError::Timeout(_)) => {
                return make_fail(
                    started.elapsed().as_millis() as u64,
                    true,
                    format!("{} 秒内未完成 ACP 握手与模型响应", timeout_ms / 1000),
                );
            }
            Err(e) => {
                return make_fail(started.elapsed().as_millis() as u64, false, e.to_string());
            }
        };

        let buf = Arc::new(Mutex::new(String::new()));
        let buf_cb = buf.clone();
        let client_cb = client.clone();
        let drainer = tokio::spawn(async move {
            while let Some(ev) = inbound_rx.recv().await {
                match ev {
                    acp::AcpInbound::Notification { method, params } if method == "session/update" => {
                        let upd = params.get("update").unwrap_or(&Value::Null);
                        if upd.get("sessionUpdate").and_then(Value::as_str) == Some("agent_message_chunk")
                            && let Some(t) = upd.pointer("/content/text").and_then(Value::as_str)
                        {
                            let mut g = buf_cb.lock().unwrap_or_else(|e| e.into_inner());
                            if g.len() < 512 {
                                g.push_str(t);
                            }
                        }
                    }
                    acp::AcpInbound::Request { id, method, .. } => {
                        // 连通自检严格只读：拒绝一切权限请求
                        if method == "session/request_permission" {
                            let _ = client_cb
                                .respond(id, serde_json::json!({"outcome": {"outcome": "cancelled"}}))
                                .await;
                        } else {
                            let _ = client_cb
                                .respond_error(id, -32601, "connectivity check is read-only")
                                .await;
                        }
                    }
                    acp::AcpInbound::Fence(tx) => {
                        let _ = tx.send(());
                    }
                    acp::AcpInbound::Exited => break,
                    _ => {}
                }
            }
        });

        let sess_rem = rem();
        if sess_rem.is_zero() {
            client.shutdown().await;
            drainer.abort();
            return make_fail(
                started.elapsed().as_millis() as u64,
                true,
                format!("{} 秒内未收到模型回复", timeout_ms / 1000),
            );
        }
        let cwd_str = crate::storage::display_path(&cwd);
        let sess_val = match client
            .request_timeout(
                "session/new",
                serde_json::json!({"cwd": cwd_str, "mcpServers": []}),
                sess_rem,
            )
            .await
        {
            Ok(v) => v,
            Err(acp::AcpError::Timeout(_)) => {
                client.shutdown().await;
                drainer.abort();
                return make_fail(
                    started.elapsed().as_millis() as u64,
                    true,
                    format!("{} 秒内未完成 ACP 会话创建与模型响应", timeout_ms / 1000),
                );
            }
            Err(e) => {
                client.shutdown().await;
                drainer.abort();
                return make_fail(started.elapsed().as_millis() as u64, false, e.to_string());
            }
        };
        let Some(acp_sid) = sess_val
            .get("sessionId")
            .or_else(|| sess_val.get("session_id"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
        else {
            client.shutdown().await;
            drainer.abort();
            return make_fail(
                started.elapsed().as_millis() as u64,
                false,
                "ACP session/new 未返回 sessionId".into(),
            );
        };

        if let Some(ref m) = model {
            let m_rem = rem().min(std::time::Duration::from_secs(3));
            if !m_rem.is_zero() {
                let _ = client
                    .request_timeout(
                        "session/set_model",
                        serde_json::json!({"sessionId": acp_sid, "modelId": m}),
                        m_rem,
                    )
                    .await;
            }
        }

        let prompt_rem = rem();
        if prompt_rem.is_zero() {
            client.shutdown().await;
            drainer.abort();
            return make_fail(
                started.elapsed().as_millis() as u64,
                true,
                format!("{} 秒内未收到模型回复", timeout_ms / 1000),
            );
        }
        let prompt_res = client
            .request_timeout(
                "session/prompt",
                serde_json::json!({
                    "sessionId": acp_sid,
                    "prompt": [{
                        "type": "text",
                        "text": "You are running a connectivity health check. Reply with only OK. Do not call tools or modify files.\n\nReply with exactly: OK"
                    }]
                }),
                prompt_rem,
            )
            .await;

        match prompt_res {
            Ok(_) => {
                client.drain_inbound().await;
                client.shutdown().await;
                let _ = drainer.await;
                let elapsed = started.elapsed().as_millis() as u64;
                let preview = buf
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .trim()
                    .chars()
                    .take(80)
                    .collect::<String>();
                AgentConnectivityResult {
                    ok: true,
                    agent_id: agent.to_string(),
                    agent_name: agent_name.to_string(),
                    model,
                    elapsed_ms: elapsed,
                    timed_out: false,
                    reply_preview: Some(if preview.is_empty() { "OK".into() } else { preview }),
                    mode: "live_turn".into(),
                    summary: format!("AI 连通正常（响应 {:.1}s）", elapsed as f64 / 1000.0),
                    error: None,
                    fix_hint: None,
                    fix_action: None,
                    checked_at: ids::now_ms(),
                }
            }
            Err(acp::AcpError::Timeout(_)) => {
                let _ = client
                    .notify("session/cancel", serde_json::json!({"sessionId": acp_sid}))
                    .await;
                client.shutdown().await;
                drainer.abort();
                let partial = buf
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .trim()
                    .chars()
                    .take(80)
                    .collect::<String>();
                if !partial.is_empty() {
                    let elapsed = started.elapsed().as_millis() as u64;
                    return AgentConnectivityResult {
                        ok: true,
                        agent_id: agent.to_string(),
                        agent_name: agent_name.to_string(),
                        model,
                        elapsed_ms: elapsed,
                        timed_out: false,
                        reply_preview: Some(partial),
                        mode: "live_turn".into(),
                        summary: format!("AI 已响应首包（{:.1}s）", elapsed as f64 / 1000.0),
                        error: None,
                        fix_hint: None,
                        fix_action: None,
                        checked_at: ids::now_ms(),
                    };
                }
                make_fail(
                    started.elapsed().as_millis() as u64,
                    true,
                    format!("{} 秒内未收到模型回复", timeout_ms / 1000),
                )
            }
            Err(e) => {
                client.shutdown().await;
                drainer.abort();
                make_fail(started.elapsed().as_millis() as u64, false, e.to_string())
            }
        }
    }
}

// ---------------------------------------------------------------- CLI Agent 流式执行与解析

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedChunk {
    Delta { kind: &'static str, text: String },
    Status(String),
    Error(String),
}

fn readonly_args(cmd: &mut Command, agent: &str, system_prompt: &str) {
    match agent {
        "claude" => {
            cmd.args([
                "-p",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--no-session-persistence",
                "--permission-mode",
                "dontAsk",
                "--allowedTools",
                "Read,Glob,Grep",
                "--disallowedTools",
                "Edit,Write,NotebookEdit,Bash",
                "--append-system-prompt",
                system_prompt,
            ]);
        }
        "opencode" => {
            cmd.env("OPENCODE_CONFIG_CONTENT", r#"{"permission":{"*":"deny","read":"allow","glob":"allow","grep":"allow","list":"allow","bash":"deny","edit":"deny","write":"deny","task":"deny"}}"#);
            cmd.args(["run", "--agent", "plan", "--format", "json", "--archived"]);
        }
        "gemini" => {
            cmd.args(["-p", "", "--approval-mode", "plan", "--sandbox", "--output-format", "stream-json"]);
        }
        _ => {}
    }
}

#[test]
fn qa_requires_plan_mode() {
    for (agent, flag) in [("gemini", "--approval-mode"), ("opencode", "--agent")] {
        let mut cmd = Command::new("unused");
        readonly_args(&mut cmd, agent, QA_SYSTEM_PROMPT);
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert!(args.windows(2).any(|w| w[0] == flag && w[1] == "plan"));
    }
}

async fn run_cli_qa(
    qa_id: String,
    agent: String,
    bin: PathBuf,
    cwd: PathBuf,
    system_prompt: String,
    prompt: String,
    mut cancel_rx: oneshot::Receiver<()>,
    emit: QaEmit,
) {
    let mut cmd = Command::new(&bin);
    cmd.current_dir(&cwd)
        .env("PATH", tool_path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    apply_agent_proxy_env_tokio(&mut cmd);
    cmd.envs(crate::agents::proxy::env_for(&agent));
    quiet_tokio(&mut cmd);

    readonly_args(&mut cmd, &agent, &system_prompt);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            emit(KbQaEvent::Done { qa_id, status: "failed".into(), error: Some(format!("启动 {agent} 失败：{e}")), usage: None });
            return;
        }
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }

    let stdout = match child.stdout.take() {
        Some(s) => s,
        None => {
            let _ = child.kill().await;
            emit(KbQaEvent::Done { qa_id, status: "failed".into(), error: Some(format!("{agent} 标准输出不可用")), usage: None });
            return;
        }
    };
    let stderr_handle = child.stderr.take().map(|err| {
        tokio::spawn(async move {
            let mut lines = BufReader::new(err).lines();
            let mut acc = String::new();
            while let Ok(Some(l)) = lines.next_line().await {
                if acc.len() < 4096 {
                    if !acc.is_empty() {
                        acc.push('\n');
                    }
                    acc.push_str(&l);
                }
            }
            acc
        })
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut saw_delta = false;
    let mut last_error: Option<String> = None;
    let mut interrupted = false;
    let mut usage = CliUsage::default();

    loop {
        tokio::select! {
            _ = &mut cancel_rx => {
                interrupted = true;
                let _ = child.kill().await;
                break;
            }
            next = lines.next_line() => {
                match next {
                    Ok(Some(line)) => {
                        usage.feed(&agent, &line);
                        let chunks = match agent.as_str() {
                            "claude" => parse_claude_line(&line, &mut saw_delta),
                            "opencode" => parse_opencode_line(&line, &mut saw_delta),
                            "gemini" => parse_gemini_line(&line, &mut saw_delta),
                            _ => Vec::new(),
                        };
                        for ch in chunks {
                            match ch {
                                ParsedChunk::Delta { kind, text } if !text.is_empty() => {
                                    emit(KbQaEvent::Delta { qa_id: qa_id.clone(), kind: kind.into(), delta: text });
                                }
                                ParsedChunk::Status(text) if !text.is_empty() => {
                                    emit(KbQaEvent::Status { qa_id: qa_id.clone(), text });
                                }
                                ParsedChunk::Error(err) if !err.is_empty() => {
                                    last_error = Some(err);
                                }
                                _ => {}
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        last_error = Some(format!("读取 {agent} 输出失败：{e}"));
                        break;
                    }
                }
            }
        }
    }

    // 失败与中途停止同样消耗用量
    let usage = usage.finish();
    if interrupted {
        emit(KbQaEvent::Done { qa_id, status: "interrupted".into(), error: None, usage });
        return;
    }

    let exit_status = child.wait().await.ok();
    let stderr_text = match stderr_handle {
        Some(h) => h.await.unwrap_or_default(),
        None => String::new(),
    };

    if let Some(err) = last_error {
        emit(KbQaEvent::Done { qa_id, status: "failed".into(), error: Some(err), usage });
        return;
    }

    if !exit_status.is_some_and(|s| s.success()) {
        let detail = stderr_text.trim();
        let msg = if !detail.is_empty() {
            format!("{agent} 执行失败：{detail}")
        } else {
            format!("{agent} 异常退出（状态码 {:?}）", exit_status.and_then(|s| s.code()))
        };
        emit(KbQaEvent::Done { qa_id, status: "failed".into(), error: Some(msg), usage });
        return;
    }

    emit(KbQaEvent::Done { qa_id, status: "completed".into(), error: None, usage });
}

/// 解析 Claude Code `--output-format stream-json --verbose --include-partial-messages` 单行事件。
pub fn parse_claude_line(line: &str, saw_delta: &mut bool) -> Vec<ParsedChunk> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        return Vec::new();
    };
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    let mut out = Vec::new();
    match ty {
        "stream_event" => {
            if let Some(ev) = v.get("event") {
                match ev.get("type").and_then(Value::as_str).unwrap_or("") {
                    "content_block_delta" => {
                        if let Some(delta) = ev.get("delta") {
                            match delta.get("type").and_then(Value::as_str).unwrap_or("") {
                                "text_delta" => {
                                    if let Some(t) = delta.get("text").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                        *saw_delta = true;
                                        out.push(ParsedChunk::Delta { kind: "agent", text: t.into() });
                                    }
                                }
                                "thinking_delta" => {
                                    if let Some(t) = delta.get("thinking").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                        out.push(ParsedChunk::Delta { kind: "reasoning", text: t.into() });
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                    "content_block_start" => {
                        if ev.pointer("/content_block/type").and_then(Value::as_str) == Some("tool_use")
                            && let Some(name) = ev.pointer("/content_block/name").and_then(Value::as_str)
                        {
                            out.push(ParsedChunk::Status(format!("正在调用 {name} 查阅项目…")));
                        }
                    }
                    _ => {}
                }
            }
        }
        "assistant" => {
            if !*saw_delta
                && let Some(blocks) = v.pointer("/message/content").and_then(Value::as_array)
            {
                let mut text = String::new();
                for b in blocks {
                    if b.get("type").and_then(Value::as_str) == Some("text")
                        && let Some(t) = b.get("text").and_then(Value::as_str)
                    {
                        text.push_str(t);
                    }
                }
                if !text.is_empty() {
                    *saw_delta = true;
                    out.push(ParsedChunk::Delta { kind: "agent", text });
                }
            }
        }
        "result" => {
            let is_err = v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                || v.get("subtype").and_then(Value::as_str).is_some_and(|s| s.starts_with("error"));
            if is_err {
                let msg = v
                    .get("result")
                    .and_then(Value::as_str)
                    .or_else(|| v.pointer("/errors/0").and_then(Value::as_str))
                    .unwrap_or("Claude Code 返回错误")
                    .to_string();
                out.push(ParsedChunk::Error(msg));
            } else if !*saw_delta
                && let Some(res) = v.get("result").and_then(Value::as_str).filter(|s| !s.is_empty())
            {
                *saw_delta = true;
                out.push(ParsedChunk::Delta { kind: "agent", text: res.into() });
            }
        }
        "error" => {
            let msg = v
                .pointer("/error/message")
                .and_then(Value::as_str)
                .or_else(|| v.get("message").and_then(Value::as_str))
                .unwrap_or("Claude Code 流式错误");
            out.push(ParsedChunk::Error(msg.into()));
        }
        _ => {}
    }
    out
}

/// 解析 OpenCode `run --format json` 单行事件。
pub fn parse_opencode_line(line: &str, saw_delta: &mut bool) -> Vec<ParsedChunk> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        *saw_delta = true;
        return vec![ParsedChunk::Delta { kind: "agent", text: format!("{line}\n") }];
    };
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    let mut out = Vec::new();
    match ty {
        "text" => {
            if let Some(t) = v
                .pointer("/part/text")
                .and_then(Value::as_str)
                .or_else(|| v.get("text").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
            {
                *saw_delta = true;
                out.push(ParsedChunk::Delta { kind: "agent", text: t.into() });
            }
        }
        "reasoning" => {
            if let Some(t) = v
                .pointer("/part/text")
                .and_then(Value::as_str)
                .or_else(|| v.get("text").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
            {
                out.push(ParsedChunk::Delta { kind: "reasoning", text: t.into() });
            }
        }
        "message.part.updated" => {
            if let Some(d) = v.pointer("/properties/delta").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                let is_reason = v.pointer("/properties/part/type").and_then(Value::as_str) == Some("reasoning");
                if !is_reason {
                    *saw_delta = true;
                }
                out.push(ParsedChunk::Delta { kind: if is_reason { "reasoning" } else { "agent" }, text: d.into() });
            }
        }
        "tool_use" => {
            let tool = v.pointer("/part/tool").and_then(Value::as_str).unwrap_or("工具");
            out.push(ParsedChunk::Status(format!("正在调用 {tool}…")));
        }
        "error" => {
            let msg = v
                .pointer("/error/data/message")
                .and_then(Value::as_str)
                .or_else(|| v.pointer("/error/message").and_then(Value::as_str))
                .or_else(|| v.get("message").and_then(Value::as_str))
                .unwrap_or("OpenCode 返回错误");
            out.push(ParsedChunk::Error(msg.into()));
        }
        _ => {}
    }
    out
}

/// 解析 Gemini CLI `--output-format stream-json` 单行事件。
pub fn parse_gemini_line(line: &str, saw_delta: &mut bool) -> Vec<ParsedChunk> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
        return Vec::new();
    };
    let ty = v.get("type").and_then(Value::as_str).unwrap_or("");
    let mut out = Vec::new();
    match ty {
        "message" => {
            if v.get("role").and_then(Value::as_str) == Some("assistant")
                && let Some(c) = v.get("content").and_then(Value::as_str).filter(|s| !s.is_empty())
            {
                let is_delta = v.get("delta").and_then(Value::as_bool).unwrap_or(false);
                if is_delta || !*saw_delta {
                    *saw_delta = true;
                    out.push(ParsedChunk::Delta { kind: "agent", text: c.into() });
                }
            }
        }
        "tool_use" => {
            let tool = v.get("tool_name").and_then(Value::as_str).unwrap_or("工具");
            out.push(ParsedChunk::Status(format!("正在调用 {tool}…")));
        }
        "error" => {
            let msg = v.get("message").and_then(Value::as_str).unwrap_or("Gemini CLI 返回错误");
            out.push(ParsedChunk::Error(msg.into()));
        }
        "result" => {
            if v.get("status").and_then(Value::as_str) == Some("error") {
                let msg = v.pointer("/error/message").and_then(Value::as_str).unwrap_or("Gemini CLI 执行失败");
                out.push(ParsedChunk::Error(msg.into()));
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readonly_calls_are_recorded_once_with_their_purpose() {
        use devpulse_core::store::usage::UsageQuery;
        let store = Arc::new(Mutex::new(devpulse_core::Store::open_in_memory().unwrap()));
        let dir = std::env::temp_dir().join(format!("dp-aux-{}", ids::new_id()));
        let svc = KbQaService::new(Engine::new(store.clone(), dir, Arc::new(|_| {})));
        let seen = Arc::new(Mutex::new(0));
        let count = seen.clone();
        let origin = AuxOrigin { purpose: "drift_audit", project_id: Some("p1".into()), task_id: None };
        let emit = svc.wrap_emit("q1", "claude", origin, Arc::new(move |_| *count.lock().unwrap() += 1));
        let done = |usage| KbQaEvent::Done { qa_id: "q1".into(), status: "failed".into(), error: None, usage };
        emit(KbQaEvent::Status { qa_id: "q1".into(), text: "…".into() });
        emit(done(None));
        emit(done(Some(QaUsage { calls: 1, input: 9, output: 1, total: 10, model: Some("claude-opus-4-6".into()), ..Default::default() })));
        assert_eq!(*seen.lock().unwrap(), 3, "事件照常转发给界面");
        let q = UsageQuery { edges: vec![0, ids::now_ms() + 1000], ..Default::default() };
        let st = store.lock().unwrap().usage_stats(&q).unwrap();
        assert_eq!((st.sum.total, st.sum.turns, st.purposes.len()), (10, 0, 1), "没有用量的调用不记");
        assert_eq!((st.purposes[0].key.as_str(), st.models[0].vendor.as_str()), ("drift_audit", "Anthropic"));
    }

    #[test]
    fn discover_agents_lists_canonical_engines() {
        let list = discover_agents();
        let ids: Vec<&str> = list.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, vec!["codex", "claude", "opencode", "gemini"]);
        assert!(list[0].supports_model);
        assert!(!list[1].supports_model);
    }

    #[test]
    fn claude_stream_json_parses_deltas_thinking_tools_and_fallback() {
        let mut saw = false;
        let c1 = parse_claude_line(
            r#"{"type":"stream_event","event":{"type":"content_block_start","content_block":{"type":"tool_use","name":"Read"}}}"#,
            &mut saw,
        );
        assert_eq!(c1, vec![ParsedChunk::Status("正在调用 Read 查阅项目…".into())]);
        let c2 = parse_claude_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"先看概览"}}}"#,
            &mut saw,
        );
        assert_eq!(c2, vec![ParsedChunk::Delta { kind: "reasoning", text: "先看概览".into() }]);
        assert!(!saw);
        let c3 = parse_claude_line(
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"项目是 "}}}"#,
            &mut saw,
        );
        assert_eq!(c3, vec![ParsedChunk::Delta { kind: "agent", text: "项目是 ".into() }]);
        assert!(saw);
        // 已有增量时，result 不重复输出正文
        let c4 = parse_claude_line(r#"{"type":"result","is_error":false,"result":"项目是 DevPulse"}"#, &mut saw);
        assert!(c4.is_empty());

        // 未收到增量时，result 兜底输出
        let mut saw2 = false;
        let c5 = parse_claude_line(r#"{"type":"result","is_error":false,"result":"完整回答"}"#, &mut saw2);
        assert_eq!(c5, vec![ParsedChunk::Delta { kind: "agent", text: "完整回答".into() }]);
        let c6 = parse_claude_line(r#"{"type":"result","is_error":true,"result":"未登录"}"#, &mut saw2);
        assert_eq!(c6, vec![ParsedChunk::Error("未登录".into())]);
    }

    #[test]
    fn opencode_and_gemini_stream_parsers_handle_events() {
        let mut saw = false;
        assert_eq!(
            parse_opencode_line(r#"{"type":"text","part":{"text":"你好"}}"#, &mut saw),
            vec![ParsedChunk::Delta { kind: "agent", text: "你好".into() }]
        );
        assert_eq!(
            parse_opencode_line(r#"{"type":"tool_use","part":{"tool":"grep"}}"#, &mut saw),
            vec![ParsedChunk::Status("正在调用 grep…".into())]
        );
        assert_eq!(
            parse_opencode_line(r#"{"type":"error","error":{"message":"auth failed"}}"#, &mut saw),
            vec![ParsedChunk::Error("auth failed".into())]
        );

        let mut gsaw = false;
        assert_eq!(
            parse_gemini_line(r#"{"type":"message","role":"assistant","content":"第一段","delta":true}"#, &mut gsaw),
            vec![ParsedChunk::Delta { kind: "agent", text: "第一段".into() }]
        );
        assert_eq!(
            parse_gemini_line(r#"{"type":"result","status":"error","error":{"message":"quota"}}"#, &mut gsaw),
            vec![ParsedChunk::Error("quota".into())]
        );
    }

    #[test]
    fn build_qa_prompt_orders_static_catalog_before_excerpts_history_and_question() {
        let dir = std::env::temp_dir().join(format!("dp-qa-order-{}", ids::new_id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/zeta.md"), "---\ncategory: architecture\n---\n# 支付网关\n\n支付回调校验签名。\n").unwrap();
        std::fs::write(dir.join("docs/alpha.md"), "---\ncategory: contract\n---\n# 登录认证\n\n登录接口返回 JWT。\n").unwrap();
        std::fs::write(dir.join("docs/middle.md"), "---\ncategory: decision\n---\n# 缓存设计\n\n缓存前缀必须稳定。\n").unwrap();

        let ctx_q1 = knowledge::retrieve_for_qa(&dir, "支付回调签名怎么校验", Some("docs/zeta.md"), 3);
        let ctx_q2 = knowledge::retrieve_for_qa(&dir, "登录 JWT 怎么签发", Some("docs/zeta.md"), 3);

        let history = vec![QaHistoryTurn { question: "第一问".into(), answer: "第一答".into() }];
        let p1 = build_qa_prompt("DevPulse", "支付回调签名怎么校验", &ctx_q1, &history, true);
        let p2 = build_qa_prompt("DevPulse", "登录 JWT 怎么签发", &ctx_q2, &history, true);

        // 1. 快照顺序：系统提示 → 当前项目 → 静态标题目录（按路径字典序） → 附带节选 → 历史记录 → 用户问题
        let pos_sys = p1.find("严格只读").unwrap();
        let pos_proj = p1.find("当前项目：DevPulse").unwrap();
        let pos_cat = p1.find("<devpulse-kb-index").unwrap();
        let pos_alpha = p1.find("docs/alpha.md | 登录认证").unwrap();
        let pos_mid = p1.find("docs/middle.md | 缓存设计").unwrap();
        let pos_zeta = p1.find("docs/zeta.md | 支付网关").unwrap();
        let pos_exc = p1.find("## 附带的知识库上下文").unwrap();
        let pos_hist = p1.find("## 最近问答记录").unwrap();
        let pos_q = p1.find("## 用户问题").unwrap();
        assert!(pos_sys < pos_proj && pos_proj < pos_cat && pos_cat < pos_exc && pos_exc < pos_hist && pos_hist < pos_q);
        assert!(
            pos_alpha < pos_mid && pos_mid < pos_zeta && pos_zeta < pos_exc,
            "目录清单必须按路径 ASCII 字典序排列且位于动态节选之前"
        );

        // 2. 跨不同问题，截至「附带的知识库上下文」之前的静态前缀必须字节级完全一致
        let prefix1 = &p1[..p1.find("## 附带的知识库上下文").unwrap()];
        let prefix2 = &p2[..p2.find("## 附带的知识库上下文").unwrap()];
        assert_eq!(prefix1, prefix2, "不同提问必须共享完全相同的静态目录前缀以命中缓存");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn connectivity_error_classifier_maps_common_failures() {
        let (_, act1) = classify_connectivity_error("codex", "invalid type: string in config.toml");
        assert_eq!(act1.as_deref(), Some("repair_codex_config"));

        let (_, act2) = classify_connectivity_error("claude", "未检测到 claude 命令");
        assert_eq!(act2.as_deref(), Some("install"));

        let (_, act3) = classify_connectivity_error("codex", "401 Unauthorized: please login");
        assert_eq!(act3.as_deref(), Some("login"));

        let (_, act4) = classify_connectivity_error("codex", "request timed out");
        assert_eq!(act4.as_deref(), Some("retry"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn acp_connectivity_ping_runs_real_live_turn_and_supports_timeout_retry() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("dp-acp-ping-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("mock-acp-ping.py");
        std::fs::write(
            &script,
            r#"#!/usr/bin/env python3
import sys, json, time, os
delay = float(os.environ.get("MOCK_ACP_DELAY", "0"))
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    m = msg.get("method")
    if m == "initialize":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"protocolVersion":1,"agentInfo":{"title":"Mock ACP"}}}), flush=True)
    elif m == "session/new":
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"sessionId":"s-ping-1"}}), flush=True)
    elif m == "session/prompt":
        if delay > 0:
            time.sleep(delay)
        print(json.dumps({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s-ping-1","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"OK"}}}}), flush=True)
        print(json.dumps({"jsonrpc":"2.0","id":mid,"result":{"stopReason":"end_turn"}}), flush=True)
"#,
        )
        .unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();

        let store = Arc::new(Mutex::new(devpulse_core::Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_| {}));
        engine
            .agents_save(agents::AgentConfig {
                id: "mock-acp-ping".into(),
                name: "Mock ACP Ping".into(),
                vendor: "Test".into(),
                builtin: false,
                enabled: true,
                driver: DriverKind::Acp,
                explorer_tier: None,
                command: Some(script.to_string_lossy().to_string()),
                args: vec![],
                default_model: None,
                default_effort: None,
                custom_models: vec![],
            })
            .unwrap();
        let qa = KbQaService::new(engine);
        let res = qa.connectivity_ping("mock-acp-ping", None, None, Some(5_000)).await;
        assert!(res.ok, "ACP live_turn ping should succeed: {res:?}");
        assert_eq!(res.mode, "live_turn");
        assert_eq!(res.reply_preview.as_deref(), Some("OK"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    #[ignore = "real-machine live connectivity verification against installed CLIs"]
    async fn live_real_machine_connectivity_ping_and_grok_probe() {
        let dir = std::env::temp_dir().join(format!("dp-live-ping-{}", ids::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = Arc::new(Mutex::new(devpulse_core::Store::open_in_memory().unwrap()));
        let engine = Engine::new(store.clone(), dir.clone(), Arc::new(|_| {}));
        // 1. 实机验证 Grok probe（不走卡死 TUI）与 scan_all 中 cursor 不误扫 grok
        let grok_probe = engine.agent_probe("grok").await.unwrap();
        eprintln!("[LIVE] grok_probe: ok={} state={:?} ver={:?} summary={:?} err={:?}", grok_probe.ok, grok_probe.state, grok_probe.version, grok_probe.account_summary, grok_probe.error);
        assert!(grok_probe.ok, "grok probe should succeed on real machine: {grok_probe:?}");

        let scan = engine.agents_scan_cached(true).await;
        if let Some(cur) = scan.iter().find(|a| a.id == "cursor") {
            eprintln!("[LIVE] cursor_scan: found={} bin={:?} ver={:?}", cur.found, cur.binary_path, cur.version);
            if let Some(ref v) = cur.version {
                assert!(!v.to_ascii_lowercase().starts_with("grok "), "cursor must not mis-detect grok: {cur:?}");
            }
        }

        // 2. 实机验证 Grok 5s 超时 + 60s 延长复测 real live_turn
        let qa = KbQaService::new(engine);
        let grok_fast = qa.connectivity_ping("grok", None, None, Some(2_000)).await;
        eprintln!("[LIVE] grok_2s: ok={} mode={} timed_out={} elapsed={}ms preview={:?}", grok_fast.ok, grok_fast.mode, grok_fast.timed_out, grok_fast.elapsed_ms, grok_fast.reply_preview);
        assert_eq!(grok_fast.mode, "live_turn");
        let grok_60s = qa.connectivity_ping("grok", None, None, Some(60_000)).await;
        eprintln!("[LIVE] grok_60s: ok={} mode={} timed_out={} elapsed={}ms preview={:?} err={:?}", grok_60s.ok, grok_60s.mode, grok_60s.timed_out, grok_60s.elapsed_ms, grok_60s.reply_preview, grok_60s.error);
        assert!(grok_60s.ok && grok_60s.mode == "live_turn", "grok 60s live_turn must pass: {grok_60s:?}");

        // 3. 实机验证 Antigravity ACP 60s real live_turn（不再是 rpc_handshake）
        let agy_60s = qa.connectivity_ping("antigravity", None, None, Some(60_000)).await;
        eprintln!("[LIVE] antigravity_60s: ok={} mode={} timed_out={} elapsed={}ms preview={:?} err={:?}", agy_60s.ok, agy_60s.mode, agy_60s.timed_out, agy_60s.elapsed_ms, agy_60s.reply_preview, agy_60s.error);
        assert_eq!(agy_60s.mode, "live_turn");

        // 4. 实机验证 Codex 60s real live_turn
        let codex_60s = qa.connectivity_ping("codex", None, None, Some(60_000)).await;
        eprintln!("[LIVE] codex_60s: ok={} mode={} timed_out={} elapsed={}ms preview={:?} err={:?}", codex_60s.ok, codex_60s.mode, codex_60s.timed_out, codex_60s.elapsed_ms, codex_60s.reply_preview, codex_60s.error);
        assert!(codex_60s.ok && codex_60s.mode == "live_turn", "codex 60s live_turn must pass: {codex_60s:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
