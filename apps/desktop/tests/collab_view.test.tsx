// @vitest-environment happy-dom
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}) }));

import { api } from "../src/api";
import { HubCapsuleView } from "../src/pages/CapsulesPage";
import { progressText } from "../src/components/CollabView";

let box: HTMLDivElement;
let root: Root;
const progress = { total: 2, done: 1, active: 0, waiting: 1, unclaimed: 0, cancelled: 0 };
const base = { from_user: "u1", from_name: "提单人", to_user: null, to_name: null, body: "", project_id: "p", project_remote: null, task_title: null, created_at: 1, updated_at: 1, comments: 0 };
const parent = {
  ...base, id: "p1", no: 12, title: "支付重试", status: "tracking", is_parent: true, progress, can_cancel: true, can_claim: false, can_release: false, can_reopen: false,
  collab_notice: ["飞书表已关闭，但还有 1 项子任务未完成"],
  subtasks: [
    { id: "k1", no: 13, title: "前端：按钮", status: "done", holder_name: "阿一", updated_at: 1 },
    { id: "k2", no: 14, title: "后端：幂等", status: "pool", holder_name: "阿二", reserved: true, updated_at: 1 },
  ],
};
const child = {
  ...base, id: "k2", no: 14, title: "后端：幂等", status: "pool", parent_id: "p1", reserved_for: "阿二", can_claim: false, can_release: true, can_reopen: false, can_cancel: true,
  parent: { id: "p1", no: 12, title: "支付重试", status: "tracking", progress },
};

beforeEach(() => {
  (globalThis as any).IS_REACT_ACT_ENVIRONMENT = true;
  box = document.body.appendChild(document.createElement("div"));
  root = createRoot(box);
  vi.spyOn(api, "hub").mockImplementation(async (_m: string, path: string) => ({ capsule: path.endsWith("k2") ? child : parent, events: [] }) as any);
});
afterEach(() => { act(() => root.unmount()); box.remove(); vi.restoreAllMocks(); });

it("需求显示进度与子任务，点开子任务后可返回需求，且不能直接认领或完成", async () => {
  await act(async () => root.render(<HubCapsuleView id="p1" spaceId="s" me={{ id: "u1", role: "member" }} onClose={() => {}} />));
  const text = () => document.body.textContent ?? "";
  expect(text()).toContain("1/2 已完成");
  expect(text()).toContain("还有 1 项子任务未完成");
  expect(text()).toContain("待绑定");
  expect(text()).toContain("取消整单");
  expect(text()).not.toMatch(/认领此事项|标记完成|释放回待认领池/);
  const row = [...document.querySelectorAll<HTMLButtonElement>(".cap-subtask")].find((b) => b.textContent!.includes("#H-14"))!;
  await act(async () => row.click());
  expect(text()).toContain("属于需求 #H-12");
  expect(text()).toContain("已预留给 阿二");
  expect(text()).toContain("释放回待认领池");
  expect(text()).not.toContain("认领此事项");
});

it("进度文案说明无人负责与已取消", () => {
  expect(progressText({ total: 3, done: 1, active: 1, waiting: 0, unclaimed: 1, cancelled: 2 })).toBe("1/3 已完成 · 1 项无人负责 · 已取消 2 项");
});
