// @vitest-environment happy-dom
import { readFileSync } from "node:fs";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { formatShortcutKeys, shortcutGroups } from "../src/shortcuts";
import { initMacos, isImeCommitKey, keepsNativeMenu, trayName } from "../src/macos";

const styles = readFileSync("src/styles.css", "utf8");
const macos = readFileSync("src/macos.css", "utf8");
const compact = readFileSync("src/compact.css", "utf8");

const root = document.documentElement;
beforeEach(() => { document.body.innerHTML = ""; });
afterEach(() => { delete root.dataset.os; delete root.dataset.material; });

const imeEnter = () => {
  const e = new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true });
  Object.defineProperty(e, "keyCode", { value: 229 });
  return e;
};

describe("macOS（WKWebView）校准", () => {
  test("非 macOS 不注册任何行为", () => {
    root.dataset.os = "windows";
    const add = vi.spyOn(window, "addEventListener");
    const addDoc = vi.spyOn(document, "addEventListener");
    initMacos();
    expect(add).not.toHaveBeenCalled();
    expect(addDoc).not.toHaveBeenCalled();
    expect(root.dataset.material).toBeUndefined();
    expect(trayName()).toBe("系统托盘");
    add.mockRestore();
    addDoc.mockRestore();
  });

  test("输入法上屏的回车不触发发送，普通回车与 Chromium 组合键不受影响", () => {
    expect(isImeCommitKey({ key: "Enter", keyCode: 229, isComposing: false })).toBe(true);
    expect(isImeCommitKey({ key: "Enter", keyCode: 13, isComposing: false })).toBe(false);
    expect(isImeCommitKey({ key: "Enter", keyCode: 229, isComposing: true })).toBe(false);

    root.dataset.os = "mac";
    initMacos();
    const input = document.body.appendChild(document.createElement("textarea"));
    const onKey = vi.fn();
    input.addEventListener("keydown", onKey);
    input.dispatchEvent(imeEnter());
    expect(onKey).not.toHaveBeenCalled();
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    expect(onKey).toHaveBeenCalledTimes(1);
  });

  test("右键：输入框与可选正文保留系统菜单，其余区域屏蔽浏览器菜单", () => {
    document.body.innerHTML = `<input id="i"><button id="b">x</button><p id="t" style="user-select:text">正文</p>`;
    const at = (id: string) => keepsNativeMenu(document.getElementById(id));
    expect(at("i")).toBe(true);
    expect(at("t")).toBe(true);
    expect(at("b")).toBe(false);
    expect(keepsNativeMenu(null)).toBe(false);
  });

  test("快捷键清单按平台给出不同的窗口操作", () => {
    const mac = shortcutGroups(true).find((g) => g.id === "desktop")!;
    expect(mac.items.map((i) => i.id)).toContain("quit_app");
    expect(JSON.stringify(mac)).not.toContain("托盘");
    expect(JSON.stringify(shortcutGroups(false))).toContain("托盘左键");
    expect(formatShortcutKeys(["Shift", "Enter"], true)).toEqual(["⇧", "↩"]);
    expect(formatShortcutKeys(["Shift", "Enter"], false)).toEqual(["Shift", "Enter"]);
  });

  test("macos.css 每条规则都限定在 macOS，自定义滚动条不作用于 macOS", () => {
    const selectors = macos.replace(/\/\*[\s\S]*?\*\//g, "").replace(/@media[^{]*\{/g, "")
      .split("}").map((r) => r.split("{")[0].trim()).filter(Boolean);
    expect(selectors.length).toBeGreaterThan(8);
    expect(selectors.flatMap((s) => s.split(/,\s*(?=html)/)).filter((s) => !/^html\[data-(os="mac"|material="sidebar")\]/.test(s))).toEqual([]);

    const bars = styles.replace(/\/\*[\s\S]*?\*\//g, "").match(/[^{}]*::-webkit-scrollbar[^{}]*\{[^}]*\}/g) ?? [];
    expect(bars.length).toBeGreaterThan(6);
    expect(bars.filter((r) => !r.includes(':where(html:not([data-os="mac"]))') && !/display:\s*none/.test(r))).toEqual([]);
  });
});

test("compact.css 对所有平台生效：不写平台限定、毛玻璃与亚像素线", () => {
  const css = compact.replace(/\/\*[\s\S]*?\*\//g, "");
  expect(css).not.toMatch(/data-os="|backdrop-filter|(?<![\d])0?\.\d+px|#[0-9a-f]{6}|rgba?\(/i);
  expect(css).toContain("--hair: 1px");
  expect(macos).toContain("--hair: 0.5px");
});

describe("macos.css 色阶", () => {
  const css = macos;
  const vars = (sel: string) => Object.fromEntries([...css.slice(css.indexOf(sel + " {")).split("}")[0].matchAll(/--([\w-]+):\s*(#[0-9a-f]{6})/g)].map((m) => [m[1], m[2]]));
  const lum = (h: string) => {
    const [r, g, b] = [1, 3, 5].map((i) => parseInt(h.slice(i, i + 2), 16) / 255).map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const ratio = (a: string, b: string) => (Math.max(lum(a), lum(b)) + 0.05) / (Math.min(lum(a), lum(b)) + 0.05);

  test.each([["浅色", 'html[data-os="mac"]'], ["深色", 'html[data-os="mac"][data-theme="dark"]']])("%s：三级文字不低于 4.5:1，且逐级拉开", (_, sel) => {
    const v = vars(sel);
    for (const bg of ["bg-canvas", "bg-surface", "bg-popover", "bg-bubble"]) {
      const [p, s, t] = ["text-primary", "text-secondary", "text-tertiary"].map((k) => ratio(v[k], v[bg]));
      expect(t, bg).toBeGreaterThanOrEqual(4.5);
      expect(s / t, bg).toBeGreaterThan(1.3);
      expect(p / s, bg).toBeGreaterThan(1.7);
    }
  });

  test("深色侧栏叠在偏亮的系统材质上，普通行与选中行的次要文字仍不低于 4.5:1", () => {
    const material = 0x4c; // 真机实测：亮壁纸下系统材质约为 #4b4b4c
    const tint = Number(css.match(/--bg-rail: rgba\(20, 20, 22, ([\d.]+)\)/)![1]);
    const lift = Number(css.match(/--bg-rail-selected: rgba\(255, 255, 255, ([\d.]+)\)/)![1]);
    const hex = (v: number) => "#" + Math.round(v).toString(16).padStart(2, "0").repeat(3);
    const rail = material * (1 - tint) + 20 * tint;
    const meta = css.match(/\[data-theme="dark"\] \.side \{ --text-tertiary: (#[0-9a-f]{6})/)![1];
    expect(ratio(meta, hex(rail))).toBeGreaterThanOrEqual(4.5);
    expect(compact).toContain(".side .row.sel { --text-tertiary: var(--text-secondary); }");
    expect(ratio(vars('html[data-os="mac"][data-theme="dark"]')["text-secondary"], hex(rail + (255 - rail) * lift))).toBeGreaterThanOrEqual(4.5);
  });

  test("文字清晰度：浅色用系统默认平滑，深色补字重，最小字号 12px", () => {
    expect(css).toContain('html[data-os="mac"] { --fs-micro: 12px; }');
    expect(css).toContain('html[data-os="mac"] body { -webkit-font-smoothing: auto; }');
    expect(css).toMatch(/\[data-theme="dark"\] body \{ font-weight: var\(--fw-regular\); -webkit-font-smoothing: antialiased; \}/);
    expect(css).toMatch(/\[data-theme="dark"\] \{ --fw-regular: 450;/);
    // 缩放整页或整块内容会让文字落在非整数像素上
    expect(css).not.toMatch(/(^|[;{\s])zoom:|scale\(/);
  });

  test("菜单与搜索面板用实底，不依赖 backdrop-filter", () => {
    expect(css).toMatch(/\.glass:not\(\.dialog, \.side, \.nt-card, \.cmp\) \{ background: var\(--bg-popover\)/);
  });
});
