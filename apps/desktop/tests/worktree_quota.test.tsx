// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { WorktreeQuotaStatus } from "../src/api";
import { SettingsPage } from "../src/pages/SettingsPage";

const { mockApi, mockState, mockSaveSettings, mockToast, mockConfirm } = vi.hoisted(() => {
  const saveSettings = vi.fn().mockResolvedValue(undefined);
  const toast = vi.fn();
  const confirm = vi.fn().mockResolvedValue(true);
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
    view: { kind: "settings", pane: "storage" },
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
    mockSaveSettings: saveSettings,
    mockToast: toast,
    mockConfirm: confirm,
    mockState: state,
    mockApi: {
      getSettings: vi.fn(),
      syncStatus: vi.fn(),
      storageInfo: vi.fn(),
      storageSetExecDir: vi.fn(),
      worktreeQuotaStatus: vi.fn(),
      worktreeQuotaClean: vi.fn(),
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
    saveSettings: mockSaveSettings,
    refresh: vi.fn(),
  },
  toast: mockToast,
  toastError: vi.fn(),
}));
vi.mock("../src/components/Modals", () => ({
  confirmDialog: (...args: unknown[]) => mockConfirm(...args),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const overQuotaStatus: WorktreeQuotaStatus = {
  quota_mb: 2048,
  quota_bytes: 2048 * 1024 * 1024,
  used_bytes: 2600 * 1024 * 1024,
  worktree_count: 12,
  max_count: 10,
  auto_clean_enabled: true,
  auto_clean_limit: 5,
  over_quota: true,
  over_count: true,
  reclaimable_bytes: 900 * 1024 * 1024,
  reclaimable_count: 4,
  checked_at: Date.now(),
  entries: [
    {
      task_id: "t-old",
      title: "历史需求修复",
      project_name: "DevPulse",
      path: "/tmp/wt-old",
      branch: "devpulse/old",
      bytes: 500 * 1024 * 1024,
      files: 120,
      last_activity_at: Date.now() - 86_400_000 * 5,
      archived: false,
      orphan: false,
      reclaimable: true,
      protected_reason: null,
    },
    {
      task_id: "t-dirty",
      title: "进行中重构",
      project_name: "DevPulse",
      path: "/tmp/wt-dirty",
      branch: "devpulse/dirty",
      bytes: 400 * 1024 * 1024,
      files: 80,
      last_activity_at: Date.now() - 86_400_000,
      archived: false,
      orphan: false,
      reclaimable: false,
      protected_reason: "存在 2 处未提交改动，永不自动归档",
    },
  ],
};

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mockApi.getSettings.mockResolvedValue({ ...mockState.settings });
  mockApi.syncStatus.mockResolvedValue({ conflicts: [] });
  mockApi.storageInfo.mockResolvedValue({
    data_dir: "/tmp/dp",
    default_dir: "/tmp/dp",
    configured_dir: null,
    from_env: false,
    on_c_drive: false,
    should_prompt_location: false,
    suggested_dir: null,
    usage: { total_bytes: 3000 * 1024 * 1024, total_files: 300, db_bytes: 1024, worktrees_bytes: 2600 * 1024 * 1024, attachments_bytes: 0, other_bytes: 0 },
    data_only_bytes: 1024,
    data_only_files: 3,
    exec_dir: "/tmp/dp",
    exec_configured: false,
    suggested_exec_dir: null,
    exec_roots: [{ dir: "/tmp/dp", current: true, available: true, bytes: 2600 * 1024 * 1024, files: 297, worktrees_bytes: 2600 * 1024 * 1024 }],
  });
  mockApi.worktreeQuotaStatus.mockResolvedValue(overQuotaStatus);
  mockApi.worktreeQuotaClean.mockResolvedValue({
    cleaned_count: 2,
    freed_bytes: 700 * 1024 * 1024,
    cleaned_task_ids: ["t-old"],
    cleaned_paths: ["/tmp/wt-old"],
    skipped: [],
    errors: [],
    before_bytes: 2600 * 1024 * 1024,
    after_bytes: 1900 * 1024 * 1024,
    hit_clean_limit: false,
  });
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("数据目录页展示 worktree 磁盘配额、数量与单次清理上限设置，并支持按配额立即清理", async () => {
  await act(async () => {
    root.render(<SettingsPage initial="storage" />);
  });

  const text = container.textContent ?? "";
  expect(text).toContain("工作区磁盘配额与自动清理");
  expect(text).toContain("已超上限");
  expect(text).toContain("12 / 10 个工作区");

  // 切换磁盘配额预设为 5 GB
  const btn5g = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "5 GB")!;
  await act(async () => {
    btn5g.click();
  });
  expect(mockSaveSettings).toHaveBeenCalledWith(expect.objectContaining({ worktree_quota_mb: 5120 }));

  // 切换数量上限为 50 个
  const btn50 = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "50 个")!;
  await act(async () => {
    btn50.click();
  });
  expect(mockSaveSettings).toHaveBeenCalledWith(expect.objectContaining({ worktree_max_count: 50 }));

  // 展开明细看到可回收与受保护状态
  const detailBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("查看明细"))!;
  await act(async () => {
    detailBtn.click();
  });
  expect(container.textContent).toContain("历史需求修复");
  expect(container.textContent).toContain("可回收");
  expect(container.textContent).toContain("进行中重构");
  expect(container.textContent).toContain("受保护");

  // 点击立即按配额清理
  const cleanBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("立即按配额清理"))!;
  await act(async () => {
    cleanBtn.click();
  });
  expect(mockConfirm).toHaveBeenCalledTimes(1);
  expect(mockApi.worktreeQuotaClean).toHaveBeenCalledTimes(1);
  expect(mockToast).toHaveBeenCalledWith("已清理 2 个工作区", expect.stringContaining("释放"), "success");
});

test("执行区目录与数据目录分开显示，选择后只提示影响新任务，旧位置单列占用", async () => {
  const { open } = await import("@tauri-apps/plugin-dialog");
  vi.mocked(open).mockResolvedValue("/mnt/work" as never);
  mockApi.storageSetExecDir.mockResolvedValue({
    ...(await mockApi.storageInfo()),
    exec_dir: "/mnt/work",
    exec_configured: true,
    exec_roots: [
      { dir: "/mnt/work", current: true, available: true, bytes: 0, files: 0, worktrees_bytes: 0 },
      { dir: "/tmp/dp", current: false, available: true, bytes: 2600 * 1024 * 1024, files: 297, worktrees_bytes: 2600 * 1024 * 1024 },
    ],
  });
  await act(async () => { root.render(<SettingsPage initial="storage" />); });
  const group = (title: string) => [...container.querySelectorAll(".fg")].find((g) => g.querySelector("h3")?.textContent === title)!;
  expect(group("数据目录").textContent).toContain("3 个文件");
  expect(group("执行区目录").textContent).toContain("跟随数据目录");
  expect(group("执行区目录").textContent).not.toContain("旧位置");

  await act(async () => { [...group("执行区目录").querySelectorAll("button")].find((b) => b.textContent === "选择目录…")!.click(); });
  expect(mockApi.storageSetExecDir).toHaveBeenCalledWith("/mnt/work");
  expect(mockToast).toHaveBeenCalledWith("执行区目录已更换", expect.stringContaining("已有任务留在原处"), "success");
  expect(group("执行区目录").querySelector("code")!.textContent).toBe("/mnt/work");
  expect(group("执行区目录").textContent).toContain("旧位置");
});
