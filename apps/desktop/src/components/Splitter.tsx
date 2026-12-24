import { useState } from "react";

export interface PaneSize { min: number; max: number; def: number }

const fit = (w: number, { min, max }: PaneSize, limit = Infinity) => Math.round(Math.max(min, Math.min(max, limit, w)));

/** 面板宽度，按 key 存本机。 */
export function usePaneWidth(key: string, size: PaneSize) {
  const [width, setWidth] = useState(() => {
    try { return fit(Number(localStorage.getItem(key)) || size.def, size); } catch { return size.def; }
  });
  const commit = (w: number) => {
    const next = fit(w, size);
    try { localStorage.setItem(key, String(next)); } catch { /* 忽略 */ }
    setWidth(next);
  };
  return [width, commit] as const;
}

/**
 * 分栏拖拽手柄，放在分栏容器内。拖动时只改容器上的 CSS 变量，松手才提交；双击还原，方向键微调。
 * `edge="right"` 表示被调整的面板靠右，向左拖变宽；`limit` 返回当前容器允许的最大宽度。
 */
export function Splitter({ label, cssVar, size, width, onCommit, edge = "left", limit, className = "" }: {
  label: string; cssVar: string; size: PaneSize; width: number; onCommit: (w: number) => void;
  edge?: "left" | "right"; limit?: (container: HTMLElement) => number; className?: string;
}) {
  const dir = edge === "left" ? 1 : -1;
  return (
    <div
      className={`side-resizer ${className}`} role="separator" aria-orientation="vertical" aria-label={label} title="拖动调整宽度，双击恢复默认" tabIndex={0}
      aria-valuenow={width} aria-valuemin={size.min} aria-valuemax={size.max}
      onDoubleClick={() => onCommit(size.def)}
      onKeyDown={(e) => {
        const max = limit?.(e.currentTarget.parentElement!);
        const from = fit(width, size, max);
        const step = (e.shiftKey ? 32 : 16) * dir;
        const next = e.key === "ArrowLeft" ? from - step : e.key === "ArrowRight" ? from + step : e.key === "Home" ? size.min : e.key === "End" ? size.max : null;
        if (next === null) return;
        e.preventDefault();
        onCommit(fit(next, size, max));
      }}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        const el = e.currentTarget;
        const root = el.parentElement!;
        const max = limit?.(root);
        const from = fit(width, size, max);
        const x0 = e.clientX;
        let next = width;
        el.setPointerCapture(e.pointerId);
        root.classList.add("resizing");
        const move = (ev: PointerEvent) => {
          if (ev.clientX === x0 && next === width) return;
          next = fit(from + (ev.clientX - x0) * dir, size, max);
          root.style.setProperty(cssVar, `${next}px`);
        };
        const end = () => {
          el.removeEventListener("pointermove", move);
          root.classList.remove("resizing");
          if (next !== width) onCommit(next);
        };
        el.addEventListener("pointermove", move);
        el.addEventListener("lostpointercapture", end, { once: true });
      }}
    />
  );
}
