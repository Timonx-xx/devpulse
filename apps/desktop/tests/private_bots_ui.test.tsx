// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { PrivateBots } from "../src/components/PrivateBots";

const mocks = vi.hoisted(() => ({
  invoke: vi.fn(),
  toast: vi.fn(),
  toastError: vi.fn(),
  refreshAgents: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: mocks.invoke,
}));

vi.mock("../src/store", () => {
  const state = {
    projects: [{ id: "p-1", name: "miaomo-demo" }],
    spaces: [],
  };
  return {
    useStore: (sel: (s: typeof state) => unknown) => sel(state),
    actions: { refreshAgents: mocks.refreshAgents },
    toast: mocks.toast,
    toastError: mocks.toastError,
  };
});

vi.mock("../src/components/Modals", () => ({
  confirmDialog: vi.fn().mockResolvedValue(true),
}));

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

test("私人 Bot 未配置唤醒时禁用测试按钮，生成配对命令以全宽文本框展示 miaomo-bot（B7 回归）", async () => {
  mocks.invoke.mockImplementation(async (_cmd: string, payload: { action: string }) => {
    if (payload.action === "list") {
      return [
        {
          id: "bot-1",
          enabled: 1,
          endpoint: "127.0.0.1",
          wake_configured: false,
          profile: { name: "QA-Bot", sub_roles: ["ops"] },
          projects: [{ id: "p-1", remote: 0 }],
        },
      ];
    }
    if (payload.action === "invite") {
      return "miaomo-bot pair http://127.0.0.1:17880/api/bot/v1 --bot b1 --ticket dpp_abc --peer-key pk1";
    }
    return true;
  });

  await act(async () => {
    root.render(<PrivateBots />);
  });

  const testBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "测试")!;
  expect(testBtn.disabled).toBe(true);
  expect(testBtn.title).toContain("尚未配置唤醒");

  const projCheckbox = container.querySelector<HTMLInputElement>('input[type="checkbox"]:not(.switch)')!;
  await act(async () => projCheckbox.click());

  const bindBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "绑定私人 Bot")!;
  await act(async () => bindBtn.click());

  const guideBox = container.querySelector("[data-testid=bot-guide-box]");
  expect(guideBox).not.toBeNull();
  const ta = guideBox!.querySelector<HTMLTextAreaElement>("textarea.bot-guide-cmd")!;
  expect(ta.value).toContain("miaomo-bot pair ");
  expect(ta.value).not.toContain("devpulse-bot pair");
});
