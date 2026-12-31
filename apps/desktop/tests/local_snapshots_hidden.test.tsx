// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

import { api, type HubSpaceState, type Space, type TaskDetail } from "../src/api";
import { SearchPanel } from "../src/components/SearchPanel";
import { Sidebar } from "../src/components/Sidebar";
import { EXPERT_FLAG_META } from "../src/expertMode";
import { LOCAL_SNAPSHOTS_ENABLED } from "../src/localSnapshots";
import { CapsulesPage, loadLocalCapsules, startCapsuleFromTask } from "../src/pages/CapsulesPage";
import { SettingsPage } from "../src/pages/SettingsPage";
import { shortcutGroups } from "../src/shortcuts";
import { actions, getState } from "../src/store";

let el: HTMLDivElement;
let root: Root;

const localSnapSample = [
  {
    id: "local-1",
    no: 1,
    title: "接力：历史本机快照",
    category: "relay",
    body: "旧快照正文",
    project_remote: null,
    task_title: null,
    context: null,
    created_at: 1,
    updated_at: Date.now(),
  },
];

const setupSpaces = async (mode: "local" | "team_connected" | "team_offline") => {
  const spaces: Space[] = [
    { id: "sp-local", name: "个人空间", kind: "local", hub_url: null, rev: 1, created_at: 1, updated_at: 1 },
    { id: "sp-team", name: "研发团队", kind: "team", hub_url: "https://hub.example.com", rev: 1, created_at: 1, updated_at: 1 },
  ];
  const hubSpaces: HubSpaceState[] =
    mode === "local"
      ? []
      : [
          {
            space_id: "sp-team",
            team_id: "team-1",
            name: "研发团队",
            url: "https://hub.example.com",
            connected: mode === "team_connected",
            require_commit_hook: false,
            user: { id: "u1", username: "me", display_name: "我", role: "member" },
          } as HubSpaceState,
        ];
  vi.spyOn(api, "listSpaces").mockResolvedValue(spaces);
  vi.spyOn(api, "hubSpaces").mockResolvedValue(hubSpaces);
  vi.spyOn(api, "listProjects").mockResolvedValue([]);
  vi.spyOn(api, "listTasks").mockResolvedValue([]);
  vi.spyOn(api, "pendingApprovals").mockResolvedValue([]);
  vi.spyOn(api, "taskBriefs").mockResolvedValue([]);
  vi.spyOn(api, "taskGitMarks").mockResolvedValue({});
  vi.spyOn(api, "hubSyncProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubStreamStatus").mockResolvedValue([]);
  vi.spyOn(api, "capsuleQueue").mockResolvedValue([]);
  vi.spyOn(api, "feishuMentionSources").mockResolvedValue([]);
  vi.spyOn(api, "feishuAppLink").mockResolvedValue({ state: "none" } as any);
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "getSettings").mockResolvedValue({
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
  } as any);
  vi.spyOn(api, "syncStatus").mockResolvedValue({ conflicts: [], devices: {} } as any);
  vi.spyOn(api, "getCloseBehavior").mockResolvedValue("ask");
  vi.spyOn(api, "autoArchivePreview").mockResolvedValue({
    enabled: true,
    days: 7,
    checked_at: Date.now(),
    ready: [],
    upcoming: [],
    protected: [],
  } as any);
  vi.spyOn(api, "desktopCapabilities").mockResolvedValue({
    autostart_supported: false,
    notifications_supported: false,
  } as any);
  vi.spyOn(api, "hub").mockImplementation(async (_m: string, path: string) => {
    if (path.startsWith("/api/capsules")) return { capsules: [] };
    if (path === "/api/contacts") return { users: [{ id: "u2", username: "bob", display_name: "同事乙", disabled: false }] };
    if (path === "/api/projects") return { projects: [] };
    if (path === "/api/store/items") return { items: [], has_more: false };
    return {};
  });

  await actions.refresh();
  actions.selectSpace(mode === "local" ? "sp-local" : "sp-team", { kind: "overview" });
};

beforeEach(() => {
  localStorage.clear();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});

test("代码级开关默认关闭且保留底层本机快照读取函数", () => {
  expect(LOCAL_SNAPSHOTS_ENABLED).toBe(false);
  localStorage.setItem("dp.localCapsules.v1", JSON.stringify(localSnapSample));
  expect(loadLocalCapsules()).toHaveLength(1);
  expect(loadLocalCapsules()[0].title).toBe("接力：历史本机快照");
});

test("个人空间彻底隐藏侧栏快照入口并拦截胶囊路由与任务发起快照", async () => {
  await setupSpaces("local");
  await act(async () => root.render(<Sidebar />));
  const navTexts = [...el.querySelectorAll(".nav-l")].map((n) => n.textContent);
  expect(navTexts).not.toContain("更多");
  expect(navTexts).not.toContain("本机快照");
  expect(navTexts).not.toContain("协作胶囊");

  actions.go({ kind: "capsules" });
  expect(getState().view.kind).toBe("overview");

  startCapsuleFromTask({ task: { id: "t1", title: "测试任务" } } as TaskDetail, null);
  expect(getState().view.kind).toBe("overview");
});

test("团队空间胶囊页与新建弹窗隐藏本机快照 Tab 与仅存本机开关，切换回个人空间自动退出胶囊页", async () => {
  localStorage.setItem("dp.localCapsules.v1", JSON.stringify(localSnapSample));
  await setupSpaces("team_connected");
  actions.go({ kind: "capsules", localId: "local-1" });
  expect(getState().view).toEqual({ kind: "capsules", localId: undefined });

  await act(async () => root.render(<CapsulesPage openLocal="local-1" />));
  expect(el.textContent).not.toContain("本机快照");
  expect(el.textContent).not.toContain("历史本机快照");

  const newBtn = [...el.querySelectorAll("button")].find((b) => b.textContent?.includes("提单或发送胶囊")) as HTMLButtonElement;
  expect(newBtn).toBeTruthy();
  await act(async () => newBtn.click());
  expect(document.body.textContent).not.toContain("仅存本机");
  expect(document.body.textContent).not.toContain("本机快照");
  expect(document.body.textContent).toContain("请联系管理员创建团队项目后再提单或发送胶囊");

  // 切回个人空间后自动退出协作胶囊页
  actions.selectSpace("sp-local");
  expect(getState().view.kind).toBe("overview");
});

test("全局搜索不展示历史本机快照记录", async () => {
  localStorage.setItem("dp.localCapsules.v1", JSON.stringify(localSnapSample));
  await setupSpaces("local");
  await act(async () => root.render(<SearchPanel onClose={() => {}} />));
  await act(async () => { await Promise.resolve(); });
  expect(document.body.textContent).not.toContain("历史本机快照");
  expect(document.body.textContent).not.toContain("本机快照");
});

test("设置页、专家模式与快捷键说明均不开放本机快照入口", async () => {
  await setupSpaces("local");
  expect(EXPERT_FLAG_META.some((f) => f.label.includes("快照") || f.desc.includes("快照"))).toBe(false);
  for (const mac of [true, false]) {
    const desc = shortcutGroups(mac)
      .flatMap((g) => g.items)
      .find((i) => i.id === "nav_views")?.desc;
    expect(desc).not.toContain("快照");
    expect(desc).toContain("协作胶囊");
  }
  await act(async () => root.render(<SettingsPage initial="general" />));
  expect(el.textContent).not.toContain("本机快照");
});
