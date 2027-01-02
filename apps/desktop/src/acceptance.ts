import type { AcceptanceBrief, HookFinding, TaskStatus } from "./api";
import { getState } from "./store";

export type AcceptanceTone = "ok" | "warn" | "run" | "mute";

/** 核验任务的统一状态文案；普通任务返回 null，由各处沿用原来的说法。 */
export function acceptanceStatus(a: AcceptanceBrief | null | undefined, task?: TaskStatus): { label: string; tone: AcceptanceTone } | null {
  if (!a || a.state === "running") return null;
  // 停止有自己的说法，未通过项在清单里看
  if (task === "stopped") return null;
  return { label: a.headline, tone: a.state === "verifying" ? "run" : a.state === "gap" || a.stale ? "warn" : a.state === "passed" ? "ok" : "mute" };
}

/** 一轮执行结束不等于任务完成：开了核验的任务不说「已完成」。 */
export const turnDoneText = (a: AcceptanceBrief | null | undefined) => (a ? "本轮执行结束" : "已完成");

/** 核验还没通过（通过后又改动的也算）。 */
export const acceptanceOpen = (a: AcceptanceBrief | null | undefined) => !!a && (a.stale || (a.state !== "passed" && a.state !== "accepted"));

/** 合并确认框里的核验提醒；不阻断合并。 */
export function acceptanceFindings(taskId: string | null | undefined): HookFinding[] {
  const a = taskId ? getState().briefs?.[taskId]?.acceptance : null;
  return a && acceptanceOpen(a) ? [{ level: "warn", rule: "acceptance", message: a.state === "running" ? "这个任务还没有核验" : `${a.headline}，合并不代表核验通过` }] : [];
}

/** 代码与分支页按分支名找到对应的核验任务。 */
export function acceptanceTaskForBranch(projectId: string | null | undefined, branch: string): string | null {
  const { briefs, tasks } = getState();
  return tasks.find((t) => t.project_id === projectId && !t.archived_at && briefs?.[t.id]?.branch === branch && briefs[t.id].acceptance)?.id ?? null;
}
