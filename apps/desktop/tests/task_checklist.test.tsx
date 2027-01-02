// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { TaskDetail } from "../src/api";
import { TaskChecklist } from "../src/components/TaskChecklist";
import type { Live } from "../src/store";
import {
  checklistHeadline,
  normalizePlanPayload,
  resolveDockedChecklist,
  summarizeChecklist,
} from "../src/taskChecklist";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

describe("taskChecklist 数据归一化与摘要", () => {
  test("兼容 Codex / ACP / Claude TodoWrite / update_steps 多源载荷与五态映射", () => {
    const codex = normalizePlanPayload({
      explanation: "先核对模型再落盘迁移",
      plan: [
        { step: "阅读架构文档", status: "completed" },
        { step: "实现复刻组件", activeForm: "正在实现复刻组件", status: "inProgress" },
        { step: "补充单测", status: "pending" },
      ],
    });
    expect(codex?.explanation).toBe("先核对模型再落盘迁移");
    expect(codex?.steps.map((s) => s.status)).toEqual(["completed", "in_progress", "pending"]);
    expect(codex?.steps[1].activeForm).toBe("正在实现复刻组件");

    const claude = normalizePlanPayload({
      todos: [
        { id: "t1", content: "排查报错", status: "done" },
        { id: "t2", content: "已取消路径", status: "cancelled" },
        { id: "t3", content: "验证失败项", status: "failed" },
        { id: "t4", content: "   ", status: "pending" },
      ],
    });
    expect(claude?.steps).toHaveLength(3);
    expect(claude?.steps.map((s) => s.status)).toEqual(["completed", "skipped", "failed"]);

    const updateSteps = normalizePlanPayload({
      steps: [
        { title: "扫描图标", status: "done" },
        { title: "执行门禁", status: "in_progress" },
      ],
    });
    expect(updateSteps?.steps.map((s) => `${s.title}:${s.status}`)).toEqual([
      "扫描图标:completed",
      "执行门禁:in_progress",
    ]);

    expect(normalizePlanPayload(null)).toBeNull();
    expect(normalizePlanPayload({ plan: [] })).toBeNull();
  });

  test("summarizeChecklist 与 checklistHeadline 准确计算进度与状态", () => {
    const runningData = normalizePlanPayload({
      plan: [
        { step: "步骤一", status: "completed" },
        { step: "步骤二", activeForm: "正在执行步骤二", status: "inProgress" },
        { step: "步骤三", status: "pending" },
        { step: "步骤四", status: "skipped" },
      ],
    })!;
    const sum = summarizeChecklist(runningData, true);
    expect(sum).toMatchObject({
      total: 4,
      completed: 1,
      inProgress: 1,
      skipped: 1,
      pending: 1,
      failed: 0,
      percent: 25,
      state: "running",
    });
    expect(checklistHeadline(sum, true)).toBe("正在执行步骤二");

    const doneData = normalizePlanPayload({
      plan: [
        { step: "步骤一", status: "completed" },
        { step: "步骤二", status: "completed" },
      ],
    })!;
    const doneSum = summarizeChecklist(doneData, false);
    expect(doneSum.state).toBe("completed");
    expect(doneSum.percent).toBe(100);
    expect(checklistHeadline(doneSum, false)).toBe("全部步骤已完成");
  });

  test("resolveDockedChecklist 优先使用实时计划并在回合结束后无缝承接最新 planSnapshot", () => {
    const detail = {
      task: { id: "task-1", status: "active" },
      sessions: [],
      turns: [
        { id: "turn-1", status: "completed" },
        { id: "turn-2", status: "completed" },
      ],
      items: [
        {
          id: "item-old",
          turn_id: "turn-1",
          kind: "todo",
          payload: { type: "planSnapshot", plan: [{ step: "旧回合步骤", status: "completed" }] },
        },
        {
          id: "item-new",
          turn_id: "turn-2",
          kind: "todo",
          payload: {
            type: "planSnapshot",
            plan: [
              { step: "新回合步骤一", status: "completed" },
              { step: "新回合步骤二", status: "completed" },
            ],
          },
        },
      ],
      usage: [],
    } as unknown as TaskDetail;

    const liveWithPlan: Live = {
      deltas: {},
      running: {},
      plan: { plan: [{ step: "实时步骤", status: "inProgress" }] },
      progress: null,
      diffTick: 0,
    };

    const liveDocked = resolveDockedChecklist(detail, liveWithPlan, true);
    expect(liveDocked?.isLive).toBe(true);
    expect(liveDocked?.persistedItemId).toBeNull();
    expect(liveDocked?.data.steps[0].title).toBe("实时步骤");

    const emptyLive: Live = { deltas: {}, running: {}, plan: null, progress: null, diffTick: 0 };
    const settledDocked = resolveDockedChecklist(detail, emptyLive, false);
    expect(settledDocked?.isLive).toBe(false);
    expect(settledDocked?.persistedItemId).toBe("item-new");
    expect(settledDocked?.data.steps).toHaveLength(2);
  });
});

describe("TaskChecklist 复刻 Hermesh 任务进度清单 UI", () => {
  test("底部停靠态默认单行活跃预览、支持展开，并在全完成时自动折叠", async () => {
    const runningPlan = {
      explanation: "先落地前端组件再补回归测试",
      plan: [
        { step: "梳理数据源", status: "completed" },
        { step: "实现停靠清单", activeForm: "正在实现停靠清单", status: "inProgress" },
        { step: "执行双主题截图", status: "pending" },
        { step: "跳过非目标项", status: "skipped" },
      ],
    };

    await act(() =>
      root.render(
        <TaskChecklist data={runningPlan} variant="dock" isLive scopeKey="task-1:turn-1" />,
      ),
    );

    const dock = container.querySelector('[data-testid="task-checklist-dock"]')!;
    expect(dock).not.toBeNull();
    expect(dock.getAttribute("data-state")).toBe("running");

    const headBtn = dock.querySelector("button.tcheck-head") as HTMLButtonElement;
    expect(headBtn.getAttribute("aria-expanded")).toBe("false");
    await act(() => headBtn.click());
    expect(headBtn.getAttribute("aria-expanded")).toBe("true");
    expect(dock.textContent).toContain("任务进度");
    expect(dock.textContent).toContain("1/4");
    expect(dock.textContent).toContain("先落地前端组件再补回归测试");
    expect(dock.textContent).toContain("正在实现停靠清单");
    expect(dock.textContent).toContain("进行中");
    expect(dock.textContent).toContain("已跳过");

    // 手动折叠后：顶部预览直接显示当前进行中步骤
    await act(() => headBtn.click());
    expect(headBtn.getAttribute("aria-expanded")).toBe("false");
    expect(dock.querySelector(".tcheck-list")).toBeNull();
    expect(dock.querySelector(".tcheck-preview")?.textContent).toBe("正在实现停靠清单");

    // 再次展开
    await act(() => headBtn.click());
    expect(headBtn.getAttribute("aria-expanded")).toBe("true");

    // 切到新回合作用域：从进行中全部完成时自动折叠为精简 1 行
    const nextRunning = {
      plan: [
        { step: "构建验证", status: "completed" },
        { step: "运行单测", status: "inProgress" },
      ],
    };
    await act(() =>
      root.render(
        <TaskChecklist data={nextRunning} variant="dock" isLive scopeKey="task-1:turn-2" />,
      ),
    );
    expect(container.querySelector("button.tcheck-head")?.getAttribute("aria-expanded")).toBe("false");

    const allDone = {
      plan: [
        { step: "构建验证", status: "completed" },
        { step: "运行单测", status: "completed" },
      ],
    };
    await act(() =>
      root.render(
        <TaskChecklist data={allDone} variant="dock" isLive={false} scopeKey="task-1:turn-2" />,
      ),
    );
    const doneHead = container.querySelector("button.tcheck-head")!;
    expect(doneHead.getAttribute("aria-expanded")).toBe("false");
    expect(container.textContent).toContain("全部步骤已完成");
    expect(container.textContent).toContain("2/2");
  });

  test("历史回合流内快照默认折叠，点击可展开查看失败与已完成状态", async () => {
    const failedPlan = {
      plan: [
        { step: "安装依赖", status: "completed" },
        { step: "执行迁移校验", status: "failed" },
        { step: "生成发布包", status: "pending" },
      ],
    };

    await act(() =>
      root.render(<TaskChecklist data={failedPlan} variant="inline" scopeKey="turn-0:item-1" />),
    );

    const card = container.querySelector('[data-testid="task-checklist-inline"]')!;
    const head = card.querySelector("button.tcheck-head") as HTMLButtonElement;
    expect(card.getAttribute("data-state")).toBe("failed");
    expect(head.getAttribute("aria-expanded")).toBe("false");
    expect(card.querySelector(".tcheck-preview")?.textContent).toBe("执行迁移校验");
    expect(card.textContent).toContain("1/3");

    await act(() => head.click());
    expect(head.getAttribute("aria-expanded")).toBe("true");
    expect(card.textContent).toContain("步骤失败");
    expect(card.querySelectorAll("li.tcheck-row")).toHaveLength(3);
    expect(card.querySelector('li[data-step-status="failed"]')?.textContent).toContain("失败");
  });

  test("回合已结束但清单仍含未完成步骤时，不显示「进行中」，改为「结束时完成 X/Y」", async () => {
    const endedIncomplete = {
      plan: [
        { step: "定位根因", status: "completed" },
        { step: "补齐幂等键", status: "inProgress" },
        { step: "补充单测", status: "pending" },
      ],
    };

    await act(() =>
      root.render(
        <TaskChecklist data={endedIncomplete} variant="dock" isLive={false} scopeKey="task-done:turn-1" />,
      ),
    );

    const dock = container.querySelector('[data-testid="task-checklist-dock"]')!;
    expect(dock.getAttribute("data-state")).toBe("paused");
    expect(dock.textContent).toContain("结束时完成 1/3");
    expect(dock.textContent).not.toContain("进行中");
    expect(dock.querySelector(".tcheck-bar-fill")?.className).not.toContain("is-flowing");
    expect(dock.querySelector(".tcheck-bar-fill")?.className).not.toContain("is-indeterminate");
  });

  test("运行中 0% 启用平滑滑动进度条、>0% 启用流动高光，等待审批时暂停动效", async () => {
    const zeroDone = {
      plan: [
        { step: "读取代码", status: "inProgress" },
        { step: "实现改动", status: "pending" },
      ],
    };
    await act(() =>
      root.render(<TaskChecklist data={zeroDone} variant="dock" isLive scopeKey="anim:1" />),
    );
    const fill0 = container.querySelector<HTMLElement>(".tcheck-bar-fill")!;
    expect(fill0.className).toContain("is-indeterminate");
    expect(fill0.style.width).toBe("");

    const halfDone = {
      plan: [
        { step: "读取代码", status: "completed" },
        { step: "实现改动", status: "inProgress" },
      ],
    };
    await act(() =>
      root.render(<TaskChecklist data={halfDone} variant="dock" isLive scopeKey="anim:1" />),
    );
    const fill50 = container.querySelector<HTMLElement>(".tcheck-bar-fill")!;
    expect(fill50.className).toContain("is-flowing");
    expect(fill50.style.width).toBe("50%");

    // 等待审批时停用进度条动效
    await act(() =>
      root.render(<TaskChecklist data={halfDone} variant="dock" isLive waiting scopeKey="anim:1" />),
    );
    const fillWait = container.querySelector<HTMLElement>(".tcheck-bar-fill")!;
    expect(fillWait.className).not.toContain("is-flowing");
    expect(fillWait.className).not.toContain("is-indeterminate");
    expect(container.querySelector(".tcheck-bar")?.className).toContain("is-waiting");
  });

  test("resolveDockedChecklist 支持 detail.live_plan 回填与历史 ACP Run update_steps 工具调用兜底", () => {
    const emptyLive: Live = { deltas: {}, running: {}, plan: null, progress: null, diffTick: 0 };

    // 1. 实时态：live.plan 为空时回填后端 TaskDetail.live_plan 快照
    const liveDetail = {
      task: { id: "task-acp-1", status: "running" },
      live_plan: {
        plan: [
          { step: "排查 ACP 载荷", status: "completed" },
          { step: "接通进度清单", status: "inProgress" },
        ],
      },
      sessions: [],
      turns: [{ id: "turn-1", status: "running" }],
      items: [],
      usage: [],
    } as unknown as TaskDetail;

    const fromLiveSnap = resolveDockedChecklist(liveDetail, emptyLive, true);
    expect(fromLiveSnap?.isLive).toBe(true);
    expect(fromLiveSnap?.data.steps.map((s) => `${s.title}:${s.status}`)).toEqual([
      "排查 ACP 载荷:completed",
      "接通进度清单:in_progress",
    ]);

    // 2. 历史兼容：旧回合未落盘 planSnapshot 时，从最新 Run update_steps tool_call 兜底提取（且忽略 execute 命令）
    const legacyDetail = {
      task: { id: "task-acp-old", status: "active" },
      sessions: [],
      turns: [{ id: "turn-old", status: "completed" }],
      items: [
        {
          id: "tc-1",
          turn_id: "turn-old",
          kind: "tool_call",
          payload: {
            type: "Run update_steps",
            kind: "other",
            rawInput: {
              steps: [
                { title: "分析需求", status: "done" },
                { title: "提交验证", status: "done" },
              ],
            },
          },
        },
        {
          id: "tc-cmd",
          turn_id: "turn-old",
          kind: "tool_call",
          payload: {
            type: "rg update_steps",
            kind: "execute",
            rawInput: { steps: [{ title: "不应误判", status: "pending" }] },
          },
        },
      ],
      usage: [],
    } as unknown as TaskDetail;

    const fromToolCall = resolveDockedChecklist(legacyDetail, emptyLive, false);
    expect(fromToolCall?.isLive).toBe(false);
    expect(fromToolCall?.persistedItemId).toBeNull();
    expect(fromToolCall?.data.steps.map((s) => `${s.title}:${s.status}`)).toEqual([
      "分析需求:completed",
      "提交验证:completed",
    ]);
  });
});
