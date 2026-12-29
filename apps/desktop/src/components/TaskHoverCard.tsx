import { AgentMark } from "./AgentMark";
import { sourceOf } from "../taskSource";
import { ProjectDot, SourceMark } from "./SessionInfo";
import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { openUrl } from "@tauri-apps/plugin-opener";
import { agentOf } from "../agent";
import { api, timeAgo, type Task, type TaskBrief, type TaskGlance, type TaskDetail } from "../api";
import { actions, liveOf, toastError, useStore, type Live } from "../store";
import { copyTextToClipboard } from "../diagnostics";
import { deliveryUrl } from "../remoteUrl";
import { runningStep } from "../liveStep";
import { indexProjects } from "../overview/linkModel";
import { clock } from "../time";
import { taskSignal } from "../taskGroups";
import { Icon, type IconName } from "./Icon";
import { STATUS_TEXT } from "./Status";

export const HOVER_CARD_ID = "task-hover-card";
const OPEN_MS = 350;
/** 留出从任务行移进卡片的时间。 */
const CLOSE_MS = 180;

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
  const keep = useCallback(() => clearTimeout(timer.current), []);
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
  return { target, show, leave, keep, hide };
}

type Tone = "run" | "warn" | "bad" | "ok" | "mute";
function statusOf(t: Task, b: TaskBrief | undefined, live?: Live | null): [string, Tone] {
  if (t.archived_at) return ["已归档", "mute"];
  if (t.status === "stopped") return [STATUS_TEXT.stopped, "mute"];
  if (t.status === "done") return [STATUS_TEXT.done, "mute"];
  const signal = taskSignal(t, b, live);
  if (signal === "终止中") return ["终止中", "warn"];
  if (signal === "运行中") return ["当前进展", "run"];
  if (signal === "执行失败") return ["最近错误", "bad"];
  return [signal === "等待审批" ? "等待确认" : signal ?? STATUS_TEXT[t.status], "warn"];
}

/** 卡片只放纯文本：去掉 Markdown 记号并合并空白。 */
export function plainText(md: string) {
  return md.replace(/^\s*\|?(?:\s*:?-{3,}:?\s*\|)+.*$/gm, " ").replace(/^\s*\|.*\|\s*$/gm, (r) => r.replace(/\|/g, " ")).replace(/```[^\n]*\n?/g, " ").replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/^\s*(?:#{1,6}|>|[-*+]|\d+\.)\s+/gm, "").replace(/\*\*|__|`/g, "").replace(/\s+/g, " ").trim();
}

/** 五格增删比例条。 */
function DiffStat({ add, del }: { add: number; del: number }) {
  const total = add + del;
  const a = total ? Math.min(5 - (del ? 1 : 0), Math.max(add ? 1 : 0, Math.round((add / total) * 5))) : 0;
  return <span className="dstat" aria-hidden="true">{[0, 1, 2, 3, 4].map((i) => <i key={i} className={!total ? "" : i < a ? "a" : "d"} />)}</span>;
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
  return (typeof step === "string" && step) || runningStep(live) || stream?.slice(-240) ||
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
      (value) => {
        cache.set(id, value);
        if (value) actions.cacheDiffTotal?.(id, { additions: value.additions, deletions: value.deletions });
        if (on) setGot({ id, value });
      },
      () => { if (on) { cache.delete(id); setGot({ id, failed: true }); } },
    );
    return () => { on = false; };
  }, [id, local, stamp]);
  const mine = got?.id === id ? got : null;
  return { failed: !!mine?.failed, glance: mine ? mine.value : cache.get(id) };
}

type Delivery = { tone: "dirty" | "unpushed" | "pushed" | "merged"; icon: IconName; label: string; note: string };

/** Git 四态：运行中也展示，与任务进展互不覆盖。 */
function deliveryOf(g: TaskGlance): Delivery | null {
  const own = !!g.branch && g.branch !== g.target_ref;
  switch (g.git_state) {
    case "dirty": return { tone: "dirty", icon: "gitDirty", label: `${Math.max(1, g.dirty_files ?? g.files ?? 1)} 个文件改动未提交`, note: g.commits > 0 ? `另有 ${g.commits} 次提交` : "改动只在这台电脑的工作区" };
    case "unpushed": return { tone: "unpushed", icon: "gitUnpushed", label: `${Math.max(1, g.commits_ahead ?? g.commits ?? 1)} 个本地提交待推送`, note: "只在这台电脑上，推送后其他人才能看到" };
    case "merged": return { tone: "merged", icon: "merge", label: g.target_ref ? `已合并至 ${g.target_ref}` : "已合并", note: "可以归档这个任务" };
    case "pushed": return { tone: "pushed", icon: "gitPushed", label: "已提交并推送", note: own && g.target_ref ? `还没有合并到 ${g.target_ref}` : "已与远端同步" };
    // 旧版本返回的数据没有交付状态，有提交时仍给出数量
    case undefined: return g.commits > 0 && g.last_commit ? { tone: "unpushed", icon: "gitUnpushed", label: `${g.commits} 个本地提交`, note: "" } : null;
    default: return null;
  }
}

/** 卡片内的小按钮：仅供鼠标快捷操作，不抢走任务行的焦点。 */
function CopyButton({ text, label }: { text: string; label: string }) {
  const [done, setDone] = useState(false);
  useEffect(() => {
    if (!done) return;
    const t = setTimeout(() => setDone(false), 1200);
    return () => clearTimeout(t);
  }, [done]);
  return (
    <button type="button" className="thc-act" tabIndex={-1} title={done ? "已复制" : label} aria-label={done ? "已复制" : label}
      onClick={() => { copyTextToClipboard(text).then((ok) => (ok ? setDone(true) : toastError("复制失败"))); }}>
      <Icon name={done ? "check" : "copy"} size={13} />
    </button>
  );
}

export function TaskHoverCard({ task, el, project, now, onEnter, onLeave }: {
  task: Task; el: HTMLElement; project: string; now: number;
  /** 指针移进卡片时保持打开，移出后收起。 */
  onEnter?: () => void; onLeave?: () => void;
}) {
  const brief = useStore((s) => s.briefs[task.id]);
  const live = useStore((s) => liveOf(s, task.id));
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const deviceId = useStore((s) => s.deviceId);
  const projects = useStore((s) => s.projects);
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
    const edge = el.closest(".side")?.getBoundingClientRect().right || r.right;
    const left = Math.max(8, Math.min(edge + 8, innerWidth - c.offsetWidth - 8));
    const top = Math.max(8, Math.min(r.top - 4, innerHeight - c.offsetHeight - 8));
    if (pos?.left !== left || pos.top !== top) setPos({ left, top });
  });

  const [status, tone] = statusOf(task, brief, live);
  const stoppingFrozen = status === "终止中" ? (live.progress?.frozenAt ?? now) : null;
  const started = brief?.started_at ?? live.progress?.startedAt;
  const elapsed = tone === "run" && brief?.started_at ? now - brief.started_at : stoppingFrozen != null && started ? stoppingFrozen - started : null;
  const agent = agentOf(brief, agents);
  const machine = brief ? devices[brief.exec_device] ?? (local ? "本机" : "其他设备") : "暂无会话";
  const branch = (local && glance?.branch) || brief?.branch || null;
  const commit = glance && glance.commits > 0 ? glance.last_commit : null;
  const pending = local && glance === undefined && !failed;
  const absent = !brief ? "暂无会话" : !local ? "仅在执行设备上可见" : pending ? "读取中…" : null;

  const delivery = local && glance ? deliveryOf(glance) : null;
  const target = glance?.target_ref && glance.target_ref !== branch ? glance.target_ref : null;
  const changed = local && !!glance && (glance.files > 0 || glance.additions + glance.deletions > 0);
  const stat = changed && <span className="thc-n"><b className="add">+{glance.additions}</b><b className="del">−{glance.deletions}</b><DiffStat add={glance.additions} del={glance.deletions} /></span>;
  const url = delivery ? deliveryUrl(task.project_id ? indexProjects(projects).get(task.project_id)?.remote_url : null, branch, target, delivery.tone === "pushed") : null;
  // 已结束且代码已提交时，交付信息就是结果，不再重复最后一段回复
  const settled = tone === "mute" && !!delivery && delivery.tone !== "dirty";
  const summary = (tone === "bad" && brief?.failure_message) || (settled ? null : progress && plainText(progress)) || absent;
  const branchLine = branch && (
    <div className="thc-line thc-br"><Icon name="branch" size={13} /><code className="br-c" title={branch}>{branch}</code>
      {delivery && <CopyButton text={branch} label="复制分支名" />}
      {delivery && target && <><span className="thc-to" aria-label="目标分支">→</span><code className="thc-target">{target}</code></>}
      {url && <button type="button" className="thc-act" tabIndex={-1} title={url.includes("/compare/") ? "在浏览器中对比分支" : "在浏览器中打开仓库"} aria-label={url.includes("/compare/") ? "在浏览器中对比分支" : "在浏览器中打开仓库"}
        onClick={() => { openUrl(url).catch(toastError); }}><Icon name="external" size={13} /></button>}
    </div>
  );
  const origin = sourceOf(task, brief?.source);
  const isFeishu = origin?.kind === "feishu";
  const feishuGroup = origin?.group || (origin?.name ? "飞书单聊" : "飞书来源");
  return createPortal(
    <div ref={ref} id={HOVER_CARD_ID} role="tooltip" className="thc glass" style={pos ?? { left: 0, top: 0, visibility: "hidden" }}
      onPointerEnter={onEnter} onPointerLeave={onLeave} onMouseDown={(e) => e.preventDefault()}>
      <div className="thc-h">
        <AgentMark engine={brief?.engine} />
        <div className="thc-ht">
          {isFeishu && (
            <div className="thc-feishu">
              <SourceMark source={origin} />
              <span className="thc-feishu-group">{feishuGroup}</span>
              {origin.name && <><span className="thc-feishu-sep" aria-hidden="true">·</span><span className="thc-feishu-reporter">{origin.name}</span></>}
            </div>
          )}
          <div className="thc-t">{task.title}</div>
          <div className="thc-place">{!isFeishu && <SourceMark source={origin} />}<ProjectDot id={task.project_id} /><span>{project} · {machine} · {timeAgo(task.last_activity_at)}</span></div>
        </div>
      </div>
      {!settled && (
        <div className={"thc-box " + tone}>
          <div className="thc-st">
            {tone === "bad" ? <Icon name="alert" size={14} /> : tone === "warn" ? <Icon name="shield" size={14} /> : tone === "run" ? <span className="run-dots" aria-hidden="true"><i /><i /><i /></span> : null}
            {status}
            {elapsed != null && <span className="thc-n-t">{clock(Math.max(0, elapsed))}</span>}
            {!delivery && stat}
          </div>
          {summary && <div className="thc-progress">{summary}</div>}
          {!delivery && !summary && branchLine}
        </div>
      )}
      {delivery && glance && (
        <div className={"thc-box thc-git " + delivery.tone}>
          <div className="thc-st"><Icon name={delivery.icon} size={14} /><span className="thc-label">{delivery.label}</span>{stat}</div>
          {branchLine}
          {commit && <div className="thc-line"><Icon name="commit" size={13} /><code>{commit.short}</code><span>{commit.subject}</span><CopyButton text={commit.hash} label="复制提交号" /></div>}
          {delivery.note && <div className="thc-note">{delivery.note}</div>}
        </div>
      )}
      {(agent || changed) && <div className="thc-foot">{[agent?.name, brief?.model, changed && `${glance.files} 个文件`, local && glance && glance.commits > 0 && `${glance.commits} 次提交`].filter(Boolean).join(" · ")}</div>}
    </div>,
    document.body,
  );
}
