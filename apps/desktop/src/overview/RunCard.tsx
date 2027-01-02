import { useState, type CSSProperties, type ReactNode } from "react";
import type { Task, TaskBrief } from "../api";
import { agentOf } from "../agent";
import { AgentMark } from "../components/AgentMark";
import { DiffCount } from "../components/DeliveryCard";
import { Icon } from "../components/Icon";
import { plainText, useGlance, useProgress } from "../progress";
import { liveOf, useStore } from "../store";
import { clockHms } from "../time";
import { isStopped, phaseLabel, relayPhase, relayStep, stoppedHint } from "../relayTrack";
import { needsConfirmation } from "../taskGroups";
import { RelayToss } from "./RelayTrack";

/** 计划步骤完成数；没有计划时返回 null，不推测进度。 */
export function planProgress(plan: unknown): { done: number; total: number } | null {
  const steps = (plan as { plan?: { status?: string }[] } | null)?.plan;
  if (!Array.isArray(steps) || !steps.length) return null;
  return { done: steps.filter((s) => s.status === "completed").length, total: steps.length };
}

/** 进行中任务：Agent 与项目、用时、改动去向、当前进展，以及所属空间与执行设备。 */
export function RunCard({ t, b, project, place, list, now, onOpen }: { t: Task; b?: TaskBrief; project: string; place: string; list?: boolean; now: number; onOpen: () => void }) {
  const live = useStore((s) => liveOf(s, t.id));
  const agents = useStore((s) => s.agents);
  const local = useStore((s) => !!b && b.exec_device === s.deviceId);
  const stamp = `${b?.turns}-${b?.turn_status}`;
  const progress = useProgress(t.id, local, stamp);
  const { glance } = useGlance(t.id, local, `${stamp}-${live.diffTick}`);
  const stopping = live.progress?.stage === "stopping";
  const relay = b?.relay && b.relay.status !== "done" ? b.relay : null;
  const blocked = !!relay && relay.status === "running" && needsConfirmation(t, b);
  const still = !!relay && (blocked || isStopped(relay));
  const end = still ? b!.ended_at ?? now : stopping ? live.progress?.frozenAt ?? now : now;
  const step = stopping ? "终止中（正在回收子进程…）" : progress ? plainText(progress) : local ? "执行中" : "在其他设备上执行";
  const plan = planProgress(live.plan);
  const branch = glance?.branch ?? b?.branch;
  const target = glance?.target_ref && glance.target_ref !== branch ? glance.target_ref : null;
  const phase = relay && relayPhase(relay, blocked);
  const tone = phase === "broken" ? "bad" : still ? "wait" : "run";
  const chip = relay && <em className={`rl-chip ${tone}`}>接力 {relayStep(relay)} · {phaseLabel(relay, blocked)}</em>;
  const head = <span className="rc-h"><AgentMark engine={b?.engine} name={agentOf(b, agents)?.name} /><span>{project}</span></span>;
  const time = <time>{b?.started_at ? clockHms(Math.max(0, end - b.started_at)) : ""}</time>;
  if (list) return (
    <button type="button" className="run-card" title={step} onClick={onOpen}>{head}<b>{t.title}</b>{chip}<small className="rc-w">{place}</small>{time}</button>
  );
  if (relay) {
    const part = plan ? Math.round((plan.done / plan.total) * 100) : 50;
    const hint = blocked ? "有操作等待审批" : still ? stoppedHint(relay) : step;
    return (
      <button type="button" className={`run-card relay ${tone}`} onClick={onOpen}>
        <span className="rc-top"><span className="rc-h">{chip}<span>{project}</span></span>{time}</span>
        <b>{t.title}</b>
        <RelayToss relay={relay} blocked={blocked} />
        <span className="rc-s"><span title={hint}>{hint}</span><i>第 {relay.current} 棒{!still && plan ? ` · ${plan.done}/${plan.total} 步` : ""}</i></span>
        <span className={"rc-bar legs" + (!still && !stopping ? " is-flowing" : "")} aria-hidden="true">
          {relay.legs.map((_, i) => i + 1 < relay.current ? <i key={i} className="ok" /> : i + 1 === relay.current ? <i key={i} className={tone} style={{ "--part": `${part}%` } as CSSProperties} /> : <i key={i} />)}
        </span>
        <small className="rc-w">{place}</small>
      </button>
    );
  }
  const moving = local && !stopping;
  return (
    <button type="button" className="run-card" onClick={onOpen}>
      <span className="rc-top">{head}{time}</span>
      <b>{t.title}</b>
      <span className="rc-p"><Icon name="branch" size={12} /><code title={target ? `${branch} → ${target}` : branch ?? undefined}>{branch || "未建分支"}</code>
        {glance && glance.files > 0 && <DiffCount add={glance.additions} del={glance.deletions} />}</span>
      <span className="rc-s"><span title={step}>{step}</span>{plan && <i>{plan.done}/{plan.total} 步</i>}</span>
      <span
        className={"rc-bar" + (moving && !plan ? " is-indeterminate" : moving ? " is-flowing" : "")}
        {...(plan ? { role: "progressbar", "aria-label": "计划步骤", "aria-valuemin": 0, "aria-valuemax": plan.total, "aria-valuenow": plan.done } : { "aria-hidden": true })}
      >
        {plan ? Array.from({ length: plan.total }, (_, i) => <i key={i} className={i < plan.done ? "done" : i === plan.done ? "now" : ""} />) : <i />}
      </span>
      <small className="rc-w">{place}</small>
    </button>
  );
}

const LIST_KEY = "dp.runList";

/** 链路图下方的运行中任务：卡片每页 3 个，紧凑列表每页 6 个。 */
export function RunBoard({ tasks, held = 0, filter, onClear, empty, children }: { tasks: Task[]; /** tasks 末尾有几条是停下等人处理的接力，不算在运行中里 */ held?: number; filter: string | null; onClear: () => void; empty: ReactNode; children: (t: Task, list: boolean) => ReactNode }) {
  const [list, setList] = useState(() => { try { return localStorage.getItem(LIST_KEY) === "true"; } catch { return false; } });
  const [page, setPage] = useState(0);
  const size = list ? 6 : 3;
  const pages = Math.max(1, Math.ceil(tasks.length / size));
  const at = Math.min(page, pages - 1);
  const swap = () => { try { localStorage.setItem(LIST_KEY, String(!list)); } catch { /* 存储受限时只在本次生效 */ } setList(!list); setPage(0); };
  return (
    <div className="run-board" role="group" aria-label="运行中">
      <div className="run-board-h">
        {tasks.length > held && <span className="run-dots" aria-hidden="true"><i /><i /><i /></span>}
        <h3>运行中<span>{tasks.length - held}{held > 0 && ` · ${held} 条接力待处理`}</span></h3>
        {filter && <button type="button" className="run-filter" title="清除筛选" aria-label={`清除筛选：${filter}`} onClick={onClear}>{filter}<Icon name="x" size={11} /></button>}
        <span className="spacer" />
        {tasks.length > 0 && <button type="button" className="btn small" onClick={swap}>{list ? "卡片" : "紧凑列表"}</button>}
        {pages > 1 && <>
          <button type="button" className="btn small icon" aria-label="上一页" disabled={at === 0} onClick={() => setPage(at - 1)}><Icon name="chevron" size={12} className="flip" /></button>
          <span className="run-page">{at + 1} / {pages}</span>
          <button type="button" className="btn small icon" aria-label="下一页" disabled={at >= pages - 1} onClick={() => setPage(at + 1)}><Icon name="chevron" size={12} /></button>
        </>}
      </div>
      {tasks.length ? <div className={"run-cards" + (list ? " list" : "")}>{tasks.slice(at * size, at * size + size).map((t) => children(t, list))}</div> : empty}
    </div>
  );
}
