// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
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
  useStore: (f: (s: unknown) => unknown) => f({}),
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
  localStorage.clear();
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

/** 设计文档 3.5 零黑话门禁：默认界面不得出现的内部机制词。 */
const JARGON = /WebSocket|长连接|首帧|取令牌|tenant_access_token|open_id|OAuth|redirect_uri|重定向|20029|认领码|绑定码|Outbox|协作者/i;

const flush = () => act(async () => {
  await Promise.resolve();
  await Promise.resolve();
});

const clickText = async (t: string) => {
  await act(async () => [...container.querySelectorAll("button")].find((b) => b.textContent?.includes(t))!.click());
  await flush();
};

test("普通成员进入即有绑定口令，可改用浏览器授权，核对身份后进入总览并可解绑", async () => {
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

  // 1. 全程 2 步；进入即自动准备好口令，不用再点「获取」
  expect(container.querySelectorAll(".fw-track li")).toHaveLength(2);
  expect(container.textContent).toContain("绑定 246810");
  expect(container.textContent).toContain("团队助手");

  // 3. OAuth 默认折叠，展开后可发起 OAuth 授权并通过手动提交授权码完成绑定
  expect([...container.querySelectorAll("button")].find((b) => b.textContent?.includes("授权并绑定"))).toBeUndefined();
  const toggleOauthBtn = container.querySelector('[data-testid="toggle-member-oauth"]') as HTMLButtonElement;
  expect(toggleOauthBtn).not.toBeNull();
  await act(async () => {
    toggleOauthBtn.click();
  });
  await flush();

  const oauthBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("浏览器授权"),
  )!;
  await act(async () => {
    oauthBtn.click();
  });
  await flush();
  expect(api.hubFeishuOAuthStart).toHaveBeenCalledWith("sp_team");

  const codeInput = container.querySelector<HTMLInputElement>('input[aria-label="飞书授权返回链接或授权码"]')!;
  await act(async () => {
    const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
    setter.call(codeInput, "http://127.0.0.1:17879/feishu/oauth/callback?code=c1&state=st_1");
    codeInput.dispatchEvent(new Event("input", { bubbles: true }));
  });
  const submitBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent === "提交",
  )!;
  await act(async () => {
    submitBtn.click();
  });
  await flush();

  // 4. 第 1 步亮绿停留后自动进入核对身份，隐藏内部标识
  expect(container.querySelector('[data-testid="fw-step-pair"]')!.textContent).toContain("已绑定你的飞书：李四");
  await act(async () => void (await new Promise((r) => setTimeout(r, 850))));
  expect(container.querySelector('[data-testid="fw-step-confirm"]')).not.toBeNull();
  expect(container.textContent).not.toContain("ou_li_999");
  expect(container.textContent).not.toMatch(JARGON);
  await clickText("身份无误，完成绑定");
  await act(async () => void (await new Promise((r) => setTimeout(r, 850))));
  await act(async () => [...container.querySelectorAll("button")].find((b) => b.textContent === "完成")!.click());
  expect(container.querySelector('[data-testid="feishu-steady"]')).not.toBeNull();

  // 5. 解绑后回到第 1 步
  await clickText("解绑");
  expect(confirmDialog).toHaveBeenCalled();
  expect(api.hub).toHaveBeenCalledWith("DELETE", "/api/feishu/oauth/binding", undefined, "sp_team");
  expect(container.querySelector('[data-testid="fw-step-pair"]')).not.toBeNull();
});

test("管理员已建好机器人后直接看总览，专家项折叠；可改显示名、开启浏览器授权，替换需危险二次确认", async () => {
  let cfgState: any = {
    app_id: "cli_a1b2c3d4e5f6",
    has_app_secret: true,
    has_verification_token: false,
    has_encrypt_key: false,
    storage_backend: "sqlite_encrypted_0600",
    callback_path: "/api/feishu/events/callback",
    updated_at: 1000,
    updated_by: "u_admin",
    updated_by_name: "管理员",
    ws_enabled: true,
    brand: "feishu",
    app_display_name: "研发助手",
    oauth_redirect_confirmed: false,
    scope_confirmed: false,
  };
  let capState: any = {
    mode: "configured",
    app_id_configured: true,
    oauth_configured: true,
    callback_configured: false,
    signature_enforced: false,
    callback_path: "/api/feishu/events/callback",
    ws_enabled: true,
    brand: "feishu",
    app_id_tail: "d4e5f6",
    app_display_name: "研发助手",
    oauth_redirect_confirmed: false,
    scope_confirmed: false,
  };

  vi.mocked(api.hub).mockImplementation(async (method, path, body: any) => {
    if (method === "GET" && path === "/api/feishu/config") {
      return { config: cfgState, capabilities: capState };
    }
    if (method === "PUT" && path === "/api/feishu/config") {
      cfgState = { ...cfgState, ...body };
      capState = {
        ...capState,
        app_display_name: cfgState.app_display_name,
        oauth_redirect_confirmed: !!cfgState.oauth_redirect_confirmed,
        scope_confirmed: !!cfgState.scope_confirmed,
      };
      return { ok: true, config: cfgState, capabilities: capState };
    }
    if (method === "GET" && path === "/api/feishu/bot/status") {
      return { status: { state: "connected", bot_name: "研发助手", brand: "feishu" }, ws_enabled: true, brand: "feishu", dispatches: [] };
    }
    if (method === "GET" && path === "/api/feishu/oauth/binding") {
      return { binding: null, pending_pair: null, capabilities: capState };
    }
    return {};
  });

  const adminHub = {
    space_id: "sp_team",
    team_id: "t_1",
    name: "研发组",
    url: "https://hub.example.com",
    connected: true,
    user: { id: "u_admin", username: "admin", display_name: "管理员", role: "admin" },
    require_commit_hook: false,
  };

  await act(async () => {
    root.render(<TeamFeishuSection hub={adminHub} spaceId="sp_team" />);
  });
  await flush();

  // 1. 默认是健康总览，没有向导、扫码框和专家项
  expect(container.querySelector('[data-testid="feishu-steady"]')).not.toBeNull();
  expect(container.querySelector('[data-testid="feishu-wizard"]')).toBeNull();
  expect(container.querySelectorAll(".fs-tips li")).toHaveLength(3);
  expect(container.textContent).toContain("去开放 →");
  expect(container.textContent).not.toMatch(/扫码创建|App ID|替换团队机器人/);
  expect(container.textContent).not.toMatch(JARGON);

  // 2. 浏览器授权开关收在高级设置，确认后同步 Hub；配置摘要使用堆叠行与 4 枚状态标签网格
  await clickText("展开高级与运维设置");
  expect(container.textContent).toContain("d4e5f6");
  const summaryGrid = container.querySelector(".feishu-status-pills");
  expect(summaryGrid?.closest(".fr.stack")).not.toBeNull();
  expect(summaryGrid?.querySelectorAll(".pill")).toHaveLength(4);
  const confirmOauthBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("我已配置重定向 URL"),
  )!;
  await act(async () => {
    confirmOauthBtn.click();
  });
  await flush();
  expect(api.hub).toHaveBeenCalledWith(
    "PUT",
    "/api/feishu/config",
    { oauth_redirect_confirmed: true },
    "sp_team",
  );
  expect(container.textContent).toContain("不方便发口令时，可在浏览器里授权绑定");

  // 3. 显示名只影响 DevPulse 内
  expect(container.textContent).toContain("飞书里的机器人名不变");

  // 4. 替换应用需二次确认
  const replaceBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.includes("替换团队机器人"))!;
  await act(async () => {
    replaceBtn.click();
  });
  await flush();
  expect(confirmDialog).toHaveBeenCalledWith(
    expect.stringContaining("替换团队机器人"),
    expect.anything(),
    expect.objectContaining({ danger: true }),
  );
  expect(container.textContent).toContain("扫码创建并替换");
});

test("飞书 OAuth 授权失败清晰区分 20029、可用范围仅创建者与网络异常", async () => {
  const { classifyFeishuOAuthError } = await import("../src/feishuOAuth");
  const e20029 = classifyFeishuOAuthError("error 20029: redirect_uri not configured");
  expect(e20029.kind).toBe("redirect_20029");
  expect(e20029.title + e20029.detail).not.toMatch(JARGON);
  expect(e20029.detail).toContain("绑定口令");

  const eScope = classifyFeishuOAuthError("access_denied: user not in app availability scope");
  expect(eScope.kind).toBe("scope");
  expect(eScope.detail).toContain("可用范围");

  const eNet = classifyFeishuOAuthError("connection timed out");
  expect(eNet.kind).toBe("network");
  expect(eNet.title).toContain("网络异常");
});

test("团队飞书机器人重连全过程只说人话：接通中、失败原因与重试倒计时、实时在线，与未启动语义分离", async () => {
  vi.useFakeTimers();
  try {
    const now = new Date("2026-12-26T13:10:00+08:00").getTime();
    vi.setSystemTime(now);

    let retriedAt = 0;
    const phase = () => { const ms = Date.now() - retriedAt; return !retriedAt ? 0 : ms < 800 ? 1 : ms < 1400 ? 2 : ms < 4000 ? 3 : 4; };
    const phases: any[] = [
      // 初始未启动
      {
        state: "disconnected",
        stage: null,
        reason: null,
        brand: "feishu",
        bot_open_id: null,
        bot_name: null,
        connected_at: null,
        last_attempt_at: null,
        last_error: null,
        last_error_code: null,
        next_retry_at: null,
        last_event_at: null,
        events_received: 0,
        reconnects: 0,
      },
      // 点击重连后立即返回 connecting + fetch_token
      {
        state: "connecting",
        stage: "fetch_token",
        reason: null,
        brand: "feishu",
        bot_open_id: null,
        bot_name: null,
        connected_at: null,
        last_attempt_at: now,
        last_error: null,
        last_error_code: null,
        next_retry_at: null,
        last_event_at: null,
        events_received: 0,
        reconnects: 0,
      },
      // 轮询推进：建长连接
      {
        state: "connecting",
        stage: "dial_ws",
        reason: null,
        brand: "feishu",
        bot_open_id: null,
        bot_name: null,
        connected_at: null,
        last_attempt_at: now,
        last_error: null,
        last_error_code: null,
        next_retry_at: null,
        last_event_at: null,
        events_received: 0,
        reconnects: 0,
      },
      // 轮询推进：连接失败（带人话原因、错误码、最近尝试时间、自动重试倒计时）
      {
        state: "failed",
        stage: null,
        reason: "连接飞书服务器超时，请检查 Hub 服务器出网、防火墙或代理设置",
        brand: "feishu",
        bot_open_id: null,
        bot_name: null,
        connected_at: null,
        last_attempt_at: now,
        last_error: "连接飞书服务器超时，请检查 Hub 服务器出网、防火墙或代理设置",
        last_error_code: "TIMEOUT",
        next_retry_at: now + 15_000,
        last_event_at: null,
        events_received: 0,
        reconnects: 1,
      },
      // 自动重试后连接成功（显示已连接时间）
      {
        state: "connected",
        stage: null,
        reason: null,
        brand: "feishu",
        bot_open_id: "ou_bot_ok",
        bot_name: "团队派活助手",
        connected_at: now + 5_000,
        last_attempt_at: now + 4_000,
        last_error: null,
        last_error_code: null,
        next_retry_at: null,
        last_event_at: null,
        events_received: 0,
        reconnects: 1,
      },
    ];

    vi.mocked(api.hub).mockImplementation(async (method, path) => {
      if (method === "GET" && path === "/api/feishu/config") {
        return {
          config: {
            mode: "configured",
            app_id: "cli_a1b2c3d4e5",
            app_display_name: "团队派活助手",
            has_app_secret: true,
            has_verification_token: false,
            has_encrypt_key: false,
            ws_enabled: true,
            brand: "feishu",
            oauth_redirect_confirmed: true,
            scope_confirmed: true,
            callback_path: "/api/feishu/events/callback",
            updated_at: now,
            updated_by: "u_admin",
          },
          capabilities: {
            mode: "configured",
            app_id_configured: true,
            oauth_configured: true,
            callback_configured: false,
            signature_enforced: false,
            callback_path: "/api/feishu/events/callback",
            ws_enabled: true,
            brand: "feishu",
            app_display_name: "团队派活助手",
            oauth_redirect_confirmed: true,
            scope_confirmed: true,
          },
        };
      }
      if (method === "GET" && path === "/api/feishu/oauth/binding") {
        return { binding: null, pending_pair: null };
      }
      if (method === "POST" && path === "/api/feishu/bot/reconnect") {
        retriedAt = Date.now();
        return { ok: true, status: phases[1] };
      }
      if (method === "GET" && path === "/api/feishu/bot/status") {
        return { status: phases[phase()], ws_enabled: true, brand: "feishu", dispatches: [] };
      }
      return {};
    });

    const adminHub = {
      space_id: "sp_team",
      team_id: "t_1",
      name: "研发组",
      url: "https://hub.example.com",
      connected: true,
      user: { id: "u_admin", username: "admin", display_name: "管理员", role: "admin" },
      require_commit_hook: false,
    };

    await act(async () => {
      root.render(<TeamFeishuSection hub={adminHub} spaceId="sp_team" />);
    });
    await flush();
    expect(container.textContent).toContain("未启动");

    // 点击「重连」-> 立刻展示接通中，不暴露内部阶段
    const reconnectBtn = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("重连"),
    )!;
    await act(async () => {
      reconnectBtn.click();
    });
    await flush();
    expect(container.textContent).toContain("正在接通飞书…");
    expect(container.textContent).not.toMatch(JARGON);
    expect(container.textContent).not.toContain("未启动");

    // 轮询推进到 dial_ws
    await act(async () => {
      await vi.advanceTimersByTimeAsync(850);
    });
    await flush();
    expect(container.textContent).toContain("正在接通飞书…");

    // 轮询推进到 failed -> 展示连接失败、人话原因、错误码与自动重试倒计时
    await act(async () => {
      await vi.advanceTimersByTimeAsync(850);
    });
    await flush();
    expect(container.textContent).toContain("连接飞书服务器超时");
    expect(container.textContent).not.toContain("错误码：TIMEOUT");
    const rawBtn = [...container.querySelectorAll("button")].find((b) => b.textContent === "查看原因")!;
    await act(async () => rawBtn.click());
    expect(container.textContent).toContain("错误码：TIMEOUT");
    expect(container.textContent).toContain("秒后自动重试");
    expect(container.textContent).not.toContain("未启动");

    // 自动重试成功 -> 展示已连接与连接时间
    await act(async () => {
      await vi.advanceTimersByTimeAsync(6100);
    });
    await flush();
    expect(container.textContent).toContain("实时在线");
    expect(container.textContent).not.toContain("错误码：TIMEOUT");
  } finally {
    vi.useRealTimers();
  }
});

test("成员飞书账号实名与团队名不一致且撞名其他成员时展示疑似绑错告警横幅", async () => {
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
          bot_name: "DevPulse助手",
          connected_at: 1000,
          last_event_at: null,
          events_received: 1,
          reconnects: 0,
        },
        ws_enabled: true,
        brand: "feishu",
        dispatches: [],
      };
    }
    if (method === "GET" && path === "/api/feishu/oauth/binding") {
      return {
        binding: {
          user_id: "member_b",
          open_id: "ou_demo_mock_00000000000000000097",
          union_id: null,
          tenant_key: null,
          feishu_name: "成员甲",
          avatar_url: null,
          bound_at: Date.now() - 60_000,
          updated_at: Date.now() - 60_000,
        },
        identity: {
          real_feishu_name: "成员甲",
          open_id_tail: "0097",
          name_mismatch: true,
          collision_with: "成员甲",
        },
        pending_pair: null,
        capabilities: {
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
    return {};
  });

  const memberHub = {
    space_id: "sp_team",
    team_id: "t_1",
    name: "示例研发组",
    url: "https://hub.example.com",
    connected: true,
    user: { id: "member_b", username: "member_b", display_name: "成员乙", role: "member" },
    require_commit_hook: false,
  };

  await act(async () => {
    root.render(<TeamFeishuSection hub={memberHub} spaceId="sp_team" />);
  });
  await flush();
  const text = container.textContent ?? "";
  expect(text).toContain("成员甲");
  expect(text).toContain("尾号 …0097");
  expect(text).toContain("疑似绑错");
  expect(text).toContain("你在团队里叫「成员乙」，而且和团队成员「成员甲」同名");
  expect(text).toContain("立即换绑本人飞书");
});

const memberHubOf = (role = "member") => ({
  space_id: "sp_team", team_id: "t_1", name: "研发组", url: "https://hub.example.com", connected: true,
  user: { id: "u_li", username: "li", display_name: "李四", role }, require_commit_hook: false,
});
const memberCaps = (over = {}) => ({
  mode: "configured", app_id_configured: true, oauth_configured: true, callback_configured: false, signature_enforced: false,
  callback_path: "/api/feishu/events/callback", ws_enabled: true, brand: "feishu", app_id_tail: "d4e5f6",
  oauth_redirect_confirmed: false, scope_confirmed: false, ...over,
});
function mockMember(st: { caps: any; state: string; binding?: any; verify?: any }) {
  vi.mocked(api.hub).mockImplementation(async (method, path) => {
    if (path === "/api/feishu/capabilities") return { feishu: st.caps };
    if (path === "/api/feishu/bot/status")
      return {
        status: {
          state: st.state, bot_name: "团队助手", brand: "feishu",
          reason: st.state === "connected" ? null : "飞书尚未开启长连接或应用版本未发布",
          last_send_error: "拉群失败，可用范围未开放：https://open.feishu.cn/app/cli_x/version（230013）",
        },
      };
    if (path === "/api/feishu/oauth/binding") return { binding: st.binding ?? null, pending_pair: null };
    if (path === "/api/feishu/binding/pair/start") return { code: "246810", expires_at: Date.now() + 600_000, command_hint: "绑定 246810" };
    if (path.startsWith("/api/feishu/bot/verify/status")) return st.verify ?? { status: "idle" };
    if (path === "/api/feishu/bot/verify/send") throw "发消息失败，可用范围未开放：https://open.feishu.cn/app/cli_x/version（230013）";
    throw new Error(`普通成员不应请求 ${method} ${path}`);
  });
}
/** 角色隔离门禁：成员页面不出现管理员配置、体检、发布清单与飞书后台链接。 */
function expectMemberClean() {
  expect(container.innerHTML).not.toMatch(/open\.(feishu|larksuite)\./);
  expect(container.textContent).not.toMatch(/飞书后台|开放平台|高级设置|接入进度|重新检查|扫码创建|App ID|危险操作|可用范围/);
  expect(container.textContent).not.toMatch(JARGON);
  expect(container.querySelector('[data-testid="feishu-diag"], [data-testid="feishu-repair"], .fs-more')).toBeNull();
}

test("机器人未就绪时普通成员只看等待卡，管理员配好后自动解锁", async () => {
  vi.useFakeTimers();
  try {
    const st = { caps: memberCaps({ mode: "disabled", oauth_configured: false, app_id_configured: false }), state: "disconnected" };
    mockMember(st);
    await act(async () => root.render(<TeamFeishuSection hub={memberHubOf()} spaceId="sp_team" />));
    await flush();
    expect(container.querySelector('[data-testid="team-feishu-waiting-card"]')).not.toBeNull();
    expect(container.textContent).toContain("复制提醒发给管理员");
    expectMemberClean();

    // 已创建但还没发布：仍是等待卡，不把后端原因甩给成员
    st.caps = memberCaps();
    st.state = "not_ready";
    await act(async () => void (await vi.advanceTimersByTimeAsync(5100)));
    expect(container.textContent).toContain("暂时不在线");
    expectMemberClean();

    st.state = "connected";
    await act(async () => void (await vi.advanceTimersByTimeAsync(5100)));
    expect(container.querySelector('[data-testid="team-feishu-waiting-card"]')).toBeNull();
    expect(container.textContent).toContain("绑定 246810");
    expectMemberClean();
    // 搜不到机器人时的自助排查也不出现后台入口
    await clickText("遇到问题？");
    expect(container.textContent).toContain("管理员可能还没把它对你开放");
    expectMemberClean();
  } finally {
    vi.useRealTimers();
  }
});

test("已绑定的普通成员只看总览与用法，不把同事的测试结果当成自己的", async () => {
  mockMember({
    caps: memberCaps({ scope_confirmed: true }),
    state: "connected",
    binding: { user_id: "u_li", open_id: "ou_li_4c18", feishu_name: "李四", bound_at: 1, updated_at: 1 },
    verify: { status: "confirmed", ping_id: null, confirmed_at: null, last_verified_at: 1000 },
  });
  await act(async () => root.render(<TeamFeishuSection hub={memberHubOf()} spaceId="sp_team" />));
  await flush();
  await flush();
  expect(container.textContent).toContain("李四");
  expect(container.querySelectorAll(".fs-tips li")).toHaveLength(3);
  expect(container.textContent).not.toContain("飞书收发正常");
  expectMemberClean();
  // 不触发管理员体检
  expect(vi.mocked(api.hub).mock.calls.some(([, p]) => p.includes("diagnostics"))).toBe(false);

  // 发送被拒时也不泄露后台链接
  await clickText("发测试卡");
  expect(container.textContent).toContain("请提醒管理员");
  expect(container.innerHTML).not.toContain("open.feishu.cn");
});

test("已绑定但飞书未返回昵称或返回占位名时显示已有团队名，绝不出现「未返回昵称」吓人文案", async () => {
  mockMember({
    caps: memberCaps({ scope_confirmed: true }),
    state: "connected",
    binding: { user_id: "u_li", open_id: "ou_li_576f", feishu_name: "", bound_at: 1, updated_at: 1 },
  });
  await act(async () => root.render(<TeamFeishuSection hub={memberHubOf()} spaceId="sp_team" />));
  await flush();
  await flush();

  expect(container.textContent).toContain("李四");
  expect(container.textContent).toContain("尾号 …576f");
  expect(container.textContent).not.toContain("未返回昵称");
  expect(container.textContent).not.toContain("飞书个人用户");
  expectMemberClean();

  // 即使旧版 Hub 返回占位名「飞书个人用户」，前端也过滤回退为已有团队名
  mockMember({
    caps: memberCaps({ scope_confirmed: true }),
    state: "connected",
    binding: { user_id: "u_li", open_id: "ou_li_576f", feishu_name: "飞书个人用户", bound_at: 1, updated_at: 1 },
  });
  await act(async () => root.render(<TeamFeishuSection hub={memberHubOf()} spaceId="sp_team" key="placeholder" />));
  await flush();
  await flush();

  expect(container.textContent).toContain("李四");
  expect(container.textContent).not.toContain("未返回昵称");
  expect(container.textContent).not.toContain("飞书个人用户");
});

describe("管理员启用向导", () => {
  const status = (over = {}) => ({ state: "connected", bot_name: "团队助手", brand: "feishu", ...over });
  const st = { cfg: null as any, onboarding: null as any, chats: [] as any[] };
  beforeEach(() => {
    vi.useFakeTimers();
    Object.assign(st, { cfg: {}, onboarding: { visibility: "creator_only", pending_review: false, scope_confirmed: false, chats: [], chats_ok: true, bot_name: "团队助手", console_url: "https://open.feishu.cn/app/cli_x/version" } });
    vi.mocked(api.hub).mockImplementation(async (_m, path, body: any) => {
      const bound = Boolean(st.cfg.app_id);
      const caps = memberCaps({ mode: bound ? "configured" : "disabled", app_id_configured: bound, oauth_configured: bound });
      if (path === "/api/feishu/config") {
        if (body) st.cfg = { ...st.cfg, ...body };
        return { config: st.cfg, capabilities: { ...caps, scope_confirmed: Boolean(st.cfg.scope_confirmed) } };
      }
      if (path === "/api/feishu/bot/status") return { status: bound ? status() : status({ state: "disconnected", bot_name: null }), dispatches: [] };
      if (path === "/api/feishu/oauth/binding") return { binding: bound ? { user_id: "u_li", open_id: "ou_li_4c18", feishu_name: "李四", bound_at: 1, updated_at: 1 } : null };
      if (path === "/api/feishu/bot/onboarding") { if (!st.onboarding) throw "404 Not Found"; return st.onboarding; }
      if (path === "/api/feishu/bot/register/begin") return { registration: { session_id: "s1", qr_svg: "<svg/>", qr_url: "https://x", interval_secs: 2, expires_at: Date.now() + 300_000 } };
      if (path === "/api/feishu/bot/register/poll") { st.cfg = { app_id: "cli_x", has_app_secret: true, ws_enabled: true, brand: "feishu" }; return { status: "completed" }; }
      if (path === "/api/feishu/bot/diagnostics") return { checks: [], docs: [], chats: st.chats };
      return { status: "idle" };
    });
  });
  afterEach(() => { vi.useRealTimers(); });
  const tick = (ms: number) => act(async () => void (await vi.advanceTimersByTimeAsync(ms)));
  const step = (k: string) => container.querySelector(`[data-testid="fw-step-${k}"]`);
  const mount = async () => { await act(async () => root.render(<TeamFeishuSection hub={memberHubOf("admin")} spaceId="sp_team" />)); await tick(0); };

  test("全程 3 步：扫码、开放、进群都由真实状态自动亮绿，不用自己声明已完成", async () => {
    await mount();
    expect(container.querySelectorAll(".fw-track li")).toHaveLength(3);
    expect(container.querySelectorAll(".fw-card")).toHaveLength(1);
    expect(container.textContent).not.toMatch(JARGON);
    await clickText("显示二维码");
    await tick(2000);
    expect(step("scan")!.textContent).toContain("已接通「团队助手」 · 绑定：李四");
    await tick(800);

    // 只有创建者可见时绝不变绿，也没有「我已开放」自证按钮
    expect(step("open")).not.toBeNull();
    await tick(6000);
    expect(step("open")!.querySelector(".fw-ok")).toBeNull();
    expect(container.textContent).not.toContain("我已开放并发布");
    expect(container.textContent).not.toMatch(JARGON);
    st.onboarding = { ...st.onboarding, visibility: "open" };
    await tick(3000);
    expect(step("open")!.textContent).toContain("已对同事开放");
    await tick(800);

    expect(step("group")).not.toBeNull();
    st.onboarding = { ...st.onboarding, chats: [{ chat_id: "oc_1", name: "研发群" }] };
    await tick(4000);
    expect(step("group")!.textContent).toContain("已进入飞书群「研发群」");
    await tick(800);
    expect(container.querySelector('[data-testid="fw-finale"]')!.textContent).toContain("复制绑定指引发到群里");
  });

  test("可见范围查不到时不冒充已开放，可先跳过并如实写明", async () => {
    st.cfg = { app_id: "cli_x", has_app_secret: true, ws_enabled: true, brand: "feishu" };
    st.onboarding = { ...st.onboarding, visibility: "unknown" };
    localStorage.setItem("dp.feishuFlow.sp_team", "active");
    await mount();
    expect(step("open")).not.toBeNull();
    await tick(25_100);
    expect(container.querySelector('[data-testid="fw-rescue"]')!.textContent).toContain("暂时不能自动确认");
    expect(step("open")!.querySelector(".fw-ok")).toBeNull();
    await clickText("公司飞书需要审批？先继续下一步");
    expect(step("open")!.textContent).toContain("已跳过，等公司审批通过后生效");
  });

  test("旧版团队中心没有实时进度接口时，保留手动确认", async () => {
    st.cfg = { app_id: "cli_x", has_app_secret: true, ws_enabled: true, brand: "feishu" };
    st.onboarding = null;
    localStorage.setItem("dp.feishuFlow.sp_team", "active");
    await mount();
    await tick(0);
    await clickText("我已开放并发布");
    expect(api.hub).toHaveBeenCalledWith("PUT", "/api/feishu/config", { scope_confirmed: true }, "sp_team");
    expect(step("open")!.textContent).toContain("已对同事开放");
  });
});
