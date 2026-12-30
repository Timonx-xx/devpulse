// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { TaskDetail, TaskGlance } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(), openPath: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("../src/components/DriftWidgets", () => ({
  DriftPreActionDialog: ({ targetBranch, onProceed }: { targetBranch: string; onProceed: () => void }) => <button data-testid="gate" onClick={onProceed}>{targetBranch}</button>,
}));
import { api } from "../src/api";
import { SessionSummary } from "../src/components/SessionSummary";

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
beforeEach(() => { el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => { await act(async () => root.unmount()); el.remove(); vi.restoreAllMocks(); });

const glance = (p: Partial<TaskGlance>): TaskGlance => ({ branch: "fix/pay", files: 3, additions: 128, deletions: 34, commits: 0, last_commit: null, dirty_files: 0, target_ref: "main", git_state: "clean", ...p });
const detail = (o: { mode?: string; base?: string | null; exit?: number; turn?: string } = {}) => ({
  task: { id: "t", project_id: "p" }, usage: [],
  sessions: [{ base_commit: o.base === undefined ? "x" : o.base, branch: "fix/pay", workspace_mode: o.mode ?? "worktree" }],
  turns: [{ status: o.turn ?? "completed" }],
  items: o.exit == null ? [] : [{ kind: "command", payload: { command: "cargo test", exitCode: o.exit } }],
}) as unknown as TaskDetail;
const show = (d: TaskDetail, g: TaskGlance | null | undefined, p: Partial<Parameters<typeof SessionSummary>[0]> = {}) =>
  act(async () => root.render(<SessionSummary detail={d} glance={g} onShowChanges={vi.fn()} onCommit={vi.fn()} {...p} />));
const labels = () => [...el.querySelectorAll(".tb-acts .btn.small")].map((b) => b.textContent);
const btn = (t: string) => [...el.querySelectorAll("button")].find((b) => b.textContent!.includes(t))!;

describe("回合末尾改动条", () => {
  test("有未提交改动：写累计改动量，给看改动与提交", async () => {
    const onShowChanges = vi.fn(), onCommit = vi.fn();
    await show(detail(), glance({ git_state: "dirty", dirty_files: 2 }), { onShowChanges, onCommit });
    expect(el.textContent).toContain("累计 3 个文件");
    expect(el.textContent).toContain("+128−34");
    expect(el.textContent).not.toContain("本轮");
    expect(labels()).toEqual(["看改动", "提交…"]);
    await act(async () => btn("看改动").click());
    await act(async () => btn("提交").click());
    expect(onShowChanges).toHaveBeenCalledTimes(1);
    expect(onCommit).toHaveBeenCalledTimes(1);
  });

  test("已提交未合并：按钮写项目目录实际检出的分支，合并成功后只留结果", async () => {
    vi.spyOn(api, "gitCurrentBranch").mockResolvedValue("dev");
    vi.spyOn(api, "gitOverview").mockResolvedValue({ status: { branch: "dev" } } as never);
    vi.spyOn(api, "gitPreMergeCheck").mockResolvedValue([]);
    const op = vi.spyOn(api, "gitOp").mockResolvedValue({ ok: true, message: "好", conflicts: [] } as never);
    const onMerged = vi.fn();
    await show(detail({ exit: 0 }), glance({ git_state: "unpushed", commits: 2 }), { onMerged });
    expect(labels()).toEqual(["看改动", "合并到 dev…"]);
    expect(btn("合并到").className).toContain("primary");
    await act(async () => btn("合并到").click());
    expect(op).not.toHaveBeenCalled();
    await act(async () => (el.querySelector("[data-testid=gate]") as HTMLElement).click());
    expect(op).toHaveBeenCalledWith("project:p", { op: "merge", branch: "fix/pay" });
    expect(onMerged).toHaveBeenCalled();
    expect(el.textContent).toContain("已合并到 dev");
    expect(labels()).toEqual(["看改动"]);
  });

  test("测试失败或回合没跑完时不突出合并", async () => {
    vi.spyOn(api, "gitCurrentBranch").mockResolvedValue("main");
    await show(detail({ exit: 1 }), glance({ commits: 1, git_state: "unpushed" }));
    expect(el.textContent).toContain("测试失败 1");
    expect(btn("合并到").className).not.toContain("primary");
    await show(detail({ turn: "failed" }), glance({ commits: 1, git_state: "unpushed" }));
    expect(btn("合并到").className).not.toContain("primary");
  });

  test.each([
    ["没有改动", detail(), glance({ files: 0, additions: 0, deletions: 0 }), "没有代码改动"],
    ["非 Git 工作区", detail({ base: null, mode: "scratch_dir" }), null, "会话汇总"],
    ["工作区已释放", detail(), null, "当前工作区不可用"],
    ["还在读取", detail(), undefined, "读取改动…"],
  ])("%s：不出现任何操作按钮", async (_, d, g, text) => {
    await show(d, g);
    expect(el.textContent).toContain(text);
    expect(labels()).toEqual([]);
  });

  test("直接改原目录：提交后没有合并按钮", async () => {
    await show(detail({ mode: "in_place" }), glance({ commits: 1, git_state: "unpushed" }));
    expect(labels()).toEqual(["看改动"]);
  });

  test("只有刚在眼前结束的回合淡入，之后重渲染不重播", async () => {
    await show(detail(), glance({}), { fresh: true });
    expect(el.querySelector(".turn-bar")!.className).toContain("enter");
    await act(async () => root.render(null));
    await show(detail(), glance({}));
    expect(el.querySelector(".turn-bar")!.className).not.toContain("enter");
  });
});
