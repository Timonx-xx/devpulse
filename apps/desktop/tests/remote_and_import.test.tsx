// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const m = vi.hoisted(() => ({ invoke: vi.fn(), confirm: vi.fn(), prompt: vi.fn(), toast: vi.fn(), toastError: vi.fn(), scan: vi.fn(), spaces: [] as unknown[] }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: m.invoke }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn().mockResolvedValue(() => {}) }));
vi.mock("../src/store", () => ({
  useStore: (f: (s: unknown) => unknown) => f({ spaces: m.spaces, hubSpaces: m.spaces.map((x) => ({ space_id: (x as { id: string }).id, user: { role: "admin" } })) }),
  actions: { refresh: vi.fn().mockResolvedValue(undefined), scanAgents: m.scan },
  toast: m.toast, toastError: m.toastError,
}));
vi.mock("../src/components/Modals", () => ({ confirmDialog: m.confirm, promptDialog: m.prompt }));

import { AgentProxyRow } from "../src/components/AgentProxyRow";
import { AgentSetup } from "../src/components/AgentSetup";
import { ImportSessionsDialog } from "../src/components/ImportSessions";
import { RemoteAccess } from "../src/components/RemoteAccess";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
let el: HTMLDivElement;
let root: Root;
const button = (text: string) => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === text)!;
const click = (b: HTMLElement) => act(async () => { b.click(); });
beforeEach(() => {
  vi.clearAllMocks();
  m.spaces = [{ id: "sp", kind: "team", name: "团队" }];
  m.confirm.mockResolvedValue(true);
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.useRealTimers(); });

test("导入历史会话：自动产生的默认隐藏，已导入和目录不存在的不可选", async () => {
  const s = (id: string, x = {}) => ({ engine: "claude", id, title: id, turns: 2, started_at: 1, last_at: 2, automated: false, task_id: null, ...x });
  m.invoke.mockImplementation(async (cmd: string) => cmd === "native_sessions_scan"
    ? [{ dir: "/w/a", display: "~/a", exists: true, sessions: [s("新会话"), s("已导入", { task_id: "t" }), s("自动会话", { automated: true })] },
       { dir: "/w/b", display: "~/b", exists: false, sessions: [s("孤儿")] }]
    : { imported: 1, skipped: 0, failed: [] });
  const close = vi.fn();
  await act(async () => root.render(<ImportSessionsDialog onClose={close} />));
  expect(document.body.textContent).not.toContain("自动会话");
  await click(document.querySelector<HTMLInputElement>('input[aria-label="全选 ~/a"]')!);
  expect(document.querySelector<HTMLInputElement>('input[aria-label="全选 ~/b"]')!.disabled).toBe(true);
  await click(button("导入 1 条"));
  expect(m.invoke).toHaveBeenCalledWith("native_sessions_import", { picks: [{ engine: "claude", id: "新会话" }] });
  expect(close).toHaveBeenCalled();
});

test("登录在终端完成后自动检测，不需要手动刷新", async () => {
  vi.useFakeTimers();
  let ready = false;
  m.invoke.mockImplementation(async (cmd: string) => {
    if (cmd === "agent_setup_command") return "claude login";
    if (cmd === "agent_setup_run") throw "终端未返回";
    if (cmd === "agent_probe") return { ok: ready };
    return null;
  });
  const refresh = vi.fn();
  await act(async () => root.render(<AgentSetup agentId="claude" action="login" hint="x" onRefresh={refresh} />));
  await click(button("在终端执行"));
  await act(async () => { await vi.advanceTimersByTimeAsync(3100); });
  expect(refresh).not.toHaveBeenCalled();
  ready = true;
  await act(async () => { await vi.advanceTimersByTimeAsync(3100); });
  expect(refresh).toHaveBeenCalledOnce();
  const n = m.invoke.mock.calls.length;
  await act(async () => { await vi.advanceTimersByTimeAsync(10_000); });
  expect(m.invoke.mock.calls.length).toBe(n);
});

test("应用内安装：确认后调用后台安装，失败时说明原因", async () => {
  m.scan.mockResolvedValue([]);
  m.invoke.mockImplementation(async (cmd: string) => cmd === "agent_install" ? { ok: false, error: "网络不可用" } : "npm i -g x");
  await act(async () => root.render(<AgentSetup agentId="codex" action="install" hint="x" />));
  await click(button("直接安装"));
  expect(m.invoke).toHaveBeenCalledWith("agent_install", { agentId: "codex" });
  expect(m.toast).toHaveBeenCalledWith("安装未完成", "网络不可用", "error");
});

test("单 Agent 代理：密码只显示已保存，不回填", async () => {
  m.invoke.mockResolvedValue({ mode: "custom", url: "http://127.0.0.1:7890", no_proxy: "", username: "u", has_password: true });
  await act(async () => root.render(<AgentProxyRow agentId="codex" />));
  const pw = el.querySelector<HTMLInputElement>('input[type="password"]')!;
  expect(pw.value).toBe("");
  expect(pw.placeholder).toContain("已保存");
});

test("远程使用：没有团队时只说明前提，不请求后台", async () => {
  m.spaces = [];
  await act(async () => root.render(<RemoteAccess accountBots={[]} onAuthorize={() => {}} />));
  expect(el.textContent).toContain("登录团队后可用");
  expect(m.invoke).not.toHaveBeenCalled();
});

test("远程使用：允许其他电脑需核对指纹；新建 MCP 明示 Hub 托管并转入授权", async () => {
  m.invoke.mockImplementation(async (_: string, a: { action: string }) => ({
    devices: [{ id: "me", name: "本机", self: true, online: true, fingerprint: "AA" }, { id: "d2", name: "书房", self: false, online: true, fingerprint: "BB", allowed: false, changed: false }],
    phones: [], mcp_list: { connectors: [], url: "https://hub.example/mcp" }, mcp_create: { bot: "b1", bot_pub_key: "k", name: "Claude" },
  } as Record<string, unknown>)[a.action]);
  m.prompt.mockResolvedValue("Claude");
  const authorize = vi.fn();
  await act(async () => root.render(<RemoteAccess accountBots={[]} onAuthorize={authorize} />));
  m.confirm.mockResolvedValueOnce(false);
  await click(el.querySelector<HTMLInputElement>('input[aria-label="允许 书房 管理本机"]')!);
  expect(m.invoke.mock.calls.some(([, a]) => a.action === "allow")).toBe(false);
  await click(el.querySelector<HTMLInputElement>('input[aria-label="允许 书房 管理本机"]')!);
  expect(m.invoke).toHaveBeenCalledWith("remote_access", { action: "allow", data: { space: "sp", id: "d2", on: true, fingerprint: "BB" } });
  await click(button("新建"));
  expect(authorize).toHaveBeenCalledWith(expect.objectContaining({ id: "b1", hosted: true, space: "sp" }));
});
