// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ShortcutsDialog } from "../src/components/ShortcutsDialog";
import { SettingsPage } from "../src/pages/SettingsPage";
import { detectIsMac, formatShortcutKeys, isEditableTarget } from "../src/shortcuts";

const { mockApi, mockState, mockToast } = vi.hoisted(() => {
  const toast = vi.fn();
  const state: any = {
    tasks: [],
    briefs: {},
    settings: {
      mode: "auto",
      default_agent: "codex",
      model: null,
      effort: null,
      knowledge_off: false,
      kb_l0_max_tokens: 800,
      kb_l1_max_tokens: 400,
      auto_scaffold_kb: false,
      auto_archive_enabled: true,
      auto_archive_days: 7,
      worktree_quota_mb: 10240,
      worktree_max_count: 20,
      worktree_auto_clean_enabled: true,
      worktree_auto_clean_limit: 10,
      stall_detection_enabled: true,
      readonly_wrap_up_calls: 25,
      readonly_stop_calls: 40,
      task_timeout_mins: 20,
      extra_instructions: null,
    },
    agents: [],
    discoveredAgents: [],
    agentVersions: {},
    agentVersionsChecking: false,
    agentUpgrading: {},
    devices: {},
    deviceId: "dev-1",
    spaces: [{ id: "sp-local", kind: "local", name: "个人空间", created_at: 1, updated_at: 1 }],
    hubSpaces: [],
    activeSpaceId: "sp-local",
    projects: [],
    view: { kind: "settings" },
    details: {},
    live: {},
    unread: {},
    pendingApprovals: new Set(),
    toasts: [],
    engineMessage: null,
    feishuMentions: [],
    updateCheck: null,
    updateChecking: false,
    updateError: null,
    updateInstalling: false,
    updateInstallError: null,
    updateManualUrl: null,
    updateProgress: null,
    updateBannerHidden: false,
  };
  return {
    mockToast: toast,
    mockState: state,
    mockApi: {
      getSettings: vi.fn(),
      syncStatus: vi.fn(),
      getCloseBehavior: vi.fn(),
      autoArchivePreview: vi.fn(),
      desktopCapabilities: vi.fn(),
      getAutostart: vi.fn(),
      setAutostart: vi.fn(),
      getNotificationsEnabled: vi.fn(),
      setNotificationsEnabled: vi.fn(),
      notifyTest: vi.fn(),
      basePrompt: vi.fn(),
    },
  };
});

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));
vi.mock("../src/api", async (orig) => {
  const actual = await orig<typeof import("../src/api")>();
  return { ...actual, api: mockApi };
});
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  actions: {
    go: vi.fn(),
    saveSettings: vi.fn().mockResolvedValue(undefined),
  },
  toast: mockToast,
  toastError: vi.fn(),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mockApi.getSettings.mockResolvedValue({ ...mockState.settings });
  mockApi.syncStatus.mockResolvedValue({ conflicts: [] });
  mockApi.getCloseBehavior.mockResolvedValue("minimize");
  mockApi.autoArchivePreview.mockResolvedValue({
    enabled: true,
    days: 7,
    checked_at: Date.now(),
    ready: [],
    upcoming: [],
    protected: [],
  });
  mockApi.desktopCapabilities.mockResolvedValue({
    os: "windows",
    tray_ready: true,
    notifications_enabled: true,
    aumid_registered: true,
    autostart: { enabled: false, start_minimized: true, supported: true, mechanism: "Windows HKCU Run" },
    dpi_awareness: "PerMonitorV2",
    scale_factor: 1.5,
  });
  mockApi.getAutostart.mockResolvedValue({
    enabled: false,
    start_minimized: true,
    supported: true,
    mechanism: "Windows HKCU Run",
  });
  mockApi.setAutostart.mockResolvedValue({
    enabled: true,
    start_minimized: true,
    supported: true,
    mechanism: "Windows HKCU Run",
  });
  mockApi.getNotificationsEnabled.mockResolvedValue(true);
  mockApi.setNotificationsEnabled.mockResolvedValue(false);
  mockApi.notifyTest.mockResolvedValue(undefined);
  mockApi.basePrompt.mockResolvedValue("");
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("快捷键格式化按 Windows/macOS 正确区分 Ctrl 与 ⌘，并识别输入焦点", () => {
  expect(detectIsMac("windows")).toBe(false);
  expect(detectIsMac("macos")).toBe(true);
  expect(formatShortcutKeys(["Mod", "N"], false)).toEqual(["Ctrl", "N"]);
  expect(formatShortcutKeys(["Mod", "N"], true)).toEqual(["⌘", "N"]);
  expect(formatShortcutKeys(["Mod", "Alt", "K"], true)).toEqual(["⌘", "⌥", "K"]);

  const input = document.createElement("input");
  const div = document.createElement("div");
  expect(isEditableTarget(input)).toBe(true);
  expect(isEditableTarget(div)).toBe(false);
});

test("ShortcutsDialog 按 Windows 平台展示完整快捷键清单并支持关闭", async () => {
  const onClose = vi.fn();
  await act(async () => {
    root.render(<ShortcutsDialog os="windows" onClose={onClose} />);
  });
  const text = document.body.textContent ?? "";
  expect(text).toContain("快捷键清单");
  expect(text).toContain("Windows / Linux");
  expect(text).toContain("新建任务");
  expect(text).toContain("Ctrl");
  expect(text).toContain("托盘左键");

  const okBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.trim() === "知道了")!;
  await act(async () => okBtn.click());
  expect(onClose).toHaveBeenCalledTimes(1);
});

test("设置页外观与常规展示 Windows 托盘/通知/开机自启/高DPI状态与快捷键清单入口", async () => {
  const openShortcutsSpy = vi.fn();
  window.addEventListener("dp-open-shortcuts", openShortcutsSpy);

  await act(async () => {
    root.render(<SettingsPage initial="general" />);
  });

  const text = container.textContent ?? "";
  expect(text).toContain("桌面集成与快捷键");
  expect(text).toContain("Windows HKCU Run");
  expect(text).toContain("托盘已就绪");
  expect(text).toContain("高 DPI：PerMonitorV2 · 150%");

  // 切换开机自启开关
  const autoSwitch = container.querySelector<HTMLInputElement>('input[aria-label="开机自动启动"]')!;
  expect(autoSwitch.checked).toBe(false);
  await act(async () => {
    autoSwitch.click();
  });
  expect(mockApi.setAutostart).toHaveBeenCalledWith(true, true);

  // 发送测试通知
  const testNotifyBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("发送测试通知"))!;
  await act(async () => {
    testNotifyBtn.click();
  });
  expect(mockApi.notifyTest).toHaveBeenCalledTimes(1);

  // 打开快捷键清单
  const shortcutsBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("查看快捷键清单"))!;
  await act(async () => {
    shortcutsBtn.click();
  });
  expect(openShortcutsSpy).toHaveBeenCalledTimes(1);

  window.removeEventListener("dp-open-shortcuts", openShortcutsSpy);
});
