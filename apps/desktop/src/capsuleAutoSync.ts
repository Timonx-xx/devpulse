import { relayOpen, stripHandoff } from "./relay";
import { api, errText, type TaskDetail, type Turn } from "./api";

export interface CapsuleAutoSyncRecord {
  capsuleId: string;
  capsuleNo?: number | null;
  spaceId: string;
  turnId: string;
  mode: "done" | "analysis_comment";
  status: "synced" | "failed";
  summary: string;
  error?: string;
  at: number;
}

const SYNCED_KEY_PREFIX = "dp.capsuleTurnSynced.";
const inFlightTurns = new Set<string>();
const lastSyncByTask = new Map<string, CapsuleAutoSyncRecord>();
const listeners = new Set<() => void>();

function notify() {
  listeners.forEach((fn) => fn());
}

export function subscribeCapsuleAutoSync(fn: () => void): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

export function getCapsuleAutoSync(taskId: string): CapsuleAutoSyncRecord | null {
  return lastSyncByTask.get(taskId) ?? null;
}

export function resetCapsuleAutoSyncForTest() {
  inFlightTurns.clear();
  lastSyncByTask.clear();
}

function isTurnAlreadySynced(turnId: string): boolean {
  try {
    return typeof localStorage !== "undefined" && localStorage.getItem(SYNCED_KEY_PREFIX + turnId) === "1";
  } catch {
    return false;
  }
}

function markTurnSynced(turnId: string) {
  try {
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(SYNCED_KEY_PREFIX + turnId, "1");
    }
  } catch {
    // 忽略无痕模式/配额异常
  }
}

/** 从本回合条目中提取最新的 Agent 回复摘要（用于自动回写胶囊与飞书完成说明）。 */
export function extractTurnSummary(detail: TaskDetail, turnId: string, maxChars = 800): string {
  const msgs = detail.items.filter(
    (it) => it.turn_id === turnId && it.kind === "agent_message" && typeof it.payload?.text === "string" && it.payload.text.trim().length > 0,
  );
  const raw = msgs.length > 0 ? stripHandoff(msgs[msgs.length - 1].payload.text).trim() : "";
  if (!raw) return "本机任务回合已执行完成";
  if (raw.length <= maxChars) return raw;
  return `${raw.slice(0, maxChars).trimEnd()}…`;
}

/** 判断指定回合是否为只读分析阶段。 */
export function isReadOnlyAnalysisTurn(detail: TaskDetail, turnId: string): boolean {
  return detail.items.some(
    (it) => it.turn_id === turnId && it.kind === "notice" && it.payload?.type === "phase" && it.payload?.read_only === true,
  );
}

/**
 * 当关联了团队胶囊（`source.capsule_id` + `source.space_id`）的任务回合成功完成时，
 * 自动将本回合 Agent 摘要回写至团队中心胶囊：
 * - 正常执行回合：推进胶囊状态为 `done` 并附带完成说明（触发 Hub 多维表/评论/群卡片回写）；
 * - 只读分析回合：将分析结论以评论形式回写胶囊，不提前关单；
 * - 按 `turn_id` 严格幂等去重，离线或接口报错时记录失败态供任务页一键重试。
 */
export async function syncCompletedTurnToCapsule(
  taskId: string,
  turn: Turn,
  detailOverride?: TaskDetail | null,
  opts?: { force?: boolean; relayDone?: boolean; onToast?: (title: string, body: string, level: "success" | "warn") => void },
): Promise<CapsuleAutoSyncRecord | null> {
  if (turn.status !== "completed" || !turn.ended_at) return null;
  // 接力末棒的回合事件可能还在处理中，完成回写不能被它挡掉
  if (!opts?.force && ((!opts?.relayDone && inFlightTurns.has(turn.id)) || isTurnAlreadySynced(turn.id))) {
    return lastSyncByTask.get(taskId) ?? null;
  }

  inFlightTurns.add(turn.id);
  try {
    const detail = detailOverride ?? (await api.taskDetail(taskId).catch(() => null));
    if (detail?.sessions?.some(s=>s.engine?.startsWith("bot:")) || detail?.source?.kind==="private_bot") return null;
    const src = detail?.source;
    const capsuleId = src?.capsule_id?.trim();
    const spaceId = src?.space_id?.trim();
    if (!detail || !capsuleId || !spaceId) return null;

    // 赛马各路共用同一胶囊：只有选定的方案才回写
    const lane = opts?.force ? undefined : (await Promise.resolve(api.raceMemberships?.()).catch(() => undefined))?.[taskId];
    if (lane && lane.status !== "abandoned" && lane.disposition !== "winner") return null;

    // 接力里的一棒不是最终结果，整条完成后由 syncRelayResultToCapsule 回写
    const relay = opts?.force || opts?.relayDone ? undefined : await Promise.resolve(api.relayView?.(taskId)).catch(() => undefined);
    if (relay && (relayOpen(relay.chain?.status) || relay.chain?.legs?.some((l) => l.turn_id === turn.id))) return null;

    const capsuleNo = src?.capsule_no ?? null;
    const label = capsuleNo ? `#H-${capsuleNo}` : "关联胶囊";
    const summary = extractTurnSummary(detail, turn.id);
    const readOnly = isReadOnlyAnalysisTurn(detail, turn.id);
    const mode: "done" | "analysis_comment" = readOnly ? "analysis_comment" : "done";

    try {
      if (readOnly) {
        await api.hub("POST", `/api/capsules/${capsuleId}/comments`, { body: `只读分析结论：\n${summary}` }, spaceId);
      } else {
        await api.hub("POST", `/api/capsules/${capsuleId}/status`, { status: "done", note: summary }, spaceId);
      }
      markTurnSynced(turn.id);
      const rec: CapsuleAutoSyncRecord = {
        capsuleId,
        capsuleNo,
        spaceId,
        turnId: turn.id,
        mode,
        status: "synced",
        summary,
        at: Date.now(),
      };
      lastSyncByTask.set(taskId, rec);
      notify();
      opts?.onToast?.(
        readOnly ? `已将分析结论同步至 ${label}` : `已自动完成并回写 ${label}`,
        readOnly ? "胶囊保持处理中，可继续执行修改" : "摘要已写入协作胶囊并触发飞书状态回写",
        "success",
      );
      return rec;
    } catch (e) {
      const msg = errText(e);
      // 若胶囊本身已被完成或取消（403/409），不再重复报错重试
      if (!readOnly && (msg.includes("当前状态或收发身份不允许此操作") || msg.includes("409"))) {
        markTurnSynced(turn.id);
        return null;
      }
      const rec: CapsuleAutoSyncRecord = {
        capsuleId,
        capsuleNo,
        spaceId,
        turnId: turn.id,
        mode,
        status: "failed",
        summary,
        error: msg,
        at: Date.now(),
      };
      lastSyncByTask.set(taskId, rec);
      notify();
      opts?.onToast?.(`自动回写 ${label} 暂未成功`, `${msg}（可在任务页顶部点击重试）`, "warn");
      return rec;
    }
  } finally {
    inFlightTurns.delete(turn.id);
  }
}

/** 整条接力完成后回写一次。末棒多为只读检查，按正式结果回写，而不是分析评论。 */
export async function syncRelayResultToCapsule(taskId: string, onToast?: (title: string, body: string, level: "success" | "warn") => void) {
  const detail = await api.taskDetail(taskId).catch(() => null);
  const turn = detail?.turns.filter((t) => t.status === "completed").at(-1);
  if (!detail || !turn) return null;
  const items = detail.items.filter((i) => !(i.turn_id === turn.id && i.kind === "notice" && i.payload?.type === "phase"));
  return syncCompletedTurnToCapsule(taskId, turn, { ...detail, items }, { relayDone: true, onToast });
}
