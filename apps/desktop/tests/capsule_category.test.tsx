// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type HubSpaceState, type Space } from "../src/api";
import { capsuleCategoryOf, composeCapsuleTitle, splitCapsuleTitle } from "../src/capsuleCategory";
import { CapsulesPage, loadLocalCapsules } from "../src/pages/CapsulesPage";
import { actions } from "../src/store";

const cap = (no: number, title: string, category?: string | null) => ({
  id: `c${no}`, no, title, category, from_user: "u2", from_name: "小博", to_user: null, to_name: null, body: "",
  project_id: "p1", project_name: "商城", project_remote: null, task_title: null, status: "pool", created_at: 1, updated_at: 1, comments: 0,
});
// 模拟旧团队中心：忽略 category 参数，且 #2 不返回类别字段
const capsules = [cap(1, "白屏", "bug"), cap(2, "运维：扩容"), cap(3, "普通事项", null)];

let el: HTMLDivElement;
let root: Root;
let hub: ReturnType<typeof vi.spyOn>;
const buttons = () => [...document.querySelectorAll<HTMLElement>("button")];
const click = (text: string) => act(async () => {
  const b = buttons().find((x) => x.textContent?.trim().startsWith(text));
  if (!b) throw new Error("缺少按钮 " + text);
  b.click();
});
const cards = () => [...el.querySelectorAll(".capsule-card")].map((c) => [c.querySelector(".cap-cat")?.textContent ?? null, c.querySelector(".cap-t")!.textContent]);
const type = (v: string) => act(async () => {
  const input = document.querySelector<HTMLInputElement>(".cap-title-row input")!;
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, v);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});
const mount = async (connected: boolean) => {
  const state = { space_id: "a", team_id: "t", name: "研发", url: "https://a.example", connected, require_commit_hook: false,
    user: { id: "u1", username: "me", display_name: "小满", role: "member" } } as HubSpaceState;
  vi.spyOn(api, "listSpaces").mockResolvedValue([{ id: "me", name: "个人空间", kind: "local" }, { id: "a", name: "研发", kind: "team" }] as Space[]);
  vi.spyOn(api, "hubSpaces").mockResolvedValue([state]);
  await actions.refreshSpaces();
  actions.selectSpace("a", { kind: "capsules" });
  await act(async () => root.render(<CapsulesPage />));
};

beforeEach(() => {
  localStorage.clear();
  vi.spyOn(api, "listProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubSyncProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubStreamStatus").mockResolvedValue([]);
  vi.spyOn(api, "capsuleQueue").mockResolvedValue([]);
  hub = vi.spyOn(api, "hub").mockImplementation(async (method: string, path: string) => {
    if (method === "POST") return { capsule: { id: "new" } };
    if (path.startsWith("/api/capsules")) return { capsules };
    if (path === "/api/contacts") return { users: [] };
    if (path === "/api/projects") return { projects: [{ id: "p1", slug: "mall", name: "商城" }] };
    return {};
  });
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.restoreAllMocks(); });

test("标题前缀拆分与拼接", () => {
  expect(splitCapsuleTitle("【复盘】发布回滚")).toEqual({ category: "retro", content: "发布回滚" });
  expect(splitCapsuleTitle("需求评审纪要")).toEqual({ category: null, content: "需求评审纪要" });
  expect(composeCapsuleTitle("bug", "缺陷: 白屏")).toBe("缺陷：白屏");
  expect(composeCapsuleTitle("bug", "  ")).toBe("");
  expect(capsuleCategoryOf({ title: "接力：x", category: "ops" })).toBe("ops");
});

test("认领池显示类别徽标并可按类别筛选", async () => {
  await mount(true);
  await click("待认领池");
  expect(cards()).toEqual([["缺陷", "白屏"], ["运维", "扩容"], [null, "普通事项"]]);
  await click("运维");
  expect(hub.mock.calls.some((c: unknown[]) => c[1] === "/api/capsules?box=pool&category=ops")).toBe(true);
  expect(cards()).toEqual([["运维", "扩容"]]);
  await click("复盘");
  expect(el.textContent).toContain("暂无「复盘」类胶囊");
});

test("选择类别并输入内容后按「类别：内容」提交", async () => {
  await mount(true);
  await click("提单或发送胶囊");
  await act(async () => document.querySelector<HTMLElement>('[aria-label^="所属团队项目"]')!.click());
  await act(async () => document.querySelector<HTMLElement>('[role="option"]')!.click());
  await act(async () => document.querySelector<HTMLElement>('[aria-label^="胶囊类别"]')!.click());
  expect([...document.querySelectorAll('[role="option"]')].map((o) => o.textContent)).toEqual(["接力", "需求", "缺陷", "运维", "决策", "复盘"]);
  await act(async () => [...document.querySelectorAll<HTMLElement>('[role="option"]')][2].click());
  await type("登录白屏");
  expect(document.body.textContent).toContain("标题：缺陷：登录白屏");
  await click("提交到待认领池");
  expect(hub).toHaveBeenCalledWith("POST", "/api/capsules", expect.objectContaining({ title: "缺陷：登录白屏", category: "bug", to_user: null }), "a");
});

test("本机旧快照底层回填逻辑保留，但未连接团队时不展示本机快照入口", async () => {
  const old = (no: number, title: string) => ({ id: `l${no}`, no, title, body: "", project_remote: null, task_title: null, context: null, created_at: 1, updated_at: 1 });
  localStorage.setItem("dp.localCapsules.v1", JSON.stringify([old(1, "接力：重构"), old(2, "决策：选型")]));
  expect(loadLocalCapsules().map((c) => [c.category, c.title])).toEqual([["relay", "接力：重构"], ["decision", "决策：选型"]]);
  await mount(false);
  expect(cards()).toEqual([]);
  expect(el.textContent).toContain("团队未连接");
  expect(el.textContent).not.toContain("本机快照");
});
