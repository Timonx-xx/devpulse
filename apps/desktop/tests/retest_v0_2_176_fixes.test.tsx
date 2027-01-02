// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const { mocks, storeState } = vi.hoisted(() => ({
  mocks: {
    invoke: vi.fn(),
    clipboardWrite: vi.fn(() => Promise.resolve()),
    toast: vi.fn(),
    toastError: vi.fn(),
    go: vi.fn(),
    backToSplit: vi.fn(),
  },
  storeState: {
    projects: [{ id: "p1", name: "demo-repo", space_id: "personal" }],
    spaces: [
      { id: "personal", kind: "personal", name: "个人空间" },
      { id: "team-1", kind: "team", name: "核心研发" },
    ],
    activeSpaceId: "personal",
    hubSpaces: [
      {
        space_id: "team-1",
        name: "核心研发",
        connected: true,
        user: { id: "u1", display_name: "Alice", role: "member" },
      },
    ],
    agents: [
      { id: "codex", name: "Codex", enabled: true, builtin: true },
      { id: "claude", name: "Claude Code", enabled: true, builtin: true },
      { id: "bot:b1", name: "Muse", enabled: true, builtin: false },
    ],
    discoveredAgents: [] as any[],
    env: { os: "windows" },
    split: null as any,
    view: { kind: "rooms" } as any,
    tasks: [] as any[],
    agentProbes: {},
    settings: null,
  } as any,
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(() => Promise.resolve()),
  openPath: vi.fn(() => Promise.resolve()),
}));

vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(storeState),
  getState: () => storeState,
  scopedProjectsOf: (s: any) => s.projects,
  actions: {
    go: mocks.go,
    backToSplit: mocks.backToSplit,
    refreshAgents: vi.fn(async () => storeState.agents),
  },
  toast: mocks.toast,
  toastError: mocks.toastError,
}));

import { INSTALL_PS, pairCommand } from "../src/botConnect";
import { HumanErrorCard } from "../src/components/PilotChecklist";
import { PrivateBots } from "../src/components/PrivateBots";
import { BackToSplit } from "../src/components/SplitCanvas";
import { RoomsPage, humanizeRoomError } from "../src/pages/RoomsPage";
import { dispatchFailure, filterDuplicateErrorItems } from "../src/pages/TaskPage";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

let host: HTMLDivElement;
let root: Root;

beforeEach(() => {
  mocks.invoke.mockReset();
  mocks.clipboardWrite.mockReset().mockResolvedValue(undefined);
  mocks.toast.mockReset();
  mocks.toastError.mockReset();
  storeState.discoveredAgents = [];
  storeState.env = { os: "windows" };
  storeState.split = null;
  storeState.view = { kind: "rooms" };
  Object.defineProperty(navigator, "clipboard", {
    configurable: true,
    value: { writeText: mocks.clipboardWrite },
  });
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

test("群聊页清理全部私人 Bot 文案，且跨设备新建文案与旧 Hub 404 升级提示准确", async () => {
  expect(humanizeRoomError("团队中心返回 404 Not Found")).toEqual({
    message: expect.stringContaining("升级团队中心"),
    needsHubUpgrade: true,
  });
  expect(humanizeRoomError("房间或成员不可用")).toEqual({
    message: expect.stringContaining("Schema 15"),
    needsHubUpgrade: true,
  });

  // 1) 本机模式
  mocks.invoke.mockImplementation(async (_cmd: string, args: any) => {
    if (args?.action === "list") return [{ id: "b1", enabled: 1, peer: "pk", grant_expired: false, profile: { name: "Muse" } }];
    if (args?.action === "rooms") return [];
    if (args?.action === "personal-room") throw new Error("团队中心返回 404 Not Found");
    return {};
  });

  await act(async () => {
    root.render(<RoomsPage />);
  });
  await vi.waitFor(() => expect(host.textContent).toContain("开始群聊"));
  expect(host.textContent).not.toContain("私人 Bot");
  expect(host.textContent).toContain("仅你和你邀请的 Bot 可参与");

  // 打开本机新建弹窗：应有「关联项目」与不含「私人 Bot」的说明
  const newBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("新建群聊"))!;
  await act(async () => newBtn.click());
  expect(document.body.textContent).not.toContain("私人 Bot");
  expect(document.body.textContent).toContain("仅所选 Bot 可接收群消息。关联项目不会将讨论分享给团队。");
  // 关闭弹窗
  const closeBtn = document.querySelector<HTMLButtonElement>(".dialog-h button, .dialog .btn.icon");
  if (closeBtn) await act(async () => closeBtn.click());

  // 2) 切换到旧版 Hub 跨设备：触发 404 -> 展示人话升级提示、禁用新建并可切回本机
  const locTrigger = host.querySelector<HTMLButtonElement>('button[title="群聊位置"]')!;
  await act(async () => locTrigger.click());
  const crossOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="option"], .menu button')].find((b) =>
    b.textContent?.includes("跨设备"),
  )!;
  await act(async () => crossOpt.click());

  await vi.waitFor(() => expect(host.textContent).toContain("暂不支持跨设备群聊"));
  expect(host.textContent).not.toContain("404 Not Found");
  const createCrossBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("新建跨设备群聊"),
  )!;
  expect(createCrossBtn.disabled).toBe(true);

  // 3) Hub 升级后跨设备新建弹窗：标题与文案对齐，不再出现「关联项目」
  mocks.invoke.mockImplementation(async (_cmd: string, args: any) => {
    if (args?.action === "personal-room") return { rooms: [], bots: [] };
    return [];
  });
  const retryBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.trim() === "重试")!;
  await act(async () => retryBtn.click());
  await vi.waitFor(() => expect(createCrossBtn.disabled).toBe(false));
  await act(async () => createCrossBtn.click());
  expect(document.body.textContent).toContain("新建跨设备群聊");
  expect(document.body.textContent).toContain("仅所选 Bot 可接收跨设备群消息");
  expect(document.body.textContent).not.toContain("关联项目不会将讨论分享给团队");
  expect(document.body.textContent).toContain("通过当前团队中心绑定自己的 Bot");
});

test("失败卡不重复展示相同报错，且 Agent 名称与提示保持一致", async () => {
  // 1) discoveredAgents 为空时，dispatchFailure 仍使用统一显示名 Claude Code，不泄漏 codex 命令
  const claudeHint = dispatchFailure("未登录 authentication required", "claude", "Claude Code");
  expect(claudeHint.title).toContain("Claude Code");
  expect(claudeHint.title).not.toContain("claude ");
  expect(claudeHint.command).toBeUndefined();
  expect(claudeHint.steps.join("\n")).not.toContain("codex login");

  // 2) 绑定 Bot 失败卡同样使用 Bot 显示名 Muse
  const botHint = dispatchFailure("timeout waiting for reply", "bot:b1", "Muse");
  expect(botHint.title).toContain("Muse");
  expect(botHint.title).not.toContain("bot:b1");

  // 3) filterDuplicateErrorItems 去重步骤流里与 failure_message 重复的 error 条目
  const items = [
    { id: "i1", kind: "user_message", payload: { text: "修一下" } },
    { id: "i2", kind: "error", payload: { error: { message: "rate limit exceeded for model" } } },
    { id: "i3", kind: "error", payload: { message: "rate limit exceeded for model" } },
    { id: "i4", kind: "error", payload: { type: "bot_failed", text: "handler exited 77" } },
  ] as any[];
  const filtered = filterDuplicateErrorItems(
    items,
    { id: "t1", status: "failed", failure_message: "rate limit exceeded for model" } as any,
    true,
  );
  expect(filtered.map((x) => x.id)).toEqual(["i1"]);

  // 4) HumanErrorCard 中 summary 与 raw 完全一致时，展开详情不重复渲染 pilot-err-raw
  const unknownHint = dispatchFailure("unexpected custom crash xyz", "claude", "Claude Code");
  expect(unknownHint.summary).toBe(unknownHint.raw);
  await act(async () => {
    root.render(
      <HumanErrorCard
        agentId="claude"
        agentName="Claude Code"
        hint={unknownHint}
        stage="dispatch"
        compact
        details={<div data-testid="meta-details">Claude Code · 回合 t1</div>}
      />,
    );
  });
  const detailBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("详情"))!;
  await act(async () => detailBtn.click());
  expect(host.querySelector('[data-testid="meta-details"]')).toBeTruthy();
  expect(host.querySelector(".pilot-err-raw")).toBeNull();
});

test("返回分屏按钮改为正常文档流底栏，不再悬浮遮挡页面右下角按钮", async () => {
  storeState.split = {
    columns: [
      { rowRatio: 0.5, rows: [{ id: "s1", content: { kind: "task", id: "t1" } }] },
      { rowRatio: 0.5, rows: [{ id: "s2", content: { kind: "task", id: "t2" } }] },
    ],
    columnRatio: 0.5,
    focusedId: "s1",
    maximizedId: null,
    raceId: null,
  };
  storeState.view = { kind: "rooms" };
  await act(async () => {
    root.render(<BackToSplit />);
  });
  const bar = host.querySelector(".split-back-bar");
  const btn = host.querySelector(".split-back");
  expect(bar).toBeTruthy();
  expect(btn).toBeTruthy();
  expect(bar!.contains(btn!)).toBe(true);
});

test("Windows 端检测 miaomo-bot CLI 未安装时提供一键安装，且终端命令支持 PowerShell", async () => {
  expect(INSTALL_PS).toContain("LOCALAPPDATA");
  expect(pairCommand("miaomo-bot pair 't'", "claude", true)).toContain("install-bot.ps1");

  let installed = false;
  mocks.invoke.mockImplementation(async (_cmd: string, args: any) => {
    if (args?.action === "cli-status") {
      return {
        installed,
        in_path: installed,
        path: installed ? "C:\\Users\\a\\AppData\\Local\\miaomo-bot\\miaomo-bot.exe" : null,
        version: installed ? "0.2.177" : null,
        os: "windows",
      };
    }
    if (args?.action === "cli-install") {
      installed = true;
      return { installed: true, updated: true, version: "0.2.177", path_updated: true };
    }
    if (args?.action === "list") return [];
    if (args?.action === "device_info") return { device_slug: "win-pc" };
    if (args?.action === "account_bots") return [];
    if (args?.action === "invite") {
      return {
        id: "b-new",
        command: "miaomo-bot pair http://127.0.0.1:17880/api/bot/v1 --bot b-new --ticket t1 --peer-key pk",
        expires_at: Date.now() + 900_000,
      };
    }
    return {};
  });

  await act(async () => {
    root.render(<PrivateBots />);
  });
  await vi.waitFor(() => expect(host.querySelector('[data-testid="bot-cli-missing-banner"]')).toBeTruthy());
  expect(host.textContent).toContain("%LOCALAPPDATA%\\miaomo-bot");

  const installBtn = [...host.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("一键安装 miaomo-bot"),
  )!;
  await act(async () => installBtn.click());
  await vi.waitFor(() => expect(host.querySelector('[data-testid="bot-cli-missing-banner"]')).toBeNull());
  expect(mocks.invoke).toHaveBeenCalledWith("private_bot", { action: "cli-install", data: {} });
});
