import { useSyncExternalStore } from "react";
import { NARROW_WITH_COLUMNS } from "./splitLayout";

/** 左栏布局状态：宽度可拖、可收起；窗口变窄时自动让位，手动呼出时悬浮覆盖。 */
export const SIDE = { min: 204, max: 340, def: 248 } as const;
const NARROW = 820;
/** 改动面板打开时，左栏需要更宽的窗口才能并存。 */
const NARROW_WITH_PANEL = 1080;

interface Layout { width: number; collapsed: boolean; panel: boolean; /** 主区左右两列并排 */ columns: boolean; peek: boolean; win: number }

export const clampSide = (w: number) => Math.round(Math.min(SIDE.max, Math.max(SIDE.min, w)));

function safeGet(key: string): string | null {
  try { return localStorage.getItem(key); } catch { return null; }
}
function safeSet(key: string, val: string) {
  try { localStorage.setItem(key, val); } catch { /* 忽略 */ }
}

let st: Layout = {
  width: clampSide(Number(safeGet("dp.sideWidth")) || SIDE.def),
  collapsed: safeGet("dp.sideCollapsed") === "1",
  panel: false,
  columns: false,
  peek: false,
  win: window.innerWidth,
};
const subs = new Set<() => void>();
function set(p: Partial<Layout>) {
  st = { ...st, ...p };
  subs.forEach((f) => f());
}

const panels = new Set<object>();
function syncPanel() {
  const panel = panels.size > 0;
  if (st.panel !== panel) set({ panel, peek: false });
}

const cramped = (l: Layout) => l.win < (l.columns ? NARROW_WITH_COLUMNS : l.panel ? NARROW_WITH_PANEL : NARROW);
export const sideHidden = (l: Layout) => l.collapsed || cramped(l);

window.addEventListener("resize", () => {
  set({ win: window.innerWidth });
  if (st.peek && !sideHidden(st)) set({ peek: false });
});

/** 右侧内容区宽度，页面据此折叠工具栏。 */
export const contentWidth = (l: Layout) => l.win - (sideHidden(l) ? 0 : l.width);

export function useLayout<T>(sel: (l: Layout) => T): T {
  return useSyncExternalStore((cb) => (subs.add(cb), () => subs.delete(cb)), () => sel(st));
}

export const layout = {
  setWidth(w: number) {
    const width = clampSide(w);
    safeSet("dp.sideWidth", String(width));
    set({ width });
  },
  toggleSide() {
    if (cramped(st)) return set({ peek: !st.peek });
    safeSet("dp.sideCollapsed", st.collapsed ? "0" : "1");
    set({ collapsed: !st.collapsed, peek: false });
  },
  endPeek() {
    if (st.peek) set({ peek: false });
  },
  setColumns(columns: boolean) {
    if (st.columns !== columns) set({ columns, peek: false });
  },
  /** 登记一个打开着的右侧面板，返回释放函数；多个窗格各自登记，全部释放后左栏才恢复。 */
  acquirePanel(): () => void {
    const token = {};
    panels.add(token);
    syncPanel();
    return () => {
      if (panels.delete(token)) syncPanel();
    };
  },
};
