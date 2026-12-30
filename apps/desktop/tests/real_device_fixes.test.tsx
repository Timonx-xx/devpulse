// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { KbEntry, KbHealth, KbProgressEvent, ModelInfo, ProjectHookStatus, ProjectView } from "../src/api";
import { CapsuleContextCard } from "../src/components/CapsuleCard";
import { KbHealthPanel } from "../src/components/KbHealthPanel";
import { AgentPicker, ModelPicker, invalidateModelsCache } from "../src/components/ModelPicker";
import { Sidebar } from "../src/components/Sidebar";
import { applyFreshnessUpdates, clearKbCache, getCachedKbSnapshot, patchCachedKbFreshness, setCachedKbHealth, setCachedKbSnapshot } from "../src/kbCache";
import { resolvePreviewLocalProject } from "../src/pages/CapsulesPage";
import { CommitHooksSection, SettingsPage } from "../src/pages/SettingsPage";
import { groupProjectHooks } from "../src/projects";

const { mockApi, kbProgressListeners, mockState, mockGo } = vi.hoisted(() => {
  const listeners: ((ev: KbProgressEvent) => void)[] = [];
  const go = vi.fn();
  const state: any = {
    tasks: [],
    briefs: {},
    settings: {
      default_agent: "codex",
      model: null,
      effort: null,
      knowledge_off: false,
      auto_archive_enabled: true,
      auto_archive_days: 7,
      extra_instructions: null,
    },
    agents: [
      { id: "codex", name: "Codex", vendor: "OpenAI", driver: "codex_app_server", enabled: true, custom_models: [] },
      { id: "antigravity", name: "Antigravity", vendor: "Google", driver: "acp", enabled: true, custom_models: [] },
    ],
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
    view: { kind: "overview" },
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
    kbProgressListeners: listeners,
    mockGo: go,
    mockState: state,
    mockApi: {
      kbHealth: vi.fn(),
      gitHookListAll: vi.fn(),
      gitHookSet: vi.fn(),
      getSettings: vi.fn(),
      syncStatus: vi.fn(),
      getCloseBehavior: vi.fn(),
      autoArchivePreview: vi.fn(),
      agentModels: vi.fn(),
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
  return {
    ...actual,
    api: mockApi,
    onKbProgress: (cb: (ev: KbProgressEvent) => void) => {
      kbProgressListeners.push(cb);
      return Promise.resolve(() => {
        const idx = kbProgressListeners.indexOf(cb);
        if (idx >= 0) kbProgressListeners.splice(idx, 1);
      });
    },
  };
});
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(mockState),
  getState: () => mockState,
  onPulse: () => () => {},
  activeSpaceOf: (s: any) => s.spaces.find((x: any) => x.id === s.activeSpaceId) ?? s.spaces[0],
  feishuEntryVisible: () => false,
  activeTeamOf: (s: any) => {
    const sp = s.spaces.find((x: any) => x.id === s.activeSpaceId);
    return sp?.kind === "team" ? s.hubSpaces.find((h: any) => h.space_id === sp.id) ?? null : null;
  },
  localSpaceOf: (s: any) => s.spaces.find((x: any) => x.kind === "local"),
  scopedProjectsOf: (s: any) => s.projects,
  scopedTasksOf: (s: any) => s.tasks,
  actions: {
    go: mockGo,
    saveSettings: vi.fn().mockResolvedValue(undefined),
    selectSpace: vi.fn(),
    enterNewTeamConnect: vi.fn(),
    refreshProjects: vi.fn().mockResolvedValue(undefined),
    checkUpdate: vi.fn().mockResolvedValue(null),
  },
  toast: vi.fn(),
  toastError: vi.fn(),
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const makeProj = (id: string, name: string, extra: Partial<ProjectView> = {}): ProjectView => ({
  id,
  name,
  space_id: "sp-local",
  remote_url: null,
  created_at: 1,
  updated_at: 1,
  rev: 1,
  local_path: null,
  ...extra,
});

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  kbProgressListeners.length = 0;
  clearKbCache();
  invalidateModelsCache();
  localStorage.clear();
  mockState.projects = [];
  mockState.tasks = [];
  mockState.view = { kind: "overview" };
  mockApi.getSettings.mockResolvedValue(mockState.settings);
  mockApi.syncStatus.mockResolvedValue({ conflicts: [] });
  mockApi.getCloseBehavior.mockResolvedValue("ask");
  mockApi.autoArchivePreview.mockResolvedValue({ days: 7, ready: [], upcoming: [], protected: [] });
  mockApi.basePrompt.mockResolvedValue("");
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("① 知识库缓存与分批保鲜进度：健康度首屏先出已有缓存并随批次更新", async () => {
  const baseEntry: KbEntry = {
    path: "docs/a.md",
    root: "docs",
    source_kind: "docs",
    scope: "",
    title: "A",
    category: "guide",
    policy: "normal",
    weight: 1,
    tags: [],
    covers: ["src/a.rs"],
    inferred: false,
    summary: "",
    updated_at: 1,
    verified: null,
    freshness: { state: "unknown", changed: [] },
    api: null,
  };
  setCachedKbSnapshot("p-big", [], {
    docs: {
      has_docs_dir: true,
      has_ai_dir: false,
      has_kb_dirs: true,
      has_overview: true,
      has_changelog: false,
      has_agents_md: false,
      has_agent_rules: false,
      has_sop: false,
      kb_roots: [],
      files: ["docs/a.md"],
    },
    entries: [baseEntry],
    freshness_ready: false,
    processed: 0,
    total: 718,
  });
  const patched = patchCachedKbFreshness(
    "p-big",
    [],
    [{ path: "docs/a.md", freshness: { state: "stale", changed: ["src/a.rs"] } }],
    128,
    718,
    false,
  );
  expect(patched?.entries[0].freshness.state).toBe("stale");
  expect(getCachedKbSnapshot("p-big")?.processed).toBe(128);
  expect(applyFreshnessUpdates([baseEntry], [{ path: "docs/a.md", freshness: { state: "fresh", changed: [] } }])[0].freshness.state).toBe("fresh");

  const cachedHealth: KbHealth = {
    total: 718,
    api_entries: 0,
    categories: [{ category: "guide", count: 718, stale: 0 }],
    fresh: 100,
    stale: 0,
    unlinked: 618,
    unknown: 0,
    modules: null,
    refs: [],
    unreferenced: 718,
    long_docs: [],
  };
  const updatedHealth: KbHealth = { ...cachedHealth, stale: 12, fresh: 88, categories: [{ category: "guide", count: 718, stale: 12 }] };
  setCachedKbHealth("p-big", cachedHealth);

  let resolveReq!: (v: KbHealth) => void;
  mockApi.kbHealth.mockImplementationOnce(() => new Promise<KbHealth>((r) => { resolveReq = r; })).mockResolvedValue(updatedHealth);

  await act(async () => {
    root.render(<KbHealthPanel projectId="p-big" version={1} onOpenDoc={vi.fn()} onShowCategory={vi.fn()} />);
  });
  // 首屏不显示「统计中…」，直接展示已有缓存的 718 篇数据并提示后台刷新
  expect(container.textContent).toContain("718");
  expect(container.textContent).not.toContain("统计中…");
  expect(container.textContent).toContain("已先展示已有数据");

  // 推送分批进度事件
  await act(async () => {
    kbProgressListeners.forEach((fn) =>
      fn({
        project_id: "p-big",
        extra_project_ids: [],
        stage: "freshness",
        processed: 256,
        total: 718,
        freshness_ready: false,
      }),
    );
  });
  expect(container.textContent).toContain("256/718");

  await act(async () => {
    resolveReq(updatedHealth);
  });
  expect(container.textContent).toContain("12 篇需复核");
});

test("② 设置页 pre-commit 钩子列表同目录项目统一去重合并为一条并带本地/团队徽标", async () => {
  const team = makeProj("team", "示例项目", {
    space_id: "sp-team",
    hub_project_id: "hub-1",
    local_path: "E:/code/demo-project",
  });
  const mine = makeProj("mine", "demo-project", {
    space_id: "sp-local",
    local_path: "E:\\code\\demo-project\\",
    group_id: "team",
  });
  mockState.projects = [mine, team];

  const hookItems: ProjectHookStatus[] = [
    {
      project_id: "mine",
      project_name: "demo-project",
      space_id: "sp-local",
      space_name: "个人空间",
      is_team: false,
      local_path: "E:\\code\\demo-project\\",
      status: { installed: true, enabled: true, enforced_by_team: false, can_disable: true, hooks_path: ".githooks", prev_hooks_path: null, chained_user_hook: false, chained_targets: [], binary_path: null, message: "已启用" },
    },
    {
      project_id: "team",
      project_name: "示例项目",
      space_id: "sp-team",
      space_name: "示例团队",
      is_team: true,
      local_path: "E:/code/demo-project",
      status: { installed: true, enabled: true, enforced_by_team: true, can_disable: false, hooks_path: ".githooks", prev_hooks_path: null, chained_user_hook: false, chained_targets: [], binary_path: null, message: "已启用" },
    },
  ];

  const merged = groupProjectHooks(hookItems, [mine, team]);
  expect(merged).toHaveLength(1);
  expect(merged[0].project_id).toBe("team");
  expect(merged[0].project_name).toBe("示例项目");
  expect(merged[0].badges).toEqual(["本地", "团队"]);
  expect(merged[0].status.enforced_by_team).toBe(true);
  expect(merged[0].status.can_disable).toBe(false);

  mockApi.gitHookListAll.mockResolvedValue(hookItems);
  await act(async () => {
    root.render(<CommitHooksSection />);
  });
  expect(container.querySelectorAll(".hook-row")).toHaveLength(1);
  expect(container.textContent).toContain("示例项目");
  expect(container.querySelector(".hook-row small")!.textContent).toContain("本地、团队 · ");
  expect(container.textContent).toContain("团队强制");
});

test("③ 设置页重开回到首项「外观与常规」，显式指定子页仍直达", async () => {
  await act(async () => {
    root.render(<SettingsPage />);
  });
  expect(container.querySelector(".set-form h2")?.textContent).toBe("外观与常规");

  // 切换到「规范与知识库」
  const promptBtn = [...container.querySelectorAll(".set-nav button")].find((b) => b.textContent?.includes("规范与知识库")) as HTMLButtonElement;
  await act(async () => {
    promptBtn.click();
  });
  expect(container.querySelector(".set-form h2")?.textContent).toBe("规范与知识库");

  // 模拟离开设置页再重新打开
  await act(async () => root.unmount());
  root = createRoot(container);
  await act(async () => {
    root.render(<SettingsPage />);
  });
  expect(container.querySelector(".set-form h2")?.textContent).toBe("外观与常规");

  // 显式指定 initial 时仍直达目标子页
  await act(async () => {
    root.render(<SettingsPage initial="projects" />);
  });
  expect(container.querySelector(".set-form h2")?.textContent).toBe("项目");
});

test("追加① 个人空间左栏「更多」里有本机快照并可直达快照页", async () => {
  await act(async () => {
    root.render(<Sidebar />);
  });
  const more = [...container.querySelectorAll(".nav-list button")].find((b) => b.textContent?.includes("更多")) as HTMLButtonElement;
  await act(async () => more.click());
  const btn = [...document.querySelectorAll(".menu button")].find((b) => b.textContent?.includes("本机快照")) as HTMLButtonElement;
  expect(btn).toBeTruthy();
  await act(async () => btn.click());
  expect(mockGo).toHaveBeenCalledWith({ kind: "capsules" });
});

test("追加② 创建胶囊预览对已绑定团队仓库正确识别本机项目，不误报「本机未绑定该仓库」", async () => {
  const teamBound = makeProj("team-1", "示例项目", {
    space_id: "sp-team",
    hub_project_id: "hub-1",
    remote_url: "https://gitlab.example.com/team/demo-project.git",
    local_path: "E:/code/demo-project",
  });
  const ctx = {
    schema_version: 1,
    collected_at: 1,
    project: { name: "demo-project", remote_url: "ssh://git@gitlab.example.com:2222/team/demo-project.git" },
    git: { branch: "main", head_commit: "abcdef123456", dirty: false, recent_commits: [] },
  };
  const resolved = resolvePreviewLocalProject({
    source: "project:team-1",
    hubProjectId: "hub-1",
    tasks: [],
    scopedProjects: [teamBound],
    allProjects: [teamBound],
    context: ctx,
  });
  expect(resolved?.id).toBe("team-1");

  await act(async () => {
    root.render(<CapsuleContextCard context={ctx} localProject={resolved} compact />);
  });
  expect(container.textContent).toContain("本机项目：示例项目");
  expect(container.textContent).not.toContain("本机未绑定该仓库");
});

test("追加③ 切 Antigravity 时模型列表命中持久化缓存立即可用，冷启动也不遮挡默认项", async () => {
  const agyModels: ModelInfo[] = [
    { id: "gemini-neon-high", name: "Gemini Neon (High)", description: "默认", efforts: [], default_effort: null, images: true, is_default: true },
  ];
  localStorage.setItem("dp.agentModels.antigravity", JSON.stringify(agyModels));
  mockApi.agentModels.mockImplementation(() => new Promise<ModelInfo[]>(() => {}));

  await act(async () => {
    root.render(
      <div className="bar-end">
        <AgentPicker value="antigravity" onChange={vi.fn()} />
        <ModelPicker agentId="antigravity" value={{ model: null, effort: null }} onChange={vi.fn()} />
      </div>,
    );
  });
  const modelBtn = container.querySelector<HTMLButtonElement>(".select.model")!;
  await act(async () => modelBtn.click());
  expect(document.body.textContent).toContain("Gemini Neon (High)");
  expect(document.body.textContent).not.toContain("正在读取…");
});
