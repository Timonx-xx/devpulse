// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { AutoArchiveCandidate, AutoArchivePreview } from "../src/api";
import { formatArchiveWhen, SettingsPage } from "../src/pages/SettingsPage";

const { mockApi, mockState, mockGo, mockSaveSettings, mockToast } = vi.hoisted(() => {
  const go = vi.fn();
  const saveSettings = vi.fn().mockResolvedValue(undefined);
  const toast = vi.fn();
  const state: any = {
    tasks: [],
    briefs: {},
    settings: {
      mode: "supervised",
      default_agent: "codex",
      model: null,
      effort: null,
      knowledge_off: false,
      kb_l0_max_tokens: 800,
      kb_l1_max_tokens: 400,
      auto_scaffold_kb: true,
      auto_archive_enabled: true,
      auto_archive_days: 7,
      stall_detection_enabled: true,
      readonly_wrap_up_calls: 12,
      readonly_stop_calls: 20,
      task_timeout_mins: 60,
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
    mockGo: go,
    mockSaveSettings: saveSettings,
    mockToast: toast,
    mockState: state,
    mockApi: {
      getSettings: vi.fn(),
      syncStatus: vi.fn(),
      getCloseBehavior: vi.fn(),
      autoArchivePreview: vi.fn(),
      autoArchiveRun: vi.fn(),
      updateTask: vi.fn(),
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
    go: mockGo,
    saveSettings: mockSaveSettings,
  },
  toast: mockToast,
  toastError: vi.fn(),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const MS_HOUR = 3_600_000;
const MS_DAY = 86_400_000;

const makeCandidate = (overrides: Partial<AutoArchiveCandidate>): AutoArchiveCandidate => ({
  task_id: "t-1",
  space_id: "sp-local",
  project_id: "p-1",
  project_name: "DevPulse",
  title: "修复登录态刷新",
  task_status: "done",
  workspace_mode: "worktree",
  branch: "devpulse/t-8f3a9c12",
  worktree_exists: true,
  pinned: false,
  last_activity_at: 1_700_000_000_000,
  idle_ms: 5 * MS_DAY,
  remaining_ms: 2 * MS_DAY,
  status: "upcoming",
  reason_code: null,
  reason: "2 天后自动归档并释放 worktree（分支保留）",
  dirty_count: 0,
  ...overrides,
});

const samplePreview = (): AutoArchivePreview => ({
  enabled: true,
  days: 7,
  checked_at: 1_700_000_000_000,
  ready: [
    makeCandidate({
      task_id: "t-ready-1",
      title: "清理旧日志配置",
      project_name: "DevPulse",
      branch: "devpulse/ready-abc1234",
      remaining_ms: 0,
      status: "ready",
      reason: "已闲置 8 天 · 将归档并释放 worktree（分支保留）",
    }),
    makeCandidate({
      task_id: "t-ready-2",
      title: "补充接口单测",
      project_name: null,
      branch: "devpulse/ready-def5678",
      remaining_ms: 0,
      status: "ready",
      reason: "已闲置 9 天 · 将归档并释放 worktree（分支保留）",
    }),
  ],
  upcoming: [
    makeCandidate({
      task_id: "t-up-1",
      title: "重构设置页布局",
      project_name: "核心后台",
      branch: "devpulse/up-111aaaa",
      remaining_ms: 2 * MS_DAY,
      status: "upcoming",
    }),
    makeCandidate({
      task_id: "t-up-2",
      title: "排查缓存命中率",
      project_name: "数据分析",
      branch: "devpulse/up-222bbbb",
      remaining_ms: 5 * MS_HOUR,
      status: "upcoming",
    }),
    makeCandidate({
      task_id: "t-up-3",
      title: "导出报表样式微调",
      project_name: "报表平台",
      branch: "devpulse/up-333cccc",
      remaining_ms: 4 * MS_DAY,
      status: "upcoming",
    }),
  ],
  protected: [
    makeCandidate({
      task_id: "t-prot-1",
      title: "进行中的重构任务",
      project_name: "DevPulse",
      branch: "devpulse/prot-999ffff",
      remaining_ms: 0,
      status: "protected",
      reason_code: "dirty",
      reason: "存在 3 处未提交改动，永不自动归档",
      dirty_count: 3,
    }),
  ],
});

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

const findArchiveGroup = (): HTMLElement => {
  const group = [...container.querySelectorAll("section.fg")].find(
    (s) => s.querySelector("h3")?.textContent === "会话自动归档",
  ) as HTMLElement | undefined;
  expect(group).toBeTruthy();
  return group!;
};

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mockApi.getSettings.mockResolvedValue({ ...mockState.settings });
  mockApi.syncStatus.mockResolvedValue({ conflicts: [] });
  mockApi.getCloseBehavior.mockResolvedValue("ask");
  mockApi.autoArchivePreview.mockResolvedValue(samplePreview());
  mockApi.updateTask.mockResolvedValue({});
  mockApi.basePrompt.mockResolvedValue("");
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  document.documentElement.removeAttribute("data-theme");
  vi.clearAllMocks();
});

test("默认简化视图：只露开关+大白话+天数选择+折叠摘要，无底部长说明与术语", async () => {
  await act(async () => {
    root.render(<SettingsPage />);
  });

  const group = findArchiveGroup();
  const text = group.textContent ?? "";

  // 1) 开关 + 一句大白话副文案，底部长说明已删除
  expect(text).toContain("开启会话自动归档");
  expect(text).toContain("已完成的会话闲置满 7 天后自动归档，保留分支，有未提交改动时跳过。");
  expect(group.querySelector(".fg-note")).toBeNull();

  // 2) 天数选择在默认视图可见，切换天数后大白话天数同步更新
  const btn14 = [...group.querySelectorAll("button")].find((b) => b.textContent?.trim() === "14 天") as HTMLButtonElement;
  expect(btn14).toBeTruthy();

  // 3) 归档前列表默认折叠，仅展示一行摘要「即将自动归档 5 个 · 查看」（不计受保护项）
  const summaryBtn = group.querySelector<HTMLButtonElement>(".archive-summary-btn");
  expect(summaryBtn).toBeTruthy();
  expect(summaryBtn?.getAttribute("aria-expanded")).toBe("false");
  expect(summaryBtn?.textContent).toBe("即将自动归档 5 个 · 查看");
  expect(group.querySelector(".archive-list")).toBeNull();

  // 4) 整个区域默认无术语
  expect(text).not.toMatch(/worktree|释放|置顶保护|受保护会话|游离 HEAD|devpulse\//i);

  // 点击 14 天后副文案随所选天数联动
  await act(async () => {
    btn14.click();
  });
  expect(mockSaveSettings).toHaveBeenCalledWith(expect.objectContaining({ auto_archive_days: 14 }));
  expect(group.textContent).toContain("已完成的会话闲置满 14 天后自动归档，保留分支，有未提交改动时跳过。");
});

test("展开列表去术语：只显示任务标题+项目+几天后归档+「保留」按钮，点击保留可更新列表", async () => {
  const initial = samplePreview();
  const afterKeep: AutoArchivePreview = {
    ...initial,
    upcoming: initial.upcoming.filter((c) => c.task_id !== "t-up-1"),
  };
  mockApi.autoArchivePreview
    .mockResolvedValueOnce(initial)
    .mockResolvedValueOnce(afterKeep);

  await act(async () => {
    root.render(<SettingsPage />);
  });

  const group = findArchiveGroup();
  const summaryBtn = group.querySelector<HTMLButtonElement>(".archive-summary-btn")!;

  // 点开查看列表
  await act(async () => {
    summaryBtn.click();
  });
  expect(summaryBtn.getAttribute("aria-expanded")).toBe("true");
  expect(summaryBtn.textContent).toBe("即将自动归档 5 个 · 收起");

  const items = [...group.querySelectorAll(".archive-item")];
  expect(items).toHaveLength(5);

  // 校验各条目内容：标题 + 项目 + 归档时间 + 「保留」按钮
  expect(items[0].textContent).toContain("清理旧日志配置");
  expect(items[0].textContent).toContain("DevPulse");
  expect(items[0].textContent).toContain("即将归档");

  expect(items[1].textContent).toContain("补充接口单测");
  expect(items[1].textContent).toContain("独立会话");
  expect(items[1].textContent).toContain("即将归档");

  expect(items[2].textContent).toContain("重构设置页布局");
  expect(items[2].textContent).toContain("核心后台");
  expect(items[2].textContent).toContain("2 天后归档");

  expect(items[3].textContent).toContain("排查缓存命中率");
  expect(items[3].textContent).toContain("数据分析");
  expect(items[3].textContent).toContain("5 小时后归档");

  expect(items[4].textContent).toContain("导出报表样式微调");
  expect(items[4].textContent).toContain("报表平台");
  expect(items[4].textContent).toContain("4 天后归档");

  // 展开后也不应出现任何技术术语、分支哈希或受保护项
  const expandedText = group.textContent ?? "";
  expect(expandedText).not.toMatch(/worktree|释放|置顶保护|受保护会话|游离 HEAD|devpulse\/|abc1234|111aaaa/i);
  expect(expandedText).not.toContain("进行中的重构任务");

  // 点击任务标题跳转任务详情
  const titleLink = items[2].querySelector<HTMLButtonElement>(".archive-link")!;
  await act(async () => {
    titleLink.click();
  });
  expect(mockGo).toHaveBeenCalledWith({ kind: "task", id: "t-up-1" });

  // 点击「保留」按钮（原置顶保护）
  const keepBtn = items[2].querySelector<HTMLButtonElement>(".archive-item-ops button")!;
  expect(keepBtn.textContent?.trim()).toBe("保留");
  await act(async () => {
    keepBtn.click();
  });
  expect(mockApi.updateTask).toHaveBeenCalledWith("t-up-1", { op: "pin", pinned: true });
  expect(mockToast).toHaveBeenCalledWith("已设为保留", "「重构设置页布局」将不会自动归档", "success");
  expect(group.querySelectorAll(".archive-item")).toHaveLength(4);
  expect(group.querySelector(".archive-summary-btn")?.textContent).toBe("即将自动归档 4 个 · 收起");

  // 再次点击收起
  await act(async () => {
    group.querySelector<HTMLButtonElement>(".archive-summary-btn")!.click();
  });
  expect(group.querySelector(".archive-list")).toBeNull();
  expect(group.querySelector(".archive-summary-btn")?.textContent).toBe("即将自动归档 4 个 · 查看");
});

test("空状态与深浅主题渲染：无候选时不展示折叠列表，切深浅主题正常保持结构", async () => {
  mockApi.autoArchivePreview.mockResolvedValue({
    enabled: true,
    days: 7,
    checked_at: 1_700_000_000_000,
    ready: [],
    upcoming: [],
    protected: [],
  });

  document.documentElement.setAttribute("data-theme", "light");
  await act(async () => {
    root.render(<SettingsPage />);
  });
  let group = findArchiveGroup();
  expect(group.textContent).toContain("暂无即将自动归档的会话");
  expect(group.querySelector(".archive-summary-btn")).toBeNull();

  document.documentElement.setAttribute("data-theme", "dark");
  const darkRadio = [...container.querySelectorAll('button[role="radio"]')].find((b) => b.textContent?.includes("深色")) as HTMLButtonElement;
  await act(async () => {
    darkRadio.click();
  });
  expect(document.documentElement.getAttribute("data-theme")).toBe("dark");
  group = findArchiveGroup();
  expect(group.textContent).toContain("已完成的会话闲置满 7 天后自动归档，保留分支，有未提交改动时跳过。");
});

test("formatArchiveWhen 倒计时大白话边界覆盖", () => {
  expect(formatArchiveWhen({ status: "ready", remaining_ms: 0 })).toBe("即将归档");
  expect(formatArchiveWhen({ status: "upcoming", remaining_ms: 0 })).toBe("即将归档");
  expect(formatArchiveWhen({ status: "upcoming", remaining_ms: 20 * 60_000 })).toBe("1 小时内归档");
  expect(formatArchiveWhen({ status: "upcoming", remaining_ms: 6 * MS_HOUR })).toBe("6 小时后归档");
  expect(formatArchiveWhen({ status: "upcoming", remaining_ms: 23.8 * MS_HOUR })).toBe("1 天后归档");
  expect(formatArchiveWhen({ status: "upcoming", remaining_ms: 3 * MS_DAY })).toBe("3 天后归档");
});

test("规范设置区分两类上限，并解释超时提醒", async () => {
  await act(async () => { root.render(<SettingsPage initial="prompt" />); });
  const form = container.querySelector(".set-form")!;
  expect(form.textContent).toContain("自动引用项目资料");
  expect(form.textContent).not.toMatch(/Tier|注入|档位|MCP|L[012]|熔断/);
  // 高级注入预算与高级保护参数默认折叠
  expect(form.querySelector('input[aria-label="核心内容 Token 上限"]')).toBeNull();
  expect(form.textContent).not.toContain("只提醒，不停止任务");

  await act(async () => form.querySelector<HTMLButtonElement>('[data-testid="kb-budget-toggle"]')!.click());
  await act(async () => form.querySelector<HTMLButtonElement>('[data-testid="guard-advanced-toggle"]')!.click());

  expect(form.textContent).toContain("只提醒，不停止任务");
  for (const [label, value] of [["核心内容", "800"], ["索引", "400"]]) {
    const input = form.querySelector<HTMLInputElement>(`input[aria-label="${label} Token 上限"]`);
    expect(input?.value).toBe(value);
  }
  const presetChips = [...form.querySelectorAll<HTMLButtonElement>("button.preset-chip")];
  expect(presetChips.length).toBe(6);
  const chip800 = presetChips.find((b) => b.textContent === "800");
  const chip400L1 = presetChips.filter((b) => b.textContent === "400")[1];
  expect(chip800?.classList.contains("on")).toBe(true);
  expect(chip800?.getAttribute("aria-pressed")).toBe("true");
  expect(chip400L1?.classList.contains("on")).toBe(true);
  expect(chip400L1?.getAttribute("aria-pressed")).toBe("true");
});
