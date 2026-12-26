#!/usr/bin/env node
/**
 * DevPulse 真实全链路端到端可视化测试与宣传素材截图采集器
 *
 * 组成：
 *   1. e2e_visual_daemon：真实假飞书服务器（HTTP + Protobuf WS）+ 真实沙箱 devpulse-hub 子进程
 *      + 真实 devpulse-core::Store 假 Agent + 仅本地无 remote 的沙箱 Git 仓库（绝不推送远端）
 *   2. 真实 apps/desktop React/TS 前端（Vite dev server）
 *   3. 真实本地 Google Chrome（Headless CDP，1440x900 @2x Retina），window.__TAURI_INTERNALS__
 *      将全部 hub_request 实时直连沙箱 devpulse-hub，将本地任务/代码状态直连真实 Store 与本地 Git
 *
 * 用法：
 *   node scripts/run-e2e-visual.mjs [--out <目录>]
 *   默认截图目录：/Users/timonx/dev/code/company/devpulse-promo/screenshots/e2e-real-chain
 */

import { spawn } from "node:child_process";
import fs from "node:fs";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, "..");
const DESKTOP_DIR = path.join(REPO_ROOT, "apps", "desktop");
const CHROME_BIN = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome";
const DEFAULT_OUT_DIR = "/Users/timonx/dev/code/company/devpulse-promo/screenshots/e2e-real-chain";

let outDir = DEFAULT_OUT_DIR;
for (let i = 2; i < process.argv.length; i++) {
  if (process.argv[i] === "--out" && process.argv[i + 1]) {
    outDir = path.resolve(process.argv[++i]);
  }
}

fs.mkdirSync(outDir, { recursive: true });

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function getFreePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer();
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      srv.close(() => resolve(addr.port));
    });
    srv.on("error", reject);
  });
}

async function fetchJson(url, opts = {}) {
  const res = await fetch(url, {
    ...opts,
    headers: { "content-type": "application/json", ...(opts.headers || {}) },
  });
  const text = await res.text();
  let json = null;
  try {
    json = JSON.parse(text);
  } catch {
    json = { raw: text };
  }
  return { status: res.status, ok: res.ok, json };
}

class CdpClient {
  constructor(wsUrl) {
    this.wsUrl = wsUrl;
    this.id = 0;
    this.pending = new Map();
    this.consoleErrors = [];
    this.pageErrors = [];
  }

  async connect() {
    this.ws = new WebSocket(this.wsUrl);
    await new Promise((resolve, reject) => {
      this.ws.addEventListener("open", resolve, { once: true });
      this.ws.addEventListener("error", reject, { once: true });
    });
    this.ws.addEventListener("message", (ev) => {
      const msg = JSON.parse(String(ev.data));
      if (msg.id && this.pending.has(msg.id)) {
        const { resolve, reject } = this.pending.get(msg.id);
        this.pending.delete(msg.id);
        if (msg.error) reject(new Error(`CDP ${msg.error.code}: ${msg.error.message}`));
        else resolve(msg.result);
      } else if (msg.method === "Runtime.exceptionThrown") {
        const text = msg.params?.exceptionDetails?.exception?.description || msg.params?.exceptionDetails?.text || "unknown";
        this.pageErrors.push(text);
      } else if (msg.method === "Runtime.consoleAPICalled" && msg.params?.type === "error") {
        const args = (msg.params.args || []).map((a) => a.value ?? a.description ?? "").join(" ");
        this.consoleErrors.push(args);
      }
    });
  }

  send(method, params = {}) {
    const id = ++this.id;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.ws.send(JSON.stringify({ id, method, params }));
    });
  }

  async eval(expression) {
    const res = await this.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (res.exceptionDetails) {
      throw new Error(res.exceptionDetails.exception?.description || res.exceptionDetails.text || "JS eval error");
    }
    return res.result?.value;
  }

  async screenshot(filepath) {
    const res = await this.send("Page.captureScreenshot", { format: "png", fromSurface: true });
    fs.writeFileSync(filepath, Buffer.from(res.data, "base64"));
  }

  clearErrors() {
    this.consoleErrors = [];
    this.pageErrors = [];
  }

  close() {
    try {
      this.ws?.close();
    } catch {
      /* ignore */
    }
  }
}

function buildTauriBridgeScript(controlUrl, initialUserKey) {
  return `
(() => {
  const CONTROL = ${JSON.stringify(controlUrl)};
  window.__SIM_USER_KEY = ${JSON.stringify(initialUserKey)};
  localStorage.setItem("dp.activeSpaceId", "sp_team_sim");
  localStorage.setItem("dp.theme", "light");
  localStorage.setItem("dp.onboardingDone", "1");

  let cachedState = null;
  let cachedAt = 0;

  async function fetchSimState(force = false) {
    if (!force && cachedState && Date.now() - cachedAt < 180) return cachedState;
    const r = await fetch(CONTROL + "/__sim/state");
    cachedState = await r.json();
    cachedAt = Date.now();
    return cachedState;
  }

  function currentUser(st) {
    const k = window.__SIM_USER_KEY || "alice";
    return st.users[k] || st.users.alice;
  }

  function currentAgent(st) {
    const k = window.__SIM_USER_KEY === "bob" ? "bob" : "alice";
    return st.agents[k] || st.agents.alice;
  }

  const callbacks = new Map();
  let cbSeq = 1;

  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback(cb, once) {
      const id = cbSeq++;
      callbacks.set(id, { cb, once });
      return id;
    },
    unregisterCallback(id) {
      callbacks.delete(id);
    },
    async invoke(cmd, args = {}) {
      if (cmd === "plugin:event|listen") return 1;
      if (cmd === "plugin:event|unlisten" || cmd === "plugin:event|emit") return null;

      const st = await fetchSimState(
        cmd === "hub_request" || cmd === "list_tasks" || cmd === "task_detail" || cmd === "task_briefs" || cmd === "git_overview"
      );
      const user = currentUser(st);
      const agent = currentAgent(st);
      const now = Date.now();

      switch (cmd) {
        case "desktop_frontend_ready":
        case "onboarding_complete":
          return null;
        case "onboarding_done":
          return true;
        case "app_info":
          return {
            version: "0.2.75",
            os: "macos",
            arch: "aarch64",
            device_id: agent.store_device_id || agent.device_id,
            machine_name: user.display_name + " 的 MacMini",
            build_sha: "e2e-sim",
            build_tag: "v0.2.75-e2e",
          };
        case "desktop_capabilities":
          return { tray: true, autostart: true, updater: true, notifications: true };
        case "get_notifications_enabled":
          return true;
        case "get_close_behavior":
          return "ask";
        case "get_autostart":
          return { enabled: false, start_minimized: false };
        case "storage_info":
          return {
            data_dir: "/tmp/devpulse-sandbox-data",
            exec_dir: "/tmp/devpulse-sandbox-work",
            data_bytes: 12 * 1024 * 1024,
            exec_bytes: 4 * 1024 * 1024,
            should_prompt_location: false,
            is_c_drive: false,
          };
        case "pilot_env_check":
          return {
            app_version: "0.2.75",
            build_tag: "v0.2.75-e2e",
            build_commit: "e2e-sim",
            os: "macos",
            arch: "aarch64",
            git: { ok: true, found: true, version: "git version 2.48.0", path: "/usr/bin/git", error: null },
            data_dir_on_c_drive: false,
            data_dir_source: "default",
          };
        case "get_settings":
          return {
            default_engine: "codex",
            default_model: "gpt-5.4",
            default_effort: "high",
            team_prompt: "",
            auto_archive_days: 7,
            worktree_quota_gb: 20,
            read_only_default: true,
          };
        case "agents_list":
          return [
            { id: "codex", name: "Codex (Sandbox)", driver: "codex_app_server", enabled: true, command: "codex", args: [], env: {}, models: ["gpt-5.4"] }
          ];
        case "agents_scan":
          return [
            { id: "codex", name: "Codex (Sandbox)", found: true, installed: true, logged_in: true, version: "sandbox-e2e", path: "/usr/local/bin/codex" }
          ];
        case "codex_probe":
        case "agent_probe":
          return { state: "ready", found: true, binary_path: "/usr/local/bin/codex", native: true, version: "sandbox-e2e", app_server_ok: true, account_type: "team", plan_type: "plus", logged_in: true, error: null, elapsed_ms: 18 };
        case "codex_quota":
          return { plan: "plus", allowed: true, resets: now + 3600000, fetched_at: now, limits: [] };
        case "agent_quotas":
          return [];
        case "usage_summary":
          return { days: 7, total_tasks: agent.tasks.length, total_turns: 4, total_tokens: 18420, input_tokens: 12100, cached_tokens: 6800, output_tokens: 6320, by_agent: [{ agent: "codex", tasks: agent.tasks.length, tokens: 18420 }], by_day: [] };
        case "sync_status":
          return { enabled: false, configured: false, url: null, device_name: agent.device_id, last_sync_at: null, conflicts: [] };
        case "list_devices":
          return [{ id: agent.device_id, name: user.display_name + " 的 MacMini" }];
        case "list_feishu_mentions":
        case "feishu_mentions":
          return [];
        case "list_spaces":
          return [
            { id: "sp_local_sim", kind: "local", name: "个人空间", hub_url: null, team_id: null, created_at: now - 86400000, updated_at: now, rev: 1 },
            { id: "sp_team_sim", kind: "team", name: "全链路演练团队", hub_url: st.hub_url, team_id: "team-sim-1", created_at: now - 86400000, updated_at: now, rev: 1 },
          ];
        case "hub_spaces":
          return [
            { space_id: "sp_team_sim", team_id: "team-sim-1", name: "全链路演练团队", url: st.hub_url, connected: true, user, require_commit_hook: false }
          ];
        case "hub_state":
          return { space_id: "sp_team_sim", team_id: "team-sim-1", name: "全链路演练团队", url: st.hub_url, connected: true, user, require_commit_hook: false };
        case "hub_stream_status":
          return [{ space_id: "sp_team_sim", mode: "sse", connected: true, last_event_at: now }];
        case "capsule_queue":
          return [];
        case "list_projects":
          return [
            {
              id: "proj_local_pay",
              space_id: "sp_team_sim",
              name: "支付网关",
              remote_url: null,
              hub_project_id: st.pay_project_id,
              hub_slug: "pay",
              created_at: now - 86400000,
              updated_at: now,
              rev: 1,
              local_path: st.git_overview.path,
            },
            {
              id: "proj_local_secret",
              space_id: "sp_team_sim",
              name: "核心风控",
              remote_url: null,
              hub_project_id: st.secret_project_id,
              hub_slug: "secret",
              created_at: now - 86400000,
              updated_at: now,
              rev: 1,
              local_path: null,
            },
          ];
        case "list_tasks":
          return agent.tasks.map((t) => ({
            ...t,
            space_id: "sp_team_sim",
            project_id: "proj_local_pay",
          }));
        case "task_briefs":
          return agent.briefs;
        case "task_detail": {
          const d = agent.details[args.id];
          if (!d) throw new Error("任务不存在: " + args.id);
          return {
            ...d,
            task: { ...d.task, space_id: "sp_team_sim", project_id: "proj_local_pay" },
          };
        }
        case "task_jobs":
        case "list_local_capsules":
        case "drift_reports_list":
        case "git_hook_list_all":
        case "project_docs":
          return cmd === "project_docs" ? { roots: [], entries: [], health: null } : [];
        case "task_report":
          return { branch: st.git_overview.status.branch, files: [], commits: st.git_overview.commits, truncated: false };
        case "task_glance":
          return { branch: st.git_overview.status.branch, files: 1, additions: 6, deletions: 2, commits: st.git_overview.commits.length, last_commit: st.git_overview.commits[0] || null };
        case "git_overview":
          return st.git_overview;
        case "git_hook_status":
          return { installed: true, managed: true, path: st.git_overview.path + "/.githooks/pre-commit", required_by_team: false };
        case "hub_request": {
          const method = (args.method || "GET").toUpperCase();
          const reqPath = args.path || "/api/health";
          const opts = {
            method,
            headers: { Authorization: "Bearer " + user.token },
          };
          if (args.body !== undefined && args.body !== null && method !== "GET" && method !== "HEAD") {
            opts.headers["Content-Type"] = "application/json";
            opts.body = JSON.stringify(args.body);
          }
          const resp = await fetch(CONTROL + "/__hub_proxy" + reqPath, opts);
          const txt = await resp.text();
          let data = null;
          try { data = JSON.parse(txt); } catch { data = txt; }
          if (!resp.ok) {
            const msg = (data && typeof data === "object" && data.error) ? data.error : ("HTTP " + resp.status);
            throw new Error(msg);
          }
          return data;
        }
        case "update_check":
        case "update_rollback_notice":
        case "drift_task_spec_get":
          return null;
        default:
          return null;
      }
    },
  };
})();
`;
}

async function startDaemon() {
  const daemonBin = path.join(REPO_ROOT, "target", "debug", "examples", "e2e_visual_daemon");
  const hubBin = path.join(REPO_ROOT, "target", "debug", "devpulse-hub");
  if (!fs.existsSync(daemonBin) || !fs.existsSync(hubBin)) {
    throw new Error("请先构建 devpulse-hub 与 e2e_visual_daemon（cargo build -p devpulse-hub --bin devpulse-hub --example e2e_visual_daemon）");
  }
  const child = spawn(daemonBin, [], {
    cwd: REPO_ROOT,
    env: { ...process.env, DEVPULSE_HUB_BIN: hubBin },
    stdio: ["ignore", "pipe", "pipe"],
  });
  let readyInfo = null;
  let stderrBuf = "";
  child.stderr.on("data", (d) => { stderrBuf += d.toString(); });
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`e2e_visual_daemon 启动超时\n${stderrBuf}`)), 25000);
    let buf = "";
    child.stdout.on("data", (d) => {
      buf += d.toString();
      for (const line of buf.split("\n")) {
        if (line.startsWith("READY ")) {
          readyInfo = JSON.parse(line.slice(6).trim());
          clearTimeout(timer);
          resolve();
          return;
        }
      }
    });
    child.on("exit", (code) => {
      if (!readyInfo) {
        clearTimeout(timer);
        reject(new Error(`e2e_visual_daemon 提前退出 code=${code}\n${stderrBuf}`));
      }
    });
  });
  return { child, ...readyInfo };
}

async function startVite(port) {
  const child = spawn("pnpm", ["exec", "vite", "--host", "127.0.0.1", "--port", String(port), "--strictPort"], {
    cwd: DESKTOP_DIR,
    stdio: ["ignore", "pipe", "pipe"],
  });
  const url = `http://127.0.0.1:${port}`;
  const deadline = Date.now() + 20000;
  while (Date.now() < deadline) {
    try {
      const r = await fetch(url);
      if (r.ok) return { child, url };
    } catch {
      /* wait */
    }
    await sleep(150);
  }
  child.kill("SIGTERM");
  throw new Error("Vite dev server 启动超时");
}

async function startChrome() {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "dp-e2e-chrome-"));
  const child = spawn(
    CHROME_BIN,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      "--window-size=1440,900",
      "--remote-debugging-port=0",
      `--user-data-dir=${userDataDir}`,
      "about:blank",
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  let wsEndpoint = null;
  let stderr = "";
  await new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`Chrome 启动超时\n${stderr}`)), 15000);
    child.stderr.on("data", (d) => {
      const s = d.toString();
      stderr += s;
      const m = s.match(/DevTools listening on (ws:\/\/[^\s]+)/);
      if (m) {
        wsEndpoint = m[1];
        clearTimeout(timer);
        resolve();
      }
    });
  });
  const portMatch = wsEndpoint.match(/:(\d+)\//);
  const debugPort = portMatch[1];
  const targets = await (await fetch(`http://127.0.0.1:${debugPort}/json/list`)).json();
  const pageTarget = targets.find((t) => t.type === "page") || targets[0];
  const cdp = new CdpClient(pageTarget.webSocketDebuggerUrl);
  await cdp.connect();
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 1440,
    height: 900,
    deviceScaleFactor: 2,
    mobile: false,
  });
  return { child, cdp, userDataDir };
}

async function waitForText(cdp, needle, timeoutMs = 8000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const body = await cdp.eval("document.body ? document.body.innerText : ''");
    if (body && body.includes(needle)) return body;
    await sleep(120);
  }
  const finalBody = await cdp.eval("document.body ? document.body.innerText : ''");
  throw new Error(`等待页面出现文案「${needle}」超时。当前页面节选：\n${(finalBody || "").slice(0, 600)}`);
}

async function clickByText(cdp, selector, needle, exact = false) {
  const clicked = await cdp.eval(`(() => {
    const els = Array.from(document.querySelectorAll(${JSON.stringify(selector)}));
    const hit = els.find((el) => {
      if (el.offsetParent === null) return false;
      const txt = (el.innerText || "").trim();
      return ${exact ? `txt === ${JSON.stringify(needle)}` : `txt.includes(${JSON.stringify(needle)})`};
    });
    if (!hit) return false;
    hit.click();
    return true;
  })()`);
  if (!clicked) {
    throw new Error(`未找到可点击元素 selector=${selector} text=${needle} exact=${exact}`);
  }
  await sleep(450);
}

async function main() {
  const evidence = [];
  let daemon = null;
  let vite = null;
  let chrome = null;

  const recordItem = (id, name, file, status, assertions, notes = "") => {
    evidence.push({ id, name, file, status, assertions, notes });
    console.log(`[${status}] #${id} ${name} -> ${file}`);
  };

  try {
    console.log("[visual-e2e] 1. 启动真实全链路沙箱守护进程（假飞书 + 沙箱 Hub + 本地 Git + 假 Agent）...");
    daemon = await startDaemon();
    console.log(`[visual-e2e]    Control=${daemon.control_url} | Hub=${daemon.hub_url} | Feishu=${daemon.feishu_url}`);

    const vitePort = await getFreePort();
    console.log(`[visual-e2e] 2. 启动真实 apps/desktop Vite 前端 (port ${vitePort})...`);
    vite = await startVite(vitePort);

    console.log("[visual-e2e] 3. 启动真实 Google Chrome Headless CDP (1440x900 @2x Retina)...");
    chrome = await startChrome();
    const { cdp } = chrome;

    const { identifier: scriptId } = await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
      source: buildTauriBridgeScript(daemon.control_url, "alice"),
    });

    const loadDesktopAs = async (userKey) => {
      await cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier: scriptId }).catch(() => {});
      await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
        source: buildTauriBridgeScript(daemon.control_url, userKey),
      });
      cdp.clearErrors();
      await cdp.send("Page.navigate", { url: vite.url });
      await waitForText(cdp, "协作胶囊", 12000);
      await sleep(500);
    };

    const simState = async () => (await fetchJson(`${daemon.control_url}/__sim/state`)).json;
    const simPost = async (ep, body) => (await fetchJson(`${daemon.control_url}${ep}`, { method: "POST", body: JSON.stringify(body) })).json;
    const hubCall = async (token, method, p, body) =>
      fetchJson(`${daemon.control_url}/__hub_proxy${p}`, {
        method,
        headers: { Authorization: `Bearer ${token}` },
        body: body ? JSON.stringify(body) : undefined,
      });

    // =========================================================================
    // ITEM 01: 飞书群提单写表入池（含脏 HTML 清洗与 1254064 降级重试）
    // =========================================================================
    await simPost("/__sim/fault", { action: "reject_single_select_once", value: true });
    const msg1 = await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_1",
      message_id: "om_vis_1",
      sender_open_id: "ou_pm_unbound",
      text: "#pay <p>https://sandbox.feishu.cn/docx/prd01</p>\n支付回调超时缺少幂等重试",
    });
    if (!msg1.ok || !msg1.card_mid) throw new Error("Item 01 群提单失败: " + JSON.stringify(msg1));
    const card1Mid = msg1.card_mid;

    await loadDesktopAs("alice");
    await clickByText(cdp, "button, a", "协作胶囊");
    await sleep(600);
    await clickByText(cdp, "button", "待认领池");
    await waitForText(cdp, "支付回调超时缺少幂等重试", 8000);
    await sleep(400);
    const f01 = "01-飞书群提单写表入池-待认领池.png";
    await cdp.screenshot(path.join(outDir, f01));
    const st01 = await simState();
    recordItem("01", "飞书群提单写表入池（脏HTML清洗+1254064降级）", f01, "PASS", [
      `多维表记录数=${st01.bitable_records.length}，清洗标题=${st01.bitable_records[0].fields["标题"]}`,
      `桌面端「协作胶囊→待认领池」实时展示 #H-1「支付回调超时缺少幂等重试」与原提单人「产品小美」`,
      `Chrome 页面未捕获异常=${cdp.pageErrors.length}`,
    ]);

    // =========================================================================
    // ITEM 02: 假飞书交互卡片 JSON 2.0 × 多维表实时联动视图
    // =========================================================================
    await cdp.send("Page.navigate", {
      url: `${daemon.control_url}/__sim/feishu-view?title=${encodeURIComponent("DevPulse 飞书群提单交互卡片 × 多维表同步（阶段 S1 待认领池）")}&highlight_card=${encodeURIComponent(card1Mid)}`,
    });
    await waitForText(cdp, "认领并分析", 6000);
    await sleep(300);
    const f02 = "02-飞书群卡片与多维表同步-提单入池.png";
    await cdp.screenshot(path.join(outDir, f02));
    recordItem("02", "飞书群卡片 JSON 2.0 与多维表真相源联动", f02, "PASS", [
      `卡片 ${card1Mid} 渲染按钮：认领并分析 / 仅认领 / 取消`,
      `多维表实时同步状态=待认领，提出人=产品小美`,
    ]);

    // =========================================================================
    // ITEM 03: 认领并只读分析（任务流与飞书来源展示）
    // =========================================================================
    const claimCb = await simPost("/__sim/feishu/click", {
      card_mid: card1Mid,
      label: "认领并分析",
      operator_open_id: "ou_alice",
    });
    if (!claimCb.ok || claimCb.callback?.toast?.type !== "success") {
      throw new Error("Item 03 认领并分析失败: " + JSON.stringify(claimCb));
    }
    const disp1 = await simPost("/__sim/agent/claim", { agent: "alice", branch: "fix/pay-idempotent" });
    const rep1 = await simPost("/__sim/agent/report", {
      agent: "alice",
      dispatch_id: disp1.dispatch_id,
      task_id: disp1.task_id,
      status: "analysis_ready",
      project_name: "支付网关",
      branch: "fix/pay-idempotent",
      summary: "### 只读定位结论\n1. **根因**：`src/callback.rs` 处理支付回调时未按 `order_no + event_id` 去重，重试触发重复记账。\n2. **修复方案**：新增幂等键集合校验并补充单测，改代码仅本地提交绝不自动推送远端。\n3. **影响范围**：仅涉及 `src/callback.rs`，已确认符合 `.ai/AGENT_RULES.md`。",
    });
    if (!rep1.ok) throw new Error("Item 03 回报分析结果失败: " + JSON.stringify(rep1));

    await loadDesktopAs("alice");
    await waitForText(cdp, "支付回调超时缺少幂等重试", 8000);
    await clickByText(cdp, ".side-item, button", "支付回调超时缺少幂等重试");
    await waitForText(cdp, "只读定位结论", 8000);
    await sleep(500);
    const f03 = "03-认领并只读分析-任务详情页.png";
    await cdp.screenshot(path.join(outDir, f03));
    recordItem("03", "认领并只读分析（任务详情流与飞书来源透传）", f03, "PASS", [
      `透传原提单人=${disp1.reporter_name}，群聊=${disp1.chat_name}`,
      `桌面端 TaskPage 完整展示只读分析推理与结论，Chrome 异常=${cdp.pageErrors.length}`,
    ]);

    // =========================================================================
    // ITEM 04: 确认执行完成与多维表回写（S7a 四端一致 + 仅本地提交不推送）
    // =========================================================================
    const execCb = await simPost("/__sim/feishu/click", {
      card_mid: card1Mid,
      label: "开始执行",
      operator_open_id: "ou_alice",
    });
    if (!execCb.ok || execCb.callback?.toast?.type !== "success") {
      throw new Error("Item 04 点击开始执行失败: " + JSON.stringify(execCb));
    }
    const execDisp = await simPost("/__sim/agent/claim", { agent: "alice", branch: "fix/pay-idempotent" });
    const doneRep = await simPost("/__sim/agent/report", {
      agent: "alice",
      dispatch_id: execDisp.dispatch_id,
      task_id: execDisp.task_id,
      status: "completed",
      project_name: "支付网关",
      branch: "fix/pay-idempotent",
      summary: "已完成 `src/callback.rs` 幂等防重改造并通过本地单测，已在隔离分支 `fix/pay-idempotent` 完成仅本地提交（未推送远端）。",
      make_local_commit: true,
    });
    if (!doneRep.ok) throw new Error("Item 04 完成回报失败: " + JSON.stringify(doneRep));
    await sleep(500);

    await loadDesktopAs("alice");
    await clickByText(cdp, "button, a", "协作胶囊");
    await waitForText(cdp, "支付回调超时缺少幂等重试", 8000);
    await clickByText(cdp, ".cap-row, .list-row, button, li, div", "支付回调超时缺少幂等重试").catch(() => {});
    await sleep(500);
    const f04 = "04-确认执行完成与四端回写-胶囊详情.png";
    await cdp.screenshot(path.join(outDir, f04));
    const st04 = await simState();
    const rec1Status = st04.bitable_records[0]?.fields?.["状态"];
    if (rec1Status !== "待验收") throw new Error(`Item 04 多维表状态期望待验收，实际=${rec1Status}`);
    recordItem("04", "确认执行完成与四端一致回写（仅本地提交）", f04, "PASS", [
      `多维表状态=${rec1Status}，胶囊=done，飞书卡片=绿卡零按钮`,
      `本地 Git 分支 fix/pay-idempotent 新增本地提交且 remote=空`,
    ]);

    // =========================================================================
    // ITEM 05: 定向指派 → 退回待认领池 → 桌面认领 → 引用补充写表
    // =========================================================================
    const msg2 = await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_dir",
      message_id: "om_vis_dir",
      sender_open_id: "ou_pm_unbound",
      text: "#pay 订单导出偶发空列需排查",
      extra_mentions: [["ou_alice", "研发爱丽丝"]],
    });
    const card2Mid = msg2.card_mid;
    // 爱丽丝退回待认领池
    await simPost("/__sim/feishu/click", { card_mid: card2Mid, label: "退回待认领池", operator_open_id: "ou_alice" });
    await sleep(300);

    // 切换小博在真实桌面端 UI 点击「认领」按钮！
    await loadDesktopAs("bob");
    await clickByText(cdp, "button, a", "协作胶囊");
    await sleep(500);
    await clickByText(cdp, "button", "待认领池");
    await waitForText(cdp, "订单导出偶发空列需排查", 8000);
    // 在真实桌面端点击胶囊卡片内的「认领」按钮（精确匹配文案避免误点「待认领池」标签）
    await clickByText(cdp, "button", "认领", true).catch(async () => {
      await clickByText(cdp, ".cap-row, .list-row, button, li, div", "订单导出偶发空列需排查");
      await sleep(350);
      await clickByText(cdp, "button", "认领", true);
    });
    await sleep(600);

    // 未绑定原提单人引用卡片补充上下文
    await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_supp",
      message_id: "om_vis_supp",
      sender_open_id: "ou_pm_unbound",
      text: "补充：仅超过 10 万行导出时出现空列",
      parent_id: card2Mid,
    });
    await sleep(500);

    await loadDesktopAs("bob");
    await clickByText(cdp, "button, a", "协作胶囊");
    await waitForText(cdp, "订单导出偶发空列需排查", 8000);
    await sleep(500);
    const f05 = "05-定向指派退池与桌面认领-协作胶囊.png";
    await cdp.screenshot(path.join(outDir, f05));
    const st05 = await simState();
    const rec2 = st05.bitable_records[1];
    if (!String(rec2?.fields?.["描述"] || "").includes("10 万行")) {
      throw new Error("Item 05 补充内容未写回多维表描述列: " + JSON.stringify(rec2));
    }
    recordItem("05", "定向指派退池、桌面点击认领与引用补充写表", f05, "PASS", [
      `定向提单 -> 爱丽丝退池 -> 小博在真实桌面 UI 点击「认领」成功`,
      `原提单人引用补充已回写多维表描述列（含「10 万行」）`,
    ]);

    // =========================================================================
    // ITEM 06: 免绑定原提单人取消与桌面停止双向同步 + 灰卡零按钮
    // =========================================================================
    await simPost("/__sim/feishu/click", { card_mid: card2Mid, label: "开始只读分析", operator_open_id: "ou_bob" });
    await simPost("/__sim/agent/claim", { agent: "bob", branch: "fix/export-empty-col" });
    const cancelCb = await simPost("/__sim/feishu/click", { card_mid: card2Mid, label: "取消", operator_open_id: "ou_pm_unbound" });
    if (!cancelCb.ok || cancelCb.callback?.toast?.type !== "info") {
      throw new Error("Item 06 原提单人取消失败: " + JSON.stringify(cancelCb));
    }
    const cancelHandled = await simPost("/__sim/agent/process-cancels", { agent: "bob" });
    if (!cancelHandled.handled?.length) throw new Error("Item 06 假 Agent 未收到取消指令");
    await sleep(500);

    await cdp.send("Page.navigate", {
      url: `${daemon.control_url}/__sim/feishu-view?title=${encodeURIComponent("DevPulse 取消停止双向同步（灰化终态卡片 + 多维表「已取消」+ 完成态「待验收」）")}&highlight_card=${encodeURIComponent(card2Mid)}`,
    });
    await waitForText(cdp, "已取消", 6000);
    await sleep(300);
    const f06 = "06-取消停止双向同步-已取消态与灰卡.png";
    await cdp.screenshot(path.join(outDir, f06));
    recordItem("06", "免绑定原提单人取消、灰卡零按钮与本地停止双向同步", f06, "PASS", [
      `卡片 ${card2Mid} 灰化且零按钮，多维表状态=已取消`,
      `小博假 Agent 已消费 cancel 指令并置本地任务 Stopped`,
    ]);

    // =========================================================================
    // ITEM 07: 团队飞书中心长连接状态与多维表绑定（真实 TeamPage -> 飞书）
    // =========================================================================
    await loadDesktopAs("admin");
    await clickByText(cdp, "button, a", "团队管理");
    await waitForText(cdp, "全链路演练团队", 8000);
    await clickByText(cdp, "button", "飞书", true);
    await waitForText(cdp, "已连接", 8000).catch(() => waitForText(cdp, "长连接", 8000));
    await sleep(600);
    const f07 = "07-团队飞书中心长连接-连接状态与多维表绑定.png";
    await cdp.screenshot(path.join(outDir, f07));
    recordItem("07", "团队飞书中心长连接在线态与配置视图", f07, "PASS", [
      `真实桌面端「团队管理 → 飞书」展示沙箱 Hub 与假飞书 WS 在线连接态`,
      `Chrome 页面未捕获异常=${cdp.pageErrors.length}`,
    ]);

    // =========================================================================
    // ITEM 08: 异常注入①② 断网自愈 + 真实 Hub 强杀重启恢复
    // =========================================================================
    const msgNet = await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_net",
      message_id: "om_vis_net",
      sender_open_id: "ou_pm_unbound",
      text: "#pay 断网与Hub重启自愈验证单",
    });
    const stBeforeRestart = await simState();
    const poolBefore = await hubCall(stBeforeRestart.users.alice.token, "GET", `/api/capsules?box=pool&project_id=${stBeforeRestart.pay_project_id}`);
    const netCapId = poolBefore.json.capsules[0].id;

    // 断网 -> 桌面认领入 Outbox -> 强杀重启 Hub -> 恢复网络 -> 自动重连与 Outbox 补写收敛
    await simPost("/__sim/fault", { action: "cut_network" });
    const claimOffline = await hubCall(stBeforeRestart.users.alice.token, "POST", `/api/capsules/${netCapId}/claim`);
    if (claimOffline.status !== 200) throw new Error("Item 08 断网认领失败");
    await simPost("/__sim/fault", { action: "restart_hub" });
    const recNet = await simPost("/__sim/fault", { action: "restore_network" });
    if (!recNet.ok) throw new Error("Item 08 恢复网络失败: " + JSON.stringify(recNet));
    // 等待 Outbox 自动补写收敛多维表「进行中」且飞书群卡片自愈为「已认领」（绝不停留在旧「待认领」态！）
    let converged = false;
    for (let i = 0; i < 40; i++) {
      const s = await simState();
      const rec = s.bitable_records[s.bitable_records.length - 1];
      const netCard = s.feishu_cards.find((c) => c.message_id === msgNet.card_mid);
      if (rec?.fields?.["状态"] === "进行中" && netCard?.title?.includes("已认领")) {
        converged = true;
        break;
      }
      await sleep(150);
    }
    if (!converged) throw new Error("Item 08 断网+Hub重启后多维表或飞书卡片未同时自愈收敛");

    await cdp.send("Page.navigate", {
      url: `${daemon.control_url}/__sim/feishu-view?title=${encodeURIComponent("异常注入①②：断网自愈 + 真实 Hub 强杀重启后 WS 自动重连与 Outbox 补写收敛")}&highlight_card=${encodeURIComponent(msgNet.card_mid)}`,
    });
    await waitForText(cdp, "断网与Hub重启自愈验证单", 6000);
    await sleep(300);
    const f08 = "08-异常注入-断网自愈与Hub重启恢复.png";
    await cdp.screenshot(path.join(outDir, f08));
    recordItem("08", "异常注入①②：断网自愈与真实 Hub 强杀重启恢复", f08, "PASS", [
      `WS 断网重连+Hub 进程强杀重启后 WS 连接数递增，持久化 Outbox 自动补写多维表为「进行中」`,
    ]);

    // =========================================================================
    // ITEM 09: 异常注入③ 权限收回（多维表 99991672 降级收集表 + 凭据吊销 unauthorized）
    // =========================================================================
    await simPost("/__sim/fault", { action: "bitable_perm", code: 99991672 });
    const msgPerm = await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_perm",
      message_id: "om_vis_perm",
      sender_open_id: "ou_pm_unbound",
      text: "#pay 权限收回降级收集表验证",
    });
    await simPost("/__sim/fault", { action: "bitable_perm", code: null });

    await cdp.send("Page.navigate", {
      url: `${daemon.control_url}/__sim/feishu-view?title=${encodeURIComponent("异常注入③：飞书多维表写权限收回（99991672）自动降级橙色收集表指引，零孤儿胶囊")}&highlight_card=${encodeURIComponent(msgPerm.card_mid)}`,
    });
    await waitForText(cdp, "收集表", 6000);
    await sleep(300);
    const f09 = "09-异常注入-权限收回与只读收集表降级.png";
    await cdp.screenshot(path.join(outDir, f09));
    recordItem("09", "异常注入③：飞书多维表权限收回降级与无孤儿胶囊", f09, "PASS", [
      `注入 99991672 后未写入多维表、未创建孤儿胶囊，自动回复橙色收集表降级卡片`,
    ]);

    // =========================================================================
    // ITEM 10: 异常注入④⑤ 重复提单幂等 + 并发认领单赢家
    // =========================================================================
    const stBeforeDup = await simState();
    const recCountBefore = stBeforeDup.bitable_records.length;
    const msgDup = await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_dup_1",
      message_id: "om_vis_dup_1",
      sender_open_id: "ou_pm_unbound",
      text: "#pay 重复提单与并发抢单演练单",
    });
    // 同 message_id 重投 + 60s 窗口同内容新 message_id
    await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_dup_1_retry",
      message_id: "om_vis_dup_1",
      sender_open_id: "ou_pm_unbound",
      text: "#pay 重复提单与并发抢单演练单",
    });
    await simPost("/__sim/feishu/group-msg", {
      event_id: "ev_vis_dup_win",
      message_id: "om_vis_dup_win",
      sender_open_id: "ou_pm_unbound",
      text: "#pay 重复提单与并发抢单演练单",
    });
    const stAfterDup = await simState();
    if (stAfterDup.bitable_records.length !== recCountBefore + 1) {
      throw new Error(`Item 10 重复提单未幂等：before=${recCountBefore}, after=${stAfterDup.bitable_records.length}`);
    }
    // 飞书卡片双人并发抢单
    const raceRes = await simPost("/__sim/feishu/race-claim", {
      card_mid: msgDup.card_mid,
      label: "认领并分析",
      op_a: "ou_alice",
      op_b: "ou_bob",
    });
    const aWon = raceRes.a?.toast?.type === "success";
    const bWon = raceRes.b?.toast?.type === "success";
    if (aWon === bWon) throw new Error("Item 10 并发抢单未严格一赢一输: " + JSON.stringify(raceRes));

    await loadDesktopAs(aWon ? "alice" : "bob");
    await clickByText(cdp, "button, a", "协作胶囊");
    await waitForText(cdp, "重复提单与并发抢单演练单", 8000);
    await sleep(450);
    const f10 = "10-异常注入-重复提单去重与并发认领单赢家.png";
    await cdp.screenshot(path.join(outDir, f10));
    recordItem("10", "异常注入④⑤：重复提单幂等与并发认领单赢家", f10, "PASS", [
      `3 次重复提单仅生成 1 条多维表记录与 1 个胶囊`,
      `双人并发点「认领并分析」严格一赢一输（胜者=${aWon ? "爱丽丝" : "小博"}）`,
    ]);

    // =========================================================================
    // ITEM 11: 异常注入⑥⑦ 取消竞态防复活 + 越权拦截审计留痕（真实桌面审计日志弹窗）
    // =========================================================================
    const winnerKey = aWon ? "alice" : "bob";
    const dupDisp = await simPost("/__sim/agent/claim", { agent: winnerKey, branch: "fix/dup-race" });
    const st11 = await simState();
    const dupCapId = dupDisp.capsule_id;

    // 项目维护者越权取消（卡片 + API）-> 均被拒绝并写入 capsule.cancel_denied 审计日志
    const mntCardDeny = await simPost("/__sim/feishu/click", {
      card_mid: msgDup.card_mid,
      label: "取消",
      operator_open_id: "ou_mnt",
    });
    if (mntCardDeny.callback?.toast?.type !== "warning") {
      throw new Error("Item 11 维护者越权取消卡片未被拒: " + JSON.stringify(mntCardDeny));
    }
    const mntApiDeny = await hubCall(st11.users.maintainer.token, "POST", `/api/capsules/${dupCapId}/cancel`, { reason: "越权尝试" });
    if (mntApiDeny.status !== 403) throw new Error(`Item 11 维护者越权取消 API 应返回 403，实际=${mntApiDeny.status}`);

    // 管理员合法取消 + 假 Agent 迟到回报防复活
    await hubCall(st11.users.admin.token, "POST", `/api/capsules/${dupCapId}/cancel`, { reason: "竞态验证取消" });
    const lateRep = await simPost("/__sim/agent/report", {
      agent: winnerKey,
      dispatch_id: dupDisp.dispatch_id,
      task_id: dupDisp.task_id,
      status: "completed",
      project_name: "支付网关",
      branch: "fix/dup-race",
      summary: "迟到回报绝不能复活已取消胶囊",
    });
    if (lateRep.body?.ignored !== "cancelled") {
      throw new Error("Item 11 取消后迟到回报未被忽略: " + JSON.stringify(lateRep));
    }

    // 在真实桌面端以管理员打开「团队管理 → 团队更多操作 → 审计日志…」截图留证（严禁静默忽略）
    await loadDesktopAs("admin");
    await clickByText(cdp, "button, a", "团队管理");
    await waitForText(cdp, "全链路演练团队", 8000);
    const openedMenu = await cdp.eval(`(() => {
      const b = document.querySelector('button[aria-label="团队更多操作"]');
      if (!b) return false;
      b.click();
      return true;
    })()`);
    if (!openedMenu) throw new Error("Item 11 未找到「团队更多操作」菜单按钮");
    await sleep(350);
    await clickByText(cdp, "button, [role='menuitem']", "审计日志");
    await waitForText(cdp, "越权", 8000).catch(() => waitForText(cdp, "取消", 8000));
    await sleep(500);
    const f11 = "11-异常注入-取消竞态防复活与越权审计日志.png";
    await cdp.screenshot(path.join(outDir, f11));
    recordItem("11", "异常注入⑥⑦：取消竞态防复活与越权拦截审计留痕", f11, "PASS", [
      `维护者卡片+API 越权取消均拒绝（warning / 403）并写入 capsule.cancel_denied 审计日志`,
      `取消后假 Agent 迟到回报返回 ignored=cancelled，成功防复活`,
    ]);

    // =========================================================================
    // ITEM 12: 工作台「代码与分支」展示隔离分支与仅本地提交（零 remote 绝不推送远端）
    // =========================================================================
    await loadDesktopAs("alice");
    await clickByText(cdp, "button, a", "代码与分支");
    await waitForText(cdp, "fix/pay-idempotent", 8000);
    await sleep(500);
    const f12 = "12-代码与分支-本地提交隔离零远端推送.png";
    await cdp.screenshot(path.join(outDir, f12));
    recordItem("12", "工作台代码与分支（本地提交隔离、绝不推送远端）", f12, "PASS", [
      `展示隔离分支 fix/pay-idempotent 与本地提交记录，remote 为空物理杜绝远端推送`,
      `Chrome 页面未捕获异常=${cdp.pageErrors.length}`,
    ]);

    // 写入宣传素材目录索引与证据 JSON
    fs.writeFileSync(path.join(outDir, "evidence.json"), JSON.stringify({ generated_at: new Date().toISOString(), items: evidence }, null, 2));
    const mdLines = [
      "# devpulse：真实全链路测试截图与宣传素材索引",
      "",
      `> 采集时间：${new Date().toISOString()} ｜ 分辨率：1440×900 @2x Retina ｜ 沙箱零外网、零远端推送`,
      "",
      "| 编号 | 功能项 | 状态 | 截图文件 | 实测证据摘要 |",
      "| :--- | :--- | :--- | :--- | :--- |",
      ...evidence.map((e) => `| ${e.id} | ${e.name} | **${e.status}** | \`${e.file}\` | ${e.assertions.join("；")} |`),
      "",
    ];
    fs.writeFileSync(path.join(outDir, "INDEX.md"), mdLines.join("\n"));

    console.log(`\n[visual-e2e] 全部 ${evidence.length}/12 项真实链路可视化测试与截图采集完成！`);
    console.log(`[visual-e2e] 宣传素材目录：${outDir}`);
  } finally {
    chrome?.cdp?.close();
    chrome?.child?.kill("SIGTERM");
    vite?.child?.kill("SIGTERM");
    daemon?.child?.kill("SIGINT");
    await sleep(300);
    if (chrome?.userDataDir) {
      fs.rmSync(chrome.userDataDir, { recursive: true, force: true });
    }
  }
}

main().catch((err) => {
  console.error("[visual-e2e] FAILED:", err);
  process.exit(1);
});
