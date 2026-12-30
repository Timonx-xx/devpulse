// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const m = vi.hoisted(() => ({
  taskPlaces: vi.fn(),
  taskOpenFolder: vi.fn(async () => {}),
  taskOpenTerminal: vi.fn(async () => {}),
}));
vi.mock("../src/api", async (orig) => ({ ...(await orig<typeof import("../src/api")>()), api: m }));

import { OpenLocationButtons, useTaskPlaces } from "../src/components/OpenLocation";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
let root: Root;
const Host = ({ foreign = false, stamp = "1" }) => <OpenLocationButtons taskId="t1" places={useTaskPlaces("t1", foreign, stamp)} />;
const render = (p: { foreign?: boolean; stamp?: string } = {}) => act(async () => { root.render(<Host {...p} />); });
const button = (label: string) => document.querySelector<HTMLButtonElement>(`button[aria-label="${label}"]`);
const click = (el: HTMLElement) => act(async () => { el.click(); });

beforeEach(() => {
  vi.clearAllMocks();
  const el = document.createElement("div");
  document.body.append(el);
  root = createRoot(el);
});
afterEach(() => { act(() => root.unmount()); document.body.innerHTML = ""; });

test("项目目录与独立工作区都在时弹菜单选择，只传任务 ID 与种类", async () => {
  m.taskPlaces.mockResolvedValue({ project: "/p", worktree: "/w", session: null });
  await render();
  await click(button("打开目录")!);
  const items = [...document.querySelectorAll<HTMLButtonElement>("[role=menuitem]")];
  expect(items).toHaveLength(2);
  await click(items[1]);
  expect(m.taskOpenFolder).toHaveBeenCalledWith("t1", "worktree");
  await click(button("在项目根目录打开终端")!);
  expect(m.taskOpenTerminal).toHaveBeenCalledWith("t1");
});

test("只有项目目录时直接打开；工作区状态变化后重新查询", async () => {
  m.taskPlaces.mockResolvedValue({ project: "/p", worktree: null, session: null });
  await render();
  await click(button("打开项目目录")!);
  expect(m.taskOpenFolder).toHaveBeenCalledWith("t1", "project");
  m.taskPlaces.mockResolvedValue({ project: "/p", worktree: "/w", session: null });
  await render({ stamp: "2" });
  expect(button("打开目录")).not.toBeNull();
});

test("没有项目的会话只给终端；其他设备上的任务不查询也不显示", async () => {
  m.taskPlaces.mockResolvedValue({ project: null, worktree: null, session: "/s" });
  await render();
  expect(document.querySelectorAll("button")).toHaveLength(1);
  expect(button("在会话目录打开终端")).not.toBeNull();
  m.taskPlaces.mockClear();
  await render({ foreign: true, stamp: "3" });
  expect(document.querySelectorAll("button")).toHaveLength(0);
  expect(m.taskPlaces).not.toHaveBeenCalled();
});
