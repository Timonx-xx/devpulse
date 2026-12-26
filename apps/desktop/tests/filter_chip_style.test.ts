import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";

const paletteCss = readFileSync(new URL("../src/palette.css", import.meta.url), "utf8");
const stylesCss = readFileSync(new URL("../src/styles.css", import.meta.url), "utf8");

const [lightBlock, restAfterDark] = paletteCss.split(':root[data-theme="dark"]');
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
const contrast = (a: Rgb, b: Rgb) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);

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
  const light = { hex: parseHexVars(lightBlock), rgba: parseRgbaVars(lightBlock) };
  const dark = { hex: parseHexVars(darkBlock), rgba: parseRgbaVars(darkBlock) };

  test.each([
    ["浅色", light],
    ["深色", dark],
  ] as const)("%s主题：选中 chip 文字与底色及悬停底色对比度均不低于 4.5:1", (_, palette) => {
    const fg = rgb(palette.hex["accent-text"]);
    const canvas = rgb(palette.hex["bg-canvas"]);
    const surface = rgb(palette.hex["bg-surface"]);
    const onCanvas = composite(palette.rgba["accent-subtle"], canvas);
    const hoverCanvas = composite(palette.rgba["accent-subtle-hover"], canvas);
    const onSurface = composite(palette.rgba["accent-subtle"], surface);
    const hoverSurface = composite(palette.rgba["accent-subtle-hover"], surface);

    expect(contrast(fg, onCanvas)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(fg, hoverCanvas)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(fg, onSurface)).toBeGreaterThanOrEqual(4.5);
    expect(contrast(fg, hoverSurface)).toBeGreaterThanOrEqual(4.5);
  });

  test("全站同类筛选 chip 均统一采用强调柔底描边，且不被中性灰覆盖稀释", () => {
    for (const sel of FILTER_CHIP_SELECTORS) {
      const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const matches = [...stylesCss.matchAll(new RegExp(`${escaped}\\s*\\{([^}]*)\\}`, "g"))];
      expect(matches.length, `缺少 ${sel} 规则`).toBeGreaterThan(0);
      const lastBody = matches[matches.length - 1][1];
      expect(lastBody, `${sel} 应使用强调柔底`).toMatch(/var\(--(chip-on-bg|accent-subtle)\)/);
      expect(lastBody, `${sel} 应使用强调文字`).toMatch(/var\(--(chip-on-fg|accent-text)\)/);
      expect(lastBody, `${sel} 应加粗至 500 或 600`).toMatch(/font-weight:\s*(500|600)/);
      expect(lastBody, `${sel} 应包含强调描边`).toMatch(/var\(--(chip-on-bd|accent-border)\)/);
      expect(
        stylesCss,
        `${sel} 悬停态应保持强调柔底悬停`,
      ).toMatch(new RegExp(`${escaped}:hover\\s*\\{[^}]*var\\(--(chip-on-hover-bg|accent-subtle-hover)\\)`));
    }

    // 防止底部通用中性灰覆盖块再次把筛选 chip 稀释回 --fill / --fill2
    const neutralOverrideStart = stylesCss.indexOf("/* 列表与卡片选中保持中性灰");
    if (neutralOverrideStart > 0) {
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
    }
  });
});
