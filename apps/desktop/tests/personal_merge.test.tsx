// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { data, calls } = vi.hoisted(() => ({ data: { space: "me", spec: null as unknown }, calls: [] as [string, unknown[]][] }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("../src/api", async (orig) => {
  const branch = { name: "dp/export", current: false, remote: false, subject: "feat: 导出", ahead: 1, behind: 0, committed_at: 1, session: true };
  const known: Record<string, () => unknown> = {
    listTasks: () => [{ id: "t", space_id: data.space, title: "导出", status: "done" }],
    listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }, { id: "team", kind: "team", name: "团队" }],
    listProjects: () => [{ id: "p", name: "示例", space_id: "me", local_path: "/tmp/x" }],
    hubSpaces: () => [], pendingApprovals: () => [], taskBriefs: () => [], agentsList: () => [], kbQaAgents: () => [],
    gitOverview: () => ({ path: "/tmp/x", status: { branch: "main", upstream: null, ahead: 0, behind: 0, files: [] }, branches: [branch], commits: [] }),
    gitPreMergeCheck: () => [{ level: "warn", rule: "docs-missing", message: "项目缺少文档目录" }],
    driftFindTaskForBranch: () => "t", driftTaskSpecGet: () => data.spec,
    driftRunCheck: () => ({ id: "r", overall_status: "compliant", deterministic_checks: [], changed_files: [], ai_audit: null }),
    gitOp: () => ({ ok: true, message: "已合并", conflicts: [] }),
  };
  return {
    ...(await orig<typeof import("../src/api")>()), onDriftAuditEvent: async () => () => {},
    api: new Proxy({}, { get: (_, k: string) => async (...a: unknown[]) => { calls.push([k, a]); return known[k]?.() ?? null; } }),
  };
});

import { ModalHost } from "../src/components/Modals";
import { needsDriftGate } from "../src/components/MergeConfirm";
import { SessionSummary } from "../src/components/SessionSummary";
import { GitPage } from "../src/pages/GitPage";
import { actions } from "../src/store";
import type { TaskDetail, TaskGlance } from "../src/api";

let root: ReturnType<typeof createRoot>;
let el: HTMLDivElement;
const spec = { task_id: "t", requirement_id: "REQ-1", requirement_title: "导出", acceptance_criteria: [], allowed_paths: [] };
const flush = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });
const called = (k: string) => calls.filter(([n]) => n === k);
beforeEach(() => { calls.length = 0; Object.assign(data, { space: "me", spec: null }); el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => { await act(async () => root.unmount()); el.remove(); localStorage.clear(); });

test("只有个人空间里没关联需求的任务跳过偏离检测", async () => {
  await actions.refresh();
  expect(await needsDriftGate("t")).toBe(false);
  data.spec = spec;
  expect(await needsDriftGate("t")).toBe(true);
  Object.assign(data, { space: "team", spec: null });
  await actions.refresh();
  expect(await needsDriftGate("t")).toBe(true);
});

test("个人任务分支合并：普通确认一次即执行，不触发偏离检测", async () => {
  await actions.refresh();
  await act(async () => root.render(<><GitPage initialProject="p" /><ModalHost /></>));
  await flush();
  // 会话分支分组默认收起时先展开
  if (!document.querySelector('[aria-label="dp/export 的操作"]')) {
    for (const h of document.querySelectorAll<HTMLButtonElement>('.gitpage [aria-expanded="false"]')) await act(async () => h.click());
  }
  await act(async () => document.querySelector<HTMLButtonElement>('[aria-label="dp/export 的操作"]')!.click());
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>(".menu button")].find((b) => b.textContent?.includes("合并到当前分支"))!.click());
  await flush();
  const dialog = document.querySelector(".dialog")!;
  expect(dialog.textContent).toContain("合并 dp/export → main");
  expect(dialog.textContent).toContain("项目缺少文档目录");
  expect(dialog.textContent).not.toContain("偏离");
  const ok = [...dialog.querySelectorAll("button")].find((b) => b.textContent === "合并")!;
  expect(ok.disabled).toBe(false);
  await act(async () => ok.click());
  await flush();
  expect(called("driftRunCheck")).toHaveLength(0);
  expect(called("gitOp").at(-1)?.[1]).toEqual(["project:p", { op: "merge", branch: "dp/export" }]);
});

test("个人任务回合末尾合并：同样走普通确认，不触发偏离检测", async () => {
  await actions.refresh();
  const detail = {
    task: { id: "t", project_id: "p", space_id: "me" },
    usage: [],
    sessions: [{ base_commit: "x", branch: "dp/export", workspace_mode: "worktree" }],
    turns: [{ status: "completed" }],
    items: [],
  } as unknown as TaskDetail;
  const glance: TaskGlance = {
    branch: "dp/export", files: 1, additions: 5, deletions: 1, commits: 1,
    last_commit: null, dirty_files: 0, target_ref: "main", git_state: "unpushed",
  };
  await act(async () => root.render(<><SessionSummary detail={detail} glance={glance} onShowChanges={vi.fn()} onCommit={vi.fn()} /><ModalHost /></>));
  await flush();
  const mergeBtn = [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("合并到"))!;
  await act(async () => mergeBtn.click());
  await flush();
  const dialog = document.querySelector(".dialog")!;
  expect(dialog.textContent).toContain("合并 dp/export → main");
  expect(dialog.textContent).not.toContain("偏离");
  const ok = [...dialog.querySelectorAll("button")].find((b) => b.textContent === "合并")!;
  await act(async () => ok.click());
  await flush();
  expect(called("driftRunCheck")).toHaveLength(0);
  expect(called("gitOp").at(-1)?.[1]).toEqual(["project:p", { op: "merge", branch: "dp/export" }]);
});
