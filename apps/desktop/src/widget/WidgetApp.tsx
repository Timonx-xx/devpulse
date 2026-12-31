import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type MouseEvent as ReactMouseEvent } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api } from "../api";
import { CatStage } from "./CatStage";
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
import { legKey } from "./RelayStage";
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

function readStoredThemePref(): string {
  try {
    const v = localStorage.getItem("dp.theme");
    return v === "light" || v === "dark" ? v : "system";
  } catch {
    return "system";
  }
}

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
  onPreviewOpenTask?: (taskId: string | null, action?: string | null) => void;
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
    () => previewSnapshot ?? { theme: readStoredThemePref(), tasks: [], updated_at: 0 },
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
  const [rawHoverKey, setHoveredKey] = useState<string | null>(previewHoverKey ?? null);
  const [catHovered, setCatHovered] = useState<boolean>(() => previewHoverKey === "__idle__");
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
    if (previewHoverKey !== undefined) {
      setHoveredKey(previewHoverKey);
      setCatHovered(previewHoverKey === "__idle__");
    }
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
        if (res.snapshot) {
          // 兜底快照主题为 system 时优先沿用本地已保存偏好，避免首帧闪错色
          const theme = res.snapshot.theme === "system" ? readStoredThemePref() : res.snapshot.theme;
          setSnapshot({ ...res.snapshot, theme });
        }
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
  // 指向整条接力时落到当前棒
  const relayTask = scene.relay;
  const hoveredKey = relayTask && rawHoverKey === relayTask.id ? legKey(relayTask.id, relayTask.relay!.current) : rawHoverKey;
  const isDark = resolveDark(snapshot.theme, systemDark);
  const size = widgetState.config.size;
  const side: PopoverSide = widgetState.popover_side;
  const styleKind: WidgetPopoverStyle = widgetState.config.popover_style;
  const metrics = WIDGET_STAGE_METRICS[size];

  // 根据当前 hoveredKey 解析目标（任务球 / +N 溢出球 / 空闲猫轻反馈云泡）
  const hoveredTarget: PopoverTarget | null = useMemo(() => {
    if (!hoveredKey) return null;
    if (hoveredKey === "__idle__") {
      return scene.mode === "idle" ? { kind: "idle" } : null;
    }
    if (hoveredKey === "__overflow__") {
      return scene.overflowTasks.length > 0 ? { kind: "overflow", tasks: scene.overflowTasks } : null;
    }
    if (scene.relay && hoveredKey.startsWith(`${scene.relay.id}#`)) {
      const leg = Number(hoveredKey.slice(scene.relay.id.length + 1));
      return scene.relay.relay!.legs[leg - 1] ? { kind: "task", task: scene.relay, leg } : null;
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

  // 当 hoveredKey 变化或窗口尺寸/展开方向更新时，精确测量被指毛球（或空闲猫肩/耳缘）的锚点
  useLayoutEffect(() => {
    if (!hoveredKey || !rootRef.current) return;
    const selector =
      hoveredKey === "__idle__"
        ? '[data-testid="widget-cat-body"]'
        : hoveredKey === "__overflow__"
          ? '[data-testid="widget-ball-overflow"]'
          : `[data-testid="widget-ball-${CSS.escape(hoveredKey)}"]`;
    const targetEl = rootRef.current.querySelector<SVGGElement>(selector);
    if (!targetEl) return;
    const rootRect = rootRef.current.getBoundingClientRect();
    const targetRect = targetEl.getBoundingClientRect();
    if (targetRect.width > 0 && targetRect.height > 0) {
      if (hoveredKey === "__idle__") {
        // 空闲猫：牵引毛线从靠浮窗侧的猫耳外缘轻柔牵出，不压猫身内部
        setAnchor({
          x:
            side === "left"
              ? targetRect.left - rootRect.left + targetRect.width * 0.06
              : targetRect.left - rootRect.left + targetRect.width * 0.94,
          y: targetRect.top - rootRect.top + targetRect.height * 0.34,
        });
      } else {
        setAnchor({
          x: targetRect.left - rootRect.left + targetRect.width * 0.5,
          y: targetRect.top - rootRect.top + targetRect.height * 0.5,
        });
      }
    }
  }, [hoveredKey, size, side, scene]);

  const popW = size === "sm" ? 276 : 292;
  const popH = styleKind === "hangtag" ? 98 : 106;
  const popLeft = side === "left" ? 6 : metrics.winW - popW - 6;
  const popTop = useMemo(() => {
    if (hoveredTarget?.kind === "idle") {
      // 空闲云泡居中略偏上悬浮，与低卧蜷猫形成舒适呼吸感
      return Math.max(10, Math.round(metrics.winH - popH - 36));
    }
    const baseY = anchor ? Math.min(anchor.y - popH * 0.48, metrics.winH - popH - 36) : 14;
    return Math.max(8, Math.min(metrics.winH - popH - 12, Math.round(baseY)));
  }, [anchor, hoveredTarget?.kind, metrics.winH, popH]);

  // 同步命中区至 Rust 层，确保空白区 100% 系统级点击穿透
  useEffect(() => {
    if (isPreview || typeof api.widgetSetHitRegions !== "function") return;
    const regions = computeHitRegions({
      size,
      side,
      hasActiveBalls: scene.totalCount > 0,
      hasHeadBall: !!scene.relay && !!scene.attentionBall,
      hasPopover: hoveredTarget !== null,
      popoverRect: hoveredTarget ? { x: popLeft, y: popTop, w: popW, h: popH } : null,
    });
    api.widgetSetHitRegions(regions, false).catch(() => {});
  }, [isPreview, size, side, scene, hoveredTarget, popLeft, popTop, popW, popH]);

  const clearLeaveTimer = useCallback(() => {
    if (leaveTimerRef.current) {
      clearTimeout(leaveTimerRef.current);
      leaveTimerRef.current = null;
    }
  }, []);

  const handleHoverBall = useCallback(
    (key: string, el: SVGGElement) => {
      clearLeaveTimer();
      setCatHovered(false);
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

  const handleHoverCat = useCallback(
    (el: SVGGElement) => {
      clearLeaveTimer();
      setCatHovered(true);
      if (scene.mode === "idle") {
        const rootRect = rootRef.current?.getBoundingClientRect();
        const catRect = el.getBoundingClientRect();
        if (rootRect && catRect.width > 0 && catRect.height > 0) {
          setAnchor({
            x:
              side === "left"
                ? catRect.left - rootRect.left + catRect.width * 0.06
                : catRect.left - rootRect.left + catRect.width * 0.94,
            y: catRect.top - rootRect.top + catRect.height * 0.34,
          });
        }
        setHoveredKey("__idle__");
      }
    },
    [clearLeaveTimer, scene.mode, side],
  );

  const handleScheduleLeave = useCallback(() => {
    clearLeaveTimer();
    leaveTimerRef.current = setTimeout(() => {
      setHoveredKey(null);
      setCatHovered(false);
    }, 130);
  }, [clearLeaveTimer]);

  const handleOpenTask = useCallback(
    (taskId: string | null, action: string | null = null) => {
      setHoveredKey(null);
      setCatHovered(false);
      if (onPreviewOpenTask) {
        onPreviewOpenTask(taskId, action);
        return;
      }
      api.widgetOpenTask?.(taskId, action).catch(() => {});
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
          setCatHovered(false);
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
      hasHeadBall: !!scene.relay && !!scene.attentionBall,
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
    [isPreview, scene, side, size],
  );

  const handleCatClick = useCallback(() => {
    const start = dragStartRef.current;
    dragStartRef.current = null;
    if (start?.dragged) return;
    if (scene.mode === "idle") {
      handleOpenTask(null, "new_task");
      return;
    }
    // 点击猫身优先直达最紧急的待审批或失败任务，否则唤起主窗口
    const urgent = (scene.relay && scene.relay.status !== "running" ? scene.relay : null) ?? scene.attentionBall ?? scene.failedBall ?? scene.unreadBall ?? scene.relay ?? scene.juggleBalls[0] ?? null;
    handleOpenTask(urgent ? urgent.id : null, null);
  }, [handleOpenTask, scene]);

  const handleContextMenu = useCallback(
    (e: ReactMouseEvent) => {
      e.preventDefault();
      setHoveredKey(null);
      setCatHovered(false);
      if (isPreview) return;
      api.widgetShowContextMenu?.().catch(() => {});
    },
    [isPreview],
  );

  // 计算从被指毛球（或空闲猫）牵向云泡/吊牌孔眼的有机贝塞尔毛线（智能微拱绕过猫耳，绝不横切猫脸）
  const tether = useMemo(() => {
    if (!hoveredTarget) return null;
    const isIdlePop = hoveredTarget.kind === "idle";
    const defaultBallX =
      side === "left"
        ? metrics.winW - metrics.svgW * (isIdlePop ? 0.56 : 0.36)
        : metrics.svgW * (isIdlePop ? 0.56 : 0.36);
    const defaultBallY = metrics.winH - metrics.svgH * (isIdlePop ? 0.42 : 0.68);
    const bx = anchor?.x ?? defaultBallX;
    const by = anchor?.y ?? defaultBallY;
    const eyeletX =
      styleKind === "hangtag"
        ? side === "left"
          ? popLeft + Math.round(popW * (268 / 300))
          : popLeft + Math.round(popW * (32 / 300))
        : side === "left"
          ? popLeft + Math.round(popW * (277 / 300))
          : popLeft + Math.round(popW * (23 / 300));
    const eyeletY = popTop + Math.round(popH * (styleKind === "hangtag" ? 54 / 108 : 60 / 112));
    const midX = (bx + eyeletX) * 0.5;
    const isLowFarBall = !isIdlePop && by > metrics.winH * 0.58 && Math.abs(bx - eyeletX) > 110;
    const c1x = bx + (eyeletX - bx) * 0.34;
    const c1y = isLowFarBall
      ? metrics.winH - 4
      : isIdlePop
        ? Math.min(by, eyeletY) - 10
        : Math.min(by, eyeletY) - 24;
    const c2x = midX + (eyeletX - midX) * 0.38;
    const c2y = isLowFarBall
      ? Math.min(metrics.winH - 8, eyeletY + 52)
      : eyeletY + (isIdlePop ? 8 : 10);
    const path = `M ${bx.toFixed(1)} ${by.toFixed(1)} C ${c1x.toFixed(1)} ${c1y.toFixed(1)}, ${c2x.toFixed(1)} ${c2y.toFixed(1)}, ${eyeletX.toFixed(1)} ${eyeletY.toFixed(1)}`;
    const toneClass =
      hoveredTarget.kind === "task"
        ? yarnToneClassFor(hoveredTarget.leg ? hoveredTarget.task.relay!.legs[hoveredTarget.leg - 1].engine : hoveredTarget.task.engine, hoveredTarget.task.status)
        : hoveredTarget.kind === "idle"
          ? "wgt-tone-idle"
          : "wgt-tone-unread";
    return { path, toneClass };
  }, [anchor, hoveredTarget, metrics.svgH, metrics.svgW, metrics.winH, metrics.winW, popH, popLeft, popTop, popW, side, styleKind]);

  return (
    <div
      ref={rootRef}
      className={`wgt-root ${isDark ? "theme-dark" : "theme-light"} size-${size}`}
      data-testid="widget-root"
      style={{ width: metrics.winW, height: metrics.winH }}
    >
      {/* 仅在悬停毛球或空闲猫时按需挂载毛线牵引线与有机云泡 / 手作吊牌，平时零 DOM 消耗 */}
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
          isDark={isDark}
          onMouseEnter={clearLeaveTimer}
          onMouseLeave={handleScheduleLeave}
          onOpenTask={handleOpenTask}
        />
      )}

      <CatStage
        scene={scene}
        size={size}
        side={side}
        paused={hoveredTarget !== null && hoveredTarget.kind !== "idle"}
        hidden={isPreview ? false : docHidden}
        reducedMotion={reducedMotion}
        isDark={isDark}
        hoveredKey={hoveredKey}
        catHovered={catHovered}
        onHoverBall={handleHoverBall}
        onLeaveBall={handleScheduleLeave}
        onClickBall={(id) => handleOpenTask(id, null)}
        onHoverCat={handleHoverCat}
        onLeaveCat={handleScheduleLeave}
        onCatMouseDown={handleCatMouseDown}
        onCatClick={handleCatClick}
        onContextMenu={handleContextMenu}
      />
    </div>
  );
}
