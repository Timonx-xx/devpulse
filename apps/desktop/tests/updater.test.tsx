// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../src/api";
import { displayVersion } from "../src/version";
import { actions } from "../src/store";
import { UpdateBanner } from "../src/components/UpdateBanner";
import { About } from "../src/pages/SettingsPage";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(() => Promise.resolve()) }));
vi.mock("../src/api", () => ({
  api: {
    appInfo: vi.fn(() =>
      Promise.resolve({
        version: "0.2.35-v2-rust.3dd0566f",
        build_tag: "v0.2.35-v2-rust.3dd0566f",
        build_commit: "3dd0566",
        data_dir: "/tmp/devpulse",
        device_id: "dev-test",
      }),
    ),
    updateCheck: vi.fn(),
    updateConfig: vi.fn(),
    updateSaveConfig: vi.fn(),
    updateDownloadInstall: vi.fn(),
    updateDismiss: vi.fn(() => Promise.resolve()),
    updateRollbackStatus: vi.fn(() => Promise.resolve(null)),
    updateRollbackAck: vi.fn(() => Promise.resolve()),
  },
  errText: (e: unknown) => (e instanceof Error ? e.message : String(e)),
  formatBytes: (n: number) => `${n} B`,
  timeAgo: () => "刚刚",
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
    await actions.ackUpdateRollback();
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

  expect(container.textContent).toContain("发现新版本 v0.2.29");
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

test("关于页固定只读展示更新源 Timonx-xx/devpulse（无仓库输入框与保存按钮），默认关闭预发布并仅在手动开启后切换", async () => {
  const formalUrl = "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.36-v2-rust.726173c0";
  vi.mocked(api.updateConfig).mockResolvedValueOnce({
    repo: "Timonx-xx/devpulse",
    default_repo: "Timonx-xx/devpulse",
    include_prerelease: false,
    dismissed_tag: null,
    manual_download_url: "https://github.com/Timonx-xx/devpulse/releases/latest",
  });
  vi.mocked(api.updateSaveConfig).mockResolvedValueOnce({
    repo: "Timonx-xx/devpulse",
    default_repo: "Timonx-xx/devpulse",
    include_prerelease: true,
    dismissed_tag: null,
    manual_download_url: "https://github.com/Timonx-xx/devpulse/releases",
  });
  vi.mocked(api.updateCheck).mockResolvedValue({
    current_version: "0.2.35-v2-rust.3dd0566f",
    current_tag: "v0.2.35-v2-rust.3dd0566f",
    current_commit: "3dd0566",
    repo: "Timonx-xx/devpulse",
    include_prerelease: false,
    has_update: true,
    dismissed: false,
    checked_at: Date.now(),
    manual_download_url: formalUrl,
    latest: {
      tag_name: "v0.2.36-v2-rust.726173c0",
      version: "0.2.36-v2-rust.726173c0",
      name: "DevPulse v0.2.36 正式版",
      body: "正式版更新说明",
      html_url: formalUrl,
      published_at: "2026-12-24T12:56:43Z",
      prerelease: false,
      asset: {
        name: "DevPulse_0.2.36-v2-rust.726173c0_x64-setup.exe",
        size: 5_242_880,
        download_url: `${formalUrl}/DevPulse_0.2.36-v2-rust.726173c0_x64-setup.exe`,
        target: "windows",
        signed: true,
      },
    },
  });

  await act(async () => {
    await actions.checkUpdate(true);
    root.render(<About onOpenStorage={vi.fn()} />);
  });

  // 1. 固定展示官方更新源，移除仓库输入框与保存/恢复默认按钮
  expect(container.textContent).toContain("Timonx-xx/devpulse");
  expect(container.querySelector('input[aria-label="GitHub Release 仓库"]')).toBeNull();
  expect(container.querySelector('input:not([type="checkbox"])')).toBeNull();
  const buttonTexts = [...container.querySelectorAll("button")].map((b) => b.textContent?.trim());
  expect(buttonTexts).not.toContain("保存");
  expect(buttonTexts).not.toContain("恢复默认");

  // 2. 正式版 Release 展示无「预发布」标签
  expect(container.textContent).toContain("v0.2.36");
  expect(container.querySelector(".update-card .pill.s-attention")).toBeNull();

  // 3. 接收预发布版本开关默认关闭，手动勾选后仅提交 include_prerelease: true 并重新检查
  const sw = container.querySelector('input[type="checkbox"].switch') as HTMLInputElement;
  expect(sw).toBeTruthy();
  expect(sw.checked).toBe(false);

  await act(async () => {
    sw.click();
    await Promise.resolve();
  });

  expect(api.updateSaveConfig).toHaveBeenCalledWith({ include_prerelease: true });
  expect(sw.checked).toBe(true);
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

test("关于页固定只读展示更新源 Timonx-xx/devpulse（无仓库输入框与保存按钮），默认关闭预发布并仅在手动开启后切换", async () => {
  const formalUrl = "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.36-v2-rust.726173c0";
  vi.mocked(api.updateConfig).mockResolvedValueOnce({
    repo: "Timonx-xx/devpulse",
    default_repo: "Timonx-xx/devpulse",
    include_prerelease: false,
    dismissed_tag: null,
    manual_download_url: "https://github.com/Timonx-xx/devpulse/releases/latest",
  });
  vi.mocked(api.updateSaveConfig).mockResolvedValueOnce({
    repo: "Timonx-xx/devpulse",
    default_repo: "Timonx-xx/devpulse",
    include_prerelease: true,
    dismissed_tag: null,
    manual_download_url: "https://github.com/Timonx-xx/devpulse/releases",
  });
  vi.mocked(api.updateCheck).mockResolvedValue({
    current_version: "0.2.35-v2-rust.3dd0566f",
    current_tag: "v0.2.35-v2-rust.3dd0566f",
    current_commit: "3dd0566",
    repo: "Timonx-xx/devpulse",
    include_prerelease: false,
    has_update: true,
    dismissed: false,
    checked_at: Date.now(),
    manual_download_url: formalUrl,
    latest: {
      tag_name: "v0.2.36-v2-rust.726173c0",
      version: "0.2.36-v2-rust.726173c0",
      name: "DevPulse v0.2.36 正式版",
      body: "正式版更新说明",
      html_url: formalUrl,
      published_at: "2026-12-24T12:56:43Z",
      prerelease: false,
      asset: {
        name: "DevPulse_0.2.36-v2-rust.726173c0_x64-setup.exe",
        size: 5_242_880,
        download_url: `${formalUrl}/DevPulse_0.2.36-v2-rust.726173c0_x64-setup.exe`,
        target: "windows",
        signed: true,
      },
    },
  });

  await act(async () => {
    await actions.checkUpdate(true);
    root.render(<About onOpenStorage={vi.fn()} />);
  });

  // 1. 固定展示官方更新源，移除仓库输入框与保存/恢复默认按钮
  expect(container.textContent).toContain("Timonx-xx/devpulse");
  expect(container.querySelector('input[aria-label="GitHub Release 仓库"]')).toBeNull();
  expect(container.querySelector('input:not([type="checkbox"])')).toBeNull();
  const buttonTexts = [...container.querySelectorAll("button")].map((b) => b.textContent?.trim());
  expect(buttonTexts).not.toContain("保存");
  expect(buttonTexts).not.toContain("恢复默认");

  // 2. 正式版 Release 展示无「预发布」标签
  expect(container.textContent).toContain("v0.2.36");
  expect(container.querySelector(".update-card .pill.s-attention")).toBeNull();

  // 3. 接收预发布版本开关默认关闭，手动勾选后仅提交 include_prerelease: true 并重新检查
  const sw = container.querySelector('input[type="checkbox"].switch') as HTMLInputElement;
  expect(sw).toBeTruthy();
  expect(sw.checked).toBe(false);

  await act(async () => {
    sw.click();
    await Promise.resolve();
  });

  expect(api.updateSaveConfig).toHaveBeenCalledWith({ include_prerelease: true });
  expect(sw.checked).toBe(true);
});

test("显示用版本号去掉旧分支后缀，整段文字与文件名同样处理", async () => {
  expect(displayVersion("v0.2.53-v2-rust.b3c46d3f")).toBe("v0.2.53");
  expect(displayVersion("v0.2.76-v2-rust.g03623308")).toBe("v0.2.76");
  expect(displayVersion("v0.2.76")).toBe("v0.2.76");
  expect(displayVersion("DevPulse_0.2.53-v2-rust.b3c46d3f_x64-setup.exe")).toBe("DevPulse_0.2.53_x64-setup.exe");
  expect(displayVersion("DevPulse_0.2.76-v2-rust.g03623308_x64-setup.exe")).toBe("DevPulse_0.2.76_x64-setup.exe");
  expect(displayVersion("v0.3.0-beta.1")).toBe("v0.3.0-beta.1");
  await act(async () => {
    actions.setUpdateRollback({
      from_version: "0.2.50-v2-rust.aaaaaaa1",
      from_tag: "v0.2.50-v2-rust.aaaaaaa1",
      target_version: "0.2.53-v2-rust.bbbbbbb2",
      target_tag: "v0.2.53-v2-rust.bbbbbbb2",
      restored: true,
      reason: "更新到 v0.2.53-v2-rust.bbbbbbb2 未能完成安装，仍在使用 v0.2.50-v2-rust.aaaaaaa1。",
      rolled_back_at: 1,
      manual_download_url: "https://example.com",
    });
    root.render(<UpdateBanner />);
  });
  const text = container.querySelector(".update-rollback-banner")!.textContent!;
  expect(text).toContain("更新到 v0.2.53 未能完成安装，仍在使用 v0.2.50。");
  expect(text).not.toContain("v2-rust");
  await act(async () => actions.setUpdateRollback(null));
});

test("更新失败自动回滚后横幅展示回滚版本、原因、手动下载与确认关闭", async () => {
  const manualUrl = "https://github.com/Timonx-xx/devpulse/releases/tag/v0.2.47";
  await act(async () => {
    actions.setUpdateRollback({
      from_version: "0.2.46",
      from_tag: "v0.2.46",
      target_version: "0.2.47",
      target_tag: "v0.2.47",
      restored: true,
      reason: "更新到 v0.2.47 失败（解压校验失败），已自动回滚到上一版本 v0.2.46（本地数据与配置完好）。",
      rolled_back_at: Date.now(),
      manual_download_url: manualUrl,
    });
    root.render(<UpdateBanner />);
  });

  const banner = container.querySelector(".update-rollback-banner");
  expect(banner).toBeTruthy();
  expect(banner?.textContent).toContain("更新失败，已自动回滚至上一版本 v0.2.46");
  expect(banner?.textContent).toContain("目标版本 v0.2.47");

  const manualBtn = [...banner!.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("手动下载安装包"),
  )!;
  await act(async () => manualBtn.click());
  expect(openUrl).toHaveBeenCalledWith(manualUrl);

  const ackBtn = [...banner!.querySelectorAll("button")].find((b) =>
    b.textContent?.trim() === "知道了",
  )!;
  await act(async () => ackBtn.click());
  expect(api.updateRollbackAck).toHaveBeenCalledTimes(1);
  expect(container.querySelector(".update-rollback-banner")).toBeNull();
});
