// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}) }));
vi.mock("../src/components/Modals", () => ({ confirmDialog: vi.fn(async () => true) }));
vi.mock("../src/store", () => ({
  actions: { go: vi.fn() },
  activeTeamOf: () => null,
  toast: vi.fn(),
  toastError: vi.fn(),
  useStore: () => null,
}));
vi.mock("../src/api", () => ({
  api: {
    feishuBotConfig: vi.fn(),
    listProjects: vi.fn(async () => []),
    feishuBotDiagnostics: vi.fn(),
    feishuBotVerifyStatus: vi.fn(async () => ({ status: "idle" })),
    feishuConfig: vi.fn(async () => ({ app_id: "", has_app_secret: false, oauth_port: 17879, identity: null })),
  },
  errText: String,
  onHubEvent: vi.fn(async () => () => {}),
  timeAgo: () => "刚刚",
}));

import { api } from "../src/api";
import { actions } from "../src/store";
import { FeishuCollabTip } from "../src/components/FeishuCollabTip";
import { friendlyDoc, humanizeFeishuText } from "../src/feishuText";
import { FeishuSection } from "../src/pages/FeishuSection";

const JARGON = /WebSocket|长连接|首帧|取令牌|tenant_access_token|open_id|OAuth|redirect_uri|重定向|20029|认领码|绑定码|Outbox|协作者/i;

let container: HTMLDivElement;
let root: Root;
const flush = () => act(async () => void (await new Promise((r) => setTimeout(r, 0))));
const button = (t: string) => [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(t));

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

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  vi.mocked(api.feishuBotDiagnostics).mockResolvedValue({
    checked_at: 1, brand: "feishu", app_id: "cli_1", bot_name: "小助手", overall_ok: true, chats: [], docs: [],
    checks: [
      { id: "credentials", title: "应用凭证有效", status: "ok", summary: "已成功换取飞书 tenant_access_token", fix_steps: [] },
      {
        id: "scope_chats", title: "可用范围与群聊可达性", status: "warn", summary: "机器人已就绪，但当前尚未被拉进任何飞书群",
        fix_label: "检查可用范围设置", fix_url: "https://open.feishu.cn/app/cli_1/version", fix_steps: ["扩大可用范围"],
      },
    ],
    console_version_url: "", console_auth_url: "", console_security_url: "",
  } as never);
});
afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});
const render = async (c: object) => {
  vi.mocked(api.feishuBotConfig).mockResolvedValue(c as never);
  await act(async () => root.render(<FeishuSection />));
  await flush();
  await flush();
};

test("个人版未绑定时只露出扫码创建，并给团队成员明确出口", async () => {
  await render(cfg({ app_id: "", has_app_secret: false, owner_open_id: null, owner_name: null, enabled: false }, { state: "disconnected", bot_name: null }));
  expect(button("扫码创建并绑定")).toBeTruthy();
  expect(container.querySelector('[data-testid="feishu-pipeline"]')).toBeNull();
  expect(container.textContent).not.toMatch(JARGON);
  await act(async () => button("我是团队成员")!.click());
  expect(actions.go).toHaveBeenCalledWith({ kind: "team", connect: true });
});

test("个人版已绑定时收起扫码框，单聊免跳飞书后台，想拉群才展开开放步骤", async () => {
  await render(cfg());
  expect(container.querySelector('[data-testid="personal-feishu-bound-card"]')).not.toBeNull();
  expect(button("扫码创建并绑定")).toBeUndefined();
  expect(container.querySelector('input[aria-label="机器人名称"]')).toBeNull();
  expect(container.textContent).toContain("单聊现已可用");
  expect(container.textContent).not.toMatch(/必做|飞书后台|可用范围/);
  expect(container.textContent).not.toMatch(JARGON);
  expect(api.feishuBotDiagnostics).toHaveBeenCalledTimes(1);

  await act(async () => button("想拉进飞书群")!.click());
  expect(button("打开飞书后台去开放并发布")).toBeTruthy();

  await act(async () => button("重新扫码更换")!.click());
  expect(button("扫码创建并替换")).toBeTruthy();
  await act(async () => button("取消更换")!.click());
  expect(button("扫码创建并替换")).toBeUndefined();
});

test("未发布时只提示去点发布，后端原因需点开查看", async () => {
  await render(cfg({}, { state: "not_ready", reason: "飞书尚未开启长连接或应用版本未发布" }));
  expect(container.textContent).toContain("还差一步：去飞书后台点一下「发布」即可接通");
  expect(container.textContent).not.toMatch(JARGON);
  await act(async () => button("查看原因")!.click());
  expect(container.textContent).toContain("飞书尚未开启长连接");
});

test("关联表格前的提示：有真名才给复制按钮", async () => {
  await act(async () => root.render(<FeishuCollabTip botName="小助手" />));
  expect(container.textContent).toContain("添加文档应用");
  expect(container.textContent).toContain("小助手");
  expect(button("复制机器人名")).toBeTruthy();
  await act(async () => root.render(<FeishuCollabTip botName={null} fallback="团队机器人" />));
  expect(container.textContent).toContain("团队机器人");
  expect(button("复制机器人名")).toBeUndefined();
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
