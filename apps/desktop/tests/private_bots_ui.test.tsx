// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { PrivateBots } from "../src/components/PrivateBots";
import { SettingsPage } from "../src/pages/SettingsPage";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  openUrl: vi.fn().mockResolvedValue(undefined),
  toast: vi.fn(),
  toastError: vi.fn(),
  refreshAgents: vi.fn(),
  scanAgents: vi.fn().mockResolvedValue([]),
  checkAgentVersions: vi.fn().mockResolvedValue({}),
  saveSettings: vi.fn().mockResolvedValue(undefined),
  confirmDialog: vi.fn().mockResolvedValue(true),
  clipboardWrite: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: mocks.invoke,
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn().mockResolvedValue(() => {}),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: mocks.openUrl,
}));

vi.mock("../src/store", () => {
  const state = {
    projects: [
      { id: "p-1", space_id: "sp-team", name: "miaomo-demo", local_path: "/Users/dev/code/miaomo-demo" },
      { id: "p-2", name: "billing-api", local_path: "/Users/dev/code/billing-api" },
    ],
    spaces: [{ id: "sp-team", kind: "team", name: "研发团队" }],
    hubSpaces: [{ space_id: "sp-team", user: { role: "member" } }],
    discoveredAgents: [],
    agentProbes: {},
    agentVersions: {},
    agentVersionsChecking: false,
    agentUpgrading: {},
    agents: [
      { id: "codex", name: "Codex", enabled: true, builtin: true },
      { id: "claude", name: "Claude Code", enabled: true, builtin: true },
    ],
  };
  return {
    useStore: (sel: (s: typeof state) => unknown) => sel(state),
    getState: () => state,
    actions: {
      refreshAgents: mocks.refreshAgents,
      scanAgents: mocks.scanAgents,
      checkAgentVersions: mocks.checkAgentVersions,
      saveSettings: mocks.saveSettings,
      go: vi.fn(),
    },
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

function setInputValue(el: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
  setter.call(el, value);
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

beforeEach(() => {
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: mocks.clipboardWrite },
  });
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mocks.invoke.mockImplementation(async (cmd: string, payload?: { action?: string; data?: Record<string, unknown> }) => {
    if (cmd === "hub_request") return { projects: [{ id: "p-1" }] };
    if (cmd === "private_bot") {
      if (payload?.action === "list") {
        return [
          {
            id: "bot-1",
            enabled: 1,
            endpoint: "127.0.0.1",
            peer_claimed: true,
            seen: 1735689600000,
            binding_state: "connected",
            gateway_listening: true,
            wake_configured: false,
            profile: { name: "QA-Bot", sub_roles: ["ops"] },
            projects: [{ id: "p-1", remote: 0 }],
            max_runtime_mode: "auto",
          },
        ];
      }
      if (payload?.action === "device_info") {
        return { device_id: "dev-mac", device_slug: "timonx-mac-mini" };
      }
      if (payload?.action === "account_bots") {
        return [];
      }
      if (payload?.action === "invite") {
        return {
          id: "bot-new-1",
          command: "miaomo-bot pair http://127.0.0.1:17880/api/bot/v1 --bot bot-new-1 --ticket dpp_abc --peer-key pk1",
          mode: "direct",
          expires_at: Date.now() + 900_000,
        };
      }
      if (payload?.action === "confirm") {
        if (payload.data?.code !== "482917") {
          throw new Error("确认码不匹配，请核对 Bot 端显示的 6 位数字");
        }
        return { ok: true, id: payload.data?.id, binding_state: "awaiting_handshake" };
      }
      if (payload?.action === "verify") {
        return { ok: true, binding_state: "connected", gateway_listening: true, seen: Date.now() };
      }
      if (payload?.action === "wake_status") {
        return { wake_configured: false, wake_summary: null, wake_history: [], ticket_active: false };
      }
      if (payload?.action === "wake_ticket") {
        return {
          bot_id: payload.data?.id ?? "bot-1",
          ticket: "a".repeat(64),
          url: `http://127.0.0.1:17880/wake/${"a".repeat(64)}`,
          cli_command: `miaomo-bot wake --ticket ${"a".repeat(64)} --url https://example.com/wake --secret <32字节密钥>`,
          expires_at: Date.now() + 1_800_000,
          ttl_sec: 1800,
          channel: "local",
          note: "30 分钟内有效，在本机浏览器打开填写 Webhook 地址与密钥，提交后立即失效。",
        };
      }
      return true;
    }
    if (cmd === "get_settings") {
      return { mode: "auto", default_engine: null };
    }
    if (cmd === "sync_status") {
      return { conflicts: [] };
    }
    return null;
  });
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  // 清理 createPortal 挂载的残留弹窗
  document.body.querySelectorAll(".scrim").forEach((el) => el.remove());
  vi.clearAllMocks();
});

test("设置页拆分 Agent 与 Bot 两个独立入口，Agent 页不再混入私人 Bot 配置", async () => {
  await act(async () => {
    root.render(<SettingsPage initial="engine" />);
  });

  const navLabels = [...container.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent);
  expect(navLabels).toContain("Agent");
  expect(navLabels).toContain("Bot");
  expect(navLabels.indexOf("Bot")).toBe(navLabels.indexOf("Agent") + 1);
  expect(container.querySelector(".bot-page")).toBeNull();

  const botNav = [...container.querySelectorAll<HTMLButtonElement>(".set-nav button")].find((b) =>
    b.textContent?.includes("Bot"),
  )!;
  await act(async () => botNav.click());
  expect(container.querySelector(".set-form h2")?.textContent).toBe("Bot");
  expect(container.querySelector(".bot-page")).not.toBeNull();
});

test("Hermesh 三步连接向导：设权限隔离 → 一键复制给 Bot 指令/终端命令 → 输入 6 位确认码核验 → 真实连通校验", async () => {
  await act(async () => {
    root.render(<PrivateBots />);
  });

  // 默认主页不暴露 127.0.0.1
  expect(container.textContent).not.toContain("127.0.0.1");

  // 点击顶部「连接 Bot」打开三步向导弹窗
  const connectBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("连接 Bot"),
  )!;
  await act(async () => connectBtn.click());

  const wizard = document.body.querySelector('[data-testid="bot-connect-wizard"]')!;
  expect(wizard).not.toBeNull();
  expect(wizard.textContent).toContain("设定权限隔离");
  expect(wizard.textContent).toContain("复制命令给 Bot");
  expect(wizard.textContent).toContain("确认码与真校验");

  // Step 1：勾选白名单项目、开启本机开任务、收窄到仅 Codex 与严格每步审批
  const projItems = [...wizard.querySelectorAll(".bot-proj-item")];
  expect(projItems).toHaveLength(2);
  expect(projItems[0].textContent).toContain("miaomo-demo");
  expect(projItems[0].textContent).toContain("/Users/dev/code/miaomo-demo");
  expect(projItems[0].querySelector<HTMLInputElement>("input")!.checked).toBe(true);
  expect(projItems[1].querySelector<HTMLInputElement>("input")!.checked).toBe(false);

  const localSwitch = wizard.querySelector<HTMLInputElement>('input[aria-label="允许 Bot 在本机开任务"]')!;
  await act(async () => localSwitch.click());
  expect(wizard.querySelector('[data-testid="bot-iso-panel"]')).not.toBeNull();

  // 收窄允许调用的本机 Agent 为「仅指定 Agent」
  const restrictBtn = [...wizard.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent === "仅指定 Agent",
  )!;
  await act(async () => restrictBtn.click());

  const genBtn = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find(
    (b) => b.textContent === "生成配对命令",
  )!;
  await act(async () => genBtn.click());

  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "invite",
      data: expect.objectContaining({
        projects: ["p-1"],
        remote: true,
        allowed_agents: ["codex"],
        max_runtime_mode: "auto",
        host: "127.0.0.1",
        // 已登录团队：默认经 Hub 连接
        space: "sp-team",
      }),
    }),
  );

  // Step 2：默认展示「发给 Bot 的接入指令」，支持一键复制及切换「仅终端命令」
  const cmdStep = document.body.querySelector('[data-testid="bot-wizard-command"]')!;
  expect(cmdStep).not.toBeNull();
  const ta = cmdStep.querySelector<HTMLTextAreaElement>("textarea.bot-guide-cmd")!;
  expect(ta.value).toContain("请接入我的 Miaomo 桌面端");
  expect(ta.value).toContain("miaomo-bot pair ");
  expect(ta.value).not.toContain("devpulse-bot pair");

  const copyPromptBtn = [...cmdStep.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("一键复制给 Bot"),
  )!;
  await act(async () => copyPromptBtn.click());
  expect(mocks.clipboardWrite).toHaveBeenCalledWith(expect.stringContaining("miaomo-bot pair "));

  const cliTab = [...cmdStep.querySelectorAll<HTMLButtonElement>('[role="tab"]')].find((b) =>
    b.textContent?.includes("仅终端命令"),
  )!;
  await act(async () => cliTab.click());
  expect(cmdStep.querySelector<HTMLTextAreaElement>("textarea.bot-guide-cmd")!.value.includes("miaomo-bot pair ")).toBe(true);

  // Step 3：输入 6 位确认码（输错报错不关闭，输对进入真实连通校验）
  const nextBtn = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find(
    (b) => b.textContent === "已拿到确认码，下一步",
  )!;
  await act(async () => nextBtn.click());

  const confirmStep = document.body.querySelector('[data-testid="bot-wizard-confirm"]')!;
  expect(confirmStep).not.toBeNull();
  const firstBox = confirmStep.querySelector<HTMLInputElement>('input[aria-label="确认码第 1 位"]')!;

  // 输错 6 位确认码
  await act(async () => setInputValue(firstBox, "111111"));
  const submitCodeBtn = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find(
    (b) => b.textContent === "核对确认码并绑定",
  )!;
  await act(async () => submitCodeBtn.click());
  expect(document.body.querySelector('[data-testid="bot-code-error"]')?.textContent).toContain("确认码不匹配");

  // 输入正确 6 位确认码 -> 调用 confirm -> 进入 Step 4 真实连通校验
  await act(async () => setInputValue(firstBox, "482917"));
  await act(async () => submitCodeBtn.click());
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "confirm",
      data: expect.objectContaining({ id: "bot-new-1", code: "482917" }),
    }),
  );
  const verifyStep = document.body.querySelector('[data-testid="bot-wizard-verify"]')!;
  expect(verifyStep).not.toBeNull();
  expect(verifyStep.textContent).toContain("真实连通校验通过");
});

test("假绑定修复：未确认配对不混入已绑定列表；未握手显示「待首次连通」、失效显示「连接异常」且支持一键真校验", async () => {
  mocks.invoke.mockImplementation(async (cmd: string, payload?: { action?: string }) => {
    if (cmd === "hub_request") return { projects: [{ id: "p-1" }] };
    if (cmd === "private_bot") {
      if (payload?.action === "list") {
        return [
          {
            id: "bot-pending",
            enabled: 0,
            endpoint: "127.0.0.1",
            peer_claimed: true,
            fingerprint: "1122 3344",
            expires_in_ms: 420_000,
            binding_state: "pending_confirm",
            profile: { name: "Muse" },
            projects: [{ id: "p-1", remote: 0 }],
          },
          {
            id: "bot-await",
            enabled: 1,
            endpoint: "127.0.0.1",
            peer_claimed: true,
            seen: null,
            binding_state: "awaiting_handshake",
            binding_reason: "已确认授权，但尚未收到 Bot 真实认证请求；请在 Bot 端运行 miaomo-bot auth status 完成首次连通",
            profile: { name: "FreshBot" },
            projects: [{ id: "p-1", remote: 0 }],
          },
          {
            id: "bot-broken",
            enabled: 1,
            space: "sp-team",
            mode: "hub_v2",
            endpoint: "https://hub.example.com",
            peer_claimed: true,
            seen: 1735689000000,
            binding_state: "broken",
            binding_reason: "Hub 上该 Bot 已被吊销或尚未升级至 Schema v13，请校验或清理重绑",
            profile: { name: "GhostBot" },
            projects: [{ id: "p-1", remote: 1 }],
          },
        ];
      }
      if (payload?.action === "device_info") return { device_id: "dev-mac", device_slug: "timonx-mac-mini" };
      if (payload?.action === "account_bots") return [];
      if (payload?.action === "verify") {
        return {
          ok: false,
          binding_state: "broken",
          binding_reason: "Hub 中已不存在该 Bot（可能已被其他设备吊销或 Hub 已重置）",
        };
      }
      return true;
    }
    return null;
  });

  await act(async () => {
    root.render(<PrivateBots />);
  });

  // 1. 待确认配对在独立区块，不混入已绑定卡片
  expect(container.querySelector('[data-testid="bot-pending-bot-pending"]')).not.toBeNull();
  expect(container.querySelector('[data-testid="bot-card-bot-pending"]')).toBeNull();

  // 2. 已确认但未收到真实心跳：绝不假绿「已连通」，明确显示「待首次连通」
  expect(container.querySelector('[data-testid="bot-status-bot-await"]')?.textContent).toBe("待首次连通");
  expect(container.querySelector('[data-testid="bot-health-bot-await"]')?.textContent).toContain("miaomo-bot auth status");

  // 3. Hub 404/失效记录：显示红标「连接异常」及具体原因，点「验证连接」触发 verify
  expect(container.querySelector('[data-testid="bot-status-bot-broken"]')?.textContent).toBe("连接异常");
  expect(container.querySelector('[data-testid="bot-health-bot-broken"]')?.textContent).toContain("Hub 上该 Bot 已被吊销");

  const brokenCard = container.querySelector('[data-testid="bot-card-bot-broken"]')!;
  const verifyBtn = [...brokenCard.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("验证连接"),
  )!;
  await act(async () => verifyBtn.click());
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({ action: "verify", data: { id: "bot-broken" } }),
  );
});

test("独立权限隔离弹窗支持修改白名单、开启本机开任务与吊销，以及高级唤醒操作回归", async () => {
  await act(async () => {
    root.render(<PrivateBots />);
  });

  // 展开高级操作验证 B7 回归（未配置唤醒时「测试」按钮禁用）
  expect([...container.querySelectorAll("button")].find((b) => b.textContent === "测试")).toBeUndefined();
  const cardAdvBtn = container.querySelector<HTMLButtonElement>(".bot-card-adv button.bot-adv-toggle")!;
  await act(async () => cardAdvBtn.click());
  const testBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "测试")!;
  expect(testBtn.disabled).toBe(true);
  expect(testBtn.title).toContain("尚未配置唤醒");

  // 打开「权限隔离」弹窗修改白名单并开启本机开任务
  const permBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("权限隔离"),
  )!;
  await act(async () => permBtn.click());

  const permDialog = document.body.querySelector('[data-testid="bot-perm-dialog"]')!;
  expect(permDialog).not.toBeNull();
  const checkboxes = [...permDialog.querySelectorAll<HTMLInputElement>('.bot-proj-item input[type="checkbox"]')];
  expect(checkboxes[0].checked).toBe(true);
  expect(checkboxes[1].checked).toBe(false);
  await act(async () => checkboxes[1].click());

  const localSwitch = permDialog.querySelector<HTMLInputElement>('input[aria-label="允许 Bot 在本机开任务"]')!;
  await act(async () => localSwitch.click());

  const saveBtn = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find(
    (b) => b.textContent === "保存权限",
  )!;
  await act(async () => saveBtn.click());

  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "permissions",
      data: expect.objectContaining({
        id: "bot-1",
        projects: ["p-1", "p-2"],
        remote: true,
        max_runtime_mode: "auto",
      }),
    }),
  );

  // 点吊销：确认后调用 revoke
  const revokeBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "吊销")!;
  await act(async () => revokeBtn.click());
  expect(mocks.confirmDialog).toHaveBeenCalled();
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({ action: "revoke", data: { id: "bot-1" } }),
  );
});

test("第 2 台设备发现同账号已绑定 Bot 后须明确勾选本机项目白名单接入，并支持单机停用与 Wake 2.0 图形配置", async () => {
  mocks.invoke.mockImplementation(async (cmd: string, payload?: { action?: string }) => {
    if (cmd === "hub_request") return { projects: [{ id: "p-1" }] };
    if (cmd === "private_bot") {
      if (payload?.action === "list") {
        return [
          {
            id: "bot-hub-1",
            space: "sp-team",
            mode: "hub_v2",
            enabled: 1,
            seen: 1735689600000,
            binding_state: "connected",
            endpoint: "https://hub.example.com",
            fingerprint: "ab12 cd34",
            wake_configured: true,
            wake_history: [
              { id: "w1", intent: "news.turn_done", status_code: 200, latency_ms: 38, ok: 1, created_at: 1000 },
            ],
            profile: { name: "Muse" },
            projects: [{ id: "p-1", remote: 1 }],
          },
        ];
      }
      if (payload?.action === "device_info") {
        return { device_id: "dev-win", device_slug: "timonx-pc" };
      }
      if (payload?.action === "account_bots") {
        return [
          {
            id: "bot-hub-2",
            space: "sp-team",
            bot_pub_key: "a".repeat(128),
            fingerprint: "ef56 7890",
            bot_name: "GrokOps",
            confirmed: true,
            authorized_locally: false,
            devices: [{ device_id: "dev-mac", device_slug: "timonx-mac-mini", online: true }],
          },
        ];
      }
      return true;
    }
    return null;
  });

  await act(async () => {
    root.render(<PrivateBots />);
  });

  const accountCard = container.querySelector('[data-testid="account-bot-bot-hub-2"]')!;
  expect(accountCard.textContent).toContain("GrokOps");
  expect(accountCard.textContent).toContain("ef56 7890");
  expect(accountCard.textContent).toContain("timonx-mac-mini · 在线");

  const authBtn = [...accountCard.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent === "配置权限并接入本机",
  )!;
  await act(async () => authBtn.click());

  const authDialog = document.body.querySelector('[data-testid="bot-auth-local-dialog"]')!;
  expect(authDialog).not.toBeNull();
  // 默认仅勾选当前可访问的团队项目
  const confirmAuthBtn = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find(
    (b) => b.textContent === "确认授权本机",
  )!;
  expect(authDialog.querySelector<HTMLInputElement>(".bot-proj-item input")!.checked).toBe(true);
  expect(confirmAuthBtn.disabled).toBe(false);
  await act(async () => confirmAuthBtn.click());

  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "authorize_local",
      data: expect.objectContaining({
        id: "bot-hub-2",
        space: "sp-team",
        bot_name: "GrokOps",
        projects: ["p-1"],
      }),
    }),
  );

  // hub_v2 卡片区分「停用本机」与「全局吊销」并保留 Wake 2.0 图形直配与响铃历史
  const hubCard = container.querySelector('[data-testid="bot-card-bot-hub-1"]')!;
  const ungrantBtn = [...hubCard.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent === "停用本机",
  )!;
  await act(async () => ungrantBtn.click());
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({ action: "ungrant_local", data: { id: "bot-hub-1" } }),
  );

  const advBtn = hubCard.querySelector<HTMLButtonElement>(".bot-card-adv button.bot-adv-toggle")!;
  await act(async () => advBtn.click());
  expect(container.querySelector('[data-testid="bot-wake-hist-bot-hub-1"]')?.textContent).toContain("HTTP 200");

  const wakeBtn = [...hubCard.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "配置唤醒")!;
  await act(async () => wakeBtn.click());
  const wakeDialog = document.body.querySelector('[data-testid="bot-wake-dialog"]')!;
  expect(wakeDialog).not.toBeNull();
  // 默认只暴露 Webhook 地址，高级选项默认折叠，且文案不含「对标 Hermesh」
  expect(wakeDialog.textContent).not.toContain("Hermesh");
  expect(wakeDialog.querySelector('[data-testid="bot-wake-adv-body"]')).toBeNull();
  expect(wakeDialog.querySelector('[data-testid="bot-wake-link-pane"]')).toBeNull();

  const urlInput = wakeDialog.querySelector<HTMLInputElement>('input[aria-label="唤醒 Webhook 地址"]')!;
  await act(async () => {
    setInputValue(urlInput, "http://127.0.0.1:8787/wake");
  });

  // 展开高级选项填写 Authorization 头并确认内网开关已自动勾选
  const advToggle = wakeDialog.querySelector<HTMLButtonElement>('[data-testid="bot-wake-adv-toggle"]')!;
  await act(async () => advToggle.click());
  expect(wakeDialog.querySelector('[data-testid="bot-wake-adv-body"]')).not.toBeNull();

  const secretInput = wakeDialog.querySelector<HTMLInputElement>('input[aria-label="唤醒签名密钥"]')!;
  const authInput = wakeDialog.querySelector<HTMLInputElement>('input[aria-label="唤醒 Authorization 头"]')!;
  const privCheck = wakeDialog.querySelector<HTMLInputElement>('input[aria-label="允许唤醒本机回环或局域网 / Tailscale 地址"]')!;
  expect(secretInput.type).toBe("password");
  expect(secretInput.value).toBe("");
  expect(authInput.type).toBe("password");
  const toggleVisBtn = wakeDialog.querySelector<HTMLButtonElement>('button[aria-label="显示签名密钥"]')!;
  await act(async () => toggleVisBtn.click());
  expect(secretInput.type).toBe("text");
  expect(privCheck.checked).toBe(true);
  await act(async () => {
    setInputValue(authInput, "Bearer demo-wake");
  });

  const saveWakeBtn = [...wakeDialog.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent === "保存唤醒配置",
  )!;
  await act(async () => saveWakeBtn.click());
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "wake_config",
      data: expect.objectContaining({
        id: "bot-hub-1",
        url: "http://127.0.0.1:8787/wake",
        auth_header: "Bearer demo-wake",
        allow_private: true,
      }),
    }),
  );
});

test("已绑定的 Bot 可以改名，空名称不能保存", async () => {
  await act(async () => root.render(<PrivateBots />));
  await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="bot-rename-bot-1"]')!.click());
  const input = document.body.querySelector<HTMLInputElement>('input[aria-label="Bot 名称"]')!;
  const save = () => [...document.body.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "保存")!;
  expect(input.value).toBe("QA-Bot");
  await act(async () => setInputValue(input, "  "));
  expect(save().disabled).toBe(true);
  await act(async () => setInputValue(input, " 小缪 "));
  await act(async () => save().click());
  expect(mocks.invoke).toHaveBeenCalledWith("private_bot", expect.objectContaining({ action: "rename", data: { id: "bot-1", name: "小缪" } }));
  expect(document.body.querySelector('input[aria-label="Bot 名称"]')).toBeNull();
});

test("Bot 唤醒配置简化：默认只填 Webhook 地址、高级项与一次性链接折叠，支持展开生成/复制/打开/作废链接，且不含对标 Hermesh 文案", async () => {
  await act(async () => {
    root.render(<PrivateBots />);
  });

  // 页面主视图与弹窗文案不包含「Hermesh」
  expect(container.textContent).not.toContain("Hermesh");

  // 无需展开「高级操作」，卡片顶层直接展示「唤醒配置」入口
  const wakeEntry = container.querySelector<HTMLButtonElement>('[data-testid="bot-wake-entry-bot-1"]')!;
  expect(wakeEntry).not.toBeNull();
  expect(wakeEntry.textContent).toContain("唤醒配置");
  await act(async () => wakeEntry.click());

  const dialog = document.body.querySelector('[data-testid="bot-wake-dialog"]')!;
  expect(dialog).not.toBeNull();
  expect(dialog.textContent).not.toContain("Hermesh");
  // 默认折叠高级项与一次性网页链接
  expect(dialog.querySelector('[data-testid="bot-wake-adv-body"]')).toBeNull();
  expect(dialog.querySelector('[data-testid="bot-wake-link-pane"]')).toBeNull();

  // 仅填 Webhook 地址即可一键保存（无需手填签名密钥）
  const urlInput = dialog.querySelector<HTMLInputElement>('input[aria-label="唤醒 Webhook 地址"]')!;
  await act(async () => setInputValue(urlInput, "https://bot.example.com/wake"));
  const saveBtn = [...dialog.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent === "保存唤醒配置",
  )!;
  expect(saveBtn.disabled).toBe(false);
  await act(async () => saveBtn.click());
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "wake_config",
      data: expect.objectContaining({
        id: "bot-1",
        url: "https://bot.example.com/wake",
      }),
    }),
  );

  // 展开「一次性网页配置链接」折叠区
  const linkToggle = dialog.querySelector<HTMLButtonElement>('[data-testid="bot-wake-link-toggle"]')!;
  await act(async () => linkToggle.click());
  expect(dialog.querySelector('[data-testid="bot-wake-link-pane"]')).not.toBeNull();

  // 点击「生成一次性唤醒链接（30 分钟有效）」
  const genLinkBtn = dialog.querySelector<HTMLButtonElement>('[data-testid="bot-gen-wake-link"]')!;
  await act(async () => genLinkBtn.click());

  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({ action: "wake_ticket", data: { id: "bot-1" } }),
  );

  const ticketCard = dialog.querySelector('[data-testid="bot-wake-ticket-card"]')!;
  expect(ticketCard).not.toBeNull();
  const linkInput = ticketCard.querySelector<HTMLInputElement>('input[aria-label="一次性唤醒配置链接"]')!;
  expect(linkInput.value).toBe(`http://127.0.0.1:17880/wake/${"a".repeat(64)}`);

  // 复制链接
  const copyLinkBtn = [...ticketCard.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("复制链接"),
  )!;
  await act(async () => copyLinkBtn.click());
  expect(mocks.clipboardWrite).toHaveBeenCalledWith(linkInput.value);

  // 浏览器打开填写
  const openBtn = [...ticketCard.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("浏览器打开填写"),
  )!;
  await act(async () => openBtn.click());
  expect(mocks.openUrl).toHaveBeenCalledWith(linkInput.value);

  // 展开查看 CLI 票据命令与原始票据
  const cliToggle = [...ticketCard.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("CLI 票据命令与原始票据"),
  )!;
  await act(async () => cliToggle.click());
  const cliBox = ticketCard.querySelector('[data-testid="bot-wake-cli-box"]')!;
  expect(cliBox).not.toBeNull();
  expect(cliBox.textContent).toContain("miaomo-bot wake --ticket ");

  // 作废当前链接
  const revokeLinkBtn = [...ticketCard.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("作废当前链接"),
  )!;
  await act(async () => revokeLinkBtn.click());
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({ action: "wake_ticket_revoke", data: { id: "bot-1" } }),
  );
  expect(dialog.querySelector('[data-testid="bot-wake-ticket-empty"]')).not.toBeNull();
});

test("Bot 配对时自动携带通知配置：确认码步骤展示预览，核验确认后自动启用并回显", async () => {
  mocks.invoke.mockImplementation(async (cmd: string, payload?: { action?: string; data?: Record<string, unknown> }) => {
    if (cmd === "hub_request") return { projects: [{ id: "p-1" }] };
    if (cmd === "private_bot") {
      if (payload?.action === "list") {
        return [
          {
            id: "bot-auto-wake",
            enabled: 0,
            endpoint: "127.0.0.1",
            peer_claimed: true,
            fingerprint: "aa11 bb22",
            expires_in_ms: 600_000,
            binding_state: "pending_confirm",
            pending_wake_summary: {
              url: "http://127.0.0.1:8787/wake",
              allow_private: true,
              has_auth_header: true,
              as_role: "ops",
            },
            profile: { name: "Muse" },
            projects: [{ id: "p-1", remote: 1 }],
          },
        ];
      }
      if (payload?.action === "device_info") return { device_id: "dev-mac", device_slug: "timonx-mac-mini" };
      if (payload?.action === "account_bots") return [];
      if (payload?.action === "confirm") {
        return {
          ok: true,
          id: "bot-auto-wake",
          binding_state: "awaiting_handshake",
          wake_auto_configured: true,
          wake_summary: { url: "http://127.0.0.1:8787/wake", allow_private: true },
        };
      }
      if (payload?.action === "verify") {
        return { ok: true, binding_state: "connected", gateway_listening: true, seen: Date.now() };
      }
      return true;
    }
    return null;
  });

  await act(async () => {
    root.render(<PrivateBots />);
  });

  // 空态文案也不包含「Hermesh」
  expect(container.textContent).not.toContain("Hermesh");

  const confirmEntry = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("输入 6 位确认码"),
  )!;
  await act(async () => confirmEntry.click());

  const pendingWakeBox = document.body.querySelector('[data-testid="bot-pending-wake-box"]')!;
  expect(pendingWakeBox).not.toBeNull();
  expect(pendingWakeBox.textContent).toContain("已随配对附带通知配置");
  expect(pendingWakeBox.textContent).toContain("http://127.0.0.1:8787/wake");
  const applyCheckbox = pendingWakeBox.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  expect(applyCheckbox.checked).toBe(true);

  const firstBox = document.body.querySelector<HTMLInputElement>('input[aria-label="确认码第 1 位"]')!;
  await act(async () => setInputValue(firstBox, "482917"));
  const submitCodeBtn = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find(
    (b) => b.textContent === "核对确认码并绑定",
  )!;
  await act(async () => submitCodeBtn.click());

  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "confirm",
      data: expect.objectContaining({
        id: "bot-auto-wake",
        code: "482917",
        apply_pending_wake: true,
      }),
    }),
  );

  const wakeReady = document.body.querySelector('[data-testid="bot-wizard-wake-ready"]')!;
  expect(wakeReady).not.toBeNull();
  expect(wakeReady.textContent).toContain("通知唤醒已自动启用");
  expect(wakeReady.textContent).toContain("http://127.0.0.1:8787/wake");
});

test("一次性链接用完后可重新生成；Authorization 直接可见，可沿用、替换或清除", async () => {
  const base = mocks.invoke.getMockImplementation()!;
  let active = true;
  let issued = 0;
  const wakes: { auth_header: string | null; keep_existing_auth: boolean }[] = [];
  mocks.invoke.mockImplementation(async (cmd: string, args: { action: string; data: never }) => {
    if (args?.action === "wake_ticket") {
      active = true;
      issued += 1;
      return { bot_id: "bot-1", ticket: `t${issued}`, url: `http://127.0.0.1:17880/wake/t${issued}`, cli_command: "x", expires_at: Date.now() + 1_800_000, channel: "local" };
    }
    if (args?.action === "wake_status") {
      return { wake_configured: true, wake_summary: { url: "https://new.example.com/wake", has_auth_header: true }, wake_history: [], ticket_active: active };
    }
    if (args?.action === "wake_config") wakes.push(args.data);
    return base(cmd, args);
  });
  vi.useFakeTimers();
  try {
    await act(async () => root.render(<PrivateBots />));
    await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="bot-wake-entry-bot-1"]')!.click());
    const dialog = document.body.querySelector('[data-testid="bot-wake-dialog"]')!;
    const button = (text: string) => [...dialog.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === text)!;
    await act(async () => dialog.querySelector<HTMLButtonElement>('[data-testid="bot-wake-link-toggle"]')!.click());
    await act(async () => dialog.querySelector<HTMLButtonElement>('[data-testid="bot-gen-wake-link"]')!.click());

    active = false; // 对方已在网页提交
    await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    expect(dialog.querySelector('[data-testid="bot-wake-ticket-done"]')).not.toBeNull();
    expect(dialog.querySelector<HTMLInputElement>('input[aria-label="唤醒 Webhook 地址"]')!.value).toBe("https://new.example.com/wake");

    await act(async () => dialog.querySelector<HTMLButtonElement>('[data-testid="bot-regen-wake-link"]')!.click());
    await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    expect(dialog.querySelector<HTMLInputElement>('input[aria-label="一次性唤醒配置链接"]')!.value).toContain("/wake/t2");

    const save = () => act(async () => button("保存唤醒配置").click());
    const auth = () => dialog.querySelector<HTMLInputElement>('input[aria-label="唤醒 Authorization 头"]')!;
    await save();
    await act(async () => setInputValue(auth(), "Bearer next"));
    await save();
    expect(auth().value).toBe("");
    await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    await act(async () => button("清除鉴权").click());
    await save();
    expect(wakes.map((w) => [w.auth_header, w.keep_existing_auth])).toEqual([[null, true], ["Bearer next", false], [null, false]]);
  } finally {
    vi.useRealTimers();
  }
});

test("授权所有项目：无需逐个勾选，保存后包含以后新增的项目，改回时恢复逐个选择", async () => {
  await act(async () => root.render(<PrivateBots />));
  const click = (el: HTMLElement) => act(async () => el.click());
  await click([...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("连接 Bot"))!);
  const wizard = document.body.querySelector('[data-testid="bot-connect-wizard"]')!;
  const submit = [...wizard.closest("[role=dialog]")!.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("生成配对命令"))!;
  const all = wizard.querySelector<HTMLInputElement>('input[aria-label="授权所有项目"]')!;
  expect(all.checked).toBe(false);
  await click(all);
  expect(wizard.querySelectorAll(".bot-proj-item")).toHaveLength(0);
  await click(all);
  expect(wizard.querySelectorAll(".bot-proj-item")).toHaveLength(2);
  await click(all);
  expect(submit.disabled).toBe(false);
  await click(submit);
  expect(mocks.invoke).toHaveBeenCalledWith("private_bot", expect.objectContaining({
    action: "invite",
    data: expect.objectContaining({ all_projects: true, projects: [] }),
  }));
});

test("Hub 其他设备修改和清除唤醒配置时更新表单，有草稿时阻止覆盖", async () => {
  const base = mocks.invoke.getMockImplementation()!;
  let url = "https://one.example.com/";
  mocks.invoke.mockImplementation(async (cmd: string, args: { action: string }) => {
    if (args?.action === "wake_status") return { wake_configured: !!url, wake_summary: url ? { url } : null };
    const result = await base(cmd, args);
    if (args?.action === "list") result[0].mode = "hub_v2";
    return result;
  });
  vi.useFakeTimers();
  try {
    await act(async () => root.render(<PrivateBots />));
    await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="bot-wake-entry-bot-1"]')!.click());
    const field = document.querySelector<HTMLInputElement>("#bot-wake-url-input")!;
    expect(field.value).toBe(url);
    url = "";
    await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    expect(field.value).toBe("");
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(field, "https://draft.example.com/");
      field.dispatchEvent(new Event("input", { bubbles: true }));
    });
    url = "https://two.example.com/";
    await act(async () => { await vi.advanceTimersByTimeAsync(2100); });
    expect(field.value).toBe("https://draft.example.com/");
    expect(document.body.textContent).toContain("其他设备已修改唤醒配置");
    expect(field.parentElement!.querySelector("button")!.disabled).toBe(true);
  } finally {
    vi.useRealTimers();
  }
});
