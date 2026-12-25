import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, errText, type JobOutput, type JobStatus, type TaskJob } from "../api";
import { toastError } from "../store";
import { clock, useNow } from "../time";
import { Icon, type IconName } from "./Icon";

const STATUS: Record<JobStatus, string> = { running: "运行中", completed: "已完成", failed: "失败", stopped: "已停止" };
const MARK: Record<Exclude<JobStatus, "running">, IconName> = { completed: "check", failed: "x", stopped: "stop" };
const KIND: Record<string, string> = { command: "Shell", subagent: "子智能体" };
const COUNT: [JobStatus, string][] = [["running", "个执行中"], ["failed", "个失败"], ["stopped", "个已停止"], ["completed", "个已完成"]];

/** 去掉 `zsh -lc '…'` 之类的外壳，只留实际命令。 */
export function shortCmd(c: string) {
  const m = /^\S*(?:zsh|bash|sh|pwsh|powershell)(?:\.exe)?\s+-\w*c\s+(['"])([\s\S]*)\1$/.exec(c ?? "");
  return m ? m[2] : c;
}

/** 去掉终端控制符；被回车覆盖的进度行只留最后一次。 */
export function plainOutput(s: string) {
  return s
    .replace(/\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001b\[[0-9;?]*[ -/]*[@-~]/g, "")
    .replace(/\r\n/g, "\n")
    .replace(/[^\n]*\r(?=[^\n])/g, "");
}

export function jobSummary(jobs: TaskJob[]) {
  if (jobs.length === 0) return "";
  if (jobs.every((j) => j.status === "completed")) return "全部完成";
  return COUNT.map(([s, label]) => [jobs.filter((j) => j.status === s).length, label] as const)
    .filter(([n]) => n > 0).map(([n, label]) => `${n} ${label}`).join(" · ");
}

const titleOf = (j: TaskJob) => j.title || shortCmd(j.command).split("\n")[0] || KIND[j.kind] || "作业";
const resultOf = (j: TaskJob) => j.status === "failed" && j.exit_code != null ? `失败（退出码 ${j.exit_code}）` : STATUS[j.status];
const elapsed = (j: TaskJob, now: number) => clock((j.ended_at ?? now) - j.started_at);

function Mark({ status }: { status: JobStatus }) {
  return <span className={"job-mark " + status}>{status === "running" ? <span className="spin" /> : <Icon name={MARK[status]} size={status === "stopped" ? 11 : 14} />}</span>;
}

function Row({ job, now, onOpen }: { job: TaskJob; now: number; onOpen: () => void }) {
  return (
    <button className="job-row" onClick={onOpen} title={shortCmd(job.command)} aria-label={`${titleOf(job)}，${resultOf(job)}`}>
      <Mark status={job.status} />
      <span className="job-t">{titleOf(job)}</span>
      {job.background && <em>后台</em>}
      {job.status === "failed" && <small className="bad">{job.exit_code != null ? `退出码 ${job.exit_code}` : "失败"}</small>}
      <time>{elapsed(job, now)}</time>
    </button>
  );
}

function Section({ label, jobs, now, onOpen }: { label: string; jobs: TaskJob[]; now: number; onOpen: (id: string) => void }) {
  const [open, setOpen] = useState(true);
  if (jobs.length === 0) return null;
  return (
    <section>
      <button className="job-sec" aria-expanded={open} onClick={() => setOpen(!open)}>
        {label}<span>{jobs.length}</span><Icon name="chevron" size={11} className="chev" />
      </button>
      {open && jobs.map((j) => <Row key={j.id} job={j} now={now} onOpen={() => onOpen(j.id)} />)}
    </section>
  );
}

function CopyButton({ text }: { text: string }) {
  const [done, setDone] = useState(false);
  return <button className="link small" disabled={!text} onClick={() => navigator.clipboard.writeText(text).then(() => { setDone(true); setTimeout(() => setDone(false), 1600); }).catch(toastError)}>{done ? "已复制" : "复制"}</button>;
}

function Detail({ job, now }: { job: TaskJob; now: number }) {
  const [out, setOut] = useState<JobOutput | null>(null);
  const [error, setError] = useState("");
  const [full, setFull] = useState(false);
  const pre = useRef<HTMLPreElement>(null);
  const stick = useRef(true);
  const running = job.status === "running";

  // 运行中每秒取一次新输出，结束后再取一次最终结果
  useEffect(() => {
    let alive = true;
    let timer: ReturnType<typeof setTimeout>;
    const load = () => api.taskJobOutput(job.id)
      .then((o) => { if (alive) { setOut(o); setError(""); } }, (e) => { if (alive) setError(errText(e)); })
      .finally(() => { if (alive && running) timer = setTimeout(load, 1000); });
    load();
    return () => { alive = false; clearTimeout(timer); };
  }, [job.id, job.status]);

  const text = plainOutput(out?.text ?? "");
  useLayoutEffect(() => {
    if (pre.current && stick.current) pre.current.scrollTop = pre.current.scrollHeight;
  }, [text]);

  const cmd = shortCmd(job.command);
  const long = cmd.length > 240 || cmd.split("\n").length > 6;
  return (
    <div className="job-detail">
      <div className="job-d-t"><Mark status={job.status} /><b>{titleOf(job)}</b></div>
      <div className="job-meta">
        <span className={job.status}>{resultOf(job)}</span>
        <span>{KIND[job.kind] ?? job.kind}{job.background ? " · 后台" : ""}</span>
        <span>用时 {elapsed(job, now)}</span>
        <span>{new Date(job.started_at).toLocaleTimeString("zh-CN", { hour12: false })} 启动</span>
      </div>
      <h4>{job.kind === "subagent" ? "任务说明" : "执行命令"}<CopyButton text={cmd} /></h4>
      <pre className={"out job-cmd" + (long && !full ? " cut" : "")}>{cmd}</pre>
      {long && <button className="link small" aria-expanded={full} onClick={() => setFull(!full)}>{full ? "收起" : "展开全文"}</button>}
      <h4>输出<CopyButton text={text} /></h4>
      {out?.truncated && <p className="muted small">输出较长，仅显示末尾部分</p>}
      <pre
        ref={pre} className="out job-out" aria-live="off"
        onScroll={(e) => { const el = e.currentTarget; stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 24; }}
      >{error || text || <span className="muted">{out ? "暂无输出" : "读取中…"}</span>}</pre>
    </div>
  );
}

export function JobsPanel({ taskId, jobs, foreign, onClose }: { taskId: string; jobs: TaskJob[] | undefined; foreign: boolean; onClose: () => void }) {
  const [openId, setOpenId] = useState<string | null>(null);
  const [confirming, setConfirming] = useState(false);
  const [busy, setBusy] = useState(false);
  const list = jobs ?? [];
  const live = list.filter((j) => j.status === "running");
  const now = useNow(live.length > 0);
  const job = list.find((j) => j.id === openId);

  useEffect(() => {
    if (!confirming) return;
    const t = setTimeout(() => setConfirming(false), 4000);
    return () => clearTimeout(t);
  }, [confirming]);

  const stop = async (id?: string) => {
    setBusy(true);
    setConfirming(false);
    try {
      await api.taskJobStop(taskId, id);
    } catch (e) {
      toastError(e, "停止失败");
    } finally {
      setBusy(false);
    }
  };

  return (
    <aside className="sidepanel jobs-panel" aria-label="后台任务">
      <div className="sp-h">
        {job
          ? <button className="job-back" onClick={() => setOpenId(null)}><Icon name="chevron" size={13} />全部后台任务</button>
          : <b>后台任务</b>}
        <div className="spacer" />
        {job?.status === "running" && <button className="btn small" disabled={busy} title={job.background ? "停止这个后台任务" : "与会话共用停止信号"} onClick={() => stop(job.id)}>停止</button>}
        {!job && live.length > 0 && (confirming
          ? <button className="btn small danger" disabled={busy} onClick={() => stop()}>确认停止 ({live.length})</button>
          : <button className="btn small" disabled={busy} onClick={() => setConfirming(true)}>全部停止</button>)}
        <button className="btn icon ghost" title="收起后台任务" aria-label="收起后台任务" onClick={onClose}><Icon name="x" /></button>
      </div>
      {job ? <Detail key={job.id} job={job} now={now} /> : (
        <div className="job-list">
          {list.length > 0 && <div className="job-sum" role="status">{jobSummary(list)}</div>}
          <Section label="运行中" jobs={live} now={now} onOpen={setOpenId} />
          <Section label="已完成" jobs={list.filter((j) => j.status !== "running")} now={now} onOpen={setOpenId} />
          {list.length === 0 && (
            <div className="job-empty">
              <Icon name="layers" size={24} />
              {foreign
                ? <><b>作业记录只保存在执行设备上</b><span>请到执行设备查看命令与输出</span></>
                : jobs ? <><b>还没有后台任务</b><span>Agent 运行命令或派出子智能体后会显示在这里</span></> : <span>读取中…</span>}
            </div>
          )}
        </div>
      )}
    </aside>
  );
}
