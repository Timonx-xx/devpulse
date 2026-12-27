import { afterEach, expect, it, vi } from "vitest";
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
import { api } from "../src/api";
import { memberWorkNotice } from "../src/memberWork";

afterEach(() => vi.restoreAllMocks());

it("离开前说明受影响数量", async () => {
  const hub = vi.spyOn(api, "hub").mockResolvedValue({ capsules: 2, dispatches: 1 });
  expect(await memberWorkNotice("u1", "sp", "p 1")).toBe("名下有2 个未完成胶囊将退回待认领池或发起人，1 个进行中的派活将取消。");
  expect(hub).toHaveBeenCalledWith("GET", "/api/members/u1/work?project_id=p%201", undefined, "sp");
});

it("没有工作或旧版 Hub 不支持时不提示", async () => {
  vi.spyOn(api, "hub").mockResolvedValueOnce({ capsules: 0, dispatches: 0 }).mockRejectedValueOnce(new Error("404"));
  expect(await memberWorkNotice("u1", null)).toBe("");
  expect(await memberWorkNotice("u1", null)).toBe("");
});
