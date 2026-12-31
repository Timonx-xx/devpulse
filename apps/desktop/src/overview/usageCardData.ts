import type { UsageCommitCount, UsageStats } from "../api";
import type { GlyphName } from "./miaomo";
import { axisText, bucketText, chartTitle, dateText, exact, maskProjects, percent, serialText, streakDays, type MaskedName, type UsagePlan } from "./usageRange";

export type RowColor = "bar" | "rust" | "slate" | "pad";

export interface CardRow {
  key: string;
  color: RowColor;
  /** 模型行为厂家，项目行为名次。 */
  lead: string;
  name: string | MaskedName;
  effort?: string;
  hint?: string;
  value: number;
  /** 无项目的任务合计，不算作一个项目。 */
  loose?: boolean;
}

export interface CardMetric {
  glyph: GlyphName;
  label: string;
  /** 空值为不适用或尚未读到。 */
  value: number | null;
  /** 只统计到一部分，数值是下限。 */
  more?: boolean;
  hint?: string;
}

/** 屏幕卡片与导出长图共用的内容，两处显示必然一致。 */
export interface UsageCardData {
  date: string;
  serial: string;
  /** 底栏说明；有筛选时写明只含哪部分。 */
  scope: string;
  total: number;
  input: number;
  output: number;
  cache: string;
  streak: number;
  chartTitle: string;
  bars: { text: string; value: number }[];
  axis: string[];
  metrics: CardMetric[];
  models: CardRow[];
  projects: CardRow[];
  projectCount: number;
  masked: boolean;
}

/** 三家常用厂家各用一色，其余统一中性色；每行都写明厂家，颜色只作辅助。 */
const VENDOR_COLOR: Record<string, RowColor> = { OpenAI: "bar", Anthropic: "rust", Google: "slate" };
const UNKNOWN_VENDOR = "未识别";

export function buildUsageCard({ stats, plan, commits, showNames, filters, now }: {
  stats: UsageStats;
  plan: UsagePlan;
  /** null 表示当前筛选下提交数不适用或读取失败。 */
  commits: UsageCommitCount | null;
  showNames: boolean;
  filters: string[];
  now: Date;
}): UsageCardData {
  const masks = maskProjects(stats.directory);
  const { sum } = stats;
  // 自定义模型名常含内部代号，与项目名一起脱敏
  const custom = [...new Set(stats.models.filter((m) => m.vendor === UNKNOWN_VENDOR && m.model).map((m) => m.model))].sort();
  const projects = stats.projects.filter((p) => p.key);
  const incomplete = !!commits && (commits.partial || commits.failed.length > 0);
  return {
    date: dateText(plan),
    serial: serialText(plan),
    scope: filters.length ? `本机个人用量 · 仅 ${filters.join(" · ")}` : "本机个人用量",
    total: sum.total,
    input: sum.input,
    output: sum.output,
    cache: percent(sum.cache_read ?? 0, sum.cache_base),
    streak: streakDays(stats.days, plan.to, now),
    chartTitle: chartTitle(plan),
    bars: stats.buckets.map((value, i) => ({ text: bucketText(plan, i), value })),
    axis: axisText(plan),
    metrics: [
      { glyph: "project", label: "项目", value: projects.length },
      { glyph: "task", label: "任务", value: sum.tasks },
      {
        glyph: "commit",
        label: "提交",
        value: commits?.count ?? null,
        more: incomplete,
        hint: !commits ? "按 Agent 或用途筛选时无法归属提交" : commits.failed.length ? `${commits.failed.length} 个仓库读取失败` : commits.partial ? "仓库提交过多，只统计了较近的部分" : undefined,
      },
      { glyph: "request", label: "请求", value: sum.requests, hint: sum.requests_estimated ? "部分 Agent 未逐次上报，含估算" : undefined },
    ],
    models: stats.models.map((m, i) => {
      const hidden = !showNames && m.vendor === UNKNOWN_VENDOR && !!m.model;
      return {
        key: `m${i}`,
        color: VENDOR_COLOR[m.vendor] ?? "pad",
        lead: m.vendor,
        name: hidden ? `自定义模型 #${custom.indexOf(m.model) + 1}` : m.name,
        effort: m.effort || "未上报",
        hint: hidden ? undefined : m.raw_ids.filter(Boolean).join("、") || undefined,
        value: m.sum.total,
      };
    }),
    projects: stats.projects.map((p, i) => ({
      key: `p${i}`,
      color: "bar",
      lead: String(i + 1).padStart(2, "0"),
      name: p.key && !showNames ? masks.get(p.key) ?? { first: "项目", last: "", id: "" } : p.name,
      value: p.sum.total,
      loose: !p.key,
    })),
    projectCount: projects.length,
    masked: !showNames,
  };
}

/** 收起时最后一行的名称。 */
export function restLabel(rest: CardRow[], project: boolean): string {
  return `其他 ${rest.length} ${!project ? "组" : rest.some((r) => r.loose) ? "项" : "个项目"}`;
}

export const metricText = (m: CardMetric, fmt: (n: number) => string = exact) => (m.value === null ? "—" : fmt(m.value) + (m.more ? "+" : ""));
