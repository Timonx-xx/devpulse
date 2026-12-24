// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../src/api";
import { actions } from "../src/store";
import { UpdateBanner } from "../src/components/UpdateBanner";

vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(() => Promise.resolve()) }));
vi.mock("../src/api", () => ({
  api: {
    updateCheck: vi.fn(),
    updateConfig: vi.fn(),
    updateDownloadInstall: vi.fn(),
    updateDismiss: vi.fn(() => Promise.resolve()),
  },
  errText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  formatBytes: (n: number) => `${n} B`,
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
  await act(async () => {
    await actions.dismissUpdate(false);
  });
  vi.clearAllMocks();
});

test("发现签名更新时一键触发静默安装；失败时显示可读中文报错并回退手动下载链接", async () => {
  const releaseUrl = "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.29-v2-rust.abc1234";
  vi.mocked(api.updateCheck).mockResolvedValueOnce({
    current_version: "0.2.28-v2-rust.0000000",
    current_tag: "v0.2.28-v2-rust.0000000",
    current_commit: "0000000",
    repo: "Timonx-xx/devpulse",
    include_prerelease: true,
    has_update: true,
    dismissed: false,
    checked_at: Date.now(),
    manual_download_url: releaseUrl,
    latest: {
      tag_name: "v0.2.29-v2-rust.abc1234",
      version: "0.2.29-v2-rust.abc1234",
      name: "DevPulse 0.2.29",
      body: "支持静默更新与自动重启",
      html_url: releaseUrl,
      published_at: "2026-12-24T08:00:00Z",
      prerelease: true,
      asset: {
        name: "DevPulse_0.2.29-v2-rust.abc1234_x64-setup.exe",
        size: 4_194_304,
        download_url: `${releaseUrl}/DevPulse_0.2.29-v2-rust.abc1234_x64-setup.exe`,
        target: "windows",
        signed: true,
      },
    },
  });
  vi.mocked(api.updateDownloadInstall).mockRejectedValueOnce(
    new Error("更新包数字签名校验未通过，已中止安装以保护本机安全。"),
  );

  await act(async () => {
    await actions.checkUpdate(true);
    root.render(<UpdateBanner />);
  });

  expect(container.textContent).toContain("发现新版本 v0.2.29-v2-rust.abc1234");
  expect(container.textContent).toContain("签名校验 · 静默重启");
  const installBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("一键更新并重启"),
  );
  expect(installBtn).toBeTruthy();

  await act(async () => {
    installBtn!.click();
    await Promise.resolve();
  });

  expect(api.updateDownloadInstall).toHaveBeenCalledTimes(1);
  expect(container.textContent).toContain("应用内更新失败");
  expect(container.textContent).toContain("更新包数字签名校验未通过");

  const manualBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("手动下载安装包"),
  );
  expect(manualBtn).toBeTruthy();
  await act(async () => {
    manualBtn!.click();
  });
  expect(openUrl).toHaveBeenCalledWith(releaseUrl);
});

test("Release 暂未包含当前平台签名包时直接展示手动下载入口", async () => {
  const releaseUrl = "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.30-v2-rust.def5678";
  vi.mocked(api.updateCheck).mockResolvedValueOnce({
    current_version: "0.2.29-v2-rust.abc1234",
    current_tag: "v0.2.29-v2-rust.abc1234",
    current_commit: "abc1234",
    repo: "Timonx-xx/devpulse",
    include_prerelease: true,
    has_update: true,
    dismissed: false,
    checked_at: Date.now(),
    manual_download_url: releaseUrl,
    latest: {
      tag_name: "v0.2.30-v2-rust.def5678",
      version: "0.2.30-v2-rust.def5678",
      name: "DevPulse 0.2.30",
      body: "旧格式手动包",
      html_url: releaseUrl,
      published_at: null,
      prerelease: true,
      asset: null,
    },
  });

  await act(async () => {
    await actions.checkUpdate(false);
    root.render(<UpdateBanner />);
  });

  const manualBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("手动下载安装包"),
  );
  expect(manualBtn).toBeTruthy();
  await act(async () => {
    manualBtn!.click();
  });
  expect(openUrl).toHaveBeenCalledWith(releaseUrl);
});
