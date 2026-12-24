import { useCallback, useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { agentOf } from "../agent";
import { api, timeAgo, type Task, type TaskBrief, type TaskGlance } from "../api";
import { useStore } from "../store";
import { clock } from "../time";
import { Icon, type IconName } from "./Icon";
import { modelName, useModels } from "./ModelPicker";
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
  switch (b?.turn_status) {
    case "running": return [b.started_at ? `运行中 ${clock(now - b.started_at)}` : "运行中", "run"];
    case "waiting_input": return ["等待确认", "warn"];
    case "failed": return ["执行失败", "bad"];
    case "interrupted": return [STATUS_TEXT.stopped, "mute"];
  }
  return [STATUS_TEXT[t.status], t.status === "attention" ? "warn" : "run"];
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
      () => { if (on) setGot({ id, failed: true }); },
    );
    return () => { on = false; };
  }, [id, local, stamp]);
  const mine = got?.id === id ? got : null;
  return { failed: !!mine?.failed, glance: mine?.value !== undefined ? mine.value : cache.get(id) };
}

export function TaskHoverCard({ task, el, project, now }: { task: Task; el: HTMLElement; project: string; now: number }) {
  const brief = useStore((s) => s.briefs[task.id]);
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const deviceId = useStore((s) => s.deviceId);
  const { models } = useModels(brief?.engine ?? "codex");
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);

  const local = !!brief && brief.exec_device === deviceId;
  const { glance, failed } = useGlance(task.id, local, `${brief?.turns}-${brief?.turn_status}`);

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
  const model = modelName(models, brief?.model);
  const branch = glance?.branch ?? brief?.branch;
  const commit = glance?.last_commit;
  const pending = local && glance === undefined && !failed;
  const absent = !brief ? "暂无会话" : !local ? "仅在执行设备上可见" : pending ? "读取中…" : failed ? "读取失败" : "没有可用的 Git 工作区";

  return createPortal(
    <div ref={ref} id={HOVER_CARD_ID} role="tooltip" className="thc glass" style={pos ?? { left: 0, top: 0, visibility: "hidden" }}>
      <div className="thc-t">{task.title}</div>
      <div className={"thc-st " + tone}><i />{status}<time>{timeAgo(task.last_activity_at)}</time></div>
      {brief?.turn_status === "failed" && brief.failure_message && <div className="thc-err">{brief.failure_message}</div>}
      <dl>
        <Line icon="folder" label="项目">{project}</Line>
        <Line icon="spark" label="Agent">
          {agent ? <><span>{agent.name}</span>{model && <em>{model}</em>}{agent.via && <em>经 {agent.via} 执行</em>}</> : <em>暂无会话</em>}
        </Line>
        {brief && !local && <Line icon="device" label="设备">{devices[brief.exec_device] ?? "其他设备"}</Line>}
        <Line icon="branch" label="分支">{branch ? <code>{branch}</code> : <em>{pending ? "读取中…" : "无"}</em>}</Line>
        <Line icon="diff" label="改动">
          {!glance ? <em>{absent}</em> : glance.files === 0 ? <em>没有改动</em> : (
            <span className="thc-n">{glance.files} 个文件<b className="add">+{glance.additions.toLocaleString()}</b><b className="del">−{glance.deletions.toLocaleString()}</b></span>
          )}
        </Line>
        <Line icon="clock" label="最近提交">
          {!glance ? <em>{absent}</em> : !commit ? <em>还没有提交</em> : (
            <>
              <span className="thc-c">{commit.subject}</span>
              <small><code>{commit.short}</code>{timeAgo(commit.committed_at)}{glance.commits > 0 ? ` · 新增 ${glance.commits} 个提交` : " · 任务开始前的提交"}</small>
            </>
          )}
        </Line>
      </dl>
    </div>,
    document.body,
  );
}

function Line({ icon, label, children }: { icon: IconName; label: string; children: ReactNode }) {
  return <div><dt><Icon name={icon} size={14} />{label}</dt><dd>{children}</dd></div>;
}
