// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { expect, test, vi } from "vitest";
import { api, type CommitPreview, type ExecuteCommitResult } from "../src/api";
import { CommitDialog } from "../src/components/CommitDialog";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

function samplePreview(): CommitPreview {
  return {
    repo_path: "/tmp/demo",
    branch: "devpulse/demo",
    head: "abcdef12",
    files: [
      {
        path: "src/app.ts",
        status: "M",
        staged: false,
        unstaged: true,
        additions: 5,
        deletions: 1,
        binary: false,
        sensitive: false,
        sensitive_reason: null,
        end_id: "desktop",
        end_name: "桌面端",
        module_key: "desktop",
        module_label: "桌面端",
        selected: true,
      },
    ],
    sensitive_files: [],
    groups: [],
    workspace_split: {
      should_split: false,
      cross_module: false,
      over_file_threshold: false,
      file_count: 1,
      file_threshold: 8,
      module_count: 1,
      modules: ["desktop"],
      reason: null,
    },
    selection_split: {
      should_split: false,
      cross_module: false,
      over_file_threshold: false,
      file_count: 1,
      file_threshold: 8,
      module_count: 1,
      modules: ["desktop"],
      reason: null,
    },
    total_files: 1,
    selected_files: 1,
    total_additions: 5,
    total_deletions: 1,
    suggested_message: "feat(desktop): 完善提交署名",
    inferred_type: "feat",
    inferred_scopes: ["desktop"],
    changelog: {
      will_generate: false,
      skip_reason: "仅测试",
      target_path: null,
      end_label: "桌面端",
      end_ids: ["desktop"],
      cross_end: false,
      will_scaffold_kb: false,
      preview_entry: null,
    },
    push_info: {
      branch: "devpulse/demo",
      remote_name: "origin",
      remote_url: null,
      upstream: null,
      remote_branch: null,
      ahead: 1,
      behind: 0,
      can_push: true,
      reason: null,
    },
    in_progress_op: null,
    project_id: "p1",
    co_author: {
      agent_id: "antigravity",
      model: "gemini-4-neon-high",
      matched_key: "antigravity/gemini-4-neon-high",
      display_name: "Antigravity / Gemini Neon (High)",
      email: "antigravity-neon@devpulse.local",
      trailer: "Co-authored-by: Antigravity / Gemini Neon (High) <antigravity-neon@devpulse.local>",
    },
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

test("一键提交弹窗展示并默认自动追加当前执行 Agent 署名", async () => {
  const preview = samplePreview();
  vi.spyOn(api, "gitCommitPrepare").mockResolvedValue(preview);
  const execSpy = vi.spyOn(api, "gitCommitExecute").mockResolvedValue({
    commit_hash: "1234567890abcdef",
    short_hash: "12345678",
    branch: "devpulse/demo",
    message: `${preview.suggested_message}\n\n${preview.co_author!.trailer}`,
    co_author: preview.co_author!.trailer,
    committed_files: ["src/app.ts"],
    excluded_sensitive: [],
    changelog_path: null,
    changelog_skipped_reason: "仅测试",
    scaffolded_files: [],
    kb_refreshed: false,
    cross_module_warning: null,
    remaining_files: 0,
    push_info: preview.push_info,
  } as ExecuteCommitResult);

  const el = document.createElement("div");
  document.body.append(el);
  const root = createRoot(el);
  try {
    await act(async () => root.render(<CommitDialog target="task:t1" taskTitle="完善提交署名" onClose={vi.fn()} />));
    expect(document.body.textContent).toContain("自动追加当前执行 Agent 署名");
    expect(document.body.textContent).toContain(preview.co_author!.trailer);

    const checkbox = document.body.querySelector<HTMLInputElement>('input[aria-label="自动追加当前执行 Agent 署名"]')!;
    expect(checkbox.checked).toBe(true);

    const submitBtn = [...document.body.querySelectorAll("button")].find((b) => b.textContent?.includes("一键提交"))!;
    await act(async () => submitBtn.click());

    expect(execSpy).toHaveBeenCalledWith(
      "task:t1",
      expect.objectContaining({
        append_co_author: true,
        co_author_trailer: preview.co_author!.trailer,
      }),
    );
    expect(document.body.textContent).toContain("Agent 署名");
    expect(document.body.textContent).toContain(preview.co_author!.trailer);
  } finally {
    await act(async () => root.unmount());
    el.remove();
    vi.restoreAllMocks();
  }
});
