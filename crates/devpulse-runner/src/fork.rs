//! 会话分叉：从已有任务复制已结束的回合，在基于其当前提交的新工作区里另起一个任务。
//!
//! 来源任务全程只读。历史上下文在新任务首次派活时送达：Codex 走原生 `thread/fork`，
//! 其他 Agent（或原生分叉失败时）随首条消息附带文字历史。

use std::path::PathBuf;
use std::sync::{Arc, MutexGuard};

use devpulse_core::model::*;
use devpulse_core::store::Store;
use devpulse_core::store::fork::TaskFork;
use serde_json::{Value, json};

use crate::engine::{Engine, EngineError, EngineEvent};
use crate::{git, storage};

pub const FORK_TAG: &str = "<!-- devpulse:fork -->";
/// 文字历史的总字符上限与单条上限；超出时先舍弃最早的回合。
const HISTORY_CHARS: usize = 48_000;
const ENTRY_CHARS: usize = 6_000;

type Result<T> = std::result::Result<T, EngineError>;

/// 新任务的工作区来源。
enum Base {
    /// 基于提交新建 worktree。
    Commit(String),
    /// 工作区由 DevPulse 自建、不属于项目仓库：整目录复制到数据目录下的同类位置。
    Copy { from: Option<PathBuf>, kind: &'static str },
}

impl Engine {
    fn db(&self) -> MutexGuard<'_, Store> {
        self.store().lock().unwrap_or_else(|e| e.into_inner())
    }

    /// 分叉任务，返回新任务详情。来源正在运行时只取已结束的回合。
    pub async fn fork_task(self: &Arc<Self>, task_id: &str) -> Result<TaskDetail> {
        let created = {
            let _guard = self.workspace_gate.read().await;
            let (input, base) = self.plan_fork(task_id)?;
            let created = self.db().create_task(&input)?;
            let engine = self.clone();
            let (source, target) = (task_id.to_string(), created.clone());
            let res = tokio::task::spawn_blocking(move || engine.fill_fork(&source, &target, base))
                .await
                .unwrap_or_else(|e| Err(EngineError::Invalid(format!("分叉中断：{e}"))));
            res.map_err(|e| (created.task.id.clone(), e))
        };
        match created {
            Ok(detail) => {
                self.emit_public(EngineEvent::TaskUpdated { task: detail.task.clone() });
                Ok(detail)
            }
            Err((id, e)) => {
                let _ = self.delete_task(&id).await;
                Err(e)
            }
        }
    }

    /// 校验来源并定出新任务参数；此时尚未写入任何内容。
    fn plan_fork(&self, task_id: &str) -> Result<(NewTask, Base)> {
        let store = self.db();
        store.ensure_local_exec(task_id)?;
        let src = store.task_detail(task_id)?;
        if !src.turns.iter().any(|t| ended(t.status)) {
            return Err(EngineError::Invalid("还没有已结束的回合，完成至少一个回合后再分叉".into()));
        }
        let session = src.sessions.last().ok_or_else(|| EngineError::Invalid("会话不存在".into()))?;
        let cwd = session.cwd.as_deref().map(PathBuf::from);
        let scratch = src.task.scratch || src.task.project_id.is_none();
        let project_path = match src.task.project_id.as_deref() {
            Some(pid) => store.get_project(pid)?.local_path.filter(|p| !p.trim().is_empty()).map(PathBuf::from),
            None => None,
        };
        let titles: Vec<String> = store.list_tasks()?.into_iter().map(|t| t.title).collect();
        drop(store);
        // 由临时会话转正而来：文件在 DevPulse 数据目录或执行区下，不在项目仓库里
        let promoted = matches!(session.workspace_mode, WorkspaceMode::InPlace | WorkspaceMode::ScratchDir)
            && cwd.as_deref().is_some_and(|c| {
                let own = c.starts_with(self.data_dir()) || self.exec_roots().iter().any(|r| c.starts_with(r.join("tasks")));
                own && Some(c) != project_path.as_deref()
            });

        let base = if scratch {
            Base::Copy { from: cwd, kind: "scratch" }
        } else if session.workspace_mode == WorkspaceMode::EmptyDir && project_path.is_none() {
            Base::Copy { from: cwd, kind: "workspaces" }
        } else if promoted {
            Base::Copy { from: cwd, kind: "tasks" }
        } else {
            let root = project_path.ok_or_else(|| EngineError::Invalid("项目没有绑定本地目录，无法创建分叉工作区".into()))?;
            if !git::is_repo(&root) {
                return Err(EngineError::Invalid("项目目录不是 Git 仓库，无法为分叉创建独立工作区".into()));
            } else {
                let commit = cwd
                    .as_deref()
                    .filter(|c| session.workspace_mode != WorkspaceMode::EmptyDir && c.is_dir())
                    .and_then(git::head_commit)
                    .or_else(|| {
                        // 工作区已随归档释放：分支仍在，取分支最新提交
                        let b = session.branch.as_deref()?;
                        git::run(&root, &["rev-parse", "--verify", &format!("refs/heads/{b}^{{commit}}")]).ok()
                    })
                    .or_else(|| session.base_commit.clone())
                    .or_else(|| git::head_commit(&root))
                    .ok_or_else(|| EngineError::Invalid("仓库还没有任何提交，无法创建分叉工作区；请先提交一次".into()))?;
                Base::Commit(commit)
            }
        };
        let input = NewTask {
            source: src.source,
            title: Some(fork_title(&src.task.title, &titles)),
            project_id: if scratch { None } else { src.task.project_id },
            space_id: Some(src.task.space_id),
            scratch,
            in_place: matches!(base, Base::Copy { kind: "tasks", .. }),
            base_ref: None,
            engine: Some(session.engine.clone()),
        };
        Ok((input, base))
    }

    fn fill_fork(&self, source: &str, target: &TaskDetail, base: Base) -> Result<TaskDetail> {
        let id = target.task.id.as_str();
        let session = target.sessions.last().ok_or_else(|| EngineError::Invalid("会话创建失败".into()))?;
        match base {
            Base::Commit(commit) => self.prepare_workspace(&target.task, session, Some(&commit))?,
            Base::Copy { from: Some(from), kind } if from.is_dir() => {
                let dir = self.new_exec_dir()?.join(kind).join(id);
                if let Err(e) = storage::copy_dir(&from, &dir) {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(EngineError::Invalid(e));
                }
                let base = self.db().current_session(source)?.base_commit;
                self.db().set_session_workspace(&session.id, &dir.to_string_lossy(), None, base.as_deref())?;
            }
            Base::Copy { kind: "tasks", .. } => return Err(EngineError::Invalid("来源会话的工作目录已不存在，无法分叉".into())),
            Base::Copy { .. } => self.prepare_workspace(&target.task, session, None)?,
        }

        let mut store = self.db();
        let src = store.task_detail(source)?;
        let fork = describe(&src);
        store.copy_ended_turns(id, &fork)?;
        let detail = store.task_detail(id)?;
        let last = detail.turns.last().ok_or_else(|| EngineError::Invalid("没有可复制的回合".into()))?;
        let read_only = store.session_last_turn_was_read_only(&last.session_id)?;
        let running = src.turns.iter().any(|t| !ended(t.status));
        let text = format!(
            "已从「{}」分叉，复制了 {} 个已结束的回合{}。后续对话与改动互不影响。",
            src.task.title,
            detail.turns.len(),
            if running { "（进行中的回合未包含）" } else { "" }
        );
        store.append_item(&last.id, ItemKind::Notice, None, &json!({"type": "notice", "text": text}))?;
        let awaiting = read_only && store.is_feishu_task(id);
        store.set_task_status(id, match last.status {
            TurnStatus::Failed => TaskStatus::Attention,
            TurnStatus::Completed if awaiting => TaskStatus::Attention,
            TurnStatus::Completed => TaskStatus::Done,
            _ => TaskStatus::Stopped,
        })?;
        Ok(store.task_detail(id)?)
    }

    /// 把待送达的接力交接内容或分叉上下文接到动态上下文之前；没有则原样返回。
    pub(crate) fn with_fork_context(&self, task_id: &str, fresh: bool, switched_agent: bool, dynamic: Option<&str>) -> Option<String> {
        let fork = if fresh { None } else { self.fork_context(task_id, switched_agent) };
        // 接力棒的上下文已含任务背景，不再叠加分叉历史
        let ctx = self.relay_context(task_id).or(fork);
        let ctx = match (self.acceptance_context(task_id), ctx) {
            (Some(a), Some(c)) => Some(format!("{a}\n\n{c}")),
            (a, c) => a.or(c),
        };
        match (ctx, dynamic) {
            (Some(c), Some(d)) => Some(format!("{c}\n\n{d}")),
            (c, d) => c.or_else(|| d.map(str::to_string)),
        }
    }

    fn fork_context(&self, task_id: &str, switched_agent: bool) -> Option<String> {
        let store = self.db();
        let fork = store.task_fork_get(task_id).ok()??;
        if !fork.pending {
            return None;
        }
        let detail = store.task_detail(task_id).ok()?;
        drop(store);
        let cwd = detail.sessions.last().and_then(|s| s.cwd.clone()).unwrap_or_default();
        let mut out = format!("{FORK_TAG}\n本会话由「{}」分叉而来，当前工作目录是 {cwd}。", fork.source_title);
        if let Some(old) = fork.source_cwd.as_deref().filter(|o| *o != cwd) {
            out.push_str(&format!("历史里出现的 {old} 属于原会话，不要读写；"));
        }
        out.push_str("原会话未提交的改动可能不在当前目录，以实际文件为准。");
        if !fork.native || switched_agent {
            out.push_str("\n\n以下是分叉前的对话历史，仅作背景，不要重复执行其中的操作：\n\n");
            out.push_str(&history(&detail));
        }
        Some(out)
    }

    pub(crate) fn fork_context_delivered(&self, task_id: &str) {
        let mut store = self.db();
        if let Ok(Some(mut f)) = store.task_fork_get(task_id)
            && f.pending
        {
            f.pending = false;
            let _ = store.task_fork_set(task_id, &f);
        }
    }
}

fn ended(s: TurnStatus) -> bool {
    matches!(s, TurnStatus::Completed | TurnStatus::Failed | TurnStatus::Interrupted)
}

/// 记录续接上下文所需的来源信息。
fn describe(src: &TaskDetail) -> TaskFork {
    let session = src.sessions.last();
    let sid = session.map(|s| s.id.as_str()).unwrap_or_default();
    let engine = session.map(|s| s.engine.clone()).unwrap_or_default();
    let used = src
        .turns
        .iter()
        .rev()
        .filter(|t| t.session_id == sid)
        .find_map(|t| src.usage.iter().find(|u| u.turn_id == t.id && u.model.is_some()));
    let thread = session.and_then(|s| s.engine_thread_id.clone()).filter(|_| !src.task.scratch);
    let last = src.turns.iter().rev().filter(|t| t.session_id == sid && ended(t.status)).find_map(|t| t.engine_turn_id.clone());
    let mut fork = TaskFork {
        source_task_id: src.task.id.clone(),
        source_title: src.task.title.clone(),
        source_cwd: session.and_then(|s| s.cwd.clone()),
        source_thread_id: thread,
        last_engine_turn_id: last,
        model: used.and_then(|u| u.model.clone()),
        effort: used.and_then(|u| u.effort.clone()),
        source_engine: engine,
        pending: true,
        native: false,
    };
    // 来源自己也是分叉且还没发过消息：沿用它的来源线程与模型
    if let Some(up) = src.fork.as_ref().filter(|f| f.source_engine == fork.source_engine) {
        if fork.model.is_none() {
            (fork.model, fork.effort) = (up.model.clone(), up.effort.clone());
        }
        if up.pending && fork.last_engine_turn_id.is_none() {
            (fork.source_thread_id, fork.last_engine_turn_id) = (up.source_thread_id.clone(), up.last_engine_turn_id.clone());
        }
    }
    fork
}

/// `标题（分叉）`；已有同名时依次用 `（分叉 2）`、`（分叉 3）`。
fn fork_title(title: &str, existing: &[String]) -> String {
    let base = match title.rfind("（分叉") {
        Some(i) if i > 0 && title.ends_with('）') => &title[..i],
        _ => title,
    };
    (1..)
        .map(|n| if n == 1 { format!("{base}（分叉）") } else { format!("{base}（分叉 {n}）") })
        .find(|t| !existing.contains(t))
        .unwrap_or_default()
}

fn clip(s: &str) -> String {
    let s = s.trim();
    let n = s.chars().count();
    if n <= ENTRY_CHARS {
        return s.to_string();
    }
    let head: String = s.chars().take(ENTRY_CHARS * 2 / 3).collect();
    let tail: String = s.chars().skip(n - ENTRY_CHARS / 3).collect();
    format!("{head}\n…（中间已省略）…\n{tail}")
}

/// 把分叉复制来的回合整理成文字；从最近一次「新上下文」算起，超出上限时舍弃较早的回合。
fn history(d: &TaskDetail) -> String {
    let copied: Vec<&Turn> = d.turns.iter().filter(|t| t.created_at < d.task.created_at).collect();
    let from = copied.iter().rposition(|t| t.intent == TurnIntent::FreshContext).unwrap_or(0);
    let mut blocks: Vec<String> = Vec::new();
    let mut left = HISTORY_CHARS;
    let mut dropped = 0;
    for (i, t) in copied[from..].iter().enumerate().rev() {
        let block = turn_text(t, d.items.iter().filter(|it| it.turn_id == t.id));
        let n = block.chars().count();
        if n > left && !blocks.is_empty() {
            dropped = i + 1;
            break;
        }
        left = left.saturating_sub(n);
        blocks.push(block.chars().take(HISTORY_CHARS).collect());
    }
    if dropped > 0 {
        blocks.push(format!("（更早的 {dropped} 个回合因篇幅省略）"));
    }
    blocks.reverse();
    blocks.join("\n\n")
}

fn turn_text<'a>(t: &Turn, items: impl Iterator<Item = &'a TurnItem>) -> String {
    let mut out = vec![format!("## 用户\n{}", clip(&t.prompt))];
    for it in items {
        let p = &it.payload;
        let text = p.get("text").and_then(Value::as_str).unwrap_or("").trim();
        match it.kind {
            ItemKind::AgentMessage if !text.is_empty() => out.push(format!("## 助手\n{}", clip(text))),
            ItemKind::UserMessage => {
                // 首条与 prompt 相同，只补回合中途插入的消息
                let said = p
                    .get("content")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|c| c.get("text").and_then(Value::as_str)).collect::<Vec<_>>().join("\n"))
                    .unwrap_or_else(|| text.to_string());
                if !said.trim().is_empty() && said.trim() != t.prompt.trim() {
                    out.push(format!("## 用户（回合中补充）\n{}", clip(&said)));
                }
            }
            ItemKind::Command => {
                if let Some(c) = p.get("command").and_then(Value::as_str) {
                    let line: String = c.chars().take(300).collect();
                    let code = p.get("exitCode").and_then(Value::as_i64).filter(|c| *c != 0);
                    out.push(match code {
                        Some(n) => format!("[命令，退出码 {n}] {line}"),
                        None => format!("[命令] {line}"),
                    });
                }
            }
            ItemKind::FileChange => {
                let mut paths: Vec<&str> = p
                    .get("changes")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(|c| c.get("path").and_then(Value::as_str)).collect())
                    .unwrap_or_default();
                paths.extend(p.get("path").and_then(Value::as_str));
                if !paths.is_empty() {
                    out.push(format!("[改动文件] {}", paths.join("、")));
                }
            }
            _ => {}
        }
    }
    match t.status {
        TurnStatus::Interrupted => out.push("（该回合被中途停止）".into()),
        TurnStatus::Failed => out.push(format!("（该回合失败：{}）", clip(t.failure_message.as_deref().unwrap_or("原因未知")))),
        _ => {}
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fork_titles_are_numbered_and_do_not_stack() {
        let t = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(fork_title("修登录", &t(&["修登录"])), "修登录（分叉）");
        assert_eq!(fork_title("修登录", &t(&["修登录（分叉）"])), "修登录（分叉 2）");
        assert_eq!(fork_title("修登录（分叉）", &t(&["修登录（分叉）", "修登录（分叉 2）"])), "修登录（分叉 3）");
    }

    #[test]
    fn history_starts_at_last_fresh_context_and_drops_oldest_first() {
        let mut store = Store::open_in_memory().unwrap();
        let src = store.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
        let sid = src.sessions[0].id.clone();
        let mut say = |intent, prompt: &str, reply: &str| {
            let t = store.start_turn(&sid, intent, prompt).unwrap();
            store.append_item(&t.id, ItemKind::AgentMessage, None, &json!({"text": reply})).unwrap();
            store.append_item(&t.id, ItemKind::Command, None, &json!({"command": "make", "exitCode": 2})).unwrap();
            store.finish_turn(&t.id, TurnStatus::Completed, None).unwrap();
        };
        say(TurnIntent::Start, "旧话题", "旧回复");
        say(TurnIntent::FreshContext, "新话题", &"长".repeat(20_000));
        for i in 0..12 {
            say(TurnIntent::FollowUp, &format!("追问{i}"), &"文".repeat(5_000));
        }
        std::thread::sleep(std::time::Duration::from_millis(3));
        let dst = store.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
        store.copy_ended_turns(&dst.task.id, &TaskFork { source_task_id: src.task.id, ..Default::default() }).unwrap();
        let text = history(&store.task_detail(&dst.task.id).unwrap());
        assert!(text.chars().count() < HISTORY_CHARS + 200);
        assert!(!text.contains("旧话题"), "新上下文之前的内容不带入");
        assert!(text.starts_with("（更早的 ") && !text.contains("追问0\n"));
        assert!(text.contains("追问11") && text.contains("[命令，退出码 2] make"));
        assert!(text.find("追问10").unwrap() < text.find("追问11").unwrap());
        assert!(clip(&"长".repeat(20_000)).chars().count() < ENTRY_CHARS + 20);
    }
}
