import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";

const css = readFileSync(new URL("../src/palette.css", import.meta.url), "utf8");
const [lightBlock, restAfterDark] = css.split(':root[data-theme="dark"]');
const darkBlock = restAfterDark.split("/* 衍生焦点环")[0];

const parseHexVars = (block: string) =>
  Object.fromEntries([...block.matchAll(/--([\w-]+):\s*(#[0-9a-f]{6})/gi)].map((m) => [m[1], m[2]]));
const parseRgbaVars = (block: string) =>
  Object.fromEntries(
    [...block.matchAll(/--([\w-]+):\s*rgba\(\s*(\d+)\s*,\s*(\d+)\s*,\s*(\d+)\s*,\s*([0-9.]+)\s*\)/gi)].map((m) => [
      m[1],
      [Number(m[2]), Number(m[3]), Number(m[4]), Number(m[5])] as Rgba,
    ]),
  );

type Rgb = [number, number, number];
type Rgba = [number, number, number, number];

const light = { hex: parseHexVars(lightBlock), rgba: parseRgbaVars(lightBlock) };
const dark = { hex: parseHexVars(darkBlock), rgba: parseRgbaVars(darkBlock) };

const rgb = (hex: string): Rgb => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)) as Rgb;
const composite = (fg: Rgba, bg: Rgb): Rgb => [
  fg[0] * fg[3] + bg[0] * (1 - fg[3]),
  fg[1] * fg[3] + bg[1] * (1 - fg[3]),
  fg[2] * fg[3] + bg[2] * (1 - fg[3]),
];
const lum = (c: Rgb) => {
  const [r, g, b] = c.map((v) =>
    v / 255 <= 0.03928 ? v / 255 / 12.92 : ((v / 255 + 0.055) / 1.055) ** 2.4,
  );
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const ratio = (a: Rgb, b: Rgb) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);

const READABLE_TEXT_TOKENS = [
  "text-primary",
  "text-secondary",
  "text-tertiary",
  "accent-text",
  "success-text",
  "warning-text",
  "danger-text",
  "info-text",
  "cat-violet",
  "cat-aqua",
  "cat-rose",
  "cat-apricot",
  "feishu-badge-text",
] as const;

const SOLID_BG_TOKENS = [
  "bg-editor",
  "bg-control",
  "bg-rail",
  "bg-canvas",
  "bg-bubble",
  "bg-surface",
  "bg-code",
  "bg-raised",
  "bg-tile",
  "bg-seg-thumb",
  "bg-popover",
  "bg-dialog",
  "bg-rail-hover",
  "bg-rail-selected",
  "bg-rail-selected-hover",
  "bg-rail-pressed",
] as const;

const SOLID_BUTTON_TOKENS = [
  "accent",
  "accent-hover",
  "accent-active",
  "danger",
  "danger-hover",
  "danger-active",
  "success",
  "success-hover",
  "success-active",
  "warning",
  "warning-hover",
  "warning-active",
] as const;

const SUBTLE_BADGE_PAIRS = [
  ["accent-text", "accent-subtle"],
  ["accent-text", "accent-subtle-hover"],
  ["success-text", "success-subtle"],
  ["warning-text", "warning-subtle"],
  ["danger-text", "danger-subtle"],
  ["info-text", "info-subtle"],
  ["feishu-badge-text", "feishu-badge-bg"],
  ["git-pushed", "git-pushed-bg"],
  ["git-merged", "git-merged-bg"],
  ["git-unpushed", "git-unpushed-bg"],
  ["git-dirty", "git-dirty-bg"],
] as const;

/** 选中与按下的底色会抬亮，叠在上面的三级文字统一提为二级（styles.css 的 .sel 规则），因此不要求三级文字在这些底上达标 */
const LIFTED_BG = new Set(["bg-rail-selected", "bg-rail-selected-hover", "bg-rail-pressed", "bg-seg-thumb"]);
const readableOn = (bg: string) => READABLE_TEXT_TOKENS.filter((fg) => fg !== "text-tertiary" || !LIFTED_BG.has(bg));

test("选中行里的三级文字提为二级", () => {
  const styles = readFileSync(new URL("../src/styles.css", import.meta.url), "utf8");
  expect(styles).toMatch(/:is\([^)]*\.nav\.sel[^)]*\.row\.sel[^)]*\) \{ --text-tertiary: var\(--text-secondary\); \}/);
});

describe.each([
  ["浅色", light],
  ["深色", dark],
] as const)("%s 双主题令牌矩阵", (_, p) => {
  const check = (fg: string, bg: Rgb, at: string) => {
    const hex = p.hex[fg];
    if (!hex) return [`缺少前景色令牌 --${fg}`];
    const r = ratio(rgb(hex), bg);
    return r < 4.5 ? [`--${fg} 在 ${at} 上只有 ${r.toFixed(2)}:1`] : [];
  };

  test("全部可读文字与分类文字在全部实色底和透明选中底上不低于 4.5:1", () => {
    const solidFails = SOLID_BG_TOKENS.flatMap((bg) => {
      const hex = p.hex[bg];
      if (!hex) return [`缺少背景色令牌 --${bg}`];
      return readableOn(bg).flatMap((fg) => check(fg, rgb(hex), `--${bg}`));
    });
    const overlayFails = (["fill-selected", "fill-selected-hover"] as const).flatMap((fill) => {
      const overlay = p.rgba[fill];
      if (!overlay) return [`缺少透明叠加令牌 --${fill}`];
      return (["bg-canvas", "bg-surface", "bg-popover"] as const).flatMap((base) => {
        const bg = composite(overlay, rgb(p.hex[base]));
        return READABLE_TEXT_TOKENS.filter((fg) => fg !== "text-tertiary").flatMap((fg) => check(fg, bg, `--${fill}@--${base}`));
      });
    });
    expect([...solidFails, ...overlayFails]).toEqual([]);
  });

  test("同色柔底徽标与激活筛选胶囊在画布和卡片底上不低于 4.5:1", () => {
    const fails = SUBTLE_BADGE_PAIRS.flatMap(([fg, subtle]) => {
      const overlay = p.rgba[subtle];
      if (!overlay) return [`缺少柔底令牌 --${subtle}`];
      return (["bg-canvas", "bg-surface"] as const).flatMap((base) => {
        const bg = composite(overlay, rgb(p.hex[base]));
        return check(fg, bg, `--${subtle}@--${base}`);
      });
    });
    expect(fails).toEqual([]);
  });

  test("实底按钮承载 --text-on-solid 反白文字不低于 4.5:1", () => {
    const fails = SOLID_BUTTON_TOKENS.flatMap((bg) => {
      const hex = p.hex[bg];
      if (!hex) return [`缺少实底令牌 --${bg}`];
      return check("text-on-solid", rgb(hex), `--${bg}`);
    });
    expect(fails).toEqual([]);
  });

  test("三级正文层级单调递增：一级 > 二级 > 三级", () => {
    const [a, b, c] = (["text-primary", "text-secondary", "text-tertiary"] as const).map((k) =>
      ratio(rgb(p.hex[k]), rgb(p.hex["bg-canvas"])),
    );
    expect(a).toBeGreaterThan(b);
    expect(b).toBeGreaterThan(c);
  });

  test("选中阶梯严格高于悬停：lum_delta(hover) < lum_delta(selected) < lum_delta(selected-hover)", () => {
    const railBase = lum(rgb(p.hex["bg-rail"]));
    const railHover = Math.abs(lum(rgb(p.hex["bg-rail-hover"])) - railBase);
    const railSel = Math.abs(lum(rgb(p.hex["bg-rail-selected"])) - railBase);
    const railSelHover = Math.abs(lum(rgb(p.hex["bg-rail-selected-hover"])) - railBase);
    expect(railHover).toBeLessThan(railSel);
    expect(railSel).toBeLessThan(railSelHover);

    const canvasRgb = rgb(p.hex["bg-canvas"]);
    const canvasBase = lum(canvasRgb);
    const fillHover = Math.abs(lum(composite(p.rgba["fill-hover"], canvasRgb)) - canvasBase);
    const fillSel = Math.abs(lum(composite(p.rgba["fill-selected"], canvasRgb)) - canvasBase);
    const fillSelHover = Math.abs(lum(composite(p.rgba["fill-selected-hover"], canvasRgb)) - canvasBase);
    expect(fillHover).toBeLessThan(fillSel);
    expect(fillSel).toBeLessThan(fillSelHover);
  });
});
