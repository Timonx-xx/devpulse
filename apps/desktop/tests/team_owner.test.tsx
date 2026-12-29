// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type HubSpaceState, type Space } from "../src/api";
import { ModalHost } from "../src/components/Modals";
import { auditText } from "../src/components/TeamOwner";
import { TeamPage } from "../src/pages/TeamPage";
import { actions } from "../src/store";

let el: HTMLDivElement;
let root: Root;
const user = (id: string, role: string, is_owner?: boolean) => ({ id, username: id, display_name: id, role, is_owner, disabled: false, last_seen: null, online: false });
const button = (text: string, scope: ParentNode = document) => [...scope.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes(text));
const click = (text: string) => act(async () => { const b = button(text); if (!b) throw new Error("缺少按钮 " + text); b.click(); });
const row = (name: string) => [...el.querySelectorAll<HTMLElement>(".contact")].find((r) => r.querySelector("b")!.textContent === name)!;
const openRowMenu = async (name: string) => {
  const trigger = row(name).querySelector<HTMLButtonElement>('button[aria-label="更多操作"]');
  if (!trigger) return null;
  await act(async () => trigger.click());
  return document.querySelector<HTMLElement>('[role="menu"]');
};
const closeMenu = async () => {
  if (document.querySelector('[role="menu"]')) {
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
  }
};

async function mount(me: string, users: ReturnType<typeof user>[], transfer: unknown = null) {
  const team = { space_id: "a", team_id: "t", name: "研发", url: "https://a.example", connected: true, user: users.find((u) => u.id === me) } as unknown as HubSpaceState;
  vi.spyOn(api, "listSpaces").mockResolvedValue([{ id: "a", name: "研发", kind: "team" } as Space]);
  vi.spyOn(api, "hubSpaces").mockResolvedValue([team]);
  vi.spyOn(api, "listProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubStreamStatus").mockResolvedValue([]);
  const hub = vi.spyOn(api, "hub").mockImplementation(async (_m, path) => {
    if (path === "/api/contacts") return { users };
    if (path === "/api/team/owner/transfer") return { transfer, ok: true };
    return {};
  });
  await actions.refreshSpaces();
  actions.selectSpace("a", { kind: "team" });
  await act(async () => root.render(<><TeamPage /><ModalHost /></>));
  await click("通讯录");
  return hub;
}
beforeEach(() => { localStorage.clear(); Object.defineProperty(window, "innerWidth", { value: 1400, configurable: true }); window.dispatchEvent(new Event("resize")); el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.restoreAllMocks(); });

test("管理员只能管理普通成员，任免与移交仅超级管理员可见", async () => {
  const users = [user("boss", "admin", true), user("amy", "admin", false), user("ben", "admin", false), user("cat", "member", false)];
  await mount("amy", users);
  expect(row("boss").textContent).toContain("超级管理员");
  for (const name of ["boss", "ben"]) expect(await openRowMenu(name)).toBeNull();
  const catMenu = (await openRowMenu("cat"))!;
  expect(catMenu).toBeTruthy();
  expect(button("停用", catMenu)).toBeTruthy();
  expect(button("设为管理员", catMenu)).toBeUndefined();
  await closeMenu();
  await act(async () => root.unmount());
  root = createRoot(el);
  await mount("boss", users);
  const bossCatMenu = (await openRowMenu("cat"))!;
  expect(button("设为管理员", bossCatMenu)).toBeTruthy();
  await closeMenu();
  const bossBenMenu = (await openRowMenu("ben"))!;
  expect(button("改为成员", bossBenMenu)).toBeTruthy();
  await closeMenu();
});

test("移交需输入密码，接收人可接受", async () => {
  const users = [user("boss", "admin", true), user("cat", "member", false)];
  let hub = await mount("boss", users);
  const catMenu = (await openRowMenu("cat"))!;
  await act(async () => button("移交超级管理员", catMenu)!.click());
  expect(button("发起移交")!.disabled).toBe(true);
  const input = document.querySelector<HTMLInputElement>(".dialog input[type=password]")!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "example");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await click("发起移交");
  expect(hub).toHaveBeenCalledWith("POST", "/api/team/owner/transfer", { action: "start", to_user_id: "cat", password: "example" }, "a");
  await act(async () => root.unmount());
  root = createRoot(el);
  hub = await mount("cat", users, { id: "t1", from_user: "boss", from_name: "boss", to_user: "cat", to_name: "cat", expires_at: Date.now() + 3_600_000 });
  expect(el.textContent).toContain("请你接任超级管理员");
  await click("拒绝");
  expect(hub).toHaveBeenCalledWith("POST", "/api/team/owner/transfer", { action: "decline", id: "t1" }, "a");
});

test("旧 Hub 没有超级管理员时保留管理员原有操作", async () => {
  await mount("amy", [user("amy", "admin"), user("ben", "admin")]);
  const benMenu = (await openRowMenu("ben"))!;
  expect(button("改为成员", benMenu)).toBeTruthy();
  expect(button("移交", benMenu)).toBeUndefined();
  await closeMenu();
});

test("审计描述覆盖角色变化与下架理由", () => {
  expect(auditText({ action: "member.role", detail: { name: "cat", from: "member", to: "admin" } })).toBe("将 cat 由成员改为管理员");
  expect(auditText({ action: "store.remove", detail: { name: "规范", author_name: "ben", reason: "过期" } })).toBe("下架 「规范」（ben），理由：过期");
  expect(auditText({ action: "new.action", detail: {} })).toBe("new.action");
});

test("审计描述写明胶囊操作人身份与拒绝理由", () => {
  expect(auditText({ action: "capsule.release", detail: { no: 7, role_label: "管理员" } })).toBe("将协作胶囊 #H-7 释放回待认领池（身份：管理员）");
  expect(auditText({ action: "capsule.claim_denied", detail: { no: 7, reason: "不在该项目成员中" } })).toBe("越权尝试认领协作胶囊 #H-7，已被服务端拒绝，理由：不在该项目成员中");
  expect(auditText({ action: "member.reset_password", detail: { name: "cat" } })).toBe("重置了 cat 的登录密码");
  expect(auditText({ action: "member.cli_reset_password", detail: { name: "boss" } })).toBe("在服务器上重置了 boss 的登录密码");
  expect(auditText({ action: "member.change_password", detail: { name: "cat" } })).toBe("cat 修改了自己的登录密码");
});

test("管理员可在通讯录重置普通成员密码并一次性展示临时密码，本人可修改密码", async () => {
  const users = [user("boss", "admin", true), user("amy", "admin", false), user("cat", "member", false)];
  const hub = await mount("amy", users);
  hub.mockImplementation(async (method, path) => {
    if (path === "/api/contacts") return { users };
    if (path === "/api/team/owner/transfer") return { transfer: null, ok: true };
    if (method === "POST" && path === "/api/members/cat/reset-password") {
      return { ok: true, username: "cat", display_name: "cat", temporary_password: "AbCd-2345-EfGh-6789" };
    }
    if (method === "POST" && path === "/api/auth/change-password") {
      return { ok: true };
    }
    return {};
  });

  // 管理员不能重置超管，可重置普通成员
  expect(await openRowMenu("boss")).toBeNull();
  const catMenu = (await openRowMenu("cat"))!;
  expect(button("重置密码", catMenu)).toBeTruthy();
  await act(async () => button("重置密码", catMenu)!.click());
  await click("确认重置");

  expect(hub).toHaveBeenCalledWith("POST", "/api/members/cat/reset-password", {}, "a");
  const pwInput = document.querySelector<HTMLInputElement>('input[aria-label="一次性临时密码"]')!;
  expect(pwInput?.value).toBe("AbCd-2345-EfGh-6789");
  await click("关闭");

  // 本人行提供「改密码」按钮并提交到 /api/auth/change-password
  const selfBtn = button("改密码", row("amy"));
  expect(selfBtn).toBeTruthy();
  await act(async () => selfBtn!.click());
  const setVal = async (label: string, val: string) => {
    const inp = document.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(inp, val);
      inp.dispatchEvent(new Event("input", { bubbles: true }));
    });
  };
  await setVal("当前密码", "oldPass123");
  await setVal("新密码", "newPass456");
  await setVal("确认新密码", "newPass456");
  await click("确认修改");
  expect(hub).toHaveBeenCalledWith(
    "POST",
    "/api/auth/change-password",
    { current_password: "oldPass123", new_password: "newPass456" },
    "a",
  );
});
