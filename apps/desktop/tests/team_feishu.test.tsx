// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { TeamFeishuSection } from "../src/pages/TeamFeishuSection";
import { api } from "../src/api";
import { confirmDialog } from "../src/components/Modals";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(() => Promise.resolve()),
}));
vi.mock("../src/components/Modals", () => ({
  confirmDialog: vi.fn(() => Promise.resolve(true)),
}));
vi.mock("../src/store", () => ({
  actions: { go: vi.fn() },
  activeTeamOf: () => null,
  toast: vi.fn(),
  toastError: vi.fn(),
  useStore: () => null,
}));
vi.mock("../src/api", () => ({
  api: {
    hubState: vi.fn(),
    hub: vi.fn(),
    hubFeishuOAuthStart: vi.fn(),
    hubFeishuOAuthComplete: vi.fn(),
    hubFeishuOAuthCancel: vi.fn(() => Promise.resolve()),
  },
  errText: String,
  onHubEvent: vi.fn(() => Promise.resolve(() => {})),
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

const flush = () => act(async () => {
  await Promise.resolve();
  await Promise.resolve();
});

test("普通成员在团队飞书页可见本人绑定入口，支持生成绑定码、发起 OAuth 及解绑", async () => {
  let bound: any = null;
  vi.mocked(api.hub).mockImplementation(async (method, path) => {
    if (method === "GET" && path === "/api/feishu/capabilities") {
      return {
        feishu: {
          mode: "configured",
          app_id_configured: true,
          oauth_configured: true,
          callback_configured: false,
          signature_enforced: false,
          callback_path: "/api/feishu/events/callback",
          ws_enabled: true,
          brand: "feishu",
        },
      };
    }
    if (method === "GET" && path === "/api/feishu/bot/status") {
      return {
        status: {
          state: "connected",
          reason: null,
          brand: "feishu",
          bot_open_id: "ou_bot",
          bot_name: "团队助手",
          connected_at: 1000,
          last_event_at: null,
          events_received: 2,
          reconnects: 0,
        },
        ws_enabled: true,
        brand: "feishu",
        dispatches: [],
      };
    }
    if (method === "GET" && path === "/api/feishu/oauth/binding") {
      return { binding: bound, pending_pair: null };
    }
    if (method === "POST" && path === "/api/feishu/binding/pair/start") {
      return {
        code: "246810",
        expires_at: Date.now() + 600_000,
        command_hint: "绑定 246810",
        bot_name: "团队助手",
        bot_connected: true,
      };
    }
    if (method === "DELETE" && path === "/api/feishu/oauth/binding") {
      bound = null;
      return { ok: true };
    }
    return {};
  });
  vi.mocked(api.hubFeishuOAuthStart).mockResolvedValue({
    space_id: "sp_team",
    authorize_url: "https://accounts.feishu.cn/open-apis/authen/v1/authorize?state=st_1",
    redirect_uri: "http://127.0.0.1:17879/feishu/oauth/callback",
    state: "st_1",
    expires_at: Date.now() + 180_000,
    brand: "feishu",
  });
  vi.mocked(api.hubFeishuOAuthComplete).mockImplementation(async () => {
    bound = {
      user_id: "u_li",
      open_id: "ou_li_999",
      union_id: null,
      tenant_key: null,
      feishu_name: "李四",
      avatar_url: null,
      bound_at: Date.now(),
      updated_at: Date.now(),
    };
    return bound;
  });

  const memberHub = {
    space_id: "sp_team",
    team_id: "t_1",
    name: "研发组",
    url: "https://hub.example.com",
    connected: true,
    user: { id: "u_li", username: "li", display_name: "李四", role: "member" },
    require_commit_hook: false,
  };

  await act(async () => {
    root.render(<TeamFeishuSection hub={memberHub} spaceId="sp_team" />);
  });
  await flush();

  // 1. 普通成员可见本人身份绑定区，初始未绑定
  expect(container.textContent).toContain("我的飞书账号");
  expect(container.textContent).toContain("未绑定");

  // 2. 点击生成绑定码 -> 显示「绑定 246810」
  const pairBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("生成绑定码"),
  )!;
  await act(async () => {
    pairBtn.click();
  });
  await flush();
  expect(container.textContent).toContain("绑定 246810");

  // 3. 点击发起 OAuth 扫码/授权绑定，并通过手动提交授权码完成绑定
  const oauthBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("授权并绑定"),
  )!;
  await act(async () => {
    oauthBtn.click();
  });
  await flush();
  expect(api.hubFeishuOAuthStart).toHaveBeenCalledWith("sp_team");

  const codeInput = container.querySelector<HTMLInputElement>('input[aria-label="飞书 OAuth 回调链接或授权码"]')!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(codeInput, "http://127.0.0.1:17879/feishu/oauth/callback?code=c1&state=st_1");
    codeInput.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const submitBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("提交授权码"),
  )!;
  await act(async () => {
    submitBtn.click();
  });
  await flush();

  // 4. 绑定成功后展示飞书昵称与解绑按钮，隐藏内部标识
  expect(container.textContent).toContain("李四");
  expect(container.textContent).not.toContain("ou_li_999");
  expect(container.textContent).not.toContain("open_id");

  // 5. 点击解绑 -> 调用 DELETE /api/feishu/oauth/binding 并恢复未绑定
  const unbindBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "解绑")!;
  await act(async () => {
    unbindBtn.click();
  });
  await flush();
  expect(confirmDialog).toHaveBeenCalled();
  expect(api.hub).toHaveBeenCalledWith("DELETE", "/api/feishu/oauth/binding", undefined, "sp_team");
  expect(container.textContent).toContain("未绑定");
});
