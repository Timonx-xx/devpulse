// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { SideChatEvent, SideMessage } from "../src/api";

const m = vi.hoisted(() => {
  const msg = (id: string, ordinal: number, role: string, content: string, status = "completed") => ({
    id, chat_id: "c1", ordinal, role, content, status, reasoning: null, error: null, citations: [] as string[], usage: null, created_at: 1, updated_at: 1,
  });
  const chat = { id: "c1", task_id: "t1", title: "锁顺序", agent: "codex", model: null, effort: null, context: null, created_at: 1, updated_at: 1, question_count: 1, streaming: false };
  return {
    msg, chat,
    emit: null as null | ((e: unknown) => void),
    list: vi.fn(), detail: vi.fn(), ask: vi.fn(), stop: vi.fn(async () => {}), dispatch: vi.fn(async () => {}),
  };
});
vi.mock("@tauri-apps/api/webview", () => ({ getCurrentWebview: () => ({ onDragDropEvent: async () => () => {} }) }));
vi.mock("@tauri-apps/api/event", () => ({ listen: async () => () => {} }));
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  onSideChatEvent: async (cb: (e: unknown) => void) => { m.emit = cb; return () => {}; },
  api: new Proxy({ sidechatList: m.list, sidechatDetail: m.detail, sidechatAsk: m.ask, sidechatStop: m.stop, dispatch: m.dispatch } as Record<string, unknown>, {
    get: (t, k: string) => t[k] ?? (async () => (k === "appInfo" ? { device_id: "d1" } : k === "taskDetail" ? detail : k === "taskKbPrefsGet" ? { pinned: [], excluded: [] } : [])),
  }),
}));

import { SideChatPanel, applySideDelta, type SideSeed } from "../src/components/SideChatPanel";
import { TaskPage } from "../src/pages/TaskPage";
import { actions } from "../src/store";
import { formatQuotedDispatch, parseSideCommand } from "../src/threadSelection";

const detail = {
  task: { id: "t1", title: "主任务", space_id: "s1", project_id: null, scratch: false, status: "active", archived_at: null, created_at: 1, last_activity_at: 1 },
  sessions: [{ id: "s", task_id: "t1", engine: "codex", exec_device: "d1", status: "running", workspace_mode: "in_place", cwd: "/p", branch: "main" }],
  turns: [{ id: "u1", session_id: "s", ordinal: 1, prompt: "修复", status: "running", started_at: 1, ended_at: null }], items: [], usage: [],
};

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.stubGlobal("requestAnimationFrame", (f: () => void) => setTimeout(f, 0));
let root: Root;
const $ = <T extends HTMLElement>(s: string) => document.querySelector<T>(s);
const tick = () => act(async () => { await new Promise((r) => setTimeout(r, 5)); });
const type = (el: HTMLTextAreaElement, v: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value")!.set!.call(el, v);
  el.dispatchEvent(new Event("input", { bubbles: true }));
});
const enter = (el: HTMLElement) => act(async () => { el.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true })); });
const fire = async (e: SideChatEvent) => { await act(async () => m.emit!(e)); await tick(); };
const delta = (offset: number, text: string): SideChatEvent => ({ type: "delta", chat_id: "c1", message_id: "a1", kind: "agent", offset, delta: text });

const bringBack = vi.fn();
const spinOff = vi.fn();
const panel = (seed: SideSeed = { seq: 0 }, branch: string | null = null) => act(async () => {
  root.render(<SideChatPanel taskId="t1" engine="codex" branch={branch} seed={seed} canBringBack onBringBack={bringBack} onSpinOff={spinOff} onClose={() => {}} />);
});

beforeEach(() => {
  vi.clearAllMocks();
  localStorage.clear();
  m.list.mockResolvedValue([]);
  m.ask.mockResolvedValue({ chat: m.chat, messages: [m.msg("q1", 1, "user", "会死锁吗"), m.msg("a1", 2, "assistant", "", "streaming")] });
  const el = document.createElement("div");
  document.body.append(el);
  root = createRoot(el);
});
afterEach(() => { act(() => root.unmount()); document.body.innerHTML = ""; });

describe("边聊面板", () => {
  test("提问带上引用，流式输出按偏移拼接，停止只作用于边聊", async () => {
    await panel({ seq: 1, context: { quote: "workspace_gate", source_label: "Codex · 第 1 轮" } });
    await type($<HTMLTextAreaElement>("textarea")!, "会死锁吗");
    await enter($("textarea")!);
    expect(m.ask.mock.calls[0][0]).toMatchObject({ task_id: "t1", chat_id: null, question: "会死锁吗", context: { quote: "workspace_gate" } });
    await fire(delta(0, "不会，"));
    await fire(delta(3, "写锁先释放"));
    await fire(delta(0, "不会，"));   // 重复送达不影响结果
    expect($("[data-side-msg=a1] .md")!.textContent).toContain("不会，写锁先释放");
    await act(async () => $("[aria-label=停止边聊]")!.click());
    expect(m.stop).toHaveBeenCalledWith("c1");
  });

  test("漏掉一段时重新读取，不显示残缺内容", async () => {
    await panel();
    await type($<HTMLTextAreaElement>("textarea")!, "问");
    await enter($("textarea")!);
    m.detail.mockResolvedValue({ chat: m.chat, messages: [m.msg("a1", 2, "assistant", "完整的回答", "streaming")] });
    await fire(delta(9, "后半"));
    await tick();
    expect(m.detail).toHaveBeenCalledWith("c1");
    expect($("[data-side-msg=a1]")!.textContent).toContain("完整的回答");
    expect(applySideDelta(m.msg("x", 1, "assistant", "ab") as SideMessage, delta(5, "c") as never)).toBeNull();
  });

  test("带回主对话与转独立任务带上结论；有任务分支时可选起点", async () => {
    m.list.mockResolvedValue([m.chat]);
    m.detail.mockResolvedValue({ chat: m.chat, messages: [m.msg("q1", 1, "user", "会死锁吗"), m.msg("a1", 2, "assistant", "不会死锁")] });
    await panel({ seq: 0 }, "dp/x");
    await tick();
    const btn = (t: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes(t))!;
    await act(async () => btn("带回主对话").click());
    expect(bringBack.mock.calls[0][0]).toMatchObject({ quote: "不会死锁", chatId: "c1", messageId: "a1" });
    await act(async () => btn("转独立任务").click());
    await act(async () => btn("从本任务分支开始").click());
    expect(spinOff.mock.calls[0][0].base).toBe("dp/x");
    expect(spinOff.mock.calls[0][0].prompt).toMatch(/会死锁吗[\s\S]*不会死锁/);
  });
});

describe("主输入框分流", () => {
  test("/btw 与 /side 才算边聊，路径等内容照常发送", () => {
    expect(parseSideCommand("/btw 迁移到几号了")).toBe("迁移到几号了");
    expect(parseSideCommand("/SIDE\n多行")).toBe("多行");
    expect(parseSideCommand("/btw")).toBe("");
    expect(parseSideCommand("/btwx 看看")).toBeNull();
    expect(parseSideCommand("看看 /btw")).toBeNull();
    expect(formatQuotedDispatch([{ id: "1", quote: "结论", turnId: "c", itemId: "a", turnOrdinal: 0, sourceRole: "sidechat", agentId: "codex", agentName: "Codex" }], "照这个改")).toBe("> [引用 · 边聊 · Codex]\n> 结论\n\n照这个改");
  });

  test("任务运行中输入 /btw 打开边聊提问，不派发给主任务", async () => {
    await actions.loadDetail("t1");
    await act(async () => { root.render(<TaskPage taskId="t1" />); });
    await tick();
    const box = $<HTMLTextAreaElement>(".cmp-dock textarea")!;
    await type(box, "/btw 会死锁吗");
    await enter(box);
    await tick();
    expect($("[data-testid=sidechat-panel]")).not.toBeNull();
    expect(m.ask).toHaveBeenCalledTimes(1);
    expect(m.ask.mock.calls[0][0].question).toBe("会死锁吗");
    expect(m.dispatch).not.toHaveBeenCalled();
    expect(box.value).toBe("");
  });
});
