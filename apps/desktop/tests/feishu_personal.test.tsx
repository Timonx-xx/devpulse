// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const { state } = vi.hoisted(() => ({ state: { hubSpaces: [] as any[], active: null as any } }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}) }));
vi.mock("../src/components/Modals", () => ({ confirmDialog: vi.fn(async () => true) }));
vi.mock("../src/store", () => ({
  actions: { go: vi.fn() },
  activeTeamOf: (s: any) => s.active,
  toast: vi.fn(),
  toastError: vi.fn(),
  useStore: (f: (s: any) => unknown) => f(state),
}));
vi.mock("../src/pages/TeamFeishuSection", () => ({ TeamFeishuSection: ({ spaceId }: { spaceId: string }) => <div data-testid="team-stub">{spaceId}</div> }));
vi.mock("../src/api", () => ({
  api: {
    feishuAppLink: vi.fn(), feishuBotConfig: vi.fn(), feishuListBindings: vi.fn(async () => []), listProjects: vi.fn(async () => []),
    feishuBotDiagnostics: vi.fn(), feishuBotVerifyStatus: vi.fn(), feishuBotVerifySend: vi.fn(), feishuBotSaveConfig: vi.fn(),
    feishuBotPairingCode: vi.fn(), feishuBotReconnect: vi.fn(), feishuBotQrBegin: vi.fn(), feishuBotQrPoll: vi.fn(), feishuBotQrCancel: vi.fn(async () => {}),
    feishuDismissReuse: vi.fn(), feishuMergePreview: vi.fn(), feishuMergeApply: vi.fn(), feishuMergeRollback: vi.fn(),
    feishuConfig: vi.fn(async () => ({ app_id: "", has_app_secret: false, oauth_port: 17879, identity: null })),
  },
  errText: String,
  onHubEvent: vi.fn(async () => () => {}),
  timeAgo: () => "刚刚",
}));

import { api } from "../src/api";
import { actions } from "../src/store";
import { friendlyDoc, humanizeFeishuText } from "../src/feishuText";
import { FeishuSection } from "../src/pages/FeishuSection";

/** 设计文档 3.5 零黑话门禁。 */
const JARGON = /WebSocket|长连接|首帧|取令牌|tenant_access_token|open_id|OAuth|redirect_uri|重定向|20029|认领码|绑定码|Outbox|协作者|App ID|App Secret/i;

let container: HTMLDivElement;
let root: Root;
const text = () => container.textContent ?? "";
const q = (id: string) => container.querySelector(`[data-testid="${id}"]`);
const button = (t: string) => [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(t));
const click = async (t: string) => { await act(async () => button(t)!.click()); await tick(0); };
const tick = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));

const link = (state = "single", over = {}) => ({ state, doc_app_tail: null, can_rollback: false, reuse_dismissed: false, ...over });
const cfg = (over = {}, status = {}) => ({
  enabled: true, app_id: "cli_1", has_app_secret: true, brand: "feishu", owner_open_id: "ou_1", owner_name: "张三",
  default_project_id: null, allow_others: false, storage_backend: "", pairing: null,
  manual_guide: { scopes_import_json: {}, events: [], callbacks: [] },
  status: {
    state: "connected", reason: null, brand: "feishu", bot_open_id: "ou_b", bot_name: "小助手", connected_at: 1,
    last_event_at: null, events_received: 0, reconnects: 0, ...status,
  },
  ...over,
});
const fresh = () => cfg({ app_id: "", has_app_secret: false, owner_open_id: null, owner_name: null, enabled: false }, { state: "disconnected", bot_name: null });

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  state.hubSpaces = [];
  state.active = null;
  container = document.body.appendChild(document.createElement("div"));
  root = createRoot(container);
  vi.mocked(api.feishuListBindings).mockResolvedValue([]);
  vi.mocked(api.feishuBotVerifyStatus).mockResolvedValue({ status: "idle" } as never);
  vi.mocked(api.feishuBotDiagnostics).mockResolvedValue({
    checked_at: 1, brand: "feishu", app_id: "cli_1", bot_name: "小助手", overall_ok: true, chats: [], docs: [],
    checks: [
      { id: "credentials", title: "应用凭证有效", status: "ok", summary: "已成功换取飞书 tenant_access_token", fix_steps: [] },
      { id: "scope_chats", title: "可用范围与群聊可达性", status: "warn", summary: "尚未被拉进任何飞书群", fix_steps: ["扩大可用范围"] },
    ],
  } as never);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
  vi.useRealTimers();
});
const render = async (c: object, l: object = link()) => {
  vi.mocked(api.feishuBotConfig).mockResolvedValue(c as never);
  vi.mocked(api.feishuAppLink).mockResolvedValue(l as never);
  await act(async () => root.render(<FeishuSection />));
  await tick(0);
  await tick(0);
};

test("第一次打开先选怎么用，两个出口各一次点击", async () => {
  await render(fresh(), link("none"));
  expect(q("feishu-gate")).not.toBeNull();
  expect(text()).not.toMatch(JARGON);
  await click("去连接团队");
  expect(actions.go).toHaveBeenCalledWith({ kind: "team", connect: true });
  await click("开始个人绑定");
  expect(q("feishu-gate")).toBeNull();
  expect(q("fw-step-scan")).not.toBeNull();
});

test("有团队时页顶可在团队与个人间切换，默认进当前团队", async () => {
  state.hubSpaces = [{ space_id: "sp_1", name: "研发组", connected: true }];
  state.active = state.hubSpaces[0];
  await render(fresh(), link("none"));
  expect(q("team-stub")?.textContent).toBe("sp_1");
  expect(q("feishu-gate")).toBeNull();
  await click("个人独立飞书");
  expect(q("team-stub")).toBeNull();
  expect(q("fw-step-scan")).not.toBeNull();
  await click("团队飞书 · 研发组");
  expect(q("team-stub")).not.toBeNull();
});

test("S0 新用户：全程 2 步，扫码接通亮绿 0.8 秒后自动进入第 2 步，确认后到完成页再到总览", async () => {
  await render(fresh(), link("none"));
  await click("开始个人绑定");
  expect(container.querySelectorAll(".fw-track li")).toHaveLength(2);
  expect(container.querySelectorAll(".fw-card")).toHaveLength(1);
  const whisper = container.querySelector(".fw-whisper");
  expect(whisper?.tagName).toBe("SPAN");
  expect(whisper?.textContent).toBe("点一下，用手机扫");
  const secretRow = container.querySelector(".feishu-secret-row");
  expect(secretRow?.querySelector('input.input[aria-label="机器人名称"]')).not.toBeNull();
  const brandSelect = secretRow?.querySelector('button.select[title="飞书平台"]');
  expect(brandSelect?.textContent).toContain("飞书（国内版）");
  expect(brandSelect?.querySelector(".select-c")).not.toBeNull();
  expect(text()).not.toMatch(JARGON);
  expect(text()).not.toContain("高级设置");

  vi.mocked(api.feishuBotQrBegin).mockResolvedValue({ session_id: "s1", qr_svg: "<svg/>", qr_url: "https://x", interval_secs: 2, expires_at: Date.now() + 300_000 } as never);
  vi.mocked(api.feishuBotQrPoll).mockResolvedValue({ status: "completed" } as never);
  await click("显示二维码");
  expect(text()).toContain("05:00 内有效");
  vi.mocked(api.feishuBotConfig).mockResolvedValue(cfg() as never);
  vi.mocked(api.feishuAppLink).mockResolvedValue(link() as never);
  await tick(2000);
  // 先停留展示绿色结果
  expect(q("fw-step-scan")?.textContent).toContain("已接通「小助手」 · 绑定：张三");
  expect(q("fw-step-confirm")).toBeNull();
  await tick(800);
  expect(q("fw-step-confirm")).not.toBeNull();
  expect(text()).not.toMatch(JARGON);
  // 没有让用户自己声明「已完成」的按钮
  expect([...container.querySelectorAll("button")].some((b) => /^我已|^已完成/.test(b.textContent ?? ""))).toBe(false);

  vi.mocked(api.feishuBotVerifyStatus).mockResolvedValue({ status: "confirmed", ping_id: "p" } as never);
  await tick(4000);
  await tick(800);
  expect(q("fw-finale")).not.toBeNull();
  await act(async () => [...q("fw-finale")!.querySelectorAll("button")].find((b) => b.textContent === "完成")!.click());
  await tick(0);
  expect(q("feishu-wizard")).toBeNull();
  expect(q("feishu-steady")).not.toBeNull();
});

test("25 秒没有进展时原位展开自助排查，不弹窗也不离开当前步骤", async () => {
  await render(fresh(), link("none"));
  await click("开始个人绑定");
  await tick(24_000);
  expect(q("fw-rescue")).toBeNull();
  await tick(1100);
  expect(q("fw-rescue")?.textContent).toContain("手机提示没有权限创建");
  expect(q("fw-step-scan")).not.toBeNull();
  expect(text()).not.toMatch(JARGON);
});

test("稍后再说后只剩一张「还差 1 步」卡，点击回到缺的那一步，重开窗口仍记得", async () => {
  await render(cfg({ owner_open_id: null, owner_name: null }), link("bot_only"));
  expect(q("fw-step-pair")).not.toBeNull();
  await click("稍后再说");
  expect(q("feishu-wizard")).toBeNull();
  expect(q("feishu-gap-card")?.textContent).toContain("发一句口令认出你的账号");
  await act(async () => root.unmount());
  root = createRoot(container);
  await render(cfg({ owner_open_id: null, owner_name: null }), link("bot_only"));
  expect(q("feishu-gap-card")).not.toBeNull();
  await click("继续完成");
  expect(q("fw-step-pair")).not.toBeNull();
});

test("S1 单应用已绑好：直接是健康总览和 3 行用法，没有向导、扫码框和专家项", async () => {
  await render(cfg());
  expect(q("feishu-steady")).not.toBeNull();
  expect(q("feishu-wizard")).toBeNull();
  expect(q("feishu-merge")).toBeNull();
  expect(q("feishu-reuse")).toBeNull();
  expect(container.querySelectorAll(".fs-tips li")).toHaveLength(3);
  expect(text()).toContain("单聊现已可用");
  expect(button("显示二维码")).toBeUndefined();
  expect(text()).not.toMatch(/飞书后台|可用范围/);
  expect(text()).not.toMatch(JARGON);
  expect(api.feishuBotDiagnostics).toHaveBeenCalledTimes(1);

  await click("想拉进飞书群");
  expect(button("打开飞书后台去开放并发布")).toBeTruthy();
  await click("展开高级设置");
  await click("重新扫码更换");
  expect(button("扫码创建并替换")).toBeTruthy();
  await click("取消更换");
  expect(q("feishu-steady")).not.toBeNull();
});

test("S2 只有聊天机器人（后端已自动共用到文档）：界面与单应用一致，不打扰", async () => {
  await render(cfg(), link("bot_only"));
  expect(q("feishu-steady")).not.toBeNull();
  expect(q("feishu-merge")).toBeNull();
  expect(q("feishu-reuse")).toBeNull();
});

test("S3 只有文档应用：先问是否复用；选暂不开启后不再提示，一键复用则直接进认账号那步", async () => {
  await render(fresh(), link("doc_only", { doc_app_tail: "9f2c" }));
  expect(q("feishu-reuse")?.textContent).toContain("尾号 9f2c");
  expect(button("显示二维码")).toBeUndefined();
  expect(api.feishuBotSaveConfig).not.toHaveBeenCalled();

  vi.mocked(api.feishuDismissReuse).mockResolvedValue(link("doc_only", { doc_app_tail: "9f2c", reuse_dismissed: true }) as never);
  await click("暂不开启消息派活");
  expect(q("feishu-reuse")).toBeNull();
  expect(text()).toContain("文档同步");

  await click("开启");
  const paired = cfg({ owner_open_id: null, owner_name: null, pairing: { code: "135790", expires_at: Date.now() + 600_000, command_hint: "绑定 135790" } });
  vi.mocked(api.feishuBotSaveConfig).mockResolvedValue(paired as never);
  vi.mocked(api.feishuBotConfig).mockResolvedValue(paired as never);
  vi.mocked(api.feishuAppLink).mockResolvedValue(link() as never);
  await click("一键复用，开启消息派活");
  expect(api.feishuBotSaveConfig).toHaveBeenCalledWith({ reuse_doc_app: true, enabled: true });
  await tick(800);
  expect(q("fw-step-pair")?.textContent).toContain("绑定 135790");
});

test("S4 聊天与文档是两个应用：默认各走各的；检查没全过不给合并，全过后才合并并可回退", async () => {
  const probe = (ok: boolean) => ({ ok, status: ok ? "ok" : "missing_collaborator", doc_type: "base", title: null, subtable_count: null, can_write: null, error_code: null, detail: null, fix_url: null });
  await render(cfg(), link("split", { doc_app_tail: "9f2c" }));
  expect(q("feishu-merge")?.textContent).toContain("可以不管");
  expect(api.feishuMergePreview).not.toHaveBeenCalled();
  expect(api.feishuMergeApply).not.toHaveBeenCalled();

  vi.mocked(api.feishuMergePreview).mockResolvedValueOnce([
    { binding_id: "b1", title: "缺陷表", url: "https://a.feishu.cn/base/x", probe: probe(false) },
    { binding_id: "b2", title: "需求", url: "https://a.feishu.cn/docx/y", probe: probe(true) },
  ] as never);
  await click("合并到当前聊天机器人");
  expect(q("feishu-merge")?.textContent).toContain("《缺陷表》还没加「小助手」");
  expect(button("合并到「小助手」")).toBeUndefined();

  vi.mocked(api.feishuMergePreview).mockResolvedValueOnce([{ binding_id: "b1", title: "缺陷表", url: "u", probe: probe(true) }] as never);
  await click("加好了，重新检查");
  expect(api.feishuMergeApply).not.toHaveBeenCalled();
  vi.mocked(api.feishuAppLink).mockResolvedValue(link("single", { can_rollback: true }) as never);
  await click("合并到「小助手」");
  expect(api.feishuMergeApply).toHaveBeenCalledTimes(1);
  expect(q("feishu-merge")).toBeNull();

  vi.mocked(api.feishuMergeRollback).mockResolvedValue(link("split") as never);
  await click("展开高级设置");
  await click("一键回退");
  expect(api.feishuMergeRollback).toHaveBeenCalledTimes(1);
});

test("总览只浮出第一处故障；未发布时说人话，原始原因点开才看", async () => {
  await render(cfg({}, { state: "not_ready", reason: "飞书尚未开启长连接或应用版本未发布" }));
  expect(q("feishu-offline")?.textContent).toContain("还差一步：去飞书后台点一下「发布」即可接通");
  expect(text()).not.toMatch(JARGON);
  await click("查看原因");
  expect(text()).toContain("飞书尚未开启长连接");
});

test("后端文本翻译不留内部机制词", () => {
  for (const raw of [
    "长连接已握手但等待飞书首帧确认超时，请检查服务器出网链路或稍后重试",
    "获取 tenant_access_token 失败：xx", "飞书返回错误 20029（重定向 URL 未配置）", "请先用 6 位绑定码绑定", "OAuth 授权 redirect_uri 无效 open_id",
  ]) expect(humanizeFeishuText(raw)).not.toMatch(JARGON);
  expect(humanizeFeishuText("请前往：https://open.feishu.cn/app/cli_1/version（230013）")).not.toContain("http");
  const d = friendlyDoc({ title: "表", url: "u", status: "missing_collaborator", summary: "尚未被添加为协作者", fix_steps: [] }, "小助手");
  expect(d.steps[0]).toContain("小助手");
});
