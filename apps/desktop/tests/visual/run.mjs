#!/usr/bin/env node
/**
 * 双主题界面巡检：固定数据、固定时间渲染主要界面，输出截图与字号、控件高度清单。
 * 只在测试时由 Vite 插件注入桩代码，src/ 与正式产物不受影响。
 *
 *   pnpm test:visual [--out <目录>] [--only new,task] [--size 1240x800] [--dpr 1] [--os windows|mac] [--engine chrome|webkit] [--motion on|off] [--set manual]
 *
 * --engine webkit 在真实 WKWebView 中渲染（仅 macOS，需 Xcode 命令行工具），默认 --os mac。
 * --motion on 打开动效（默认按系统「减弱动态效果」截图）；motion-* 场景会核对两种设置下的实际过渡。
 * --set manual 改拍新手手册与 README 配图（虚构的完整演示数据，仅浅色）。
 * --set parity 用设计稿同款数据渲染双主题，供同尺寸并排对照。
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
import { buildParity } from "./parity.mjs";
import { turnActivity, USAGE_COMMITS, usageStats } from "./usage.mjs";
import { gateScenes, overviewScenes } from "./scenes.mjs";
import { remoteScenes } from "./remote.mjs";
import { relayMotionScenes, relayScenes } from "./relay.mjs";
import { workbenchScenes } from "./workbench.mjs";
import { acceptanceScenes } from "./acceptance.mjs";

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
const isParity = arg("set", "") === "parity";
const FIXED_NOW = isParity ? Date.UTC(2026, 11, 31, 13, 0, 0) : isManual ? Date.UTC(2026, 11, 29, 8, 0, 0) : Date.UTC(2026, 0, 15, 2, 0, 0);
/** 自带完整数据的场景集；其余沿用 mock.js。 */
const manual = isManual ? buildManual(FIXED_NOW) : isParity ? buildParity(FIXED_NOW) : null;
const USAGE = { cmd: { turn_activity: turnActivity(FIXED_NOW, ["p1", "p2"]), usage_commit_count: USAGE_COMMITS, usage_stats: usageStats(FIXED_NOW, {
  projects: ["支付网关", "核心风控", "运营后台", "Orion Design System", "支付中台网关", "数据", "Q"],
  tasks: [["t1", "支付回调超时缺少幂等重试"], ["t2", "订单导出超过 10 万行偶发空列"], ["t3", "结算对账脚本并发分页优化"]],
}) } };
const VIEWS = (manual?.views ?? [
  ["new", { kind: "new" }],
  ["overview", { kind: "overview" }],
  ...overviewScenes(FIXED_NOW),
  ...gateScenes(FIXED_NOW),
  ["overview-usage", { kind: "overview" }, text("用量"), USAGE],
  ["overview-usage-share", { kind: "overview" }, [text("用量"), text("分享"), text("30 天")], USAGE],
  ["overview-usage-share-project", { kind: "overview" }, [text("用量"), text("分享"), text("365 天"), text("按项目")], USAGE],
  ["overview-usage-share-long", { kind: "overview" }, [text("用量"), text("分享"), text("预览长图")], USAGE],
  ["overview-usage-share-empty", { kind: "overview" }, [text("用量"), text("分享")], { cmd: { ...USAGE.cmd, usage_stats: { ...USAGE.cmd.usage_stats, first_at: null } } }],
  ["task-approval", { kind: "task", id: "t1" }],
  ["task-running", { kind: "task", id: "t2" }],
  ["task-done", { kind: "task", id: "t3" }],
  ["task-opus-context", { kind: "task", id: "t3" }, null, {
    ls: { "dp.expert.flags": JSON.stringify({ tokenBill: true, injectionDetails: true, ruleConflicts: false }) },
    cmd: {
      "task_detail:t3": {
        source: null,
        fork: null,
        task: { id: "t3", space_id: "sp-team", project_id: "p1", title: "devpulse 全量核查", title_source: "user", status: "done", scratch: false, pinned: false, archived_at: null, last_activity_at: FIXED_NOW - 15 * 6e4, created_at: FIXED_NOW - 2e6, updated_at: FIXED_NOW - 15 * 6e4, rev: 1, origin_device: "dev1" },
        sessions: [{ id: "s1", task_id: "t3", engine: "claude", engine_thread_id: "th-opus", exec_device: "dev1", workspace_mode: "worktree", cwd: "D:\\dp\\wt\\opus", branch: "fix/context-window", base_commit: "1dc6d8f0", status: "idle", created_at: FIXED_NOW - 2e6, updated_at: FIXED_NOW - 15 * 6e4, rev: 1 }],
        turns: [{ id: "u1", session_id: "s1", ordinal: 1, intent: "chat", status: "completed", prompt: "全量核查上下文占用", engine_turn_id: null, failure_kind: null, failure_message: null, started_at: FIXED_NOW - 9e5, ended_at: FIXED_NOW - 6e5, created_at: FIXED_NOW - 9e5 }],
        items: [
          { id: "i0", session_id: "s1", turn_id: "u1", seq: 1, kind: "user_message", payload: { content: [{ type: "text", text: "全量核查上下文占用情况与注入开销。" }], text: "全量核查上下文占用情况与注入开销。" }, created_at: FIXED_NOW - 9e5 },
          { id: "i1", session_id: "s1", turn_id: "u1", seq: 2, kind: "notice", payload: { type: "knowledge", manifest: { task_profile: "locate", injected_count: 1, injected_tokens: 189, total_budget: 2000, guardrail_count: 0, l0_degraded_count: 0, items: [{ path: ".ai/AGENT_RULES.md", title: "项目必读规范", mode: "full", tokens: 189 }] } }, created_at: FIXED_NOW - 89e4 },
          { id: "i2", session_id: "s1", turn_id: "u1", seq: 3, kind: "agent_message", payload: { text: "已完成全量核查：\n\n- 实际项目知识注入仅 **189 tokens**；\n- Claude Opus 4.6 上下文窗口为 **1M（1,000,000 tokens）**；\n- 当前单次上下文 `175,436 / 1,000,000`，真实占用约 **17%**（17.54%），无超限风险。" }, created_at: FIXED_NOW - 65e4 },
          { id: "i3", session_id: "s1", turn_id: "u1", seq: 4, kind: "notice", payload: { type: "context_threshold", percent: 87, context_tokens: 175436, input_tokens: 175436, window_tokens: 200000, text: "当前上下文占用已达 87%（175436/200000 tokens），建议点击「结构化压缩」开启新上下文并重注 L0/L1 核心规范" }, created_at: FIXED_NOW - 62e4 },
        ],
        usage: [{ turn_id: "u1", model: "claude-opus-4-6", effort: "high", input: 175436, cached: 150000, output: 2400, reasoning: 0, total: 177836, calls: 6, last_context: 175436, peak_context: 175436, context_window: 200000 }],
      },
    },
  }],
  ...workbenchScenes(),
  ...relayScenes(),
  ...acceptanceScenes(),
  ...relayMotionScenes(FIXED_NOW),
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
  ["task-toast", { kind: "task", id: "t1" }, `window.__toast?.("已完成", "补齐支付回调幂等键与超时退避单测", "success", "t3", { engine: "codex", additions: 128, deletions: 34 })`],
  ["settings-engine", pane("engine")],
  ...remoteScenes(FIXED_NOW),
  ["settings-env", pane("env_check")],
  ["settings-prompt", pane("prompt")],
  ["search", { kind: "overview" }, key("k")],
  ["shortcuts", { kind: "overview" }, key("/")],
  ["menu-open", { kind: "overview" }, "document.querySelector('.space-sw')?.click()"],
]).filter(([name]) => !only.length || only.includes(name));

/** 统计当前界面实际渲染出的字号、标准控件高度。 */
const MEASURE = `(() => {
  const root = document.querySelector(".dialog, .sp, .menu") || document.querySelector(".content, .ob-gate");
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
    bgRgb: getComputedStyle(document.querySelector(".content, .ob-gate") || document.body).backgroundColor,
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
  static async open(url, theme, script, size = [width, height]) {
    const tab = new WebKitTab();
    tab.id = ++WebKitTab.count;
    // 屏幕外的窗口会暂停动画，过渡与入场动画会停在首帧，因此直接关闭
    const still = `{ const s = document.createElement("style"); s.textContent = "*,*::before,*::after{transition:none!important;animation:none!important}"; document.documentElement.append(s); }`;
    await WebKitTab.call("open", tab.id, { url, width: size[0], height: size[1], dark: theme === "dark", script: script + still });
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
      if (id.endsWith("/src/race.tsx")) return `${code}\n;window.__openRace = openRace;`;
      if (id.endsWith("/src/store.ts")) return `${code}\n;window.__go = (view) => actions.go(view); window.__toast = toast; window.__actions = actions; window.__live = (m) => Object.entries(m).forEach(([id, l]) => patchLive(id, (x) => ({ ...x, ...l })));`;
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
      for (const k of Object.keys(localStorage)) if (k.startsWith("dp.split.")) localStorage.removeItem(k);   // 并发场景共用同源存储，避免互相带入布局
      localStorage.setItem("dp.theme", ${JSON.stringify(theme)});
      localStorage.setItem("dp.activeSpaceId", ${JSON.stringify(scene.space ?? "sp-team")});
      for (const [k, v] of Object.entries(${JSON.stringify(scene.ls ?? {})})) localStorage.setItem(k, v);
      window.__OV = ${JSON.stringify(manual ? { cmd: { ...manual.cmd, ...scene.cmd }, hub: { ...manual.hub, ...scene.hub } } : { cmd: scene.cmd ?? {}, hub: scene.hub ?? {} })};
      ${scene.widget ? 'Object.defineProperty(document, "visibilityState", { get: () => "visible" });' : ""}   // 并发标签页在后台，小组件会按隐藏处理而停帧
      { const Real = Date, now = ${FIXED_NOW}; window.Date = class extends Real { constructor(...a) { a.length ? super(...a) : super(now); } static now() { return now; } }; }`;
  const tab = engine === "webkit" ? await WebKitTab.open(scene.widget ? `${base}?window=widget` : base, theme, boot, scene.widget) : await Tab.open(port);
  try {
    if (engine !== "webkit") {
      await tab.send("Page.enable");
      await tab.send("Emulation.setDeviceMetricsOverride", { width: scene.widget?.[0] ?? width, height: scene.widget?.[1] ?? height, deviceScaleFactor: scene.widget ? 2 : dpr, mobile: false });
      await tab.send("Emulation.setEmulatedMedia", {
        features: [
          { name: "prefers-reduced-motion", value: arg("motion", "off") === "on" ? "no-preference" : "reduce" },
          { name: "prefers-color-scheme", value: theme },
        ],
      });
      await tab.send("Emulation.setUserAgentOverride", { userAgent: osName === "mac" ? "Mozilla/5.0 (Macintosh) Chrome/140" : "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/140", platform: osName === "mac" ? "MacIntel" : "Win32" });
      await tab.send("Page.addScriptToEvaluateOnNewDocument", { source: boot });
      await tab.send("Page.navigate", { url: scene.widget ? `${base}?window=widget` : base });
    }
    // 小组件是独立的透明窗口，没有主界面的字号与控件清单，只核对能画出来
    if (scene.widget) {
      const idle = name === "widget-nap" || name === "widget-awake";
      const selector = idle ? "[data-testid=widget-idle-cat]" : "[data-testid=widget-cat-stage]:not([data-mode=idle])";
      for (let i = 0; i < 100 && !(await tab.eval(`!!document.querySelector('${selector}')`).catch(() => false)); i++) await sleep(100);
      await tab.eval(`document.body.style.cssText += ";background:${theme === "dark" ? "#1b1d24" : "#eaf0fa"} !important"`);
      await sleep(300);
      for (const step of [action ?? []].flat()) { await tab.eval(step); await sleep(400); }
      if (idle) {
        const awake = await tab.eval("document.querySelector('[data-testid=widget-idle-cat]')?.dataset.awake");
        if (awake !== String(name === "widget-awake")) failures.push(`${name}/${theme}: 空闲猫姿态错误`);
      } else if (name.startsWith("widget-tail-")) {
        const ok = await tab.eval(`(() => {
          const tip = document.querySelector("[data-tip]");
          const pop = document.querySelector(".wgt-pop-wrap")?.getBoundingClientRect();
          return !!tip?.getAttribute("d") && !!document.querySelector("[data-ball-core]") &&
            !!pop && pop.left >= 0 && pop.top >= 0 && pop.right <= innerWidth && pop.bottom <= innerHeight;
        })()`);
        if (!ok) failures.push(`${name}/${theme}: 爪尖毛线、球体缺失或悬停卡越界`);
      } else if (!(await tab.eval("!!document.querySelector('[data-testid=widget-relay]')"))) {
        failures.push(`${name}/${theme}: 小组件没有画出接力`);
      }
      const file = path.join(outDir, `${name}-${theme}.png`);
      if (engine === "webkit") { await tab.shot(file); return; }
      await tab.send("Page.bringToFront");
      const shot = await tab.send("Page.captureScreenshot", { format: "png", fromSurface: true });
      fs.writeFileSync(file, Buffer.from(shot.data, "base64"));
      return;
    }
    for (let i = 0; i < 100 && !(await tab.eval("!!window.__go && !!document.querySelector('.side, main.ob-gate')").catch(() => false)); i++) await sleep(100);
    await sleep(400);
    // 并发场景会清空同源存储，进入页面前再写一次
    if (scene.ls) await tab.eval(`for (const [k, v] of Object.entries(${JSON.stringify(scene.ls)})) localStorage.setItem(k, v)`);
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
    if (!isManual) {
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
  const themeArg = arg("theme", "");
  const themes = themeArg === "both" ? ["light", "dark"] : themeArg ? [themeArg] : isManual ? ["light"] : ["light", "dark"];
  let warmed = false;
  for (const theme of themes) {
    const jobs = VIEWS.map((v) => [theme, v]);
    if (!warmed && jobs.length) {
      await capture(...jobs.shift()); // 首个界面先跑，预热依赖预构建
      warmed = true;
    }
    await Promise.all((isManual ? [0] : [0, 1, 2, 3]).map(async () => { while (jobs.length) await capture(...jobs.shift()); }));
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
process.exit(0); // 开发服务器偶有句柄未释放，跑完即退出
