import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";

const styles = readFileSync("src/styles.css", "utf8");
const macos = readFileSync("src/macos.css", "utf8");
const app = readFileSync("src/App.tsx", "utf8");

describe("全局 Toast 通知定位规范（全平台统一右上角、顶栏下方）", () => {
  test("全局 .toasts 统一锚定在顶栏下方右上角，不再落右下角或依赖底栏偏移补丁", () => {
    const toastsRule = styles.match(/\.toasts\s*\{([^}]+)\}/)?.[1] ?? "";
    expect(toastsRule).toContain("position: fixed");
    expect(toastsRule).toContain("top: calc(var(--bar-h) + 12px)");
    expect(toastsRule).toContain("right: 16px");
    expect(toastsRule).toContain("flex-direction: column-reverse");
    expect(toastsRule).toContain("align-items: flex-end");
    expect(toastsRule).toContain("pointer-events: none");
    expect(toastsRule).not.toContain("bottom:");
    expect(styles).not.toContain(".mainwrap:has(.cmp-dock, .nt-dock) .toasts");

    const toastRule = styles.match(/\.toast\s*\{([^}]+)\}/)?.[1] ?? "";
    expect(toastRule).toContain("pointer-events: auto");
    expect(toastRule).toContain("cursor: pointer");
    expect(toastRule).toContain("width: min(320px, calc(100vw - 32px))");
    expect(styles).toMatch(/@keyframes toast\s*\{\s*from\s*\{\s*opacity:\s*0;\s*transform:\s*translateY\(-8px\);/);
  });

  test("顶部出现横幅（如发现新版本）时自动下移让出空间，macOS 侧栏收起态同步兼容", () => {
    expect(styles).toContain(".mainwrap:has(.content > .banner) .toasts { top: calc(var(--bar-h) + 60px); }");
    expect(macos).toContain(
      'html[data-os="mac"]:not([data-fullscreen]) .no-side:has(.content > .banner) .toasts { top: calc(var(--bar-h) + 96px); }',
    );
    expect(app).toContain('<div className="toasts" aria-live="polite" aria-atomic="false">');
  });
});
