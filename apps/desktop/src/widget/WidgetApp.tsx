import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api } from "../api";
import { CatStage, WidgetSvgDefs } from "./CatStage";
import { CloudPopover, type PopoverTarget } from "./CloudPopover";
import {
  buildWidgetScene,
  computeHitRegions,
  WIDGET_STAGE_METRICS,
  yarnToneClassFor,
  type PopoverSide,
  type WidgetConfig,
  type WidgetPopoverStyle,
  type WidgetSnapshot,
  type WidgetStatePayload,
  type WidgetTaskItem,
} from "./widgetModel";
import "./widget.css";

interface AnchorPoint {
  x: number;
  y: number;
}

const DEFAULT_CONFIG: WidgetConfig = {
  enabled: true,
  size: "md",
  popover_style: "cloud",
  always_on_top: true,
  x: null,
  y: null,
};

function resolveDark(themePref: string, systemDark: boolean): boolean {
  if (themePref === "dark") return true;
  if (themePref === "light") return false;
  return systemDark;
}

export interface WidgetAppProps {
  /** 测试或视觉巡检模式可注入初始快照与状态，不依赖 Tauri IPC */
  previewState?: WidgetStatePayload;
  previewSnapshot?: WidgetSnapshot;
  previewHoverKey?: string | null;
  onPreviewOpenTask?: (taskId: string | null) => void;
}

export function WidgetApp({
  previewState,
  previewSnapshot,
  previewHoverKey,
  onPreviewOpenTask,
}: WidgetAppProps = {}) {
  const isPreview = Boolean(previewState || previewSnapshot);
  const [widgetState, setWidgetState] = useState<WidgetStatePayload>(
    () =>
      previewState ?? {
        config: DEFAULT_CONFIG,
        popover_side: "left",
        window_width: WIDGET_STAGE_METRICS.md.winW,
        window_height: WIDGET_STAGE_METRICS.md.winH,
      },
  );
  const [snapshot, setSnapshot] = useState<WidgetSnapshot>(
    () => previewSnapshot ?? { theme: "system", tasks: [], updated_at: 0 },
  );
  const [systemDark, setSystemDark] = useState(() =>
    typeof window !== "undefined" && window.matchMedia
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : false,
  );
  const [reducedMotion, setReducedMotion] = useState(() =>
    typeof window !== "undefined" && window.matchMedia
      ? window.matchMedia("(prefers-reduced-motion: reduce)").matches
      : false,
  );
  const [docHidden, setDocHidden] = useState(() =>
    typeof document !== "undefined" ? document.visibilityState === "hidden" : false,
  );
  const [hoveredKey, setHoveredKey] = useState<string | null>(previewHoverKey ?? null);
  const [anchor, setAnchor] = useState<AnchorPoint | null>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const leaveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const dragStartRef = useRef<{ x: number; y: number; dragged: boolean } | null>(null);

  useEffect(() => {
    if (previewState) setWidgetState(previewState);
  }, [previewState]);

  useEffect(() => {
    if (previewSnapshot) setSnapshot(previewSnapshot);
  }, [previewSnapshot]);

  useEffect(() => {
    if (previewHoverKey !== undefined) setHoveredKey(previewHoverKey);
  }, [previewHoverKey]);

  useEffect(() => {
    if (typeof window === "undefined" || !window.matchMedia) return;
    const mqDark = window.matchMedia("(prefers-color-scheme: dark)");
    const mqMotion = window.matchMedia("(prefers-reduced-motion: reduce)");
    const onDark = () => setSystemDark(mqDark.matches);
    const onMotion = () => setReducedMotion(mqMotion.matches);
    mqDark.addEventListener("change", onDark);
    mqMotion.addEventListener("change", onMotion);
    const onVis = () => setDocHidden(document.visibilityState === "hidden");
    document.addEventListener("visibilitychange", onVis);
    return () => {
      mqDark.removeEventListener("change", onDark);
      mqMotion.removeEventListener("change", onMotion);
      document.removeEventListener("visibilitychange", onVis);
    };
  }, []);

  // Tauri 真实运行模式：拉取初始状态与快照、订阅跨窗事件并通知 Rust 展示窗口
  useEffect(() => {
    if (isPreview) return;
    let alive = true;
    api.widgetReady?.()
      .then((res) => {
        if (!alive || !res) return;
        setWidgetState(res.state);
        setSnapshot(res.snapshot);
      })
      .catch(() => {});

    const unSnap = listen<WidgetSnapshot>("dp-widget-snapshot", (ev) => {
      if (alive && ev.payload) setSnapshot(ev.payload);
    });
    const unCfg = listen<WidgetStatePayload>("dp-widget-config", (ev) => {
      if (alive && ev.payload) setWidgetState(ev.payload);
    });
    return () => {
      alive = false;
      unSnap.then((f) => f()).catch(() => {});
      unCfg.then((f) => f()).catch(() => {});
    };
  }, [isPreview]);

  const scene = useMemo(() => buildWidgetScene(snapshot.tasks), [snapshot.tasks]);
  const isDark = resolveDark(snapshot.theme, systemDark);
  const size = widgetState.config.size;
  const side: PopoverSide = widgetState.popover_side;
  const styleKind: WidgetPopoverStyle = widgetState.config.popover_style;
  const metrics = WIDGET_STAGE_METRICS[size];

  // 根据当前 hoveredKey 解析目标任务（若任务消失则自动收起浮窗）
  const hoveredTarget: PopoverTarget | null = useMemo(() => {
    if (!hoveredKey) return null;
    if (hoveredKey === "__overflow__") {
      return scene.overflowTasks.length > 0 ? { kind: "overflow", tasks: scene.overflowTasks } : null;
    }
    const allVisible: WidgetTaskItem[] = [
      ...scene.juggleBalls,
      ...(scene.attentionBall ? [scene.attentionBall] : []),
      ...(scene.failedBall ? [scene.failedBall] : []),
      ...(scene.unreadBall ? [scene.unreadBall] : []),
    ];
    const hit = allVisible.find((t) => t.id === hoveredKey);
    return hit ? { kind: "task", task: hit } : null;
  }, [hoveredKey, scene]);

  // 当 hoveredKey 变化或窗口尺寸/展开方向更新时，精确测量被指毛球当前定格中心，使毛线牵引丝严丝合缝
  useLayoutEffect(() => {
    if (!hoveredKey || !rootRef.current) return;
    const selector =
      hoveredKey === "__overflow__"
        ? '[data-testid="widget-ball-overflow"]'
        : `[data-testid="widget-ball-${CSS.escape(hoveredKey)}"]`;
    const ballEl = rootRef.current.querySelector<SVGGElement>(selector);
    if (!ballEl) return;
    const rootRect = rootRef.current.getBoundingClientRect();
    const ballRect = ballEl.getBoundingClientRect();
    if (ballRect.width > 0 && ballRect.height > 0) {
      setAnchor({
        x: ballRect.left - rootRect.left + ballRect.width * 0.5,
        y: ballRect.top - rootRect.top + ballRect.height * 0.5,
      });
    }
  }, [hoveredKey, size, side, scene]);

  const popW = 298;
  const popH = styleKind === "hangtag" ? 102 : 110;
  const popLeft = side === "left" ? 6 : metrics.winW - popW - 6;
  const popTop = useMemo(() => {
    const baseY = anchor ? anchor.y - popH * 0.54 : 18;
    return Math.max(8, Math.min(metrics.winH - popH - 12, Math.round(baseY)));
  }, [anchor, metrics.winH, popH]);

  // 同步命中区至 Rust 层，确保空白区 100% 系统级点击穿透
  useEffect(() => {
    if (isPreview || typeof api.widgetSetHitRegions !== "function") return;
    const regions = computeHitRegions({
      size,
      side,
      hasActiveBalls: scene.totalCount > 0,
      hasPopover: hoveredTarget !== null,
      popoverRect: hoveredTarget ? { x: popLeft, y: popTop, w: popW, h: popH } : null,
    });
    api.widgetSetHitRegions(regions, false).catch(() => {});
  }, [isPreview, size, side, scene.totalCount, hoveredTarget, popLeft, popTop, popW, popH]);

  const clearLeaveTimer = useCallback(() => {
    if (leaveTimerRef.current) {
      clearTimeout(leaveTimerRef.current);
      leaveTimerRef.current = null;
    }
  }, []);

  const handleHoverBall = useCallback(
    (key: string, el: SVGGElement) => {
      clearLeaveTimer();
      const rootRect = rootRef.current?.getBoundingClientRect();
      const ballRect = el.getBoundingClientRect();
      if (rootRect && ballRect.width > 0 && ballRect.height > 0) {
        setAnchor({
          x: ballRect.left - rootRect.left + ballRect.width * 0.5,
          y: ballRect.top - rootRect.top + ballRect.height * 0.5,
        });
      }
      setHoveredKey(key);
    },
    [clearLeaveTimer],
  );

  const handleScheduleLeave = useCallback(() => {
    clearLeaveTimer();
    leaveTimerRef.current = setTimeout(() => {
      setHoveredKey(null);
    }, 120);
  }, [clearLeaveTimer]);

  const handleOpenTask = useCallback(
    (taskId: string | null) => {
      setHoveredKey(null);
      if (onPreviewOpenTask) {
        onPreviewOpenTask(taskId);
        return;
      }
      api.widgetOpenTask?.(taskId, null).catch(() => {});
    },
    [onPreviewOpenTask],
  );

  const handleCatMouseDown = useCallback(
    (e: ReactMouseEvent<SVGGElement>) => {
      if (e.button !== 0 || isPreview) return;
      dragStartRef.current = { x: e.screenX, y: e.screenY, dragged: false };
      const onMove = (mv: MouseEvent) => {
        const start = dragStartRef.current;
        if (!start || start.dragged) return;
        const dx = mv.screenX - start.x;
        const dy = mv.screenY - start.y;
        if (dx * dx + dy * dy >= 16) {
          start.dragged = true;
          setHoveredKey(null);
          cleanup();
          api.widgetSetHitRegions?.([], true).catch(() => {});
          getCurrentWindow()
            .startDragging()
            .catch(() => {})
            .finally(() => {
              const regions = computeHitRegions({
                size,
                side,
                hasActiveBalls: scene.totalCount > 0,
                hasPopover: false,
              });
              api.widgetSetHitRegions?.(regions, false).catch(() => {});
            });
        }
      };
      const onUp = () => cleanup();
      const cleanup = () => {
        window.removeEventListener("mousemove", onMove);
        window.removeEventListener("mouseup", onUp);
      };
      window.addEventListener("mousemove", onMove);
      window.addEventListener("mouseup", onUp);
    },
    [isPreview, scene.totalCount, side, size],
  );

  const handleCatClick = useCallback(() => {
    const start = dragStartRef.current;
    dragStartRef.current = null;
    if (start?.dragged) return;
    // 点击猫身优先直达最紧急的待审批或失败任务，否则唤起主窗口
    const urgent = scene.attentionBall ?? scene.failedBall ?? scene.unreadBall ?? scene.juggleBalls[0] ?? null;
    handleOpenTask(urgent ? urgent.id : null);
  }, [handleOpenTask, scene]);

  const handleContextMenu = useCallback(
    (e: ReactMouseEvent) => {
      e.preventDefault();
      setHoveredKey(null);
      if (isPreview) return;
      api.widgetShowContextMenu?.().catch(() => {});
    },
    [isPreview],
  );

  // 计算从被指毛球中心牵向云泡孔眼 / 吊牌穿绳孔眼的有机贝塞尔毛线
  const tether = useMemo(() => {
    if (!hoveredTarget) return null;
    const defaultBallX = side === "left" ? metrics.winW - metrics.svgW * 0.36 : metrics.svgW * 0.36;
    const defaultBallY = metrics.winH - metrics.svgH * 0.64;
    const bx = anchor?.x ?? defaultBallX;
    const by = anchor?.y ?? defaultBallY;
    const eyeletX =
      styleKind === "hangtag"
        ? side === "left"
          ? popLeft + 266
          : popLeft + 32
        : side === "left"
          ? popLeft + 275
          : popLeft + 23;
    const eyeletY = popTop + (styleKind === "hangtag" ? 51 : 59);
    const midX = (bx + eyeletX) * 0.5;
    const c1x = bx + (eyeletX - bx) * 0.34;
    const c1y = by - 22;
    const c2x = midX + (eyeletX - midX) * 0.35;
    const c2y = eyeletY + 14;
    const path = `M ${bx.toFixed(1)} ${by.toFixed(1)} C ${c1x.toFixed(1)} ${c1y.toFixed(1)}, ${c2x.toFixed(1)} ${c2y.toFixed(1)}, ${eyeletX.toFixed(1)} ${eyeletY.toFixed(1)}`;
    const toneClass =
      hoveredTarget.kind === "task"
        ? yarnToneClassFor(hoveredTarget.task.engine, hoveredTarget.task.status)
        : "wgt-tone-unread";
    return { path, toneClass };
  }, [anchor, hoveredTarget, metrics.svgH, metrics.svgW, metrics.winH, metrics.winW, popLeft, popTop, side, styleKind]);

  return (
    <div
      ref={rootRef}
      className={`wgt-root ${isDark ? "theme-dark" : "theme-light"}`}
      data-testid="widget-root"
      style={{ width: metrics.winW, height: metrics.winH }}
    >
      <WidgetSvgDefs />

      {/* 仅在悬停毛球时按需挂载毛线牵引线与有机云泡 / 手作吊牌，平时零 DOM 消耗 */}
      {hoveredTarget && tether && (
        <svg
          className={`wgt-tether-svg ${tether.toneClass}`}
          viewBox={`0 0 ${metrics.winW} ${metrics.winH}`}
          width={metrics.winW}
          height={metrics.winH}
          aria-hidden="true"
        >
          <path className="tether-casing" d={tether.path} />
          <path className="tether-line" d={tether.path} />
        </svg>
      )}

      {hoveredTarget && (
        <CloudPopover
          target={hoveredTarget}
          styleKind={styleKind}
          side={side}
          left={popLeft}
          top={popTop}
          onMouseEnter={clearLeaveTimer}
          onMouseLeave={handleScheduleLeave}
          onOpenTask={handleOpenTask}
        />
      )}

      <CatStage
        scene={scene}
        size={size}
        side={side}
        paused={hoveredTarget !== null}
        hidden={docHidden}
        reducedMotion={reducedMotion}
        isDark={isDark}
        hoveredKey={hoveredKey}
        onHoverBall={handleHoverBall}
        onLeaveBall={handleScheduleLeave}
        onClickBall={handleOpenTask}
        onCatMouseDown={handleCatMouseDown}
        onCatClick={handleCatClick}
        onContextMenu={handleContextMenu}
      />
    </div>
  );
}
