// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type HubProbeResult, type HubSpaceState, type Space } from "../src/api";
import { humanizePilotError } from "../src/pilot";
import { isProbableHubUrl, resolveSetupTokenMode, TeamPage } from "../src/pages/TeamPage";
import { actions } from "../src/store";

let el: HTMLDivElement;
let root: Root;

const makeProbe = (overrides: Partial<HubProbeResult> = {}): HubProbeResult => ({
  url: "https://hub.example.com",
  latency_ms: 12,
  version: "0.2.0",
  schema: 8,
  commit: "abc1234",
  features: ["pairing_v1", "owner", "hub_migration"],
  has_migration_feature: true,
  protocol_ok: true,
  protocol_error: null,
  initialized: false,
  closed: false,
  team_id: "team-1",
  team_name: "默认团队",
  migration_status: "active",
  migrated_to: null,
  team_id_status: "unverified",
  can_import: true,
  can_switch_to: false,
  setup_token_required: false,
  ...overrides,
});

const createdSpace: HubSpaceState = {
  space_id: "sp_new",
  team_id: "team-1",
  name: "核心研发组",
  url: "https://hub.example.com",
  connected: true,
  require_commit_hook: false,
  user: { id: "u1", username: "admin", display_name: "管理员", role: "admin" },
};

const setInput = (input: HTMLInputElement, value: string) =>
  act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event("input", { bubbles: true }));
  });

const findBtn = (text: string) =>
  [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes(text));

const openDeployTab = async () => {
  const btn = findBtn("自己部署中心");
  expect(btn).toBeTruthy();
  await act(async () => btn!.click());
};

const findInputByLabel = (re: RegExp) =>
  [...el.querySelectorAll<HTMLInputElement>("input")].find((i) =>
    re.test(`${i.closest("label")?.textContent ?? ""} ${i.getAttribute("aria-label") ?? ""}`),
  );

beforeEach(async () => {
  localStorage.clear();
  vi.spyOn(api, "listSpaces").mockResolvedValue([{ id: "me", name: "个人空间", kind: "local" } as Space]);
  vi.spyOn(api, "hubSpaces").mockResolvedValue([]);
  vi.spyOn(api, "listProjects").mockResolvedValue([]);
  vi.spyOn(api, "hubStreamStatus").mockResolvedValue([]);
  await actions.refreshSpaces();
  actions.selectSpace("me", { kind: "team", connect: true });
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
  await act(async () => root.render(<TeamPage connectMode />));
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});

test("resolveSetupTokenMode 与 isProbableHubUrl 覆盖新旧 Hub 与各种边界状态", () => {
  expect(isProbableHubUrl("http://")).toBe(false);
  expect(isProbableHubUrl("not-a-url")).toBe(false);
  expect(isProbableHubUrl("http://192.168.1.10:7878")).toBe(true);
  expect(isProbableHubUrl("https://hub.example.com/")).toBe(true);

  expect(resolveSetupTokenMode(null)).toBe("hidden");
  expect(resolveSetupTokenMode(makeProbe({ setup_token_required: false }))).toBe("hidden");
  expect(resolveSetupTokenMode(makeProbe({ setup_token_required: true }))).toBe("required");
  expect(resolveSetupTokenMode(makeProbe({ setup_token_required: null }))).toBe("legacy_optional");
  expect(resolveSetupTokenMode(makeProbe({ setup_token_required: undefined }))).toBe("legacy_optional");
  expect(resolveSetupTokenMode(makeProbe({ initialized: true, setup_token_required: true }))).toBe("hidden");
  expect(resolveSetupTokenMode(makeProbe({ closed: true, setup_token_required: true }))).toBe("hidden");
});

test("服务器未设置初始化口令时，创建团队表单完全隐藏该字段且直接提交成功", async () => {
  const probeMock = vi.spyOn(api, "hubProbe").mockResolvedValue(makeProbe({ setup_token_required: false }));
  const authMock = vi.spyOn(api, "hubAuth").mockResolvedValue(createdSpace);

  await openDeployTab();
  // 尚未填地址前不渲染初始化口令字段
  expect(el.querySelector('input[aria-label="初始化口令"]')).toBeNull();
  expect(el.textContent).not.toContain("初始化口令");

  await setInput(findInputByLabel(/团队中心地址/)!, "https://hub.example.com");
  await act(async () => findBtn("检查状态")!.click());
  expect(probeMock).toHaveBeenCalledWith("https://hub.example.com", null);

  // 明确返回 setup_token_required=false 后仍完全隐藏不占位
  expect(el.querySelector('input[aria-label="初始化口令"]')).toBeNull();
  expect(el.textContent).not.toContain("初始化口令");

  await setInput(findInputByLabel(/管理员用户名/)!, "admin");
  await act(async () => findBtn("创建团队并连接")!.click());

  expect(authMock).toHaveBeenCalledWith(
    "https://hub.example.com",
    "setup",
    expect.objectContaining({
      username: "admin",
      personal: false,
      setup_token: undefined,
    }),
  );
});

test("服务器要求初始化口令时显示必填字段，留空拦截并人话提示，填写后成功提交", async () => {
  vi.spyOn(api, "hubProbe").mockResolvedValue(makeProbe({ setup_token_required: true }));
  const authMock = vi.spyOn(api, "hubAuth").mockResolvedValue(createdSpace);

  await openDeployTab();
  await setInput(findInputByLabel(/团队中心地址/)!, "https://hub.example.com");
  await act(async () => findBtn("检查状态")!.click());

  const tokenInput = el.querySelector<HTMLInputElement>('input[aria-label="初始化口令"]');
  expect(tokenInput).not.toBeNull();
  expect(tokenInput!.required).toBe(true);
  expect(el.textContent).toContain("必填");

  // 填完账号密码但口令留空 -> 拦截提交并显示行内与人话错误
  await setInput(findInputByLabel(/管理员用户名/)!, "admin");
  await act(async () => findBtn("创建团队并连接")!.click());

  expect(authMock).not.toHaveBeenCalled();
  expect(el.querySelector(".team-field-err")?.textContent).toContain("请填写初始化口令");
  expect(el.textContent).toContain("该团队中心要求填写初始化口令");

  // 填入口令后清除行内报错并顺利提交
  await setInput(tokenInput!, "super-secret-token-2026");
  expect(el.querySelector(".team-field-err")).toBeNull();
  await act(async () => findBtn("创建团队并连接")!.click());

  expect(authMock).toHaveBeenCalledWith(
    "https://hub.example.com",
    "setup",
    expect.objectContaining({
      username: "admin",
      setup_token: "super-secret-token-2026",
    }),
  );
});

test("未等自动探测完成就提交且服务器要求口令时，先探测并展开必填字段拦截提交", async () => {
  const probeMock = vi.spyOn(api, "hubProbe").mockResolvedValue(makeProbe({ setup_token_required: true }));
  const authMock = vi.spyOn(api, "hubAuth").mockResolvedValue(createdSpace);

  await openDeployTab();
  await setInput(findInputByLabel(/团队中心地址/)!, "https://hub-fast.example.com");
  await setInput(findInputByLabel(/管理员用户名/)!, "admin");
  await act(async () => findBtn("创建团队并连接")!.click());

  expect(probeMock).toHaveBeenCalledWith("https://hub-fast.example.com", null);
  expect(authMock).not.toHaveBeenCalled();
  expect(el.querySelector('input[aria-label="初始化口令"]')).not.toBeNull();
  expect(el.textContent).toContain("该团队中心要求填写初始化口令");
});

test("服务端返回初始化口令错误时，显示人话错误提示且不误报 Agent 未登录", async () => {
  vi.spyOn(api, "hubProbe").mockResolvedValue(makeProbe({ setup_token_required: true }));
  vi.spyOn(api, "hubAuth").mockRejectedValue(new Error("HTTP 403: 初始化口令无效"));

  await openDeployTab();
  await setInput(findInputByLabel(/团队中心地址/)!, "https://hub.example.com");
  await act(async () => findBtn("检查状态")!.click());
  await setInput(el.querySelector<HTMLInputElement>('input[aria-label="初始化口令"]')!, "wrong-token");
  await setInput(findInputByLabel(/管理员用户名/)!, "admin");
  await act(async () => findBtn("创建团队并连接")!.click());

  expect(el.textContent).toContain("初始化口令不正确");
  expect(el.textContent).toContain("DEVPULSE_HUB_SETUP_TOKEN");
  expect(el.textContent).not.toContain("还没有完成登录");
});

test("兼容旧版 Hub（无 setup_token_required 标记）：按旧行为显示选填框并注明兼容，留空可提交", async () => {
  vi.spyOn(api, "hubProbe").mockResolvedValue(makeProbe({ setup_token_required: null }));
  const authMock = vi.spyOn(api, "hubAuth").mockResolvedValue(createdSpace);

  await openDeployTab();
  await setInput(findInputByLabel(/团队中心地址/)!, "https://legacy-hub.example.com");
  await act(async () => findBtn("检查状态")!.click());

  const tokenInput = el.querySelector<HTMLInputElement>('input[aria-label="初始化口令"]');
  expect(tokenInput).not.toBeNull();
  expect(tokenInput!.required).toBe(false);
  expect(el.textContent).toContain("旧版中心兼容");

  await setInput(findInputByLabel(/管理员用户名/)!, "admin");
  await act(async () => findBtn("创建团队并连接")!.click());

  expect(authMock).toHaveBeenCalledWith(
    "https://legacy-hub.example.com",
    "setup",
    expect.objectContaining({
      username: "admin",
      setup_token: "",
    }),
  );
});

test("从需要口令的地址切换到无需口令的地址后，字段重新隐藏且不携带旧口令", async () => {
  const probeMock = vi.spyOn(api, "hubProbe");
  const authMock = vi.spyOn(api, "hubAuth").mockResolvedValue(createdSpace);

  await openDeployTab();
  probeMock.mockResolvedValueOnce(makeProbe({ url: "https://a.example.com", setup_token_required: true }));
  await setInput(findInputByLabel(/团队中心地址/)!, "https://a.example.com");
  await act(async () => findBtn("检查状态")!.click());
  await setInput(el.querySelector<HTMLInputElement>('input[aria-label="初始化口令"]')!, "old-secret");

  probeMock.mockResolvedValueOnce(makeProbe({ url: "https://b.example.com", setup_token_required: false }));
  await setInput(findInputByLabel(/团队中心地址/)!, "https://b.example.com");
  await act(async () => findBtn("检查状态")!.click());

  expect(el.querySelector('input[aria-label="初始化口令"]')).toBeNull();
  await setInput(findInputByLabel(/管理员用户名/)!, "admin");
  await act(async () => findBtn("创建团队并连接")!.click());

  expect(authMock).toHaveBeenCalledWith(
    "https://b.example.com",
    "setup",
    expect.objectContaining({ setup_token: undefined }),
  );
});

test("humanizePilotError 准确翻译初始化口令缺失、错误与已初始化提示", () => {
  const missing = humanizePilotError("服务器已设置初始化口令，请填写初始化口令后再试", "team");
  expect(missing.category).toBe("setup_token_required");
  expect(missing.title).toContain("要求填写初始化口令");

  const wrong = humanizePilotError("HTTP 403: 初始化口令无效", "team");
  expect(wrong.category).toBe("setup_token_invalid");
  expect(wrong.title).toContain("初始化口令不正确");

  const inited = humanizePilotError("团队中心已初始化，请登录或使用邀请码加入", "team");
  expect(inited.category).toBe("team_already_initialized");
  expect(inited.title).toContain("已经初始化过了");
});

test("一键部署只接受域名，自动填写 HTTPS 并拒绝 shell 注入", async () => {
  await openDeployTab();
  const domain = findInputByLabel(/Hub 域名/)!;
  for (const raw of ["x.com;id", "x.com\u0024(user)", "-x.com", "a..com", "x.com:80", "https://x.com", "127.0.0.1"]) {
    await setInput(domain, raw);
    expect(findBtn("复制命令")!.disabled).toBe(true);
  }
  await setInput(domain, "Hub.Example.com");
  expect(el.querySelector(".team-cmd code")!.textContent).toContain("bash install-hub.sh hub.example.com");
  expect(findInputByLabel(/团队中心地址/)!.value).toBe("https://hub.example.com");
  expect(el.textContent).toContain("同步唤醒配置");
});

test("个人 Hub 初始化不提交登录密码", async () => {
  vi.spyOn(api, "hubProbe").mockResolvedValue(makeProbe({ schema: 17 }));
  const auth = vi.spyOn(api, "hubAuth").mockResolvedValue(createdSpace);
  await openDeployTab();
  await setInput(findInputByLabel(/团队中心地址/)!, "https://hub.example.com");
  await act(async () => findBtn("检查状态")!.click());
  await act(async () => findInputByLabel(/个人 Hub/)!.click());
  await setInput(findInputByLabel(/管理员用户名/)!, "owner");
  await act(async () => findBtn("创建个人 Hub 并连接")!.click());
  expect(auth.mock.calls[0][2]).toMatchObject({ personal: true, username: "owner" });
  expect(auth.mock.calls[0][2]).not.toHaveProperty("password");
});
