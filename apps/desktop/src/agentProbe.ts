import type { AgentProbe, CodexProbe, ProbeState } from "./api";

/** 没探测成时的重试间隔；用尽后转为空闲复检。 */
export const RETRY_MS = [2000, 5000, 10000];
/** 未就绪时的自动复检间隔（窗口重新获得焦点时也会复检）。 */
export const RECHECK_MS = 60_000;

export function codexState(p: CodexProbe): ProbeState {
  if (p.state) return p.state;
  if (!p.found) return "not_found";
  if (!p.app_server_ok) return "unavailable";
  return p.logged_in ? "ready" : "not_logged_in";
}

export function agentState(p: AgentProbe): ProbeState {
  return p.state ?? (p.ok ? "ready" : p.found ? "unavailable" : "not_found");
}

const sleep = (ms: number) => new Promise<void>((r) => setTimeout(r, ms));

/**
 * 探测并退避重试：没探测成按 `RETRY_MS` 重试；「未登录 / 未安装」再确认一次才下结论，
 * 避免刚启动时的偶发应答。返回 null 表示中途已取消或始终没有应答。
 */
export async function probeWithRetry<P>(run: () => Promise<P>, stateOf: (p: P) => ProbeState, alive: () => boolean): Promise<P | null> {
  let last: P | null = null;
  let confirmed: ProbeState | null = null;
  for (let i = 0; alive(); i++) {
    const p = await run().catch(() => null);
    if (!alive()) return null;
    const state = p ? stateOf(p) : "unavailable";
    last = p ?? last;
    if (state === "ready" || (state !== "unavailable" && state === confirmed)) return p;
    confirmed = state;
    if (i >= RETRY_MS.length) break;
    await sleep(RETRY_MS[i]);
  }
  return alive() ? last : null;
}
