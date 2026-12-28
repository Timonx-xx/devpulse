// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { openUrl } from "@tauri-apps/plugin-opener";
import { About, BEGINNER_MANUAL_URL } from "../src/pages/SettingsPage";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(() => Promise.resolve()) }));
vi.mock("../src/api", () => ({
  api: {
    appInfo: vi.fn(() =>
      Promise.resolve({
        version: "0.2.120",
        build_tag: "v0.2.120",
        build_commit: "abc1234",
        data_dir: "/workspace/.devpulse-data",
        device_id: "dev-demo",
      }),
    ),
    updateCheck: vi.fn(() => Promise.resolve(null)),
    updateConfig: vi.fn(() =>
      Promise.resolve({
        repo: "Timonx-xx/devpulse",
        include_prerelease: false,
        auto_check_enabled: true,
        auto_check_interval_hours: 6,
      }),
    ),
    updateSaveConfig: vi.fn(),
    updateDownloadInstall: vi.fn(),
    updateRunningTasks: vi.fn(() => Promise.resolve([])),
    updateBusyResolve: vi.fn(() => Promise.resolve()),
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
  vi.clearAllMocks();
});

test("设置 → 关于页提供一键打开新手入门手册按钮，点击调用系统浏览器打开在线手册", async () => {
  await act(async () => {
    root.render(<About onOpenStorage={vi.fn()} />);
    await Promise.resolve();
  });

  expect(container.textContent).toContain("使用帮助");
  expect(container.textContent).toContain("新手图文入门手册");
  const btn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("打开新手入门手册"),
  );
  expect(btn).toBeTruthy();

  await act(async () => {
    btn!.click();
    await Promise.resolve();
  });

  expect(openUrl).toHaveBeenCalledTimes(1);
  expect(openUrl).toHaveBeenCalledWith(BEGINNER_MANUAL_URL);
  expect(BEGINNER_MANUAL_URL).toBe("https://timonx-xx.github.io/devpulse/");
});
