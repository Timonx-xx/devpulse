// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type HubProbeResult, type HubSpaceState, type Space } from "../src/api";
import { ModalHost } from "../src/components/Modals";
import { SettingsPage } from "../src/pages/SettingsPage";
import { actions, getState } from "../src/store";

const hubOf = (id: string, name: string, opts: { personal?: boolean; connected?: boolean; url?: string } = {}): HubSpaceState => ({
  space_id: id,
  team_id: `t-${id}`,
  name,
  url: opts.url ?? `https://${id}.example`,
  connected: opts.connected ?? true,
  require_commit_hook: false,
  personal: opts.personal ?? false,
  user: { id: "u1", username: "timonx", display_name: "Timonx", role: "admin" },
});

const probeOf = (overrides: Partial<HubProbeResult> = {}): HubProbeResult => ({
  url: "https://hub.example.com",
  latency_ms: 15,
  version: "0.2.183",
  schema: 17,
  commit: "abc1234",
  features: ["pairing_v1", "owner", "hub_migration"],
  has_migration_feature: true,
  protocol_ok: true,
  protocol_error: null,
  initialized: true,
  closed: false,
  personal: false,
  team_id: "t-new",
  team_name: "测试中心",
  migration_status: "active",
  migrated_to: null,
  team_id_status: "unverified",
  can_import: false,
  can_switch_to: true,
  setup_token_required: false,
  ...overrides,
});

const spaceOf = (id: string, name: string, kind: "local" | "team") => ({ id, name, kind }) as Space;

let hubs: HubSpaceState[];
let el: HTMLDivElement;
let root: Root;

const findBtn = (text: string) =>
  [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes(text));
const click = (text: string) =>
  act(async () => {
    const b = findBtn(text);
    if (!b) throw new Error(`找不到按钮：${text}`);
    b.click();
  });
const setInput = (input: HTMLInputElement, value: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });

async function mountSettings(initial?: string) {
  await actions.refreshSpaces();
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
  await act(async () => {
    root.render(
      <>
        <SettingsPage initial={initial} />
        <ModalHost />
      </>,
    );
  });
}

beforeEach(() => {
  localStorage.clear();
  hubs = [];
  vi.spyOn(api, "getSettings").mockResolvedValue({
    mode: "supervised",
    default_agent: "codex",
    model: null,
    effort: null,
  } as Awaited<ReturnType<typeof api.getSettings>>);
  vi.spyOn(api, "autoArchivePreview").mockResolvedValue({
    ready: [],
    upcoming: [],
  } as unknown as Awaited<ReturnType<typeof api.autoArchivePreview>>);
  vi.spyOn(api, "syncStatus").mockResolvedValue({
    enabled: false,
    target: null,
    device_name: "mac",
    share_task_titles: false,
    last_ok_at: null,
    last_error: null,
    conflicts: [],
    devices: {},
  } as unknown as Awaited<ReturnType<typeof api.syncStatus>>);
  vi.spyOn(api, "listSpaces").mockImplementation(async () => [
    spaceOf("me", "个人空间", "local"),
    ...hubs.map((h) => spaceOf(h.space_id, h.name, "team")),
  ]);
  vi.spyOn(api, "hubSpaces").mockImplementation(async () => hubs);
  vi.spyOn(api, "listProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubSyncProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubStreamStatus").mockResolvedValue([]);
  vi.spyOn(api, "hub").mockResolvedValue({});
});

afterEach(async () => {
  if (root) await act(async () => root.unmount());
  el?.remove();
  vi.restoreAllMocks();
});

test("设置导航可见 Hub 入口，进入后直接展示个人/团队 Hub 入口并可填写地址探测", async () => {
  const probe = vi.spyOn(api, "hubProbe").mockResolvedValue(
    probeOf({ url: "https://my.hub.example", personal: true, team_name: "个人 Hub" }),
  );
  await mountSettings();

  const navBtn = [...el.querySelectorAll<HTMLButtonElement>(".set-nav .nav")].find(
    (b) => b.querySelector(".nav-l")?.textContent === "Hub",
  );
  expect(navBtn).toBeTruthy();
  await act(async () => navBtn!.click());

  expect(el.querySelector(".set-form h2")?.textContent).toBe("Hub");
  expect(el.querySelector('[data-testid="hub-kind-personal"]')).toBeTruthy();
  expect(el.querySelector('[data-testid="hub-kind-team"]')).toBeTruthy();

  const urlInput = el.querySelector<HTMLInputElement>('[data-testid="hub-url-input"]')!;
  expect(urlInput).toBeTruthy();
  expect(el.querySelector('input[type="password"]')).toBeNull();

  await setInput(urlInput, "https://my.hub.example");
  await click("检测连接");
  expect(probe).toHaveBeenCalledWith("https://my.hub.example", null);
  expect(el.textContent).toContain("已就绪 · 个人 Hub");
});

test("支持个人 Hub 免密初始化与团队 Hub 免密配对/邀请码加入，多 Hub 同时共存", async () => {
  vi.spyOn(api, "hubProbe").mockImplementation(async (u) => {
    if (u.includes("personal")) {
      return probeOf({ url: u, initialized: false, personal: false, setup_token_required: false });
    }
    return probeOf({ url: u, initialized: true, personal: false, team_name: "研发中心" });
  });
  const auth = vi.spyOn(api, "hubAuth").mockImplementation(async (u, kind, body) => {
    if (kind === "setup") {
      const next = hubOf("p1", String(body.team_name || "个人 Hub"), { personal: Boolean(body.personal), url: u });
      hubs = [...hubs, next];
      return next;
    }
    if (kind === "register") {
      const next = hubOf("t1", "研发一组", { personal: false, url: u });
      hubs = [...hubs, next];
      return next;
    }
    const next = hubOf("t2", "专项二组", { personal: false, url: u });
    hubs = [...hubs, next];
    return next;
  });

  await mountSettings("hub");

  // 1. 个人 Hub 免密初始化
  await click("首次初始化");
  const urlInput = () => el.querySelector<HTMLInputElement>('[data-testid="hub-url-input"]')!;
  await setInput(urlInput(), "https://personal.example");
  const userInput = () => el.querySelector<HTMLInputElement>('input[aria-label="用户名"]')!;
  await setInput(userInput(), "timonx");
  expect(el.querySelector('input[type="password"]')).toBeNull();
  await click("创建个人 Hub 并连接");
  expect(auth).toHaveBeenCalledWith(
    "https://personal.example",
    "setup",
    expect.objectContaining({ username: "timonx", personal: true, team_name: "个人 Hub" }),
  );

  // 2. 切到团队 Hub → 邀请码免密加入（保留原个人 Hub）
  await act(async () => el.querySelector<HTMLButtonElement>('[data-testid="hub-kind-team"]')!.click());
  await click("邀请码加入（免密）");
  expect(el.querySelector('input[type="password"]')).toBeNull();
  await setInput(urlInput(), "https://team1.example");
  await setInput(el.querySelector<HTMLInputElement>('input[aria-label="邀请码"]')!, "INV-TEAM-1");
  await setInput(el.querySelector<HTMLInputElement>('input[aria-label="用户名"]')!, "timonx");
  await click("免密加入团队");
  expect(auth).toHaveBeenCalledWith(
    "https://team1.example",
    "register",
    expect.objectContaining({ invite_code: "INV-TEAM-1", username: "timonx" }),
  );

  // 3. 团队 Hub → 免密设备配对连接第三个 Hub
  await click("设备配对（免密）");
  await setInput(urlInput(), "https://team2.example");
  await setInput(el.querySelector<HTMLInputElement>('[data-testid="hub-pair-code-input"]')!, "abcd-1234-efab-5678");
  await click("配对并连接");
  expect(auth).toHaveBeenCalledWith("https://team2.example", "pair", { code: "abcd1234efab5678" });

  // 确认三个 Hub 共存且类型徽标清晰区分
  expect(getState().hubSpaces.map((h) => h.space_id)).toEqual(["p1", "t1", "t2"]);
  const pItem = el.querySelector('[data-testid="hub-item-p1"]')!;
  const tItem = el.querySelector('[data-testid="hub-item-t1"]')!;
  expect(pItem.textContent).toContain("个人 Hub");
  expect(tItem.textContent).toContain("团队 Hub");
});

test("可在设置页原地为指定 Hub 生成/作废配对码（不落本地存储）并单独断开单个 Hub", async () => {
  hubs = [
    hubOf("p1", "我的个人 Hub", { personal: true, url: "https://me.example" }),
    hubOf("t1", "研发团队 Hub", { personal: false, url: "https://team.example" }),
  ];
  const hubReq = vi.spyOn(api, "hub").mockImplementation(async (method, path, _body, sid) => {
    if (method === "GET" && path === "/api/auth/sessions") {
      return { personal: sid === "p1", devices: [{ id: "d1", device: "MacMini", current: true, created_at: Date.now(), last_seen: Date.now() }] };
    }
    if (method === "POST" && path === "/api/pairing") {
      return { code: "1111-2222-3333-4444", expires_at: Date.now() + 300_000 };
    }
    return { ok: true };
  });
  const logout = vi.spyOn(api, "hubLogout").mockImplementation(async (sid) => {
    hubs = hubs.map((h) => (h.space_id === sid ? { ...h, connected: false } : h));
  });

  await mountSettings("hubs");

  const pRow = el.querySelector<HTMLElement>('[data-testid="hub-item-p1"]')!;
  await act(async () => {
    [...pRow.querySelectorAll("button")].find((b) => b.textContent === "设备配对")!.click();
  });
  await click("生成配对码");
  expect(hubReq).toHaveBeenCalledWith("POST", "/api/pairing", undefined, "p1");
  expect(pRow.textContent).toContain("1111-2222-3333-4444");
  expect(JSON.stringify(localStorage)).not.toContain("1111-2222-3333-4444");

  await click("作废未用配对码");
  expect(hubReq).toHaveBeenCalledWith("DELETE", "/api/pairing", undefined, "p1");
  expect(pRow.textContent).not.toContain("1111-2222-3333-4444");

  // 断开个人 Hub，团队 Hub 仍保持连接
  await act(async () => {
    [...pRow.querySelectorAll("button")].find((b) => b.textContent === "断开")!.click();
  });
  await act(async () => {
    [...document.querySelectorAll<HTMLButtonElement>(".scrim button")].at(-1)!.click();
  });
  expect(logout).toHaveBeenCalledWith("p1", false);
  expect(getState().hubSpaces.find((h) => h.space_id === "p1")?.connected).toBe(false);
  expect(getState().hubSpaces.find((h) => h.space_id === "t1")?.connected).toBe(true);
});

test("多设备同步入口已隐藏（不展示于设置导航，直达 pane=sync 回落默认页），Hub 入口常驻可见", async () => {
  await mountSettings("sync");

  const labels = [...el.querySelectorAll(".set-nav .nav-l")].map((n) => n.textContent);
  expect(labels).toContain("Hub");
  expect(labels).not.toContain("多设备同步");
  expect(el.querySelector(".set-form h2")?.textContent).not.toBe("多设备同步");
});
