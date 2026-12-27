// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { CapsuleContextCard, CapsuleMetaPills } from "../src/components/CapsuleCard";
import { api, type CapsuleContext } from "../src/api";

vi.mock("../src/api", () => ({
  api: {
    hub: vi.fn(),
    capsuleVerifyPatchPreview: vi.fn(),
    taskReadResultPage: vi.fn(),
  },
  errText: (e: unknown) => String(e),
  timeAgo: () => "刚刚",
}));
vi.mock("../src/store", () => ({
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

test("v2 指针胶囊渲染代码指针、环境证据、免仓运维摘要与未验证标注", async () => {
  const ctx: CapsuleContext = {
    version: 2,
    project: { name: "orders-api", remote_url: "https://example.org/org/orders-api.git" },
    conclusion: {
      summary: "2400 行同步导出超时，改为异步队列。",
      next_step: "验证 1000/1001 行边界",
      verification_status: "unverified",
      acceptance: ["1000 行同步返回", "1001 行转异步"],
    },
    code_pointers: [
      {
        repo_id: "https://example.org/org/orders-api.git",
        branch: "fix/export",
        commit: "84ac692abcdef1234567890",
        base_commit: "79db221abcdef1234567890",
        files: [{ path: "src/export/handler.rs", status: "M", line_range: [12, 40] }],
        total_files: 25,
        files_truncated: true,
        pushed: true,
      },
    ],
    env_evidences: [
      {
        environment: "test",
        provider: "local",
        observed_at: Date.now(),
        deployed_version: "v1.4.2",
        deployed_commit: "79db221abcdef1234567890",
        evidence_status: "verified",
      },
    ],
    ops_summary: {
      service: "orders-api",
      environment: "test",
      deployed_version: "v1.4.2",
      symptom: "超过 2000 行导出超时",
      action_advice: "如线上触发可先调高网关超时或回退 v1.4.1",
      advice_verified: false,
      owner: "Alice",
    },
    result_ref: {
      run_id: "task-42",
      summary: "2400 行同步导出超时，改为异步队列。",
      verification_status: "unverified",
      has_full_result: true,
      owner_only: true,
    },
  };

  await act(() =>
    root.render(
      <>
        <CapsuleMetaPills context={ctx} />
        <CapsuleContextCard context={ctx} capsuleId="cap-42" spaceId="sp-1" />
      </>,
    ),
  );

  const text = container.textContent ?? "";
  expect(text).toContain("orders-api");
  expect(text).toContain("fix/export");
  expect(text).toContain("84ac692a");
  expect(text).toContain("src/export/handler.rs");
  expect(text).toContain("共 25 个改动文件");
  expect(text).toContain("业务与运维摘要（免仓可读）");
  expect(text).toContain("含未验证建议");
  expect(text).toContain("按需查看本机原文");
});

test("未推送 Patch 附件默认只展示元数据，点击后按需下载校验预览且不自动应用", async () => {
  const ctx: CapsuleContext = {
    version: 2,
    patch_attachment: {
      attachment_id: "att-9",
      base_commit: "abcdef1234567890",
      file_count: 1,
      files: ["src/fix.rs"],
      size_bytes: 512,
      sha256: "0123456789abcdef0123456789abcdef",
      expires_at: Date.now() + 3600_000,
    },
  };
  vi.mocked(api.hub).mockResolvedValueOnce({
    patch_text: "diff --git a/src/fix.rs b/src/fix.rs\n@@ -1 +1 @@\n-old\n+new_verified_line\n",
  });
  vi.mocked(api.capsuleVerifyPatchPreview).mockResolvedValueOnce({
    valid_digest: true,
    base_reachable: true,
    base_commit: "abcdef1234567890",
    size_bytes: 72,
    files: ["src/fix.rs"],
    line_count: 5,
    warning: null,
  });

  await act(() => root.render(<CapsuleContextCard context={ctx} capsuleId="cap-9" spaceId="sp-1" />));
  expect(container.textContent).not.toContain("new_verified_line");
  expect(container.textContent).toContain("不自动应用、不送入模型");

  const btn = Array.from(container.querySelectorAll("button")).find((b) =>
    b.textContent?.includes("按需校验并预览"),
  )!;
  await act(async () => {
    btn.click();
  });

  expect(api.hub).toHaveBeenCalledWith("GET", "/api/capsules/cap-9/patch/att-9", undefined, "sp-1");
  expect(api.capsuleVerifyPatchPreview).toHaveBeenCalledTimes(1);
  expect(container.textContent).toContain("new_verified_line");
});
