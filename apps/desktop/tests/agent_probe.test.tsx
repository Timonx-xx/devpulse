// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { known, calls } = vi.hoisted(() => ({ known: {} as Record<string, () => unknown>, calls: [] as string[] }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/webview", () => ({ getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  api: new Proxy({}, { get: (_, k: string) => async () => { calls.push(k); return known[k]?.() ?? null; } }),
}));

import type { CodexProbe } from "../src/api";
import { RETRY_MS, codexState, probeWithRetry } from "../src/agentProbe";
import { resetPilotPageCaches } from "../src/agentReadiness";
import { NewTaskPage } from "../src/pages/NewTaskPage";
import { probeHint } from "../src/pilot";
import { actions } from "../src/store";

const probe = (o: Partial<CodexProbe>): CodexProbe => ({ found: true, binary_path: null, native: true, version: "1", app_server_ok: true, account_type: "chatgpt", plan_type: null, logged_in: true, error: null, elapsed_ms: 1, ...o });
const ready = probe({ state: "ready" });
const slow = probe({ state: "unavailable", app_server_ok: false, logged_in: false, error: "codex app-server 探活超时" });
const out = probe({ state: "not_logged_in", logged_in: false });
const project = { id: "p", name: "示例项目", space_id: "me", local_path: "/tmp/x", created_at: 1, updated_at: 1 };

let el: HTMLDivElement;
let root: Root;
const mount = async () => { await act(async () => root.render(<NewTaskPage />)); await act(async () => { await vi.advanceTimersByTimeAsync(0); }); };
const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
const checklist = () => el.querySelector(".pilot-card");

beforeEach(async () => {
  vi.useFakeTimers();
  localStorage.clear();
  // 已去掉默认 codex：本测试聚焦已选定 Codex 时的探活退避与自动恢复行为，显式设置上次选用 Agent
  localStorage.setItem("dp.lastAgent", "codex");
  calls.length = 0;
  for (const k of Object.keys(known)) delete known[k];
  Object.assign(known, {
    listTasks: () => [], listProjects: () => [project], listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }], hubSpaces: () => [], pendingApprovals: () => [], taskBriefs: () => [],
    agentsList: () => [{ id: "codex", name: "Codex", enabled: true }], agentsScan: () => [{ id: "codex", name: "Codex", enabled: true, found: true, install_hint: "npm i", login_hint: "codex login" }],
    pilotEnvCheck: () => ({ os: "macos", git: { ok: true, version: "2" } }), onboardingDone: () => true, codexProbe: () => ready,
  });
  resetPilotPageCaches();
  await actions.refresh();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.useRealTimers(); });

test("没探测成按退避重试；未登录再确认一次才下结论", async () => {
  const run = vi.fn().mockResolvedValueOnce(slow).mockRejectedValueOnce(new Error("x")).mockResolvedValue(ready);
  const done = probeWithRetry(run, codexState, () => true);
  await vi.advanceTimersByTimeAsync(RETRY_MS[0] + RETRY_MS[1]);
  expect(await done).toBe(ready);
  expect(run).toHaveBeenCalledTimes(3);

  const flaky = vi.fn().mockResolvedValueOnce(out).mockResolvedValue(ready);
  const second = probeWithRetry(flaky, codexState, () => true);
  await vi.advanceTimersByTimeAsync(RETRY_MS[0]);
  expect(await second).toBe(ready);

  const real = vi.fn().mockResolvedValue(out);
  const third = probeWithRetry(real, codexState, () => true);
  await vi.advanceTimersByTimeAsync(RETRY_MS[0]);
  expect(await third).toBe(out);
  expect(real).toHaveBeenCalledTimes(2);
});

test("旧版后端没有 state 时，超时也不当成未登录", () => {
  expect(codexState({ ...slow, state: undefined })).toBe("unavailable");
  expect(codexState({ ...out, state: undefined })).toBe("not_logged_in");
  const hint = probeHint("unavailable", "auth status 退出码 1", { agentName: "Codex", installHint: "i", loginHint: "codex login" });
  expect(hint.category).not.toBe("agent_not_logged_in");
  expect(JSON.stringify(hint)).not.toContain("codex login");
});

test("启动时探测超时显示检测中，恢复后自动变为就绪，全程不出现未登录", async () => {
  let n = 0;
  known.codexProbe = () => (n++ ? ready : slow);
  await mount();
  expect(el.textContent).toContain("Codex 检测中");
  expect(el.textContent).not.toContain("登录");
  await wait(RETRY_MS[0]);
  expect(el.textContent).not.toMatch(/检测中|未就绪|未确认/);
});

test("确实未登录才提示登录；登录后回到窗口自动恢复，且未就绪结论不缓存", async () => {
  known.codexProbe = () => out;
  await mount();
  await wait(RETRY_MS[0]);
  expect(el.textContent).toContain("codex login");
  known.codexProbe = () => ready;
  await act(async () => { window.dispatchEvent(new Event("focus")); });
  await wait(0);
  expect(el.textContent).not.toMatch(/检测中|未就绪|未确认/);
  expect(el.textContent).not.toContain("codex login");
});

test("重试用尽后如实说明没能确认，不说未登录", async () => {
  known.codexProbe = () => slow;
  await mount();
  await wait(RETRY_MS.reduce((a, b) => a + b, 0));
  expect(el.textContent).toContain("Codex 状态未确认");
  expect(el.textContent).toContain("超时");
  expect(el.textContent).not.toContain("codex login");
});

test("检测异常时新任务页只用提示条说明，不出现首装引导", async () => {
  known.codexProbe = () => out;
  known.pilotEnvCheck = () => ({ os: "macos", git: { ok: false, version: null, error: "未检测到 Git" } });
  known.onboardingDone = () => false;
  await mount();
  await wait(RETRY_MS[0]);
  expect(checklist()).toBeNull();
  expect(el.querySelectorAll(".banner.warn").length).toBeGreaterThanOrEqual(2);
});
