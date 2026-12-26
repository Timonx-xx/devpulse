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
import { reopenOnboardingWizard, takePilotReopen } from "../src/onboarding";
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

test("三步首次向导支持 选Agent → 选项目 → 示例任务 全流程、跳过与重进标记", async () => {
  const onSelectAgent = vi.fn();
  const onSelectProject = vi.fn();
  const onSelectScratch = vi.fn();
  const onApplySample = vi.fn();
  const onSkip = vi.fn();
  const onOpenEnvCheck = vi.fn();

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
        onAction={vi.fn()}
        onOpenEnvCheck={onOpenEnvCheck}
        onOpenTeamConnect={vi.fn()}
        onApplySample={onApplySample}
        onSkip={onSkip}
      />,
    );
  });

  // Step 1: 选 Agent
  expect(container.querySelector('[data-testid="onboarding-step-1"]')).not.toBeNull();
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

  // 重进标记测试
  reopenOnboardingWizard();
  expect(takePilotReopen()).toBe(true);
  expect(takePilotReopen()).toBe(false);
});
