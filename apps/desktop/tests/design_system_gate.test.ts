import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, test } from "vitest";

const srcDir = fileURLToPath(new URL("../src", import.meta.url));
const paletteCss = readFileSync(join(srcDir, "palette.css"), "utf8");
const stylesCss = readFileSync(join(srcDir, "styles.css"), "utf8");

function walkTsFiles(dir: string, acc: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    if (name === "assets" || name === "brand") continue;
    const full = join(dir, name);
    const st = statSync(full);
    if (st.isDirectory()) walkTsFiles(full, acc);
    else if (/\.(ts|tsx)$/.test(name)) acc.push(full);
  }
  return acc;
}

const DYNAMIC_RUNTIME_VARS = new Set([
  "--chg-w",
  "--git-side-w",
  "--info-w",
  "--kb-nav-w",
  "--kb-qa-w",
  "--set-nav-w",
  "--n",
  "--weeks",
  "--h",
  "--series-",
]);

describe("设计系统静态门禁（docs/design-system.md §7.1）", () => {
  const definedVars = new Set([
    ...[...paletteCss.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]),
    ...[...stylesCss.matchAll(/(--[\w-]+)\s*:/g)].map((m) => m[1]),
  ]);

  test("styles.css 与 TSX 中不存在未定义的幽灵 CSS 变量", () => {
    const styleUses = [...stylesCss.matchAll(/var\((--[\w-]+)/g)].map((m) => m[1]);
    const undefInStyles = [...new Set(styleUses)].filter(
      (v) => !definedVars.has(v) && !DYNAMIC_RUNTIME_VARS.has(v),
    );
    expect(undefInStyles).toEqual([]);

    const undefInTsx: string[] = [];
    for (const file of walkTsFiles(srcDir)) {
      const text = readFileSync(file, "utf8");
      for (const m of text.matchAll(/var\((--[\w-]+)/g)) {
        const v = m[1];
        if (!definedVars.has(v) && !DYNAMIC_RUNTIME_VARS.has(v)) {
          undefInTsx.push(`${relative(srcDir, file)}: ${v}`);
        }
      }
    }
    expect(undefInTsx).toEqual([]);
  });

  test("TS/TSX 文件中不存在散落的 #hex 或 rgb/rgba 硬编码色值", () => {
    const violations: string[] = [];
    for (const file of walkTsFiles(srcDir)) {
      const lines = readFileSync(file, "utf8").split("\n");
      lines.forEach((line, idx) => {
        if (/#[0-9a-fA-F]{3,8}\b|rgba?\(/.test(line)) {
          violations.push(`${relative(srcDir, file)}:${idx + 1}: ${line.trim()}`);
        }
      });
    }
    expect(violations).toEqual([]);
  });

  test("styles.css 不存在违规硬编码色值、亚像素描边或按钮 brightness 滤镜", () => {
    const colorViolations: string[] = [];
    const lines = stylesCss.split("\n");
    lines.forEach((line, idx) => {
      // 允许的豁免：SVG data URI、CSS mask-image 透明遮罩 #000、二维码静区、主题预览缩略图常量、Agent 官方白底徽章
      if (
        line.includes("mask-image:") ||
        line.includes("-webkit-mask:") ||
        line.includes(".look-w.") ||
        line.includes(".feishu-qr-svg") ||
        line.includes(".nt-agents ")
      ) {
        return;
      }
      const cleaned = line.replace(/url\("data:[^"]*"\)/g, "");
      if (/#[0-9a-fA-F]{3,8}\b|rgba?\(|(?<!-)\bwhite\b(?!-)/.test(cleaned)) {
        colorViolations.push(`L${idx + 1}: ${line.trim()}`);
      }
    });
    expect(colorViolations).toEqual([]);

    // 禁止 .5px / .75px 亚像素边框
    const subpixelMatches = [...stylesCss.matchAll(/(?<![0-9])0?\.(?:5|75)px/g)];
    expect(subpixelMatches).toHaveLength(0);

    // 禁止交互按钮/胶囊使用 filter: brightness()（仅保留暗色品牌图标反色）
    const brightnessViolations = lines
      .map((l, i) => ({ l, i: i + 1 }))
      .filter(({ l }) => l.includes("brightness(") && !l.includes(".agent-mark"));
    expect(brightnessViolations).toEqual([]);
  });

  test("状态灯语义门禁：已完成不亮绿点、离线点与头像在线点绑定规范令牌", () => {
    expect(stylesCss).toMatch(/\.nt-recent-dot\.done\s*\{\s*display:\s*none;\s*\}/);
    expect(stylesCss).toMatch(/\.avatar i\.on\s*\{\s*background:\s*var\(--light-running\);\s*\}/);
    expect(stylesCss).toMatch(/\.dot-off\s*\{\s*background:\s*var\(--light-idle\);\s*\}/);
  });

  test("设置页表单行与反馈诊断操作区具备换行防挤扁与窄屏响应式分行规则", () => {
    expect(stylesCss).toContain(".about-diag-actions { display: flex; flex-wrap: wrap;");
    expect(stylesCss).toContain(".fr:has(> .fr-v):not(.stack) > .fr-t");
    expect(stylesCss).toContain("@media (max-width: 720px)");
    expect(stylesCss).toContain(".dialog-f { display: flex; flex-wrap: wrap;");
  });

  test("示例任务卡片三列等高对齐、标签底槽固定且严格绑定双主题设计令牌", () => {
    expect(stylesCss).toMatch(
      /\.ob-sample-grid,\s*\.nt-sample-grid\s*\{[^}]*grid-template-columns:\s*repeat\(3,\s*minmax\(0,\s*1fr\)\);[^}]*align-items:\s*stretch;/,
    );
    expect(stylesCss).toMatch(
      /\.ob-sample-card,\s*\.nt-sample-card\s*\{[^}]*display:\s*flex;[^}]*flex-direction:\s*column;[^}]*height:\s*100%;/,
    );
    expect(stylesCss).toMatch(/\.nt-sample-foot\s*\{[^}]*margin-top:\s*auto;/);
    expect(stylesCss).toMatch(
      /\.nt-sample-card\s*\{[^}]*background:\s*var\(--bg-surface\);/,
    );
    expect(stylesCss).toMatch(
      /\.nt-sample-badge\s*\{[^}]*background:\s*var\(--success-subtle\);[^}]*color:\s*var\(--success-text\);[^}]*border:\s*1px solid var\(--success-border\);/,
    );
    expect(stylesCss).toContain(".nt-stage.narrow-stage .nt-sample-grid { grid-template-columns: minmax(0, 1fr); }");
  });

  test("团队机器人配置摘要采用左对齐两列网格排布且窄屏单列回落", () => {
    expect(stylesCss).toMatch(
      /\.feishu-status-pills\s*\{[^}]*display:\s*grid;[^}]*grid-template-columns:\s*repeat\(2,\s*minmax\(0,\s*1fr\)\);[^}]*width:\s*100%;/,
    );
    expect(stylesCss).toMatch(
      /\.feishu-status-pills \.pill\s*\{[^}]*justify-content:\s*flex-start;[^}]*text-align:\s*left;/,
    );
    expect(stylesCss).toContain("@media (max-width: 560px) { .feishu-status-pills { grid-template-columns: minmax(0, 1fr); } }");
  });

  test("飞书向导按钮旁提示采用纯文本不可点击样式，禁止按钮感边框与胶囊背景", () => {
    expect(stylesCss).toMatch(
      /\.fw-whisper\s*\{[^}]*border:\s*0;[^}]*border-radius:\s*0;[^}]*background:\s*transparent;[^}]*pointer-events:\s*none;/,
    );
  });

  test("飞书平台下拉框具备输入框同款边框、背景与下拉箭头，且 32px 等高对齐", () => {
    expect(stylesCss).toMatch(/\.feishu-secret-row \.input\s*\{[^}]*height:\s*32px;/);
    expect(stylesCss).toMatch(
      /\.feishu-secret-row \.select:not\(\.block\)\s*\{[^}]*height:\s*32px;[^}]*background:\s*var\(--bg-raised\);[^}]*box-shadow:\s*inset 0 0 0 1px var\(--border-strong\);/,
    );
    expect(stylesCss).toMatch(/\.feishu-secret-row \.select:not\(\.block\) \.select-c\s*\{[^}]*width:\s*14px;[^}]*height:\s*14px;/);
  });

  test("字号与字重只引用令牌，不写裸 px 或 em 连乘", () => {
    const sizes = [...stylesCss.matchAll(/font-size:\s*([^;}]+)/g)].map((m) => m[1].trim());
    expect(sizes.filter((v) => !/^(var\(--fs-[a-z]+\)|inherit)$/.test(v))).toEqual([]);
    const weights = [...stylesCss.matchAll(/font-weight:\s*([^;}]+)/g)].map((m) => m[1].trim());
    expect(weights.filter((v) => !/^var\(--fw-[a-z]+\)$/.test(v))).toEqual([]);
    const tokens = [...stylesCss.matchAll(/--fs-[a-z]+:\s*([^;]+)/g)].map((m) => m[1]);
    expect(tokens.filter((v) => !/^\d+px$/.test(v))).toEqual([]);
  });

  test("圆角只引用令牌，描边与阴影扩散为整数像素", () => {
    const radii = [...stylesCss.matchAll(/border-(?:[a-z-]+-)?radius:\s*([^;}]+)/g)].flatMap((m) => m[1].trim().split(/\s+/));
    expect(radii.filter((v) => !/^(var\(--r-[a-z0-9]+\)|0|50%|inherit)$/.test(v))).toEqual([]);
    const lines = [...stylesCss.matchAll(/(?:border(?:-[a-z]+)?|box-shadow|outline):\s*([^;}]+)/g)].map((m) => m[1]);
    expect(lines.filter((v) => /\d*\.\d+px/.test(v))).toEqual([]);
  });

  test("内外边距与间隔落在 2/4/6/8/12/16/20/24/32/40/48 阶梯上（1px 微调除外）", () => {
    const ladder = new Set(["1px", "2px", "4px", "6px", "8px", "12px", "16px", "20px", "24px", "32px", "40px", "48px"]);
    /** 让位给红绿灯、滚动区底部留白等由固定结构决定的尺寸 */
    const structural = new Set(["42px", "55px", "56px", "64px", "72px", "78px"]);
    const off = [...stylesCss.matchAll(/(?<![-\w])(?:padding|margin|gap|row-gap|column-gap)(?:-[a-z]+)?:\s*([^;}(]+)(?=[;}])/g)]
      .flatMap((m) => m[1].trim().split(/\s+/))
      .filter((v) => /^[\d.]+px$/.test(v) && !ladder.has(v) && !structural.has(v));
    expect([...new Set(off)]).toEqual([]);
  });

  test("过渡与一次性动画只用统一时长和曲线", () => {
    const transitions = [...stylesCss.matchAll(/(?<![-\w])transition:\s*([^;}]+)/g)]
      .flatMap((m) => m[1].split(/,(?![^(]*\))/).map((v) => v.trim()))
      .filter((v) => !v.startsWith("none"));
    expect(transitions.filter((v) => !/^[a-z-]+ var\(--t-(press|fast|mid|slow)\) var\(--ease\)$/.test(v) || v.startsWith("all "))).toEqual([]);
    const once = [...stylesCss.matchAll(/(?<![-\w])animation:\s*([^;}]+)/g)].map((m) => m[1]).filter((v) => !/infinite|none/.test(v));
    expect(once.filter((v) => !/^[a-z-]+ var\(--t-[a-z]+\) var\(--ease\)$/.test(v))).toEqual([]);
  });

  test("全仓 TSX 不使用原生 <select>，统一使用自定义 Select 组件", () => {
    const violations: string[] = [];
    for (const file of walkTsFiles(srcDir)) {
      if (!file.endsWith(".tsx")) continue;
      const lines = readFileSync(file, "utf8").split("\n");
      lines.forEach((line, idx) => {
        if (/<select\b/.test(line)) {
          violations.push(`${relative(srcDir, file)}:${idx + 1}: ${line.trim()}`);
        }
      });
    }
    expect(violations).toEqual([]);
  });

  test("深色弹窗交接说明分层、分隔线令牌、飞书左栏对齐与提单弹窗 16px 组间距门禁", () => {
    expect(stylesCss).toMatch(/:root\[data-theme="dark"\] \.dialog :is\([^)]*\.capsule-body[^)]*\)\s*\{\s*background:\s*var\(--bg-raised\);\s*border:\s*1px solid var\(--border-default\);/);
    expect(stylesCss).toMatch(/\.menu hr\s*\{[^}]*border-top:\s*1px solid var\(--border-subtle\);/);
    expect(stylesCss).toMatch(/:root\[data-theme="dark"\] \.menu hr\s*\{\s*border-top-color:\s*var\(--border-default\);\s*\}/);
    expect(stylesCss).toMatch(/\.shortcut-row\s*\{[^}]*border-bottom:\s*1px solid var\(--border-subtle\);/);
    expect(stylesCss).toMatch(/:root\[data-theme="dark"\] \.shortcut-row\s*\{\s*border-bottom-color:\s*var\(--border-default\);\s*\}/);
    expect(stylesCss).toMatch(/\.feishu-nav \.kb-top\s*\{\s*padding:\s*6px 12px;\s*\}/);
    expect(stylesCss).toMatch(/\.feishu-nav \.kb-list\s*\{\s*padding-top:\s*8px;\s*\}/);
    expect(stylesCss).toMatch(/\.dialog-b > :is\([^)]*\.cap-form-row[^)]*\.cap-title-row[^)]*\)\s*\{\s*margin:\s*16px 0;\s*\}/);
    expect(stylesCss).toMatch(/\.cap-form-row > \.field\s*\{\s*margin:\s*0;\s*\}/);
    expect(stylesCss).toMatch(/\.cap-title-row > \.field\s*\{\s*margin:\s*0;\s*\}/);
    expect(stylesCss).toMatch(/\.cap-preview-box\s*\{[^}]*gap:\s*16px;/);
    expect(stylesCss).toMatch(/\.cap-preview-box > :is\([^)]*\.banner[^)]*\.cap-ctx[^)]*\),\s*\.cap-preview-box > \*\s*\{\s*margin:\s*0;\s*\}/);
    expect(stylesCss).toMatch(/\.hero \.select\s*\{[^}]*height:\s*32px;/);
  });

  test("浏览与导航列表选中项只保留底色、禁止 --border-selected 或 box-shadow 描边", () => {
    const browseSelectedSelectors = [
      ".nav.sel",
      ".side .nav.sel",
      ".row.sel",
      ".space-sw[aria-expanded=true]",
      ".set-nav .nav.sel",
      ".kb-row.sel",
      ".gb-all.on",
      ".br.on",
      ".git-row.on",
      ".sp-file.sel",
      ".commit-file-row.sel",
      ".store-files button.on",
      ".sp-row[aria-selected=true]",
    ];
    for (const sel of browseSelectedSelectors) {
      const escaped = sel.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const re = new RegExp(`(?<![\\w.-])${escaped}\\s*\\{([^}]*)\\}`, "g");
      const matches = [...stylesCss.matchAll(re)];
      expect(matches.length, `缺少 ${sel}`).toBeGreaterThan(0);
      for (const [, body] of matches) {
        expect(body, `${sel} 不应包含描边`).not.toContain("--border-selected");
        expect(body, `${sel} 不应包含 box-shadow`).not.toMatch(/\bbox-shadow\s*:/);
        expect(body, `${sel} 不应包含 border`).not.toMatch(/\bborder(?:-[a-z]+)?\s*:/);
      }
    }
  });
});

test("接力动画只动 transform、opacity 与 stroke-dashoffset，且不用滤镜", () => {
  const css = ["workbench.css", "widget/widget.css"].map((f) => readFileSync(join(srcDir, f), "utf8")).join("\n");
  const frames = [...css.matchAll(/@keyframes ((?:relay|wgt-relay|wgt-tail-relay)[\w-]*) \{((?:[^{}]*\{[^{}]*\})*)/g)];
  expect(frames.length).toBeGreaterThanOrEqual(12);
  for (const [, name, body] of frames) for (const [, prop] of body.matchAll(/([a-z-]+)\s*:/g))
    expect(["transform", "opacity", "stroke-dashoffset", "animation-timing-function"], name).toContain(prop);
  expect(css).not.toMatch(/backdrop-filter:\s*(?!none)/);
});

test("窄窗格下模式按钮不盲目折叠核验文字，且核验开启态具备强选中样式", () => {
  const homeCss = readFileSync(join(srcDir, "newTaskHome.css"), "utf8");
  expect(stylesCss).not.toMatch(/@container pane \(max-width: 520px\)\s*\{\s*\.race-add > span \{ display: none; \}/);
  expect(stylesCss).toContain(".race-add:not(.nt-verify-btn) > span { display: none; }");
  expect(stylesCss).toMatch(/\.race-add\.on, \.race-add\[aria-pressed="true"\]\s*\{[^}]*--accent-border-strong/);
  expect(homeCss).toMatch(/\.nt-bar \.race-add\[aria-pressed="true"\][\s\S]*?--accent-subtle-hover[\s\S]*?--accent-border-strong[\s\S]*?--fw-strong/);
});
