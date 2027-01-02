// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type HubSpaceState, type Space } from "../src/api";
import { ModalHost } from "../src/components/Modals";
import { Sidebar } from "../src/components/Sidebar";
import { TeamPage } from "../src/pages/TeamPage";
import { actions, getState, useStore } from "../src/store";

const hubOf = (id: string, name: string, role = "member"): HubSpaceState => ({
  space_id: id, team_id: `t-${id}`, name, url: `https://${id}.example`, connected: true, require_commit_hook: false,
  user: { id: "u1", username: "me", display_name: "小满", role },
} as HubSpaceState);
const spaceOf = (id: string, name: string, kind: "local" | "team") => ({ id, name, kind }) as Space;

let hubs: HubSpaceState[];
let el: HTMLDivElement;
let root: Root;
function Shell() {
  const view = useStore((s) => s.view);
  return <><Sidebar />{view.kind === "team" && <TeamPage key={String(!!view.connect)} connectMode={view.connect} />}<ModalHost /></>;
}
const find = (text: string) => [...document.querySelectorAll<HTMLElement>("button")].find((b) => b.textContent?.includes(text));
const click = (text: string) => act(async () => { const b = find(text); if (!b) throw new Error("缺少按钮 " + text); b.click(); });
const type = (input: HTMLInputElement, v: string) => act(async () => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, v);
  input.dispatchEvent(new Event("input", { bubbles: true }));
});
const openSwitcher = () => act(async () => document.querySelector<HTMLElement>(".space-sw")!.click());

beforeEach(async () => {
  localStorage.clear();
  hubs = [hubOf("a", "研发一组")];
  vi.spyOn(api, "listSpaces").mockImplementation(async () => [spaceOf("me", "个人空间", "local"), ...hubs.map((h) => spaceOf(h.space_id, h.name, "team"))]);
  vi.spyOn(api, "hubSpaces").mockImplementation(async () => hubs);
  vi.spyOn(api, "listProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubSyncProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubStreamStatus").mockResolvedValue([]);
  vi.spyOn(api, "hub").mockResolvedValue({});
  await actions.refreshSpaces();
  actions.selectSpace("a", { kind: "team" });
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
  await act(async () => root.render(<Shell />));
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.restoreAllMocks(); });

test("已在一个团队时可从空间切换器加入第二个团队，并来回切换", async () => {
  const auth = vi.spyOn(api, "hubAuth").mockImplementation(async () => { hubs = [...hubs, hubOf("b", "专项二组")]; return hubs[1]; });
  await openSwitcher();
  await click("加入或部署团队");
  expect(el.textContent).toContain("可加入多个团队");
  await click("用邀请码加入");
  const inputs = [...el.querySelectorAll<HTMLInputElement>(".page input")];
  const by = (re: RegExp) => inputs.find((i) => re.test(`${i.closest("label")?.textContent} ${i.placeholder}`))!;
  await type(by(/中心地址/), "https://b.example");
  await type(by(/邀请码/), "INV");
  await type(by(/用户名/), "me2");
  await click("注册并加入团队");
  expect(auth).toHaveBeenCalledWith("https://b.example", "register", expect.objectContaining({ invite_code: "INV" }));
  expect(getState().hubSpaces.map((h) => h.name)).toEqual(["研发一组", "专项二组"]);
  expect(getState().activeSpaceId).toBe("b");

  await openSwitcher();
  await click("研发一组");
  expect(getState().activeSpaceId).toBe("a");
});

test("成员只读团队名称；管理员改名后同步到本机", async () => {
  expect(el.querySelector(".team-name-v")!.textContent).toBe("研发一组");
  await click("团队菜单");
  expect(find("更换中心地址…")).toBeTruthy();
  expect(find("重命名团队…")).toBeUndefined();
  await act(async () => document.querySelector<HTMLElement>(".menu-scrim")!.click());

  hubs = [hubOf("a", "研发一组", "admin")];
  const hub = vi.spyOn(api, "hub").mockImplementation(async (m, _p, body: any) => {
    if (m === "PUT") hubs = [hubOf("a", body.name, "admin")];
    return {};
  });
  await act(async () => { await actions.refreshSpaces(); });
  await click("团队菜单");
  await click("重命名团队…");
  await type(document.querySelector<HTMLInputElement>(".scrim input")!, "平台组");
  await act(async () => { [...document.querySelectorAll<HTMLElement>(".scrim button")].at(-1)!.click(); });
  expect(hub).toHaveBeenCalledWith("PUT", "/api/team", { name: "平台组" }, "a");
  expect(el.querySelector(".team-name-v")!.textContent).toBe("平台组");
  expect(el.querySelector(".space-sw-name")!.textContent).toBe("平台组");
});

test("配对第二个 Hub 只提交配对码，保留原空间", async () => {
  const auth = vi.spyOn(api, "hubAuth").mockImplementation(async () => {
    hubs = [...hubs, hubOf("b", "个人 Hub")];
    return hubs[1];
  });
  vi.spyOn(api, "hubProbe").mockResolvedValue({ features: ["pairing_v1"] } as Awaited<ReturnType<typeof api.hubProbe>>);
  await openSwitcher();
  await click("加入或部署团队");
  expect(el.querySelector('.page input[type="password"]')).toBeNull();
  const inputs = [...el.querySelectorAll<HTMLInputElement>(".page input")];
  await type(inputs.find(i => i.closest("label")?.textContent?.includes("中心地址"))!, "https://b.example");
  await type(inputs.find(i => i.closest("label")?.textContent?.includes("配对码"))!, "abcd-1234-efab-5678");
  await click("配对并连接");
  expect(auth).toHaveBeenCalledWith("https://b.example", "pair", { code: "abcd1234efab5678" });
  expect(getState().activeSpaceId).toBe("b");
  expect(getState().hubSpaces.map(h => h.space_id)).toEqual(["a", "b"]);
});

test("设备授权只操作当前 Hub，配对码不进入本地存储", async () => {
  const request = vi.spyOn(api, "hub").mockImplementation(async (m, path) => {
    if (m === "POST" && path === "/api/pairing") return { code: "abcd-1234-abcd-1234", expires_at: Date.now() + 300000 };
    return {};
  });
  await click("设备授权");
  await click("生成配对码");
  expect(request).toHaveBeenCalledWith("POST", "/api/pairing", undefined, "a");
  expect(el.textContent).toContain("abcd-1234-abcd-1234");
  expect(JSON.stringify(localStorage)).not.toContain("abcd-1234-abcd-1234");
  await click("作废未用配对码");
  expect(request).toHaveBeenCalledWith("DELETE", "/api/pairing", undefined, "a");
  expect(el.textContent).not.toContain("abcd-1234-abcd-1234");
});
