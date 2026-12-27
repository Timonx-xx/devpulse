// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api } from "../src/api";
import { AuditDialog } from "../src/components/TeamOwner";

let el: HTMLDivElement;
let root: Root;
const log = (seq: number, action: string, no = seq) => ({ seq, at: 1, actor_name: "小林", action, target_id: "c", target_kind: "capsule", detail: { no } });
const text = () => document.querySelector(".dialog")!.textContent!;
const rows = () => document.querySelectorAll(".audit-list li").length;
const click = (label: string) => act(async () => {
  const b = [...document.querySelectorAll<HTMLButtonElement>("button")].find((x) => x.textContent === label);
  if (!b) throw new Error("缺少按钮 " + label);
  b.click();
});
const pick = async (label: string) => {
  await act(async () => document.querySelector<HTMLButtonElement>(".audit-filter .select")!.click());
  await act(async () => {
    const o = [...document.querySelectorAll<HTMLButtonElement>("[role=option]")].find((x) => x.textContent === label);
    if (!o) throw new Error("缺少选项 " + label);
    o.click();
  });
};
const mount = () => act(async () => root.render(<AuditDialog spaceId="a" isAdmin onClose={() => {}} />));

beforeEach(() => { el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.restoreAllMocks(); });

test("选中动作后由 Hub 筛选，翻页保留条件，可清除", async () => {
  const hub = vi.spyOn(api, "hub").mockImplementation(async (_m, path) => {
    if (path.includes("before=9")) return { logs: [log(3, "capsule.release")], has_more: false };
    if (path.includes("action=capsule.release")) return { logs: [log(9, "capsule.release")], has_more: true };
    return { logs: [log(10, "capsule.cancel"), log(9, "capsule.release")], has_more: false };
  });
  await mount();
  expect(hub).toHaveBeenLastCalledWith("GET", "/api/audit?limit=50", undefined, "a");
  expect(rows()).toBe(2);
  await pick("释放回池");
  expect(hub).toHaveBeenLastCalledWith("GET", "/api/audit?limit=50&action=capsule.release", undefined, "a");
  expect(rows()).toBe(1);
  await click("加载更早的记录");
  expect(hub).toHaveBeenLastCalledWith("GET", "/api/audit?limit=50&action=capsule.release&before=9", undefined, "a");
  expect(rows()).toBe(2);
  await click("清除筛选");
  expect(hub).toHaveBeenLastCalledWith("GET", "/api/audit?limit=50", undefined, "a");
  expect(text()).toContain("取消/停止协作胶囊 #H-10");
});

test("下拉按类别分组，每组标题只出现一次", async () => {
  vi.spyOn(api, "hub").mockResolvedValue({ logs: [], has_more: false });
  await mount();
  expect(text()).toContain("暂无记录");
  await act(async () => document.querySelector<HTMLButtonElement>(".audit-filter .select")!.click());
  const groups = [...document.querySelectorAll(".menu-caption")].map((g) => g.textContent);
  expect(groups.slice(0, 3)).toEqual(["协作胶囊", "越权被拒", "成员"]);
  expect(new Set(groups).size).toBe(groups.length);
});

test("筛选无结果时写明动作，不与加载失败混淆", async () => {
  vi.spyOn(api, "hub").mockImplementation(async (_m, path) => ({ logs: path.includes("action=") ? [] : [log(1, "capsule.cancel")], has_more: false }));
  await mount();
  await pick("认领被拒");
  expect(text()).toContain("没有「认领被拒」记录");
  expect(document.querySelector("[role=alert]")).toBeNull();
});

test("加载失败显示原因且不残留上次结果，重试沿用当前筛选", async () => {
  let down = false;
  const hub = vi.spyOn(api, "hub").mockImplementation(async (_m, path) => {
    if (down) throw new Error("连接超时");
    return { logs: [log(1, path.includes("action=") ? "capsule.release" : "capsule.cancel")], has_more: false };
  });
  await mount();
  down = true;
  await pick("释放回池");
  expect(document.querySelector("[role=alert]")!.textContent).toContain("加载失败：连接超时");
  expect(rows()).toBe(0);
  expect(text()).not.toContain("没有「");
  down = false;
  await click("重试");
  expect(hub).toHaveBeenLastCalledWith("GET", "/api/audit?limit=50&action=capsule.release", undefined, "a");
  expect(document.querySelector("[role=alert]")).toBeNull();
  expect(rows()).toBe(1);
});

test("翻页失败保留已加载记录，重试从断点继续", async () => {
  let down = true;
  const hub = vi.spyOn(api, "hub").mockImplementation(async (_m, path) => {
    if (!path.includes("before=")) return { logs: [log(5, "capsule.cancel")], has_more: true };
    if (down) throw new Error("连接超时");
    return { logs: [log(4, "capsule.cancel")], has_more: false };
  });
  await mount();
  await click("加载更早的记录");
  expect(rows()).toBe(1);
  down = false;
  await click("重试");
  expect(hub).toHaveBeenLastCalledWith("GET", "/api/audit?limit=50&before=5", undefined, "a");
  expect(rows()).toBe(2);
});

test("旧 Hub 忽略筛选参数时提示升级，不展示未筛选的记录", async () => {
  vi.spyOn(api, "hub").mockResolvedValue({ logs: [log(2, "capsule.cancel"), log(1, "capsule.release")], has_more: true });
  await mount();
  await pick("释放回池");
  expect(document.querySelector("[role=alert]")!.textContent).toContain("请先升级团队中心");
  expect(rows()).toBe(0);
});

test("快速切换筛选时丢弃先前请求的迟到结果", async () => {
  let late!: (v: unknown) => void;
  vi.spyOn(api, "hub").mockImplementation((_m, path) => {
    if (path.includes("capsule.release")) return new Promise((r) => { late = r; });
    return Promise.resolve({ logs: [log(1, "capsule.cancel")], has_more: false });
  });
  await mount();
  await pick("释放回池");
  await pick("取消或停止");
  await act(async () => late({ logs: [log(7, "capsule.release")], has_more: false }));
  expect(rows()).toBe(1);
  expect(text()).toContain("取消/停止协作胶囊 #H-1");
  expect(text()).not.toContain("#H-7");
});
