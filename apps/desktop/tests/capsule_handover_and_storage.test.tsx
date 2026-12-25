// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/plugin-opener", () => ({ openPath: vi.fn(), openUrl: vi.fn() }));

import { api, type CapsuleContext, type CapsuleStorageOverview } from "../src/api";
import { CapsuleContextCard, CapsuleMetaPills } from "../src/components/CapsuleCard";
import { TeamStoragePanel } from "../src/components/TeamStoragePanel";
import { DEFAULT_STORAGE_POLICY, validateAttachmentAgainstPolicy } from "../src/capsuleAttachments";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

describe("capsule structured handover (Layer 2/3), attachment policy & admin storage panel", () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    host = document.createElement("div");
    document.body.appendChild(host);
  });

  afterEach(() => {
    host.remove();
    vi.restoreAllMocks();
  });

  it("explicitly marks empty Layer 2 fields as 发起方未写 and shows category-specific fields", async () => {
    const ctx: CapsuleContext = {
      version: 2,
      handover: {
        goal: "解决多端恢复基准偏离",
        progress: null,
        blocker_next: "待 QA 回归验证",
        acceptance: null,
        repro_steps: "1. 本地新提交未推送 2. 换机恢复",
      },
      extras: {
        ruled_out: "已排除 git fetch 超时",
        risks: "注意兼容旧 v1 胶囊",
      },
      attachments: [
        {
          id: "att-1",
          filename: "repro.png",
          mime_type: "image/png",
          size_bytes: 204800,
          sha256: "b".repeat(64),
          width: 1280,
          height: 720,
          compressed: true,
        },
      ],
    };

    const root = createRoot(host);
    await act(async () => {
      root.render(
        <>
          <CapsuleMetaPills context={ctx} />
          <CapsuleContextCard context={ctx} category="bug" showEmptyHandover capsuleId="cap-1" spaceId="sp-1" />
        </>,
      );
    });

    expect(host.textContent).toContain("1 个加密附件");
    expect(host.textContent).toContain("解决多端恢复基准偏离");
    expect(host.textContent).toContain("复现步骤（缺陷）");
    expect(host.querySelector('[data-testid="handover-empty-progress"]')?.textContent).toBe("发起方未写");
    expect(host.querySelector('[data-testid="handover-empty-acceptance"]')?.textContent).toBe("发起方未写");
    expect(host.textContent).toContain("已排除 git fetch 超时");
    expect(host.textContent).toContain("注意兼容旧 v1 胶囊");
    expect(host.textContent).toContain("repro.png");

    // 决策类别显式展示「选项与结论」留空提示
    await act(async () => {
      root.render(<CapsuleContextCard context={{ version: 2 }} category="decision" showEmptyHandover />);
    });
    expect(host.querySelector('[data-testid="handover-empty-decision_options"]')?.textContent).toBe("发起方未写");

    await act(async () => {
      root.unmount();
    });
  });

  it("validates attachment extension, single-file, and per-capsule quotas with clear advice", () => {
    const svgErr = validateAttachmentAgainstPolicy("bad.svg", 1024, DEFAULT_STORAGE_POLICY, 0, 0);
    expect(svgErr).toContain("不支持");

    const bigErr = validateAttachmentAgainstPolicy(
      "huge.png",
      DEFAULT_STORAGE_POLICY.max_file_bytes + 1,
      DEFAULT_STORAGE_POLICY,
      0,
      0,
    );
    expect(bigErr).toContain("外部链接");
    expect(bigErr).toContain("图片压缩");

    const countErr = validateAttachmentAgainstPolicy(
      "extra.png",
      1024,
      DEFAULT_STORAGE_POLICY,
      DEFAULT_STORAGE_POLICY.max_capsule_files,
      1024,
    );
    expect(countErr).toContain("上限");
  });

  it("renders TeamStoragePanel watermark warning, dedup savings, top capsules, and triggers GC", async () => {
    const overview: CapsuleStorageOverview = {
      policy: DEFAULT_STORAGE_POLICY,
      usage: {
        used_bytes: 900 * 1024 * 1024,
        cipher_bytes: 901 * 1024 * 1024,
        logical_bytes: 1100 * 1024 * 1024,
        dedup_saved_bytes: 200 * 1024 * 1024,
        object_count: 12,
        attachment_count: 18,
        orphan_objects: 2,
        usage_percent: 87.9,
        warning_triggered: true,
      },
      top_capsules: [
        {
          capsule_id: "c-1",
          no: 42,
          title: "缺陷：导出截图集",
          status: "accepted",
          project_name: "devpulse",
          attachment_count: 4,
          total_bytes: 12 * 1024 * 1024,
          updated_at: Date.now() - 3600_000,
        },
      ],
      snapshot_inline_limit_bytes: 256 * 1024,
    };

    const hubSpy = vi.spyOn(api, "hub").mockImplementation(async (method, path) => {
      if (method === "GET" && path === "/api/admin/storage") return overview;
      if (method === "POST" && path === "/api/admin/storage/gc") {
        return { ok: true, report: { removed_attachments: 1, removed_objects: 2, removed_disk_files: 2, freed_bytes: 4096 } };
      }
      if (method === "PUT" && path === "/api/admin/storage/policy") {
        return { ok: true, policy: DEFAULT_STORAGE_POLICY };
      }
      return {};
    });

    const root = createRoot(host);
    await act(async () => {
      root.render(<TeamStoragePanel spaceId="sp-team" />);
    });

    expect(host.querySelector('[data-testid="storage-watermark-warn"]')?.textContent).toContain("87.9%");
    expect(host.textContent).toContain("200.0 MiB");
    expect(host.textContent).toContain("#H-42");

    const gcBtn = host.querySelector<HTMLButtonElement>('[data-testid="storage-global-gc-btn"]');
    await act(async () => {
      gcBtn!.click();
    });
    expect(hubSpy).toHaveBeenCalledWith("POST", "/api/admin/storage/gc", {}, "sp-team");

    await act(async () => {
      root.unmount();
    });
  });
});
