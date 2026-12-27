import { useState, type CSSProperties } from "react";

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

/** 写到分栏容器上的宽度变量；默认宽度不写，由样式表按窗口大小决定。 */
export const paneVar = (cssVar: string, width: number, size: PaneSize) =>
  (width === size.def ? {} : { [cssVar]: `${width}px` }) as CSSProperties;

/**
 * 分栏拖拽手柄，放在分栏容器内。拖动时只改容器上的 CSS 变量，松手才提交；双击还原，方向键微调。
 * `edge="right"` 表示被调整的面板靠右，向左拖变宽；`limit` 返回当前容器允许的最大宽度。
 * `current` 返回实际显示宽度（默认宽度由样式表决定时用），避免起拖跳动；`scale` 用于居中内容，一侧移动 1px 总宽变 2px。
 */
export function Splitter({ label, cssVar, size, width, onCommit, edge = "left", limit, current, scale = 1, className = "" }: {
  label: string; cssVar: string; size: PaneSize; width: number; onCommit: (w: number) => void;
  edge?: "left" | "right"; limit?: (container: HTMLElement) => number; current?: (container: HTMLElement) => number | undefined; scale?: number; className?: string;
}) {
  const dir = edge === "left" ? 1 : -1;
  const shown = (root: HTMLElement) => current?.(root) || width;
  return (
    <div
      className={`side-resizer ${className}`} role="separator" aria-orientation="vertical" aria-label={label} title="拖动调整宽度，双击恢复默认" tabIndex={0}
      aria-valuenow={width} aria-valuemin={size.min} aria-valuemax={size.max}
      onDoubleClick={() => onCommit(size.def)}
      onKeyDown={(e) => {
        const max = limit?.(e.currentTarget.parentElement!);
        const from = fit(shown(e.currentTarget.parentElement!), size, max);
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
        const from = fit(shown(root), size, max);
        const prev = root.style.getPropertyValue(cssVar);
        const x0 = e.clientX;
        let next = width;
        el.setPointerCapture(e.pointerId);
        root.classList.add("resizing");
        const move = (ev: PointerEvent) => {
          if (ev.clientX === x0 && next === width) return;
          next = fit(from + (ev.clientX - x0) * dir * scale, size, max);
          root.style.setProperty(cssVar, `${next}px`);
        };
        const end = () => {
          el.removeEventListener("pointermove", move);
          root.classList.remove("resizing");
          if (next !== width) return onCommit(next);
          if (prev) root.style.setProperty(cssVar, prev); else root.style.removeProperty(cssVar);
        };
        el.addEventListener("pointermove", move);
        el.addEventListener("lostpointercapture", end, { once: true });
      }}
    />
  );
}
