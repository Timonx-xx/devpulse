//! 作业登记：把各引擎的命令与子智能体统一成「启动 → 运行 → 完成 / 失败 / 停止」的本机记录。

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{Arc, Mutex};

use devpulse_core::Store;
use devpulse_core::store::jobs::{JobStatus, NewJob, TaskJob};
use serde::Serialize;
use serde_json::Value;

use crate::engine::{EngineEvent, EventSink};

/// 每条作业保留的输出上限，超出只留末尾。
const OUTPUT_LIMIT: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize)]
pub struct JobOutput {
    pub job: TaskJob,
    pub text: String,
    /// 开头部分已省略。
    pub truncated: bool,
}

pub struct JobTracker {
    store: Arc<Mutex<Store>>,
    sink: Arc<dyn EventSink>,
    /// 运行中作业的实时输出。
    live: Mutex<HashMap<String, String>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn keep_tail(s: &mut String) {
    if s.len() > OUTPUT_LIMIT {
        let mut at = s.len() - OUTPUT_LIMIT;
        while !s.is_char_boundary(at) {
            at += 1;
        }
        s.drain(..at);
    }
}

fn read_tail(path: &str) -> Option<String> {
    let path = Path::new(path);
    if !path.is_file() {
        return None;
    }
    let mut f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    // 多读 1 字节，使截断可由长度判断
    f.seek(SeekFrom::Start(len.saturating_sub(OUTPUT_LIMIT as u64 + 1))).ok()?;
    let mut buf = Vec::new();
    f.take(OUTPUT_LIMIT as u64 + 1).read_to_end(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Claude 前台命令失败时，结果以 `Exit code N` 开头。
pub fn split_exit_code(content: &str) -> (Option<i64>, &str) {
    let Some(rest) = content.strip_prefix("Exit code ") else { return (None, content) };
    let (code, body) = rest.split_once('\n').unwrap_or((rest, ""));
    match code.trim().parse() {
        Ok(c) => (Some(c), body),
        Err(_) => (None, content),
    }
}

/// ACP 工具结果中的退出码与输出文本。
pub fn acp_result(update: &Value) -> (Option<i64>, String) {
    let raw = update.get("rawOutput").unwrap_or(&Value::Null);
    let code = ["exit_code", "exitCode", "exit"]
        .iter()
        .find_map(|k| raw.get(k).or_else(|| raw.get("metadata")?.get(k))?.as_i64());
    let text = raw
        .as_str()
        .or_else(|| ["output", "stdout", "formatted_output"].iter().find_map(|k| raw.get(k)?.as_str()))
        .map(str::to_string)
        .unwrap_or_else(|| {
            update
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|c| c.pointer("/content/text")?.as_str())
                .collect::<Vec<_>>()
                .join("\n")
        });
    (code, text)
}

impl JobTracker {
    pub fn new(store: Arc<Mutex<Store>>, sink: Arc<dyn EventSink>) -> Self {
        Self { store, sink, live: Mutex::default() }
    }

    fn emit(&self, job: TaskJob) {
        self.sink.emit(EngineEvent::JobUpdated { task_id: job.task_id.clone(), job });
    }

    pub fn start(&self, job: &NewJob) {
        if job.item_key.is_empty() {
            return;
        }
        let started = lock(&self.store).job_start(job);
        if let Ok(Some(j)) = started {
            self.emit(j);
        }
    }

    pub fn append_output(&self, session_id: &str, key: &str, delta: &str) {
        let found = lock(&self.store).job_find(session_id, key);
        if let Ok(Some(j)) = found
            && j.status == JobStatus::Running
        {
            let mut live = lock(&self.live);
            let buf = live.entry(j.id).or_default();
            buf.push_str(delta);
            keep_tail(buf);
        }
    }

    pub fn to_background(&self, session_id: &str, key: &str, engine_job_id: &str, output_path: Option<&str>) {
        let updated = {
            let mut s = lock(&self.store);
            match s.job_find(session_id, key) {
                Ok(Some(j)) => s.job_set_background(&j.id, Some(engine_job_id), output_path).ok(),
                _ => None,
            }
        };
        if let Some(j) = updated {
            self.emit(j);
        }
    }

    /// 前台结果。已转入后台的作业忽略它，等后台结束通知。
    pub fn finish_foreground(&self, session_id: &str, key: &str, status: JobStatus, exit_code: Option<i64>, output: &str) {
        let found = lock(&self.store).job_find(session_id, key);
        if let Ok(Some(j)) = found
            && j.engine_job_id.is_none()
        {
            self.finish(j, status, exit_code, Some(output), None);
        }
    }

    /// 引擎明确给出的结束结果；`output` 为空时取实时缓冲或输出文件。
    pub fn finish_by_key(
        &self,
        session_id: &str,
        key: &str,
        status: JobStatus,
        exit_code: Option<i64>,
        output: Option<&str>,
        duration_ms: Option<i64>,
    ) {
        let found = lock(&self.store).job_find(session_id, key);
        if let Ok(Some(j)) = found {
            self.finish(j, status, exit_code, output, duration_ms);
        }
    }

    /// Claude 后台任务的结束通知；未转入后台的（前台子智能体）以工具结果为准。
    pub fn finish_background(
        &self,
        session_id: &str,
        engine_job_id: &str,
        status: JobStatus,
        exit_code: Option<i64>,
        summary: &str,
        duration_ms: Option<i64>,
    ) {
        let found = lock(&self.store).job_find(session_id, engine_job_id);
        if let Ok(Some(j)) = found {
            let is_command = j.kind == "command";
            let output = (!is_command).then_some(summary);
            self.finish(j, status, exit_code.filter(|_| is_command), output, duration_ms);
        }
    }

    fn finish(&self, job: TaskJob, status: JobStatus, exit_code: Option<i64>, output: Option<&str>, duration_ms: Option<i64>) {
        let buffered = lock(&self.live).remove(&job.id);
        let mut text = output
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or(buffered)
            .or_else(|| job.output_path.as_deref().filter(|_| job.kind == "command").and_then(read_tail))
            .unwrap_or_default();
        keep_tail(&mut text);
        let done = lock(&self.store).job_finish(&job.id, status, exit_code, &text, duration_ms);
        if let Ok(Some(j)) = done {
            self.emit(j);
        }
    }

    /// 回合结束后处理仍在运行的前台作业：`keep` 时说明命令比回合活得久，转为后台；否则按停止结算。
    pub fn settle_turn(&self, session_id: &str, turn_id: &str, keep: bool) {
        let running = lock(&self.store).jobs_running_in_session(session_id).unwrap_or_default();
        for j in running.into_iter().filter(|j| j.turn_id == turn_id && !j.background) {
            if keep {
                let updated = lock(&self.store).job_set_background(&j.id, None, None);
                if let Ok(j) = updated {
                    self.emit(j);
                }
            } else {
                self.finish(j, JobStatus::Stopped, None, None, None);
            }
        }
    }

    /// 会话进程已退出，名下作业不可能还在运行。
    pub fn settle_session(&self, session_id: &str) {
        let running = lock(&self.store).jobs_running_in_session(session_id).unwrap_or_default();
        for j in running {
            self.finish(j, JobStatus::Stopped, None, None, None);
        }
    }

    pub fn list(&self, task_id: &str) -> devpulse_core::store::Result<Vec<TaskJob>> {
        lock(&self.store).jobs_of_task(task_id)
    }

    pub fn get(&self, job_id: &str) -> devpulse_core::store::Result<TaskJob> {
        lock(&self.store).job_get(job_id)
    }

    pub fn output(&self, job_id: &str) -> devpulse_core::store::Result<JobOutput> {
        let (job, saved) = {
            let s = lock(&self.store);
            (s.job_get(job_id)?, s.job_output(job_id)?)
        };
        let mut text = if job.status == JobStatus::Running {
            let buffered = lock(&self.live).get(job_id).cloned();
            buffered
                .or_else(|| job.output_path.as_deref().filter(|_| job.kind == "command").and_then(read_tail))
                .unwrap_or_default()
        } else {
            saved
        };
        // 截断按字符边界对齐，可能比上限少几个字节
        let truncated = text.len() + 4 > OUTPUT_LIMIT;
        keep_tail(&mut text);
        Ok(JobOutput { job, text, truncated })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use devpulse_core::model::*;
    use serde_json::json;

    fn setup() -> (JobTracker, String, String, String, Arc<Mutex<Vec<TaskJob>>>) {
        let mut store = Store::open_in_memory().unwrap();
        let d = store.create_task(&NewTask { scratch: true, ..Default::default() }).unwrap();
        let sid = d.sessions[0].id.clone();
        let turn = store.start_turn(&sid, TurnIntent::Start, "x").unwrap();
        let seen: Arc<Mutex<Vec<TaskJob>>> = Arc::default();
        let sink = seen.clone();
        let t = JobTracker::new(
            Arc::new(Mutex::new(store)),
            Arc::new(move |e: EngineEvent| {
                if let EngineEvent::JobUpdated { job, .. } = e {
                    sink.lock().unwrap().push(job);
                }
            }),
        );
        (t, d.task.id, sid, turn.id, seen)
    }

    fn job<'a>(task_id: &'a str, session_id: &'a str, turn_id: &'a str, item_key: &'a str) -> NewJob<'a> {
        NewJob { task_id, session_id, turn_id, item_key, kind: "command", title: item_key, command: item_key, background: false }
    }

    #[test]
    fn foreground_and_background_results_are_recorded_and_pushed() {
        let (t, task, sid, turn, seen) = setup();
        t.start(&job(&task, &sid, &turn, "fg"));
        t.append_output(&sid, "fg", "line1\n");
        let id = t.list(&task).unwrap()[0].id.clone();
        assert_eq!(t.output(&id).unwrap().text, "line1\n", "运行中即可看到输出");
        let (code, body) = split_exit_code("Exit code 2\nhi");
        t.finish_foreground(&sid, "fg", JobStatus::Failed, code, body);
        let out = t.output(&id).unwrap();
        assert_eq!((out.job.exit_code, out.text.as_str(), out.truncated), (Some(2), "hi", false));

        let file = std::env::temp_dir().join(format!("dp-job-{}", devpulse_core::ids::new_id()));
        std::fs::write(&file, "tick\n").unwrap();
        t.start(&job(&task, &sid, &turn, "bg"));
        t.to_background(&sid, "bg", "b1", file.to_str());
        t.finish_foreground(&sid, "bg", JobStatus::Completed, Some(0), "Command running in background");
        let bg = t.list(&task).unwrap()[0].clone();
        assert_eq!((bg.status, bg.background), (JobStatus::Running, true), "转入后台不算完成");
        assert_eq!(t.output(&bg.id).unwrap().text, "tick\n");
        std::fs::write(&file, "字".repeat(OUTPUT_LIMIT)).unwrap();
        t.finish_by_key(&sid, "b1", JobStatus::Failed, Some(3), None, Some(0));
        std::fs::remove_file(&file).unwrap();
        let out = t.output(&bg.id).unwrap();
        assert_eq!((out.job.status, out.job.exit_code, out.truncated), (JobStatus::Failed, Some(3), true));
        assert!(out.text.len() <= OUTPUT_LIMIT && out.text.ends_with('字'));
        assert_eq!(seen.lock().unwrap().last().unwrap().status, JobStatus::Failed);
    }

    #[test]
    fn turn_and_session_end_settle_leftover_jobs() {
        let (t, task, sid, turn, _) = setup();
        for k in ["a", "b"] {
            t.start(&job(&task, &sid, &turn, k));
        }
        t.finish_by_key(&sid, "a", JobStatus::Completed, Some(0), None, None);
        t.settle_turn(&sid, &turn, true);
        let running: Vec<_> = t.list(&task).unwrap().into_iter().filter(|j| j.status == JobStatus::Running).collect();
        assert_eq!(running.len(), 1);
        assert!(running[0].background, "比回合活得久的命令转为后台");
        t.settle_turn(&sid, &turn, false);
        assert_eq!(t.get(&running[0].id).unwrap().status, JobStatus::Running, "后台作业不随回合停止");
        t.settle_session(&sid);
        assert_eq!(t.get(&running[0].id).unwrap().status, JobStatus::Stopped);
    }

    #[test]
    fn acp_results_read_exit_code_and_text() {
        assert_eq!(acp_result(&json!({"rawOutput": {"exit_code": 1, "output": "e"}})), (Some(1), "e".into()));
        assert_eq!(acp_result(&json!({"rawOutput": {"metadata": {"exit": 0}, "output": "o"}})), (Some(0), "o".into()));
        assert_eq!(acp_result(&json!({"content": [{"type": "content", "content": {"text": "t"}}]})), (None, "t".into()));
    }
}
