// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { api, type TelemetryConfig } from "../src/api";
import { About } from "../src/pages/SettingsPage";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(() => Promise.resolve()) }));
vi.mock("../src/api", () => ({
  api: {
    appInfo: vi.fn(() =>
      Promise.resolve({
        version: "0.2.154",
        build_tag: "v0.2.154",
        build_commit: "abc1234",
        data_dir: "/tmp/miaomo",
        device_id: "dev-local-id",
      }),
    ),
    updateConfig: vi.fn(() =>
      Promise.resolve({
        repo: "Timonx-xx/miaomo",
        default_repo: "Timonx-xx/miaomo",
        include_prerelease: false,
        auto_check: true,
        check_interval_hours: 6,
        dismissed_tag: null,
        manual_download_url: "https://github.com/Timonx-xx/miaomo/releases/latest",
      }),
    ),
    updateSaveConfig: vi.fn(),
    telemetryGetConfig: vi.fn(),
    telemetrySetEnabled: vi.fn(),
  },
  errText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  formatBytes: (n: number) => `${n} B`,
  timeAgo: () => "刚刚",
}));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

const SAMPLE_CFG: TelemetryConfig = {
  enabled: true,
  env_disabled: false,
  endpoint: "https://dev.timonx.com/telemetry/v1/ping",
  preview: {
    install_id: "550e8400-e29b-41d4-a716-446655440000",
    device_model: "Mac15,12",
    os_version: "macOS 15.3 (aarch64)",
    app_version: "0.2.154",
  },
};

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

test("匿名统计默认开启，支持手动关闭与重新开启，并可透明预览 4 项上报字段", async () => {
  vi.mocked(api.telemetryGetConfig).mockResolvedValueOnce(SAMPLE_CFG);
  vi.mocked(api.telemetrySetEnabled)
    .mockResolvedValueOnce({ ...SAMPLE_CFG, enabled: false })
    .mockResolvedValueOnce({ ...SAMPLE_CFG, enabled: true });

  await act(async () => {
    root.render(<About onOpenStorage={() => {}} />);
    await Promise.resolve();
  });

  const toggle = document.querySelector('input[aria-label="发送匿名基础统计"]') as HTMLInputElement;
  expect(toggle).not.toBeNull();
  expect(toggle.checked).toBe(true);
  expect(toggle.disabled).toBe(false);
  expect(document.body.textContent).toContain("绝不收集代码、对话、项目、路径或个人数据");
  expect(document.body.textContent).toContain("服务端不存 IP 明细");

  // 展开预览，仅包含 4 项字段
  const previewBtn = [...document.querySelectorAll("button")].find(
    (b) => b.textContent?.trim() === "查看上报内容",
  )!;
  await act(async () => {
    previewBtn.click();
  });
  const pre = document.querySelector("pre.out.fr-pre");
  expect(pre).not.toBeNull();
  const parsed = JSON.parse(pre!.textContent || "{}");
  expect(Object.keys(parsed).sort()).toEqual([
    "app_version",
    "device_model",
    "install_id",
    "os_version",
  ]);
  expect(parsed.device_model).toBe("Mac15,12");

  // 手动关闭
  await act(async () => {
    toggle.click();
    await Promise.resolve();
  });
  expect(api.telemetrySetEnabled).toHaveBeenCalledWith(false);
  expect(toggle.checked).toBe(false);

  // 重新开启
  await act(async () => {
    toggle.click();
    await Promise.resolve();
  });
  expect(api.telemetrySetEnabled).toHaveBeenCalledWith(true);
  expect(toggle.checked).toBe(true);
});

test("环境变量禁用时开关置灰并显示禁用提示", async () => {
  vi.mocked(api.telemetryGetConfig).mockResolvedValueOnce({
    ...SAMPLE_CFG,
    enabled: true,
    env_disabled: true,
  });

  await act(async () => {
    root.render(<About onOpenStorage={() => {}} />);
    await Promise.resolve();
  });

  const toggle = document.querySelector('input[aria-label="发送匿名基础统计"]') as HTMLInputElement;
  expect(toggle.checked).toBe(false);
  expect(toggle.disabled).toBe(true);
  expect(document.body.textContent).toContain("MIAOMO_TELEMETRY_DISABLED");
});
