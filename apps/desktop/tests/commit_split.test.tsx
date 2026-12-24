// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { CommitDialog } from "../src/components/CommitDialog";
import { api, type CommitPreview, type ExecuteCommitBatchResult, type ExecuteCommitResult } from "../src/api";

vi.mock("../src/api", () => ({
  api: {
    gitCommitPrepare: vi.fn(),
    gitCommitExecute: vi.fn(),
    gitCommitExecuteBatch: vi.fn(),
    gitWorkingDiffFile: vi.fn(() => Promise.resolve("")),
    gitPushInfo: vi.fn(),
    gitSafePush: vi.fn(),
  },
  errText: String,
}));
vi.mock("../src/store", () => ({
  actions: { go: vi.fn() },
  toast: vi.fn(),
  toastError: vi.fn(),
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

function makeCrossModulePreview(): CommitPreview {
  return {
    repo_path: "/repo",
    branch: "feat/split-demo",
    head: "11111111",
    files: [
      {
        path: "apps/desktop/src/App.tsx",
        status: "M",
        staged: false,
        unstaged: true,
        additions: 12,
        deletions: 2,
        binary: false,
        sensitive: false,
        sensitive_reason: null,
        end_id: "desktop",
        end_name: "桌面端",
        module_key: "end:desktop",
        module_label: "桌面端",
        selected: true,
      },
      {
        path: "crates/devpulse-runner/src/commit_flow.rs",
        status: "M",
        staged: false,
        unstaged: true,
        additions: 30,
        deletions: 4,
        binary: false,
        sensitive: false,
        sensitive_reason: null,
        end_id: "devpulse-runner",
        end_name: "Runner",
        module_key: "end:devpulse-runner",
        module_label: "Runner",
        selected: true,
      },
    ],
    sensitive_files: [],
    groups: [
      {
        key: "end:desktop",
        label: "桌面端",
        paths: ["apps/desktop/src/App.tsx"],
        safe_paths: ["apps/desktop/src/App.tsx"],
        file_count: 1,
        additions: 12,
        deletions: 2,
        suggested_message: "feat(desktop): 更新 App（+12/-2）",
        end_id: "desktop",
        end_name: "桌面端",
        changelog_will_generate: true,
        changelog_target: ".ai/changes/desktop/2026-12.md",
        changelog_end_label: "桌面端",
        changelog_skip_reason: null,
      },
      {
        key: "end:devpulse-runner",
        label: "Runner",
        paths: ["crates/devpulse-runner/src/commit_flow.rs"],
        safe_paths: ["crates/devpulse-runner/src/commit_flow.rs"],
        file_count: 1,
        additions: 30,
        deletions: 4,
        suggested_message: "feat(runner): 更新 commit_flow（+30/-4）",
        end_id: "devpulse-runner",
        end_name: "Runner",
        changelog_will_generate: true,
        changelog_target: ".ai/changes/devpulse-runner/2026-12.md",
        changelog_end_label: "Runner",
        changelog_skip_reason: null,
      },
    ],
    workspace_split: {
      should_split: true,
      cross_module: true,
      over_file_threshold: false,
      file_count: 2,
      file_threshold: 8,
      module_count: 2,
      modules: ["桌面端", "Runner"],
      reason: "工作区未提交改动跨 2 个模块（桌面端、Runner），建议按模块拆分提交（仅提示，不阻断）。",
    },
    selection_split: {
      should_split: true,
      cross_module: true,
      over_file_threshold: false,
      file_count: 2,
      file_threshold: 8,
      module_count: 2,
      modules: ["桌面端", "Runner"],
      reason: "本次单次提交跨 2 个模块（桌面端、Runner），建议按模块拆分提交（仅提示，不阻断）。",
    },
    total_files: 2,
    selected_files: 2,
    total_additions: 42,
    total_deletions: 6,
    suggested_message: "feat(desktop,runner): 联调拆分提交",
    inferred_type: "feat",
    inferred_scopes: ["desktop", "runner"],
    changelog: {
      will_generate: true,
      skip_reason: null,
      target_path: ".ai/changes/cross-end/2026-12.md",
      end_label: "跨端（桌面端、Runner）",
      end_ids: ["desktop", "devpulse-runner"],
      cross_end: true,
      will_scaffold_kb: false,
      preview_entry: "## preview",
    },
    push_info: {
      remote_name: "origin",
      remote_url: "https://example.com/repo.git",
      branch: "feat/split-demo",
      upstream: null,
      remote_branch: "feat/split-demo",
      ahead: 0,
      behind: 0,
      can_push: true,
      reason: null,
    },
    in_progress_op: null,
    project_id: "proj-1",
    enforced_by_team: false,
    hook_status: {
      installed: true,
      enabled: true,
      hooks_path: ".githooks",
      prev_hooks_path: null,
      chained_user_hook: false,
      chained_targets: [],
      binary_path: null,
      enforced_by_team: false,
      can_disable: true,
      message: "已启用",
    },
  };
}

test("单次提交跨模块时展示非阻断提示且允许直接提交", async () => {
  const preview = makeCrossModulePreview();
  const singleRes: ExecuteCommitResult = {
    commit_hash: "aaaa111122223333",
    short_hash: "aaaa1111",
    branch: "feat/split-demo",
    message: preview.suggested_message,
    committed_files: ["apps/desktop/src/App.tsx", "crates/devpulse-runner/src/commit_flow.rs"],
    excluded_sensitive: [],
    changelog_path: ".ai/changes/cross-end/2026-12.md",
    changelog_skipped_reason: null,
    scaffolded_files: [],
    kb_refreshed: true,
    cross_module_warning: "本次单次提交跨 2 个模块（桌面端、Runner），建议按模块拆分提交（仅提示，不阻断）。",
    remaining_files: 0,
    push_info: { ...preview.push_info, ahead: 1 },
  };
  vi.mocked(api.gitCommitPrepare).mockResolvedValue(preview);
  vi.mocked(api.gitCommitExecute).mockResolvedValue(singleRes);

  const onCommitted = vi.fn();
  await act(async () => {
    root.render(<CommitDialog target="task:t1" taskTitle="联调拆分提交" onClose={vi.fn()} onCommitted={onCommitted} />);
  });

  // Dialog 通过 portal 渲染到 document.body
  expect(document.body.textContent).toContain("跨 2 个模块");
  expect(document.body.textContent).toContain("仅提示，不阻断");
  expect(document.body.textContent).toContain("桌面端");
  expect(document.body.textContent).toContain("Runner");

  // 提交按钮仍可用（不阻断）
  const submitBtn = [...document.body.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("一键提交（2 个文件）"),
  )!;
  expect(submitBtn).toBeTruthy();
  expect(submitBtn.disabled).toBe(false);

  await act(async () => {
    submitBtn.click();
  });

  expect(api.gitCommitExecute).toHaveBeenCalledTimes(1);
  expect(onCommitted).toHaveBeenCalledWith(singleRes);
  expect(document.body.textContent).toContain("aaaa1111");
});

test("按模块分批提交可勾选批次、每批生成对应变更记录并支持继续提交剩余文件", async () => {
  const preview = makeCrossModulePreview();
  const batchRes: ExecuteCommitBatchResult = {
    committed: [
      {
        commit_hash: "bbbb111122223333",
        short_hash: "bbbb1111",
        branch: "feat/split-demo",
        message: "feat(desktop): 更新 App（+12/-2）",
        committed_files: ["apps/desktop/src/App.tsx", ".ai/changes/desktop/2026-12.md"],
        excluded_sensitive: [],
        changelog_path: ".ai/changes/desktop/2026-12.md",
        changelog_skipped_reason: null,
        scaffolded_files: [],
        kb_refreshed: true,
        cross_module_warning: null,
        remaining_files: 1,
        push_info: { ...preview.push_info, ahead: 1 },
      },
    ],
    failed_index: null,
    failed_message: null,
    failed_error: null,
    remaining_files: 1,
    kb_refreshed: true,
    push_info: { ...preview.push_info, ahead: 1 },
  };
  vi.mocked(api.gitCommitPrepare).mockResolvedValue(preview);
  vi.mocked(api.gitCommitExecuteBatch).mockResolvedValue(batchRes);

  await act(async () => {
    root.render(<CommitDialog target="task:t1" initialMode="batch" onClose={vi.fn()} />);
  });

  // 展示两个模块批次及各自变更记录目标路径
  expect(document.body.textContent).toContain(".ai/changes/desktop/2026-12.md");
  expect(document.body.textContent).toContain(".ai/changes/devpulse-runner/2026-12.md");

  // 取消勾选 Runner 批次，只提交桌面端批次
  const runnerToggle = document.body.querySelector<HTMLInputElement>('input[aria-label="勾选模块批次 Runner"]')!;
  expect(runnerToggle.checked).toBe(true);
  await act(async () => {
    runnerToggle.click();
  });

  const batchBtn = [...document.body.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("按模块分批提交（1 批 · 1 个文件）"),
  )!;
  expect(batchBtn).toBeTruthy();
  await act(async () => {
    batchBtn.click();
  });

  expect(api.gitCommitExecuteBatch).toHaveBeenCalledWith("task:t1", {
    batches: [
      {
        message: "feat(desktop): 更新 App（+12/-2）",
        selected_paths: ["apps/desktop/src/App.tsx"],
        generate_changelog: true,
        allow_sensitive: false,
        task_title: null,
      },
    ],
  });
  expect(document.body.textContent).toContain("bbbb1111");
  expect(document.body.textContent).toContain(".ai/changes/desktop/2026-12.md");
  expect(document.body.textContent).toContain("继续提交剩余 1 个文件");
});
