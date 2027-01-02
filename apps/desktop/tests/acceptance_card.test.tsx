// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { AcceptanceItem, AcceptanceView } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
const api = vi.hoisted(() => ({ acceptanceDecide: vi.fn(), acceptanceAdd: vi.fn(), acceptanceEdit: vi.fn(), acceptanceAccept: vi.fn(), acceptanceReturn: vi.fn(), acceptanceRerun: vi.fn(), acceptanceStop: vi.fn(), acceptanceCommands: vi.fn(), acceptanceSetCommands: vi.fn(), acceptanceApprove: vi.fn() }));
vi.mock("../src/api", async (orig) => ({ ...(await orig<object>()), api }));
import { AcceptanceCard } from "../src/components/AcceptanceCard";
import { ModalHost } from "../src/components/Modals";

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const onView = vi.fn();
beforeEach(() => { el = document.body.appendChild(document.createElement("div")); root = createRoot(el); vi.clearAllMocks(); });
afterEach(async () => { await act(async () => root.unmount()); document.body.innerHTML = ""; });

const item = (id: string, o: Partial<AcceptanceItem> = {}): AcceptanceItem => ({
  id, ordinal: 1, quote: "原话 " + id, text: "条目 " + id, kind: "feature", platform: null, required: true, passed: false, reason: "已实现，未测",
  evidence: { code: ["src/a.ts:3"], tests: [], note: "" }, decision: null, origin_item_id: null, standing: "gap", ...o,
});
export const view = (o: Partial<AcceptanceView> = {}): AcceptanceView => ({
  task_id: "t", state: "gap", note: "", drafting: false, stale: false, headline: "2 项未通过核验", missing: ["顺便修复空指针"],
  report: { tree: "", commands: [], cases: null, mutated: [], skips: [], waiting: null, scripts: [], truncated: [], review: null, reviewer: null, review_note: "", blocked: false, at: 0 },
  tally: { total: 3, ok: 1, waived: 0, deferred: 0, gaps: 2 }, items: [item("a"), item("b", { kind: "ui", reason: "需要你实测" }), item("c", { standing: "passed", passed: true, reason: "" })], ...o,
});
const show = (v: AcceptanceView, busy = false) => act(async () => root.render(<><AcceptanceCard taskId="t" view={v} busy={busy} onView={onView} /><ModalHost /></>));
const button = (t: string) => [...document.querySelectorAll<HTMLButtonElement>("button")].filter((b) => b.textContent!.trim() === t).at(-1)!;
const click = (b: HTMLElement) => act(async () => b.click());

test("有未通过项时展开，给出三个处理动作；依据点开才显示", async () => {
  await show(view());
  for (const t of ["退回修改", "我已实测", "先收下，保留未完成项", "重新核验"]) expect(button(t), t).toBeTruthy();
  expect(button("免验")).toBeFalsy();
  expect(el.textContent).not.toContain("src/a.ts:3");
  await click(button("条目 a"));
  expect(el.textContent).toContain("src/a.ts:3");
  expect(el.textContent).toContain("原话 a");
  expect(el.querySelector(".acpt-miss")!.textContent).toContain("顺便修复空指针");
});

test("我已实测要先确认；勾选后只作用于勾选的条目", async () => {
  api.acceptanceDecide.mockResolvedValue(view());
  await show(view());
  await click(el.querySelector<HTMLInputElement>('input[type="checkbox"]')!);
  await click(button("我已实测 1 条"));
  expect(api.acceptanceDecide).not.toHaveBeenCalled();
  await click(button("我已实测"));
  expect(api.acceptanceDecide).toHaveBeenCalledWith("t", ["a"], "tested");
  expect(onView).toHaveBeenCalled();
});

test("先收下保留未完成项、退回修改走各自命令，确认框写清说明", async () => {
  api.acceptanceAccept.mockResolvedValue(view({ state: "accepted", headline: "已收下 · 未完成保留 2 项" }));
  await show(view());
  await click(button("先收下，保留未完成项"));
  const dlg = document.querySelector(".dialog")!;
  expect(dlg.textContent).toContain("先收下，保留未完成项？");
  expect(dlg.textContent).toContain("任务标为完成");
  expect(dlg.textContent).toContain("未完成项保留在项目列表里，下次开新任务可带入继续做");
  await click(button("先收下，保留未完成项"));
  expect(api.acceptanceAccept).toHaveBeenCalledWith("t");
  api.acceptanceReturn.mockResolvedValue({});
  await click(button("退回修改"));
  expect(document.querySelector(".dialog")!.textContent).toContain("未通过项和原因会一并发给执行者");
  await click(button("退回"));
  expect(api.acceptanceReturn).toHaveBeenCalledWith("t", "");
});

test("执行中只能改清单，不能下结论；通过后收成一行", async () => {
  await show(view({ state: "running", headline: "执行中", drafting: true }), true);
  expect(el.textContent).toContain("正在整理清单");
  await click(el.querySelector<HTMLButtonElement>(".tcheck-head")!);
  expect(button("我已实测")).toBeFalsy();
  expect(button("添加条目")).toBeTruthy();
  await show(view({ state: "passed", headline: "核验通过 3/3" }));
  expect(el.querySelector(".tcheck-body")).toBeNull();
  expect(el.textContent).toContain("核验通过 3/3");
});

const report = (o: object) => ({ ...view().report, ...o }) as AcceptanceView["report"];

test("第一次用要确认测试命令，预填推荐值", async () => {
  api.acceptanceCommands.mockResolvedValue({ commands: ["pnpm test"], confirmed: false });
  api.acceptanceSetCommands.mockResolvedValue(view());
  await show(view({ report: report({ waiting: "commands" }) }));
  expect(el.querySelector("textarea")!.value).toBe("pnpm test");
  await click(button("确认并运行"));
  expect(api.acceptanceSetCommands).toHaveBeenCalledWith("t", ["pnpm test"]);
});

test("改过测试脚本要看过再运行；日志默认收起", async () => {
  api.acceptanceApprove.mockResolvedValue(view());
  await show(view({ report: report({ waiting: "scripts", scripts: ["vitest.config.ts"] }) }));
  expect(el.textContent).toContain("vitest.config.ts");
  await click(button("已查看，运行测试"));
  expect(api.acceptanceApprove).toHaveBeenCalledWith("t");
  const commands = [{ command: "pnpm test", exit_code: 1, note: null, duration_ms: 3000, output: "expected 1 to be 2" }];
  await show(view({ report: report({ commands, skips: ["a.test.ts：it.only("], blocked: true }) }));
  expect(el.textContent).toContain("1 条命令失败");
  expect(el.textContent).toContain("新增了跳过标记");
  expect(el.textContent).not.toContain("expected 1 to be 2");
  await click(el.querySelector<HTMLButtonElement>(".acpt-fold")!);
  expect(el.textContent).toContain("expected 1 to be 2");
});
