// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { KnowledgeManifest, PluginListResponse, PluginView } from "../src/api";
import { KbContextBill } from "../src/components/KbContextBill";
import { PluginsSection } from "../src/pages/PluginsSection";

const mocks = vi.hoisted(() => ({
  pluginsList: vi.fn(),
  pluginsSetDevMode: vi.fn(),
  pluginsConfirmPermissions: vi.fn(),
  pluginsSetEnabled: vi.fn(),
  pluginsSaveSettings: vi.fn(),
  pluginsRemove: vi.fn(),
  pluginsSyncKb: vi.fn(),
  pluginsReloadDev: vi.fn(),
  confirmDialog: vi.fn(),
  toast: vi.fn(),
  toastError: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(async () => null),
}));

vi.mock("../src/api", () => ({
  api: {
    pluginsList: mocks.pluginsList,
    pluginsSetDevMode: mocks.pluginsSetDevMode,
    pluginsConfirmPermissions: mocks.pluginsConfirmPermissions,
    pluginsSetEnabled: mocks.pluginsSetEnabled,
    pluginsSaveSettings: mocks.pluginsSaveSettings,
    pluginsRemove: mocks.pluginsRemove,
    pluginsSyncKb: mocks.pluginsSyncKb,
    pluginsReloadDev: mocks.pluginsReloadDev,
    kbList: vi.fn(async () => []),
  },
  timeAgo: () => "刚刚",
  errText: String,
}));

vi.mock("../src/store", () => {
  const state = {
    projects: [
      {
        id: "proj-1",
        name: "支付网关",
        local_path: "/tmp/pay",
        remote_url: null,
        space_id: "personal",
        created_at: 1,
        updated_at: 1,
      },
    ],
  };
  return {
    useStore: (sel: (s: typeof state) => unknown) => sel(state),
    getState: () => state,
    actions: { go: vi.fn() },
    toast: mocks.toast,
    toastError: mocks.toastError,
  };
});

vi.mock("../src/components/Modals", () => ({
  confirmDialog: mocks.confirmDialog,
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mocks.confirmDialog.mockResolvedValue(true);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

const makePlugin = (overrides: Partial<PluginView> = {}): PluginView => ({
  slug: "dingtalk-bot",
  name: "钉钉群机器人",
  version: "0.2.0",
  plugin_api_version: "1.0",
  api_compatible: true,
  summary: "钉钉 Webhook 入站提单与脱敏回卡",
  author: "Acme Team",
  author_pubkey: "MCowBQYDK2VwAyEA1234567890abcdef",
  digest: "sha256:0123456789abcdef0123456789abcdef",
  source_kind: "mpkg",
  source_ref: "dingtalk-bot.mpkg",
  hub_space_id: null,
  hub_item_id: null,
  hub_version: null,
  enabled: true,
  running: true,
  disabled_reason: null,
  security_flagged: false,
  crash_count: 0,
  last_error: null,
  stderr_tail: null,
  capabilities: ["channel-provider", "kb-source"],
  manifest: {
    slug: "dingtalk-bot",
    name: "钉钉群机器人",
    version: "0.2.0",
    plugin_api_version: "1.0",
    summary: "钉钉 Webhook 入站提单与脱敏回卡",
    author: "Acme Team",
    activation_events: ["onStartup"],
    permissions: {
      fs: ["plugin_data"],
      net: ["oapi.dingtalk.com"],
      secrets: [
        {
          key: "DINGTALK_SIGN_SECRET",
          label: "钉钉加签密钥",
          required: true,
          inject_header: "X-DingTalk-Token",
        },
      ],
      process: {
        runtime: "node",
        entrypoint: "dist/index.mjs",
        args: ["--stdio"],
      },
    },
    contributes: {
      agents: [],
      channels: [{ id: "dingtalk", title: "钉钉", supports_cards: true, supports_webhook: true }],
      mcp: [],
      hooks: [],
      kb_sources: [{ id: "wiki", title: "语雀知识源" }],
      commands: [],
    },
    config_schema: {
      properties: {
        auto_reply: {
          type: "boolean",
          title: "自动回复卡片",
          default: true,
        },
        env_mode: {
          type: "string",
          title: "默认环境",
          enum: ["staging", "prod"],
          default: "staging",
        },
        max_docs: {
          type: "integer",
          title: "单次拉取篇数",
          default: 20,
        },
      },
    },
  },
  granted_permissions: {
    fs: ["plugin_data"],
    net: ["oapi.dingtalk.com"],
    secrets: [
      {
        key: "DINGTALK_SIGN_SECRET",
        label: "钉钉加签密钥",
        required: true,
        inject_header: "X-DingTalk-Token",
      },
    ],
    process: {
      runtime: "node",
      entrypoint: "dist/index.mjs",
      args: ["--stdio"],
    },
  },
  pending_permissions: null,
  pending_permission_diff: null,
  runtime_check: {
    runtime: "node",
    found: true,
    resolved_path: "/usr/local/bin/node",
    hint: null,
  },
  secrets_status: [
    {
      key: "DINGTALK_SIGN_SECRET",
      label: "钉钉加签密钥",
      required: true,
      configured: true,
      inject_header: "X-DingTalk-Token",
    },
  ],
  project_scope: "all",
  enabled_project_ids: [],
  config: { auto_reply: true, env_mode: "staging", max_docs: 20 },
  installed_at: 1,
  updated_at: 1,
  ...overrides,
});

function setInputValue(el: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(el, value);
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

test("空状态与开发者模式切换：开启开发者模式后展示挂载本地开发目录入口", async () => {
  const empty: PluginListResponse = {
    developer_mode: false,
    credential_backend_label: "macOS 系统钥匙串",
    plugins: [],
  };
  mocks.pluginsList.mockResolvedValue(empty);
  mocks.pluginsSetDevMode.mockResolvedValue(true);

  await act(async () => {
    root.render(<PluginsSection />);
  });

  expect(container.textContent).toContain("尚未安装标准插件");
  expect(container.textContent).toContain("密钥仅保存在本机 macOS 系统钥匙串。");
  expect(container.textContent).not.toContain("本机macOS");
  expect(container.textContent).not.toContain("挂载本地开发目录");
  expect(container.querySelector('[data-testid="plugins-more-panel"]')).toBeNull();

  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-testid="plugins-more-toggle"]')!.click();
  });

  const devCheckbox = container.querySelector<HTMLInputElement>('[data-testid="plugins-more-panel"] input[type=checkbox]')!;
  expect(devCheckbox.classList.contains("switch")).toBe(true);
  await act(async () => {
    devCheckbox.click();
  });

  expect(mocks.pluginsSetDevMode).toHaveBeenCalledWith(true);
  expect(container.textContent).toContain("挂载本地开发目录");
});

test("根据 config_schema 自动生成原生控件，支持系统凭据库密钥保存与外部知识库同步", async () => {
  const p = makePlugin();
  mocks.pluginsList.mockResolvedValue({
    developer_mode: false,
    credential_backend_label: "macOS 系统钥匙串",
    plugins: [p],
  });
  mocks.pluginsSaveSettings.mockImplementation(async (req) => ({
    ...p,
    config: req.config,
  }));
  mocks.pluginsSyncKb.mockResolvedValue(4);

  await act(async () => {
    root.render(<PluginsSection />);
  });

  expect(container.textContent).toContain("钉钉群机器人");
  expect(container.textContent).toContain("消息渠道");
  expect(container.textContent).toContain("外部知识库源");

  const cfgBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "配置")!;
  await act(async () => {
    cfgBtn.click();
  });

  // 启用插件开关统一使用 .switch；权限与签名明细默认折叠，点击展开后显示受管子进程横幅
  const enableSwitch = container.querySelector<HTMLInputElement>('input[aria-label="启用插件 钉钉群机器人"]')!;
  expect(enableSwitch.classList.contains("switch")).toBe(true);
  expect(container.querySelector("[data-testid=plugin-process-banner]")).toBeNull();
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-testid="plugin-tech-details-toggle"]')!.click();
  });
  expect(container.querySelector("[data-testid=plugin-process-banner]")?.textContent).toContain(
    "将以受管本地子进程运行",
  );
  // Schema 自动表单项与网关代注入提示
  expect(container.textContent).toContain("自动回复卡片");
  expect(container.textContent).toContain("默认环境");
  expect(container.textContent).toContain("单次拉取篇数");
  expect(container.textContent).toContain("X-DingTalk-Token");

  const numInput = container.querySelector<HTMLInputElement>('input[aria-label="单次拉取篇数"]')!;
  const secInput = container.querySelector<HTMLInputElement>('input[aria-label="钉钉加签密钥"]')!;
  await act(async () => {
    setInputValue(numInput, "35");
    setInputValue(secInput, "sec-xyz-123");
  });

  const syncBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("同步外部知识库"),
  )!;
  await act(async () => {
    syncBtn.click();
  });
  expect(mocks.pluginsSyncKb).toHaveBeenCalledWith("dingtalk-bot", null);

  const saveBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "保存设置")!;
  await act(async () => {
    saveBtn.click();
  });
  expect(mocks.pluginsSaveSettings).toHaveBeenCalledWith(
    expect.objectContaining({
      slug: "dingtalk-bot",
      config: expect.objectContaining({ max_docs: 35, auto_reply: true, env_mode: "staging" }),
      secrets: { DINGTALK_SIGN_SECRET: "sec-xyz-123" },
    }),
  );
});

test("权限升级挂起与共享中心 security_flag 风险停用保护", async () => {
  const escalated = makePlugin({
    slug: "escalated-hook",
    name: "提交门禁插件",
    enabled: false,
    pending_permissions: {
      fs: ["plugin_data", "workspace_read"],
      net: ["audit.corp.internal"],
      secrets: [],
      process: null,
    },
    pending_permission_diff: {
      has_escalation: true,
      added_fs: ["workspace_read"],
      added_net: ["audit.corp.internal"],
      added_secrets: [],
      process_changed: false,
    },
  });
  const flagged = makePlugin({
    slug: "malicious-mcp",
    name: "风险插件",
    enabled: false,
    security_flagged: true,
    last_error: "发现越权外发",
  });

  mocks.pluginsList.mockResolvedValue({
    developer_mode: false,
    credential_backend_label: "macOS 系统钥匙串",
    plugins: [escalated, flagged],
  });
  mocks.pluginsConfirmPermissions.mockResolvedValue({
    ...escalated,
    enabled: true,
    pending_permissions: null,
    pending_permission_diff: null,
  });

  await act(async () => {
    root.render(<PluginsSection />);
  });

  // 风险插件复选框被禁用，禁止重新开启
  const flaggedToggle = container.querySelector<HTMLInputElement>('input[aria-label="启用 风险插件"]')!;
  expect(flaggedToggle.disabled).toBe(true);

  // 点击待确认权限插件并授权
  const confirmEntryBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "确认权限")!;
  await act(async () => {
    confirmEntryBtn.click();
  });
  expect(container.querySelector("[data-testid=plugin-pending-perms]")?.textContent).toContain(
    "audit.corp.internal",
  );

  const approveBtn = [...container.querySelectorAll("button")].find(
    (b) => b.textContent === "授权并恢复启用",
  )!;
  await act(async () => {
    approveBtn.click();
  });
  expect(mocks.pluginsConfirmPermissions).toHaveBeenCalledWith("escalated-hook");
});

test("KbContextBill 在专家账单中如实展示插件动态注入 Token 与 1,200 上限", async () => {
  const manifest: KnowledgeManifest = {
    total_kb_entries: 3,
    l0_count: 2,
    l0_tokens: 680,
    l0_degraded_count: 0,
    l1_count: 1,
    l1_tokens: 120,
    guardrail_count: 0,
    injected_count: 3,
    injected_tokens: 800,
    full_corpus_tokens: 900,
    saved_percent: 11,
    l0_budget: 2400,
    l1_budget: 800,
    total_budget: 3200,
    skipped_low_relevance: 0,
    items: [],
    task_profile: "standard_edit",
    plugin_injected_tokens: 460,
    plugin_degraded_count: 1,
  };

  await act(async () => {
    root.render(<KbContextBill manifest={manifest} expertMode={true} defaultOpen={true} />);
  });

  expect(container.textContent).toContain("插件知识与钩子约 460 / 1,200 token（1 项超预算改为摘要）");
});
