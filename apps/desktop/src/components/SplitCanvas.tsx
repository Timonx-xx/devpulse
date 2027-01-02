import { useEffect, useMemo, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { timeAgo } from "../api";
import { layout } from "../layout";
import { PaneContext, usePane, type Pane } from "../pane";
import { detectIsMac, formatShortcutKeys } from "../shortcuts";
import { useSplitDrag } from "../splitDrag";
import { clampRatio, columnEdges, isCanvasView, RATIO, slotBoxes, slotsOf, taskIdsOf, type CanvasView, type SlotContent } from "../splitLayout";
import { actions, scopedTasksOf, useStore } from "../store";
import { recency, taskSignal } from "../taskGroups";
import { AgentMark } from "./AgentMark";
import { Icon } from "./Icon";
import { Toolbar } from "./Toolbar";

const keys = (...k: string[]) => { const mac = detectIsMac(); return formatShortcutKeys(k, mac).join(mac ? "" : "+"); };

/**
 * 主区画布。各窗格平铺在同一层并绝对定位，拆分、关闭与换位都不会卸载其他窗格；
 * 未分屏时外层不参与布局，界面与单页一致。
 */
export function SplitCanvas({ view, render, header }: { view: CanvasView; render: (view: CanvasView) => ReactNode; header?: ReactNode }) {
  const split = useStore((s) => s.split);
  const soloId = useStore((s) => s.soloSlotId);
  const root = useRef<HTMLDivElement>(null);
  const columns = split && !split.maximizedId ? split.columns.length : 1;
  useEffect(() => {
    layout.setColumns(columns > 1);
    return () => layout.setColumns(false);
  }, [columns]);

  const boxes = split ? slotBoxes(split) : [];
  const cells: { id: string; content: SlotContent; style?: CSSProperties; pane: Pane; hidden: boolean }[] = split
    ? slotsOf(split).map((s, i) => {
        const b = boxes[i];
        const maximized = split.maximizedId === s.id;
        return {
          id: s.id,
          content: s.content,
          hidden: !!split.maximizedId && !maximized,
          style: maximized ? { inset: 0 } : { left: `${b.left}%`, top: `${b.top}%`, width: `${b.width}%`, height: `${b.height}%` },
          pane: { slotId: s.id, count: boxes.length, focused: split.focusedId === s.id, primary: maximized || (!split.maximizedId && i === 0), maximized },
        };
      })
    // 任务页自身按任务区分；换任务时只换页面，不换窗格
    : [{ id: soloId, content: view, hidden: false, pane: { slotId: null, count: 1, focused: true, primary: true, maximized: false } }];

  return (
    <>
      {header}
      <div ref={root} className={"split-root" + (split ? "" : " solo")}>
        {cells.map((c) => (
          <div
            key={c.id}
            className={"split-cell" + (split && c.pane.focused ? " focused" : "") + (c.style && parseFloat(String(c.style.left ?? 0)) > 0 ? " bl" : "") + (c.style && parseFloat(String(c.style.top ?? 0)) > 0 ? " bt" : "")}
            style={c.style}
            hidden={c.hidden}
            data-slot={split ? c.id : undefined}
            onPointerDownCapture={split ? () => actions.focusSlot(c.id) : undefined}
            onFocusCapture={split ? () => actions.focusSlot(c.id) : undefined}
          >
            <PaneBoundary pane={c.pane}>
              {c.content.kind === "picker" ? <SlotPicker slotId={c.id} /> : render(c.content)}
            </PaneBoundary>
          </div>
        ))}
        {split && !split.maximizedId && <SplitHandles />}
      </div>
    </>
  );
}

/** 仅在窗格信息变化时更新上下文，拖动分隔条不会重渲染各页面。 */
function PaneBoundary({ pane, children }: { pane: Pane; children: ReactNode }) {
  const { slotId, count, focused, primary, maximized } = pane;
  const value = useMemo(() => ({ slotId, count, focused, primary, maximized }), [slotId, count, focused, primary, maximized]);
  return <PaneContext.Provider value={value}>{children}</PaneContext.Provider>;
}

function SplitHandles() {
  const split = useStore((s) => s.split);
  if (!split) return null;
  const edges = columnEdges(split);
  return (
    <>
      {edges.slice(1, -1).map((at, i) => (
        <Handle key={`x${i}`} axis="x" label={edges.length > 3 ? `调整第 ${i + 1}、${i + 2} 列宽度` : "调整左右窗格宽度"} ratio={at} style={{ left: `${at * 100}%`, top: 0, height: "100%" }} onChange={(v) => actions.resizeColumns(i + 1, v)} />
      ))}
      {split.columns.map((c, i) => c.rows.length > 1 && (
        <Handle
          key={i} axis="y" label="调整上下窗格高度" ratio={c.rowRatio}
          style={{ top: `${c.rowRatio * 100}%`, left: `${edges[i] * 100}%`, width: `${(edges[i + 1] - edges[i]) * 100}%` }}
          onChange={(rowRatio) => actions.resizeSplit({ column: i, rowRatio: rowRatio ?? RATIO.def })}
        />
      ))}
    </>
  );
}

function Handle({ axis, label, ratio, style, onChange }: { axis: "x" | "y"; label: string; ratio: number; style: CSSProperties; onChange: (ratio: number | null) => void }) {
  return (
    <div
      className={"split-handle " + axis} style={style} role="separator" tabIndex={0} aria-label={label} title="拖动调整大小，双击恢复均分"
      aria-orientation={axis === "x" ? "vertical" : "horizontal"} aria-valuenow={Math.round(ratio * 100)} aria-valuemin={RATIO.min * 100} aria-valuemax={RATIO.max * 100}
      onDoubleClick={() => onChange(null)}
      onKeyDown={(e) => {
        const dir = e.key === (axis === "x" ? "ArrowLeft" : "ArrowUp") ? -1 : e.key === (axis === "x" ? "ArrowRight" : "ArrowDown") ? 1 : 0;
        const box = e.currentTarget.parentElement!;
        if (!dir) return;
        e.preventDefault();
        const next = ratio + (dir * 16) / Math.max(1, axis === "x" ? box.clientWidth : box.clientHeight);
        onChange(axis === "x" ? next : clampRatio(next));
      }}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        const el = e.currentTarget;
        const r = el.parentElement!.getBoundingClientRect();
        el.setPointerCapture(e.pointerId);
        const move = (ev: PointerEvent) => onChange(axis === "x" ? (ev.clientX - r.left) / r.width : clampRatio((ev.clientY - r.top) / r.height));
        el.addEventListener("pointermove", move);
        el.addEventListener("lostpointercapture", () => el.removeEventListener("pointermove", move), { once: true });
      }}
    />
  );
}

/** 任务页顶栏的分屏按钮：未分屏或还有空位时出现。 */
export function SplitButton() {
  const pane = usePane();
  if (pane.count >= 4) return null;
  return (
    <button type="button" className="btn icon ghost split-open" title={`向右分屏（${keys("Mod", "\\")}）`} aria-label="向右分屏" onClick={() => actions.splitOpen({ kind: "picker" }, "right", pane.slotId ?? undefined)}>
      <Icon name="columns" />
    </button>
  );
}

const RECENT_LIMIT = 12;

/** 空窗格：挑一个会话放进来，或在此新建任务。 */
function SlotPicker({ slotId }: { slotId: string }) {
  const tasks = useStore(scopedTasksOf);
  const briefs = useStore((s) => s.briefs);
  const agents = useStore((s) => s.agents);
  const projects = useStore((s) => s.projects);
  const split = useStore((s) => s.split);
  const { focused } = usePane();
  const [query, setQuery] = useState("");
  const input = useRef<HTMLInputElement>(null);
  useEffect(() => { if (focused) input.current?.focus({ preventScroll: true }); }, [focused]);
  const list = useMemo(() => {
    const open = new Set(taskIdsOf(split));
    const q = query.trim().toLowerCase();
    const rank = (id: string) => { const t = tasks.find((x) => x.id === id)!; return t.status === "attention" ? 2 : t.status === "active" ? 1 : 0; };
    return tasks
      .filter((t) => !t.archived_at && !open.has(t.id) && (!q || t.title.toLowerCase().includes(q)))
      .sort((a, b) => rank(b.id) - rank(a.id) || recency(b) - recency(a))
      .slice(0, RECENT_LIMIT);
  }, [tasks, split, query]);
  return (
    <div className="page slot-picker">
      <Toolbar title="选择会话（或从左侧拖入任务）"><div className="spacer" /></Toolbar>
      <div className="slot-picker-b">
        <button type="button" className="btn" onClick={() => actions.replaceSlot(slotId, { kind: "new" })}><Icon name="plus" size={14} />在此格新建任务</button>
        <label className="side-filter">
          <Icon name="search" size={14} />
          <input ref={input} placeholder="查找会话" aria-label="查找会话" value={query} onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Enter" && !e.nativeEvent.isComposing && list[0]) actions.replaceSlot(slotId, { kind: "task", id: list[0].id }); }} />
        </label>
        <div className="slot-list">
          {list.map((t) => {
            const engine = briefs[t.id]?.engine;
            return (
              <button key={t.id} type="button" className="slot-item" onClick={() => actions.replaceSlot(slotId, { kind: "task", id: t.id })}>
                {engine ? <AgentMark engine={agents.find((a) => a.id === engine)?.id ?? engine} /> : <Icon name="file" size={15} />}
                <span className="slot-item-t">{t.title}</span>
                <small>{taskSignal(t, briefs[t.id]) ?? (t.scratch ? "临时会话" : projects.find((p) => p.id === t.project_id)?.name ?? "")} · {timeAgo(t.last_activity_at)}</small>
              </button>
            );
          })}
          {!list.length && <p className="muted small">{query ? "没有匹配的会话" : "没有其他可打开的会话"}</p>}
        </div>
      </div>
    </div>
  );
}

const DROP_LABEL = { left: "在左侧打开", right: "在右侧打开", up: "在上方打开", down: "在下方打开", center: "在此格打开" } as const;

/** 从左栏拖动任务时的落点提示。 */
export function SplitDropLayer() {
  const drag = useSplitDrag();
  const split = useStore((s) => s.split);
  const onCanvas = useStore((s) => isCanvasView(s.view));
  if (!drag) return null;
  const { zone } = drag;
  const full = zone && zone.side !== "center" && slotsOf(split).length >= 4 && !taskIdsOf(split).includes(drag.taskId);
  return (
    <div className="split-drag" aria-hidden="true">
      {zone && <div className={"split-zone" + (full ? " full" : "")} style={zone.rect}><span>{full ? "已有 4 格，拖到中间可替换" : onCanvas ? DROP_LABEL[zone.side] : "打开任务"}</span></div>}
      <div className="split-ghost glass" style={{ left: drag.x + 12, top: drag.y + 10 }}>{drag.title}</div>
    </div>
  );
}

/** 停在概览等页面时，回到分屏现场的入口。 */
export function BackToSplit() {
  const split = useStore((s) => s.split);
  const onCanvas = useStore((s) => isCanvasView(s.view));
  const running = useStore((s) => { const ids = taskIdsOf(s.split); return s.tasks.filter((t) => ids.includes(t.id) && t.status === "active").length; });
  if (!split || onCanvas) return null;
  const n = slotsOf(split).length;
  return (
    <div className="split-back-bar">
      <button type="button" className="split-back" title={`回到分屏（${keys("Mod", "\\")}）`} onClick={actions.backToSplit}>
        <Icon name="columns" size={13} />返回分屏 · {n} 格{running > 0 && `（${running} 个运行中）`}
      </button>
    </div>
  );
}
