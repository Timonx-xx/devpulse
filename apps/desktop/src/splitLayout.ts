import type { View } from "./store";

/** 主窗口分屏：手动拆分最多 2 列 × 2 行，三路赛马用 3 列并排。只有一个窗格时整个状态为 null，界面与不分屏一致。 */
export const MAX_PANES = 4;
export const RATIO = { min: 0.28, max: 0.72, def: 0.5 } as const;
/** 两列并排时，窗口窄于此宽度自动收起左栏。 */
export const NARROW_WITH_COLUMNS = 1220;

export type CanvasView = Extract<View, { kind: "task" | "new" }>;
export type SlotContent = CanvasView | { kind: "picker" };
export type SplitDirection = "left" | "right" | "up" | "down";

export interface SplitSlot { id: string; content: SlotContent }
export interface SplitColumn {
  /** 列内上下两格的高度比，取上格 */
  rowRatio: number;
  rows: SplitSlot[];
}
export interface SplitWorkspace {
  columns: SplitColumn[];
  /** 第一条竖分隔线的位置（占主区宽度的比例） */
  columnRatio: number;
  /** 三列并排时第二条竖分隔线的位置 */
  columnRatio2?: number;
  focusedId: string;
  /** 临时铺满主区的窗格 */
  maximizedId: string | null;
  /** 正在并排展示的赛马 */
  raceId: string | null;
}
export interface SlotBox { id: string; index: number; left: number; top: number; width: number; height: number }

export const clampRatio = (r: number) => (Number.isFinite(r) ? Math.min(RATIO.max, Math.max(RATIO.min, r)) : RATIO.def);

/** 三列时每列的最小宽度占比 */
const MIN_THIRD = 0.2;
const clampIn = (v: number | undefined, lo: number, hi: number, def: number) => (typeof v === "number" && Number.isFinite(v) ? Math.min(hi, Math.max(lo, v)) : def);

/** 各列的左边界与最后的右边界，取值 0–1。 */
export function columnEdges(ws: Pick<SplitWorkspace, "columns" | "columnRatio" | "columnRatio2">): number[] {
  if (ws.columns.length < 2) return [0, 1];
  return ws.columns.length === 2 ? [0, ws.columnRatio, 1] : [0, ws.columnRatio, ws.columnRatio2 ?? 2 / 3, 1];
}

/** 拖动第 `edge` 条竖分隔线（从 1 数起）；`at` 为空时恢复均分。 */
export function moveEdge(ws: SplitWorkspace, edge: number, at: number | null): SplitWorkspace {
  if (ws.columns.length < 3) return { ...ws, columnRatio: at === null ? RATIO.def : clampRatio(at) };
  const [, a, b] = columnEdges(ws);
  if (at === null) return { ...ws, columnRatio: 1 / 3, columnRatio2: 2 / 3 };
  return edge === 1 ? { ...ws, columnRatio: clampIn(at, MIN_THIRD, b - MIN_THIRD, 1 / 3), columnRatio2: b } : { ...ws, columnRatio2: clampIn(at, a + MIN_THIRD, 1 - MIN_THIRD, 2 / 3) };
}

/** 列数变化后重新均分；列数不变时保留用户拖过的宽度。 */
function fitColumns(ws: SplitWorkspace): SplitWorkspace {
  if (ws.columns.length === 3) return ws.columnRatio2 === undefined ? { ...ws, columnRatio: 1 / 3, columnRatio2: 2 / 3 } : ws;
  if (ws.columnRatio2 === undefined) return ws;
  const { columnRatio2: _, ...rest } = ws;
  return { ...rest, columnRatio: RATIO.def };
}

let seq = 0;
export const newSlotId = () => `slot-${++seq}`;

export const slotsOf = (ws: SplitWorkspace | null | undefined): SplitSlot[] => ws?.columns.flatMap((c) => c.rows) ?? [];
/** 窗格序号的顺序：赛马按参赛序号（先行后列），手动分屏先列后行。 */
export const orderedSlots = (ws: SplitWorkspace | null | undefined): SplitSlot[] =>
  !ws?.raceId ? slotsOf(ws) : [0, 1].flatMap((row) => ws.columns.flatMap((c) => c.rows.slice(row, row + 1)));
export const focusedSlot = (ws: SplitWorkspace): SplitSlot => slotsOf(ws).find((s) => s.id === ws.focusedId) ?? slotsOf(ws)[0];
export const slotOfTask = (ws: SplitWorkspace | null | undefined, taskId: string) =>
  slotsOf(ws).find((s) => s.content.kind === "task" && s.content.id === taskId);
export const taskIdsOf = (ws: SplitWorkspace | null | undefined) =>
  slotsOf(ws).flatMap((s) => (s.content.kind === "task" ? [s.content.id] : []));
/** 空窗格没有对应的页面，按「新任务」处理。 */
export const viewOfSlot = (c: SlotContent): CanvasView => (c.kind === "picker" ? { kind: "new" } : c);
export const isCanvasView = (v: View): v is CanvasView => v.kind === "task" || v.kind === "new";

/** 当前真正显示在屏幕上的任务：放大某格时只算那一格。 */
export function visibleTaskIds(ws: SplitWorkspace | null | undefined, view: View): string[] {
  if (!isCanvasView(view)) return [];
  if (!ws) return view.kind === "task" ? [view.id] : [];
  const shown = ws.maximizedId ? slotsOf(ws).filter((s) => s.id === ws.maximizedId) : slotsOf(ws);
  return shown.flatMap((s) => (s.content.kind === "task" ? [s.content.id] : []));
}

/** 去掉空列；只剩一格时返回 null。 */
function settle(ws: SplitWorkspace): SplitWorkspace | null {
  const columns = ws.columns.filter((c) => c.rows.length > 0);
  const all = columns.flatMap((c) => c.rows);
  if (all.length <= 1) return null;
  return fitColumns({
    ...ws,
    columns,
    focusedId: all.some((s) => s.id === ws.focusedId) ? ws.focusedId : all[0].id,
    maximizedId: all.some((s) => s.id === ws.maximizedId) ? ws.maximizedId : null,
  });
}

const mapSlots = (ws: SplitWorkspace, f: (s: SplitSlot) => SplitSlot): SplitWorkspace => ({
  ...ws,
  columns: ws.columns.map((c) => ({ ...c, rows: c.rows.map(f) })),
});

export function focusSlot(ws: SplitWorkspace, id: string): SplitWorkspace {
  if (!slotsOf(ws).some((s) => s.id === id)) return ws;
  return { ...ws, focusedId: id, maximizedId: ws.maximizedId ? id : null };
}

/** 在焦点格打开；该任务已在别的格里时只移动焦点，同一任务不会出现两次。 */
export function openInFocused(ws: SplitWorkspace, content: SlotContent): SplitWorkspace {
  const there = content.kind === "task" ? slotOfTask(ws, content.id) : undefined;
  if (there) return focusSlot(ws, there.id);
  return replaceSlot(ws, ws.focusedId, content);
}

export function replaceSlot(ws: SplitWorkspace, id: string, content: SlotContent): SplitWorkspace {
  const there = content.kind === "task" ? slotOfTask(ws, content.id) : undefined;
  if (there && there.id !== id) {
    // 目标格换成该任务，原来那格换成目标格的内容
    const from = slotsOf(ws).find((s) => s.id === id);
    if (!from) return ws;
    return focusSlot(mapSlots(ws, (s) => (s.id === id ? { ...s, content } : s.id === there.id ? { ...s, content: from.content } : s)), id);
  }
  return focusSlot(mapSlots(ws, (s) => (s.id === id ? { ...s, content } : s)), id);
}

export interface SplitInput {
  ws: SplitWorkspace | null;
  /** 未分屏时唯一窗格的标识与内容 */
  solo: SplitSlot;
  anchorId?: string;
  dir: SplitDirection;
  content: SlotContent;
}

/** 从某格向一侧拆出新窗格。返回 "full" 表示已满 4 格。 */
export function splitWith({ ws, solo, anchorId, dir, content }: SplitInput): SplitWorkspace | "full" | null {
  let base: SplitWorkspace = ws ?? {
    columns: [{ rowRatio: RATIO.def, rows: [solo] }],
    columnRatio: RATIO.def,
    focusedId: solo.id,
    maximizedId: null,
    raceId: null,
  };
  let anchor = anchorId && slotsOf(base).some((s) => s.id === anchorId) ? anchorId : base.focusedId;
  let slot: SplitSlot = { id: newSlotId(), content };
  if (content.kind === "task") {
    const there = slotOfTask(base, content.id);
    if (there) {
      if (there.id === anchor) return ws ? focusSlot(ws, there.id) : null;
      // 已打开的任务是移动位置，保留原窗格，输入内容不丢
      slot = there;
      base = { ...base, columns: base.columns.map((c) => ({ ...c, rows: c.rows.filter((s) => s.id !== there.id) })).filter((c) => c.rows.length > 0) };
    }
  }
  if (slotsOf(base).length >= MAX_PANES) return "full";
  const columns = base.columns.map((c) => ({ ...c, rows: [...c.rows] }));
  const at = Math.max(0, columns.findIndex((c) => c.rows.some((s) => s.id === anchor)));
  const addColumn = (before: boolean) => columns.splice(before ? at : at + 1, 0, { rowRatio: RATIO.def, rows: [slot] });
  const addRow = (col: number, before: boolean) => columns[col].rows.splice(before ? 0 : columns[col].rows.length, 0, slot);
  const roomy = columns.findIndex((c) => c.rows.length < 2);
  if (dir === "left" || dir === "right") {
    const want = columns.length < 2 ? -1 : dir === "left" ? 0 : columns.length - 1;
    if (want < 0) addColumn(dir === "left");
    else addRow(columns[want].rows.length < 2 ? want : roomy, false);
  } else if (columns[at].rows.length < 2) addRow(at, dir === "up");
  else if (columns.length < 2) addColumn(false);
  else addRow(roomy, dir === "up");
  return settle({ ...base, columns, focusedId: slot.id, maximizedId: null });
}

/** 关闭窗格只关视图。返回新布局与剩下的唯一窗格（如果退回单格）。 */
export function closeSlot(ws: SplitWorkspace, id: string): { ws: SplitWorkspace | null; solo: SplitSlot | null } {
  const next: SplitWorkspace = { ...ws, columns: ws.columns.map((c) => ({ ...c, rows: c.rows.filter((s) => s.id !== id) })) };
  const settled = settle(next);
  return { ws: settled, solo: settled ? null : slotsOf(next)[0] ?? null };
}

/** 去掉指定任务所在的窗格（任务被删除或已不存在）。 */
export function dropTasks(ws: SplitWorkspace, gone: (taskId: string) => boolean): { ws: SplitWorkspace | null; solo: SplitSlot | null } {
  let cur: { ws: SplitWorkspace | null; solo: SplitSlot | null } = { ws, solo: null };
  for (const s of slotsOf(ws)) {
    if (s.content.kind !== "task" || !gone(s.content.id)) continue;
    if (cur.ws) cur = closeSlot(cur.ws, s.id);
    else if (cur.solo?.id === s.id) cur = { ws: null, solo: null };
  }
  return cur;
}

/** 各窗格在主区内的位置，单位为百分比。序号与左栏数字角标一致。 */
export function slotBoxes(ws: SplitWorkspace): SlotBox[] {
  const edges = columnEdges(ws);
  const order = orderedSlots(ws).map((s) => s.id);
  return ws.columns.flatMap((c, ci) => c.rows.map((s, ri) => ({
    id: s.id,
    index: order.indexOf(s.id) + 1,
    left: edges[ci] * 100,
    width: (edges[ci + 1] - edges[ci]) * 100,
    top: ri === 0 ? 0 : c.rowRatio * 100,
    height: c.rows.length > 1 ? (ri === 0 ? c.rowRatio : 1 - c.rowRatio) * 100 : 100,
  })));
}

export const splitKey = (spaceId: string) => `dp.split.v1.${spaceId}`;

/** 只保存恢复布局所需的内容，不保存未发送的提示词。 */
export function serializeSplit(ws: SplitWorkspace): string {
  return JSON.stringify({
    ...ws,
    maximizedId: null,
    columns: ws.columns.map((c) => ({
      ...c,
      rows: c.rows.map((s) => ({
        id: s.id,
        content: s.content.kind === "new" ? { kind: "new", projectId: s.content.projectId, scratch: s.content.scratch } : s.content,
      })),
    })),
  });
}

/** 读取已保存的布局；格式不符时放弃，不影响启动。 */
export function parseSplit(raw: string | null): SplitWorkspace | null {
  if (!raw) return null;
  try {
    const v = JSON.parse(raw) as SplitWorkspace;
    const seen = new Set<string>();
    const ids = new Map<string, string>();
    const columns = v.columns.slice(0, 3).map((c) => ({
      rowRatio: clampRatio(c.rowRatio),
      rows: c.rows.slice(0, 2).flatMap((s): SplitSlot[] => {
        const content = s.content;
        if (content.kind === "task") {
          if (typeof content.id !== "string" || seen.has(content.id)) return [];
          seen.add(content.id);
        } else if (content.kind !== "new" && content.kind !== "picker") return [];
        const id = newSlotId();
        ids.set(s.id, id);
        return [{ id, content }];
      }),
    }));
    const wide = columns.length === 3 && typeof v.columnRatio2 === "number";
    return settle({
      columns,
      columnRatio: wide ? clampIn(v.columnRatio, MIN_THIRD, 1 - 2 * MIN_THIRD, 1 / 3) : clampRatio(v.columnRatio),
      ...(wide ? { columnRatio2: clampIn(v.columnRatio2, clampIn(v.columnRatio, MIN_THIRD, 1 - 2 * MIN_THIRD, 1 / 3) + MIN_THIRD, 1 - MIN_THIRD, 2 / 3) } : {}),
      focusedId: ids.get(v.focusedId) ?? "",
      maximizedId: null,
      raceId: typeof v.raceId === "string" ? v.raceId : null,
    });
  } catch {
    return null;
  }
}
