// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { TeamBackup } from "../src/pages/TeamBackup";
import { api } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("../src/api", () => ({ api: { hub: vi.fn(), hubBackup: vi.fn() }, errText: String }));
async function render(state?: object) {
  if (state) vi.mocked(api.hub).mockResolvedValue({ holders: [], ...state });
  else vi.mocked(api.hub).mockRejectedValue(new Error("404"));
  const el = document.createElement("div");
  const root = createRoot(el);
  await act(async () => root.render(<TeamBackup spaceId="team" />));
  const text = el.textContent;
  const fields = el.querySelectorAll('input[type="password"]').length;
  await act(async () => root.unmount());
  return { text, fields };
}

test("状态接口不可用时不显示未初始化或初始化按钮", async () => {
  const { text, fields } = await render();
  expect(text).toContain("请运维");
  expect(text).not.toContain("尚未初始化");
  expect(fields).toBe(0);
});
test("仅管理员看到口令确认和初始化入口", async () => {
  const empty = { health: "empty", can_initialize: true };
  expect((await render(empty)).fields).toBe(0);
  const admin = await render({ ...empty, admin: true });
  expect(admin.fields).toBe(2);
  expect(admin.text).toContain("一键初始化");
});
test("副本和成员独立计数，演练仅管理员可见", async () => {
  const ready = { health: "limited", holders: [{ name: "小张", copies: 2, verified_at: 10 }],
    copies: 2, members: 1, current: true, managed: true, password_set: true };
  const member = await render(ready);
  expect(member.text).toContain("2 份副本 · 1 名成员");
  expect(member.text).toContain("小张");
  expect(member.fields).toBe(0);
  expect((await render({ ...ready, admin: true })).text).toContain("只读恢复演练");
});
