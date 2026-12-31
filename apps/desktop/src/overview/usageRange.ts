/** 用量页的口径：时间范围、分桶、连续天数、数字缩写与项目名脱敏。均为纯函数。 */
import { dayKey, localDayStart } from "./shared";

export type UsageRange = "1" | "7" | "30" | "90" | "180" | "365" | "custom";

export const USAGE_RANGES: { id: UsageRange; label: string }[] = [
  { id: "1", label: "今天" },
  { id: "7", label: "7 天" },
  { id: "30", label: "30 天" },
  { id: "90", label: "90 天" },
  { id: "180", label: "180 天" },
  { id: "365", label: "365 天" },
  { id: "custom", label: "自定义" },
];

/** 首尾都包含的本地日期，`YYYY-MM-DD`。 */
export interface DaySpan {
  from: string;
  to: string;
}

const HOUR = 3_600_000;
/** 图表最多约 31 根柱，时间更长时合并相邻日期。 */
const MAX_BARS = 31;

export function parseDay(key: string): Date | null {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(key);
  if (!m) return null;
  const d = new Date(+m[1], +m[2] - 1, +m[3]);
  return dayKey(d) === key ? d : null;
}

/** 相差的自然日数；夏令时切换日不是 24 小时，按日期而非毫秒计算。 */
function dayDiff(a: Date, b: Date): number {
  return Math.round((Date.UTC(b.getFullYear(), b.getMonth(), b.getDate()) - Date.UTC(a.getFullYear(), a.getMonth(), a.getDate())) / 86_400_000);
}

/** 自定义日期无效时返回原因。 */
export function spanError(span: DaySpan, now: Date): string | null {
  const from = parseDay(span.from);
  const to = parseDay(span.to);
  if (!from || !to) return "请选择开始和结束日期";
  if (from > to) return "开始日期不能晚于结束日期";
  if (to > localDayStart(now)) return "结束日期不能晚于今天";
  return null;
}

export interface UsagePlan {
  from: Date;
  to: Date;
  days: number;
  hourly: boolean;
  /** 每根柱覆盖的天数；按小时时为 0。 */
  span: number;
  edges: number[];
  previous: [number, number];
}

export function usagePlan(range: UsageRange, custom: DaySpan, now: Date): UsagePlan {
  const today = localDayStart(now);
  const picked = range === "custom" && !spanError(custom, now);
  const to = picked ? parseDay(custom.to)! : today;
  const from = picked ? parseDay(custom.from)! : localDayStart(today, 1 - (range === "custom" ? 30 : Number(range)));
  const days = dayDiff(from, to) + 1;
  const end = localDayStart(to, 1).getTime();
  const hourly = days <= 2;
  const span = hourly ? 0 : Math.ceil(days / MAX_BARS);
  const edges: number[] = [];
  if (hourly) for (let t = from.getTime(); t < end; t += HOUR) edges.push(t);
  else for (let i = 0; i < days; i += span) edges.push(localDayStart(from, i).getTime());
  edges.push(end);

  // 范围还没过完时，上一周期也只取到相同进度，避免拿半天和整天比。
  const prevTo = localDayStart(to, -days);
  const prevEnd = now.getTime() < end
    ? Math.min(new Date(prevTo.getFullYear(), prevTo.getMonth(), prevTo.getDate(), now.getHours(), now.getMinutes(), now.getSeconds()).getTime(), from.getTime())
    : from.getTime();
  return { from, to, days, hourly, span, edges, previous: [localDayStart(from, -days).getTime(), prevEnd] };
}

const dot = (d: Date) => dayKey(d).replaceAll("-", ".");

export function dateText(p: UsagePlan): string {
  return p.days === 1 ? dot(p.from) : `${dot(p.from)} — ${dot(p.to)}`;
}

export function serialText(p: UsagePlan): string {
  return `MM / ${dayKey(p.to).slice(2).replaceAll("-", "")} · ${p.days}D`;
}

export function chartTitle(p: UsagePlan): string {
  return `${p.hourly ? "每小时" : p.span === 1 ? "每日" : `每 ${p.span} 天`} Token`;
}

/** 第 i 根柱的完整时间说明。 */
export function bucketText(p: UsagePlan, i: number): string {
  const a = new Date(p.edges[i]);
  if (p.hourly) return `${dayKey(a)} ${a.getHours()} 时`;
  const last = localDayStart(new Date(p.edges[i + 1]), -1);
  return p.span === 1 || dayKey(a) === dayKey(last) ? dayKey(a) : `${dayKey(a)} 至 ${dayKey(last)}`;
}

/** 首、中、尾三个刻度。 */
export function axisText(p: UsagePlan): string[] {
  if (p.days === 1) return ["0 时", "12 时", "24 时"];
  const label = (d: Date) => (p.days >= 365 ? dayKey(d).slice(0, 7) : dayKey(d).slice(5)).replace("-", "/");
  if (p.days === 2) return [label(p.from), label(p.to)];
  return [p.from, localDayStart(p.from, Math.floor((p.days - 1) / 2)), p.to].map(label);
}

/** 从结束日向前数连续有用量的自然日，可跨过范围起点；今天还没用时从昨天数起。 */
export function streakDays(days: readonly (readonly [string, number])[], to: Date, now: Date): number {
  const used = new Set(days.filter(([, n]) => n > 0).map(([d]) => d));
  let at = localDayStart(to);
  if (dayKey(at) === dayKey(now) && !used.has(dayKey(at))) at = localDayStart(at, -1);
  let n = 0;
  while (used.has(dayKey(at))) {
    n++;
    at = localDayStart(at, -1);
  }
  return n;
}

export const exact = (n: number) => Math.round(n).toLocaleString("en-US");

/** 达到阈值后用 K / M / B / T 缩写，最多三位有效小数位。 */
export function short(n: number, threshold = 1e6): string {
  if (n < threshold) return exact(n);
  let unit = Math.min(4, Math.floor(Math.log10(n) / 3));
  const text = () => {
    const v = n / 1000 ** unit;
    return v.toFixed(v >= 100 ? 1 : 2);
  };
  // 四舍五入后凑满 1000 时进到下一档，避免出现 1000K
  if (Number(text()) >= 1000 && unit < 4) unit++;
  return `${text().replace(/\.?0+$/, "")}${["", "K", "M", "B", "T"][unit]}`;
}

export function percent(part: number, whole: number): string {
  return whole > 0 ? `${((100 * part) / whole).toFixed(1)}%` : "—";
}

/** 脱敏后的项目名：首字、三枚爪印、尾字，必要时加固定编号。 */
export interface MaskedName {
  first: string;
  last: string;
  id: string;
}

const segmenter = new Intl.Segmenter("zh", { granularity: "grapheme" });

/** 编号取自全部历史项目的首次出现顺序，切换时间、排序和翻页都不会改变。 */
export function maskProjects(directory: readonly { key: string; name: string }[]): Map<string, MaskedName> {
  const list = directory.filter((p) => p.key).map(({ key, name }) => {
    const parts = Array.from(segmenter.segment(name.trim()), (x) => x.segment);
    return { key, first: parts.length > 1 ? parts[0] : "", last: parts.length > 2 ? parts.at(-1)! : "" };
  });
  const seen = new Map<string, number>();
  const sig = (p: { first: string; last: string }) => JSON.stringify([p.first, p.last]);
  for (const p of list) seen.set(sig(p), (seen.get(sig(p)) ?? 0) + 1);
  return new Map(list.map((p, i) => [p.key, {
    first: p.first || "项目",
    last: p.last,
    id: !p.first || seen.get(sig(p))! > 1 ? `#${String(i + 1).padStart(2, "0")}` : "",
  }]));
}

export const maskedText = (m: MaskedName) => `${m.first}***${m.last}${m.id && ` ${m.id}`}`;
