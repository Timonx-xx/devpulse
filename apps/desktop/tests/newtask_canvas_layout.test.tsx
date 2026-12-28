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
  reopenOnboardingWizard,
  shouldShowSampleTasks,
} from "../src/onboarding";
import { NewTaskPage, resetPilotPageCaches } from "../src/pages/NewTaskPage";
import { api, type KnowledgeManifest, type ProjectView, type Space, type Task, type TaskBrief, type TaskGlance } from "../src/api";
import { setExpertMode } from "../src/expertMode";
import { actions } from "../src/store";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const SIDE_W = 288;
const BAR_H = 44;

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

describe("newTaskLayout proportional design-canvas scaling", () => {
  it("keeps identical canvas proportion across 1080p, 1440p, and 4K", () => {
    const r1080 = computeNewTaskCanvasLayout(1920 - SIDE_W, 1080 - BAR_H);
    const r1440 = computeNewTaskCanvasLayout(2560 - SIDE_W, 1440 - BAR_H);
    const r4k = computeNewTaskCanvasLayout(3840 - SIDE_W, 2160 - BAR_H);

    expect(r1080.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);
    expect(r1440.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);
    expect(r4k.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);

    expect(r1080.scale).toBeCloseTo(1.275, 2);
    expect(r1440.scale).toBeCloseTo(1.7235, 2);
    expect(r4k.scale).toBeCloseTo(2.6123, 2);

    const wRatio1080 = r1080.scaledWidth / (1920 - SIDE_W);
    const wRatio1440 = r1440.scaledWidth / (2560 - SIDE_W);
    const wRatio4k = r4k.scaledWidth / (3840 - SIDE_W);
    expect(Math.abs(wRatio1080 - wRatio1440)).toBeLessThan(0.03);
    expect(Math.abs(wRatio1440 - wRatio4k)).toBeLessThan(0.03);
    expect(r1080.narrow).toBe(false);
    expect(r1440.narrow).toBe(false);
    expect(r4k.narrow).toBe(false);
  });

  it("fits cleanly inside Tauri minimum window size (1024x680) without clipping or narrow collapse", () => {
    const paneW = 1024 - SIDE_W;
    const paneH = 680 - BAR_H;
    const minLayout = computeNewTaskCanvasLayout(paneW, paneH);

    expect(minLayout.clampedMin).toBe(true);
    expect(minLayout.scale).toBe(NEW_TASK_CANVAS.minScale);
    expect(minLayout.stageWidth).toBe(NEW_TASK_CANVAS.stageWidth);
    expect(minLayout.scaledWidth).toBeLessThanOrEqual(paneW - NEW_TASK_CANVAS.edgePadX * 2);
    expect(minLayout.narrow).toBe(false);
  });

  it("handles half-screen narrow (960x1080) and ultra-narrow viewports without horizontal overflow", () => {
    const halfPaneW = 960 - SIDE_W;
    const half = computeNewTaskCanvasLayout(halfPaneW, 1080 - BAR_H);
    expect(half.scale).toBe(NEW_TASK_CANVAS.minScale);
    expect(half.scaledWidth).toBeLessThanOrEqual(halfPaneW - NEW_TASK_CANVAS.edgePadX * 2);

    const tiny = computeNewTaskCanvasLayout(480, 520);
    expect(tiny.scale).toBe(NEW_TASK_CANVAS.minScale);
    expect(tiny.narrow).toBe(true);
    expect(tiny.scaledWidth).toBeLessThanOrEqual(480 - NEW_TASK_CANVAS.edgePadX * 2 + 1);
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
    vi.spyOn(api, "taskGlance").mockResolvedValue(null);
    vi.spyOn(api, "onboardingDone").mockResolvedValue(true);
    vi.spyOn(api, "onboardingComplete").mockResolvedValue(undefined);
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
      onboardingDone?: boolean;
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
    if (typeof opts?.onboardingDone === "boolean") {
      vi.spyOn(api, "onboardingDone").mockResolvedValue(opts.onboardingDone);
    }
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
    const root = await mountWithTasks([], { onboardingDone: true });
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
    // 1. 真新用户（无历史任务 + onboardingDone=false）首次进入展示欢迎向导
    const root1 = await mountWithTasks([], { onboardingDone: false });
    expect(host.querySelector('[data-testid="onboarding-welcome"]')).not.toBeNull();
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();

    // 2. 点击「开始设置」→「跳过引导」落到新任务页，此时展示 3 张统一三段式示例任务卡
    const startBtn = [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("开始设置"))!;
    await act(async () => {
      startBtn.click();
    });
    const skipBtn = [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("跳过引导"))!;
    await act(async () => {
      skipBtn.click();
    });

    const samples = host.querySelector('[data-testid="nt-sample-tasks"]');
    expect(samples).not.toBeNull();
    const cards = samples!.querySelectorAll(".nt-sample-card");
    expect(cards.length).toBe(3);
    for (const card of cards) {
      expect(card.querySelector(".nt-sample-title")?.textContent?.trim().length).toBeGreaterThan(0);
      expect(card.querySelector(".nt-sample-desc")?.textContent?.trim().length).toBeGreaterThan(0);
      expect(card.querySelector(".nt-sample-foot .nt-sample-badge")?.textContent?.trim().length).toBeGreaterThan(0);
    }

    // 3. 点击「不再显示」立即隐藏并持久化记住
    const dismissBtn = host.querySelector<HTMLButtonElement>('[data-testid="nt-samples-dismiss"]')!;
    await act(async () => {
      dismissBtn.click();
    });
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    expect(getSampleTasksState()).toBe("dismissed");
    await act(async () => {
      root1.unmount();
    });

    // 4. 重新挂载（模拟重启应用）后依然不显示
    const root2 = await mountWithTasks([], { onboardingDone: true });
    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    await act(async () => {
      root2.unmount();
    });
  });

  it("does not re-enable sample tasks when an existing user manually reopens and skips onboarding wizard", async () => {
    reopenOnboardingWizard();
    const root = await mountWithTasks([], { onboardingDone: true });
    expect(host.querySelector('[data-testid="onboarding-welcome"]')).not.toBeNull();

    const startBtn = [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("开始设置"))!;
    await act(async () => {
      startBtn.click();
    });
    const skipBtn = [...host.querySelectorAll("button")].find((b) => b.textContent?.includes("跳过引导"))!;
    await act(async () => {
      skipBtn.click();
    });

    expect(host.querySelector('[data-testid="nt-sample-tasks"]')).toBeNull();
    await act(async () => {
      root.unmount();
    });
  });

  it("shouldShowSampleTasks guards against cold-start flicker, historical tasks, and dismissed state", () => {
    expect(
      shouldShowSampleTasks({
        tasksLoaded: false,
        onboarding: false,
        showPilotChecklist: false,
        totalTaskCount: 0,
        sampleState: "eligible",
      }),
    ).toBe(false);
    expect(
      shouldShowSampleTasks({
        tasksLoaded: true,
        onboarding: null,
        showPilotChecklist: false,
        totalTaskCount: 0,
        sampleState: "eligible",
      }),
    ).toBe(false);
    expect(
      shouldShowSampleTasks({
        tasksLoaded: true,
        onboarding: false,
        showPilotChecklist: true,
        totalTaskCount: 0,
        sampleState: "eligible",
      }),
    ).toBe(false);
    expect(
      shouldShowSampleTasks({
        tasksLoaded: true,
        onboarding: false,
        showPilotChecklist: false,
        totalTaskCount: 1,
        sampleState: "eligible",
      }),
    ).toBe(false);
    expect(
      shouldShowSampleTasks({
        tasksLoaded: true,
        onboarding: false,
        showPilotChecklist: false,
        totalTaskCount: 0,
        sampleState: null,
      }),
    ).toBe(false);
    expect(
      shouldShowSampleTasks({
        tasksLoaded: true,
        onboarding: false,
        showPilotChecklist: false,
        totalTaskCount: 0,
        sampleState: "dismissed",
      }),
    ).toBe(false);
    expect(
      shouldShowSampleTasks({
        tasksLoaded: true,
        onboarding: false,
        showPilotChecklist: false,
        totalTaskCount: 0,
        sampleState: "eligible",
      }),
    ).toBe(true);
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

  it("shows at most 3 continuable tasks (confirm / uncommitted / just_done) with clear next steps", async () => {
    const now = Date.now();
    const old = now - 3 * 3600_000;
    const root = await mountWithTasks(
      [
        makeTask("t-old-done", "早已完成无改动", old),
        makeTask("t-arch", "已归档任务", now - 5_000, now - 1_000, "attention"),
        makeTask("t-confirm", "待确认接口重构方案", now - 40_000, null, "attention"),
        makeTask("t-dirty", "登录页样式调整", old, null, "done"),
        makeTask("t-fresh-1", "刚完成的性能分析", now - 60_000, null, "done"),
        makeTask("t-fresh-2", "第四条应被截断", now - 120_000, null, "done"),
      ],
      {
        glances: {
          "t-dirty": { branch: "feat/login", files: 3, additions: 20, deletions: 4, commits: 0, last_commit: null },
        },
      },
    );
    const recent = host.querySelector('[data-testid="nt-recent-tasks"]');
    expect(recent).not.toBeNull();
    const items = host.querySelectorAll(".nt-recent-item");
    expect(items.length).toBe(3);
    expect(recent!.textContent).toContain("待确认接口重构方案");
    expect(recent!.textContent).toContain("等待你确认方案，点击继续处理");
    expect(recent!.textContent).toContain("登录页样式调整");
    expect(recent!.textContent).toContain("有 3 个文件未提交，点击查看并提交");
    expect(recent!.textContent).toContain("刚完成的性能分析");
    expect(recent!.textContent).toContain("结果已生成，点击查看详情");
    expect(recent!.textContent).not.toContain("早已完成无改动");
    expect(recent!.textContent).not.toContain("已归档任务");
    expect(recent!.textContent).not.toContain("第四条应被截断");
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

    // 展开高级面板后才看到执行方式与人话参考资料，且普通模式仍无 token 细目
    const toggle = host.querySelector<HTMLButtonElement>('[data-testid="nt-advanced-toggle"]')!;
    await act(async () => {
      toggle.click();
    });
    const panel = host.querySelector('[data-testid="nt-advanced-panel"]');
    expect(panel).not.toBeNull();
    expect(panel!.textContent).toContain("先看方案，再动手改");
    expect(panel!.textContent).toContain("随便聊聊");
    expect(panel!.textContent).toContain("已参考 1 篇项目资料");
    expect(panel!.textContent).not.toMatch(/token/i);

    await act(async () => {
      root.unmount();
    });
  });
});
