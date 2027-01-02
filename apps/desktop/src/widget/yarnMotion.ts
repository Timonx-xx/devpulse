import type { WidgetTaskStatus } from "./widgetModel";

/** 单球抛接完整周期（ms）：4 秒舒缓一拍，含轻拨、缓抛与接球停顿。 */
export const SINGLE_TOSS_CYCLE_MS = 4000;
/** 单球离爪起抛时刻与滞空时长（ms），1.18 秒滞空让毛线球轻盈缓落。 */
export const SINGLE_TOSS_LAUNCH_MS = 580;
export const SINGLE_TOSS_FLIGHT_MS = 1180;
/** 多球轮流拨球单拍间隔（ms）：2 球 3.6 秒一圈、3 球 5.4 秒一圈。 */
export const MULTI_TOSS_BEAT_MS = 1800;

// 每拍为时间、拨球高度、线的松弛度和头部角度。
const beats = [
  [0, 524, 192, 0], [280, 604, 112, 3], [SINGLE_TOSS_LAUNCH_MS, 364, 64, -3],
  [SINGLE_TOSS_LAUNCH_MS + SINGLE_TOSS_FLIGHT_MS / 2, 484, 72, -4],
  [SINGLE_TOSS_LAUNCH_MS + SINGLE_TOSS_FLIGHT_MS, 452, 160, 1],
  [2060, 596, 184, 2], [2480, 524, 192, 0], [SINGLE_TOSS_CYCLE_MS, 524, 192, 0],
];
const settled = {
  attention: [388, 176, -3],
  failed: [678, 208, 3],
  unread: [655, 76, 0],
};

export function yarnPose(ms: number, count: number, status: WidgetTaskStatus) {
  const radius = count > 1 ? 100 : 134;
  const t = ms % SINGLE_TOSS_CYCLE_MS;
  const index = beats.findIndex(([time]) => time > t);
  const [a, ...v] = beats[index - 1], [b, ...w] = beats[index];
  const f = (t - a) / (b - a);
  let [y, curl, lean] = status === "running"
    ? v.map((x, i) => x + (w[i] - x) * f * f * (3 - 2 * f))
    : settled[status];
  const u = status === "running"
    ? Math.max(0, Math.min(1, (t - SINGLE_TOSS_LAUNCH_MS) / SINGLE_TOSS_FLIGHT_MS))
    : 0;
  const lift = 4 * u * (1 - u);
  // 留出大号窗口顶部的安全边距，连同球半径和悬停放大一起计算。
  const balls = [{ x: (status === "failed" ? 1120 : status === "unread" ? 982 : 1030) - 60 * lift, y: lift ? 364 + 88 * u - 382 * lift : y }];
  if (count > 1) {
    // Stagger the landings. Every ball reaches the same point on the tail.
    const phase = ms * 2 * Math.PI / (count * MULTI_TOSS_BEAT_MS);
    balls.length = 0;
    for (let i = 0; i < count; i++) {
      const angle = phase + i * 2 * Math.PI / count;
      balls.push({ x: 1040 + 130 * Math.sin(angle), y: 330 + 244 * Math.cos(angle) });
    }
    const contact = Math.cos(phase * count);
    y = 524 + 50 * contact;
    curl = 108 + 35 * contact;
    lean = 2 * contact;
  }
  return { balls, radius, y, curl, lean };
}

// 前爪绕原稿 (517.8,708) 转动，爪尖距旋转中心 396 个舞台单位。
export function pawThread(angle: number, ball: { x: number; y: number }, slack: number) {
  const radians = angle * Math.PI / 180;
  const x = 459 + 396 * Math.cos(radians);
  const y = 798 + 396 * Math.sin(radians);
  return `M${x} ${y} C${x + slack / 2} ${y + 42} ${ball.x + slack / 3} ${ball.y + slack} ${ball.x} ${ball.y}`;
}
