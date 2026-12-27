// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { DocsPage } from "../src/pages/DocsPage";
import { clearKbCache, kbCacheKey } from "../src/kbCache";

const mocks = vi.hoisted(() => ({
  hub: vi.fn(),
  kbSnapshot: vi.fn(),
  readDoc: vi.fn(),
  kbSearch: vi.fn(),
  hubKbPull: vi.fn(),
  hubKbPush: vi.fn(),
  toast: vi.fn(),
  toastError: vi.fn(),
}));

vi.mock("../src/api", () => ({
  api: {
    hub: mocks.hub,
    kbSnapshot: mocks.kbSnapshot,
    readDoc: mocks.readDoc,
    kbSearch: mocks.kbSearch,
    hubKbPull: mocks.hubKbPull,
    hubKbPush: mocks.hubKbPush,
  },
  errText: String,
  timeAgo: () => "刚刚",
  onHubEvent: vi.fn(() => Promise.resolve(() => {})),
  onKbProgress: vi.fn(() => Promise.resolve(() => {})),
  onKbUpdated: vi.fn(() => Promise.resolve(() => {})),
  onKbQaEvent: vi.fn(() => Promise.resolve(() => {})),
}));

vi.mock("../src/store", () => {
  const team = {
    space_id: "sp-team-1",
    team_id: "t-1",
    name: "研发中心",
    url: "https://hub.example",
    connected: true,
    user: { id: "u-qa", username: "qa", display_name: "测试同学", role: "member" },
    require_commit_hook: false,
  };
  const projects = [
    {
      id: "proj-repofree",
      space_id: "sp-team-1",
      name: "订单中心",
      remote_url: "https://git.example/order.git",
      hub_project_id: "hp-order",
      hub_slug: "order",
      local_path: null,
      created_at: 1,
      updated_at: 1,
    },
  ];
  const state = {
    activeSpaceId: "sp-team-1",
    spaces: [{ id: "sp-team-1", kind: "team", name: "研发中心" }],
    hubSpaces: [team],
    projects,
    settings: { auto_scaffold_kb: false },
  };
  return {
    useStore: (sel: (s: typeof state) => unknown) => sel(state),
    activeTeamOf: () => team,
    scopedProjectsOf: () => projects,
    actions: { go: vi.fn() },
    toast: mocks.toast,
    toastError: mocks.toastError,
  };
});

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  clearKbCache();
  localStorage.clear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mocks.hubKbPull.mockResolvedValue({ ok: true, pulled: 0, changed: 0 });
  mocks.kbSearch.mockResolvedValue([]);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  clearKbCache();
  localStorage.clear();
  vi.clearAllMocks();
});

const makeSnap = (title: string, bodyText: string) => ({
  docs: {
    has_docs_dir: true,
    has_ai_dir: false,
    has_kb_dirs: true,
    has_overview: true,
    has_changelog: false,
    has_agents_md: false,
    has_agent_rules: false,
    has_sop: false,
    kb_roots: [{ path: "@hub", kind: "hub", scope: "" }],
    files: ["docs/overview.md"],
  },
  entries: [
    {
      path: "docs/overview.md",
      root: "@hub",
      scope: "",
      source_kind: "hub",
      title,
      category: "guide",
      policy: "normal",
      tags: [],
      covers: [],
      summary: bodyText,
      updated_at: 1000,
      freshness: { state: "unlinked", changed: [] },
    },
  ],
  cached: false,
  refreshing: false,
  freshness_ready: true,
  processed: 1,
  total: 1,
});

test("kbCacheKey 按 envKey 严格隔离缓存键", () => {
  expect(kbCacheKey("p1", null, "prod")).toBe("p1@prod");
  expect(kbCacheKey("p1", null, "test")).toBe("p1@test");
  expect(kbCacheKey("p1", ["p2"], "Test")).toBe("p1::p2@test");
  expect(kbCacheKey("p1", null, null)).toBe("p1");
});

test("免仓成员在多环境项目可切换环境并贯穿 kbSnapshot/readDoc，单分支项目隐藏切换器", async () => {
  mocks.hub.mockResolvedValue({
    project_id: "hp-order",
    default_env_key: "prod",
    can_manage: false,
    active_envs: [
      {
        project_id: "hp-order",
        env_key: "prod",
        label: "生产",
        branch_name: "main",
        state: "active",
        is_default: true,
        mapping_version: 1,
        sync_seq: 1,
        sort_order: 0,
        head_commit: "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111",
        head_commit_at: 1000,
        doc_count: 1,
        last_synced_at: 1000,
        last_synced_by: "u1",
        updated_at: 1000,
      },
      {
        project_id: "hp-order",
        env_key: "test",
        label: "测试",
        branch_name: "test",
        state: "active",
        is_default: false,
        mapping_version: 1,
        sync_seq: 1,
        sort_order: 1,
        head_commit: "bbbb2222bbbb2222bbbb2222bbbb2222bbbb2222",
        head_commit_at: 2000,
        doc_count: 1,
        last_synced_at: 2000,
        last_synced_by: "u1",
        updated_at: 2000,
      },
    ],
    candidate_envs: [],
  });

  mocks.kbSnapshot.mockImplementation(async (_pid, _extras, _refresh, envKey) => {
    return envKey === "test"
      ? makeSnap("测试环境概览", "test-body")
      : makeSnap("生产环境概览", "prod-body");
  });
  mocks.readDoc.mockImplementation(async (_pid, _path, _extras, envKey) => {
    return envKey === "test" ? "# 测试环境正文" : "# 生产环境正文";
  });

  await act(async () => {
    root.render(<DocsPage initialProject="proj-repofree" />);
  });
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

  const switcher = container.querySelector('[aria-label="环境分支快照"]');
  expect(switcher).not.toBeNull();
  const btns = [...switcher!.querySelectorAll("button")];
  expect(btns.map((b) => b.textContent)).toEqual(["生产 · 基准", "测试"]);
  expect(mocks.kbSnapshot).toHaveBeenCalledWith("proj-repofree", undefined, false, "prod");

  await act(async () => {
    btns[1].click();
  });
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

  expect(mocks.kbSnapshot).toHaveBeenCalledWith("proj-repofree", undefined, false, "test");
  expect(mocks.readDoc).toHaveBeenCalledWith("proj-repofree", "docs/overview.md", undefined, "test");

  // 场景 2：单分支项目（active_envs.length === 1）隐藏切换器
  await act(async () => root.unmount());
  root = createRoot(container);
  mocks.hub.mockResolvedValue({
    project_id: "hp-order",
    default_env_key: "prod",
    can_manage: false,
    active_envs: [
      {
        project_id: "hp-order",
        env_key: "prod",
        label: "生产",
        branch_name: "main",
        state: "active",
        is_default: true,
        mapping_version: 1,
        sync_seq: 1,
        sort_order: 0,
        head_commit: "aaaa1111aaaa1111aaaa1111aaaa1111aaaa1111",
        head_commit_at: 1000,
        doc_count: 1,
        last_synced_at: 1000,
        last_synced_by: "u1",
        updated_at: 1000,
      },
    ],
    candidate_envs: [],
  });

  await act(async () => {
    root.render(<DocsPage initialProject="proj-repofree" />);
  });
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

  expect(container.querySelector('[aria-label="环境分支快照"]')).toBeNull();
});
