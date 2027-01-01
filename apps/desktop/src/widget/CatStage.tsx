import { WidgetCat } from "./WidgetCat";
import wool from "./wool.png?inline";
import { tailPose, tailPath } from "./tailMotion";
import { useId, useLayoutEffect, useRef, type MouseEvent as ReactMouseEvent } from "react";
import { RelayStage } from "./RelayStage";
import {
  WIDGET_STAGE_METRICS,
  yarnToneClassFor,
  type PopoverSide,
  type WidgetScene,
  type WidgetSize,
  type WidgetTaskItem,
} from "./widgetModel";

import { agentAsset } from "../components/agentAssets";

/** 精修蓬松有机云泡（viewBox 0 0 296 106，1:1 零拉伸：三枚柔和云穹 + 饱满枕底，无土豆凹凸感） */
export const ORGANIC_CLOUD_PATH =
  "M 54 92 C 26 92, 10 77, 10 56 C 10 36, 26 22, 52 24 C 68 10, 102 6, 134 14 C 158 6, 198 8, 224 22 C 254 20, 282 34, 284 56 C 286 78, 268 92, 240 92 C 204 96, 94 96, 54 92 Z";

/** 精修圆润手作毛线吊牌（viewBox 0 0 296 96，1:1 零拉伸：饱满圆弧端 + 柔和圆角，彻底告别尖头鱼雷感） */
export const ORGANIC_HANGTAG_PATH =
  "M 26 8 H 254 Q 261 8 266 13 L 284 31 Q 288 35 288 42 V 70 Q 288 88 270 88 H 26 Q 8 88 8 70 V 26 Q 8 8 26 8 Z";

/** 透明背景 Codex 纯矢量徽标（对齐 v5 设计稿，剔除 codex-color.svg 自带的白色圆角方块底） */
const CODEX_GLYPH_PATH =
  "M9.064 3.344a4.578 4.578 0 012.285-.312c1 .115 1.891.54 2.673 1.275.01.01.024.017.037.021a.09.09 0 00.043 0 4.55 4.55 0 013.046.275l.047.022.116.057a4.581 4.581 0 012.188 2.399c.209.51.313 1.041.315 1.595a4.24 4.24 0 01-.134 1.223.123.123 0 00.03.115c.594.607.988 1.33 1.183 2.17.289 1.425-.007 2.71-.887 3.854l-.136.166a4.548 4.548 0 01-2.201 1.388.123.123 0 00-.081.076c-.191.551-.383 1.023-.74 1.494-.9 1.187-2.222 1.846-3.711 1.838-1.187-.006-2.239-.44-3.157-1.302a.107.107 0 00-.105-.024c-.388.125-.78.143-1.204.138a4.441 4.441 0 01-1.945-.466 4.544 4.544 0 01-1.61-1.335c-.152-.202-.303-.392-.414-.617a5.81 5.81 0 01-.37-.961 4.582 4.582 0 01-.014-2.298.124.124 0 00.006-.056.085.085 0 00-.027-.048 4.467 4.467 0 01-1.034-1.651 3.896 3.896 0 01-.251-1.192 5.189 5.189 0 01.141-1.6c.337-1.112.982-1.985 1.933-2.618.212-.141.413-.251.601-.33.215-.089.43-.164.646-.227a.098.098 0 00.065-.066 4.51 4.51 0 01.829-1.615 4.535 4.535 0 011.837-1.388zm3.482 10.565a.637.637 0 000 1.272h3.636a.637.637 0 100-1.272h-3.636zM8.462 9.23a.637.637 0 00-1.106.631l1.272 2.224-1.266 2.136a.636.636 0 101.095.649l1.454-2.455a.636.636 0 00.005-.64L8.462 9.23z";

export function MiaomoPawGlyph() {
  return (
    <g fill="currentColor">
      <ellipse cx="4" cy="10" rx="2.6" ry="3.7" transform="rotate(-25 4 10)" />
      <ellipse cx="9.2" cy="5.4" rx="2.7" ry="3.9" transform="rotate(-9 9.2 5.4)" />
      <ellipse cx="15.7" cy="5.4" rx="2.7" ry="3.9" transform="rotate(9 15.7 5.4)" />
      <ellipse cx="21" cy="10" rx="2.6" ry="3.7" transform="rotate(25 21 10)" />
      <path d="M5 19C5 16 9 11 12.5 11S20 16 20 19C20 25 15 22 12.5 22S5 25 5 19Z" />
    </g>
  );
}

function AgentGlyphInBall({
  engine,
  radius,
  codexGradId,
}: {
  engine: string;
  radius: number;
  codexGradId: string;
}) {
  const key = (engine || "").toLowerCase().replace(/^bot:/, "");

  // Codex 使用纯前景矢量徽标，彻底杜绝深/浅毛线球内出现白色方块底块
  if (key === "codex") {
    const scale = (radius * 1.44) / 24;
    const shift = -12 * scale;
    return (
      <g transform={`translate(${shift.toFixed(1)} ${shift.toFixed(1)}) scale(${scale.toFixed(3)})`}>
        <path d={CODEX_GLYPH_PATH} fill={`url(#${codexGradId})`} />
      </g>
    );
  }

  const src = agentAsset(key);
  const iconBox = radius * 1.22;
  const offset = -iconBox / 2;

  if (src) {
    return (
      <image
        href={src}
        x={offset}
        y={offset}
        width={iconBox}
        height={iconBox}
        preserveAspectRatio="xMidYMid meet"
      />
    );
  }
  const initial = Array.from(key.trim().toUpperCase()).slice(0, 2).join("") || "A";
  return (
    <text
      x="0"
      y={radius * 0.32}
      textAnchor="middle"
      fontSize={radius * 0.78}
      fontWeight="700"
      className="wgt-agent-fallback"
    >
      {initial}
    </text>
  );
}

// WebKit ignores CSS hue-rotate on SVG images. Use a local SVG filter in sRGB.
const DYES: Record<string, [number, number]> = {
  claude: [132, 1.65], amp: [132, 1.65], kilo: [132, 1.65],
  gemini: [-78, 1], auggie: [-78, 1], junie: [-78, 1],
  grok: [0, .12], cursor: [0, .12], kimi: [0, .12], aider: [0, .12],
  codebuddy: [-40, 1], deepseek: [-40, 1], opencode: [-40, 1],
  goose: [90, 1], droid: [90, 1],
};

export function YarnBallGlyph({
  dashed = false,
  task,
  radius,
  hovered,
  codexGradId,
}: {
  /** 尚未开始的棒降低透明度 */
  dashed?: boolean;
  task: WidgetTaskItem;
  radius: number;
  hovered: boolean;
  codexGradId: string;
}) {
  const tone = yarnToneClassFor(task.engine);
  const [hue, saturation] = DYES[tone.slice("wgt-tone-".length)] ?? [-12, 1];
  const dye = useId().replace(/[^a-zA-Z0-9_-]/g, "") + "-dye";
  const badge = task.status === "attention" ? "M0 -20 V5 M0 21 v1"
    : task.status === "failed" ? "M-15 -15 L15 15 M15 -15 L-15 15" : "M-20 0 L-5 15 L21 -15";
  return (
    <g className={`jball-spin ${tone}${hovered ? " is-hov-pop" : ""}`} opacity={dashed ? .55 : 1}>
      <circle data-ball-core="" r={radius} fill="transparent" />
      <g transform={`scale(${radius / 100})`} pointerEvents="none">
        <path d="M72 56 Q115 104 127 57" fill="none" className="yarn-ball-stroke" strokeWidth="12" strokeLinecap="round" />
        <defs>
          <filter id={dye} colorInterpolationFilters="sRGB">
            <feColorMatrix type="hueRotate" values={String(hue)} />
            <feColorMatrix type="saturate" values={String(saturation)} />
          </filter>
        </defs>
        <g filter={`url(#${dye})`}>
          <image className="wool" href={wool} x="-103" y="-103" width="206" height="206" />
        </g>
        <circle r="66" className="wool-patch" />
        <AgentGlyphInBall engine={task.engine} radius={84} codexGradId={codexGradId} />
        {!dashed && task.status !== "running" && (
          <g transform="translate(75 -76)">
            <circle r="42" className={`wool-status ${task.status} badge-dot-${task.status}`} />
            <path className="wool-symbol" d={badge} strokeWidth="11" strokeLinecap="round" strokeLinejoin="round" />
          </g>
        )}
      </g>
    </g>
  );
}

interface CatStageProps {
  scene: WidgetScene;
  size: WidgetSize;
  side: PopoverSide;
  paused: boolean;
  hidden: boolean;
  reducedMotion: boolean;
  isDark: boolean;
  hoveredKey: string | null;
  catHovered: boolean;
  onHoverBall: (key: string, el: SVGGElement) => void;
  onLeaveBall: () => void;
  onClickBall: (taskId: string) => void;
  onHoverCat: (el: SVGGElement) => void;
  onLeaveCat: () => void;
  onCatMouseDown: (e: ReactMouseEvent<SVGGElement>) => void;
  onCatClick: () => void;
  onContextMenu: (e: ReactMouseEvent) => void;
}

export function CatStage({
  scene,
  size,
  side,
  paused,
  hidden,
  reducedMotion,
  isDark,
  hoveredKey,
  catHovered,
  onHoverBall,
  onLeaveBall,
  onClickBall,
  onHoverCat,
  onLeaveCat,
  onCatMouseDown,
  onCatClick,
  onContextMenu,
}: CatStageProps) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const sphereGradId = `${uid}-sph-${isDark ? "dark" : "light"}`;
  const codexGradId = `${uid}-codex`;

  const m = WIDGET_STAGE_METRICS[size];
  const juggleCount = scene.juggleBalls.length;
  const shouldAnimate = scene.animate && !reducedMotion && !hidden;
  const isQuiet = !scene.animate;
  const isIdleHover = scene.mode === "idle" && catHovered && !hidden;

  const stageRef = useRef<SVGSVGElement>(null);
  const elapsed = useRef(0);
  const resting = [scene.attentionBall, scene.failedBall, scene.unreadBall]
    .filter((t): t is WidgetTaskItem => !!t);
  const main = scene.juggleBalls[0] ?? resting[0];
  const status = main?.status ?? "running";
  const active = !scene.relay && !!main;
  const count = Math.max(1, juggleCount);
  const mirror = active && side === "left";
  const trackIds = JSON.stringify(scene.juggleBalls.map(t => t.id));
  const first = tailPose(0, count, status);
  const pose = useRef(first);

  useLayoutEffect(() => {
    const svg = stageRef.current;
    if (!svg || !active) {
      elapsed.current = 0;
      svg?.querySelector("[data-lean]")?.removeAttribute("transform");
      svg?.querySelectorAll("[data-gaze]").forEach(el => el.removeAttribute("transform"));
      return;
    }
    const nodes = svg.querySelectorAll<SVGGElement>("[data-toss]");
    const tails = svg.querySelectorAll<SVGPathElement>("[data-tip]");
    const textures = svg.querySelectorAll<SVGImageElement>("[data-toss] image.wool");
    const head = svg.querySelector<SVGGElement>("[data-lean]");
    const gaze = svg.querySelectorAll<SVGGElement>("[data-gaze]");
    const start = pose.current;
    const moving = shouldAnimate && !paused;
    if (!shouldAnimate) elapsed.current = 0;
    const transition = !paused && !hidden && !reducedMotion && count === 1 &&
      start.balls.length === 1 && elapsed.current === 0 && start.y !== first.y;
    let id = 0, duration = 0, last = 0;
    function draw(now: number) {
      const dt = last ? Math.min(now - last, 60) : 0;
      last = now;
      duration += dt;
      if (moving && (!transition || duration >= 400)) elapsed.current += dt;
      const next = paused && start.balls.length === count && !reducedMotion
        ? start : tailPose(elapsed.current, count, status);
      if (transition && duration < 400) {
        const t = duration / 400;
        const f = t * t * (3 - 2 * t);
        for (const k of ["y", "lean", "curl"] as const) next[k] = start[k] + (next[k] - start[k]) * f;
        next.balls[0].y = next.y + (start.balls[0].y - start.y) * (1 - f);
        next.balls[0].x += (start.balls[0].x - next.balls[0].x) * (1 - f);
        if (status === "failed") next.balls[0].x += Math.sin(t * 18) * Math.sin(t * Math.PI) * 23;
        if (status === "unread") next.balls[0].y -= Math.sin(t * Math.PI) * 88;
      }
      pose.current = next;
      const path = tailPath(count > 1 ? 1040 : 1006, next.y + next.radius, next.curl);
      tails.forEach(el => el.setAttribute("d", path));
      head?.setAttribute("transform", `rotate(${next.lean} 45 78)`);
      const highest = next.balls.reduce((y, ball) => Math.min(y, ball.y), 612);
      gaze.forEach(el => el.setAttribute("transform", `translate(1.2 ${Math.max(-1.5, (highest - 525) / 260)})`));
      nodes.forEach((el, i) => {
        const { x, y } = next.balls[i];
        el.setAttribute("transform", `translate(${x} ${y})`);
        textures[i]?.setAttribute("transform", `rotate(${(next.y - y) * .09})`);
      });
      if (moving || (transition && duration < 400)) id = requestAnimationFrame(draw);
    }
    draw(0);
    return () => cancelAnimationFrame(id);
  }, [active, count, status, main?.id, trackIds, shouldAnimate, paused, hidden, reducedMotion, first.y]);

  const relayPose = scene.relay ? "translate(183 830) scale(0.84) translate(-183 -830)" : undefined;

  return (
    <div
      className={`wgt-stage side-${side}${isQuiet ? " st-quiet" : " st-circus"}${paused ? " is-paused" : ""}${isIdleHover ? " is-idle-hov" : ""}${hidden ? " is-hidden" : ""}`}
      data-testid="widget-cat-stage"
      data-mode={scene.mode}
      data-animate={shouldAnimate ? "true" : "false"}
      data-idle-hover={isIdleHover ? "true" : "false"}
      onContextMenu={onContextMenu}
    >
      <svg
        ref={stageRef} className="wgt-sc-cat"
        viewBox="130 -35 1160 935"
        width={m.svgW}
        height={m.svgH}
        aria-label="Miaomo 桌面状态小组件"
      >
        {/* 渐变和滤镜都留在当前 SVG 内，避免跨文档引用。 */}
        <defs>
          <radialGradient id={sphereGradId} cx="35%" cy="30%" r="70%">
            <stop offset="0" className={isDark ? "wgt-sph-d0" : "wgt-sph-l0"} />
            <stop offset="0.76" className={isDark ? "wgt-sph-d1" : "wgt-sph-l1"} />
            <stop offset="1" className={isDark ? "wgt-sph-d2" : "wgt-sph-l2"} />
          </radialGradient>
          <linearGradient id={codexGradId} x1="12" x2="12" y1="3" y2="21" gradientUnits="userSpaceOnUse">
            <stop offset="0" className="wgt-codex-0" />
            <stop offset="0.5" className="wgt-codex-1" />
            <stop offset="1" className="wgt-codex-2" />
          </linearGradient>
        </defs>

        <g transform={mirror ? "translate(1420 0) scale(-1 1)" : undefined}>
        <ellipse
          cx={scene.mode === "idle" ? 710 : 512}
          cy="854"
          rx={scene.mode === "idle" ? 342 : 286}
          ry="24"
          transform={relayPose}
          className="cat-floor-shadow"
        />

        {/* 空闲趴睡与任务抛接共用拖拽和点击入口 */}
        <g
          className="wgt-cat-body-hit"
          transform={relayPose}
          data-testid="widget-cat-body"
          onMouseEnter={(e) => onHoverCat(e.currentTarget)}
          onMouseLeave={onLeaveCat}
          onMouseDown={onCatMouseDown}
          onClick={onCatClick}
        >
          <WidgetCat mood={scene.mode === "idle" ? (isIdleHover ? "awake" : "sleep") : scene.relay?.status ?? status} />
          {(active || scene.relay) && (
            <g className={scene.relay && shouldAnimate ? "anim-tail-relay" : undefined}
              style={{ transformOrigin: "604px 776px" }} fill="none" strokeLinecap="round">
              {[true, false].map(edge => (
                <path key={String(edge)} data-tip={active ? "" : undefined}
                  d={scene.relay ? "M604 776Q875 855 1010 664" : undefined}
                  className={edge ? "kitten-edge" : "kitten-dark"} strokeWidth={edge ? 132 : 108} />
              ))}
            </g>
          )}
        </g>

        {scene.relay && (
          <RelayStage task={scene.relay} animate={shouldAnimate} sphereGradId={sphereGradId} codexGradId={codexGradId} hoveredKey={hoveredKey}
            onHover={onHoverBall} onLeave={onLeaveBall} onClick={onClickBall} />
        )}

        {[...scene.juggleBalls, ...resting].map((task, i) => {
          const toss = active && i < count;
          const slot = i - (active ? count : 0);
          const radius = toss ? first.radius : 92;
          const position = scene.relay
            ? task.status === "attention" ? "translate(525 84)" : "translate(1130 730)"
            : `translate(${284 + slot * 238} 90)`;
          return (
            <g key={task.id} className="jball-hit" data-toss={toss ? "" : undefined}
              data-testid={`widget-ball-${task.id}`} data-status={task.status}
              transform={toss ? undefined : position}
              onMouseEnter={(e) => onHoverBall(task.id, e.currentTarget)}
              onMouseLeave={onLeaveBall}
              onClick={(e) => { e.stopPropagation(); onClickBall(task.id); }}>
              <g transform={mirror ? "scale(-1 1)" : undefined}>
                <YarnBallGlyph task={task} radius={radius} hovered={hoveredKey === task.id}
                  codexGradId={codexGradId} />
              </g>
            </g>
          );
        })}

        {/* 5+ 溢出结球 (+N) */}
        {scene.overflowTasks.length > 0 && (
          <g
            className="jball-hit"
            data-testid="widget-ball-overflow"
            transform={scene.relay ? "translate(272 90)" : `translate(754 85)${mirror ? " scale(-1 1)" : ""}`}
            onMouseEnter={(e) => onHoverBall("__overflow__", e.currentTarget)}
            onMouseLeave={onLeaveBall}
            onClick={(e) => {
              e.stopPropagation();
              const first = scene.overflowTasks[0];
              if (first) onClickBall(first.id);
            }}
          >
            <g className={`jball-spin wgt-tone-default${hoveredKey === "__overflow__" ? " is-hov-pop" : ""}`}>
              <circle
                cx="0"
                cy="0"
                r="78"
                fill={`url(#${sphereGradId})`}
                className="yarn-overflow-ring"
                strokeWidth="15"
              />
              <text
                x="0"
                y="24"
                textAnchor="middle"
                fontSize="68"
                fontWeight="700"
                className="yarn-overflow-num"
              >
                +{scene.overflowTasks.length}
              </text>
            </g>
          </g>
        )}
        </g>
      </svg>
    </div>
  );
}
