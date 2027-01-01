import { describe, expect, test } from "vitest";
import type { UsageStats, UsageSum } from "../src/api";
import { buildUsageCard, metricText, restLabel } from "../src/overview/usageCardData";
import { EXPORT_IMAGE_SCALE, imageName, imageScale, wrapText } from "../src/overview/usageImage";
import { axisText, bucketText, chartTitle, dateText, maskProjects, maskedText, percent, serialText, short, spanError, streakDays, usagePlan } from "../src/overview/usageRange";

const NOW = new Date(2026, 11, 31, 15, 30);
const NONE = { from: "", to: "" };
const at = (y: number, m: number, d: number, h = 0, min = 0) => new Date(y, m - 1, d, h, min).getTime();

describe("时间范围", () => {
  test("今天按小时分桶，上一周期只取到昨天同一时刻", () => {
    const p = usagePlan("1", NONE, NOW);
    expect(p.edges).toHaveLength(25);
    expect([p.edges[0], p.edges[24]]).toEqual([at(2026, 12, 31), at(2027, 1, 1)]);
    expect(p.previous).toEqual([at(2026, 12, 30), at(2026, 12, 30, 15, 30)]);
    expect([chartTitle(p), dateText(p), serialText(p), bucketText(p, 9)]).toEqual(["每小时 Token", "2026.12.31", "MM / 261231 · 1D", "2026-12-31 9 时"]);
  });

  test("各固定档首尾都含，柱数不超过 31，末桶可不足整段", () => {
    for (const [range, bars, title] of [["7", 7, "每日 Token"], ["30", 30, "每日 Token"], ["90", 30, "每 3 天 Token"], ["180", 30, "每 6 天 Token"], ["365", 31, "每 12 天 Token"]] as const) {
      const p = usagePlan(range, NONE, NOW);
      expect(p.days).toBe(Number(range));
      expect([p.edges.length - 1, chartTitle(p), p.edges.at(-1)]).toEqual([bars, title, at(2027, 1, 1)]);
      expect(p.edges.every((v, i) => !i || v > p.edges[i - 1])).toBe(true);
    }
    const year = usagePlan("365", NONE, NOW);
    expect([dateText(year), axisText(year)]).toEqual(["2026.01.01 — 2026.12.31", ["2026/01", "2026/07", "2026/12"]]);
    expect(bucketText(year, 30)).toBe("2026-12-27 至 2026-12-31");
  });

  test("自定义范围跨年可用，已结束的范围与完整的上一周期对比", () => {
    const p = usagePlan("custom", { from: "2024-02-27", to: "2024-03-02" }, NOW);
    expect(p.days).toBe(5);
    expect(p.previous).toEqual([at(2024, 2, 22), at(2024, 2, 27)]);
    expect(usagePlan("custom", { from: "2023-01-01", to: "2025-12-31" }, NOW).edges.length).toBeLessThanOrEqual(32);
  });

  test("自定义日期校验", () => {
    expect(spanError({ from: "2026-12-01", to: "2026-12-31" }, NOW)).toBeNull();
    expect(spanError({ from: "2026-12-02", to: "2026-12-01" }, NOW)).toContain("不能晚于结束日期");
    expect(spanError({ from: "2026-12-02", to: "2027-01-01" }, NOW)).toContain("不能晚于今天");
    expect(spanError({ from: "2026-02-30", to: "2026-12-01" }, NOW)).toContain("请选择");
  });

  test("连续使用从最近一次使用的那天往前数，可跨过范围起点，隔几天没用也不归零", () => {
    const days = ["2026-12-27", "2026-12-28", "2026-12-29", "2026-12-30"].map((d) => [d, 5] as [string, number]);
    const end = new Date(2026, 11, 31);
    expect(streakDays(days, end)).toBe(4);
    expect(streakDays([...days, ["2026-12-31", 1]], end)).toBe(5);
    // 最近两天都没用：旧口径会得到 0
    expect(streakDays([...days.slice(0, 2), ["2026-12-29", 0], ["2026-12-30", 0]], end)).toBe(2);
    expect(streakDays([["2026-12-20", 5], ["2026-12-22", 5]], end)).toBe(1);
    // 结束日之后的用量不算；此前从未用过才是 0
    expect(streakDays(days, new Date(2026, 11, 28))).toBe(2);
    expect(streakDays(days, new Date(2026, 11, 26))).toBe(0);
  });
});

describe("数字与脱敏", () => {
  test("缩写到 K/M/B/T，凑满 1000 时进档", () => {
    expect([short(999_999), short(1e6), short(16.78e12), short(791.1e9), short(999_999, 1e4), short(48, 1e4), short(120_000_000), short(3.2e15)]).toEqual(["999,999", "1M", "16.78T", "791.1B", "1M", "48", "120M", "3200T"]);
    expect([percent(1, 3), percent(0, 0)]).toEqual(["33.3%", "—"]);
  });

  test("保留首尾，两字只留首字，单字用编号，重名编号固定", () => {
    const dir = [["a", "支付网关"], ["b", "数据"], ["c", "Q"], ["", "独立 / 临时任务"], ["d", "支付中台网关"], ["e", "👨‍👩‍👧家庭账本"]].map(([key, name]) => ({ key, name }));
    const m = maskProjects(dir);
    expect(["a", "b", "c", "d", "e"].map((k) => maskedText(m.get(k)!))).toEqual(["支***关 #01", "数***", "项目*** #03", "支***关 #04", "👨‍👩‍👧***本"]);
    expect(m.has("")).toBe(false);
  });
});

const sum = (total: number, o: Partial<UsageSum> = {}): UsageSum => ({ total, input: total, fresh: total, cache_read: null, cache_write: null, cache_base: 0, output: 0, reasoning: 0, requests: 1, requests_estimated: false, tasks: 1, turns: 1, turns_ended: 1, turns_recorded: 1, completed: 1, failed: 0, interrupted: 0, busy_ms: 0, ...o });
const stats = (o: Partial<UsageStats> = {}): UsageStats => ({
  sum: sum(100), previous: null, buckets: Array(30).fill(0), engines: [], purposes: [], tasks: [], days: [], spaces: [], first_at: 1, foreign_turns: 0,
  models: [{ vendor: "未识别", model: "acme-internal", name: "acme-internal", raw_ids: ["acme-internal"], effort: "", effort_requested: false, sum: sum(100) }],
  projects: [{ key: "a", name: "机密项目甲", sum: sum(70) }, { key: "", name: "独立 / 临时任务", sum: sum(30) }],
  directory: [{ key: "a", name: "机密项目甲" }, { key: "", name: "独立 / 临时任务" }],
  ...o,
});
const card = (o: Partial<Parameters<typeof buildUsageCard>[0]> = {}) =>
  buildUsageCard({ stats: stats(), plan: usagePlan("30", NONE, NOW), commits: { count: 3, partial: false, failed: [] }, showNames: false, filters: [], ...o });

describe("卡片与长图内容", () => {
  test("默认脱敏时整份数据都不含项目全名与自定义模型名", () => {
    const text = JSON.stringify(card());
    expect(text).not.toMatch(/机密项目甲|密项目|acme/);
    expect(card().models[0].name).toBe("自定义模型 #1");
    expect(JSON.stringify(card({ showNames: true }))).toMatch(/机密项目甲.*|acme-internal/);
  });

  test("无项目的任务单独成行，不算一个项目", () => {
    const c = card();
    expect([c.projectCount, c.projects.length, c.metrics[0].value]).toEqual([1, 2, 1]);
    expect([restLabel(c.projects, true), restLabel(c.projects.slice(0, 1), true), restLabel(c.models, false)]).toEqual(["其他 2 项", "其他 1 个项目", "其他 1 组"]);
  });

  test("缺失不写成零：缓存未上报与提交不适用都显示横线，部分读取标明下限", () => {
    expect(card().cache).toBe("—");
    expect(card({ stats: stats({ sum: sum(100, { cache_read: 0, cache_base: 100 }) }) }).cache).toBe("0.0%");
    expect(metricText(card({ commits: null }).metrics[2])).toBe("—");
    expect(metricText(card({ commits: { count: 3, partial: false, failed: ["x"] } }).metrics[2])).toBe("3+");
  });

  test("文件名标明是否含项目名；默认 5 倍导出清晰度（相对旧版 2 倍提升 2.5 倍），超长图平滑降倍率而不截断", () => {
    expect(imageName(card())).toBe("Miaomo-完整用量-部分脱敏-2026.12.02_2026.12.31.png");
    expect(imageName(card({ showNames: true }))).toContain("含项目名");
    expect(EXPORT_IMAGE_SCALE).toBe(5);
    expect(imageScale(1200)).toBe(5);
    expect(imageScale(3000)).toBe(5);
    expect(880 * imageScale(1200)).toBe(4400);
    for (const h of [8_000, 20_000, 60_000]) {
      const s = imageScale(h);
      expect(h * s).toBeLessThanOrEqual(32_000);
      expect(880 * h * s * s).toBeLessThanOrEqual(120e6 + 1);
    }
  });

  test("长名称折行后内容完整", () => {
    const lines = wrapText("very-long-model-name", 6, (s) => s.length);
    expect(lines.every((l) => l.length <= 6)).toBe(true);
    expect(lines.join("")).toBe("very-long-model-name");
  });
});
