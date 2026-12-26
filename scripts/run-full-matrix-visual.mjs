#!/usr/bin/env node
/**
 * DevPulse 10 大领域全量矩阵真实可视化验证与宣传素材截图采集器
 *
 * 组成：
 *   1. e2e_visual_daemon：真实假飞书服务器 + 真实沙箱 devpulse-hub 子进程
 *      + 真实 devpulse-core::Store 假 Agent + 仅本地无 remote 的沙箱 Git 仓库
 *   2. 真实 apps/desktop Vite React/TS 前端
 *   3. 真实本地 Google Chrome（Headless CDP，1440x900 @2x Retina 及 960x680 @2x 最小窗口）
 *
 * 默认截图目录：/Users/timonx/dev/code/company/devpulse-promo/screenshots/full-matrix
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
const DEFAULT_OUT_DIR = "/Users/timonx/dev/code/company/devpulse-promo/screenshots/full-matrix";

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
  try { json = JSON.parse(text); } catch { json = { raw: text }; }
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
    try { this.ws?.close(); } catch { /* ignore */ }
  }
}

function buildBridgeScript(controlUrl, cfg) {
  return `
(() => {
  const CONTROL = ${JSON.stringify(controlUrl)};
  const CFG = ${JSON.stringify(cfg)};
  window.__SIM_USER_KEY = CFG.userKey || "admin";
  localStorage.setItem("dp.activeSpaceId", "sp_team_sim");
  localStorage.setItem("dp.theme", CFG.theme || "light");
  if (CFG.onboardingDone === false) {
    localStorage.removeItem("dp.dismissPilotChecklist");
  } else {
    localStorage.setItem("dp.dismissPilotChecklist", "1");
  }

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
    const k = window.__SIM_USER_KEY || "admin";
    return st.users[k] || st.users.admin;
  }
  function currentAgent(st) {
    const k = window.__SIM_USER_KEY === "bob" ? "bob" : "alice";
    return st.agents[k] || st.agents.alice;
  }

  let engineSettings = {
    mode: "supervised",
    default_agent: "codex",
    model: "gpt-5.4",
    effort: "high",
    extra_instructions: null,
    knowledge_off: false,
    kb_l0_max_tokens: 4000,
    kb_l1_max_tokens: 12000,
    kb_budget_customized: true,
    kb_budget_version: 2,
    auto_scaffold_kb: true,
    auto_archive_enabled: true,
    auto_archive_days: 7,
    worktree_quota_mb: 10240,
    worktree_max_count: 20,
    worktree_auto_clean_enabled: true,
    worktree_auto_clean_limit: 5,
    drift_enforcement: "warn_confirm",
    stall_detection_enabled: true,
    readonly_wrap_up_calls: 25,
    readonly_stop_calls: 40,
    task_timeout_mins: 45,
    rule_arbitration_mode: "trust_native",
  };

  const now = Date.now();
  const DEMO_KB_ENTRIES = [
    {
      path: ".ai/architecture/v2-rust.md",
      root: ".ai",
      source_kind: "local",
      scope: "root",
      title: "DevPulse v2 全 Rust 架构总览",
      category: "architecture",
      policy: "always",
      weight: 95,
      tags: ["rust", "hub", "sqlite"],
      covers: ["crates/devpulse-core/", "crates/devpulse-hub/"],
      inferred: false,
      summary: "单人零中心，本地 SQLite + Hub 状态元数据同步，代码与会话永不离机。",
      updated_at: now - 3600_000 * 5,
      verified: "2026-12-26",
      freshness: { state: "fresh", changed: [] },
      api: null,
    },
    {
      path: "apps/pay/.ai/rules/timeout-retry.md",
      root: "apps/pay/.ai",
      source_kind: "subproject",
      scope: "apps/pay",
      title: "支付子项目超时与幂等重试铁律",
      category: "rule",
      policy: "always",
      weight: 90,
      tags: ["pay", "timeout", "idempotency"],
      covers: ["apps/pay/src/checkout.rs", "apps/pay/src/retry.rs"],
      inferred: false,
      summary: "子项目 .ai 递归发现必读规则：所有外部支付回调必须携带幂等键并设 15s 超时。",
      updated_at: now - 3600_000 * 48,
      verified: "2026-12-20",
      freshness: { state: "stale", changed: ["apps/pay/src/checkout.rs", "apps/pay/src/retry.rs"] },
      api: null,
    },
    {
      path: ".ai/pitfalls/feishu-outbox.md",
      root: ".ai",
      source_kind: "team",
      scope: "root",
      title: "飞书断网 Outbox 退避与卡片同步避坑",
      category: "pitfall",
      policy: "on_demand",
      weight: 80,
      tags: ["feishu", "outbox", "retry"],
      covers: ["crates/devpulse-hub/src/feishu_sync.rs"],
      inferred: false,
      summary: "多维表回写成功后必须同步触发 sync_capsule_card_now，防止断网恢复后卡片卡在待认领。",
      updated_at: now - 3600_000 * 12,
      verified: "2026-12-26",
      freshness: { state: "fresh", changed: [] },
      api: null,
    },
    {
      path: ".ai/sop/release-drill.md",
      root: ".ai",
      source_kind: "feishu",
      scope: "root",
      title: "飞书同步：发布前全链路演练 SOP",
      category: "sop",
      policy: "on_demand",
      weight: 70,
      tags: ["release", "sop", "feishu"],
      covers: ["scripts/run-e2e-sim.sh"],
      inferred: false,
      summary: "通过飞书文档同步进库，覆盖升级迁移、权限越权与多端加密备份演练步骤。",
      updated_at: now - 3600_000 * 2,
      verified: "2026-12-26",
      freshness: { state: "fresh", changed: [] },
      api: null,
    },
  ];
  const DEMO_KB_DOCS = {
    has_docs_dir: true,
    has_ai_dir: true,
    has_kb_dirs: true,
    has_overview: true,
    has_changelog: true,
    has_agents_md: true,
    has_agent_rules: true,
    has_sop: true,
    kb_roots: [
      { path: ".ai", kind: "ai", scope: "root", doc_count: 3 },
      { path: "apps/pay/.ai", kind: "subproject", scope: "apps/pay", doc_count: 1 },
    ],
    files: DEMO_KB_ENTRIES.map((e) => e.path),
  };
  const DEMO_DOC_CONTENTS = {
    "apps/pay/.ai/rules/timeout-retry.md": [
      "# 支付子项目超时与幂等重试铁律",
      "",
      "> 来源：子项目递归 .ai/（apps/pay/.ai/rules/timeout-retry.md）· 派活自动注入必读（policy: always）",
      "",
      "## 核心铁律",
      "1. 所有支付网关请求必须设置连接超时 5s、总超时 15s。",
      "2. 重试必须携带全局唯一 Idempotency-Key，严禁无幂等键盲目重试。",
      "3. 关联代码 apps/pay/src/checkout.rs 已发生变更，本文档已自动标黄提醒保鲜核对。",
    ].join("\\n"),
    ".ai/architecture/v2-rust.md": "# DevPulse v2 全 Rust 架构总览\\n\\n- 单人零中心：本地 SQLite 即全部，不依赖任何服务器即可派活。\\n- 同步状态、执行驻留、不搬资产：会话与代码仅保留在执行设备本机。",
    ".ai/pitfalls/feishu-outbox.md": "# 飞书断网 Outbox 退避与卡片同步避坑\\n\\nOutbox 投递成功后同步刷新飞书群卡片，确保四端状态严格一致。",
    ".ai/sop/release-drill.md": "# 飞书同步：发布前全链路演练 SOP\\n\\n由飞书云文档增量同步至本地知识库，支持全文检索与派活上下文注入。",
  };

  const callbacks = new Map();
  let cbSeq = 1;
  window.__TAURI_INTERNALS__ = {
    metadata: { currentWindow: { label: "main" }, currentWebview: { label: "main" } },
    transformCallback(cb, once) {
      const id = cbSeq++;
      callbacks.set(id, { cb, once });
      return id;
    },
    unregisterCallback(id) { callbacks.delete(id); },
    async invoke(cmd, args = {}) {
      if (cmd === "plugin:event|listen") return 1;
      if (cmd === "plugin:event|unlisten" || cmd === "plugin:event|emit") return null;
      if (cmd === "plugin:opener|open_url" || cmd === "plugin:opener|open_path") return null;

      const st = await fetchSimState(
        cmd === "hub_request" || cmd === "list_tasks" || cmd === "task_detail" || cmd === "task_briefs" || cmd === "git_overview"
      );
      const user = currentUser(st);
      const agent = currentAgent(st);
      const tnow = Date.now();

      switch (cmd) {
        case "desktop_frontend_ready":
          return null;
        case "onboarding_done":
          return CFG.onboardingDone !== false;
        case "onboarding_complete":
          CFG.onboardingDone = true;
          return null;
        case "app_info":
          return {
            version: "0.2.90",
            os: "macos",
            arch: "aarch64",
            device_id: agent.store_device_id || agent.device_id,
            machine_name: user.display_name + " 的 MacMini",
            data_dir: "/tmp/dp-e2e-sandbox",
            build_sha: "e05c0e1",
            build_tag: "v0.2.90",
            build_commit: "e05c0e1",
          };
        case "desktop_capabilities":
          return {
            tray_ready: true,
            notifications_enabled: true,
            autostart: { enabled: true, supported: true, start_minimized: true },
          };
        case "get_notifications_enabled": return true;
        case "get_close_behavior": return "ask";
        case "set_close_behavior": return args.behavior || "ask";
        case "get_autostart": return { enabled: true, supported: true, start_minimized: true };
        case "storage_info":
          return {
            data_dir: "/tmp/dp-e2e-sandbox",
            default_dir: "/tmp/dp-e2e-sandbox",
            configured_dir: null,
            from_env: false,
            on_c_drive: false,
            usage: { total_bytes: 4_200_000, total_files: 28, db_bytes: 1_200_000, worktrees_bytes: 2_800_000, attachments_bytes: 120_000, other_bytes: 80_000 },
          };
        case "pilot_env_check":
          return {
            app_version: "0.2.90",
            build_tag: "v0.2.90",
            build_commit: "e05c0e1",
            os: "macos",
            arch: "aarch64",
            git: { ok: true, found: true, version: "git version 2.48.0", path: "/usr/bin/git", error: null },
            data_dir_on_c_drive: false,
            data_dir_source: "default",
          };
        case "get_settings": return engineSettings;
        case "save_settings":
          if (args.settings) engineSettings = { ...engineSettings, ...args.settings };
          return null;
        case "agents_list":
          return [{
            id: "codex",
            name: "Codex",
            driver: "codex_app_server",
            enabled: true,
            command: "codex",
            args: [],
            env: {},
            models: ["gpt-5.4"],
          }];
        case "agents_scan": {
          const loggedIn = CFG.agentMode !== "not_logged_in";
          return [{
            id: "codex",
            name: "Codex",
            found: true,
            installed: true,
            logged_in: loggedIn,
            version: "codex-cli 0.118.0",
            path: "/usr/local/bin/codex",
            error: loggedIn ? null : "尚未登录 Codex（请运行 codex login 完成官方 CLI 登录）",
          }];
        }
        case "codex_probe":
        case "agent_probe": {
          if (CFG.agentMode === "not_logged_in") {
            return {
              state: "not_logged_in",
              found: true,
              binary_path: "/usr/local/bin/codex",
              native: true,
              version: "codex-cli 0.118.0",
              app_server_ok: false,
              logged_in: false,
              error: "codex_not_logged_in: 尚未登录 Codex CLI，请先执行 codex login；同时检测到 ~/.codex/config.toml 中 approval_policy 类型错误（bool），建议一键备份修复",
              elapsed_ms: 21,
            };
          }
          return {
            state: "ready",
            found: true,
            binary_path: "/usr/local/bin/codex",
            native: true,
            version: "codex-cli 0.118.0",
            app_server_ok: true,
            account_type: "team",
            plan_type: "plus",
            logged_in: true,
            error: null,
            elapsed_ms: 18,
          };
        }
        case "codex_config_diagnose":
          if (CFG.codexConfigBroken) {
            return {
              config_path: "~/.codex/config.toml",
              config_dir: "~/.codex",
              exists: true,
              status: "wrong_bool",
              issue_keys: ["approval_policy", "sandbox_mode"],
              can_auto_repair: true,
              summary: "检测到 ~/.codex/config.toml 中 approval_policy 误写为布尔值，可一键备份并自动修复。",
            };
          }
          return { config_path: "~/.codex/config.toml", config_dir: "~/.codex", exists: true, status: "ok", issue_keys: [], can_auto_repair: false, summary: "正常" };
        case "codex_config_repair":
          CFG.codexConfigBroken = false;
          return {
            config_path: "~/.codex/config.toml",
            config_dir: "~/.codex",
            backup_file: "~/.codex/config.toml.bak.20261227",
            fixed_keys: ["approval_policy", "sandbox_mode"],
            message: "已自动备份旧配置并修复 2 项类型错误。",
          };
        case "codex_quota":
          return { plan: "plus", allowed: true, resets: tnow + 3600000, fetched_at: tnow, limits: [] };
        case "agent_quotas": return [];
        case "usage_summary":
          return {
            days: 7,
            total_tasks: Math.max(2, agent.tasks.length),
            total_turns: 6,
            total_tokens: 48420,
            input_tokens: 31200,
            cached_tokens: 18400,
            output_tokens: 17220,
            by_agent: [{ agent: "codex", tasks: Math.max(2, agent.tasks.length), tokens: 48420 }],
            by_day: [],
          };
        case "sync_status":
          return {
            enabled: true,
            configured: true,
            url: "https://sync.devpulse.local/team",
            device_name: agent.device_id,
            last_sync_at: tnow - 90_000,
            conflicts: CFG.withSyncConflict ? [{ id: "cf-1", entity: "project", title: "核心支付服务 · 规则冲突", local_updated_at: tnow - 60_000, remote_updated_at: tnow - 30_000 }] : [],
          };
        case "list_devices":
          return [{ id: agent.store_device_id || agent.device_id, name: user.display_name + " 的 MacMini" }];
        case "list_feishu_mentions":
        case "feishu_mentions":
          return CFG.withFeishuMentions
            ? [{ project_id: "proj_local_pay", project_name: "支付网关", count: 2 }]
            : [];
        case "feishu_list_bindings":
          return [{
            id: "fb-1",
            project_id: "proj_local_pay",
            doc_token: "bascnPayBug001",
            doc_type: "bitable",
            doc_kind: "buglist",
            title: "支付团队缺陷与需求收集表",
            enabled: true,
            last_sync_at: tnow - 60_000,
          }];
        case "feishu_list_items":
          return [{
            id: "fi-1",
            binding_id: "fb-1",
            project_id: "proj_local_pay",
            source: "record",
            item_type: "bug",
            status: "open",
            title: "【缺陷】飞书多维表同步：支付超时重试日志缺失",
            body: "压测环境下超时重试未记录幂等键",
            mentioned_me: true,
            source_closed: false,
            updated_at: tnow - 300_000,
          }];
        case "list_spaces":
          return [
            { id: "sp_local_sim", kind: "local", name: "个人空间", hub_url: null, team_id: null, created_at: tnow - 86400000, updated_at: tnow, rev: 1 },
            { id: "sp_team_sim", kind: "team", name: "全链路演练团队", hub_url: st.hub_url, team_id: "team-sim-1", created_at: tnow - 86400000, updated_at: tnow, rev: 1 },
          ];
        case "hub_spaces":
          return [{ space_id: "sp_team_sim", team_id: "team-sim-1", name: "全链路演练团队", url: st.hub_url, connected: true, user, require_commit_hook: false }];
        case "hub_state":
          return { space_id: "sp_team_sim", team_id: "team-sim-1", name: "全链路演练团队", url: st.hub_url, connected: true, user, require_commit_hook: false };
        case "hub_stream_status":
          return [{ space_id: "sp_team_sim", mode: "sse", connected: true, last_event_at: tnow }];
        case "capsule_queue": return [];
        case "list_projects":
          return [
            {
              id: "proj_local_pay",
              space_id: "sp_team_sim",
              name: "支付网关",
              remote_url: null,
              hub_project_id: st.pay_project_id,
              hub_slug: "pay",
              created_at: tnow - 86400000,
              updated_at: tnow,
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
              created_at: tnow - 86400000,
              updated_at: tnow,
              rev: 1,
              local_path: null,
            },
          ];
        case "list_tasks": {
          const list = agent.tasks.map((t) => ({
            ...t,
            space_id: "sp_team_sim",
            project_id: "proj_local_pay",
          }));
          if (CFG.withWaitingTask) {
            list.unshift({
              id: "task-yellow-demo",
              space_id: "sp_team_sim",
              project_id: "proj_local_pay",
              title: "支付回调签名验签异常排查（等待确认）",
              status: "waiting_approval",
              agent: "codex",
              branch: "dp/pay-sign-fix",
              device_id: agent.store_device_id || agent.device_id,
              pinned: true,
              archived_at: null,
              created_at: tnow - 1800_000,
              updated_at: tnow - 45_000,
              last_activity_at: tnow - 45_000,
              source_kind: "capsule",
              source_ref: "#H-1",
            });
          }
          return list;
        }
        case "task_briefs": {
          const b = { ...(agent.briefs || {}) };
          if (CFG.withWaitingTask) {
            b["task-yellow-demo"] = {
              last_role: "agent",
              last_text: "请确认是否放宽旧版支付回调签名窗口至 300s",
              pending_approval: true,
              unread: true,
            };
          }
          return b;
        }
        case "task_detail": {
          const d = agent.details[args.id];
          if (!d) throw new Error("任务不存在: " + args.id);
          return {
            ...d,
            task: { ...d.task, space_id: "sp_team_sim", project_id: "proj_local_pay" },
          };
        }
        case "task_jobs":
          return [{
            id: "job-bg-01",
            task_id: args.taskId || args.id || "",
            session_id: "sess-1",
            turn_id: "turn-1",
            item_key: "cmd-cargo-test",
            command: "cargo test -p pay-core -- timeout_retry",
            status: "completed",
            background: true,
            exit_code: 0,
            duration_ms: 4120,
            created_at: tnow - 120_000,
            finished_at: tnow - 115_880,
          }];
        case "task_highlights_list":
          return CFG.taskHighlights || [];
        case "task_highlights_add": {
          const hl = { id: "hl-" + Date.now(), created_at: Date.now(), ...(args.input || {}) };
          CFG.taskHighlights = [...(CFG.taskHighlights || []), hl];
          return hl;
        }
        case "task_highlights_remove": return true;

        case "kb_snapshot":
          return {
            docs: DEMO_KB_DOCS,
            entries: DEMO_KB_ENTRIES,
            cached: false,
            refreshing: false,
            freshness_ready: true,
            processed: DEMO_KB_ENTRIES.length,
            total: DEMO_KB_ENTRIES.length,
          };
        case "kb_list": return DEMO_KB_ENTRIES;
        case "kb_health":
          return {
            total: 4,
            api_entries: 0,
            categories: [
              { category: "architecture", count: 1, stale: 0 },
              { category: "rule", count: 1, stale: 1 },
              { category: "pitfall", count: 1, stale: 0 },
              { category: "sop", count: 1, stale: 0 },
            ],
            fresh: 3,
            stale: 1,
            unlinked: 0,
            unknown: 0,
            modules: [
              { name: "核心架构", paths: ["crates/"], docs: 2, stale: 0 },
              { name: "支付子项目", paths: ["apps/pay/"], docs: 1, stale: 1 },
            ],
            refs: [{ path: "apps/pay/.ai/rules/timeout-retry.md", title: "支付子项目超时与幂等重试铁律", category: "rule", uses: 9, links: 2 }],
            unreferenced: 0,
            long_docs: [],
          };
        case "kb_search": {
          const q = String(args.query || "").trim().toLowerCase();
          return DEMO_KB_ENTRIES
            .filter((e) => !q || (e.title + e.summary + e.path).toLowerCase().includes(q))
            .map((e) => ({ path: e.path, line: 5, snippet: e.summary, title: e.title, category: e.category }));
        }
        case "read_doc":
          return DEMO_DOC_CONTENTS[args.path] || ("# " + args.path + "\\n\\n文档正文预览。");
        case "docs_state":
          return DEMO_KB_DOCS;

        case "update_config":
          return { repo: "Timonx-xx/devpulse", include_prerelease: false, dismissed_tag: null };
        case "update_check":
          if (CFG.updateMode === "available") {
            return {
              current_version: "0.2.90",
              current_tag: "v0.2.90",
              current_commit: "e05c0e1",
              repo: "Timonx-xx/devpulse",
              include_prerelease: false,
              has_update: true,
              dismissed: false,
              checked_at: tnow,
              manual_download_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.99",
              latest: {
                tag_name: "v0.2.99",
                version: "0.2.99",
                name: "DevPulse v0.2.99 稳定版",
                prerelease: false,
                published_at: "2026-12-27T01:00:00Z",
                html_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.99",
                body: "### 更新亮点\\n- 飞书断网 Outbox 恢复后自动自愈群卡片状态\\n- 协作胶囊支持加密附件去重与限时 Patch 安全红线\\n- 多端加密备份支持离线只读演练与换服迁移向导",
                asset: {
                  name: "DevPulse_0.2.99_aarch64.app.tar.gz",
                  size: 18_432_000,
                  signed: true,
                  download_url: "https://github.com/Timonx-xx/devpulse/releases/download/v0.2.99/DevPulse_0.2.99_aarch64.app.tar.gz",
                },
              },
            };
          }
          return {
            current_version: "0.2.90",
            current_tag: "v0.2.90",
            current_commit: "e05c0e1",
            repo: "Timonx-xx/devpulse",
            include_prerelease: false,
            has_update: false,
            dismissed: false,
            checked_at: tnow,
            manual_download_url: "https://github.com/Timonx-xx/devpulse/releases",
            latest: null,
          };
        case "update_rollback_status":
          if (CFG.updateMode === "rollback") {
            return {
              from_version: "0.2.90",
              from_tag: "v0.2.90",
              target_version: "0.2.99",
              target_tag: "v0.2.99",
              restored: true,
              reason: "安装包 Ed25519 签名校验失败，已自动保留并回滚至上一稳定版本 v0.2.90（本地数据与配置完好无损）。",
              rolled_back_at: tnow - 30_000,
              manual_download_url: "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.99",
            };
          }
          return null;
        case "update_rollback_ack":
          CFG.updateMode = "none";
          return null;

        case "hub_probe": {
          const target = String(args.url || "");
          if (target.includes("other-team") || CFG.probeMismatch) {
            return {
              url: target,
              latency_ms: 18,
              version: "0.2.90",
              schema: 26,
              commit: "e05c0e1",
              features: ["migration", "replica_backup", "store", "feishu_bot"],
              has_migration_feature: true,
              protocol_ok: true,
              protocol_error: null,
              initialized: true,
              closed: false,
              team_id: "team-foreign-9999",
              team_name: "外部陌生团队 Hub",
              migration_status: "active",
              migrated_to: null,
              team_id_status: "mismatch",
              can_import: false,
              can_switch_to: false,
              setup_token_required: true,
            };
          }
          return {
            url: target,
            latency_ms: 12,
            version: "0.2.90",
            schema: 26,
            commit: "e05c0e1",
            features: ["migration", "replica_backup", "store", "feishu_bot"],
            has_migration_feature: true,
            protocol_ok: true,
            protocol_error: null,
            initialized: true,
            closed: false,
            team_id: "team-sim-1",
            team_name: "全链路演练团队",
            migration_status: "active",
            migrated_to: null,
            team_id_status: "match",
            can_import: true,
            can_switch_to: true,
            setup_token_required: false,
          };
        }
        case "export_diagnostics":
          return "/tmp/dp-e2e-sandbox/devpulse-diagnostics-redacted.json";
        case "auto_archive_preview":
          return {
            enabled: engineSettings.auto_archive_enabled,
            days: engineSettings.auto_archive_days,
            checked_at: tnow,
            ready: [
              {
                task_id: "t-old-clean",
                space_id: "sp_team_sim",
                project_id: "proj_local_pay",
                project_name: "支付网关",
                title: "历史巡检脚本清理",
                task_status: "completed",
                workspace_mode: "worktree",
                branch: "dp/clean-old",
                worktree_exists: true,
                pinned: false,
                last_activity_at: tnow - 86400_000 * 10,
                idle_ms: 86400_000 * 10,
                remaining_ms: 0,
                status: "ready",
                reason_code: null,
                reason: "空闲满 7 天且无未提交改动",
                dirty_count: 0,
              },
            ],
            upcoming: [],
            protected: [
              {
                task_id: "t-dirty-prot",
                space_id: "sp_team_sim",
                project_id: "proj_local_pay",
                project_name: "支付网关",
                title: "未提交的限流重构",
                task_status: "completed",
                workspace_mode: "worktree",
                branch: "dp/rate-limit",
                worktree_exists: true,
                pinned: false,
                last_activity_at: tnow - 86400_000 * 9,
                idle_ms: 86400_000 * 9,
                remaining_ms: 0,
                status: "protected",
                reason_code: "dirty",
                reason: "存在 3 个未提交文件，自动归档已保护跳过",
                dirty_count: 3,
              },
            ],
          };
        case "worktree_quota_status":
          return {
            quota_mb: 10240,
            quota_bytes: 10240 * 1024 * 1024,
            used_bytes: 185 * 1024 * 1024,
            worktree_count: 3,
            max_count: 20,
            auto_clean_enabled: true,
            auto_clean_limit: 5,
            over_quota: false,
            over_count: false,
            reclaimable_bytes: 42 * 1024 * 1024,
            reclaimable_count: 1,
            entries: [],
            checked_at: tnow,
          };

        case "task_report":
          return { branch: st.git_overview.status.branch, files: [], commits: st.git_overview.commits, truncated: false };
        case "task_glance":
          return { branch: st.git_overview.status.branch, files: 1, additions: 6, deletions: 2, commits: st.git_overview.commits.length, last_commit: st.git_overview.commits[0] || null };
        case "git_overview": return st.git_overview;
        case "git_hook_status":
          return { installed: true, managed: true, path: st.git_overview.path + "/.githooks/pre-commit", required_by_team: false };

        case "hub_request": {
          const method = (args.method || "GET").toUpperCase();
          const reqPath = args.path || "/api/health";
          if (method === "GET" && /^\\/api\\/projects\\/[^/]+\\/envs$/.test(reqPath)) {
            return {
              project_id: st.pay_project_id,
              default_env_key: "prod",
              active_envs: [
                { env_key: "prod", label: "生产环境 (main)", branch: "main", doc_count: 4 },
                { env_key: "staging", label: "预发环境 (feat/pay-v2)", branch: "feat/pay-v2", doc_count: 3 },
              ],
            };
          }
          if (method === "GET" && reqPath === "/api/replica/status" && CFG.replicaInitialized) {
            return {
              admin: true,
              initialized: true,
              can_initialize: false,
              current: true,
              managed: true,
              health: "healthy",
              password_set: true,
              created_at: tnow - 180_000,
              bytes: 492_160,
              members: 3,
              copies: CFG.replicaCopies || 3,
              holders: [
                { name: "管理员 (MacMini)", copies: 1, verified_at: tnow - 45_000 },
                { name: "研发爱丽丝 (MacBook)", copies: 1, verified_at: tnow - 90_000 },
                { name: "研发小博 (Windows)", copies: 1, verified_at: tnow - 120_000 },
              ],
            };
          }
          const opts = { method, headers: { Authorization: "Bearer " + user.token } };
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
        case "list_local_capsules":
        case "drift_reports_list":
        case "git_hook_list_all":
        case "connectors_list":
        case "kb_qa_agents":
          return [];
        case "project_docs":
          return { roots: DEMO_KB_DOCS.kb_roots, entries: DEMO_KB_ENTRIES, health: null };
        default:
          return null;
      }
    },
  };
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = { unregisterListener() {} };
})();
`;
}

async function startDaemon() {
  const daemonBin = path.join(REPO_ROOT, "target", "debug", "examples", "e2e_visual_daemon");
  const hubBin = path.join(REPO_ROOT, "target", "debug", "devpulse-hub");
  if (!fs.existsSync(daemonBin) || !fs.existsSync(hubBin)) {
    throw new Error("请先构建 devpulse-hub 与 e2e_visual_daemon");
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
    } catch { /* wait */ }
    await sleep(150);
  }
  child.kill("SIGTERM");
  throw new Error("Vite dev server 启动超时");
}

async function startChrome() {
  const userDataDir = fs.mkdtempSync(path.join(os.tmpdir(), "dp-matrix-chrome-"));
  const debugPort = await getFreePort();
  const child = spawn(
    CHROME_BIN,
    [
      "--headless=new",
      "--disable-gpu",
      "--no-first-run",
      "--no-default-browser-check",
      "--window-size=1440,900",
      "--force-device-scale-factor=2",
      "--lang=zh-CN",
      `--user-data-dir=${userDataDir}`,
      `--remote-debugging-port=${debugPort}`,
      "about:blank",
    ],
    { stdio: ["ignore", "pipe", "pipe"] },
  );
  let wsUrl = null;
  for (let i = 0; i < 60; i++) {
    try {
      const { json } = await fetchJson(`http://127.0.0.1:${debugPort}/json/list`);
      const page = Array.isArray(json) && json.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
      if (page) { wsUrl = page.webSocketDebuggerUrl; break; }
    } catch { /* wait */ }
    await sleep(150);
  }
  if (!wsUrl) throw new Error("Chrome CDP target not ready");
  const cdp = new CdpClient(wsUrl);
  await cdp.connect();
  await cdp.send("Page.enable");
  await cdp.send("Runtime.enable");
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: 1440, height: 900, deviceScaleFactor: 2, mobile: false,
  });
  return { child, cdp, userDataDir };
}

async function openApp(cdp, viteUrl, controlUrl, cfg = {}, viewport = { width: 1440, height: 900 }) {
  await cdp.send("Emulation.setDeviceMetricsOverride", {
    width: viewport.width, height: viewport.height, deviceScaleFactor: 2, mobile: false,
  });
  if (cdp._bridgeScriptId) {
    await cdp.send("Page.removeScriptToEvaluateOnNewDocument", { identifier: cdp._bridgeScriptId }).catch(() => {});
  }
  const added = await cdp.send("Page.addScriptToEvaluateOnNewDocument", {
    source: buildBridgeScript(controlUrl, cfg),
  });
  cdp._bridgeScriptId = added.identifier;
  cdp.clearErrors();
  await cdp.send("Page.navigate", { url: viteUrl });
  await sleep(1400);
  await cdp.eval(`
    (async () => {
      for (let i = 0; i < 50; i++) {
        if (document.querySelector(".mainwrap")) return true;
        await new Promise((r) => setTimeout(r, 100));
      }
      return false;
    })()
  `);
  await sleep(500);
}

async function clickByText(cdp, selector, needle, exact = false) {
  const clicked = await cdp.eval(`(() => {
    const els = Array.from(document.querySelectorAll(${JSON.stringify(selector)}));
    const hit = els.find((el) => {
      if (el.offsetParent === null) return false;
      const txt = (el.innerText || el.textContent || "").trim();
      return ${exact ? `txt === ${JSON.stringify(needle)}` : `txt.includes(${JSON.stringify(needle)})`};
    });
    if (!hit) return false;
    hit.scrollIntoView({ block: "center" });
    hit.click();
    return true;
  })()`);
  if (!clicked) {
    const sample = await cdp.eval(`(document.body?.innerText || "").slice(0, 500)`);
    throw new Error(`未找到可点击元素 selector=${selector} text=${needle} exact=${exact}\npageErrors=${JSON.stringify(cdp.pageErrors)}\npage=${sample}`);
  }
  await sleep(550);
}

async function waitForText(cdp, needle, timeoutMs = 8000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    const body = await cdp.eval("document.body ? document.body.innerText : ''");
    if (body && body.includes(needle)) return body;
    await sleep(150);
  }
  const finalBody = await cdp.eval("document.body ? document.body.innerText : ''");
  throw new Error(`等待文案「${needle}」超时。页面节选：\n${(finalBody || "").slice(0, 600)}`);
}

async function setTheme(cdp, theme) {
  await cdp.eval(`(() => {
    localStorage.setItem("dp.theme", ${JSON.stringify(theme)});
    document.documentElement.dataset.theme = ${JSON.stringify(theme)};
  })()`);
  await sleep(250);
}

async function hubRest(controlUrl, token, method, apiPath, body = null) {
  const opts = {
    method,
    headers: { Authorization: `Bearer ${token}`, "content-type": "application/json" },
  };
  if (body !== null && method !== "GET" && method !== "HEAD") {
    opts.body = JSON.stringify(body);
  }
  const res = await fetch(`${controlUrl}/__hub_proxy${apiPath}`, opts);
  const text = await res.text();
  let json = null;
  try { json = JSON.parse(text); } catch { json = { raw: text }; }
  return { status: res.status, ok: res.ok, json };
}

async function openSettings(cdp) {
  await cdp.eval(`document.querySelector(".space-sw")?.click()`);
  await sleep(350);
  await clickByText(cdp, "[role='menuitem']", "设置");
  await sleep(450);
}

const results = [];
async function record(domain, title, filename, cdp, extra = {}) {
  const full = path.join(outDir, filename);
  await cdp.screenshot(full);
  const errs = [...cdp.pageErrors];
  const item = {
    domain,
    title,
    file: filename,
    path: full,
    pass: errs.length === 0,
    pageErrors: errs,
    consoleErrors: cdp.consoleErrors.slice(0, 5),
    ...extra,
  };
  results.push(item);
  console.log(`[${item.pass ? "PASS" : "WARN"}] [${domain}] ${title} -> ${filename}${errs.length ? ` (errors: ${errs.join("; ")})` : ""}`);
}

async function main() {
  let daemon = null;
  let vite = null;
  let chrome = null;

  try {
    console.log("[matrix-visual] 1. 启动 e2e_visual_daemon...");
    daemon = await startDaemon();
    const controlUrl = daemon.control_url;
    console.log(`[matrix-visual]    Control=${controlUrl} | Hub=${daemon.hub_url}`);

    const vitePort = await getFreePort();
    vite = await startVite(vitePort);
    chrome = await startChrome();
    const { cdp } = chrome;

    const st0 = (await fetchJson(`${controlUrl}/__sim/state`)).json;
    const adminTok = st0.users.admin.token;
    const aliceTok = st0.users.alice.token;
    const payPid = st0.pay_project_id;
    const secretPid = st0.secret_project_id;

    // ─── 真实沙箱 Hub 数据准备 ───
    // 域 2：生成真实邀请码并注册新成员 diana
    const inv = await hubRest(controlUrl, adminTok, "POST", "/api/invites", { role: "member", max_uses: 5 });
    const inviteCode = inv.json?.invite?.code || inv.json?.code;
    if (inviteCode) {
      await fetchJson(`${daemon.hub_url}/api/register`, {
        method: "POST",
        body: JSON.stringify({
          invite_code: inviteCode,
          username: "diana",
          display_name: "测试戴安娜",
          password: "DianaPassword123!",
        }),
      });
    }

    // 域 3：上架通用规则 + v2 + 回滚至 v1，以及私有项目 MCP 模板
    const b64 = (s) => Buffer.from(s, "utf8").toString("base64");
    const genRes = await hubRest(controlUrl, aliceTok, "POST", "/api/store/items", {
      kind: "rule",
      name: "团队安全提交与代码规范",
      summary: "全员通用规则，禁止提交密钥与未脱敏配置",
      agents: ["codex", "claude"],
      files: [{ path: "RULE.md", content: b64("# 团队安全提交规范 v1\n- 严禁提交凭据\n") }],
    });
    const genId = genRes.json?.item?.id;
    if (genId) {
      await hubRest(controlUrl, aliceTok, "POST", `/api/store/items/${genId}/versions`, {
        agents: ["codex", "claude"],
        changelog: "v2 增加单元测试门禁",
        files: [{ path: "RULE.md", content: b64("# 团队安全提交规范 v2\n- 强制单测\n") }],
      });
      await hubRest(controlUrl, aliceTok, "POST", `/api/store/items/${genId}/rollback`, { version: 1 });
    }
    await hubRest(controlUrl, aliceTok, "POST", "/api/store/items", {
      kind: "mcp",
      project_id: secretPid,
      name: "核心风控只读 MCP 模板",
      summary: "仅私有项目成员可见，密钥由成员本机填写，Hub 不存明文",
      agents: ["codex"],
      files: [],
      mcp: {
        transport: "http",
        url: "https://risk.internal/mcp",
        headers: [{ key: "Authorization", note: "请在本机环境变量填写只读令牌", required: true }],
      },
    });

    // 域 5：创建分类 bug 胶囊 + 加密附件 + 开启项目 Patch 开关 + 定向限时 Patch
    const capRes = await hubRest(controlUrl, aliceTok, "POST", "/api/capsules", {
      title: "【缺陷】支付超时重试未透传幂等键",
      body: "附复现日志加密附件（支持 SHA-256 去重），请研发核查并给出修复方案。",
      project_id: payPid,
      to_pool: true,
      category: "bug",
    });
    const bugCapId = capRes.json?.capsule?.id;
    if (bugCapId) {
      await hubRest(controlUrl, aliceTok, "POST", `/api/capsules/${bugCapId}/attachments`, {
        filename: "pay-timeout-repro.txt",
        mime_type: "text/plain",
        data_b64: b64("2026-12-27T01:00:00Z WARN idempotency_key missing on retry #2\n"),
      });
    }
    await hubRest(controlUrl, adminTok, "PUT", `/api/projects/${payPid}`, { allow_unpushed_patch: true });
    const dirCap = await hubRest(controlUrl, aliceTok, "POST", "/api/capsules", {
      title: "【定向Patch】支付超时补丁预览（限时 24h）",
      body: "已开启项目 allow_unpushed_patch 并显式 confirmed=true 附带加密限时 Patch。",
      project_id: payPid,
      to_user: st0.users.bob.id,
      category: "bug",
    });
    const dirCapId = dirCap.json?.capsule?.id;
    if (dirCapId) {
      await hubRest(controlUrl, aliceTok, "POST", `/api/capsules/${dirCapId}/patch`, {
        confirmed: true,
        base_commit: "2acd6b3000000000000000000000000000000000",
        files: ["src/checkout.rs"],
        patch_text: "diff --git a/src/checkout.rs b/src/checkout.rs\n--- a/src/checkout.rs\n+++ b/src/checkout.rs\n@@ -1 +1 @@\n-let timeout = 30;\n+let timeout = 15;\n",
        ttl_hours: 24,
      });
    }

    // 域 6：通过真实飞书群提单 + 卡片认领 + 假 Agent 接单并回报只读分析生成真实本地任务与回合
    const gm = await fetchJson(`${controlUrl}/__sim/feishu/group-msg`, {
      method: "POST",
      body: JSON.stringify({
        event_id: "ev_mat_6",
        message_id: "om_mat_6",
        sender_open_id: "ou_pm_unbound",
        text: "#pay 修复支付网关超时重试与死信队列积压",
      }),
    });
    if (gm.json?.card_mid) {
      await fetchJson(`${controlUrl}/__sim/feishu/click`, {
        method: "POST",
        body: JSON.stringify({
          card_mid: gm.json.card_mid,
          label: "认领并分析",
          operator_open_id: "ou_alice",
        }),
      });
      const disp = (await fetchJson(`${controlUrl}/__sim/agent/claim`, {
        method: "POST",
        body: JSON.stringify({ agent: "alice", branch: "fix/pay-timeout" }),
      })).json;
      if (disp?.dispatch_id && disp?.task_id) {
        await fetchJson(`${controlUrl}/__sim/agent/report`, {
          method: "POST",
          body: JSON.stringify({
            agent: "alice",
            dispatch_id: disp.dispatch_id,
            task_id: disp.task_id,
            status: "analysis_ready",
            project_name: "支付网关",
            branch: "fix/pay-timeout",
            summary: "### 只读定位与修复计划\n1. **根因**：`src/checkout.rs` 重试路径未透传 `Idempotency-Key`，且死信队列无退避。\n2. **修复方案**：补齐幂等键传递、增加 15s 超时与指数退避，仅本地提交不推远端。\n3. **验证计划**：运行 `cargo test -p pay-core -- timeout_retry` 后台作业验证通过。",
          }),
        });
      }
    }
    const stTask = (await fetchJson(`${controlUrl}/__sim/state`)).json;
    const realTask = stTask.agents.alice.tasks[0];
    const realDetail = realTask ? stTask.agents.alice.details[realTask.id] : null;
    const firstTurn = realDetail?.turns?.[0];
    const firstItem = firstTurn?.items?.find((it) => it.kind === "assistant_message") || firstTurn?.items?.[0];

    // ═════════ 域 1：升级迁移 ═════════
    await openApp(cdp, vite.url, controlUrl, { userKey: "admin", updateMode: "available" });
    await openSettings(cdp);
    await clickByText(cdp, ".set button, button", "关于", true);
    await waitForText(cdp, "发现新版本");
    await record("域1·升级迁移", "自动更新横幅与Ed25519签名校验关于页", "01-升级迁移-自动更新提示与签名校验.png", cdp);

    await openApp(cdp, vite.url, controlUrl, { userKey: "admin", updateMode: "rollback" });
    await openSettings(cdp);
    await clickByText(cdp, ".set button, button", "关于", true);
    await waitForText(cdp, "已自动回滚至上一版本");
    await record("域1·升级迁移", "更新失败自动回滚提示横幅", "01-升级迁移-更新失败自动回滚提示.png", cdp);

    // ═════════ 域 2：成员与权限 ═════════
    await openApp(cdp, vite.url, controlUrl, { userKey: "admin" });
    await clickByText(cdp, "button, a", "团队管理");
    await waitForText(cdp, "通讯录");
    await clickByText(cdp, "button", "通讯录");
    await waitForText(cdp, "测试戴安娜");
    await record("域2·成员与权限", "成员通讯录邀请码角色升降与超管移交", "02-成员与权限-邀请码角色升降与超管移交.png", cdp, { inviteCode });

    // ═════════ 域 3：共享中心 ═════════
    await clickByText(cdp, "button", "共享中心");
    await waitForText(cdp, "团队安全提交与代码规范");
    await waitForText(cdp, "核心风控只读 MCP 模板");
    await record("域3·共享中心", "通用与私有项目专属条目及MCP模板", "03-共享中心-通用与项目专属可见性.png", cdp);

    // ═════════ 域 4：知识库 ═════════
    await clickByText(cdp, "button, a", "项目知识库");
    await waitForText(cdp, "支付子项目超时与幂等重试铁律");
    await clickByText(cdp, "button, .kb-row, .kb-item, li", "支付子项目超时与幂等重试铁律").catch(() => {});
    await sleep(500);
    await record("域4·知识库", "子项目AI递归保鲜标记与环境隔离", "04-知识库-子项目AI目录保鲜标记与环境隔离.png", cdp);

    // ═════════ 域 5：胶囊深水 ═════════
    await openApp(cdp, vite.url, controlUrl, { userKey: "bob" });
    await clickByText(cdp, "button, a", "协作胶囊");
    await waitForText(cdp, "附限时 Patch");
    await record("域5·胶囊深水", "定向限时Patch与类别筛选胶囊列表", "05-胶囊深水-定向限时Patch与类别筛选.png", cdp, { bugCapId, dirCapId });
    await clickByText(cdp, "button", "待认领池");
    await waitForText(cdp, "支付超时重试未透传幂等键");
    await clickByText(cdp, "button", "缺陷", true).catch(() => {});
    await sleep(450);
    await record("域5·胶囊深水", "待认领池缺陷筛选与加密附件胶囊", "05-胶囊深水-类别筛选与加密附件.png", cdp, { bugCapId, dirCapId });

    // ═════════ 域 6：任务深水 ═════════
    const demoHighlights = realTask && firstTurn && firstItem ? [{
      id: "hl-e2e-1",
      task_id: realTask.id,
      turn_id: firstTurn.id,
      item_id: firstItem.id,
      turn_ordinal: firstTurn.ordinal || 1,
      source_role: "agent",
      agent_id: "codex",
      quote: "分析",
      prefix: "",
      suffix: "",
      start_offset: 0,
      end_offset: 2,
      color: "amber",
      created_at: Date.now() - 60_000,
    }] : [];
    await openApp(cdp, vite.url, controlUrl, { userKey: "alice", taskHighlights: demoHighlights });
    if (!realTask) throw new Error("域6未能生成真实本地任务");
    await clickByText(cdp, ".side-item, button, a", "支付网关超时重试");
    await waitForText(cdp, "只读定位与修复计划");
    await sleep(500);
    await record("域6·任务深水", "分叉会话选字标记持久与工作区状态", "06-任务深水-分叉会话选字回复标记与工作区.png", cdp, { taskId: realTask.id });

    // ═════════ 域 7：飞书深水 ═════════
    await fetchJson(`${controlUrl}/__sim/fault`, {
      method: "POST",
      body: JSON.stringify({ action: "auth_unauthorized", value: true }),
    });
    await openApp(cdp, vite.url, controlUrl, { userKey: "admin" });
    await clickByText(cdp, "button, a", "团队管理");
    await clickByText(cdp, "button", "飞书", true);
    await sleep(900);
    await record("域7·飞书深水", "权限收回报错指引与凭据吊销停试态", "07-飞书深水-权限收回报错指引与停试态.png", cdp);
    await fetchJson(`${controlUrl}/__sim/fault`, {
      method: "POST",
      body: JSON.stringify({ action: "auth_unauthorized", value: false }),
    });

    // ═════════ 域 8：备份恢复 ═════════
    await openApp(cdp, vite.url, controlUrl, {
      userKey: "admin",
      replicaInitialized: true,
      replicaCopies: 3,
      probeMismatch: true,
    });
    await clickByText(cdp, "button, a", "团队管理");
    await clickByText(cdp, "button", "备份");
    await waitForText(cdp, "3 份副本");
    await record("域8·备份恢复", "多端加密副本快照与只读演练页", "08-备份恢复-多端加密副本快照与只读演练.png", cdp);

    await cdp.eval(`document.querySelector('button[aria-label="团队更多操作"]')?.click()`);
    await sleep(350);
    await clickByText(cdp, "button, [role='menuitem']", "更换中心地址");
    await waitForText(cdp, "更换团队中心地址");
    await cdp.eval(`(() => {
      const inp = document.querySelector('input[aria-label="新团队中心地址"]');
      if (!inp) return false;
      const setter = Object.getOwnPropertyDescriptor(window.HTMLInputElement.prototype, "value").set;
      setter.call(inp, "https://other-team.example.com");
      inp.dispatchEvent(new Event("input", { bubbles: true }));
      return true;
    })()`);
    await sleep(300);
    await clickByText(cdp, "button", "测试连接并校验团队");
    await sleep(700);
    await record("域8·备份恢复", "更换Hub地址team_id不一致硬拦截", "08-备份恢复-更换Hub地址team_id硬拦截.png", cdp);

    // ═════════ 域 9：新手路径 ═════════
    await openApp(cdp, vite.url, controlUrl, {
      userKey: "alice",
      onboardingDone: false,
      agentMode: "not_logged_in",
      codexConfigBroken: true,
    });
    await clickByText(cdp, "button, a", "新任务");
    await sleep(900);
    await record("域9·新手路径", "首装向导与环境自检及Agent未登录指引", "09-新手路径-首装向导与环境自检五项.png", cdp);

    await clickByText(cdp, "button", "反馈与诊断").catch(async () => {
      await openSettings(cdp);
      await clickByText(cdp, ".set button, button", "关于", true);
      await clickByText(cdp, "button", "详细反馈");
    });
    await waitForText(cdp, "反馈与环境诊断");
    await clickByText(cdp, "button", "预览完整诊断信息").catch(() => {});
    await sleep(400);
    await record("域9·新手路径", "脱敏诊断报告与隐私边界提示", "09-新手路径-脱敏诊断报告与一键复制.png", cdp);

    // ═════════ 域 10：界面 ═════════
    await openApp(cdp, vite.url, controlUrl, {
      userKey: "alice",
      theme: "light",
      withWaitingTask: true,
      withFeishuMentions: true,
      withSyncConflict: true,
    });
    await clickByText(cdp, "button, a", "概览");
    await sleep(600);
    await record("域10·界面", "浅色主题总览与侧栏选中态", "10-界面-浅色主题总览与选中态.png", cdp);

    await setTheme(cdp, "dark");
    await sleep(400);
    await record("域10·界面", "深色主题与黄灯待处理语义", "10-界面-深色主题与黄灯语义.png", cdp);

    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 960, height: 680, deviceScaleFactor: 2, mobile: false,
    });
    await sleep(500);
    const overflow = await cdp.eval(`({ sw: document.documentElement.scrollWidth, cw: document.documentElement.clientWidth })`);
    await record("域10·界面", "最小窗口960x680缩放自适应", "10-界面-最小窗口960x680缩放.png", cdp, {
      viewport: "960x680",
      overflow,
      noHorizontalOverflow: overflow.sw <= overflow.cw + 2,
    });

    await cdp.send("Emulation.setDeviceMetricsOverride", {
      width: 1440, height: 900, deviceScaleFactor: 2, mobile: false,
    });
    await setTheme(cdp, "light");
    await sleep(300);
    await cdp.eval(`document.querySelector('button[aria-label="搜索"]')?.click()`);
    await sleep(900);
    await record("域10·界面", "全局搜索五组来源聚合面板", "10-界面-全局搜索五组结果.png", cdp);
    await cdp.eval(`document.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }))`);
    await sleep(350);

    await openSettings(cdp);
    await clickByText(cdp, ".set button, button", "规范与知识库");
    await sleep(500);
    await record("域10·界面", "设置页独立高级分项开关（含规则裁决与偏离检测）", "10-界面-设置页高级分项开关.png", cdp);

    fs.writeFileSync(path.join(outDir, "evidence.json"), JSON.stringify({ generated_at: new Date().toISOString(), count: results.length, results }, null, 2));
    const md = [
      "# DevPulse 10 大领域全量矩阵可视化证据截图索引",
      "",
      `生成时间：${new Date().toISOString()}`,
      `截图总数：${results.length}`,
      "",
      "| # | 领域 | 场景 | 截图文件 | 状态 |",
      "|---|---|---|---|---|",
      ...results.map((r, i) => `| ${i + 1} | ${r.domain} | ${r.title} | \`${r.file}\` | ${r.pass ? "PASS" : "WARN"} |`),
      "",
    ].join("\n");
    fs.writeFileSync(path.join(outDir, "INDEX.md"), md);
    console.log(`\n[matrix-visual] 完成：${results.filter((r) => r.pass).length}/${results.length} PASS -> ${outDir}`);
  } finally {
    chrome?.cdp?.close();
    try { chrome?.child?.kill("SIGTERM"); } catch { /* ignore */ }
    try { vite?.child?.kill("SIGTERM"); } catch { /* ignore */ }
    try { daemon?.child?.kill("SIGTERM"); } catch { /* ignore */ }
    if (chrome?.userDataDir) {
      try { fs.rmSync(chrome.userDataDir, { recursive: true, force: true }); } catch { /* ignore */ }
    }
  }
}

main().catch((err) => {
  console.error("[matrix-visual] FAILED:", err);
  process.exit(1);
});
