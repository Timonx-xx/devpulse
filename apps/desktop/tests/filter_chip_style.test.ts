import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";

const paletteCss = readFileSync(new URL("../src/palette.css", import.meta.url), "utf8");
const stylesCss = readFileSync(new URL("../src/styles.css", import.meta.url), "utf8");

const parseHexVars = (block: string) =>
  Object.fromEntries([...block.matchAll(/--([\w-]+):\s*(#[0-9a-f]{6})/gi)].map((m) => [m[1], m[2]]));
const [lightPalette, darkPalette] = paletteCss.split(':root[data-theme="dark"]').map(parseHexVars);

type Rgb = [number, number, number];
const rgb = (hex: string): Rgb => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16)) as Rgb;
const mix = (a: Rgb, b: Rgb, ratioA: number): Rgb =>
  a.map((v, i) => v * ratioA + b[i] * (1 - ratioA)) as Rgb;
const lum = (c: Rgb) => {
  const [r, g, b] = c.map((v) =>
    v / 255 <= 0.03928 ? v / 255 / 12.92 : ((v / 255 + 0.055) / 1.055) ** 2.4,
  );
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};
const contrast = (a: Rgb, b: Rgb) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);

function extractBlock(css: string, selector: string): string {
  const idx = css.indexOf(selector);
  expect(idx, `未找到样式块 ${selector}`).toBeGreaterThanOrEqual(0);
  const open = css.indexOf("{", idx);
  const close = css.indexOf("}", open);
  return css.slice(open + 1, close);
}

function parseColorMixPct(block: string, varName: string): number {
  const re = new RegExp(`${varName}:\\s*color-mix\\(in srgb,\\s*var\\(--primary\\)\\s*(\\d+)%,\\s*var\\(--canvas\\)\\)`);
  const m = block.match(re);
  expect(m, `未在样式块中找到 ${varName} 的 color-mix 定义`).toBeTruthy();
  return Number(m![1]) / 100;
}

const FILTER_CHIP_SELECTORS = [
  ".team-chip.on",
  ".kb-chips button.on",
  ".feishu-subtab.on",
  ".hist-chip.on",
  ".hist-tag-pill.on",
  ".drift-hist-tab.on",
  ".kb-attrs button.on",
  ".sp-tabs button.on",
  ".agent-inspector-tabs button.on",
  ".us-pop.on",
] as const;

describe("全站筛选 chip 统一选中态样式与对比度", () => {
  const rootLightBlock = extractBlock(stylesCss, ":root {");
  const rootDarkBlock = extractBlock(stylesCss, ':root[data-theme="dark"] {');

  test.each([
    ["浅色", lightPalette, rootLightBlock],
    ["深色", darkPalette, rootDarkBlock],
  ] as const)("%s主题：选中 chip 文字与底色及悬停底色对比度均不低于 4.5:1", (_, palette, block) => {
    const onPct = parseColorMixPct(block, "--chip-on-bg");
    const hoverPct = parseColorMixPct(block, "--chip-on-hover-bg");
    const fg = rgb(palette["primary-text"]);
    const onBg = mix(rgb(palette.primary), rgb(palette.canvas), onPct);
    const hoverBg = mix(rgb(palette.primary), rgb(palette.canvas), hoverPct);

    expect(contrast(fg, onBg)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(fg, hoverBg)).toBeGreaterThanOrEqual(4.5);
  });

  test("全站同类筛选 chip 均统一采用 --chip-on-* 描边+加粗，且不被中性灰覆盖稀释", () => {
    for (const sel of FILTER_CHIP_SELECTORS) {
      const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const matches = [...stylesCss.matchAll(new RegExp(`${escaped}\\s*\\{([^}]*)\\}`, "g"))];
      expect(matches.length, `缺少 ${sel} 规则`).toBeGreaterThan(0);
      const lastBody = matches[matches.length - 1][1];
      expect(lastBody, `${sel} 应使用 --chip-on-bg`).toContain("var(--chip-on-bg)");
      expect(lastBody, `${sel} 应使用 --chip-on-fg`).toContain("var(--chip-on-fg)");
      expect(lastBody, `${sel} 应加粗至 600`).toMatch(/font-weight:\s*600/);
      expect(lastBody, `${sel} 应包含 --chip-on-bd 描边`).toContain("var(--chip-on-bd)");
      expect(
        stylesCss,
        `${sel} 悬停态应保持 --chip-on-hover-bg`,
      ).toMatch(new RegExp(`${escaped}:hover\\s*\\{[^}]*var\\(--chip-on-hover-bg\\)`));
    }

    // 防止底部通用中性灰覆盖块再次把筛选 chip 稀释回 --fill / --fill2
    const neutralOverrideStart = stylesCss.indexOf("/* 列表与卡片选中保持中性灰");
    expect(neutralOverrideStart).toBeGreaterThan(0);
    const neutralSection = stylesCss.slice(neutralOverrideStart, neutralOverrideStart + 1200);
    for (const sel of [
      ".team-chip.on",
      ".kb-chips button.on",
      ".feishu-subtab.on",
      ".hist-chip.on",
      ".hist-tag-pill.on",
      ".drift-hist-tab.on",
      ".us-pop.on",
    ]) {
      expect(neutralSection, `底部中性灰块不应覆盖 ${sel}`).not.toContain(sel);
    }
  });
});
