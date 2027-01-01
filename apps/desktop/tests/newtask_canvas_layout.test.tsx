// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: () => Promise.resolve(() => {}) }),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));

import { computeNewTaskCanvasLayout, NEW_TASK_CANVAS, resetViewedTasks } from "../src/newTaskLayout";
import {
  enableNewUserSampleTasks,
  getSampleTasksState,
  shouldShowSampleTasks,
} from "../src/onboarding";
import { resetPilotPageCaches } from "../src/agentReadiness";
import { NewTaskPage } from "../src/pages/NewTaskPage";
import { api, type KnowledgeManifest, type ProjectView, type Space, type Task, type TaskBrief, type TaskGlance } from "../src/api";
import { setExpertMode } from "../src/expertMode";
import { actions } from "../src/store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SIDE_W = 248;

function makeSpace(): Space {
  return {
    id: "sp-local",
    kind: "local",
    name: "个人工作台",
    hub_url: null,
    created_at: 1,
    updated_at: 1,
    rev: 1,
  };
}

function makeProject(id: string, name: string): ProjectView {
  return {
    id,
    name,
    remote_url: `https://example.com/${name}.git`,
    local_path: `/tmp/${name}`,
    space_id: "sp-local",
    hub_project_id: null,
    created_at: 1,
    updated_at: 1,
    rev: 1,
  };
}

function makeTask(
  id: string,
  title: string,
  updatedAt: number,
  archivedAt: number | null = null,
  status: Task["status"] = "done",
): Task {
  return {
    id,
    space_id: "sp-local",
    project_id: "p-1",
    title,
    title_source: "auto",
    status,
    scratch: false,
    pinned: false,
    archived_at: archivedAt,
    last_activity_at: updatedAt,
    created_at: updatedAt - 1000,
    updated_at: updatedAt,
    rev: 1,
    origin_device: "dev-1",
  };
}

describe("newTaskLayout 固定字号的内容列", () => {
  it("1080p、1440p、4K 与默认窗口下列宽相同，不再整页缩放", () => {
    for (const w of [1240, 1920, 2560, 3840]) {
      expect(computeNewTaskCanvasLayout(w - SIDE_W)).toEqual({ stageWidth: NEW_TASK_CANVAS.stageWidth, narrow: false });
    }
  });

  it("最小窗口与半屏只收窄列宽，不横向溢出", () => {
    for (const w of [900, 860]) {
      const pane = w - SIDE_W;
      const layout = computeNewTaskCanvasLayout(pane);
      expect(layout.stageWidth).toBe(pane - NEW_TASK_CANVAS.edgePadX * 2);
      expect(layout.narrow).toBe(false);
    }
    const tiny = computeNewTaskCanvasLayout(480);
    expect(tiny.stageWidth).toBe(480 - NEW_TASK_CANVAS.edgePadX * 2);
    expect(tiny.narrow).toBe(true);
  });
});

describe("NewTaskPage progressive disclosure & continuable tasks", () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    host = document.createElement("div");
    document.body.appendChild(host);
    resetPilotPageCaches();
    resetViewedTasks();
    localStorage.clear();
    localStorage.setItem("dp.onboarded", "1");
    setExpertMode(false);
    vi.spyOn(api, "pilotEnvCheck").mockResolvedValue({
      os: "macos",
      arch: "arm64",
      git: { ok: true, version: "2.49.0" },
      data_dir: "/tmp/dp",
    } as never);
    vi.spyOn(api, "codexProbe").mockResolvedValue({
      state: "ready",
      found: true,
      binary_path: "/usr/local/bin/codex",
      native: true,
      version: "0.118.0",
      app_server_ok: true,
      account_type: "chatgpt",
      plan_type: "pro",
      logged_in: true,
      error: null,
      elapsed_ms: 10,
    });
    vi.spyOn(api, "agentsScan").mockResolvedValue([]);
    vi.spyOn(api, "projectDocs").mockResolvedValue({ has_kb_dirs: true, entries: [] } as never);
    vi.spyOn(api, "kbPlan").mockResolvedValue(null as never);
    vi.spyOn(api, "agentModels").mockResolvedValue([]);
    vi.spyOn(api, "gitOverview").mockResolvedValue({ status: { branch: "main" } } as never);
    vi.spyOn(api, "gitCurrentBranch").mockResolvedValue("main");
    vi.spyOn(api, "taskGlance").mockResolvedValue(null);
  });

  afterEach(() => {
    host.remove();
    vi.restoreAllMocks();
  });

  async function mountWithTasks(
    tasks: Task[],
    opts?: {
      briefs?: TaskBrief[];
      glances?: Record<string, TaskGlance | null>;
      projects?: ProjectView[];
      space?: Space;
      spaces?: Space[];
      kbPlan?: KnowledgeManifest | null;
    },
  ) {
    const space = opts?.space ?? makeSpace();
    const spaces = opts?.spaces ?? [space];
    vi.spyOn(api, "listSpaces").mockResolvedValue(spaces);
    vi.spyOn(api, "hubSpaces").mockResolvedValue([]);
    vi.spyOn(api, "listProjects").mockResolvedValue(opts?.projects ?? [makeProject("p-1", "devpulse")]);
    vi.spyOn(api, "listTasks").mockResolvedValue(tasks);
    vi.spyOn(api, "pendingApprovals").mockResolvedValue([]);
    vi.spyOn(api, "taskBriefs").mockResolvedValue(opts?.briefs ?? []);
    vi.spyOn(api, "syncStatus").mockResolvedValue({ enabled: false, devices: {} } as never);
    vi.spyOn(api, "getSettings").mockResolvedValue({ default_agent: "codex" } as never);
    vi.spyOn(api, "agentsList").mockResolvedValue([]);
    vi.spyOn(api, "feishuListBindings").mockResolvedValue([]);
    vi.spyOn(api, "feishuListItems").mockResolvedValue([]);
    if (opts?.glances) {
      vi.spyOn(api, "taskGlance").mockImplementation(async (id) => opts.glances![id] ?? null);
    }
    if (opts && "kbPlan" in opts) {
      vi.spyOn(api, "kbPlan").mockResolvedValue(opts.kbPlan as never);
    }

    await actions.refresh();
    const root = createRoot(host);
    await act(async () => {
      root.render(<NewTaskPage />);
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 15));
    });
    return root;
  }

  it("hides sample tasks for existing users even when current space has no active tasks", async () => {
    const root = await mountWithTasks([]);
    expect(host.querySelector(".nt-quick-row")).toBeNull();
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    expect(host.querySelector('[data-testid="nt-recent-tasks"]')).toBeNull();
    expect(host.querySelector('[data-testid="nt-shelf"]')).toBeNull();
    await act(async () => {
      root.unmount();
    });
  });

  it("hides sample tasks when user only has archived tasks or tasks in another space", async () => {
    const now = Date.now();
    // 场景 A：当前空间任务已全部归档，仍属于老用户，不显示示例任务
    enableNewUserSampleTasks();
    const rootA = await mountWithTasks([makeTask("t-arch-only", "历史已归档任务", now - 3600_000, now - 1000)]);
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    expect(getSampleTasksState()).toBe("dismissed");
    await act(async () => {
      rootA.unmount();
    });

    // 场景 B：切到空团队空间，但个人空间存在历史任务，不显示示例任务
    localStorage.clear();
    enableNewUserSampleTasks();
    const localSpace = makeSpace();
    const teamSpace: Space = {
      id: "sp-team-empty",
      kind: "team",
      name: "团队空间",
      hub_url: "https://hub.example.com",
      created_at: 2,
      updated_at: 2,
      rev: 1,
    };
    localStorage.setItem("dp.activeSpaceId", teamSpace.id);
    const rootB = await mountWithTasks([makeTask("t-other-space", "个人空间旧任务", now - 7200_000)], {
      space: teamSpace,
      spaces: [localSpace, teamSpace],
    });
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    expect(getSampleTasksState()).toBe("dismissed");
    await act(async () => {
      rootB.unmount();
    });
  });

  it("shows uniform sample task cards only for fresh new users skipping onboarding and remembers permanent dismiss", async () => {
    // 1. 新用户在全屏引导里跳过后进入新任务页，展示 3 张统一三段式示例任务卡
    enableNewUserSampleTasks();
    const root1 = await mountWithTasks([]);
    const samples = host.querySelector('[data-testid="nt-sample-tasks"]');
    expect(samples).not.toBeNull();
    const cards = samples!.querySelectorAll(".nt-sample-card");
    expect(cards.length).toBe(3);
    for (const card of cards) {
      expect(card.querySelector(".nt-sample-title")?.textContent?.trim().length).toBeGreaterThan(0);
      expect(card.querySelector(".nt-sample-desc")?.textContent?.trim().length).toBeGreaterThan(0);
      expect(card.querySelector(".nt-sample-foot .nt-sample-badge")?.textContent?.trim().length).toBeGreaterThan(0);
    }

    // 2. 点击「不再显示」立即隐藏并持久化记住
    const dismissBtn = host.querySelector<HTMLButtonElement>('[data-testid="nt-samples-dismiss"]')!;
    await act(async () => {
      dismissBtn.click();
    });
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    expect(getSampleTasksState()).toBe("dismissed");
    await act(async () => {
      root1.unmount();
    });

    // 3. 重新挂载（模拟重启应用）后依然不显示
    const root2 = await mountWithTasks([]);
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    await act(async () => {
      root2.unmount();
    });
  });

  it("shouldShowSampleTasks guards against cold-start flicker, historical tasks, and dismissed state", () => {
    const base = { tasksLoaded: true, totalTaskCount: 0, sampleState: "eligible" as const };
    expect(shouldShowSampleTasks(base)).toBe(true);
    expect(shouldShowSampleTasks({ ...base, tasksLoaded: false })).toBe(false);
    expect(shouldShowSampleTasks({ ...base, totalTaskCount: 1 })).toBe(false);
    expect(shouldShowSampleTasks({ ...base, sampleState: null })).toBe(false);
    expect(shouldShowSampleTasks({ ...base, sampleState: "dismissed" })).toBe(false);
  });

  it("hides entire continuable-task block when existing tasks have nothing actionable", async () => {
    const old = Date.now() - 2 * 3600_000;
    const root = await mountWithTasks([
      makeTask("t-old-1", "两小时前完成的任务", old),
      makeTask("t-old-2", "昨天完成的任务", old - 86_400_000),
    ]);
    expect(host.querySelector(".nt-quick-row")).toBeNull();
    expect(host.querySelector('[data-testid="nt-recent-tasks"]')).toBeNull();
    expect(host.querySelector('[data-testid="nt-shelf"]')).toBeNull();
    await act(async () => {
      root.unmount();
    });
  });

  it("omits continuable task list even when confirm/uncommitted/just_done tasks exist and renders Miaomo centerpiece + bottom monolith composer", async () => {
    const now = Date.now();
    const old = now - 3 * 3600_000;
    const glanceSpy = vi.spyOn(api, "taskGlance");
    const root = await mountWithTasks(
      [
        makeTask("t-old-done", "早已完成无改动", old),
        makeTask("t-arch", "已归档任务", now - 5_000, now - 1_000, "attention"),
        makeTask("t-confirm", "待确认接口重构方案", now - 40_000, null, "attention"),
        makeTask("t-dirty", "登录页样式调整", old, null, "done"),
        makeTask("t-fresh-1", "刚完成的性能分析", now - 60_000, null, "done"),
      ],
      {
        glances: {
          "t-dirty": { branch: "feat/login", files: 3, additions: 20, deletions: 4, commits: 0, last_commit: null },
        },
      },
    );
    // 方案 D 彻底移除可继续列表，也不再触发 taskGlance 轮询
    expect(host.querySelector('[data-testid="nt-recent-tasks"]')).toBeNull();
    expect(host.querySelectorAll(".nt-recent-item")).toHaveLength(0);
    expect(glanceSpy).not.toHaveBeenCalled();

    // 上半区小猫玩毛线球主视觉（延续桌面小组件形象，去除旧标语）与顶栏就绪态
    const centerpiece = host.querySelector('[data-testid="nt-home-centerpiece"]');
    expect(centerpiece).not.toBeNull();
    expect(centerpiece!.querySelector('[data-testid="nt-home-kitten"] svg')).not.toBeNull();
    expect(centerpiece!.querySelector("h1.nt-home-title")).toBeNull();
    expect(centerpiece!.textContent).toContain("MIAOMO");
    expect(centerpiece!.textContent).not.toContain("蜷");
    expect(centerpiece!.textContent).not.toContain("随时开工");
    expect(host.querySelector('[data-testid="nt-home-status"]')).not.toBeNull();

    // 下半区单层沉底输入舱：一体式顶栏槽（项目/分支/工作区 + Agent/模型）与底栏（附件/赛马/高级/发送）
    const composer = host.querySelector('[data-testid="nt-composer"]');
    expect(composer).not.toBeNull();
    expect(composer!.querySelector(".nt-ctx-deck")).not.toBeNull();
    expect(composer!.querySelector('[aria-label^="项目："]')).not.toBeNull();
    expect(composer!.querySelector(".nt-ctx-branch")?.textContent).toBe("main");
    expect(composer!.querySelector('[aria-label^="工作区模式："]')).not.toBeNull();
    expect(composer!.querySelector(".nt-ctx-deck .select.agent")).not.toBeNull();
    expect(composer!.querySelector(".nt-bar .attach")).not.toBeNull();
    expect(composer!.querySelector('[data-testid="nt-advanced-toggle"]')).not.toBeNull();
    expect(composer!.querySelector("button.send")).not.toBeNull();

    await act(async () => {
      root.unmount();
    });
  });

  it("folds advanced options and KB details by default and compacts unbound notice into single line", async () => {
    const teamSpace: Space = {
      id: "sp-team",
      kind: "team",
      name: "研发团队",
      hub_url: "https://hub.example.com",
      created_at: 1,
      updated_at: 1,
      rev: 1,
    };
    const unboundProject: ProjectView = {
      id: "p-unbound",
      name: "团队无仓项目",
      remote_url: null,
      local_path: null,
      space_id: "sp-team",
      hub_project_id: "hp-1",
      created_at: 1,
      updated_at: 1,
      rev: 1,
    };
    const manifest: KnowledgeManifest = {
      total_kb_entries: 10,
      l0_count: 1,
      l0_tokens: 400,
      l0_degraded_count: 0,
      l1_count: 0,
      l1_tokens: 0,
      guardrail_count: 0,
      injected_count: 1,
      injected_tokens: 400,
      full_corpus_tokens: 2000,
      saved_percent: 80,
      l0_budget: 800,
      l1_budget: 400,
      total_budget: 1200,
      skipped_low_relevance: 9,
      items: [],
      task_profile: "standard_edit",
      system_prompt_tokens: 300,
      mcp_schema_tokens: 0,
    };

    const root = await mountWithTasks([], {
      space: teamSpace,
      projects: [unboundProject],
      kbPlan: manifest,
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 300));
    });

    // 未绑定提示收敛在 ReadyLine 单行，无黄色大横幅
    expect(host.querySelector('[data-testid="nt-unbound-inline"]')).not.toBeNull();
    expect(host.querySelector(".banner.warn.small")).toBeNull();

    // 默认折叠高级面板，不露知识注入与 token 细目
    expect(host.querySelector('[data-testid="nt-advanced-panel"]')).toBeNull();
    expect(host.textContent).not.toMatch(/token/i);

    // 展开高级面板后不重复出现工作方式/先看方案/随便聊聊三处重复开关，只保留需求关联与人话参考资料
    const toggle = host.querySelector<HTMLButtonElement>('[data-testid="nt-advanced-toggle"]')!;
    await act(async () => {
      toggle.click();
    });
    const panel = host.querySelector('[data-testid="nt-advanced-panel"]');
    expect(panel).not.toBeNull();
    expect(panel!.textContent).not.toContain("先看方案，再动手改");
    expect(panel!.textContent).not.toContain("随便聊聊");
    expect(panel!.textContent).toContain("关联需求与验收标准");
    expect(panel!.textContent).toContain("已参考 1 篇项目资料");
    expect(panel!.textContent).not.toMatch(/token/i);

    await act(async () => {
      root.unmount();
    });
  });

  it("supports top-collar workspace mode switching, scratch mode, and reference summary toggle", async () => {
    const manifest: KnowledgeManifest = {
      total_kb_entries: 4,
      l0_count: 2,
      l0_tokens: 600,
      l0_degraded_count: 0,
      l1_count: 0,
      l1_tokens: 0,
      guardrail_count: 0,
      injected_count: 2,
      injected_tokens: 600,
      full_corpus_tokens: 1800,
      saved_percent: 67,
      l0_budget: 800,
      l1_budget: 400,
      total_budget: 1200,
      skipped_low_relevance: 2,
      items: [],
      task_profile: "standard_edit",
      system_prompt_tokens: 300,
      mcp_schema_tokens: 0,
    };

    const root = await mountWithTasks([], { kbPlan: manifest });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 300));
    });

    // 底栏右侧参考资料摘要点击可展开高级面板
    const summaryBtn = host.querySelector<HTMLButtonElement>(".nt-ctx-summary");
    expect(summaryBtn?.textContent).toBe("参考资料 2 篇");
    await act(async () => {
      summaryBtn!.click();
    });
    expect(host.querySelector('[data-testid="nt-advanced-panel"]')).not.toBeNull();

    // 顶栏槽可直接切换工作区模式到「直接改当前目录」，并在输入舱内出现可移除标签
    const modeSelect = host.querySelector<HTMLButtonElement>('[aria-label^="工作区模式："]')!;
    await act(async () => {
      modeSelect.click();
    });
    const inPlaceOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((b) =>
      b.textContent?.includes("直接改当前目录"),
    )!;
    await act(async () => {
      inPlaceOpt.click();
    });
    expect(host.querySelector('[data-testid="nt-active-flags"]')?.textContent).toContain("直接改当前目录");
    expect(host.querySelector('[data-testid="nt-home-centerpiece"]')?.textContent).toContain("直接改原目录（分支保护）");

    // 顶栏项目选择器直接切换为临时会话时主视觉文案随之变化，且仍保留清除入口
    const projSelect = host.querySelector<HTMLButtonElement>('[aria-label^="项目："]')!;
    await act(async () => {
      projSelect.click();
    });
    const scratchOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((b) =>
      b.textContent?.includes("临时会话"),
    )!;
    await act(async () => {
      scratchOpt.click();
    });
    expect(host.querySelector('[data-testid="nt-home-centerpiece"]')?.textContent).toContain("随手一记，不惊动代码库");
    expect(host.querySelector(".nt-ctx-summary")?.textContent).toBe("临时会话");

    await act(async () => {
      root.unmount();
    });
  });
});
