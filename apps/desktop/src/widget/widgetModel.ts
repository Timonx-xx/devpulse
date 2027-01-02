/**
 * Miaomo 桌面状态小组件纯模型层（浮云 / 吊牌）：
 * - 任务状态归类与优先级（进行中 / 待审批 / 执行失败 / 刚完成未读 / 全部空闲）
 * - 多任务抛接编排（1 球独颠 / 2 球 180° 交替 / 3 球 120° 杂耍 / 5+ 溢出 +N 结球 / 混合态离轨凸显）
 * - 21+ 内置 Agent 毛线球配色映射与两行呼吸信息格式化
 * - 逻辑坐标命中区（HitRegion）计算，供 Rust 层执行空白区系统级点击穿透
 */

import type { RelayBrief } from "../api";
import { relayPhase } from "../relayTrack";

export type WidgetSize = "sm" | "md" | "lg";
export type WidgetPopoverStyle = "cloud" | "hangtag";
export type PopoverSide = "left" | "right";
export type WidgetTaskStatus = "running" | "attention" | "failed" | "unread";

export interface WidgetConfig {
  enabled: boolean;
  size: WidgetSize;
  popover_style: WidgetPopoverStyle;
  always_on_top: boolean;
  x: number | null;
  y: number | null;
}

export interface WidgetConfigPatch {
  enabled?: boolean;
  size?: WidgetSize;
  popover_style?: WidgetPopoverStyle;
  always_on_top?: boolean;
  x?: number | null;
  y?: number | null;
}

export interface WidgetStatePayload {
  config: WidgetConfig;
  popover_side: PopoverSide;
  window_width: number;
  window_height: number;
}

export type HitRegion =
  | { kind: "circle"; cx: number; cy: number; r: number }
  | { kind: "rect"; x: number; y: number; w: number; h: number };

export interface WidgetTaskItem {
  id: string;
  space_id: string;
  title: string;
  engine: string;
  status: WidgetTaskStatus;
  step: string | null;
  started_at: number | null;
  ended_at: number | null;
  progress_done: number | null;
  progress_total: number | null;
  additions: number | null;
  deletions: number | null;
  files_changed: number | null;
  exit_code: number | null;
  is_bot: boolean;
  updated_at: number;
  /** 接力进度；不是接力时为空 */
  relay?: RelayBrief | null;
  /** 核验结论；普通任务为空 */
  acceptance?: string | null;
}

export interface WidgetSnapshot {
  theme: string;
  tasks: WidgetTaskItem[];
  updated_at: number;
}

export type WidgetSceneMode =
  | "relay"
  | "juggle"
  | "attention_only"
  | "failed_only"
  | "unread_only"
  | "quiet_mixed"
  | "idle";

export interface WidgetScene {
  mode: WidgetSceneMode;
  /** 是否允许运行 CSS 抛接动画（仅当有运行中任务时为 true，其余一律 0 FPS 硬停帧） */
  animate: boolean;
  /** 占用抛接区的一条接力；其余运行中任务收进 +N 结球 */
  relay: WidgetTaskItem | null;
  /** 空中抛接的运行中毛线球（最多 3 颗，1 / 2 / 3 对应不同物理周期） */
  juggleBalls: WidgetTaskItem[];
  /** 离轨高悬的待审批毛球（运行态/混合态离轨高悬，单态时牵线悬停） */
  attentionBall: WidgetTaskItem | null;
  /** 滚落桌面脚旁并散出红线的失败毛球 */
  failedBall: WidgetTaskItem | null;
  /** 刚完成未读毛球（品牌蓝珠，绝不亮绿灯） */
  unreadBall: WidgetTaskItem | null;
  /** 超出画面优雅上限的溢出任务，收束为脚边 +N 毛线结球 */
  overflowTasks: WidgetTaskItem[];
  /** 全部参与小组件展示的任务总数 */
  totalCount: number;
}

/** 各尺寸档位对应的猫+抛球 SVG 画布逻辑尺寸（严格保持 v5 1160:935 原比例等比缩放，lg 1:1 对齐 v5 展示尺度） */
export const WIDGET_STAGE_METRICS: Record<
  WidgetSize,
  { winW: number; winH: number; svgW: number; svgH: number; catPx: number }
> = {
  sm: { winW: 454, winH: 164, svgW: 152, svgH: 122, catPx: 72 },
  md: { winW: 498, winH: 192, svgW: 192, svgH: 155, catPx: 92 },
  lg: { winW: 556, winH: 228, svgW: 248, svgH: 200, catPx: 118 },
};

/** 21+ 内置 Agent 对应的毛线球色系键名（具体色值统一定义在 widget.css，遵守设计系统零 TS 硬编码色值规范） */
export const KNOWN_AGENT_YARN_TONES = new Set([
  "codex",
  "openai",
  "chatgpt",
  "claude",
  "antigravity",
  "gemini",
  "grok",
  "opencode",
  "cursor",
  "copilot",
  "goose",
  "cline",
  "kilo",
  "amp",
  "kiro",
  "qwen",
  "kimi",
  "deepseek",
  "droid",
  "auggie",
  "codebuddy",
  "junie",
  "aider",
]);

/** 返回毛线球 / 毛线牵引丝对应的 CSS 语义类后缀（无任何散落色值）。 */
export function yarnToneClassFor(engine: string | null | undefined, status?: WidgetTaskStatus): string {
  if (status === "attention") return "wgt-tone-attention";
  if (status === "failed") return "wgt-tone-failed";
  if (status === "unread") return "wgt-tone-unread";
  const key = (engine ?? "").toLowerCase().replace(/^bot:/, "");
  return KNOWN_AGENT_YARN_TONES.has(key) ? `wgt-tone-${key}` : "wgt-tone-default";
}

/** 按 v4/v5 编排规则把快照任务编排为多球空中杂耍、离轨提醒与静息态场景。 */
export function buildWidgetScene(tasks: readonly WidgetTaskItem[]): WidgetScene {
  const running: WidgetTaskItem[] = [];
  const attention: WidgetTaskItem[] = [];
  const failed: WidgetTaskItem[] = [];
  const unread: WidgetTaskItem[] = [];

  for (const t of tasks) {
    if (t.status === "running") running.push(t);
    else if (t.status === "attention") attention.push(t);
    else if (t.status === "failed") failed.push(t);
    else if (t.status === "unread") unread.push(t);
  }

  const byRecent = (a: WidgetTaskItem, b: WidgetTaskItem) => b.updated_at - a.updated_at;
  running.sort(byRecent);
  attention.sort(byRecent);
  failed.sort(byRecent);
  unread.sort(byRecent);

  const totalCount = running.length + attention.length + failed.length + unread.length;
  if (totalCount === 0) {
    return {
      relay: null,
      mode: "idle",
      animate: false,
      juggleBalls: [],
      attentionBall: null,
      failedBall: null,
      unreadBall: null,
      overflowTasks: [],
      totalCount: 0,
    };
  }

  // 接力独占抛接区：运行中的优先（按创建先后取，避免两条接力来回切换），其次是排在提醒最前面的那条
  const relay = running.filter((t) => t.relay).sort((a, b) => (a.id < b.id ? -1 : 1))[0]
    ?? (running.length ? null : [attention[0] ?? failed[0] ?? unread[0]].find((t) => t?.relay) ?? null);
  if (relay) {
    const rest = (list: WidgetTaskItem[]) => list.filter((t) => t !== relay);
    const [att, fail, done] = [rest(attention), rest(failed), rest(unread)];
    const failedBall = fail[0] ?? null;
    const unreadBall = failedBall ? null : (done[0] ?? null);
    return {
      mode: "relay", relay, animate: relay.status === "running" && relayPhase(relay.relay!) === "running",
      juggleBalls: [], attentionBall: att[0] ?? null, failedBall, unreadBall,
      overflowTasks: [...att.slice(1), ...fail.slice(1), ...rest(running), ...done.slice(unreadBall ? 1 : 0)],
      totalCount,
    };
  }

  // 有运行中任务：空中恒定最多 3 球杂耍；待审批离轨高悬；失败滚落脚旁；其余收为 +N 结球
  if (running.length > 0) {
    const juggleBalls = running.slice(0, 3);
    const attentionBall = attention[0] ?? null;
    const failedBall = failed[0] ?? null;
    // 若脚旁已有失败球，未读完成球收入溢出结球，保持画面克制不杂乱
    const unreadBall = !failedBall && unread[0] ? unread[0] : null;
    const overflowTasks: WidgetTaskItem[] = [
      ...attention.slice(attentionBall ? 1 : 0),
      ...failed.slice(failedBall ? 1 : 0),
      ...running.slice(3),
      ...unread.slice(unreadBall ? 1 : 0),
    ];
    return {
      mode: "juggle",
      relay: null,
      animate: true,
      juggleBalls,
      attentionBall,
      failedBall,
      unreadBall,
      overflowTasks,
      totalCount,
    };
  }

  // 无运行任务：严格 0 FPS 硬停帧！按提醒优先级（待审批 > 失败 > 刚完成未读）展示
  const attentionBall = attention[0] ?? null;
  const failedBall = failed[0] ?? null;
  const unreadBall = !attentionBall && !failedBall ? (unread[0] ?? null) : null;
  const overflowTasks: WidgetTaskItem[] = [
    ...attention.slice(attentionBall ? 1 : 0),
    ...failed.slice(failedBall ? 1 : 0),
    ...unread.slice(unreadBall ? 1 : 0),
  ];

  let mode: WidgetSceneMode;
  if (attentionBall && failedBall) {
    mode = "quiet_mixed";
  } else if (attentionBall) {
    mode = "attention_only";
  } else if (failedBall) {
    mode = "failed_only";
  } else {
    mode = "unread_only";
  }

  return {
    mode,
    relay: null,
    animate: false,
    juggleBalls: [],
    attentionBall,
    failedBall,
    unreadBall,
    overflowTasks,
    totalCount,
  };
}

/** 格式化运行耗时 `MM:SS`（或超过 1 小时 `H:MM:SS`），仅在悬停运行球时按需调用。 */
export function formatElapsedClock(startedAt: number | null | undefined, nowMs: number): string {
  if (!startedAt || startedAt <= 0) return "00:00";
  const sec = Math.max(0, Math.floor((nowMs - startedAt) / 1000));
  const h = Math.floor(sec / 3600);
  const m = Math.floor((sec % 3600) / 60);
  const s = sec % 60;
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${pad(m)}:${pad(s)}`;
}

/** 从失败原因中提取简洁的退出码（若有）。 */
export function parseExitCode(message: string | null | undefined): number | null {
  if (!message) return null;
  const m = message.match(/(?:exit(?:\s+status|\s+code)?|退出码)\s*[:：=]?\s*(-?\d+)/i);
  if (!m) return null;
  const n = Number(m[1]);
  return Number.isFinite(n) ? n : null;
}

/** 计算爪印进度点（最多 5 枚爪印，与 v5 设计稿一致）。 */
export function computePawPips(
  done: number | null | undefined,
  total: number | null | undefined,
): { pips: boolean[]; label: string } | null {
  if (total == null || total <= 0 || done == null) return null;
  const clampedDone = Math.max(0, Math.min(done, total));
  const slots = Math.min(5, total);
  const filled =
    total <= 5
      ? clampedDone
      : clampedDone >= total
        ? slots
        : Math.max(clampedDone > 0 ? 1 : 0, Math.round((clampedDone / total) * slots));
  const pips = Array.from({ length: slots }, (_, i) => i < filled);
  return { pips, label: `${clampedDone}/${total}` };
}

/** 格式化刚完成未读任务的第二行简述（如 `3 个文件改动 · 刚刚`）。 */
export function formatCompletedMeta(task: WidgetTaskItem, nowMs: number): string {
  const parts: string[] = [];
  if (task.acceptance) {
    parts.push(task.acceptance);
  } else if (task.files_changed != null && task.files_changed > 0) {
    parts.push(`${task.files_changed} 个文件改动`);
  } else if ((task.additions ?? 0) > 0 || (task.deletions ?? 0) > 0) {
    parts.push("已有代码改动");
  } else {
    parts.push("回合已完成");
  }
  const ref = task.ended_at ?? task.updated_at;
  if (ref > 0) {
    const diffSec = Math.max(0, Math.floor((nowMs - ref) / 1000));
    if (diffSec < 60) parts.push("刚刚");
    else if (diffSec < 3600) parts.push(`${Math.floor(diffSec / 60)} 分钟前`);
    else parts.push(`${Math.floor(diffSec / 3600)} 小时前`);
  }
  return parts.join(" · ");
}

/**
 * 计算窗口内所有交互实体的逻辑像素命中区：
 * - 未悬停时：仅覆盖小猫与球轨区域，云泡/吊牌预留侧 100% 穿透
 * - 悬停时：追加云泡/吊牌及毛线牵引桥接区域，让鼠标平稳移入云泡点击
 */
export function computeHitRegions(opts: {
  size: WidgetSize;
  side: PopoverSide;
  hasActiveBalls: boolean;
  /** 提醒球和溢出标记使用猫头上方的静态位置 */
  hasHeadBall?: boolean;
  relay?: boolean;
  singleToss?: boolean;
  hasPopover: boolean;
  popoverRect?: { x: number; y: number; w: number; h: number } | null;
}): HitRegion[] {
  const m = WIDGET_STAGE_METRICS[opts.size];
  const padRight = 8;
  const padBottom = 6;
  const stageLeft = opts.side === "left" ? m.winW - m.svgW - padRight : padRight;
  const stageTop = m.winH - m.svgH - padBottom;

  const flip = opts.side === "left" && !opts.relay;
  // 趴睡猫横向展开，命中区覆盖抬头后的耳尖与卷尾，避免悬停时原生窗口穿透。
  const regions: HitRegion[] = [opts.hasActiveBalls ? {
    kind: "circle", cx: stageLeft + m.svgW * (flip ? .67 : .33),
    cy: stageTop + m.svgH * .64, r: m.svgH * .38,
  } : {
    kind: "rect", x: stageLeft + m.svgW * .06, y: stageTop + m.svgH * .43,
    w: m.svgW * .88, h: m.svgH * .48,
  }];

  if (opts.hasActiveBalls) {
    // 前爪拨球与离轨提醒球覆盖区
    regions.push({
      kind: "circle",
      cx: stageLeft + m.svgW * (flip ? .22 : .78),
      cy: stageTop + m.svgH * 0.42,
      r: m.svgH * 0.44,
    });
    // 抛到最高处时球体上缘超出主轨道圆，原生穿透区也需覆盖。
    if (opts.singleToss) regions.push({
      kind: "circle", cx: stageLeft + m.svgW * (flip ? .30 : .70),
      cy: stageTop + m.svgH * .07, r: m.svgH * .16,
    });
    // 落地球及接力提醒球
    regions.push({
      kind: "circle",
      cx: stageLeft + m.svgW * (flip ? .16 : .84),
      cy: stageTop + m.svgH * 0.78,
      r: m.svgH * 0.24,
    });
  }

  if (opts.hasHeadBall || opts.relay) regions.push({
    kind: "rect", x: stageLeft + (flip ? m.svgW * .39 : 0), y: stageTop,
    w: m.svgW * .61, h: m.svgH * .26,
  });

  if (opts.hasPopover && opts.popoverRect) {
    const p = opts.popoverRect;
    regions.push({
      kind: "rect",
      x: Math.max(0, p.x - 8),
      y: Math.max(0, p.y - 8),
      w: p.w + 16,
      h: p.h + 16,
    });
    // 毛线牵引桥接走廊，防止鼠标从猫身或毛球滑向云泡途中瞬间穿透失焦
    const from = opts.side === "left" ? p.x + p.w - 10 : stageLeft + m.svgW * .45;
    const to = opts.side === "left" ? stageLeft + m.svgW * .55 : p.x + 10;
    regions.push({
      kind: "rect", x: Math.min(from, to), y: Math.min(p.y, stageTop),
      w: Math.abs(to - from), h: Math.max(p.y + p.h, stageTop + m.svgH * .86) - Math.min(p.y, stageTop),
    });
  }

  return regions;
}

/** 计算快照稳定摘要（忽略 updated_at，仅关键状态变化才跨窗同步，杜绝流式 delta 唤醒小组件）。 */
export function widgetSnapshotDigest(snap: WidgetSnapshot): string {
  return JSON.stringify({
    theme: snap.theme,
    tasks: snap.tasks.map((t) => [
      t.id,
      t.space_id,
      t.title,
      t.engine,
      t.status,
      t.step,
      t.started_at,
      t.ended_at,
      t.progress_done,
      t.progress_total,
      t.additions,
      t.deletions,
      t.files_changed,
      t.exit_code,
      t.is_bot,
      t.relay ?? null,
    ]),
  });
}
