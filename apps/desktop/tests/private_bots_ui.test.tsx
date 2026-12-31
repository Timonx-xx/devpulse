// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { PrivateBots } from "../src/components/PrivateBots";
import { SettingsPage } from "../src/pages/SettingsPage";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  toast: vi.fn(),
  toastError: vi.fn(),
  refreshAgents: vi.fn(),
  scanAgents: vi.fn().mockResolvedValue([]),
  checkAgentVersions: vi.fn().mockResolvedValue({}),
  saveSettings: vi.fn().mockResolvedValue(undefined),
  confirmDialog: vi.fn().mockResolvedValue(true),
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
  openUrl: vi.fn(),
}));

vi.mock("../src/store", () => {
  const state = {
    projects: [
      { id: "p-1", name: "miaomo-demo", local_path: "/Users/dev/code/miaomo-demo" },
      { id: "p-2", name: "billing-api", local_path: "/Users/dev/code/billing-api" },
    ],
    spaces: [{ id: "sp-team", kind: "team", name: "研发团队" }],
    discoveredAgents: [],
    agentProbes: {},
    agentVersions: {},
    agentVersionsChecking: false,
    agentUpgrading: {},
    agents: [],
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

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mocks.invoke.mockImplementation(async (cmd: string, payload?: { action?: string }) => {
    if (cmd === "private_bot") {
      if (payload?.action === "list") {
        return [
          {
            id: "bot-1",
            enabled: 1,
            endpoint: "127.0.0.1",
            wake_configured: false,
            profile: { name: "QA-Bot", sub_roles: ["ops"] },
            projects: [{ id: "p-1", remote: 0 }],
          },
        ];
      }
      if (payload?.action === "invite") {
        return "miaomo-bot pair http://127.0.0.1:17880/api/bot/v1 --bot b1 --ticket dpp_abc --peer-key pk1";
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
  // Agent 页不再渲染 Bot 绑定表单
  expect(container.querySelector(".bot-page")).toBeNull();

  // 切换到 Bot 入口后渲染独立 Bot 权限隔离页
  const botNav = [...container.querySelectorAll<HTMLButtonElement>(".set-nav button")].find((b) =>
    b.textContent?.includes("Bot"),
  )!;
  await act(async () => botNav.click());
  expect(container.querySelector(".set-form h2")?.textContent).toBe("Bot");
  expect(container.querySelector(".bot-page")).not.toBeNull();
});

test("Bot 页默认直连不露 127.0.0.1、项目白名单展示项目名与路径、开关用人话且高级项默认折叠", async () => {
  await act(async () => {
    root.render(<PrivateBots />);
  });

  // 默认界面完全不暴露 127.0.0.1
  expect(container.textContent).not.toContain("127.0.0.1");
  expect(container.querySelector('input[aria-label="本机网卡 IPv4"]')).toBeNull();

  // 清晰项目白名单列表：项目名 + 路径 + 勾选框
  const projItems = [...container.querySelectorAll(".bot-proj-item")];
  expect(projItems).toHaveLength(2);
  expect(projItems[0].textContent).toContain("miaomo-demo");
  expect(projItems[0].textContent).toContain("/Users/dev/code/miaomo-demo");
  expect(projItems[1].textContent).toContain("billing-api");
  expect(projItems[1].textContent).toContain("/Users/dev/code/billing-api");

  // 反向派活改为人话，并明示审批留在桌面
  const localTaskSwitch = container.querySelector<HTMLInputElement>('input[aria-label="允许 Bot 在本机开任务"]');
  expect(localTaskSwitch).not.toBeNull();
  expect(localTaskSwitch!.checked).toBe(false);
  expect(container.textContent).toContain("审批始终留在桌面由你确认");
  expect(container.textContent).not.toContain("允许反向派活");

  // 高级操作默认折叠，展开后可见配置唤醒与禁用的测试按钮（B7 回归）
  expect([...container.querySelectorAll("button")].find((b) => b.textContent === "测试")).toBeUndefined();
  const cardAdvBtn = [...container.querySelectorAll<HTMLButtonElement>(".bot-card-adv button.bot-adv-toggle")][0];
  await act(async () => cardAdvBtn.click());
  const testBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "测试")!;
  expect(testBtn.disabled).toBe(true);
  expect(testBtn.title).toContain("尚未配置唤醒");

  // 高级连接选项默认折叠，展开后可选局域网并输入地址
  const connAdvBtn = [...container.querySelectorAll<HTMLButtonElement>(".bot-adv-section button.bot-adv-toggle")][0];
  await act(async () => connAdvBtn.click());
  expect(container.textContent).toContain("连接方式");

  // 勾选白名单项目后默认直连绑定，后台静默传 127.0.0.1 且展示 miaomo-bot 配对命令
  const projCheckbox = projItems[0].querySelector<HTMLInputElement>('input[type="checkbox"]')!;
  await act(async () => projCheckbox.click());
  const bindBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find(
    (b) => b.textContent === "绑定私人 Bot",
  )!;
  await act(async () => bindBtn.click());

  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "invite",
      data: expect.objectContaining({
        projects: ["p-1"],
        remote: false,
        host: "127.0.0.1",
        space: null,
      }),
    }),
  );

  const guideBox = container.querySelector("[data-testid=bot-guide-box]");
  expect(guideBox).not.toBeNull();
  const ta = guideBox!.querySelector<HTMLTextAreaElement>("textarea.bot-guide-cmd")!;
  expect(ta.value).toContain("miaomo-bot pair ");
  expect(ta.value).not.toContain("devpulse-bot pair");
});

test("Bot 支持修改项目白名单、开关本机开任务以及确认后吊销", async () => {
  await act(async () => {
    root.render(<PrivateBots />);
  });

  // 点修改权限：回显已授权白名单 p-1，再追加 p-2 并打开「允许 Bot 在本机开任务」
  const editBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "修改权限")!;
  await act(async () => editBtn.click());

  const checkboxes = [...container.querySelectorAll<HTMLInputElement>('.bot-proj-item input[type="checkbox"]')];
  expect(checkboxes[0].checked).toBe(true);
  expect(checkboxes[1].checked).toBe(false);
  await act(async () => checkboxes[1].click());

  const localSwitch = container.querySelector<HTMLInputElement>('input[aria-label="允许 Bot 在本机开任务"]')!;
  await act(async () => localSwitch.click());

  const saveBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "保存权限")!;
  await act(async () => saveBtn.click());

  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "permissions",
      data: expect.objectContaining({
        id: "bot-1",
        projects: ["p-1", "p-2"],
        remote: true,
      }),
    }),
  );

  // 点吊销：弹出确认后调用 revoke
  const revokeBtn = [...container.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent === "吊销")!;
  await act(async () => revokeBtn.click());

  expect(mocks.confirmDialog).toHaveBeenCalled();
  expect(mocks.invoke).toHaveBeenCalledWith(
    "private_bot",
    expect.objectContaining({
      action: "revoke",
      data: expect.objectContaining({ id: "bot-1" }),
    }),
  );
});
