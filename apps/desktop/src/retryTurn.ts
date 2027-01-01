import { api, type Turn, type TurnItem } from "./api";
import { actions, getState } from "./store";

const STOP_WAIT_MS = 15_000;

export const turnWasReadOnly = (items: TurnItem[]) =>
  items.some((i) => i.kind === "notice" && i.payload?.type === "phase" && i.payload?.read_only === true);

const attachmentPaths = (items: TurnItem[]): string[] =>
  items.flatMap((i) => (i.kind === "notice" && i.payload?.type === "attachments" && Array.isArray(i.payload.files) ? i.payload.files : []))
    .map((f: { path?: unknown }) => f?.path)
    .filter((p): p is string => typeof p === "string" && !!p);

/** 原样重发一个回合：保留附件与只读约束，可换模型或 Agent。 */
export function retryTurn(
  taskId: string,
  turn: Turn,
  items: TurnItem[],
  to: { agent?: string | null; model?: string | null; effort?: string | null },
) {
  return api.dispatch(taskId, turn.prompt, "follow_up", attachmentPaths(items), { ...to, read_only: turnWasReadOnly(items) });
}

/** 先终止仍在运行的回合，等它真正结束再返回；否则新消息会被当成忙碌拒绝。 */
export async function stopTurn(taskId: string, turnId: string) {
  actions.markStopping?.(taskId);
  try {
    await api.interrupt(taskId);
  } catch (e) {
    actions.clearStopping?.(taskId);
    throw e;
  }
  const until = Date.now() + STOP_WAIT_MS;
  while (Date.now() < until) {
    if (getState().details[taskId]?.turns.find((t) => t.id === turnId)?.ended_at) return;
    await new Promise((r) => setTimeout(r, 200));
  }
  throw new Error("任务还在终止，请稍后再点重试");
}
