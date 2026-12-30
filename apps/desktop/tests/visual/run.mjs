#!/usr/bin/env node
/**
 * 双主题界面巡检：固定数据、固定时间渲染主要界面，输出截图与字号、控件高度清单。
 * 只在测试时由 Vite 插件注入桩代码，src/ 与正式产物不受影响。
 *
 *   pnpm test:visual [--out <目录>] [--only new,task] [--size 1240x800] [--dpr 1] [--os windows|mac] [--engine chrome|webkit] [--set manual]
 *
 * --engine webkit 在真实 WKWebView 中渲染（仅 macOS，需 Xcode 命令行工具），默认 --os mac。
 * --set manual 改拍新手手册与 README 配图（虚构的完整演示数据，仅浅色）。
 *
 * 任一界面崩溃、字号非整数或同屏字号超过上限时以非零状态退出。需要本机 Google Chrome（或设 CHROME_BIN）。
 */
import { execFileSync, spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import readline from "node:readline";
import { fileURLToPath } from "node:url";
import react from "@vitejs/plugin-react";
import { createServer } from "vite";
import { buildFixtures } from "./fixtures.mjs";
import { buildManual } from "./manual.mjs";
import { overviewScenes } from "./scenes.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "../..");
const CHROME = process.env.CHROME_BIN || "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const MAX_FONT_SIZES = 6;

const arg = (name, fallback) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : fallback;
};
const outDir = path.resolve(arg("out", path.join(os.tmpdir(), "devpulse-visual")));
const [width, height] = arg("size", "1240x800").split("x").map(Number);
const dpr = Number(arg("dpr", "1"));
const engine = arg("engine", "chrome");
const osName = arg("os", engine === "webkit" ? "mac" : "windows");
const only = arg("only", "")?.split(",").filter(Boolean);

const text = (label) => `[...document.querySelectorAll("button")].filter(b => b.textContent.trim().includes(${JSON.stringify(label)})).at(-1)?.click()`;
const key = (k) => `window.dispatchEvent(new KeyboardEvent("keydown", { key: ${JSON.stringify(k)}, ${osName === "mac" ? "metaKey" : "ctrlKey"}: true, bubbles: true }))`;
const pane = (p) => ({ kind: "settings", pane: p });
const isManual = arg("set", "") === "manual";
const FIXED_NOW = isManual ? Date.UTC(2026, 11, 29, 8, 0, 0) : Date.UTC(2026, 0, 15, 2, 0, 0);
const manual = isManual ? buildManual(FIXED_NOW) : null;
const VIEWS = (manual?.views ?? [
  ["new", { kind: "new" }],
  ["overview", { kind: "overview" }],
  ...overviewScenes(FIXED_NOW),
  ["overview-usage", { kind: "overview" }, text("用量")],
  ["task-approval", { kind: "task", id: "t1" }],
  ["task-running", { kind: "task", id: "t2" }],
  ["task-done", { kind: "task", id: "t3" }],
  ["git", { kind: "git" }],
  ["docs", { kind: "docs" }],
  ["capsules", { kind: "capsules" }],
  ["capsule-detail", { kind: "capsules" }, "document.querySelector('.capsule-card')?.click()"],
  ["capsule-new", { kind: "capsules" }, text("提单或发送胶囊")],
  ["capsule-new-bottom", { kind: "capsules" }, [text("提单或发送胶囊"), "document.querySelector('[data-testid=\"capsule-create-layer3\"]')?.scrollIntoView({ block: 'start' })"]],
  ["feishu", { kind: "feishu" }],
  ["team", { kind: "team" }],
  ["team-contacts", { kind: "team" }, text("通讯录")],
  ["settings-general", pane("general")],
  ["settings-about-toast", pane("about"), text("检查更新"), {
    cmd: {
      update_check: {
        current_version: "0.2.134",
        current_tag: "v0.2.134",
        has_update: false,
        dismissed: false,
        checked_at: FIXED_NOW,
        latest: null,
        manual_download_url: "https://github.com/Timonx-xx/devpulse/releases",
      },
    },
  }],
  ["settings-about-update-toast", pane("about"), text("检查更新"), {
    cmd: {
      update_check: {
        current_version: "0.2.134",
        current_tag: "v0.2.134",
        has_update: true,
        dismissed: false,
        checked_at: FIXED_NOW,
        latest: {
          tag_name: "v0.2.135",
          version: "0.2.135",
          name: "DevPulse v0.2.135",
          body: "全局通知统一到右上角顶栏下方，不再压住右下角内容。",
          prerelease: false,
          published_at: "2026-12-30T02:30:00Z",
          html_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.135",
          asset: {
            name: "DevPulse_0.2.135_aarch64.app.tar.gz",
            download_url: "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.135/DevPulse_0.2.135_aarch64.app.tar.gz",
            size: 18_400_000,
            signed: true,
          },
        },
        manual_download_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.135",
      },
    },
  }],
  ["task-toast", { kind: "task", id: "t1" }, `window.__toast?.("已完成", "补齐支付回调幂等键与超时退避单测", "success", "t3", { engine: "codex", additions: 128, deletions: 34 })`],
  ["settings-engine", pane("engine")],
  ["settings-env", pane("env_check")],
  ["settings-prompt", pane("prompt")],
  ["search", { kind: "overview" }, key("k")],
  ["shortcuts", { kind: "overview" }, key("/")],
  ["menu-open", { kind: "overview" }, "document.querySelector('.space-sw')?.click()"],
]).filter(([name]) => !only.length || only.includes(name));

/** 统计当前界面实际渲染出的字号、标准控件高度。 */
const MEASURE = `(() => {
  const root = document.querySelector(".dialog, .sp, .menu") || document.querySelector(".content");
  const fonts = {}, heights = {}, stdHeights = {};
  for (const el of root.querySelectorAll("*")) {
    const r = el.getBoundingClientRect();
    if (!r.width || !r.height) continue;
    const cs = getComputedStyle(el);
    if ([...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim())) (fonts[cs.fontSize] ||= []).push(el.className?.baseVal ?? (el.className || el.tagName));
    if (el.matches("button, input:not([type=checkbox]):not([type=radio]), .select") && r.height <= 40) {
      const h = Math.round(r.height * 10) / 10;
      (heights[h] ||= []).push(String(el.className || el.tagName));
      // 标准交互控件（排除 30px 发送/附件圆钮、整行/导航点击区、搜索容器内嵌无边框 input 与行内文字链）
      if (el.matches(".btn:not(.send):not(.attach), .select:not(.hero-select), input.input, .team-chip, .kb-attrs button, .kb-chips button, .seg button, .ftabs-l button") && r.height <= 36) {
        (stdHeights[Math.round(r.height)] ||= []).push(String(el.className || el.tagName));
      }
    }
  }
  const browseSel = [
    ...document.querySelectorAll(
      ".nav.sel, .side .nav.sel, .row.sel, .space-sw[aria-expanded=true], .set-nav .nav.sel, .kb-row.sel, .gb-all.on, .br.on, .git-row.on, .sp-file.sel, .commit-file-row.sel, .store-files button.on, .sp-row[aria-selected=true]"
    ),
  ];
  const browseSelStrokes = [];
  for (const el of browseSel) {
    const r = el.getBoundingClientRect();
    if (!r.width || !r.height) continue;
    const cs = getComputedStyle(el);
    const hasShadow = cs.boxShadow && cs.boxShadow !== "none";
    const hasBorder = ["borderTopWidth", "borderRightWidth", "borderBottomWidth", "borderLeftWidth"].some((k) => parseFloat(cs[k]) > 0);
    if (hasShadow || hasBorder) {
      browseSelStrokes.push(\`\${el.className || el.tagName}(shadow=\${cs.boxShadow},border=\${cs.borderTopWidth})\`);
    }
  }
  const rows = [...document.querySelectorAll(".side .row")];
  const foot = document.querySelector(".side-foot")?.getBoundingClientRect().top ?? innerHeight;
  const brief = (o) => Object.fromEntries(Object.entries(o).sort((a, b) => parseFloat(a[0]) - parseFloat(b[0])).map(([k, v]) => [k, [...new Set(v)].slice(0, 6)]));
  return {
    fonts: brief(fonts), heights: brief(heights), stdHeights: brief(stdHeights),
    theme: document.documentElement.dataset.theme || "",
    bgRgb: getComputedStyle(document.querySelector(".content") || document.body).backgroundColor,
    browseSelCount: browseSel.length,
    browseSelStrokes,
    firstTaskY: Math.round(rows[0]?.getBoundingClientRect().top ?? 0),
    tasksVisible: rows.filter((e) => e.getBoundingClientRect().bottom <= foot).length,
    overflowX: document.documentElement.scrollWidth > innerWidth,
    fatal: /渲染异常/.test(document.body.innerText),
  };
})()`;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

class Tab {
  static async open(port) {
    const info = await (await fetch(`http://127.0.0.1:${port}/json/new?about:blank`, { method: "PUT" })).json();
    const tab = new Tab();
    tab.port = port;
    tab.id = info.id;
    tab.seq = 0;
    tab.pending = new Map();
    tab.ws = new WebSocket(info.webSocketDebuggerUrl);
    await new Promise((ok, bad) => { tab.ws.onopen = ok; tab.ws.onerror = bad; });
    tab.ws.onmessage = ({ data }) => {
      const m = JSON.parse(data);
      const p = tab.pending.get(m.id);
      if (!p) return;
      tab.pending.delete(m.id);
      m.error ? p.bad(new Error(m.error.message)) : p.ok(m.result);
    };
    return tab;
  }
  send(method, params = {}) {
    const id = ++this.seq;
    return new Promise((ok, bad) => { this.pending.set(id, { ok, bad }); this.ws.send(JSON.stringify({ id, method, params })); });
  }
  async eval(expression) {
    const r = await this.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description || r.exceptionDetails.text);
    return r.result.value;
  }
  async close() {
    this.ws.close();
    await fetch(`http://127.0.0.1:${this.port}/json/close/${this.id}`).catch(() => {});
  }
}

/** 真实 WKWebView 标签页，与 Tab 提供同样的 eval / close。 */
class WebKitTab {
  static start() {
    const bin = path.join(os.tmpdir(), "devpulse-visual-webkit");
    execFileSync("xcrun", ["swiftc", "-O", "-swift-version", "5", path.join(HERE, "webkit.swift"), "-o", bin], { stdio: "inherit" });
    const proc = spawn(bin, [], { stdio: ["pipe", "pipe", "inherit"] });
    const pending = new Map();
    let seq = 0;
    readline.createInterface({ input: proc.stdout }).on("line", (line) => {
      const m = JSON.parse(line);
      const p = pending.get(m.id);
      pending.delete(m.id);
      m.error ? p?.bad(new Error(m.error)) : p?.ok(m.value);
    });
    proc.once("exit", (code, signal) => {
      for (const p of pending.values()) p.bad(new Error(`WKWebView 进程提前退出（${signal ?? code}）`));
      pending.clear();
    });
    WebKitTab.proc = proc;
    WebKitTab.call = (op, tab, params = {}) => new Promise((ok, bad) => {
      const id = ++seq;
      pending.set(id, { ok, bad });
      proc.stdin.write(`${JSON.stringify({ id, op, tab, ...params })}\n`);
    });
  }
  static count = 0;
  static async open(url, theme, script) {
    const tab = new WebKitTab();
    tab.id = ++WebKitTab.count;
    // 屏幕外的窗口会暂停动画，过渡与入场动画会停在首帧，因此直接关闭
    const still = `{ const s = document.createElement("style"); s.textContent = "*,*::before,*::after{transition:none!important;animation:none!important}"; document.documentElement.append(s); }`;
    await WebKitTab.call("open", tab.id, { url, width, height, dark: theme === "dark", script: script + still });
    return tab;
  }
  eval(src) { return WebKitTab.call("eval", this.id, { src }); }
  shot(file) { return WebKitTab.call("shot", this.id, { path: file, dpr }); }
  close() { return WebKitTab.call("close", this.id).catch(() => {}); }
}

const fixtures = JSON.stringify(buildFixtures(FIXED_NOW));
const mock = fs.readFileSync(path.join(HERE, "mock.js"), "utf8");
const server = await createServer({
  root: ROOT, configFile: false, logLevel: "silent", cacheDir: path.join(os.tmpdir(), "devpulse-visual-vite"),
  server: { host: "127.0.0.1", port: 0, hmr: false, watch: null },
  plugins: [react(), {
    name: "devpulse-visual",
    configureServer(s) {
      s.middlewares.use("/__visual/fx.json", (_req, res) => { res.setHeader("content-type", "application/json"); res.end(fixtures); });
      s.middlewares.use("/__visual/mock.js", (_req, res) => { res.setHeader("content-type", "text/javascript"); res.end(mock); });
    },
    transformIndexHtml: (html) => html.replace("<head>", '<head><script src="/__visual/mock.js"></script>'),
    transform(code, id) {
      if (id.endsWith("/src/store.ts")) return `${code}\n;window.__go = (view) => actions.go(view); window.__toast = toast;`;
    },
  }],
});
await server.listen();
const base = `http://127.0.0.1:${server.httpServer.address().port}/`;

let profile, chrome, port;
if (engine === "webkit") {
  WebKitTab.start();
} else {
  profile = fs.mkdtempSync(path.join(os.tmpdir(), "devpulse-visual-chrome-"));
  chrome = spawn(CHROME, ["--headless=new", "--disable-gpu", "--remote-debugging-port=0", `--user-data-dir=${profile}`, "--no-first-run", "--hide-scrollbars", "--force-color-profile=srgb"], { stdio: ["ignore", "ignore", "pipe"] });
  port = await new Promise((ok, bad) => {
    let log = "";
    chrome.stderr.on("data", (d) => { log += d; const m = log.match(/127\.0\.0\.1:(\d+)\/devtools/); if (m) ok(Number(m[1])); });
    chrome.on("error", bad);
    setTimeout(() => bad(new Error("Chrome 未能启动")), 20000).unref();
  });
}

fs.mkdirSync(outDir, { recursive: true });
const report = {};
const failures = [];

async function capture(theme, [name, view, action, scene = {}]) {
  const boot = `
      window.__OS = ${JSON.stringify(osName === "mac" ? "macos" : "windows")};
      ${manual ? "localStorage.clear();" : ""}
      localStorage.setItem("dp.theme", ${JSON.stringify(theme)});
      localStorage.setItem("dp.activeSpaceId", ${JSON.stringify(scene.space ?? "sp-team")});
      for (const [k, v] of Object.entries(${JSON.stringify(scene.ls ?? {})})) localStorage.setItem(k, v);
      window.__OV = ${JSON.stringify(manual ? { cmd: { ...manual.cmd, ...scene.cmd }, hub: { ...manual.hub, ...scene.hub } } : { cmd: scene.cmd ?? {}, hub: scene.hub ?? {} })};
      { const Real = Date, now = ${FIXED_NOW}; window.Date = class extends Real { constructor(...a) { a.length ? super(...a) : super(now); } static now() { return now; } }; }`;
  const tab = engine === "webkit" ? await WebKitTab.open(base, theme, boot) : await Tab.open(port);
  try {
    if (engine !== "webkit") {
      await tab.send("Page.enable");
      await tab.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: dpr, mobile: false });
      await tab.send("Emulation.setEmulatedMedia", {
        features: [
          { name: "prefers-reduced-motion", value: "reduce" },
          { name: "prefers-color-scheme", value: theme },
        ],
      });
      await tab.send("Emulation.setUserAgentOverride", { userAgent: osName === "mac" ? "Mozilla/5.0 (Macintosh) Chrome/140" : "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/140", platform: osName === "mac" ? "MacIntel" : "Win32" });
      await tab.send("Page.addScriptToEvaluateOnNewDocument", { source: boot });
      await tab.send("Page.navigate", { url: base });
    }
    for (let i = 0; i < 100 && !(await tab.eval("!!window.__go && !!document.querySelector('.side')").catch(() => false)); i++) await sleep(100);
    await sleep(400);
    await tab.eval(`window.__go(${JSON.stringify(view)})`);
    await sleep(900);
    for (const step of [action ?? []].flat()) { await tab.eval(step); await sleep(600); }
    const m = await tab.eval(MEASURE);
    const file = path.join(outDir, `${name}-${theme}.png`);
    if (engine === "webkit") {
      await tab.shot(file);
    } else {
      await tab.send("Page.bringToFront");
      const shot = await tab.send("Page.captureScreenshot", { format: "png", fromSurface: true });
      fs.writeFileSync(file, Buffer.from(shot.data, "base64"));
    }
    if (m.fatal) failures.push(`${name}/${theme}: 进入兜底页`);
    if (m.overflowX) failures.push(`${name}/${theme}: 横向溢出`);
    if (m.browseSelStrokes?.length) failures.push(`${name}/${theme}: 浏览/导航列表选中项仍带描边 ${m.browseSelStrokes.join(", ")}`);
    if (m.theme !== theme) failures.push(`${name}/${theme}: 实际主题为 ${m.theme || "(空)"}，与预期 ${theme} 不符`);
    const rgb = m.bgRgb?.match(/\d+/g)?.map(Number);
    if (rgb && rgb.length >= 3) {
      const luma = 0.299 * rgb[0] + 0.587 * rgb[1] + 0.114 * rgb[2];
      if (theme === "light" && luma < 180) failures.push(`${name}/${theme}: 浅色截图背景过暗（${m.bgRgb}），疑似串入深色主题`);
      if (theme === "dark" && luma > 80) failures.push(`${name}/${theme}: 深色截图背景过亮（${m.bgRgb}），疑似串入浅色主题`);
    }
    if (!manual) {
      if (theme === "light") report[name] = m;
      else report[`${name}:dark`] = m;
      const sizes = Object.keys(m.fonts);
      const fractional = sizes.filter((s) => !Number.isInteger(parseFloat(s)));
      if (fractional.length) failures.push(`${name}/${theme}: 非整数字号 ${fractional.join(" ")}`);
      if (sizes.length > MAX_FONT_SIZES) failures.push(`${name}/${theme}: 同屏 ${sizes.length} 种字号（上限 ${MAX_FONT_SIZES}）`);
      const stdH = Object.keys(m.stdHeights).map(Number);
      const ALLOWED_H = new Set([24, 28, 32]);
      const offH = stdH.filter((h) => !ALLOWED_H.has(h));
      if (offH.length) failures.push(`${name}/${theme}: 非标准控件高度 ${offH.join("/")}px（标准 24/28/32px）`);
      if (stdH.length > 3) failures.push(`${name}/${theme}: 同屏 ${stdH.length} 种标准控件高度（上限 3）`);
    } else if (theme === "light") {
      report[name] = m;
    }
  } catch (e) {
    failures.push(`${name}/${theme}: ${e.message}`);
  } finally {
    await tab.close();
  }
}

try {
  await fetch(base);
  // 深浅主题分批执行，避免同源并发标签页互相覆盖 localStorage("dp.theme")
  const themes = manual ? ["light"] : ["light", "dark"];
  let warmed = false;
  for (const theme of themes) {
    const jobs = VIEWS.map((v) => [theme, v]);
    if (!warmed && jobs.length) {
      await capture(...jobs.shift()); // 首个界面先跑，预热依赖预构建
      warmed = true;
    }
    await Promise.all((manual ? [0] : [0, 1, 2, 3]).map(async () => { while (jobs.length) await capture(...jobs.shift()); }));
  }
} finally {
  const proc = chrome ?? WebKitTab.proc;
  const gone = new Promise((ok) => proc.once("exit", ok));
  proc.kill();
  await gone;
  await server.close();
  if (profile) fs.rmSync(profile, { recursive: true, force: true, maxRetries: 5 });
}

fs.writeFileSync(path.join(outDir, "report.json"), JSON.stringify(report, null, 2));
for (const [name, m] of Object.entries(report)) {
  if (name.endsWith(":dark")) continue;
  console.log(`${name.padEnd(18)} 字号 ${Object.keys(m.fonts).map(parseFloat).join("/")} · 标准高 ${Object.keys(m.stdHeights || {}).join("/") || "-"} · 首条任务 y=${m.firstTaskY} · 可见任务 ${m.tasksVisible}`);
}
console.log(`截图目录：${outDir}`);
if (failures.length) {
  console.error(failures.map((f) => `✗ ${f}`).join("\n"));
  process.exit(1);
}
