import { AgentMark } from "./AgentMark";
import { sourceOf } from "../taskSource";
import { ProjectDot, SourceMark } from "./SessionInfo";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { agentOf } from "../agent";
import { api, timeAgo, type Task, type TaskBrief, type TaskGlance, type TaskDetail } from "../api";
import { liveOf, useStore } from "../store";
import { clock } from "../time";
import { taskSignal } from "../taskGroups";
import { STATUS_TEXT } from "./Status";

export const HOVER_CARD_ID = "task-hover-card";
const OPEN_MS = 350;
const CLOSE_MS = 80;

/** 悬停意图：首次停留片刻才出现，已打开时在条目间即时切换。 */
export function useHoverCard() {
  const [target, setTarget] = useState<{ id: string; el: HTMLElement } | null>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const open = useRef(false);
  open.current = !!target;

  const show = useCallback((id: string, el: HTMLElement, now = false) => {
    clearTimeout(timer.current);
    if (now || open.current) setTarget({ id, el });
    else timer.current = setTimeout(() => setTarget({ id, el }), OPEN_MS);
  }, []);
  const leave = useCallback(() => {
    clearTimeout(timer.current);
    timer.current = setTimeout(() => setTarget(null), CLOSE_MS);
  }, []);
  const hide = useCallback(() => {
    clearTimeout(timer.current);
    setTarget(null);
  }, []);

  useEffect(() => () => clearTimeout(timer.current), []);
  useEffect(() => {
    if (!target) return;
    const key = (e: KeyboardEvent) => { if (e.key === "Escape") hide(); };
    window.addEventListener("keydown", key);
    window.addEventListener("blur", hide);
    window.addEventListener("resize", hide);
    return () => {
      window.removeEventListener("keydown", key);
      window.removeEventListener("blur", hide);
      window.removeEventListener("resize", hide);
    };
  }, [target, hide]);
  return { target, show, leave, hide };
}

type Tone = "run" | "warn" | "bad" | "ok" | "mute";
function statusOf(t: Task, b: TaskBrief | undefined, now: number): [string, Tone] {
  if (t.archived_at) return ["已归档", "mute"];
  if (t.status === "stopped") return [STATUS_TEXT.stopped, "mute"];
  if (t.status === "done") return [STATUS_TEXT.done, "ok"];
  const signal = taskSignal(t, b);
  if (signal === "运行中") return [b?.started_at ? `运行中 ${clock(now - b.started_at)}` : signal, "run"];
  return [signal ?? STATUS_TEXT[t.status], signal === "执行失败" ? "bad" : "warn"];
}

function lastReply(detail: TaskDetail) {
  const turn = detail.turns.at(-1);
  const reply = detail.items.findLast((i) => i.turn_id === turn?.id && i.kind === "agent_message" && typeof i.payload?.text === "string");
  return reply?.payload.text.trim().slice(0, 240) as string | undefined;
}

function useProgress(id: string, local: boolean, stamp: string) {
  const live = useStore((s) => liveOf(s, id));
  const detail = useStore((s) => s.details[id]);
  const [reply, setReply] = useState<{ key: string; text?: string }>();
  const key = id + ":" + stamp;
  useEffect(() => {
    if (!local || detail) return;
    let active = true;
    api.taskDetail(id).then((d) => {
      if (active) setReply({ key, text: lastReply(d) });
    }).catch(() => { /* 仍可显示工作区概况 */ });
    return () => { active = false; };
  }, [id, key, local, detail]);
  if (!local) return;
  const plan = live.plan?.plan;
  const step = Array.isArray(plan) && plan.find((p) => p.status === "inProgress")?.step;
  const stream = Object.values(live.deltas).findLast((d) => d.kind === "agent")?.text;
  return (typeof step === "string" && step) || stream?.slice(-240) ||
    (detail ? lastReply(detail) : reply?.key === key ? reply.text : undefined);
}

/** 上次读到的结果，再次悬停时先显示旧值再刷新，避免闪动。 */
const cache = new Map<string, TaskGlance | null>();

function useGlance(id: string, local: boolean, stamp: string) {
  const [got, setGot] = useState<{ id: string; value?: TaskGlance | null; failed?: boolean } | null>(null);
  useEffect(() => {
    if (!local) return;
    let on = true;
    api.taskGlance(id).then(
      (value) => { cache.set(id, value); if (on) setGot({ id, value }); },
      () => { if (on) { cache.delete(id); setGot({ id, failed: true }); } },
    );
    return () => { on = false; };
  }, [id, local, stamp]);
  const mine = got?.id === id ? got : null;
  return { failed: !!mine?.failed, glance: mine ? mine.value : cache.get(id) };
}

export function TaskHoverCard({ task, el, project, now }: { task: Task; el: HTMLElement; project: string; now: number }) {
  const brief = useStore((s) => s.briefs[task.id]);
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const deviceId = useStore((s) => s.deviceId);
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);

  const local = !!brief && brief.exec_device === deviceId;
  const stamp = `${brief?.turns}-${brief?.turn_status}`;
  const { glance, failed } = useGlance(task.id, local, stamp);
  const progress = useProgress(task.id, local, stamp);

  // 内容异步到达会改变高度，每次渲染后按实际尺寸重新贴边
  useLayoutEffect(() => {
    const c = ref.current!;
    const r = el.getBoundingClientRect();
    const left = Math.max(8, Math.min(r.right + 12, innerWidth - c.offsetWidth - 8));
    const top = Math.max(8, Math.min(r.top - 4, innerHeight - c.offsetHeight - 8));
    if (pos?.left !== left || pos.top !== top) setPos({ left, top });
  });

  const [status, tone] = statusOf(task, brief, now);
  const agent = agentOf(brief, agents);
  const machine = brief ? devices[brief.exec_device] ?? (local ? "本机" : "其他设备") : "暂无会话";
  const branch = (local && glance?.branch) || brief?.branch;
  const commit = glance?.last_commit;
  const pending = local && glance === undefined && !failed;
  const absent = !brief ? "暂无会话" : !local ? "仅在执行设备上可见" : pending ? "读取中…" : null;

  const summary = (tone === "bad" && brief?.failure_message) || progress || absent;
  return createPortal(
    <div ref={ref} id={HOVER_CARD_ID} role="tooltip" className="thc glass" style={pos ?? { left: 0, top: 0, visibility: "hidden" }}>
      <div className="thc-t">{task.title}</div>
      <div className="thc-place"><SourceMark source={sourceOf(task, brief?.source)} /><ProjectDot id={task.project_id} />{project} · {machine}</div>
      <div className={"thc-st " + tone}><i />{status}<time>{timeAgo(task.last_activity_at)}</time></div>
      {summary && <div className="thc-progress">{summary}</div>}
      {local && glance && glance.commits > 0 && commit && <div className="thc-meta">最近提交 · {commit.short} {commit.subject}</div>}
      {agent && <div className="thc-meta"><AgentMark engine={brief?.engine} />{[agent.name, brief?.model, branch].filter(Boolean).join(" · ")}</div>}
      {local && glance && <div className="thc-n">
        {glance.files} 个文件<b className="add">+{glance.additions.toLocaleString()}</b><b className="del">−{glance.deletions.toLocaleString()}</b>
        {glance.commits > 0 && <> · {glance.commits} 次提交</>}
      </div>}
    </div>,
    document.body,
  );
}
