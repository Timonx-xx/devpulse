// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(async () => {}),
}));
vi.mock("../src/store", () => ({
  toast: vi.fn(),
  toastError: vi.fn(),
}));
vi.mock("../src/api", () => ({
  api: {
    feishuBotDiagnostics: vi.fn(),
    feishuBotVerifySend: vi.fn(),
    feishuBotVerifyStatus: vi.fn(),
    hub: vi.fn(),
  },
  errText: String,
  onHubEvent: vi.fn(async () => () => {}),
}));

import { openUrl } from "@tauri-apps/plugin-opener";
import { api } from "../src/api";
import { FeishuPipeline } from "../src/components/FeishuPipeline";

let container: HTMLDivElement;
let root: Root;

const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

beforeEach(() => {
  container = document.createElement("div");
  document.body.appendChild(container);
  root = createRoot(container);
});

afterEach(async () => {
  await act(async () => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

test("飞书绑定 5 步流水线支持自动体检可用范围/版本发布/表格协作者权限直达修复及验证消息双向回执", async () => {
  vi.useFakeTimers();
  try {
    vi.mocked(api.feishuBotVerifyStatus)
      .mockResolvedValueOnce({ status: "idle" })
      .mockResolvedValueOnce({
        ping_id: "ping_1",
        message_id: "om_1",
        status: "confirmed",
        sent_at: Date.now() - 2000,
        confirmed_at: Date.now(),
        last_verified_at: Date.now(),
      });

    vi.mocked(api.feishuBotDiagnostics).mockResolvedValue({
      checked_at: Date.now(),
      brand: "feishu",
      app_id: "cli_test_1",
      bot_name: "测试助手",
      bot_open_id: "ou_bot",
      overall_ok: false,
      checks: [
        { id: "credentials", title: "应用凭证有效", status: "ok", summary: "凭证有效", fix_steps: [] },
        { id: "bot_release", title: "机器人启用与版本发布", status: "ok", summary: "已发布", fix_steps: [] },
        {
          id: "scope_chats",
          title: "可用范围与群聊可达性",
          status: "error",
          summary: "可用范围未覆盖全部成员",
          error_code: "230013",
          fix_label: "直达「版本管理与发布」扩大可用范围",
          fix_url: "https://open.feishu.cn/app/cli_test_1/version",
          fix_steps: ["打开版本管理并修改可用范围后发布"],
        },
        {
          id: "doc_permissions",
          title: "表格 / 文档协作者权限",
          status: "error",
          summary: "1 篇表格尚未添加机器人为协作者",
          error_code: "91403",
          fix_label: "打开该飞书文档添加协作者",
          fix_url: "https://acme.feishu.cn/base/app_1",
          fix_steps: ["点击文档右上角 … → 更多 → 添加文档应用"],
        },
        { id: "verify_roundtrip", title: "验证消息双向回执", status: "warn", summary: "尚未验证", fix_steps: [] },
      ],
      chats: [{ chat_id: "oc_1", name: "研发群" }],
      docs: [
        {
          title: "缺陷跟踪表",
          url: "https://acme.feishu.cn/base/app_1",
          status: "missing_collaborator",
          summary: "机器人尚未被添加为文档协作者",
          error_code: "91403",
          fix_steps: ["打开表格右上角 … → 添加文档应用"],
          fix_url: "https://acme.feishu.cn/base/app_1",
        },
      ],
      console_version_url: "https://open.feishu.cn/app/cli_test_1/version",
      console_auth_url: "https://open.feishu.cn/app/cli_test_1/auth",
      console_security_url: "https://open.feishu.cn/app/cli_test_1/safe",
    });

    vi.mocked(api.feishuBotVerifySend).mockResolvedValue({
      ping_id: "ping_1",
      message_id: "om_1",
      status: "sent",
      sent_at: Date.now(),
      expires_at: Date.now() + 300_000,
    });

    await act(async () => {
      root.render(
        <FeishuPipeline
          scope="personal"
          brand="feishu"
          bound={true}
          canVerify={true}
          status={{
            state: "connected",
            reason: null,
            brand: "feishu",
            bot_open_id: "ou_bot",
            bot_name: "测试助手",
            connected_at: Date.now(),
            last_event_at: null,
            events_received: 1,
            reconnects: 0,
          }}
        />,
      );
    });
    await flush();

    // 5 步进度条全部可见
    expect(container.querySelectorAll(".fp-step").length).toBe(5);
    expect(container.textContent).toContain("创建/连接应用");
    expect(container.textContent).toContain("建立实时通道");
    expect(container.textContent).toContain("自动体检");
    expect(container.textContent).toContain("直达修复");
    expect(container.textContent).toContain("验证消息回执");

    // 点击运行自动体检 -> 展示可用范围与表格协作者权限直达修复卡
    const diagBtn = container.querySelector('[data-testid="fp-run-diag-btn"]') as HTMLButtonElement;
    await act(async () => diagBtn.click());
    await flush();

    expect(container.textContent).toContain("已入群 1 个");
    expect(container.textContent).toContain("缺少文档协作者");
    expect(container.textContent).toContain("打开该文档添加协作者");
    expect(container.textContent).toContain("直达「版本管理与发布」扩大可用范围");

    const fixDocBtn = [...container.querySelectorAll("button")].find((b) =>
      b.textContent?.includes("打开该文档添加协作者"),
    )!;
    await act(async () => fixDocBtn.click());
    expect(openUrl).toHaveBeenCalledWith("https://acme.feishu.cn/base/app_1");

    // 发送验证消息测试 -> 收到回执后亮绿「飞书双向验证已通过」
    const verifyBtn = container.querySelector('[data-testid="fp-verify-send-btn"]') as HTMLButtonElement;
    await act(async () => verifyBtn.click());
    await flush();
    expect(container.textContent).toContain("等待你在飞书点击「确认收到」");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2100);
    });
    await flush();
    expect(container.textContent).toContain("飞书双向验证已通过");
  } finally {
    vi.useRealTimers();
  }
});
