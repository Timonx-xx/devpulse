// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import type { AcceptanceBrief, AcceptanceState, Task, TaskBrief, TaskDetail, TaskGlance } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
import { acceptanceFindings, acceptanceStatus, turnDoneText } from "../src/acceptance";
import { deliveryOf } from "../src/components/DeliveryCard";
import { SessionInfo } from "../src/components/SessionInfo";
import { TaskHoverCard } from "../src/components/TaskHoverCard";
import { buildMarkdown, EXPORT_DEFAULT } from "../src/exportTask";
import { resolveTaskNotificationStatus } from "../src/notifications";
import { getState } from "../src/store";
import { resolveTaskExecutionView } from "../src/taskState";
import { buildWidgetSnapshotFromStore } from "../src/widget/widgetBridge";
import { formatCompletedMeta } from "../src/widget/widgetModel";

const HEAD: Record<AcceptanceState, string> = { running: "执行中", verifying: "核验中", gap: "2 项未通过核验", passed: "核验通过 5/5", accepted: "已收下 · 未完成保留 2 项" };
const STATUS: Record<AcceptanceState, Task["status"]> = { running: "active", verifying: "active", gap: "attention", passed: "done", accepted: "done" };
const brief = (state: AcceptanceState, stale = false): TaskBrief => ({
  task_id: "t", engine: "codex", model: null, exec_device: "d", branch: "fix/pay", turns: 1, turn_status: "completed", started_at: 1, ended_at: Date.now(), failure_message: null,
  acceptance: { state, stale, headline: stale ? "需重新核验" : HEAD[state], total: 5, ok: 3, gaps: 2 } satisfies AcceptanceBrief,
});
const task = (state: AcceptanceState) => ({ id: "t", space_id: "s", project_id: "p", title: "补齐幂等键", status: STATUS[state], archived_at: null, created_at: 1, last_activity_at: Date.now() }) as unknown as Task;
const detail = (state: AcceptanceState) => ({
  task: task(state),
  sessions: [{ id: "s", exec_device: "d", engine: "codex", branch: "fix/pay", workspace_mode: "worktree", status: "idle" }],
  turns: [{ id: "u", session_id: "s", status: "completed", started_at: 1, ended_at: 2, prompt: "做" }], items: [], usage: [],
}) as unknown as TaskDetail;
const merged = { branch: "fix/pay", files: 0, additions: 0, deletions: 0, commits: 1, last_commit: null, dirty_files: 0, target_ref: "main", git_state: "merged" } as unknown as TaskGlance;

async function outlets(state: AcceptanceState, stale = false) {
  const b = brief(state, stale), t = task(state), d = detail(state);
  Object.assign(getState(), { deviceId: "d", devices: { d: "开发机" }, agents: [], live: {}, details: { t: d }, briefs: { t: b }, tasks: [t], unread: { t: true } });
  const el = document.body.appendChild(document.createElement("div"));
  const root = createRoot(el);
  const text = async (node: React.ReactNode) => { await act(async () => root.render(node)); return document.body.textContent!; };
  const snapshot = buildWidgetSnapshotFromStore({ ...getState(), pendingApprovals: new Set() } as never, "light");
  const out = {
    任务页状态: resolveTaskExecutionView(t, d.sessions[0], d.turns[0], undefined, null, b.acceptance).statusLabel,
    通知中心: resolveTaskNotificationStatus(t, b).label,
    小组件: snapshot.tasks.map((x) => x.step ?? formatCompletedMeta(x, Date.now())).join("|"),
    信息栏: await text(<SessionInfo detail={d} glance={merged} project="支付网关" close={() => {}} />),
    悬停卡: await text(<TaskHoverCard task={t} el={el} project="支付网关" now={Date.now()} />),
    交付卡: JSON.stringify(deliveryOf(merged, b.acceptance)),
    导出: buildMarkdown(d, null, "支付网关", EXPORT_DEFAULT),
    回合脚注: turnDoneText(b.acceptance),
  };
  await act(async () => root.unmount());
  el.remove();
  return out;
}

for (const state of ["running", "verifying", "gap"] as const)
  test(`核验状态 ${state}：任何出口都不说「已完成」`, async () => {
    for (const [name, text] of Object.entries(await outlets(state))) expect(text, name).not.toMatch(/已完成|核验通过 \d|可以归档/);
  });

test("未通过、通过与收下在主要出口使用同一句结论", async () => {
  for (const state of ["gap", "passed", "accepted"] as const) {
    const o = await outlets(state);
    for (const k of ["任务页状态", "通知中心", "信息栏", "悬停卡", "导出"] as const) expect(o[k], `${state} ${k}`).toContain(HEAD[state]);
  }
});

test("通过后内容又变：不再显示通过，也不建议归档", async () => {
  for (const [name, text] of Object.entries(await outlets("passed", true))) expect(text, name).not.toMatch(/已完成|核验通过 \d|可以归档/);
});

test("普通任务的文案不变", () => {
  expect(acceptanceStatus(null)).toBeNull();
  expect(turnDoneText(null)).toBe("已完成");
  expect(deliveryOf(merged)!.note).toBe("可以归档这个任务");
  expect(resolveTaskExecutionView(task("passed"), detail("passed").sessions[0], detail("passed").turns[0]).statusLabel).toBe("已完成");
});

test("合并确认列出未通过核验项，但不阻断", async () => {
  await outlets("gap");
  expect(acceptanceFindings("t")).toEqual([{ level: "warn", rule: "acceptance", message: "2 项未通过核验，合并不代表核验通过" }]);
  await outlets("passed");
  expect(acceptanceFindings("t")).toEqual([]);
});
