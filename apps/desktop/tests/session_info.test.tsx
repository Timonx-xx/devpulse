// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { TaskDetail, TaskGlance } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
import { SessionInfo } from "../src/components/SessionInfo";
import { getState } from "../src/store";

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
beforeEach(() => {
  el = document.body.appendChild(document.createElement("div")); root = createRoot(el);
  Object.assign(getState(), { deviceId: "d", devices: { d: "开发机", r: "书房主机" }, agents: [], live: {}, details: {} });
});
afterEach(async () => { await act(async () => root.unmount()); el.remove(); });

const detail = (status: string, device = "d") => {
  const d = {
    task: { id: "t", title: "补齐幂等键", status: status === "running" ? "active" : "done", project_id: "p", last_activity_at: Date.now() - 15 * 60_000 },
    sessions: [{ id: "s", exec_device: device, engine: "codex", branch: "fix/pay", workspace_mode: "worktree", status: "idle" }],
    turns: [{ id: "u", session_id: "s", status, started_at: Date.now() - 60_000, ended_at: status === "running" ? null : Date.now() }],
    items: [{ turn_id: "u", kind: "agent_message", payload: { text: "**正在**验证构建" } }], usage: [],
  } as unknown as TaskDetail;
  (getState() as any).details = { t: d };
  return d;
};
const glance: TaskGlance = { branch: "fix/pay", files: 3, additions: 128, deletions: 34, commits: 0, last_commit: null, dirty_files: 3, target_ref: "main", git_state: "dirty" };
const show = (d: TaskDetail, g?: TaskGlance | null) => act(async () => root.render(<SessionInfo detail={d} glance={g} project="支付网关" close={() => {}} />));

test("顶部是任务名与位置，下面依次为当前进展、改动卡、平铺参数", async () => {
  await show(detail("running"), glance);
  expect(el.querySelector(".si-h h3")!.textContent).toBe("补齐幂等键");
  expect(el.querySelector(".si-h p")!.textContent).toBe("支付网关 · 本机 · 15 分钟前");
  expect([...el.querySelectorAll(".thc-box")].map((b) => b.className)).toEqual(["thc-box run", "thc-box thc-git dirty"]);
  expect(el.querySelector(".run .thc-progress")!.textContent).toBe("正在验证构建");
  expect(el.querySelector(".thc-git")!.textContent).toBe("3 个文件改动未提交+128−34fix/pay→main改动只在这台电脑的工作区");
  expect(el.querySelector("section")).toBeNull();
});

test("结束后不再显示当前进展；没有改动、工作区释放、其他设备都说明原因", async () => {
  const note = () => el.querySelector(".thc-git .thc-note")!.textContent;
  await show(detail("completed"), { ...glance, files: 0, additions: 0, deletions: 0, dirty_files: 0, git_state: "clean" });
  expect(el.querySelector(".thc-box.run")).toBeNull();
  expect(note()).toBe("工作区没有改动");
  await show(detail("completed"), null);
  expect(note()).toBe("当前工作区不可用");
  await show(detail("completed", "r"), null);
  expect(note()).toBe("改动详情仅在执行设备上可见");
  expect(el.querySelector(".si-h p")!.textContent).toContain("书房主机");
});
