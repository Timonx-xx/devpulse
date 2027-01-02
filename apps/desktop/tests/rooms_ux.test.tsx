// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const { mocks, storeState } = vi.hoisted(() => ({
  mocks: {
    invoke: vi.fn(),
    toast: vi.fn(),
    toastError: vi.fn(),
    go: vi.fn(),
  },
  storeState: {
    projects: [{ id: "p1", name: "demo-repo", space_id: "personal" }],
    hubSpaces: [] as any[],
  } as any,
}));

vi.mock("@tauri-apps/api/core", () => ({ invoke: mocks.invoke }));
vi.mock("../src/store", () => ({
  useStore: (sel: (s: any) => any) => sel(storeState),
  scopedProjectsOf: (s: any) => s.projects,
  actions: { go: mocks.go },
  toast: mocks.toast,
  toastError: mocks.toastError,
}));

import { RoomsPage } from "../src/pages/RoomsPage";
import {
  applyRoomMention,
  botBrandEngine,
  filterRoomMentionBots,
  findMentionedRoomBot,
  orderRoomMembers,
  resolveRoomTarget,
  roomMentionAt,
} from "../src/roomMentions";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const MUSE_ID = "bot-muse";
const CLAUDE_ID = "bot-claude";
const CODEX_ID = "bot-codex";

const BOTS = [
  { id: MUSE_ID, name: "Muse" },
  { id: CLAUDE_ID, name: "Claude Code" },
  { id: CODEX_ID, name: "Codex" },
];

let host: HTMLDivElement;
let root: Root;

function setNativeTextareaValue(el: HTMLTextAreaElement, value: string, caret = value.length) {
  const desc = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!;
  desc.set!.call(el, value);
  el.setSelectionRange(caret, caret);
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

beforeEach(() => {
  mocks.invoke.mockReset();
  mocks.toast.mockReset();
  mocks.toastError.mockReset();
  mocks.go.mockReset();
  storeState.hubSpaces = [];
  host = document.body.appendChild(document.createElement("div"));
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  host.remove();
});

test("roomMentions 纯逻辑：品牌识别、排序、@ 触发筛选、替换与默认主 Bot 路由", () => {
  expect(botBrandEngine("Claude Code")).toBe("claude");
  expect(botBrandEngine("我的 Codex")).toBe("codex");
  expect(botBrandEngine("Muse")).toBe("muse");
  expect(botBrandEngine("OpenClaw")).toBe("openclaw");
  expect(botBrandEngine("OpenClaw 助手")).toBe("openclaw");
  expect(botBrandEngine("Grok Bot")).toBe("grokbot");
  expect(botBrandEngine("Grok")).toBe("grok");
  expect(botBrandEngine("Hermes Agent")).toBe("hermesagent");
  expect(botBrandEngine("自定义小助手")).toBeNull();

  expect(orderRoomMembers([CLAUDE_ID, MUSE_ID, CLAUDE_ID], MUSE_ID)).toEqual([MUSE_ID, CLAUDE_ID]);

  expect(roomMentionAt("@", 1)).toEqual({ from: 0, query: "" });
  expect(roomMentionAt("你好 @cl", 6)).toEqual({ from: 3, query: "cl" });
  expect(roomMentionAt("dev@example.com", 7)).toBeNull();
  expect(roomMentionAt("@\nhello", 7)).toBeNull();

  const all = filterRoomMentionBots([CLAUDE_ID, MUSE_ID], MUSE_ID, BOTS, "");
  expect(all.map((x) => [x.id, x.isLead])).toEqual([
    [MUSE_ID, true],
    [CLAUDE_ID, false],
  ]);
  expect(filterRoomMentionBots([CLAUDE_ID, MUSE_ID], MUSE_ID, BOTS, "cl").map((x) => x.id)).toEqual([CLAUDE_ID]);

  expect(applyRoomMention("帮我看下 @cl", 5, 8, "Claude Code")).toEqual({
    next: "帮我看下 @Claude Code ",
    caret: 18,
  });
  expect(applyRoomMention("@cl 看看", 0, 3, "Claude Code")).toEqual({
    next: "@Claude Code 看看",
    caret: 12,
  });

  const room = { members: [MUSE_ID, CLAUDE_ID, CODEX_ID], lead: MUSE_ID };
  // 未 @ 且未手动指定 -> 默认主 Bot（Muse）
  expect(findMentionedRoomBot("哈喽", room.members, BOTS)).toBeNull();
  expect(resolveRoomTarget("哈喽", "", room, BOTS)).toBe(MUSE_ID);
  // 显式 @Claude Code -> 命中 Claude Code
  expect(resolveRoomTarget("@Claude Code 帮我看下", "", room, BOTS)).toBe(CLAUDE_ID);
  expect(resolveRoomTarget("请 @claude code 检查一下", "", room, BOTS)).toBe(CLAUDE_ID);
  // 显式 @ 优先于旧的下拉选择
  expect(resolveRoomTarget("@Codex 看看", CLAUDE_ID, room, BOTS)).toBe(CODEX_ID);
  // 下拉选择无效时兜底主 Bot
  expect(resolveRoomTarget("哈喽", "non-existent", room, BOTS)).toBe(MUSE_ID);
});

test("群聊页：名称右侧叠放参与 Bot logo、输入 @ 弹菜单快速选 Bot、未 @ 默认主 Bot 回复", async () => {
  const sendCalls: any[] = [];
  const roomState = {
    id: "room-1",
    name: "测试群聊",
    members: [CLAUDE_ID, MUSE_ID],
    lead: MUSE_ID,
    rounds: 2,
    topic: "t1",
    pending: [] as { bot: string; expires: number }[],
    history: [] as { text: string; author: string; conclusion: boolean; at: number }[],
    conclusion: "",
  };

  mocks.invoke.mockImplementation(async (_cmd: string, args: any) => {
    if (args?.action === "list") {
      return [
        {
          id: MUSE_ID,
          enabled: 1,
          peer: "pk-muse",
          grant_expired: false,
          profile: { name: "Muse" },
          wake_history: [
            {
              intent: "room.speak",
              ok: 0,
              error: "HTTP 401：未配置 Authorization",
            },
          ],
        },
        {
          id: CLAUDE_ID,
          enabled: 1,
          peer: "pk-claude",
          grant_expired: false,
          profile: { name: "Claude Code" },
          wake_history: [],
        },
      ];
    }
    if (args?.action === "rooms") return [roomState];
    if (args?.action === "room/send") {
      sendCalls.push(args.data);
      roomState.history = [
        ...roomState.history,
        { text: args.data.text, author: "", conclusion: false, at: Date.now() },
      ];
      roomState.pending = [{ bot: args.data.target, expires: Date.now() + 600_000 }];
      return true;
    }
    return true;
  });

  await act(async () => {
    root.render(<RoomsPage />);
  });
  await vi.waitFor(() => expect(host.querySelector("header strong")?.textContent).toBe("测试群聊"));

  // 1) 顶栏名称右侧 & 左侧列表名称右侧均展示参与 Bot 叠放 logo（主 Bot Muse 在最前）
  const headerStack = host.querySelector("header .room-title-cluster .room-logo-stack")!;
  expect(headerStack).toBeTruthy();
  const headerItems = [...headerStack.querySelectorAll<HTMLElement>(".room-logo-item")];
  expect(headerItems).toHaveLength(2);
  expect(headerItems[0].getAttribute("data-lead")).toBe("true");
  expect(headerItems[0].title).toContain("Muse");
  expect(headerItems[0].querySelector('.agent-mark[data-engine="muse"]')).toBeTruthy();
  expect(headerItems[1].title).toContain("Claude Code");
  expect(headerItems[1].querySelector('.agent-mark[data-engine="claude"]')).toBeTruthy();

  const sidebarStack = host.querySelector(".room-row .room-row-head .room-logo-stack")!;
  expect(sidebarStack).toBeTruthy();
  expect(sidebarStack.querySelectorAll(".room-logo-item")).toHaveLength(2);

  // 2) 未 @ 直接发送「哈喽」 -> 默认由主 Bot Muse 回复，并在 pending 时显示最近唤醒异常提示
  const textarea = host.querySelector<HTMLTextAreaElement>(".room-input textarea")!;
  await act(async () => {
    textarea.focus();
    setNativeTextareaValue(textarea, "哈喽");
  });
  const sendBtn = [...host.querySelectorAll<HTMLButtonElement>(".room-input button")].find(
    (b) => b.textContent?.trim() === "发送",
  )!;
  await act(async () => sendBtn.click());
  await vi.waitFor(() => expect(sendCalls).toHaveLength(1));
  expect(sendCalls[0]).toMatchObject({ id: "room-1", text: "哈喽", target: MUSE_ID, roundtable: false });
  await vi.waitFor(() => expect(host.textContent).toContain("最近唤醒异常"));

  // 3) 输入 @ 弹出快捷菜单，支持筛选并用回车/点击快速选 Bot
  await act(async () => {
    textarea.focus();
    setNativeTextareaValue(textarea, "@");
  });
  await vi.waitFor(() => expect(document.body.querySelector('[role="listbox"][aria-label="选择群内 Bot"]')).toBeTruthy());
  const opts = [...document.body.querySelectorAll<HTMLButtonElement>('[role="listbox"][aria-label="选择群内 Bot"] [role="option"]')];
  expect(opts.map((o) => o.textContent)).toEqual(["Muse主 Bot", "Claude Code"]);

  // 继续输入 cl 筛选并点击选择 Claude Code
  await act(async () => {
    setNativeTextareaValue(textarea, "@cl");
  });
  await vi.waitFor(() =>
    expect(document.body.querySelectorAll('[role="listbox"][aria-label="选择群内 Bot"] [role="option"]')).toHaveLength(1),
  );
  const claudeOpt = document.body.querySelector<HTMLButtonElement>(
    '[role="listbox"][aria-label="选择群内 Bot"] [role="option"]',
  )!;
  await act(async () => claudeOpt.click());
  expect(textarea.value).toBe("@Claude Code ");
  expect(document.body.querySelector('[role="listbox"][aria-label="选择群内 Bot"]')).toBeNull();

  // 补全内容后发送 -> target 为 Claude Code
  await act(async () => {
    setNativeTextareaValue(textarea, "@Claude Code 帮我看下");
  });
  await act(async () => sendBtn.click());
  await vi.waitFor(() => expect(sendCalls).toHaveLength(2));
  expect(sendCalls[1]).toMatchObject({ id: "room-1", text: "@Claude Code 帮我看下", target: CLAUDE_ID });

  // 4) 下一条消息未 @ -> 自动回到默认主 Bot Muse
  await act(async () => {
    setNativeTextareaValue(textarea, "继续讨论");
  });
  await act(async () => sendBtn.click());
  await vi.waitFor(() => expect(sendCalls).toHaveLength(3));
  expect(sendCalls[2]).toMatchObject({ id: "room-1", text: "继续讨论", target: MUSE_ID });
});

test("群聊页：支持归档、取消归档与带二次确认的删除入口", async () => {
  const ops: string[] = [];
  let rooms = [
    {
      id: "room-1",
      name: "研发讨论",
      members: [MUSE_ID, CLAUDE_ID],
      lead: MUSE_ID,
      rounds: 2,
      topic: "t1",
      pending: [],
      history: [{ text: "大家好", author: "", conclusion: false, at: Date.now() }],
      conclusion: "",
      archived: false,
    },
    {
      id: "room-2",
      name: "产品脑暴",
      members: [MUSE_ID],
      lead: MUSE_ID,
      rounds: 2,
      topic: "t2",
      pending: [],
      history: [],
      conclusion: "",
      archived: false,
    },
  ];

  mocks.invoke.mockImplementation(async (_cmd: string, args: any) => {
    if (args?.action === "list") {
      return [
        { id: MUSE_ID, enabled: 1, peer: "pk-m", grant_expired: false, profile: { name: "Muse" } },
        { id: CLAUDE_ID, enabled: 1, peer: "pk-c", grant_expired: false, profile: { name: "Claude Code" } },
      ];
    }
    if (args?.action === "rooms") return rooms.map((x) => ({ ...x }));
    if (args?.action === "room/archive") {
      ops.push(`archive:${args.data.id}`);
      rooms = rooms.map((x) => (x.id === args.data.id ? { ...x, archived: true, pending: [] } : x));
      return true;
    }
    if (args?.action === "room/unarchive") {
      ops.push(`unarchive:${args.data.id}`);
      rooms = rooms.map((x) => (x.id === args.data.id ? { ...x, archived: false } : x));
      return true;
    }
    if (args?.action === "room/delete") {
      ops.push(`delete:${args.data.id}`);
      rooms = rooms.filter((x) => x.id !== args.data.id);
      return true;
    }
    return true;
  });

  await act(async () => {
    root.render(<RoomsPage />);
  });
  await vi.waitFor(() => expect(host.querySelector("header strong")?.textContent).toBe("研发讨论"));

  // 1) 点击顶栏「归档」 -> 归档当前群聊、自动切到下一个活跃群聊，并在侧栏出现「已归档（1）」分组
  const archiveBtn = [...host.querySelectorAll<HTMLButtonElement>("header button")].find(
    (b) => b.textContent?.trim() === "归档",
  )!;
  await act(async () => archiveBtn.click());
  await vi.waitFor(() => expect(ops).toContain("archive:room-1"));
  await vi.waitFor(() => expect(host.querySelector("header strong")?.textContent).toBe("产品脑暴"));
  expect(host.textContent).toContain("已归档（1）");

  // 2) 点击已归档群聊「研发讨论」 -> 进入只读归档态，展示取消归档提示，再点「取消归档」恢复
  const archivedRow = [...host.querySelectorAll<HTMLButtonElement>(".room-row.archived")].find((b) =>
    b.textContent?.includes("研发讨论"),
  )!;
  await act(async () => archivedRow.click());
  await vi.waitFor(() => expect(host.textContent).toContain("该群聊已归档，取消归档后可继续发言。"));
  expect(host.querySelector(".room-input textarea")).toBeNull();

  const unarchiveBtn = [...host.querySelectorAll<HTMLButtonElement>(".room-archived-bar button")].find(
    (b) => b.textContent?.trim() === "取消归档",
  )!;
  await act(async () => unarchiveBtn.click());
  await vi.waitFor(() => expect(ops).toContain("unarchive:room-1"));
  await vi.waitFor(() => expect(host.querySelector(".room-input textarea")).toBeTruthy());

  // 3) 点击顶栏「删除」 -> 弹出确认弹窗，点「确认删除」移除群聊
  const deleteBtn = [...host.querySelectorAll<HTMLButtonElement>("header button")].find(
    (b) => b.textContent?.trim() === "删除",
  )!;
  await act(async () => deleteBtn.click());
  await vi.waitFor(() => expect(document.body.textContent).toContain("确定删除群聊「研发讨论」吗？"));

  const confirmDeleteBtn = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog button")].find(
    (b) => b.textContent?.trim() === "确认删除",
  )!;
  await act(async () => confirmDeleteBtn.click());
  await vi.waitFor(() => expect(ops).toContain("delete:room-1"));
  await vi.waitFor(() => expect(host.querySelector("header strong")?.textContent).toBe("产品脑暴"));
});

test("群聊列表右键菜单：参考任务列表右键支持对任意群聊归档、取消归档与确认删除", async () => {
  const ops: string[] = [];
  let rooms = [
    {
      id: "room-1",
      name: "研发讨论",
      members: [MUSE_ID, CLAUDE_ID],
      lead: MUSE_ID,
      rounds: 2,
      topic: "t1",
      pending: [],
      history: [{ text: "大家好", author: "", conclusion: false, at: Date.now() }],
      conclusion: "",
      archived: false,
    },
    {
      id: "room-2",
      name: "产品脑暴",
      members: [MUSE_ID],
      lead: MUSE_ID,
      rounds: 2,
      topic: "t2",
      pending: [],
      history: [],
      conclusion: "",
      archived: false,
    },
    {
      id: "room-3",
      name: "运维值守",
      members: [CLAUDE_ID],
      lead: CLAUDE_ID,
      rounds: 1,
      topic: "t3",
      pending: [],
      history: [],
      conclusion: "",
      archived: false,
    },
  ];

  mocks.invoke.mockImplementation(async (_cmd: string, args: any) => {
    if (args?.action === "list") {
      return [
        { id: MUSE_ID, enabled: 1, peer: "pk-m", grant_expired: false, profile: { name: "Muse" } },
        { id: CLAUDE_ID, enabled: 1, peer: "pk-c", grant_expired: false, profile: { name: "Claude Code" } },
      ];
    }
    if (args?.action === "rooms") return rooms.map((x) => ({ ...x }));
    if (args?.action === "room/archive") {
      ops.push(`archive:${args.data.id}`);
      rooms = rooms.map((x) => (x.id === args.data.id ? { ...x, archived: true, pending: [] } : x));
      return true;
    }
    if (args?.action === "room/unarchive") {
      ops.push(`unarchive:${args.data.id}`);
      rooms = rooms.map((x) => (x.id === args.data.id ? { ...x, archived: false } : x));
      return true;
    }
    if (args?.action === "room/delete") {
      ops.push(`delete:${args.data.id}`);
      rooms = rooms.filter((x) => x.id !== args.data.id);
      return true;
    }
    return true;
  });

  const findRow = (name: string) =>
    [...host.querySelectorAll<HTMLButtonElement>(".room-row")].find((b) => b.textContent?.includes(name))!;
  const openContextMenu = async (row: HTMLElement) => {
    await act(async () => {
      row.dispatchEvent(new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 120, clientY: 180 }));
    });
  };
  const menuItems = () => [...document.body.querySelectorAll<HTMLButtonElement>('[role="menu"] [role="menuitem"]')];

  await act(async () => {
    root.render(<RoomsPage />);
  });
  await vi.waitFor(() => expect(host.querySelector("header strong")?.textContent).toBe("研发讨论"));

  // 1) 右键未选中的「产品脑暴」-> 行进入 menu-open 高亮，菜单含「归档」与危险态「删除…」
  const row2 = findRow("产品脑暴");
  await openContextMenu(row2);
  expect(row2.classList.contains("menu-open")).toBe(true);
  expect(menuItems().map((x) => x.textContent?.trim())).toEqual(["归档", "删除…"]);
  expect(menuItems()[1].classList.contains("danger")).toBe(true);

  // 点击「归档」-> 仅归档「产品脑暴」，右侧保持选中「研发讨论」不切走
  await act(async () => menuItems()[0].click());
  await vi.waitFor(() => expect(ops).toContain("archive:room-2"));
  expect(host.querySelector("header strong")?.textContent).toBe("研发讨论");
  expect(host.textContent).toContain("已归档（1）");
  expect(mocks.toast).toHaveBeenCalledWith("已归档", "产品脑暴", "info");

  // 2) 右键已归档分组里的「产品脑暴」-> 菜单显示「取消归档」和「删除…」，点击「取消归档」恢复
  const archivedRow2 = [...host.querySelectorAll<HTMLButtonElement>(".room-row.archived")].find((b) =>
    b.textContent?.includes("产品脑暴"),
  )!;
  await openContextMenu(archivedRow2);
  expect(menuItems().map((x) => x.textContent?.trim())).toEqual(["取消归档", "删除…"]);
  await act(async () => menuItems()[0].click());
  await vi.waitFor(() => expect(ops).toContain("unarchive:room-2"));
  await vi.waitFor(() => expect(host.querySelectorAll(".room-row.archived")).toHaveLength(0));
  expect(mocks.toast).toHaveBeenCalledWith("已取消归档", "产品脑暴", "success");

  // 3) 右键未选中的「运维值守」点「删除…」-> 确认弹窗显示目标群名，确认后删除且当前「研发讨论」仍保持选中
  await openContextMenu(findRow("运维值守"));
  await act(async () => menuItems()[1].click());
  await vi.waitFor(() => expect(document.body.textContent).toContain("确定删除群聊「运维值守」吗？"));

  const confirmDeleteBtn3 = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog button")].find(
    (b) => b.textContent?.trim() === "确认删除",
  )!;
  await act(async () => confirmDeleteBtn3.click());
  await vi.waitFor(() => expect(ops).toContain("delete:room-3"));
  expect(host.querySelector("header strong")?.textContent).toBe("研发讨论");
  expect(mocks.toast).toHaveBeenCalledWith("已删除群聊", "运维值守", "info");

  // 4) 右键当前选中的「研发讨论」点「删除…」并确认 -> 自动切换到剩余群聊「产品脑暴」
  await openContextMenu(findRow("研发讨论"));
  await act(async () => menuItems()[1].click());
  await vi.waitFor(() => expect(document.body.textContent).toContain("确定删除群聊「研发讨论」吗？"));
  const confirmDeleteBtn1 = [...document.body.querySelectorAll<HTMLButtonElement>(".dialog button")].find(
    (b) => b.textContent?.trim() === "确认删除",
  )!;
  await act(async () => confirmDeleteBtn1.click());
  await vi.waitFor(() => expect(ops).toContain("delete:room-1"));
  await vi.waitFor(() => expect(host.querySelector("header strong")?.textContent).toBe("产品脑暴"));
});
