// @vitest-environment happy-dom
import { act, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { api, type LocalGitCommitsOverview, type ProjectView } from "../src/api";
import { Commits, COMMITS_INITIAL_STATE, type CommitsViewState } from "../src/overview/Commits";
import { OverviewPage } from "../src/pages/OverviewPage";

// 固定在当天中午：「今天」的用例在零点前后也成立
vi.useFakeTimers({ toFake: ["Date"], now: new Date().setHours(12, 0, 0, 0) });
const NOW = Date.now();
const DAY = 86_400_000;

function todayAt(hour: number): number {
  const d = new Date(NOW);
  d.setHours(hour, 15, 0, 0);
  return Math.min(d.getTime(), NOW - 60_000);
}

function daysAgo(days: number): number {
  const d = new Date(NOW - days * DAY);
  d.setHours(14, 30, 0, 0);
  return d.getTime();
}

const PROJECTS: ProjectView[] = [
  {
    id: "p-core",
    space_id: "local",
    name: "devpulse",
    remote_url: null,
    created_at: 1000,
    updated_at: 1000,
    rev: 1,
    local_path: "/work/devpulse",
  },
  {
    id: "p-web",
    space_id: "local",
    name: "portal-web",
    remote_url: null,
    created_at: 1000,
    updated_at: 1000,
    rev: 1,
    local_path: "/work/portal-web",
  },
  {
    id: "p-cloud",
    space_id: "local",
    name: "cloud-only",
    remote_url: null,
    created_at: 1000,
    updated_at: 1000,
    rev: 1,
    local_path: null,
  },
];

function sampleOverview(): LocalGitCommitsOverview {
  return {
    fetched_at: NOW,
    projects: [
      {
        project_id: "p-core",
        project_name: "devpulse",
        current_branch: "main",
        identity: "Timon <timon@example.com>",
        branches: ["main", "feat/overview-commits", "release/v0.2", "devpulse/s12"],
        has_local_repo: true,
        truncated: false,
        error: null,
      },
      {
        project_id: "p-web",
        project_name: "portal-web",
        current_branch: "main",
        identity: "Timon <timon@example.com>",
        branches: ["main", "fix/nav-style"],
        has_local_repo: true,
        truncated: false,
        error: null,
      },
      {
        project_id: "p-cloud",
        project_name: "cloud-only",
        current_branch: null,
        identity: null,
        branches: [],
        has_local_repo: false,
        truncated: false,
        error: null,
      },
    ],
    commits: [
      {
        project_id: "p-core",
        project_name: "devpulse",
        hash: "aaaa111122223333444455556666777788889999",
        short: "aaaa1111",
        subject: "feat(desktop): 概览新增本地提交统计页签",
        author: "Timon",
        committed_at: todayAt(Math.max(0, new Date(NOW).getHours())),
        is_merge: false,
        branches: ["main", "feat/overview-commits", "release/v0.2", "devpulse/s12"],
      },
      {
        project_id: "p-core",
        project_name: "devpulse",
        hash: "bbbb111122223333444455556666777788889999",
        short: "bbbb1111",
        subject: "fix(runner): 修复多分支拓扑归属传播",
        author: "Timon",
        committed_at: daysAgo(2),
        is_merge: false,
        branches: ["main", "feat/overview-commits"],
      },
      {
        project_id: "p-web",
        project_name: "portal-web",
        hash: "cccc111122223333444455556666777788889999",
        short: "cccc1111",
        subject: "style(nav): 对齐浅色与深色导航边框",
        author: "Timon",
        committed_at: daysAgo(3),
        is_merge: false,
        branches: ["fix/nav-style"],
      },
      {
        project_id: "p-web",
        project_name: "portal-web",
        hash: "dddd111122223333444455556666777788889999",
        short: "dddd1111",
        subject: "chore(deps): 升级构建脚本",
        author: "Timon",
        committed_at: daysAgo(15),
        is_merge: false,
        branches: ["main"],
      },
    ],
  };
}

let container: HTMLDivElement;
let root: Root;

async function flush() {
  await act(async () => {
    await new Promise((r) => setTimeout(r, 0));
  });
}

function StatefulCommits({
  initial = COMMITS_INITIAL_STATE,
  projects = PROJECTS,
}: {
  initial?: CommitsViewState;
  projects?: ProjectView[];
}) {
  const [st, setSt] = useState(initial);
  return <Commits projects={projects} spaceId="local" state={st} onChange={setSt} />;
}

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(() => {
  act(() => root.unmount());
  container.remove();
  vi.restoreAllMocks();
});

describe("概览提交 Tab（仅本机只读 Git 提交统计）", () => {
  test("OverviewPage 在「用量」旁展示「提交」页签，且切换不触发任何团队上传请求", async () => {
    const localSpy = vi.spyOn(api, "localGitCommits").mockResolvedValue(sampleOverview());
    const hubSpy = vi.spyOn(api, "hub").mockResolvedValue({});
    vi.spyOn(api, "syncStatus").mockResolvedValue({
      enabled: false,
      repo: null,
      device_name: "开发机",
      last_push_at: null,
      last_pull_at: null,
      last_error: null,
      pending_changes: 0,
      devices: {},
      conflicts: 0,
      share_task_titles: false,
    } as any);

    await act(async () => {
      root.render(<OverviewPage />);
    });
    await flush();

    const tabs = [...container.querySelectorAll<HTMLButtonElement>('[role="tablist"] [role="tab"]')];
    expect(tabs.map((t) => t.textContent)).toEqual(["实时", "用量", "提交", "额度"]);

    await act(async () => {
      tabs[2].click();
    });
    await flush();

    expect(localSpy).toHaveBeenCalledTimes(1);
    expect(hubSpy).not.toHaveBeenCalled();
    expect(container.textContent).toContain("feat(desktop): 概览新增本地提交统计页签");
    expect(container.textContent).toContain("仅统计本人提交，按各仓库的 Git 提交身份认定；仅在本机显示，不保存或上传团队。");
  });

  test("展示提交次数、commit 标题、多分支展开与收起，并支持今天/7天/30天与项目/分支筛选", async () => {
    vi.spyOn(api, "localGitCommits").mockResolvedValue(sampleOverview());

    await act(async () => {
      root.render(<StatefulCommits />);
    });
    await flush();

    // 默认 7 天：命中 3 条提交（15 天前的 chore 不在 7 天内）
    expect(container.querySelector(".us-big b")?.textContent).toBe("3");
    expect(container.textContent).toContain("feat(desktop): 概览新增本地提交统计页签");
    expect(container.textContent).toContain("fix(runner): 修复多分支拓扑归属传播");
    expect(container.textContent).toContain("style(nav): 对齐浅色与深色导航边框");
    expect(container.textContent).not.toContain("chore(deps): 升级构建脚本");

    // 4 分支提交默认展示前 2 个分支 + "+2 分支"，点击后完整列出全部 4 个分支
    const moreBtn = container.querySelector<HTMLButtonElement>(".cm-br-more");
    expect(moreBtn?.textContent).toBe("+2 分支");
    await act(async () => {
      moreBtn!.click();
    });
    expect(container.textContent).toContain("release/v0.2");
    expect(container.textContent).toContain("devpulse/s12");
    expect(container.querySelector<HTMLButtonElement>(".cm-br-more")?.textContent).toBe("收起");

    // 2 分支提交带「多分支」标注
    expect(container.textContent).toContain("多分支");

    // 点击分支标签按分支筛选（fix/nav-style）→ 仅剩 1 条
    const navBranchBtn = [...container.querySelectorAll<HTMLButtonElement>(".cm-br")].find(
      (b) => b.textContent?.includes("fix/nav-style"),
    );
    expect(navBranchBtn).toBeTruthy();
    await act(async () => {
      navBranchBtn!.click();
    });
    expect(container.querySelector(".us-big b")?.textContent).toBe("1");
    expect(container.textContent).toContain("style(nav): 对齐浅色与深色导航边框");
    expect(container.textContent).not.toContain("feat(desktop): 概览新增本地提交统计页签");

    // 再次点击清除筛选
    const clearBtn = [...container.querySelectorAll<HTMLButtonElement>("button.link")].find(
      (b) => b.textContent === "清除筛选",
    );
    await act(async () => {
      clearBtn!.click();
    });
    expect(container.querySelector(".us-big b")?.textContent).toBe("3");

    // 切换时间范围到「30 天」→ 4 条提交全部出现
    const rangeBtn = container.querySelector<HTMLButtonElement>('button[aria-label="时间范围"]');
    await act(async () => {
      rangeBtn!.click();
    });
    const monthOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')].find(
      (b) => b.textContent?.includes("30 天"),
    );
    await act(async () => {
      monthOpt!.click();
    });
    expect(container.querySelector(".us-big b")?.textContent).toBe("4");
    expect(container.textContent).toContain("chore(deps): 升级构建脚本");

    // 切换时间范围到「今天」→ 仅 1 条今日提交
    await act(async () => {
      rangeBtn!.click();
    });
    const todayOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')].find(
      (b) => b.textContent?.includes("今天"),
    );
    await act(async () => {
      todayOpt!.click();
    });
    expect(container.querySelector(".us-big b")?.textContent).toBe("1");
    expect(container.textContent).toContain("feat(desktop): 概览新增本地提交统计页签");
    expect(container.textContent).not.toContain("fix(runner): 修复多分支拓扑归属传播");

    // 切回 30 天后按项目筛选（portal-web）→ 仅显示 portal-web 的 2 条提交
    await act(async () => {
      rangeBtn!.click();
    });
    const monthOpt2 = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')].find(
      (b) => b.textContent?.includes("30 天"),
    );
    await act(async () => {
      monthOpt2!.click();
    });
    const projBtn = container.querySelector<HTMLButtonElement>('button[aria-label="项目"]');
    await act(async () => {
      projBtn!.click();
    });
    const webOpt = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')].find(
      (b) => b.textContent?.includes("portal-web"),
    );
    await act(async () => {
      webOpt!.click();
    });
    expect(container.querySelector(".us-big b")?.textContent).toBe("2");
    expect(container.textContent).toContain("style(nav): 对齐浅色与深色导航边框");
    expect(container.textContent).toContain("chore(deps): 升级构建脚本");
    expect(container.textContent).not.toContain("feat(desktop): 概览新增本地提交统计页签");
  });

  test("分支筛选带项目名，不同项目的同名分支互不混淆；未设置 Git 身份的仓库给出提示", async () => {
    const data = sampleOverview();
    data.projects[1].identity = null;
    vi.spyOn(api, "localGitCommits").mockResolvedValue(data);
    await act(async () => {
      root.render(<StatefulCommits initial={{ ...COMMITS_INITIAL_STATE, range: "month" }} />);
    });
    await flush();
    expect(container.querySelector(".cm-warn")?.textContent).toContain("portal-web 未设置 Git 提交身份");

    const branchBtn = () => container.querySelector<HTMLButtonElement>('button[aria-label="分支"]')!;
    await act(async () => branchBtn().click());
    const items = [...document.querySelectorAll<HTMLButtonElement>('[role="menuitemradio"]')];
    const names = items.map((b) => b.querySelector("b")?.textContent);
    expect(names).toContain("devpulse / main");
    expect(names).toContain("portal-web / main");

    await act(async () => items[names.indexOf("portal-web / main")].click());
    expect(branchBtn().textContent).toBe("portal-web / main");
    expect(container.querySelector(".us-big b")?.textContent).toBe("1");
    expect(container.textContent).toContain("chore(deps): 升级构建脚本");
    expect(container.textContent).not.toContain("fix(runner): 修复多分支拓扑归属传播");
  });

  test("没有绑定本机仓库时展示空态引导", async () => {
    vi.spyOn(api, "localGitCommits").mockResolvedValue({
      fetched_at: NOW,
      projects: [
        {
          project_id: "p-cloud",
          project_name: "cloud-only",
          current_branch: null,
          identity: null,
          branches: [],
          has_local_repo: false,
          truncated: false,
          error: null,
        },
      ],
      commits: [],
    });

    await act(async () => {
      root.render(<StatefulCommits />);
    });
    await flush();

    expect(container.textContent).toContain("当前空间还没有可读取的本机 Git 仓库");
    expect(container.textContent).toContain("不保存或上传团队");
  });
});
