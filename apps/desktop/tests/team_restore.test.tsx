// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { api } from "../src/api";
import { TeamBackup } from "../src/pages/TeamBackup";
import { TeamRestore } from "../src/pages/TeamRestore";

vi.mock("../src/api", () => ({ api: { hubRestore: vi.fn(), hub: vi.fn(), hubBackup: vi.fn() }, errText: (e: Error) => e.message }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

test("重建失败可重试，成功后展示每位成员的新密码", async () => {
  const box = document.createElement("div");
  document.body.append(box);
  const root = createRoot(box);
  await act(async () => root.render(<TeamRestore spaceId="s1" />));
  const type = (label: string, value: string) =>
    act(async () => {
      const el = box.querySelector<HTMLInputElement>(`[aria-label="${label}"]`)!;
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(el, value);
      el.dispatchEvent(new Event("input", { bubbles: true }));
    });
  const button = (text: string) => [...box.querySelectorAll("button")].find((b) => b.textContent!.includes(text))!;
  await act(async () => button("服务器丢失").click());
  expect(button("选择恢复文件并重建").disabled).toBe(true);
  await type("新 Hub 地址", "https://new.example.com");
  await type("备份恢复口令", "changeme");

  vi.mocked(api.hubRestore).mockRejectedValueOnce(new Error("这个 Hub 已有团队数据，不能覆盖"));
  await act(async () => button("选择恢复文件并重建").click());
  expect(box.textContent).toContain("不能覆盖");

  vi.mocked(api.hubRestore).mockResolvedValueOnce({
    accounts: [{ username: "dev", display_name: "小李", role: "member", password: "changeme" }],
    switched: false, url: "https://new.example.com", snapshot_at: 1,
  });
  await act(async () => button("选择恢复文件并重建").click());
  expect(api.hubRestore).toHaveBeenLastCalledWith("s1", "https://new.example.com", "changeme", "");
  expect(box.textContent).toContain("团队已重建");
  expect(box.textContent).toContain("小李");
  expect(box.textContent).toContain("更换中心地址");
  await act(async () => root.unmount());
});

test("飞书凭据改过后提示管理员重新封存", async () => {
  vi.mocked(api.hub).mockResolvedValue({
    admin: true, initialized: true, can_initialize: false, current: true, managed: true, reseal_needed: true,
    health: "healthy", password_set: true, created_at: 1, bytes: 1, members: 0, copies: 0, holders: [],
  });
  const box = document.createElement("div");
  document.body.append(box);
  const root = createRoot(box);
  await act(async () => root.render(<TeamBackup spaceId="s1" />));
  expect(box.textContent).toContain("备份里仍是旧凭据");
  const input = box.querySelector<HTMLInputElement>('[aria-label="恢复口令"]')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "changeme-changeme");
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });
  await act(async () => [...box.querySelectorAll("button")].find((b) => b.textContent!.includes("重新封存"))!.click());
  expect(api.hubBackup).toHaveBeenCalledWith("s1", "reseal", "changeme-changeme");
  await act(async () => root.unmount());
});
