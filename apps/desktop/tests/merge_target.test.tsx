// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import type { BranchInfo, TaskDetail, TaskGlance } from "../src/api";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(), openPath: vi.fn() }));

const { calls, branchesData } = vi.hoisted(() => ({
  calls: [] as [string, unknown[]][],
  branchesData: {
    current: "dev",
    branches: [
      { name: "dev", current: true, remote: false, subject: "dev head", ahead: 0, behind: 0, committed_at: 300, head: "aaa", upstream: null, merged: false, checked_out: true },
      { name: "main", current: false, remote: false, subject: "main head", ahead: 0, behind: 0, committed_at: 200, head: "bbb", upstream: null, merged: false, checked_out: false },
      { name: "release/0.3", current: false, remote: false, subject: "rel", ahead: 0, behind: 0, committed_at: 250, head: "ccc", upstream: null, merged: false, checked_out: false },
      { name: "devpulse/other", current: false, remote: false, subject: "other", ahead: 0, behind: 0, committed_at: 400, head: "ddd", upstream: null, merged: false, checked_out: true },
      { name: "fix/pay", current: false, remote: false, subject: "feat: pay", ahead: 1, behind: 0, committed_at: 500, head: "eee", upstream: null, merged: false, checked_out: true },
      { name: "origin/main", current: false, remote: true, subject: "main", ahead: 0, behind: 0, committed_at: 200, head: "bbb", upstream: null, merged: false, checked_out: false },
    ] as BranchInfo[],
  },
}));

vi.mock("../src/api", async (orig) => {
  const known: Record<string, (...a: unknown[]) => unknown> = {
    listTasks: () => [{ id: "t", space_id: "me", title: "修复支付", status: "done" }],
    listSpaces: () => [{ id: "me", kind: "local", name: "个人空间" }],
    listProjects: () => [{ id: "p", name: "支付网关", space_id: "me", local_path: "/tmp/p" }],
    hubSpaces: () => [],
    pendingApprovals: () => [],
    taskBriefs: () => [],
    agentsList: () => [],
    kbQaAgents: () => [],
    driftTaskSpecGet: () => null,
    gitCurrentBranch: () => branchesData.current,
    gitOverview: () => ({
      path: "/tmp/p",
      status: { branch: branchesData.current, upstream: null, ahead: 0, behind: 0, files: [], merging: false, conflicted: [] },
      branches: branchesData.branches,
      commits: [],
    }),
    gitPreMergeCheck: (_t: unknown, _b: unknown, targetBranch?: unknown) =>
      targetBranch === "main"
        ? [{ level: "warn", rule: "docs-sync", message: "相对 main 有未同步文档" }]
        : [],
    gitOp: () => ({ ok: true, message: "合并完成", conflicts: [] }),
    taskSetMergeTarget: () => undefined,
  };
  return {
    ...(await orig<typeof import("../src/api")>()),
    onDriftAuditEvent: async () => () => {},
    api: new Proxy(
      {},
      {
        get: (_, k: string) => async (...a: unknown[]) => {
          calls.push([k, a]);
          return known[k]?.(...a) ?? null;
        },
      },
    ),
  };
});

import { candidateMergeTargets, resolveDisplayMergeTarget } from "../src/mergeTarget";
import { ModalHost } from "../src/components/Modals";
import { SessionInfo } from "../src/components/SessionInfo";
import { SessionSummary } from "../src/components/SessionSummary";
import { actions, getState } from "../src/store";

let el: HTMLDivElement;
let root: ReturnType<typeof createRoot>;
const flush = () => act(async () => { await new Promise((r) => setTimeout(r, 20)); });
const called = (k: string) => calls.filter(([n]) => n === k);

const detail = () => {
  const d = {
    task: { id: "t", title: "修复支付", status: "done", project_id: "p", space_id: "me", last_activity_at: Date.now() },
    sessions: [{ id: "s", exec_device: "d", engine: "codex", branch: "fix/pay", base_commit: "abc", workspace_mode: "worktree", status: "idle" }],
    turns: [{ id: "u", session_id: "s", status: "completed", started_at: Date.now() - 5000, ended_at: Date.now() }],
    items: [],
    usage: [],
  } as unknown as TaskDetail;
  (getState() as any).details = { t: d };
  return d;
};

beforeEach(async () => {
  calls.length = 0;
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
  Object.assign(getState(), { deviceId: "d", devices: { d: "开发机" }, agents: [], live: {}, details: {} });
  await actions.refresh();
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
});

describe("合并目标分支解析与切换", () => {
  test("candidateMergeTargets 过滤远端/源分支/无关会话分支并按当前检出与默认主干排序", () => {
    const list = candidateMergeTargets(branchesData.branches, "fix/pay", { currentBranch: "dev" });
    expect(list.map((x) => x.name)).toEqual(["dev", "main", "release/0.3"]);
    expect(list[0].current).toBe(true);
    expect(list[1].isDefault).toBe(true);
  });

  test("resolveDisplayMergeTarget 优先展示锁定目标、已合并分支和项目当前检出分支", () => {
    expect(
      resolveDisplayMergeTarget(
        { branch: "fix/pay", files: 1, additions: 1, deletions: 0, commits: 1, last_commit: null, target_ref: "main", project_branch: "dev", git_state: "pushed" },
        "dev",
        "fix/pay",
      ),
    ).toBe("dev");
    expect(
      resolveDisplayMergeTarget(
        { branch: "fix/pay", files: 1, additions: 1, deletions: 0, commits: 1, last_commit: null, target_ref: "release/0.3", project_branch: "dev", target_pinned: true, git_state: "pushed" },
        "dev",
        "fix/pay",
      ),
    ).toBe("release/0.3");
    expect(
      resolveDisplayMergeTarget(
        { branch: "fix/pay", files: 1, additions: 1, deletions: 0, commits: 1, last_commit: null, target_ref: "main", project_branch: "dev", merged_into: "main", git_state: "merged" },
        "dev",
        "fix/pay",
      ),
    ).toBe("main");
  });

  test("右侧改动卡显示实际目标分支并支持点击切换，锁定未合入目标时展示已合入提示", async () => {
    const refreshed = vi.fn();
    const glance: TaskGlance = {
      branch: "fix/pay",
      files: 1,
      additions: 10,
      deletions: 2,
      commits: 1,
      last_commit: null,
      dirty_files: 0,
      target_ref: "dev",
      project_branch: "dev",
      git_state: "pushed",
    };
    await act(async () =>
      root.render(
        <>
          <SessionInfo detail={detail()} glance={glance} project="支付网关" close={() => {}} act={{ refreshed }} />
          <ModalHost />
        </>,
      ),
    );
    const card = el.querySelector<HTMLElement>('.info-card[aria-label="改动与分支"]')!;
    expect(card.textContent).toContain("合入目标 → dev");
    expect(card.textContent).toContain("合并到 dev…");

    // 点击合入目标切换器并切换到 main
    const trigger = card.querySelector<HTMLButtonElement>(".branch-target-btn")!;
    await act(async () => trigger.click());
    await flush();
    const mainItem = [...document.querySelectorAll<HTMLButtonElement>(".menu button")].find((b) =>
      b.textContent?.trim().startsWith("main"),
    )!;
    expect(mainItem).toBeTruthy();
    await act(async () => mainItem.click());
    await flush();

    expect(called("taskSetMergeTarget").at(-1)?.[1]).toEqual(["t", "main"]);
    expect(refreshed).toHaveBeenCalledTimes(1);

    // 重新渲染为已锁定 main 但此前已合入 dev 的状态
    await act(async () =>
      root.render(
        <SessionInfo
          detail={detail()}
          glance={{ ...glance, target_ref: "main", target_pinned: true, merged_into: "dev" }}
          project="支付网关"
          close={() => {}}
          act={{ refreshed }}
        />,
      ),
    );
    expect(card.textContent).toContain("合入目标 → main");
    expect(card.textContent).toContain("已合入 dev，尚未合入 main");
    expect(card.textContent).toContain("合并到 main…");
  });

  test("回合末尾合并弹窗支持切换目标分支，按新目标复查并透传 target_branch 执行合并", async () => {
    const onMerged = vi.fn();
    const glance: TaskGlance = {
      branch: "fix/pay",
      files: 2,
      additions: 15,
      deletions: 3,
      commits: 1,
      last_commit: null,
      dirty_files: 0,
      target_ref: "dev",
      project_branch: "dev",
      git_state: "unpushed",
    };
    await act(async () =>
      root.render(
        <>
          <SessionSummary detail={detail()} glance={glance} onShowChanges={vi.fn()} onCommit={vi.fn()} onMerged={onMerged} />
          <ModalHost />
        </>,
      ),
    );
    await flush();
    const mergeBtn = [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("合并到 dev"))!;
    expect(mergeBtn).toBeTruthy();
    await act(async () => mergeBtn.click());
    await flush();

    const dialog = document.querySelector(".dialog")!;
    expect(dialog.textContent).toContain("合并 fix/pay → dev");

    // 切换目标分支为 main
    const selectBtn = dialog.querySelector<HTMLButtonElement>(".select")!;
    await act(async () => selectBtn.click());
    await flush();
    const mainOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="option"]')].find((b) =>
      b.textContent?.includes("main"),
    )!;
    await act(async () => mainOpt.click());
    await flush();

    expect(dialog.textContent).toContain("合并 fix/pay → main");
    expect(dialog.textContent).toContain("将先将项目目录从 dev 切到 main");
    expect(dialog.textContent).toContain("相对 main 有未同步文档");
    expect(called("gitPreMergeCheck").at(-1)?.[1]).toEqual(["project:p", "fix/pay", "main"]);

    const ok = [...dialog.querySelectorAll("button")].find((b) => b.textContent === "合并")!;
    await act(async () => ok.click());
    await flush();

    expect(called("gitOp").at(-1)?.[1]).toEqual(["project:p", { op: "merge", branch: "fix/pay", target_branch: "main" }]);
    expect(called("taskSetMergeTarget").at(-1)?.[1]).toEqual(["t", "main"]);
    expect(onMerged).toHaveBeenCalledTimes(1);
    expect(el.textContent).toContain("已合并到 main");
  });
});
