// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn() }));

import {
  countExpertOn,
  DEFAULT_EXPERT_FLAGS,
  EXPERT_FLAG_META,
  getExpertFlags,
  isAllExpertOn,
  isAnyExpertOn,
  setAllExpertFlags,
  setExpertFlag,
} from "../src/expertMode";
import { SettingsPage } from "../src/pages/SettingsPage";
import { LinkMap } from "../src/overview/LinkMap";
import { api } from "../src/api";

let el: HTMLDivElement;
let root: Root;

beforeEach(() => {
  localStorage.clear();
  setAllExpertFlags(false);
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});

test("专家模式默认全关，每项独立开关互不干扰，总开关支持一键全开与一键全关", () => {
  expect(getExpertFlags()).toEqual(DEFAULT_EXPERT_FLAGS);
  expect(isAnyExpertOn(getExpertFlags())).toBe(false);
  expect(isAllExpertOn(getExpertFlags())).toBe(false);
  expect(countExpertOn(getExpertFlags())).toBe(0);

  // 单独开启 tokenBill，不影响其余四项
  setExpertFlag("tokenBill", true);
  expect(getExpertFlags()).toEqual({
    tokenBill: true,
    injectionDetails: false,
    ruleConflicts: false,
    acpTimeout: false,
    multiDeviceSync: false,
  });
  expect(isAnyExpertOn(getExpertFlags())).toBe(true);
  expect(isAllExpertOn(getExpertFlags())).toBe(false);
  expect(countExpertOn(getExpertFlags())).toBe(1);

  // 单独开启 acpTimeout
  setExpertFlag("acpTimeout", true);
  expect(countExpertOn(getExpertFlags())).toBe(2);

  // 总开关一键全开
  setAllExpertFlags(true);
  expect(isAllExpertOn(getExpertFlags())).toBe(true);
  expect(countExpertOn(getExpertFlags())).toBe(EXPERT_FLAG_META.length);

  // 总开关一键全关
  setAllExpertFlags(false);
  expect(getExpertFlags()).toEqual(DEFAULT_EXPERT_FLAGS);
  expect(countExpertOn(getExpertFlags())).toBe(0);
});

test("设置页外观与常规提供总开关与 5 个独立子开关，多设备同步默认不露出并支持部分开启时一键全部关闭", async () => {
  vi.spyOn(api, "getSettings").mockResolvedValue({
    default_agent: "codex",
    auto_archive_enabled: true,
    auto_archive_days: 7,
  } as never);
  vi.spyOn(api, "syncStatus").mockResolvedValue({ enabled: false, conflicts: [] } as never);
  vi.spyOn(api, "getCloseBehavior").mockResolvedValue("ask");
  vi.spyOn(api, "desktopCapabilities").mockResolvedValue({
    os: "macos",
    tray_ready: true,
    dpi_awareness: "HiDPI",
    scale_factor: 2,
    autostart: { enabled: false, supported: true, start_minimized: true, mechanism: "LaunchAgent" },
    notifications_enabled: true,
  } as never);
  vi.spyOn(api, "autoArchivePreview").mockResolvedValue({
    enabled: true,
    days: 7,
    ready: [],
    upcoming: [],
  } as never);

  await act(async () => {
    root.render(<SettingsPage initial="sync" />);
  });

  const master = el.querySelector<HTMLInputElement>('input[aria-label="专家模式总开关"]')!;
  const subToken = el.querySelector<HTMLInputElement>('input[aria-label="Token 用量账单"]')!;
  const subInjection = el.querySelector<HTMLInputElement>('input[aria-label="知识注入细目与任务类型"]')!;
  const subConflicts = el.querySelector<HTMLInputElement>('input[aria-label="规则冲突裁决明细"]')!;
  const subAcp = el.querySelector<HTMLInputElement>('input[aria-label="ACP 启动与超时参数"]')!;
  const subSync = el.querySelector<HTMLInputElement>('input[aria-label="多设备同步（实验性）"]')!;

  // 默认全部关闭，且设置侧栏不露出「多设备同步」
  expect(master.checked).toBe(false);
  expect(subToken.checked).toBe(false);
  expect(subInjection.checked).toBe(false);
  expect(subConflicts.checked).toBe(false);
  expect(subAcp.checked).toBe(false);
  expect(subSync.checked).toBe(false);
  expect(el.textContent).toContain("默认全关（0/5 项）");
  expect([...el.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent)).not.toContain("多设备同步");

  // 单独打开「Token 用量账单」
  await act(async () => {
    subToken.click();
  });
  expect(getExpertFlags().tokenBill).toBe(true);
  expect(getExpertFlags().injectionDetails).toBe(false);
  expect(master.checked).toBe(false);
  expect(el.textContent).toContain("已开启 1/5 项");
  expect([...el.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent)).not.toContain("多设备同步");

  // 单独打开「多设备同步（实验性）」后设置侧栏才露出入口
  await act(async () => {
    subSync.click();
  });
  expect(getExpertFlags().multiDeviceSync).toBe(true);
  expect(el.querySelector(".set-nav .sel")?.textContent).toBe("外观与常规");
  expect([...el.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent)).toContain("多设备同步");

  // 部分开启时出现「全部关闭」按钮，点击一键全关
  const closeAllBtn = [...el.querySelectorAll("button")].find((b) => b.textContent === "全部关闭")!;
  expect(closeAllBtn).toBeTruthy();
  await act(async () => {
    closeAllBtn.click();
  });
  expect(countExpertOn(getExpertFlags())).toBe(0);
  expect([...el.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent)).not.toContain("多设备同步");

  // 点击总开关一键全开
  await act(async () => {
    master.click();
  });
  expect(isAllExpertOn(getExpertFlags())).toBe(true);
  expect(subToken.checked).toBe(true);
  expect(subInjection.checked).toBe(true);
  expect(subConflicts.checked).toBe(true);
  expect(subAcp.checked).toBe(true);
  expect(subSync.checked).toBe(true);
  expect(el.textContent).toContain("已全部开启（5/5 项）");
  expect([...el.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent)).toContain("多设备同步");

  // 再次点击总开关一键全关
  await act(async () => {
    master.click();
  });
  expect(countExpertOn(getExpertFlags())).toBe(0);
  expect(subToken.checked).toBe(false);
  expect(subAcp.checked).toBe(false);
  expect(subSync.checked).toBe(false);
  expect([...el.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent)).not.toContain("多设备同步");
});

test("概览链路图默认不露出多设备同步入口，仅在开启对应专家开关后显示", async () => {
  await act(async () => {
    root.render(
      <LinkMap
        tasks={[]}
        briefs={{}}
        projects={[]}
        me="我"
        devices={{}}
        localId="dev-1"
        hub={null}
        sync={null}
        engines={["codex"]}
        model="gpt-5.4"
        pick={null}
        onPick={() => {}}
        onAddProject={() => {}}
      />,
    );
  });
  expect(el.textContent).not.toContain("同步设置");
  expect(el.textContent).not.toContain("查看同步");

  await act(async () => {
    setExpertFlag("multiDeviceSync", true);
  });
  expect(el.textContent).toContain("同步设置");
});
