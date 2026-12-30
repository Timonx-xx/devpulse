import type { View } from "./store";

/** 主窗口分屏：最多 2 列，每列最多 2 行。只有一个窗格时整个状态为 null，界面与不分屏一致。 */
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
  /** 左右两列的宽度比，取左列 */
  columnRatio: number;
  focusedId: string;
  /** 临时铺满主区的窗格 */
  maximizedId: string | null;
  /** 正在并排展示的赛马 */
  raceId: string | null;
}
export interface SlotBox { id: string; index: number; left: number; top: number; width: number; height: number }

export const clampRatio = (r: number) => (Number.isFinite(r) ? Math.min(RATIO.max, Math.max(RATIO.min, r)) : RATIO.def);

let seq = 0;
export const newSlotId = () => `slot-${++seq}`;

export const slotsOf = (ws: SplitWorkspace | null | undefined): SplitSlot[] => ws?.columns.flatMap((c) => c.rows) ?? [];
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
  return {
    ...ws,
    columns,
    focusedId: all.some((s) => s.id === ws.focusedId) ? ws.focusedId : all[0].id,
    maximizedId: all.some((s) => s.id === ws.maximizedId) ? ws.maximizedId : null,
  };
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
    const want = columns.length < 2 ? -1 : dir === "left" ? 0 : 1;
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

/** 各窗格在主区内的位置，单位为百分比。序号先列后行，与左栏数字角标一致。 */
export function slotBoxes(ws: SplitWorkspace): SlotBox[] {
  let index = 0;
  const two = ws.columns.length > 1;
  return ws.columns.flatMap((c, ci) => {
    const width = two ? (ci === 0 ? ws.columnRatio : 1 - ws.columnRatio) * 100 : 100;
    const left = ci === 0 ? 0 : ws.columnRatio * 100;
    return c.rows.map((s, ri) => {
      const height = c.rows.length > 1 ? (ri === 0 ? c.rowRatio : 1 - c.rowRatio) * 100 : 100;
      return { id: s.id, index: ++index, left, width, top: ri === 0 ? 0 : c.rowRatio * 100, height };
    });
  });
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
    const columns = v.columns.slice(0, 2).map((c) => ({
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
    return settle({
      columns,
      columnRatio: clampRatio(v.columnRatio),
      focusedId: ids.get(v.focusedId) ?? "",
      maximizedId: null,
      raceId: typeof v.raceId === "string" ? v.raceId : null,
    });
  } catch {
    return null;
  }
}
