// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { AgentSetup } from "../src/components/AgentSetup";
import { api } from "../src/api";
import { actions } from "../src/store";
import { confirmDialog } from "../src/components/Modals";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("../src/api", () => ({ api: { agentSetupCommand: vi.fn(), agentSetupRun: vi.fn() } }));
vi.mock("../src/store", () => ({ actions: { scanAgents: vi.fn(async () => []) }, toast: vi.fn(), toastError: vi.fn() }));
vi.mock("../src/components/Modals", () => ({ confirmDialog: vi.fn() }));

test("CodeBuddy 只复制和执行后台列出的指令，取消不执行，完成后强制扫描并探测", async () => {
  const el = document.createElement("div");
  const root = createRoot(el);
  const refresh = vi.fn();
  const write = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue();
  const command = "npm i -g @tencent-ai/codebuddy-code";
  vi.mocked(api.agentSetupCommand).mockResolvedValueOnce(command).mockResolvedValueOnce(null);
  vi.mocked(confirmDialog).mockResolvedValueOnce(false).mockResolvedValueOnce(true);
  const render = (id: string) => act(async () => root.render(<AgentSetup agentId={id} action="install" hint="自定义文本" onRefresh={refresh} />));
  const click = (i: number) => act(async () => el.querySelectorAll("button")[i].click());
  await render("codebuddy");
  expect(el.textContent).toContain(command);
  await click(0);
  expect(write).toHaveBeenCalledWith(command);
  await click(1);
  expect(api.agentSetupRun).not.toHaveBeenCalled();
  await click(1);
  expect(api.agentSetupRun).toHaveBeenCalledWith("codebuddy", "install");
  expect(actions.scanAgents).toHaveBeenCalledWith(true);
  expect(refresh).toHaveBeenCalledOnce();
  await render("custom");
  expect(el.textContent).not.toContain("在终端执行");
  expect(el.textContent).toContain("自定义文本");
  await act(async () => root.unmount());
  write.mockRestore();
});
