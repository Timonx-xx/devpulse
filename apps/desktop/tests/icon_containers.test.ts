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
    // ICO 头部：00 00 01 00 + 完整 7 档 DPI 尺寸帧（16/24/32/48/64/128 为标准 32-bit BGRA DIB，256 为 PNG）
    expect(ico.subarray(0, 4).equals(Buffer.from([0, 0, 1, 0]))).toBe(true);
    const count = ico.readUInt16LE(4);
    expect(count).toBe(7);

    const sizes: number[] = [];
    for (let i = 0; i < count; i++) {
      const entry = 6 + i * 16;
      const w = ico[entry] === 0 ? 256 : ico[entry];
      const h = ico[entry + 1] === 0 ? 256 : ico[entry + 1];
      const planes = ico.readUInt16LE(entry + 4);
      const bpp = ico.readUInt16LE(entry + 6);
      const size = ico.readUInt32LE(entry + 8);
      const offset = ico.readUInt32LE(entry + 12);
      expect(w).toBe(h);
      expect(planes).toBe(1);
      expect(bpp).toBe(32);
      sizes.push(w);

      const frame = ico.subarray(offset, offset + size);
      if (w === 256) {
        expect(frame.equals(png256)).toBe(true);
      } else {
        // 标准未压缩 32-bit BITMAPINFOHEADER（biSize=40, biHeight=2*h, biPlanes=1, biBitCount=32）
        expect(frame.readUInt32LE(0)).toBe(40);
        expect(frame.readInt32LE(4)).toBe(w);
        expect(frame.readInt32LE(8)).toBe(h * 2);
        expect(frame.readUInt16LE(12)).toBe(1);
        expect(frame.readUInt16LE(14)).toBe(32);

        if (w === 64) {
          // 校验像素：外角透明、圆角黑底（#09090B）且中心猫身为纯白（#FFFFFF）
          const px = (x: number, y: number) => {
            const dibRow = h - 1 - y;
            const p = 40 + (dibRow * w + x) * 4;
            return { b: frame[p], g: frame[p + 1], r: frame[p + 2], a: frame[p + 3] };
          };
          expect(px(0, 0).a).toBe(0);
          const bg = px(10, 10);
          expect(bg.a).toBeGreaterThanOrEqual(240);
          expect(Math.max(bg.r, bg.g, bg.b)).toBeLessThanOrEqual(24);
          const cat = px(32, 22);
          expect(cat.a).toBeGreaterThanOrEqual(240);
          expect(Math.min(cat.r, cat.g, cat.b)).toBeGreaterThanOrEqual(240);
        }
      }
    }
    expect(sizes).toEqual([16, 24, 32, 48, 64, 128, 256]);

    // NSIS 安装后调用 SHChangeNotify 刷新 Windows Shell 图标缓存，避免升级残留旧图标
    const tauriConf = JSON.parse(readFileSync(new URL("../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
    expect(tauriConf.bundle?.windows?.nsis?.installerHooks).toBe("./windows/hooks.nsh");
    const hooksNsh = readFileSync(new URL("../src-tauri/windows/hooks.nsh", import.meta.url), "utf8");
    expect(hooksNsh).toContain("NSIS_HOOK_POSTINSTALL");
    expect(hooksNsh).toContain("SHChangeNotify");
  });
});
