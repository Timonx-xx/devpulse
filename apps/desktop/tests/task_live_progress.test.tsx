// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { LiveStatusCard } from "../src/pages/TaskPage";
import type { Live } from "../src/store";

vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn() }));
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

test("实时上报分步进度、模型、推理强度与用时", async () => {
  const now = Date.now();
  const live: Live = {
    deltas: {},
    running: {},
    plan: null,
    diffTick: 0,
    progress: {
      stage: "turn_start",
      label: "正在等待 Codex 开始响应…",
      model: "gpt-5.4",
      effort: "high",
      startedAt: now - 8_000,
      lastActivityAt: now - 2_000,
      steps: [
        { stage: "workspace", label: "正在准备工作区与分支…", at: now - 8_000 },
        { stage: "agent_boot", label: "正在启动或连接 Codex 线程…", at: now - 6_000 },
        { stage: "turn_start", label: "正在等待 Codex 开始响应…", at: now - 2_000 },
      ],
    },
  };

  await act(() =>
    root.render(
      <LiveStatusCard
        taskId="t-1"
        agentName="Codex"
        startedAt={now - 8_000}
        live={live}
      />,
    ),
  );

  const txt = container.textContent ?? "";
  expect(txt).toContain("正在等待 Codex 开始响应…");
  expect(txt).toContain("Codex");
  expect(txt).toContain("gpt-5.4");
  expect(txt).toContain("强度 高");
  expect(txt).toContain("准备工作区");
  expect(txt).toContain("启动 Agent");
  expect(txt).toContain("发送请求");
  expect(txt).toContain("已用时");
  expect(txt).not.toContain("当前步骤长时间无响应");
  const barFill = container.querySelector('[data-testid="live-progress-bar"] .live-bar-fill');
  expect(barFill).not.toBeNull();
  expect(barFill!.className).toContain("is-indeterminate");
});

test("模型名自带强度后缀时自动补全实时推理强度，有计划进度时进度条按百分比流动", async () => {
  const now = Date.now();
  const live: Live = {
    deltas: {},
    running: {},
    plan: {
      plan: [
        { step: "读取代码", status: "completed" },
        { step: "实现动效", status: "inProgress" },
        { step: "运行测试", status: "pending" },
        { step: "合并收尾", status: "pending" },
      ],
    },
    diffTick: 0,
    progress: {
      stage: "streaming",
      label: "正在输出回复…",
      model: "gemini-4-neon-high",
      effort: null,
      startedAt: now - 5_000,
      lastActivityAt: now - 1_000,
      steps: [],
    },
  };

  await act(() =>
    root.render(
      <LiveStatusCard
        taskId="t-inferred"
        agentName="Antigravity"
        startedAt={now - 5_000}
        live={live}
      />,
    ),
  );

  expect(container.querySelector('[data-testid="live-model"]')?.textContent).toBe("gemini-4-neon-high");
  expect(container.querySelector('[data-testid="live-effort"]')?.textContent).toBe("强度 高");
  const bar = container.querySelector('[data-testid="live-progress-bar"]')!;
  expect(bar.getAttribute("aria-valuenow")).toBe("25");
  const fill = bar.querySelector<HTMLElement>(".live-bar-fill")!;
  expect(fill.className).toContain("is-flowing");
  expect(fill.style.width).toBe("25%");
});

test("空白等待超阈值显示卡在哪一步并提供重试与取消按钮", async () => {
  const now = Date.now();
  const live: Live = {
    deltas: {},
    running: {},
    plan: null,
    diffTick: 0,
    progress: {
      stage: "agent_boot",
      label: "正在启动或连接 Codex 线程…",
      model: "gpt-5.4",
      effort: "medium",
      startedAt: now - 40_000,
      lastActivityAt: now - 35_000,
      steps: [{ stage: "agent_boot", label: "正在启动或连接 Codex 线程…", at: now - 35_000 }],
    },
  };
  const onRetry = vi.fn();
  const onCancel = vi.fn();

  await act(() =>
    root.render(
      <LiveStatusCard
        taskId="t-2"
        agentName="Codex"
        startedAt={now - 40_000}
        live={live}
        retryPrompt="修复登录超时"
        onRetry={onRetry}
        onCancel={onCancel}
      />,
    ),
  );

  const txt = container.textContent ?? "";
  expect(txt).toContain("已 35 秒无新输出");
  expect(txt).toContain("正在启动或连接 Codex 线程…");

  const retryBtn = Array.from(container.querySelectorAll("button")).find((b) => b.textContent?.includes("重试"))!;
  const cancelBtn = Array.from(container.querySelectorAll("button")).find((b) => b.textContent?.includes("取消"))!;
  await act(async () => {
    retryBtn.click();
  });
  expect(onRetry).toHaveBeenCalledTimes(1);

  await act(async () => {
    cancelBtn.click();
  });
  expect(onCancel).toHaveBeenCalledTimes(1);
});

test("等待人工审批（waitingInput）超阈值不误弹长时间无响应告警", async () => {
  const now = Date.now();
  const live: Live = {
    deltas: {},
    running: {},
    plan: null,
    diffTick: 0,
    progress: {
      stage: "streaming",
      label: "正在执行工具…",
      startedAt: now - 95_000,
      lastActivityAt: now - 90_000,
      steps: [{ stage: "streaming", label: "生成输出", at: now - 90_000 }],
    },
  };

  await act(() =>
    root.render(
      <LiveStatusCard
        taskId="t-wait-approval"
        agentName="Antigravity"
        startedAt={now - 95_000}
        live={live}
        waitingInput
      />,
    ),
  );

  const txt = container.textContent ?? "";
  expect(txt).toBe("");   // 审批卡已经写明在等什么
  expect(txt).not.toContain("无新输出");
});
