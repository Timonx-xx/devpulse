/**
 * 导出长图：两张明细表全部展开、不分页，存根只出现一次。
 * 直接画到画布而不是把网页截成图，WebKit 与 WebView2 的结果一致，也不受窗口宽度影响。
 */
import { ART, GLYPHS, type ArtName, type GlyphName } from "./miaomo";
import { exact, percent, short, type MaskedName } from "./usageRange";
import { metricText, type CardRow, type UsageCardData } from "./usageCardData";

const W = 880;
const HERO = 337;
const ACTIVITY = 141;
const LEFT = 40;
const RIGHT = W - LEFT;
/** 明细表左右各留 10px 给斑马纹 */
const TABLE = { x: 50, w: 780 };
const COLUMNS = { model: [0.16, 0.24, 0.26, 0.24, 0.1], project: [0.09, 0.32, 0.25, 0.24, 0.1] };
const LINE = 18;

const SANS = '-apple-system, BlinkMacSystemFont, "Segoe UI", "PingFang SC", "Microsoft YaHei", sans-serif';
const MONO = 'ui-monospace, "SF Mono", "Cascadia Mono", Consolas, Menlo, "PingFang SC", "Microsoft YaHei", monospace';
const NUM = `"Helvetica Neue", Arial, ${SANS}`;
const font = (weight: number, size: number, family = SANS) => `${weight} ${size}px ${family}`;

const COLORS = ["paper", "ink", "muted", "wash", "pad", "mist", "sky", "highlight", "bar", "rail", "soft", "accent", "rust", "rust-soft", "slate", "tape", "shade"] as const;
type Palette = Record<(typeof COLORS)[number], string>;

/** 取当前主题的实际色值，长图与屏幕卡片同色。 */
function palette(): Palette {
  const css = getComputedStyle(document.documentElement);
  return Object.fromEntries(COLORS.map((c) => [c, css.getPropertyValue(`--mm-${c}`).trim()])) as Palette;
}

/** 导出长图的默认倍率：由旧版 2 倍提升至 5 倍（清晰度提升 2.5 倍，单张宽度 4400px）。 */
export const EXPORT_IMAGE_SCALE = 5;
const MAX_EDGE = 32_000;
const MAX_PIXELS = 120e6;
const EXPORT_FALLBACK_SCALES = [EXPORT_IMAGE_SCALE, 4, 3, 2] as const;

/** 单张图片的像素与边长上限：清晰度优先 5 倍，过长时平滑降低倍率而不是截断。 */
export function imageScale(height: number, maxScale = EXPORT_IMAGE_SCALE): number {
  return Math.min(maxScale, MAX_EDGE / height, Math.sqrt(MAX_PIXELS / (W * height)));
}

export function imageName(data: UsageCardData): string {
  return `Miaomo-完整用量-${data.masked ? "部分脱敏" : "含项目名"}-${data.date.replace(" — ", "_")}.png`;
}

/** 按字素逐个折行，长模型名与项目名不截断。 */
export function wrapText(text: string, width: number, measure: (s: string) => number): string[] {
  const lines: string[] = [];
  let line = "";
  for (const { segment } of new Intl.Segmenter("zh", { granularity: "grapheme" }).segment(text)) {
    if (line && measure(line + segment) > width) {
      lines.push(line.trimEnd());
      line = segment.trimStart();
    } else line += segment;
  }
  if (line || !lines.length) lines.push(line);
  return lines;
}

interface Section {
  title: string;
  note: string;
  heads: string[];
  columns: number[];
  rows: { row: CardRow; lines: string[]; height: number }[];
  total: string;
  height: number;
}

const SECTION_HEAD = 36;
const TABLE_HEAD = 30;
const SUBTOTAL = 44;

function section(ctx: CanvasRenderingContext2D, data: UsageCardData, type: "model" | "project"): Section {
  const project = type === "project";
  const rows = project ? data.projects : data.models;
  const columns = COLUMNS[type].map((c) => c * TABLE.w);
  ctx.font = font(500, 13);
  const laid = rows.map((row) => {
    const lines = typeof row.name === "string" ? wrapText(row.name, columns[1] - 12, (s) => ctx.measureText(s).width) : [];
    return { row, lines, height: Math.max(36, lines.length * LINE + 12) };
  });
  const label = project ? "项目" : "模型组合";
  const count = project ? `共 ${data.projectCount} 个项目` : `共 ${rows.length} 组`;
  return {
    title: `${label}明细`,
    note: `${project && data.masked ? "项目名部分脱敏 · " : ""}${count} · 按 Token 降序`,
    heads: project ? ["排名", "项目", "用量分布", "Token", "占比"] : ["模型厂家", "模型", "思考强度", "Token", "占比"],
    columns,
    rows: laid,
    total: `${label}合计`,
    height: SECTION_HEAD + TABLE_HEAD + laid.reduce((n, r) => n + r.height, 0) + (laid.length ? 0 : 36) + SUBTOTAL,
  };
}

type Pictures = Record<ArtName, HTMLImageElement>;
const ART_WIDTH: Record<ArtName, number> = { cat: 262, logo: 38, word: 139, paw: 25, trail: 180, barcode: 128 };

/** 把图形中的主题变量换成实际色值，作为独立图片解码；data 地址不会污染画布。 */
async function pictures(colors: Palette, scale: number): Promise<Pictures> {
  const ink: Record<ArtName, string> = { cat: colors.ink, logo: colors.ink, word: colors.ink, paw: colors.accent, trail: colors.pad, barcode: colors.ink };
  const entries = await Promise.all((Object.keys(ART) as ArtName[]).map(async (name) => {
    const { viewBox, body } = ART[name];
    const width = Math.ceil(ART_WIDTH[name] * scale * 1.5);
    const height = Math.ceil((width * viewBox[3]) / viewBox[2]);
    const painted = body.replace(/var\(--mm-([a-z-]+)\)/g, (_, c: keyof Palette) => colors[c]).replaceAll("currentColor", ink[name]);
    const img = new Image();
    img.src = `data:image/svg+xml;charset=utf-8,${encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" width="${width}" height="${height}" viewBox="${viewBox.join(" ")}">${painted}</svg>`)}`;
    await img.decode();
    return [name, img] as const;
  }));
  return Object.fromEntries(entries) as Pictures;
}

export async function paintUsageImage(data: UsageCardData, maxScale = EXPORT_IMAGE_SCALE): Promise<HTMLCanvasElement> {
  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d");
  if (!ctx) throw new Error("无法创建画布");
  const sections = [section(ctx, data, "model"), section(ctx, data, "project")];
  const bodyTop = HERO + ACTIVITY + 24;
  const stubTop = bodyTop + sections.reduce((n, s) => n + s.height, 0) + 34 + 14;
  const height = stubTop + 59 + 12;
  const scale = imageScale(height, maxScale);
  canvas.width = Math.round(W * scale);
  canvas.height = Math.round(height * scale);
  const colors = palette();
  const pics = await pictures(colors, scale);
  ctx.scale(scale, scale);
  ctx.imageSmoothingEnabled = true;
  ctx.imageSmoothingQuality = "high";
  ctx.textBaseline = "middle";

  const text = (s: string, x: number, y: number, style: string, color: string, align: CanvasTextAlign = "left", max?: number) => {
    ctx.font = style;
    ctx.fillStyle = color;
    ctx.textAlign = align;
    ctx.fillText(s, x, y, max);
    return ctx.measureText(s).width;
  };
  const box = (x: number, y: number, w: number, h: number, r: number, fill: string | CanvasGradient) => {
    ctx.fillStyle = fill;
    ctx.beginPath();
    ctx.roundRect(x, y, w, h, Math.min(r, w / 2, h / 2));
    ctx.fill();
  };
  const dashed = (x1: number, x2: number, y: number) => {
    ctx.save();
    ctx.strokeStyle = colors.pad;
    ctx.setLineDash([4, 3]);
    ctx.beginPath();
    ctx.moveTo(x1, y);
    ctx.lineTo(x2, y);
    ctx.stroke();
    ctx.restore();
  };
  const spin = (x: number, y: number, degrees: number, draw: () => void) => {
    ctx.save();
    ctx.translate(x, y);
    ctx.rotate((degrees * Math.PI) / 180);
    draw();
    ctx.restore();
  };
  const glyph = (name: GlyphName, x: number, y: number, size: number) => {
    ctx.save();
    ctx.translate(x, y);
    ctx.scale(size / 24, size / 24);
    ctx.strokeStyle = colors.accent;
    ctx.lineWidth = 1.8;
    ctx.lineCap = ctx.lineJoin = "round";
    ctx.stroke(new Path2D(GLYPHS[name]));
    ctx.restore();
  };

  ctx.fillStyle = colors.paper;
  ctx.fillRect(0, 0, W, height);

  // ---- 首屏 ----
  ctx.globalAlpha = 0.68;
  ctx.drawImage(pics.trail, 422.4, 58, 158.4, 237.6);
  ctx.globalAlpha = 1;
  spin(677.6, 163.2, 3, () => {
    const w = 281.6, h = 259;
    ctx.save();
    ctx.shadowColor = colors.shade;
    ctx.shadowBlur = 12 * scale;
    ctx.shadowOffsetX = scale;
    ctx.shadowOffsetY = 5 * scale;
    ctx.fillStyle = colors.wash;
    ctx.fillRect(-w / 2, -h / 2, w, h);
    ctx.restore();
    const pw = w - 20, ph = h - 20;
    const g = ctx.createLinearGradient(-pw * 0.25, -ph / 2, pw * 0.25, ph / 2);
    g.addColorStop(0, colors.soft);
    g.addColorStop(0.62, colors.sky);
    g.addColorStop(1, colors.mist);
    box(-pw / 2, -ph / 2, pw, ph, 4, g);
    spin(0, 0, -3, () => ctx.drawImage(pics.cat, -pw / 2, (-pw * 900) / 1120 / 2, pw, (pw * 900) / 1120));
    spin(-w / 2 + w * 0.49, -h / 2 + 2.5, -6, () => {
      ctx.fillStyle = colors.tape;
      ctx.fillRect(-w * 0.23, -11.5, w * 0.46, 23);
    });
    // 连续使用印章
    ctx.font = font(600, 13);
    const a = ctx.measureText("连续使用").width, z = ctx.measureText("天").width;
    ctx.font = font(700, 20, NUM);
    const n = ctx.measureText(String(data.streak)).width;
    const sw = 13 + 17 + 6 + a + 6 + n + 6 + z + 13, sh = 36;
    spin(w / 2 + 13 - sw / 2, h / 2 + 9 - sh / 2, -8, () => {
      box(-sw / 2, -sh / 2, sw, sh, 3, colors.paper);
      ctx.strokeStyle = colors.rust;
      ctx.lineWidth = 1.5;
      ctx.stroke();
      ctx.lineWidth = 1;
      let x = -sw / 2 + 13;
      drawPaw(x, -8.5, 17, 0, colors.rust);
      x += 23;
      text("连续使用", x, 0, font(600, 13), colors.rust);
      x += a + 6;
      text(String(data.streak), x, 0, font(700, 20, NUM), colors.rust);
      text("天", x + n + 6, 0, font(600, 13), colors.rust);
    });
  });
  /** 爪印单独着色：表格里用强调色，印章里用锈红。 */
  function drawPaw(x: number, y: number, size: number, degrees: number, color: string) {
    spin(x + size / 2, y + size / 2, degrees, () => {
      ctx!.scale(size / 25, size / 25);
      ctx!.translate(-12.5, -12.5);
      ctx!.fillStyle = color;
      for (const [cx, cy, rx, ry, r] of TOES) {
        ctx!.beginPath();
        ctx!.ellipse(cx, cy, rx, ry, (r * Math.PI) / 180, 0, Math.PI * 2);
        ctx!.fill();
      }
      ctx!.fill(new Path2D(PAD));
    });
  }

  ctx.drawImage(pics.logo, LEFT, 34, 38, 38.4);
  ctx.drawImage(pics.word, 87, 38.6, 139, 28.7);
  ctx.font = font(550, 12);
  const tag = ctx.measureText("用量纪念卡").width + 22;
  box(240, 41, tag, 25, 6, colors.wash);
  text("用量纪念卡", 251, 54, font(550, 12), colors.highlight);
  text(data.date, LEFT, 97, font(600, 12, MONO), colors.muted);
  text("Token 总量", LEFT, 140, font(550, 16), colors.ink);
  ctx.textBaseline = "alphabetic";
  text(short(data.total, 1e8), LEFT, 215, font(700, 68, NUM), colors.ink);
  ctx.textBaseline = "middle";
  let x = LEFT;
  for (const [label, value, color] of [["输入 Token", short(data.input, 1e7), colors.ink], ["输出 Token", short(data.output, 1e7), colors.ink], ["缓存命中率", data.cache, colors.highlight]] as const) {
    const a = text(label, x, 261, font(400, 13), colors.muted);
    const b = text(value, x, 288, font(650, 21, NUM), color);
    x += Math.max(a, b) + 36;
  }

  // ---- 趋势与计数 ----
  box(24, HERO, 832, ACTIVITY, 10, colors.wash);
  const chart = { x: 48, w: 423, top: HERO + 49, h: 54 };
  text(data.chartTitle, chart.x, HERO + 30, font(600, 15), colors.ink);
  const peak = Math.max(0, ...data.bars.map((b) => b.value));
  if (peak > 0) {
    const w = text(`峰值 ${short(peak)}`, chart.x + chart.w, HERO + 30, font(400, 11, MONO), colors.muted, "right");
    box(chart.x + chart.w - w - 14, HERO + 26, 8, 8, 4, colors.rust);
  }
  const slot = Math.min(40, chart.w / Math.max(1, data.bars.length));
  const inset = (chart.w - slot * data.bars.length) / 2;
  const top = data.bars.findIndex((b) => b.value === peak);
  data.bars.forEach((b, i) => {
    const w = Math.min(slot * 0.76, 32), h = peak ? Math.max(3, (chart.h * b.value) / peak) : 3;
    const y = chart.top + chart.h - h;
    const g = ctx.createLinearGradient(0, y, 0, y + h);
    const hot = peak > 0 && i === top;
    g.addColorStop(0, hot ? colors.rust : b.value ? colors.accent : colors.pad);
    g.addColorStop(1, hot ? colors["rust-soft"] : b.value ? colors.soft : colors.pad);
    ctx.globalAlpha = b.value ? 1 : 0.45;
    box(chart.x + inset + slot * i + (slot - w) / 2, y, w, h, 8, g);
    ctx.globalAlpha = 1;
  });
  data.axis.forEach((label, i, all) => {
    const f = all.length > 1 ? i / (all.length - 1) : 0.5;
    text(label, chart.x + chart.w * f, HERO + 116, font(400, 11, MONO), colors.muted, f === 0 ? "left" : f === 1 ? "right" : "center");
  });
  data.metrics.forEach((m, i) => {
    const mx = i % 2 ? 672 : 497, my = HERO + (i < 2 ? 21 : 78);
    box(mx, my, 42, 42, 9, colors.paper);
    glyph(m.glyph, mx + 10, my + 10, 22);
    text(m.label, mx + 52, my + 9, font(400, 12), colors.muted);
    text(metricText(m, (n) => short(n, 1e4)), mx + 52, my + 30, font(650, 20, NUM), colors.ink);
  });

  // ---- 两张完整明细表 ----
  let y = bodyTop;
  sections.forEach((s, index) => {
    const no = text(`0${index + 1}`, LEFT, y + 13, font(400, 12, MONO), colors.rust);
    text(s.title, LEFT + no + 8, y + 13, font(600, 17), colors.ink);
    text(s.note, RIGHT, y + 13, font(400, 12), colors.muted, "right");
    y += SECTION_HEAD;
    const at = s.columns.map((_, i) => TABLE.x + s.columns.slice(0, i).reduce((a, b) => a + b, 0));
    const end = at.map((v, i) => v + s.columns[i]);
    s.heads.forEach((h, i) => text(h, i > 2 ? end[i] : at[i], y + 15, font(400, 12), colors.muted, i > 2 ? "right" : "left"));
    y += TABLE_HEAD;
    if (!s.rows.length) {
      text("所选日期没有模型请求", TABLE.x, y + 18, font(400, 13), colors.muted);
      y += 36;
    }
    s.rows.forEach(({ row, lines, height: h }, i) => {
      if (i % 2 === 0) box(LEFT, y, W - LEFT * 2, h, 5, colors.wash);
      const mid = y + h / 2;
      if (row.effort === undefined) text(row.lead, at[0], mid, font(400, 12, MONO), colors.ink);
      else {
        box(at[0], mid - 5, 10, 10, 5, colors[row.color]);
        text(row.lead, at[0] + 18, mid, font(600, 13), colors.ink, "left", s.columns[0] - 22);
      }
      if (typeof row.name === "string") lines.forEach((l, k) => text(l, at[1], mid + (k - (lines.length - 1) / 2) * LINE, font(500, 13), colors.ink));
      else maskedName(row.name, at[1], mid);
      let trackX = at[2];
      if (row.effort !== undefined) {
        ctx.font = font(400, 12, MONO);
        const w = Math.max(62, ctx.measureText(row.effort).width + 18);
        box(trackX, mid - 12, w, 24, 6, i % 2 ? colors.rail : colors.paper);
        text(row.effort, trackX + w / 2, mid, font(400, 12, MONO), colors.ink, "center");
        trackX += w + 9;
      }
      const trackW = end[2] - trackX;
      box(trackX, mid - 3.5, trackW, 7, 4, colors.rail);
      if (row.value > 0) box(trackX, mid - 3.5, Math.max(2, data.total ? (trackW * row.value) / data.total : 0), 7, 4, colors[row.color]);
      text(exact(row.value), end[3], mid, font(600, 13, MONO), colors.ink, "right");
      text(percent(row.value, data.total), end[4], mid, font(400, 13), colors.ink, "right");
      y += h;
    });
    dashed(TABLE.x, TABLE.x + TABLE.w, y + 9);
    text(s.total, TABLE.x, y + 31, font(600, 13), colors.ink);
    text(`${exact(s.rows.reduce((n, r) => n + r.row.value, 0))} Token`, TABLE.x + TABLE.w, y + 31, font(600, 14, MONO), colors.ink, "right");
    y += SUBTOTAL + 34;
  });

  function maskedName(m: MaskedName, left: number, mid: number) {
    let px = left + text(m.first, left, mid, font(600, 13), colors.ink) + 4;
    for (let i = 0; i < 3; i++, px += 18) drawPaw(px, mid - 7, 14, i % 2 ? 13 : -13, colors.accent);
    px += text(m.last, px, mid, font(600, 13), colors.ink) + (m.last ? 8 : 4);
    if (m.id) text(m.id, px, mid, font(400, 12), colors.muted);
  }

  // ---- 存根 ----
  ctx.globalAlpha = 0.6;
  ctx.fillStyle = colors.wash;
  ctx.fillRect(12, stubTop, W - 24, 59);
  ctx.globalAlpha = 1;
  dashed(12, W - 12, stubTop + 0.5);
  text(data.serial, LEFT, stubTop + 30, font(600, 12, MONO), colors.ink);
  text(data.scope, W / 2, stubTop + 30, font(400, 12), colors.muted, "center", 420);
  ctx.globalAlpha = 0.9;
  ctx.drawImage(pics.barcode, RIGHT - 128, stubTop + 16, 128, 27);
  ctx.globalAlpha = 1;

  ctx.strokeStyle = colors.rail;
  ctx.strokeRect(11.5, 11.5, W - 23, height - 23);
  perforate(ctx, height);
  return canvas;
}

/** 四边打出半圆齿孔，孔外透明，贴到任何底色上都是一枚邮票。 */
function perforate(ctx: CanvasRenderingContext2D, height: number) {
  ctx.save();
  ctx.globalCompositeOperation = "destination-out";
  ctx.beginPath();
  const hole = (x: number, y: number) => { ctx.moveTo(x + 4.5, y); ctx.arc(x, y, 4.5, 0, Math.PI * 2); };
  for (const [length, put] of [[W, (v: number) => { hole(v, 0); hole(v, height); }], [height, (v: number) => { hole(0, v); hole(W, v); }]] as const) {
    const n = Math.round(length / 18);
    for (let i = 0; i < n; i++) put(((i + 0.5) * length) / n);
  }
  ctx.fill();
  ctx.restore();
}

const TOES = [[4, 10, 2.6, 3.7, -25], [9.2, 5.4, 2.7, 3.9, -9], [15.7, 5.4, 2.7, 3.9, 9], [21, 10, 2.6, 3.7, 25]] as const;
const PAD = "M5 19C5 16 9 11 12.5 11S20 16 20 19C20 25 15 22 12.5 22S5 25 5 19Z";

export async function usageImagePng(data: UsageCardData): Promise<Uint8Array> {
  for (const maxScale of EXPORT_FALLBACK_SCALES) {
    const canvas = await paintUsageImage(data, maxScale);
    const blob = await new Promise<Blob | null>((done) => canvas.toBlob(done, "image/png"));
    canvas.width = canvas.height = 0; // 立即归还画布内存
    if (blob) return new Uint8Array(await blob.arrayBuffer());
  }
  throw new Error("图片过大，请缩短时间范围后重试");
}
