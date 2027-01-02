//! 核验用到的一次性只读模型调用，走现有的只读问答通道，用量进同一本台账。

#[cfg(test)]
use std::{future::Future, pin::Pin};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::engine::Engine;
use crate::kb_qa::{self, AuxOrigin, CustomPromptRequest, KbQaEvent, KbQaService, QaEmit};

/// 回复上限，防止异常输出占满内存。
const MAX_REPLY: usize = 512 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct Ask {
    pub agent: String,
    pub project_id: Option<String>,
    pub task_id: String,
    pub system: &'static str,
    pub prompt: String,
    pub timeout: Duration,
}

#[cfg(test)]
pub(crate) type Reply = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;
#[cfg(test)]
pub(crate) type AskFn = Arc<dyn Fn(Ask) -> Reply + Send + Sync>;

impl Engine {
    /// 已启用且装好的只读通道。只有这四种 Agent 能保证不改文件。
    pub(crate) fn acceptance_agents(&self) -> Vec<String> {
        #[cfg(test)]
        if self.acceptance_runs.ask.lock().unwrap().is_some() {
            return self.acceptance_runs.agents.lock().unwrap().clone();
        }
        let enabled = self.agents_list();
        kb_qa::discover_agents().into_iter().filter(|a| a.available && enabled.iter().any(|c| c.id == a.id && c.enabled)).map(|a| a.id).collect()
    }

    pub(crate) async fn acceptance_ask(self: &Arc<Self>, req: Ask) -> Result<String, String> {
        #[cfg(test)]
        {
            let ask = self.acceptance_runs.ask.lock().unwrap().clone();
            match ask {
                Some(f) => f(req).await,
                None => Err("测试里没有模型".into()),
            }
        }
        #[cfg(not(test))]
        self.ask_read_only(req).await
    }

    #[cfg_attr(test, allow(dead_code))]
    async fn ask_read_only(self: &Arc<Self>, req: Ask) -> Result<String, String> {
        // 空目录：审查者看不到执行者的总结与会话，也碰不到工作区
        let dir = tempfile::tempdir().map_err(|e| format!("创建临时目录失败：{e}"))?;
        let (tx, rx) = tokio::sync::oneshot::channel();
        let (buf, tx) = (Arc::new(Mutex::new(String::new())), Mutex::new(Some(tx)));
        let sink = buf.clone();
        let emit: QaEmit = Arc::new(move |ev| match ev {
            KbQaEvent::Delta { kind, delta, .. } if kind == "agent" => {
                let mut b = sink.lock().unwrap_or_else(|e| e.into_inner());
                if b.len() < MAX_REPLY {
                    b.push_str(&delta);
                }
            }
            KbQaEvent::Done { status, error, .. } => {
                if let Some(tx) = tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
                    let _ = tx.send((status, error));
                }
            }
            _ => {}
        });
        let svc = KbQaService::new(self.clone());
        let id = svc
            .start_custom(
                CustomPromptRequest {
                    origin: AuxOrigin { purpose: "acceptance", project_id: req.project_id, task_id: Some(req.task_id) },
                    project_root: dir.path().to_path_buf(),
                    agent: req.agent,
                    model: None,
                    effort: None,
                    system_prompt: req.system.into(),
                    prompt: req.prompt,
                },
                emit,
            )
            .await?;
        // 被取消时连同模型进程一起停掉，不在后台继续花用量
        let mut guard = StopGuard(Some((svc, id)));
        let done = tokio::time::timeout(req.timeout, rx).await;
        if matches!(done, Ok(Ok(_))) {
            guard.0 = None;
        }
        match done {
            Ok(Ok((status, _))) if status == "completed" => Ok(std::mem::take(&mut *buf.lock().unwrap_or_else(|e| e.into_inner()))),
            Ok(Ok((_, e))) => Err(e.unwrap_or_else(|| "模型没有返回结果".into())),
            Ok(Err(_)) => Err("只读通道意外中断".into()),
            Err(_) => Err(format!("超过 {} 秒没有返回", req.timeout.as_secs())),
        }
    }
}

#[cfg_attr(test, allow(dead_code))]
struct StopGuard(Option<(KbQaService, String)>);

impl Drop for StopGuard {
    fn drop(&mut self) {
        if let (Some((svc, id)), Ok(rt)) = (self.0.take(), tokio::runtime::Handle::try_current()) {
            rt.spawn(async move {
                let _ = svc.stop(&id).await;
            });
        }
    }
}
