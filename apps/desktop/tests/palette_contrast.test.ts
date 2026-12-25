import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";

const css = readFileSync(new URL("../src/palette.css", import.meta.url), "utf8");
const vars = (block: string) => Object.fromEntries([...block.matchAll(/--([\w-]+): (#[0-9a-f]{6})/g)].map((m) => [m[1], m[2]]));
const [light, dark] = css.split(':root[data-theme="dark"]').map(vars);

type Rgb = number[];
const rgb = (hex: string): Rgb => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16));
const mix = (a: Rgb, b: Rgb, p: number) => a.map((v, i) => v * p + b[i] * (1 - p));
const lum = (c: Rgb) => {
  const [r, g, b] = c.map((v) => (v / 255 <= 0.03928 ? v / 255 / 12.92 : ((v / 255 + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const ratio = (a: Rgb, b: Rgb) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);

describe.each([["浅色", light], ["深色", dark]] as const)("%s 色板", (_, p) => {
  const low = (fg: string, bg: Rgb, at: string) => { const r = ratio(rgb(p[fg]), bg); return r < 4.5 ? [`--${fg} 在 ${at} 上只有 ${r.toFixed(2)}:1`] : []; };

  test("三级文字与强调文字在各层底色上不低于 4.5:1", () => {
    const bad = ["canvas", "surface", "rail", "popover", "tile", "editor", "control"].flatMap((bg) =>
      ["ink", "secondary", "quiet", "primary-text", "positive", "caution", "negative"].flatMap((fg) => low(fg, rgb(p[bg]), bg)));
    expect([...bad, ...low("ink", rgb(p["rail-active"]), "rail-active"), ...low("secondary", rgb(p["rail-active"]), "rail-active")]).toEqual([]);
  });

  test("同色浅底徽标上的文字不低于 4.5:1", () => {
    expect([["positive", 0.15], ["caution", 0.18], ["negative", 0.13]].flatMap(([k, a]) =>
      low(k as string, mix(rgb(p[k as string]), rgb(p.surface), a as number), `${k} 徽标`))).toEqual([]);
  });

  test("层级有区分：正文 > 次要 > 弱", () => {
    const [a, b, c] = ["ink", "secondary", "quiet"].map((k) => ratio(rgb(p[k]), rgb(p.canvas)));
    expect(a).toBeGreaterThan(b);
    expect(b).toBeGreaterThan(c);
  });
});
