/*
 * 连线上的流光：一颗头部实、尾部渐隐的光点，沿连线慢速滑过，首尾淡入淡出。
 * 尾巴由一串越来越小、越来越淡的点组成，因此始终贴着曲线。
 * 位移与透明度都预先采样成关键帧，交给合成器执行，运行中不占用页面脚本。
 */
export interface Flight { path: SVGPathElement; tone: string; back?: boolean }

const DOTS = 20, GAP = 1.4, FADE = 20;
const TAIL = (DOTS - 1) * GAP;
/** 一轮的时长。光先从“我”进入 codex，稍停，再流向项目，之后留白。 */
export const LAP = 3800;

/** 放出一颗；span 是它在一轮里占的区间，lap 为真时循环，否则飞一次后自行清除。返回清除函数。 */
export function fly(layer: HTMLElement, { path, tone, back }: Flight, span: [number, number], dur: number, lap: boolean): () => void {
  const len = path.getTotalLength();
  const n = Math.max(16, Math.ceil(len / 5));
  const box = document.createElement("div");
  box.className = `lm-comet ${tone}`;
  const anims = Array.from({ length: DOTS }, (_, i) => {
    const f = i / (DOTS - 1);
    const scale = i ? 0.68 - 0.36 * f : 1, base = i ? 0.42 * (1 - f) ** 1.6 : 1;
    const dot = document.createElement("i");
    box.append(dot);
    const frames: Keyframe[] = [];
    for (let k = 0; k <= n; k++) {
      const s = Math.min(len, Math.max(0, (k / n) * (len + TAIL) - i * GAP));
      const p = path.getPointAtLength(back ? len - s : s);
      frames.push({ offset: span[0] + (span[1] - span[0]) * (k / n), transform: `translate(${p.x.toFixed(2)}px, ${p.y.toFixed(2)}px) scale(${scale})`, opacity: base * Math.min(1, s / FADE, (len - s) / FADE) });
    }
    if (span[0] > 0) frames.unshift({ ...frames[0], offset: 0 });
    if (span[1] < 1) frames.push({ ...frames[frames.length - 1], offset: 1 });
    const a = dot.animate(frames, { duration: dur, iterations: lap ? Infinity : 1, fill: "both" });
    // 循环的都以文档时间为零点，重建后相位不跳，各条连线保持先后关系
    if (lap) a.startTime = 0;
    return a;
  });
  layer.append(box);
  const clear = () => { anims.forEach((a) => a.cancel()); box.remove(); };
  if (!lap) anims[0].finished.then(clear, () => {});
  return clear;
}
