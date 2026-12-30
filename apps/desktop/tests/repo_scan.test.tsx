// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

const m = vi.hoisted(() => ({ scan: vi.fn(), cancel: vi.fn(async () => {}), add: vi.fn(), pick: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: m.pick }));
vi.mock("../src/api", async (orig) => ({
  ...(await orig<typeof import("../src/api")>()),
  api: new Proxy({ scanLocalRepos: m.scan, cancelRepoScan: m.cancel, addProject: m.add, listProjects: async () => [] } as any, { get: (t, k) => t[k] ?? (async () => null) }),
}));
import { ModalHost } from "../src/components/Modals";
import { scanReposFlow } from "../src/components/RepoScanDialog";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const repo = (name: string, last_used_at: number, added = false) => ({ path: `/Users/me/dev/${name}`, name, branch: "main", last_used_at, added });
const report = (repos: unknown[], x = {}) => ({ repos, scanned_dirs: 9, denied: 0, truncated: false, cancelled: false, ...x });
let el: HTMLDivElement, root: ReturnType<typeof createRoot>, result: Promise<string | null>;
beforeEach(async () => {
  vi.clearAllMocks();
  el = document.body.appendChild(document.createElement("div")); root = createRoot(el);
  await act(async () => root.render(<ModalHost />));
  await act(async () => { result = scanReposFlow(); });
});
afterEach(async () => { const c = btn("取消"); if (c) await click("取消"); await act(async () => root.unmount()); el.remove(); });
const dlg = () => document.querySelector(".dialog")!;
const btn = (t: string) => [...document.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find((b) => b.textContent!.startsWith(t));
const click = (t: string) => act(async () => btn(t)!.click());
const boxes = () => [...document.querySelectorAll<HTMLInputElement>(".scan-row input")];

test("点开始扫描前不读目录；只预选最近一个未添加的，已添加的不可选", async () => {
  expect(m.scan).not.toHaveBeenCalled();
  expect(dlg().textContent).toContain("不读代码");
  m.scan.mockResolvedValue(report([repo("old", 9, true), repo("pay", 8), repo("ops", 7)]));
  await click("开始扫描");
  expect(boxes().map((b) => [b.checked, b.disabled])).toEqual([[true, true], [true, false], [false, false]]);
  m.add.mockImplementation(async (p: string) => ({ id: "id:" + p }));
  await act(async () => boxes()[2].click());
  await click("添加 2 个");
  expect(m.add.mock.calls.map((c) => c[0])).toEqual(["/Users/me/dev/pay", "/Users/me/dev/ops"]);
  expect(await result).toBe("id:/Users/me/dev/pay");
  expect(document.querySelector(".dialog")).toBeNull();
});

test("部分失败时弹窗保留：写明原因，成功的标为已添加", async () => {
  m.scan.mockResolvedValue(report([repo("pay", 8), repo("ops", 7)]));
  await click("开始扫描");
  await act(async () => boxes()[1].click());
  m.add.mockImplementation(async (p: string) => { if (p.endsWith("ops")) throw "目录不存在"; return { id: "1" }; });
  await click("添加 2 个");
  expect(document.querySelector(".scan-err")!.textContent).toBe("ops：目录不存在");
  expect(boxes().map((b) => b.disabled)).toEqual([true, false]);
});

test("没找到、无权限、时间到上限都写明；可以选文件夹单独扫描", async () => {
  m.scan.mockResolvedValue(report([], { denied: 2, truncated: true }));
  await click("开始扫描");
  expect(dlg().textContent).toContain("没有找到 Git 仓库");
  expect(dlg().textContent).toContain("2 个目录没有读取权限");
  expect(dlg().textContent).toContain("结果可能不完整");
  m.pick.mockResolvedValue("/Volumes/code");
  await click("选文件夹扫描");
  expect(m.scan).toHaveBeenLastCalledWith("/Volumes/code");
});

test("扫描中可停止，迟到的结果不再显示", async () => {
  let done!: (v: unknown) => void;
  m.scan.mockReturnValue(new Promise((r) => { done = r; }));
  await click("开始扫描");
  expect(dlg().textContent).toContain("正在查找仓库");
  await click("停止扫描");
  expect(m.cancel).toHaveBeenCalled();
  await act(async () => done(report([repo("pay", 1)])));
  expect(boxes()).toHaveLength(0);
  expect(btn("开始扫描")).toBeTruthy();
});
