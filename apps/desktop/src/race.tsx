import { api, type RaceEntryScorecard, type RaceMembership } from "./api";
import { syncCompletedTurnToCapsule } from "./capsuleAutoSync";
import { confirmDialog } from "./components/Modals";
import type { ModelChoice } from "./modelChoice";
import { newSlotId, RATIO, slotOfTask, slotsOf, taskIdsOf, type SplitWorkspace } from "./splitLayout";
import { actions, getState, toast, toastError } from "./store";

export const MAX_LANES = 4;

export interface RaceLane { key: string; engine: string; choice: ModelChoice }

let seq = 0;
export const newLane = (engine: string, choice: ModelChoice): RaceLane => ({ key: `lane-${++seq}`, engine, choice });

/** 放弃后的赛马等同普通任务，不再展示归属。 */
export const liveRace = (m: RaceMembership | undefined) => (m && m.status !== "abandoned" ? m : undefined);
export const raceOpen = (status: string | undefined) => status === "running" || status === "ready_to_pick" || status === "all_failed";

export function raceWorkspace(raceId: string, ids: string[]): SplitWorkspace {
  const cell = (id: string) => ({ id: newSlotId(), content: { kind: "task" as const, id } });
  const cells = ids.slice(0, MAX_LANES).map(cell);
  // 两路、三路各占一列；四路按 1 2 / 3 4 排成两行两列
  const groups = cells.length <= 3 ? cells.map((c) => [c]) : [[cells[0], cells[2]], [cells[1], cells[3]]];
  const columns = groups.map((rows) => ({ rowRatio: RATIO.def, rows }));
  const thirds = columns.length === 3 ? { columnRatio: 1 / 3, columnRatio2: 2 / 3 } : { columnRatio: RATIO.def };
  return { columns, ...thirds, focusedId: cells[0].id, maximizedId: null, raceId };
}

/** 并排打开一场赛马，各路全部同屏；`prefer` 是打开后聚焦的那一路。 */
export async function openRace(raceId: string, prefer?: string) {
  const split = getState().split;
  try {
    const { entries } = await api.raceDetail(raceId);
    const ids = entries.map((e) => e.task_id);
    if (ids.length < 2) return ids[0] && actions.go({ kind: "task", id: ids[0] });
    if (split?.raceId === raceId && slotsOf(split).length === ids.length && ids.every((id) => taskIdsOf(split).includes(id))) actions.openSplit(split);
    else actions.openSplit(raceWorkspace(raceId, ids));
    const at = prefer && slotOfTask(getState().split, prefer);
    if (at) actions.focusSlot(at.id);
    ids.forEach((id) => void actions.loadDetail(id));
  } catch (e) {
    toastError(e, "打开赛马失败");
  }
}

/** 切到某一路：已在屏上只移动焦点，否则换进当前窗格。 */
export function showLane(taskId: string) {
  const { split } = getState();
  const at = slotOfTask(split, taskId);
  if (split && !at) actions.replaceSlot(split.focusedId, { kind: "task", id: taskId });
  else if (at) actions.focusSlot(at.id);
  else actions.go({ kind: "task", id: taskId });
  void actions.loadDetail(taskId);
}

const feishuKey = (raceId: string) => `dp.raceFeishu.${raceId}`;
export function rememberRaceFeishu(raceId: string, itemId: string) {
  try { localStorage.setItem(feishuKey(raceId), itemId); } catch { /* 存储受限时只影响事项改挂到胜出任务 */ }
}

/** 胜者确定后才把结果写回飞书事项与团队胶囊，且只写一次。 */
async function writeBack(raceId: string, taskId: string) {
  let item: string | null = null;
  try { item = localStorage.getItem(feishuKey(raceId)); } catch { /* 忽略 */ }
  if (item) await api.feishuSetItemStatus(item, "converted", taskId).catch(() => {});
  const detail = await api.taskDetail(taskId).catch(() => null);
  const turn = detail?.turns.filter((t) => t.status === "completed").at(-1);
  if (detail && turn) await syncCompletedTurnToCapsule(taskId, turn, detail, { onToast: (t, b, l) => toast(t, b, l, taskId) });
}

/** 记录胜者并询问是否清理落选方案。`target` 为空表示未合并，仅选定。 */
export async function settleRace(raceId: string, taskId: string, merged: { target: string | null; undoRef: string | null }) {
  try {
    const d = await api.racePickWinner(raceId, taskId, merged.target, merged.undoRef);
    await actions.refreshRaces();
    void writeBack(raceId, taskId);
    const losers = d.entries.filter((e) => e.disposition === "discarded" && !e.archived).length;
    if (losers) await cleanupLosers(raceId, losers);
  } catch (e) {
    toastError(e, "记录胜出方案失败");
  }
}

export async function cleanupLosers(raceId: string, count: number) {
  const ok = await confirmDialog(
    "清理落选方案？",
    <p>归档其余 {count} 个方案并释放工作区目录。未提交的改动会先存到各自分支，之后可以找回；被 Git 忽略的文件（如依赖和构建产物）不保留。</p>,
    { okText: `归档 ${count} 个落选方案` },
  );
  if (!ok) return;
  try {
    const r = await api.raceCleanupLosers(raceId);
    if (r.kept.length) toast(`有 ${r.kept.length} 个落选方案未清理`, r.kept.map((k) => `#${k.ordinal} ${k.reason}`).join("；"), "warn");
    else toast(`已归档 ${r.cleaned} 个落选方案`, r.snapshots ? "未提交的改动已存到各自分支" : undefined, "success");
  } catch (e) {
    toastError(e, "清理落选方案失败");
  }
  await actions.refreshRaces();
}

export const entryState = (e: RaceEntryScorecard): { text: string; tone: "run" | "wait" | "ok" | "bad" | "idle" } =>
  e.disposition === "winner" ? { text: "已选定", tone: "ok" }
    : e.disposition === "discarded" ? { text: e.archived ? "已归档" : "落选", tone: "idle" }
      : e.busy && e.task_status === "attention" ? { text: "等待审批", tone: "wait" }
      : e.busy ? { text: "运行中", tone: "run" }
        : e.turn_status === "completed" ? { text: "已完成", tone: "ok" }
          : e.turn_status === "failed" ? { text: "失败", tone: "bad" }
            : { text: "已停止", tone: "idle" };
