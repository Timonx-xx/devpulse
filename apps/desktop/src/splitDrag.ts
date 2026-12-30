import { useSyncExternalStore, type PointerEvent as ReactPointerEvent } from "react";
import { actions, getState } from "./store";
import { isCanvasView, slotOfTask, type SplitDirection } from "./splitLayout";

const THRESHOLD = 6;
const EDGE = 0.26;

export interface DropZone { slotId: string | null; side: SplitDirection | "center"; rect: { left: number; top: number; width: number; height: number } }
interface DragState { taskId: string; title: string; x: number; y: number; zone: DropZone | null }

let st: DragState | null = null;
const subs = new Set<() => void>();
const set = (next: DragState | null) => { st = next; subs.forEach((f) => f()); };
export const useSplitDrag = () => useSyncExternalStore((cb) => (subs.add(cb), () => subs.delete(cb)), () => st);

/** 指针落在某格的哪一侧；靠近边缘拆分，中间替换。 */
export function sideAt(x: number, y: number, r: { left: number; top: number; width: number; height: number }): DropZone["side"] {
  const fx = (x - r.left) / r.width;
  const fy = (y - r.top) / r.height;
  const near = [["left", fx], ["right", 1 - fx], ["up", fy], ["down", 1 - fy]] as const;
  const [side, d] = near.reduce((a, b) => (b[1] < a[1] ? b : a));
  return d < EDGE ? side : "center";
}

const inside = (x: number, y: number, r: DOMRect) => r.width > 0 && x >= r.left && x <= r.right && y >= r.top && y <= r.bottom;

function zoneAt(x: number, y: number): DropZone | null {
  const content = document.querySelector<HTMLElement>(".content");
  if (!content || !inside(x, y, content.getBoundingClientRect())) return null;
  const s = getState();
  const cell = [...content.querySelectorAll<HTMLElement>(".split-cell[data-slot]")].find((el) => inside(x, y, el.getBoundingClientRect()));
  const r = (cell ?? content).getBoundingClientRect();
  const full = { left: r.left, top: r.top, width: r.width, height: r.height };
  // 概览等页面不能拆分，松手即打开
  const side = isCanvasView(s.view) ? sideAt(x, y, full) : "center";
  const half = { ...full };
  if (side === "left" || side === "right") half.width /= 2;
  if (side === "up" || side === "down") half.height /= 2;
  if (side === "right") half.left += half.width;
  if (side === "down") half.top += half.height;
  return { slotId: cell?.dataset.slot ?? null, side, rect: half };
}

/** 左栏任务行按下时调用：移动超过阈值才算拖动，否则仍是普通点击。 */
export function beginTaskDrag(e: ReactPointerEvent<HTMLElement>, task: { id: string; title: string }, onStart: () => void) {
  if (e.button !== 0 || e.pointerType === "touch" || (e.target as HTMLElement).closest("button")) return;
  const el = e.currentTarget;
  const { clientX: x0, clientY: y0, pointerId } = e;
  let dragging = false;
  const move = (ev: PointerEvent) => {
    if (ev.pointerId !== pointerId) return;
    if (!dragging) {
      if (Math.hypot(ev.clientX - x0, ev.clientY - y0) < THRESHOLD) return;
      dragging = true;
      el.setPointerCapture?.(pointerId);
      onStart();
    }
    set({ taskId: task.id, title: task.title, x: ev.clientX, y: ev.clientY, zone: zoneAt(ev.clientX, ev.clientY) });
  };
  const finish = (drop: boolean) => {
    window.removeEventListener("pointermove", move);
    window.removeEventListener("pointerup", up);
    window.removeEventListener("pointercancel", cancel);
    window.removeEventListener("keydown", esc, true);
    if (!dragging) return;
    // 松手后浏览器还会补一次点击，拖动结束不应再打开任务
    const swallow = (c: MouseEvent) => { c.stopPropagation(); c.preventDefault(); };
    window.addEventListener("click", swallow, { capture: true, once: true });
    setTimeout(() => window.removeEventListener("click", swallow, true), 0);
    const zone = st?.zone;
    set(null);
    if (drop && zone) dropTask(task.id, zone);
  };
  const up = (ev: PointerEvent) => { if (ev.pointerId === pointerId) finish(true); };
  const cancel = () => finish(false);
  const esc = (ev: KeyboardEvent) => { if (ev.key === "Escape" && dragging) { ev.stopPropagation(); finish(false); } };
  window.addEventListener("pointermove", move);
  window.addEventListener("pointerup", up);
  window.addEventListener("pointercancel", cancel);
  window.addEventListener("keydown", esc, true);
}

export function dropTask(taskId: string, zone: Pick<DropZone, "slotId" | "side">) {
  const { split } = getState();
  if (zone.side !== "center") {
    actions.splitOpen({ kind: "task", id: taskId }, zone.side, zone.slotId ?? undefined);
    if (slotOfTask(getState().split, taskId)) void actions.loadDetail(taskId);
  } else if (split && zone.slotId) actions.replaceSlot(zone.slotId, { kind: "task", id: taskId });
  else actions.go({ kind: "task", id: taskId });
}
