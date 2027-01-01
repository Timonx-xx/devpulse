import type { WidgetTaskStatus } from "./widgetModel";

// All coordinates are in the cat SVG's viewBox. The tip touches the bottom
// of the ball (half the stroke is 54), including during compression.
const beats = [
  [0, 524, 192, 0], [140, 604, 112, 3], [280, 364, 64, -3],
  [560, 484, 72, -4], [840, 452, 160, 1], [980, 596, 184, 2],
  [1180, 524, 192, 0], [1860, 524, 192, 0],
];
const settled = {
  attention: [388, 176, -3],
  failed: [612, 208, 4],
  unread: [540, 200, 3],
};

export function tailPose(ms: number, count: number, status: WidgetTaskStatus) {
  const radius = count > 1 ? 100 : 134;
  const t = ms % 1860;
  const index = beats.findIndex(([time]) => time > t);
  const [a, ...v] = beats[index - 1], [b, ...w] = beats[index];
  const f = (t - a) / (b - a);
  let [y, curl, lean] = status === "running"
    ? v.map((x, i) => x + (w[i] - x) * f * f * (3 - 2 * f))
    : settled[status];
  const u = status === "running" ? Math.max(0, Math.min(1, (t - 280) / 560)) : 0;
  const lift = 4 * u * (1 - u);
  // 留出大号窗口顶部的安全边距，连同球半径和悬停放大一起计算。
  const balls = [{ x: 1006 - 60 * lift, y: lift ? 364 + 88 * u - 382 * lift : y }];
  if (count > 1) {
    // Stagger the landings. Every ball reaches the same point on the tail.
    const phase = ms * 2 * Math.PI / (count * 780);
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

export function tailPath(x: number, top: number, curl: number) {
  const h = top + 54;
  return `M604 776 C734 780 ${x - 200} ${h} ${x} ${h} Q${x + curl * .87} ${h} ${x + curl} ${h - curl * .86}`;
}
