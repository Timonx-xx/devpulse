import type { ReactNode } from "react";
import type { Task, TaskBrief } from "../api";
import { AgentMark } from "../components/AgentMark";
import { DiffCount } from "../components/DeliveryCard";
import { ProjectDot } from "../components/SessionInfo";
import { plainText, useGlance, useProgress } from "../progress";
import { liveOf, useStore } from "../store";
import { clock } from "../time";

/** 计划步骤完成数；没有计划时返回 null，不推测进度。 */
export function planProgress(plan: unknown): { done: number; total: number } | null {
  const steps = (plan as { plan?: { status?: string }[] } | null)?.plan;
  if (!Array.isArray(steps) || !steps.length) return null;
  return { done: steps.filter((s) => s.status === "completed").length, total: steps.length };
}

/** 进行中任务：Agent、用时、位置、改动去向与当前进展。 */
export function RunCard({ t, b, place, tag, now, onOpen }: { t: Task; b?: TaskBrief; place: string; tag?: ReactNode; now: number; onOpen: () => void }) {
  const live = useStore((s) => liveOf(s, t.id));
  const local = useStore((s) => !!b && b.exec_device === s.deviceId);
  const stamp = `${b?.turns}-${b?.turn_status}`;
  const progress = useProgress(t.id, local, stamp);
  const { glance } = useGlance(t.id, local, `${stamp}-${live.diffTick}`);
  const stopping = live.progress?.stage === "stopping";
  const end = stopping ? live.progress?.frozenAt ?? now : now;
  const step = stopping ? "终止中（正在回收子进程…）" : progress ? plainText(progress) : local ? "执行中" : "在其他设备上执行";
  const plan = planProgress(live.plan);
  const branch = glance?.branch ?? b?.branch;
  const target = glance?.target_ref && glance.target_ref !== branch ? glance.target_ref : null;
  return (
    <button type="button" className="run-card" onClick={onOpen}>
      <span className="rc-h"><AgentMark engine={b?.engine} /><b>{t.title}</b><time>{b?.started_at ? clock(Math.max(0, end - b.started_at)) : ""}</time></span>
      <span className="rc-p"><ProjectDot id={t.project_id} /><span>{place}</span>{tag}</span>
      {branch && <span className="rc-p"><code title={branch}>{branch}</code>{target && <><i aria-label="目标分支">→</i><code>{target}</code></>}
        {glance && glance.files > 0 && <DiffCount add={glance.additions} del={glance.deletions} />}</span>}
      <span className="rc-s" title={step}>{step}</span>
      <span className="rc-bar" {...(plan ? { role: "progressbar", "aria-label": "计划步骤", "aria-valuemin": 0, "aria-valuemax": plan.total, "aria-valuenow": plan.done } : { "aria-hidden": true })}>
        {plan && <i style={{ transform: `scaleX(${plan.done / plan.total})` }} />}
      </span>
    </button>
  );
}
