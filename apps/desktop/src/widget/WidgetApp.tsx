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
  /** 被指球体在逻辑像素下的可见半径（用于让毛线从球边缘自然牵出，绝不戳进 Agent 图标中心） */
  r: number;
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
        // 空闲猫：牵引毛线从靠浮窗侧的猫身外轮廓轻柔牵出，不压猫身内部
        setAnchor({
          x:
            side === "left"
              ? targetRect.left - rootRect.left + targetRect.width * 0.04
              : targetRect.left - rootRect.left + targetRect.width * 0.96,
          y: targetRect.top - rootRect.top + targetRect.height * 0.44,
          r: 0,
        });
      } else {
        setAnchor({
          x: targetRect.left - rootRect.left + targetRect.width * 0.5,
          y: targetRect.top - rootRect.top + targetRect.height * 0.5,
          r: Math.min(targetRect.width, targetRect.height) * 0.36,
        });
      }
    }
  }, [hoveredKey, size, side, scene]);

  const isSmall = size === "sm";
  const popW = isSmall ? 272 : 296;
  const popH = styleKind === "hangtag" ? (isSmall ? 88 : 96) : isSmall ? 98 : 106;

  // 计算猫舞台与猫身左/右外缘的逻辑坐标，让云泡/吊牌始终紧贴猫与球（不飘远、不压猫身）
  const stageLeft = side === "left" ? metrics.winW - metrics.svgW - 8 : 8;
  const stageTop = metrics.winH - metrics.svgH - 6;
  const catBodyShiftSvg =
    scene.mode === "idle"
      ? 144
      : scene.mode === "unread_only" || scene.mode === "failed_only"
        ? side === "left"
          ? 148
          : 20
        : 0;
  const catLeftEdge = stageLeft + ((202 + catBodyShiftSvg - 130) / 1160) * metrics.svgW;
  const catRightEdge = stageLeft + ((822 + catBodyShiftSvg - 130) / 1160) * metrics.svgW;
  const catEarTopY = stageTop + ((202 - -35) / 935) * metrics.svgH;

  const popLeft = useMemo(() => {
    const isIdlePop = hoveredTarget?.kind === "idle";
    const isNearLowBall =
      hoveredTarget?.kind === "task" &&
      (scene.mode === "unread_only" || scene.mode === "failed_only");
    if (side === "left") {
      // 靠左展开：空闲态贴紧猫左缘 ~22px；单态近球贴紧球左缘 ~22px；抛球态贴紧猫左缘且留出优雅弧线空间
      const rightTarget = isIdlePop
        ? catLeftEdge - 22
        : isNearLowBall && anchor
          ? Math.min(catLeftEdge - 14, anchor.x - anchor.r - 18)
          : catLeftEdge - 14;
      const desired = Math.round(rightTarget - popW);
      return Math.max(4, Math.min(metrics.winW - popW - 4, desired));
    }
    const leftTarget = isIdlePop
      ? catRightEdge + 22
      : isNearLowBall && anchor
        ? Math.max(catRightEdge + 14, anchor.x + anchor.r + 18)
        : catRightEdge + 14;
    return Math.max(4, Math.min(metrics.winW - popW - 4, Math.round(leftTarget)));
  }, [anchor, catLeftEdge, catRightEdge, hoveredTarget?.kind, metrics.winW, popW, scene.mode, side]);

  const isLowerFarBall = useMemo(() => {
    if (!hoveredTarget || hoveredTarget.kind === "idle" || !anchor) return false;
    return (
      ((side === "left" && anchor.x > catLeftEdge + 24) || (side === "right" && anchor.x < catRightEdge - 24)) &&
      anchor.y > catEarTopY + 14
    );
  }, [anchor, catEarTopY, catLeftEdge, catRightEdge, hoveredTarget, side]);

  const popTop = useMemo(() => {
    const eyeletRatio = styleKind === "hangtag" ? 48 / 96 : 56 / 106;
    if (hoveredTarget?.kind === "idle") {
      // 空闲云泡/吊牌居中贴靠猫身中上部，像一只陪伴标签
      return Math.max(10, Math.min(metrics.winH - popH - 16, Math.round(metrics.winH - popH - 22)));
    }
    if (hoveredTarget?.kind === "task" && (scene.mode === "unread_only" || scene.mode === "failed_only")) {
      // 近侧未读/失败球：浮窗贴合球上方偏左，毛线短而顺滑
      const baseY = anchor ? anchor.y - popH * 0.72 : metrics.winH - popH - 24;
      return Math.max(8, Math.min(metrics.winH - popH - 14, Math.round(baseY)));
    }
    if (isLowerFarBall) {
      // 跨猫身另一侧的低位球：浮窗抬升至猫耳上方清晰空域，确保毛线自然绕耳绝不穿猫
      return 8;
    }
    // 抛球 / 待审批 / 接力：孔眼与被指球自然平齐（高位球紧贴顶部留白，呼应 v5 构图）
    const baseY = anchor ? anchor.y - popH * eyeletRatio : 12;
    return Math.max(8, Math.min(metrics.winH - popH - 16, Math.round(baseY)));
  }, [anchor, hoveredTarget?.kind, isLowerFarBall, metrics.winH, popH, scene.mode, styleKind]);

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
          r: Math.min(ballRect.width, ballRect.height) * 0.36,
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
                ? catRect.left - rootRect.left + catRect.width * 0.04
                : catRect.left - rootRect.left + catRect.width * 0.96,
            y: catRect.top - rootRect.top + catRect.height * 0.44,
            r: 0,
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

  // 计算从被指毛球外缘（绝不戳进 Agent 图标）或空闲猫外缘牵向云泡/吊牌孔眼的自然棉线弧线，绝不横穿猫身
  const tether = useMemo(() => {
    if (!hoveredTarget) return null;
    const isIdlePop = hoveredTarget.kind === "idle";
    const defaultBallX =
      side === "left"
        ? isIdlePop
          ? catLeftEdge + 4
          : metrics.winW - metrics.svgW * 0.36
        : isIdlePop
          ? catRightEdge - 4
          : metrics.svgW * 0.36;
    const defaultBallY = isIdlePop ? metrics.winH - metrics.svgH * 0.36 : metrics.winH - metrics.svgH * 0.68;
    const cx = anchor?.x ?? defaultBallX;
    const cy = anchor?.y ?? defaultBallY;
    const br = anchor?.r ?? (isIdlePop ? 0 : 18);

    const eyeletX =
      styleKind === "hangtag"
        ? side === "left"
          ? popLeft + Math.round(popW * (262 / 296))
          : popLeft + Math.round(popW * (34 / 296))
        : side === "left"
          ? popLeft + Math.round(popW * (282 / 296))
          : popLeft + Math.round(popW * (14 / 296));
    const eyeletY = popTop + Math.round(popH * (styleKind === "hangtag" ? 48 / 96 : 56 / 106));

    // 判断被指球是否在猫身另一侧且位置低于猫耳（例如三球杂耍里的低位接球）：若是，毛线从球上缘自然高拱绕过猫耳上方空域，绝不横切猫脸
    const crossesCatBody =
      !isIdlePop &&
      ((side === "left" && cx > catLeftEdge + 24) || (side === "right" && cx < catRightEdge - 24)) &&
      cy > catEarTopY + 14;

    let sx: number;
    let sy: number;
    let c1x: number;
    let c1y: number;
    let c2x: number;
    let c2y: number;

    if (crossesCatBody) {
      const dirX = side === "left" ? -1 : 1;
      sx = cx + dirX * br * 0.35;
      sy = cy - br * 0.94;
      const skyY = Math.max(6, Math.min(eyeletY - 18, catEarTopY - 36));
      c1x = sx + dirX * Math.max(16, Math.abs(sx - eyeletX) * 0.24);
      c1y = skyY;
      c2x = eyeletX - dirX * Math.max(24, Math.abs(sx - eyeletX) * 0.36);
      c2y = Math.max(8, Math.min(eyeletY - 4, catEarTopY - 24));
    } else if (isIdlePop) {
      sx = cx;
      sy = cy;
      const dx = eyeletX - sx;
      c1x = sx + dx * 0.38;
      c1y = sy + 6;
      c2x = sx + dx * 0.68;
      c2y = eyeletY + 4;
    } else {
      // 从毛球朝向孔眼的外缘切出（轻微自然上抬起笔 + 柔顺棉线悬垂 S 弧，复刻 v5 质感）
      const dx = eyeletX - cx;
      const dy = eyeletY - cy;
      const dist = Math.max(1, Math.hypot(dx, dy));
      sx = cx + (dx / dist) * br;
      sy = cy + (dy / dist) * br;
      const span = Math.abs(eyeletX - sx);
      const lift = Math.min(18, span * 0.18);
      const sag = Math.min(12, span * 0.12);
      c1x = sx + (eyeletX - sx) * 0.34;
      c1y = sy - lift;
      c2x = sx + (eyeletX - sx) * 0.68;
      c2y = eyeletY + sag;
    }

    const path = `M ${sx.toFixed(1)} ${sy.toFixed(1)} C ${c1x.toFixed(1)} ${c1y.toFixed(1)}, ${c2x.toFixed(1)} ${c2y.toFixed(1)}, ${eyeletX.toFixed(1)} ${eyeletY.toFixed(1)}`;
    const toneClass =
      hoveredTarget.kind === "task"
        ? yarnToneClassFor(hoveredTarget.leg ? hoveredTarget.task.relay!.legs[hoveredTarget.leg - 1].engine : hoveredTarget.task.engine, hoveredTarget.task.status)
        : hoveredTarget.kind === "idle"
          ? "wgt-tone-idle"
          : "wgt-tone-unread";
    return { path, toneClass };
  }, [anchor, catEarTopY, catLeftEdge, catRightEdge, hoveredTarget, metrics.svgH, metrics.svgW, metrics.winH, metrics.winW, popH, popLeft, popTop, popW, side, styleKind]);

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
