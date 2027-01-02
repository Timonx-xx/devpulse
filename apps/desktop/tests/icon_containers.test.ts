import { readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, test } from "vitest";

const srcDir = fileURLToPath(new URL("../src", import.meta.url));
const stylesCss = readFileSync(join(srcDir, "styles.css"), "utf8");

function walkSvgFiles(dir: string, acc: string[] = []): string[] {
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    const st = statSync(full);
    if (st.isDirectory()) walkSvgFiles(full, acc);
    else if (name.endsWith(".svg")) acc.push(full);
  }
  return acc;
}

describe("全站 SVG 图标资产与容器防裁切/尺寸/object-fit 门禁", () => {
  test("全部本地 SVG 资产均显式声明 width、height 与 viewBox，且无脆弱的 @font-face 文本遮罩", () => {
    const svgFiles = [
      ...walkSvgFiles(join(srcDir, "assets")),
      ...walkSvgFiles(join(srcDir, "brand")),
    ].sort();
    expect(svgFiles.length).toBeGreaterThan(20);

    const missingAttrs: string[] = [];
    const fontFaceSvgs: string[] = [];
    for (const file of svgFiles) {
      const text = readFileSync(file, "utf8");
      const openTag = text.match(/<svg[^>]*>/s)?.[0] ?? "";
      const rel = relative(srcDir, file);
      if (!/\bwidth="/.test(openTag) || !/\bheight="/.test(openTag) || !/\bviewBox="/.test(openTag)) {
        missingAttrs.push(rel);
      }
      if (/@font-face|<text\b/.test(text)) {
        fontFaceSvgs.push(rel);
      }
    }
    expect(missingAttrs).toEqual([]);
    expect(fontFaceSvgs).toEqual([]);
  });

  test("飞书官方 Logo SVG 具备显式尺寸、等比 viewBox 与三色品牌路径", () => {
    const feishuSvg = readFileSync(join(srcDir, "assets/sources/feishu-color.svg"), "utf8");
    expect(feishuSvg).toMatch(/\bwidth="24"/);
    expect(feishuSvg).toMatch(/\bheight="24"/);
    expect(feishuSvg).toMatch(/\bviewBox="0 0 48 48"/);
    expect(feishuSvg).toContain("#00D6B9");
    expect(feishuSvg).toContain("#3370FF");
    expect(feishuSvg).toContain("#133C9A");
  });

  test("关键图标容器具备防裁切、防压扁与完整 object-fit / mask 规则", () => {
    // FeishuLogo 容器：inline-flex 居中 + img 严守 min/max 约束与 object-fit: contain
    expect(stylesCss).toMatch(/\.feishu-logo\s*\{[^}]*display:\s*inline-flex;[^}]*flex:\s*none;/);
    expect(stylesCss).toMatch(
      /\.feishu-logo\s*>\s*img\s*\{[^}]*min-width:\s*0;[^}]*min-height:\s*0;[^}]*max-width:\s*100%;[^}]*max-height:\s*100%;[^}]*object-fit:\s*contain;[^}]*object-position:\s*center;/,
    );

    // AgentMark 容器：inline-flex 居中 + 完整 WebKit/标准 mask-size/position/repeat
    expect(stylesCss).toMatch(/\.agent-mark,\s*\.source-mark,\s*\.project-dot\s*\{[^}]*display:\s*inline-flex;/);
    expect(stylesCss).toMatch(
      /\.agent-mark\s*>\s*\*\s*\{[^}]*min-width:\s*0;[^}]*min-height:\s*0;[^}]*max-width:\s*100%;[^}]*max-height:\s*100%;[^}]*object-fit:\s*contain;[^}]*object-position:\s*center;/,
    );
    expect(stylesCss).toMatch(
      /\.agent-mark\s*>\s*span\s*\{[^}]*mask-size:\s*contain;[^}]*-webkit-mask-size:\s*contain;/,
    );

    // 全局搜索与引导卡中的 AgentMark、链路图中的 SourceMark 清除多余右边距避免偏移
    expect(stylesCss).toMatch(/:is\([^)]*\.sp-ic[^)]*\.ob-choice-top[^)]*\)\s*\.agent-mark\s*\{\s*margin-right:\s*0;\s*\}/);
    expect(readFileSync(new URL("../src/workbench.css", import.meta.url), "utf8")).toMatch(/\.map-node\s+\.source-mark\s*\{[^}]*margin-right:\s*0;/);

    // 侧栏品牌徽标禁止在 flex 窄栏下被挤压；列表行图标保持正方形
    expect(stylesCss).toMatch(/\.side-brand::before\s*\{[^}]*flex:\s*none;/);
    expect(stylesCss).toMatch(/\.lrow\s*>\s*\.icon\s*\{\s*width:\s*22px;\s*height:\s*22px;\s*\}/);

    // 会话信息面板的行内图标不被长文字挤压；附件缩略图用 flex 居中，防止单色遮罩图标塌陷为 0×0
    expect(readFileSync(new URL("../src/workbench.css", import.meta.url), "utf8")).toMatch(/\.ic-lead :is\(\.agent-mark, \.source-mark\)\s*\{[^}]*flex:\s*none;/);
    expect(stylesCss).toMatch(/\.att-p\s*\{[^}]*display:\s*flex;/);

    // 附件缩略图与大图预览 object-fit 完整
    expect(stylesCss).toMatch(/\.att-p\s+img\s*\{[^}]*object-fit:\s*cover;[^}]*object-position:\s*center;/);
    expect(stylesCss).toMatch(/\.cap-att-preview\s+img\s*\{[^}]*object-fit:\s*contain;/);
    expect(stylesCss).toMatch(/\.media-preview\s+:is\(img,\s*video,\s*audio\)\s*\{[^}]*object-fit:\s*contain;/);
  });

  test("Windows 桌面图标（icon.ico / app-icon.svg）与 Mac 黑底圆角方形白猫新图标对齐", () => {
    const appSvg = readFileSync(new URL("../app-icon.svg", import.meta.url), "utf8");
    const pubSvg = readFileSync(new URL("../public/app-icon.svg", import.meta.url), "utf8");
    expect(appSvg).toBe(pubSvg);
    expect(appSvg).toContain("#09090B");
    expect(appSvg).toContain("#FFFFFF");

    const ico = readFileSync(new URL("../src-tauri/icons/icon.ico", import.meta.url));
    const png256 = readFileSync(new URL("../src-tauri/icons/128x128@2x.png", import.meta.url));
    // ICO 头部：00 00 01 00 + 至少 5 帧，且 256×256 帧与黑底圆角方形新图标 128x128@2x.png 一致
    expect(ico.subarray(0, 4).equals(Buffer.from([0, 0, 1, 0]))).toBe(true);
    expect(ico.readUInt16LE(4)).toBeGreaterThanOrEqual(5);
    expect(ico.includes(png256)).toBe(true);
  });
});
