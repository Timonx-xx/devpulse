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
  ".preset-chip.on",
  "button.chip.on",
  ".kb-chips button.on",
  ".feishu-subtab.on",
  ".hist-chip.on",
  ".hist-tag-pill.on",
  ".drift-hist-tab.on",
  ".kb-attrs button.on",
  ".sp-tabs button.on",
  ".agent-inspector-tabs button.on",
  ".us-pop.on",
  ".kbqa-att-btn.on",
] as const;

const S1A_RAIL_SELECTORS = [
  ".side .nav.sel",
  ".row.sel",
  ".space-sw[aria-expanded=true]",
] as const;

const S1B_BROWSE_SELECTORS = [
  ".nav.sel",
  ".set-nav .nav.sel",
  ".kb-row.sel",
  ".gb-all.on",
  ".br.on",
  ".git-row.on",
  ".sp-file.sel",
  ".commit-file-row.sel",
  ".store-files button.on",
  ".sp-row[aria-selected=true]",
] as const;

const S3B_CARD_SELECTORS = [
  ".team-mode.on",
  ".feishu-bind-card.sel",
  ".feishu-all-btn.sel",
  ".feishu-sub-row.sel",
  ".sync-ver.sel",
  ".req-draft-item.sel",
  ".kb-cats .on",
  ".hl-card.active",
  ".mig-step-btn.on",
  ".route-node[aria-pressed=true]",
] as const;

describe("全站双轨选中态体系与对比度回归守护", () => {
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

  test("S3a 全站筛选胶囊统一采用 --accent-subtle + --accent-border + --accent-text 及悬停/按下态", () => {
    for (const sel of FILTER_CHIP_SELECTORS) {
      const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const matches = [...stylesCss.matchAll(new RegExp(`${escaped}\\s*\\{([^}]*)\\}`, "g"))];
      expect(matches.length, `缺少 ${sel} 规则`).toBeGreaterThan(0);
      const lastBody = matches[matches.length - 1][1];
      expect(lastBody, `${sel} 应使用 --accent-subtle`).toContain("var(--accent-subtle)");
      expect(lastBody, `${sel} 应使用 --accent-text`).toContain("var(--accent-text)");
      expect(lastBody, `${sel} 应包含 --accent-border 描边`).toContain("var(--accent-border)");
      expect(lastBody, `${sel} 应引用字重令牌`).toMatch(/font-weight:\s*var\(--fw-(medium|strong)\)/);
      expect(
        stylesCss,
        `${sel} 悬停态应使用 --accent-subtle-hover`,
      ).toMatch(new RegExp(`${escaped}:hover(?:\\:not\\(:disabled\\))?\\s*\\{[^}]*var\\(--accent-subtle-hover\\)`));
      expect(
        stylesCss,
        `${sel} 按下态应使用 --accent-subtle-active`,
      ).toMatch(new RegExp(`${escaped}:active(?:\\:not\\(:disabled\\))?\\s*\\{[^}]*var\\(--accent-subtle-active\\)`));
    }

    // 确认旧版末尾一刀切中性灰覆盖块已彻底移除
    expect(stylesCss).not.toContain("/* 列表与卡片选中保持中性灰");
  });

  test("设置页保留的预设 chip 全部统一采用 .preset-chip 与 aria-pressed，不再混用实心主按钮", () => {
    const settingsTsx = readFileSync(new URL("../src/pages/SettingsPage.tsx", import.meta.url), "utf8");
    const presetBlocks = [...settingsTsx.matchAll(/className="archive-presets"[\s\S]*?<\/div>/g)];
    expect(presetBlocks.length).toBeGreaterThanOrEqual(5);
    for (const [block] of presetBlocks) {
      expect(block).toContain('role="group"');
      expect(block).toContain("preset-chip");
      expect(block).toContain("aria-pressed=");
      expect(block).not.toContain("btn small");
      expect(block).not.toContain(" primary");
    }
  });

  test("S1a 侧栏与 S1b 主区/浮层浏览列表选中态只保留中性底色、去掉描边（含深浅主题）", () => {
    const assertNoStroke = (sel: string, expectedBgToken: string) => {
      const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const matches = [...stylesCss.matchAll(new RegExp(`(?<![\\w.-])${escaped}\\s*\\{([^}]*)\\}`, "g"))];
      expect(matches.length, `缺少 ${sel} 规则`).toBeGreaterThan(0);
      const lastBody = matches[matches.length - 1][1];
      expect(lastBody, `${sel} 应使用 ${expectedBgToken}`).toContain(`var(${expectedBgToken})`);
      expect(lastBody, `${sel} 选中态禁止使用 --border-selected 描边`).not.toContain("var(--border-selected)");
      expect(lastBody, `${sel} 选中态禁止使用 box-shadow 描边`).not.toMatch(/\bbox-shadow\s*:/);
      expect(lastBody, `${sel} 选中态禁止使用 border 描边`).not.toMatch(/\bborder(?:-[a-z]+)?\s*:/);

      // 深色主题同样不得为浏览/导航列表选中项补回描边
      const darkMatches = [
        ...stylesCss.matchAll(new RegExp(`:root\\[data-theme="dark"\\][^\\{\\n]*${escaped}[^\\{\\n]*\\{([^}]*)\\}`, "g")),
      ];
      for (const m of darkMatches) {
        expect(m[1], `深色主题 ${sel} 禁止补回描边`).not.toMatch(/\b(box-shadow|border(?:-[a-z]+)?)\s*:/);
      }
    };

    for (const sel of S1A_RAIL_SELECTORS) assertNoStroke(sel, "--bg-rail-selected");
    for (const sel of S1B_BROWSE_SELECTORS) assertNoStroke(sel, "--fill-selected");

    // 浮层菜单单选项同样只留底色无描边
    const menuMatch = stylesCss.match(
      /\.menu button:is\(\[aria-checked=true\]\[role=menuitemradio\], \[aria-selected=true\]\)\s*\{([^}]*)\}/,
    );
    expect(menuMatch, "缺少菜单单选项选中规则").not.toBeNull();
    expect(menuMatch![1]).toContain("var(--fill-selected)");
    expect(menuMatch![1]).not.toMatch(/\b(box-shadow|border(?:-[a-z]+)?)\s*:/);
  });

  test("S3b 可选定方案/配置卡统一采用 --accent-subtle + --accent-border-strong", () => {
    for (const sel of S3B_CARD_SELECTORS) {
      const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const matches = [...stylesCss.matchAll(new RegExp(`${escaped}\\s*\\{([^}]*)\\}`, "g"))];
      expect(matches.length, `缺少 ${sel} 规则`).toBeGreaterThan(0);
      const lastBody = matches[matches.length - 1][1];
      expect(lastBody, `${sel} 应使用 --accent-subtle`).toContain("var(--accent-subtle)");
      expect(lastBody, `${sel} 应使用 --accent-border-strong`).toContain("var(--accent-border-strong)");
    }
  });
});
