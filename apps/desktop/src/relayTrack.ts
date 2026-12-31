import type { RelayBrief, RelayBriefLeg, RelayRole } from "./api";
import { agentDisplayName } from "./agent";
import { ROLE_LABEL } from "./relay";

/** 概览与小组件共用的接力画法。只有 `running` 有动画，其余一律静止。 */
export type RelayPhase = "running" | "approval" | "waiting" | "broken" | "done";
/** ok 已交棒 · now 执棒中 · wait 等人处理 · next 待接棒 · bad 中断 · idle 未开始 */
export type NodeState = "ok" | "now" | "wait" | "next" | "bad" | "idle";
export interface TrackNode { ordinal: number; role: RelayRole; engine: string; state: NodeState }
export interface RelayTrack {
  phase: RelayPhase; current: number; total: number;
  /** 最多 3 棒：上一棒、当前棒、下一棒；其余收成两端的 +N。 */
  nodes: TrackNode[]; before: number; after: number;
  /** 毛线球所在的一段（nodes 下标）。from 为空表示只有当前棒；整体为空表示没有球。 */
  ball: { from: number | null; to: number } | null;
}

const SLOTS = 3;

/** `blocked`：当前棒里有操作等待审批。 */
export function relayPhase(r: RelayBrief, blocked = false): RelayPhase {
  if (r.status === "done") return "done";
  if (r.legs[r.current - 1]?.status === "interrupted") return "broken";
  if (r.status === "awaiting") return "waiting";
  return blocked ? "approval" : "running";
}

const stateOf = (phase: RelayPhase, i: number, at: number, last: number): NodeState => {
  if (phase === "done" || i < at) return "ok";
  if (i > at) return phase === "waiting" && i === at + 1 ? "next" : "idle";
  if (phase === "running") return "now";
  if (phase === "broken") return "bad";
  return phase === "waiting" && at < last ? "ok" : "wait";
};

export function relayTrack(r: RelayBrief, blocked = false): RelayTrack {
  const phase = relayPhase(r, blocked), total = r.legs.length, at = Math.min(Math.max(r.current, 1), total) - 1;
  const from = Math.max(0, Math.min(at - 1, total - SLOTS));
  const legs = r.legs.slice(from, from + SLOTS), here = at - from;
  const ball = phase === "running" ? { from: here > 0 ? here - 1 : null, to: here }
    : phase === "waiting" ? (here + 1 < legs.length ? { from: here, to: here + 1 } : { from: null, to: here })
      : null;
  return {
    phase, current: at + 1, total, ball, before: from, after: total - from - legs.length,
    nodes: legs.map((l, i) => ({ ordinal: from + i + 1, role: l.role, engine: l.engine, state: stateOf(phase, from + i, at, total - 1) })),
  };
}

export const isStopped = (r: RelayBrief) => relayPhase(r) === "waiting" || relayPhase(r) === "broken";

const verb = (role: RelayRole) => ROLE_LABEL[role];
/** 节点下的短标签。 */
export const nodeLabel = (n: TrackNode, r: RelayBrief): string => {
  switch (n.state) {
    case "ok": return `${verb(n.role)} ✓`;
    case "now": return `${verb(n.role)}中`;
    case "next": return "待接棒";
    case "bad": return brokenLabel(r);
    case "wait": return relayPhase(r) === "running" ? "待审批" : waitLabel(r);
    default: return `待${verb(n.role)}`;
  }
};
const brokenLabel = (r: RelayBrief) => (r.failure === "quota_exhausted" ? "额度耗尽" : "已中断");
const waitLabel = (r: RelayBrief) => (r.held ? "待处理" : "待确认");

/** 当前进行到哪一步，如「执行中」「待确认」「额度耗尽」。 */
export function phaseLabel(r: RelayBrief, blocked = false): string {
  const leg: RelayBriefLeg | undefined = r.legs[r.current - 1];
  switch (relayPhase(r, blocked)) {
    case "done": return "已完成";
    case "broken": return brokenLabel(r);
    case "waiting": return waitLabel(r);
    case "approval": return "待审批";
    default: return leg ? `${verb(leg.role)}中` : "进行中";
  }
}

export const relayStep = (r: RelayBrief) => `${r.current}/${r.legs.length}`;

/** 停下时告诉用户下一步能做什么。 */
export const stoppedHint = (r: RelayBrief) =>
  relayPhase(r) === "broken" ? "改动已保留，可换 Agent 续做" : r.held ? "已停下，点击查看原因" : r.current < r.legs.length ? "交接内容已生成，点击核对" : "最后一棒已完成，点击核对";

export const relayAria = (r: RelayBrief, blocked = false) => {
  const leg = r.legs[r.current - 1];
  return `接力第 ${r.current} 棒，共 ${r.legs.length} 棒，${leg ? `${agentDisplayName(leg.engine)} ` : ""}${phaseLabel(r, blocked)}`;
};
