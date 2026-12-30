// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
  emit: vi.fn(),
}));
vi.mock("@tauri-apps/api/webview", () => ({
  getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(async () => {}),
  openPath: vi.fn(async () => {}),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(async () => null),
}));

import { OnboardingWizard } from "../src/components/OnboardingWizard";
import type { PilotFunnelState } from "../src/pilot";

const baseFunnel: PilotFunnelState = {
  steps: [
    { id: "git", title: "Git", status: "done", detail: "git 2.49" },
    { id: "agent", title: "Agent", status: "done", detail: "Codex 已就绪" },
    { id: "workspace", title: "项目", status: "done", detail: "已选项目" },
    { id: "first_dispatch", title: "首单", status: "pending", detail: "等待首单" },
  ],
  completedCount: 3,
  totalCount: 4,
  hasBlocker: false,
  allReadyToDispatch: true,
  firstTaskSucceeded: false,
  firstBlocker: null,
};

let container: HTMLDivElement;
let root: Root;

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("首次欢迎页展示品牌视觉、一句话价值与「开始设置」，进入后走完三步向导并支持返回与跳过", async () => {
  const onSelectAgent = vi.fn();
  const onSelectProject = vi.fn();
  const onSelectScratch = vi.fn();
  const onApplySample = vi.fn();
  const onSkip = vi.fn();
  const onFinish = vi.fn();
  const onOpenEnvCheck = vi.fn();
  const onOpenTeamConnect = vi.fn();

  await act(async () => {
    root.render(
      <OnboardingWizard
        agents={[
          { id: "codex", name: "Codex", enabled: true, driver: "codex_app_server" } as never,
          { id: "claude", name: "Claude Code", enabled: true, driver: "claude_stream" } as never,
        ]}
        discovered={[
          { id: "codex", name: "Codex", found: true, version: "0.118.0", install_hint: "npm i -g @openai/codex", login_hint: "codex login" } as never,
          { id: "claude", name: "Claude Code", found: true, version: "1.0.0", install_hint: "npm i -g @anthropic-ai/claude-code", login_hint: "claude login" } as never,
        ]}
        selectedAgentId="codex"
        onSelectAgent={onSelectAgent}
        agentReady={true}
        agentProbing={false}
        agentHint={null}
        funnel={baseFunnel}
        projects={[
          { id: "p1", name: "devpulse", space_id: "local", local_path: "/tmp/devpulse", created_at: 1, updated_at: 1 } as never,
        ]}
        selectedProjectId="p1"
        scratch={false}
        inTeam={false}
        onSelectProject={onSelectProject}
        onSelectScratch={onSelectScratch}
        onAddProject={async () => null}
        onScanProjects={async () => null}
        onAction={vi.fn()}
        onOpenEnvCheck={onOpenEnvCheck}
        onOpenTeamConnect={onOpenTeamConnect}
        onApplySample={onApplySample}
        onFinish={onFinish}
        onSkip={onSkip}
      />,
    );
  });

  // 默认先展示精致欢迎页（品牌视觉 + 一句话价值 + 开始设置），不直接摊开三步向导
  expect(container.querySelector('[data-testid="onboarding-welcome"]')).not.toBeNull();
  expect(container.querySelector(".ob-welcome-mark")).not.toBeNull();
  expect(container.textContent).toContain("欢迎使用 DevPulse");
  expect(container.textContent).toContain("统一调度多个 AI Agent");
  expect(container.textContent).toContain("已检测到 2 个本机 Agent");
  expect(container.querySelector('[data-testid="onboarding-step-1"]')).toBeNull();

  // 次级快捷入口：加入团队 / 环境自检
  const joinBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "加入团队")!;
  await act(async () => joinBtn.click());
  expect(onOpenTeamConnect).toHaveBeenCalledTimes(1);

  const envBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "环境自检")!;
  await act(async () => envBtn.click());
  expect(onOpenEnvCheck).toHaveBeenCalledTimes(1);

  // 点击「开始设置」进入 Step 1: 选 Agent
  const startBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("开始设置"))!;
  await act(async () => startBtn.click());
  expect(container.querySelector('[data-testid="onboarding-step-1"]')).not.toBeNull();

  // 可返回欢迎页再重新进入
  const backBtn = container.querySelector<HTMLButtonElement>('button[aria-label="返回欢迎页"]')!;
  await act(async () => backBtn.click());
  expect(container.querySelector('[data-testid="onboarding-welcome"]')).not.toBeNull();
  const startAgainBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("开始设置"))!;
  await act(async () => startAgainBtn.click());
  expect(container.querySelector('[data-testid="onboarding-step-1"]')).not.toBeNull();

  // Step 1: 选 Agent
  const claudeCard = [...container.querySelectorAll('button[role="radio"]')].find((b) =>
    b.textContent?.includes("Claude Code"),
  ) as HTMLButtonElement;
  await act(async () => claudeCard.click());
  expect(onSelectAgent).toHaveBeenCalledWith("claude");

  // 进入 Step 2: 选项目
  const next1 = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("下一步：选项目"))!;
  await act(async () => next1.click());
  expect(container.querySelector('[data-testid="onboarding-step-2"]')).not.toBeNull();

  const scratchCard = [...container.querySelectorAll('button[role="radio"]')].find((b) =>
    b.textContent?.includes("随便聊聊"),
  ) as HTMLButtonElement;
  await act(async () => scratchCard.click());
  expect(onSelectScratch).toHaveBeenCalled();

  // 进入 Step 3: 示例任务
  const next2 = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("下一步：示例任务"))!;
  await act(async () => next2.click());
  expect(container.querySelector('[data-testid="onboarding-step-3"]')).not.toBeNull();
  expect(container.textContent).toContain("摸清这个项目");
  expect(container.textContent).toContain("只看不改");

  // 点击立即运行示例
  const runBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("立即运行示例"))!;
  await act(async () => runBtn.click());
  expect(onApplySample).toHaveBeenCalledWith(expect.objectContaining({ readOnly: true }), true);

  // 点击跳过引导
  const skipBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("跳过引导"))!;
  await act(async () => skipBtn.click());
  expect(onSkip).toHaveBeenCalled();

  const finishBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "进入主界面")!;
  await act(async () => finishBtn.click());
  expect(onFinish).toHaveBeenCalledTimes(1);
});
