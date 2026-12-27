// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { api, type TaskDetail, type Turn } from "../src/api";
import {
  getCapsuleAutoSync,
  resetCapsuleAutoSyncForTest,
  syncCompletedTurnToCapsule,
} from "../src/capsuleAutoSync";
import { FeishuPage } from "../src/pages/FeishuPage";
import { actions } from "../src/store";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}) }));

beforeEach(() => {
  localStorage.clear();
  resetCapsuleAutoSyncForTest();
});

afterEach(() => {
  vi.restoreAllMocks();
});

function makeDetail(opts: { readOnly?: boolean; text?: string } = {}): TaskDetail {
  return {
    source: {
      kind: "feishu",
      name: "爱丽丝",
      capsule_id: "cap_auto_1",
      capsule_no: 41,
      space_id: "sp_team_1",
    },
    task: {
      id: "task_1",
      space_id: "sp_team_1",
      project_id: "proj_1",
      title: "#H-41 修复多维表评论同步",
      title_source: "user",
      status: "done",
      scratch: false,
      pinned: false,
      archived_at: null,
      last_activity_at: 1000,
      created_at: 1000,
      updated_at: 1000,
      rev: 1,
      origin_device: "dev_1",
    },
    sessions: [],
    turns: [],
    items: [
      ...(opts.readOnly
        ? [
            {
              id: "i_phase",
              session_id: "s1",
              turn_id: "turn_1",
              seq: 1,
              kind: "notice" as const,
              payload: { type: "phase", read_only: true },
              created_at: 1000,
            },
          ]
        : []),
      {
        id: "i_msg",
        session_id: "s1",
        turn_id: "turn_1",
        seq: 2,
        kind: "agent_message" as const,
        payload: { text: opts.text ?? "已修复多维表评论拉取并补齐回归测试" },
        created_at: 1001,
      },
    ],
    usage: [],
  };
}

function makeCompletedTurn(id = "turn_1"): Turn {
  return {
    id,
    session_id: "s1",
    ordinal: 1,
    engine_turn_id: null,
    intent: "start",
    prompt: "修复评论同步",
    status: "completed",
    started_at: 1000,
    ended_at: 2000,
    failure_kind: null,
    failure_message: null,
    created_at: 1000,
  };
}

test("FP-04: 关联胶囊的执行回合完成后自动推进胶囊为 done 并回写摘要，且按 turn_id 严格幂等", async () => {
  const hubSpy = vi.spyOn(api, "hub").mockResolvedValue({ ok: true } as never);
  const toasts: string[] = [];

  const rec1 = await syncCompletedTurnToCapsule("task_1", makeCompletedTurn("turn_1"), makeDetail(), {
    onToast: (t) => toasts.push(t),
  });
  expect(rec1).not.toBeNull();
  expect(rec1?.status).toBe("synced");
  expect(rec1?.mode).toBe("done");
  expect(hubSpy).toHaveBeenCalledTimes(1);
  expect(hubSpy).toHaveBeenCalledWith(
    "POST",
    "/api/capsules/cap_auto_1/status",
    { status: "done", note: "已修复多维表评论拉取并补齐回归测试" },
    "sp_team_1",
  );
  expect(toasts[0]).toContain("#H-41");

  // 同一 turn_id 再次触发必须幂等跳过
  await syncCompletedTurnToCapsule("task_1", makeCompletedTurn("turn_1"), makeDetail());
  expect(hubSpy).toHaveBeenCalledTimes(1);
});

test("FP-04: 只读分析回合完成仅自动同步评论摘要，不提前将胶囊标记为 done", async () => {
  const hubSpy = vi.spyOn(api, "hub").mockResolvedValue({ ok: true } as never);
  const rec = await syncCompletedTurnToCapsule(
    "task_1",
    makeCompletedTurn("turn_ro"),
    {
      ...makeDetail({ readOnly: true, text: "已定位根因在 parser.rs 第 120 行" }),
      items: [
        {
          id: "i_phase",
          session_id: "s1",
          turn_id: "turn_ro",
          seq: 1,
          kind: "notice",
          payload: { type: "phase", read_only: true },
          created_at: 1000,
        },
        {
          id: "i_msg",
          session_id: "s1",
          turn_id: "turn_ro",
          seq: 2,
          kind: "agent_message",
          payload: { text: "已定位根因在 parser.rs 第 120 行" },
          created_at: 1001,
        },
      ],
    },
  );
  expect(rec?.mode).toBe("analysis_comment");
  expect(hubSpy).toHaveBeenCalledWith(
    "POST",
    "/api/capsules/cap_auto_1/comments",
    { body: "只读分析结论：\n已定位根因在 parser.rs 第 120 行" },
    "sp_team_1",
  );
});

test("FP-04: 回写网络失败记录 failed 态并支持 force 重试成功", async () => {
  const hubSpy = vi
    .spyOn(api, "hub")
    .mockRejectedValueOnce(new Error("network offline"))
    .mockResolvedValueOnce({ ok: true } as never);

  const failed = await syncCompletedTurnToCapsule("task_1", makeCompletedTurn("turn_net"), {
    ...makeDetail(),
    items: [
      {
        id: "i_msg",
        session_id: "s1",
        turn_id: "turn_net",
        seq: 1,
        kind: "agent_message",
        payload: { text: "离线完成摘要" },
        created_at: 1001,
      },
    ],
  });
  expect(failed?.status).toBe("failed");
  expect(getCapsuleAutoSync("task_1")?.status).toBe("failed");

  const retried = await syncCompletedTurnToCapsule(
    "task_1",
    makeCompletedTurn("turn_net"),
    {
      ...makeDetail(),
      items: [
        {
          id: "i_msg",
          session_id: "s1",
          turn_id: "turn_net",
          seq: 1,
          kind: "agent_message",
          payload: { text: "离线完成摘要" },
          created_at: 1001,
        },
      ],
    },
    { force: true },
  );
  expect(retried?.status).toBe("synced");
  expect(hubSpy).toHaveBeenCalledTimes(2);
});

test("Carbon #9: 团队飞书源项目未配个人 OAuth 时不弹个人配置警告黄条，改展示团队同步提示", async () => {
  vi.spyOn(api, "listTasks").mockResolvedValue([]);
  vi.spyOn(api, "listProjects").mockResolvedValue([
    {
      id: "proj_team",
      space_id: "sp_team",
      name: "团队测试项目",
      remote_url: null,
      local_path: null,
      hub_project_id: "hp_1",
      created_at: 1,
      updated_at: 1,
      rev: 1,
    },
  ]);
  vi.spyOn(api, "listSpaces").mockResolvedValue([
    { id: "sp_team", kind: "team", name: "测试团队", created_at: 1, updated_at: 1, rev: 1 } as never,
  ]);
  vi.spyOn(api, "hubSpaces").mockResolvedValue([
    { space_id: "sp_team", connected: true, hub_url: "https://hub.example.com", team_name: "测试团队" } as never,
  ]);
  vi.spyOn(api, "pendingApprovals").mockResolvedValue([]);
  vi.spyOn(api, "taskBriefs").mockResolvedValue([]);
  vi.spyOn(api, "getSettings").mockResolvedValue({} as never);
  vi.spyOn(api, "agentsList").mockResolvedValue([]);
  vi.spyOn(api, "feishuMentionSources").mockResolvedValue([]);
  vi.spyOn(api, "appInfo").mockResolvedValue({ device_id: "d1", os: "macos" } as never);
  vi.spyOn(api, "feishuConfig").mockResolvedValue({
    app_id: "",
    has_app_secret: false,
    api_base: "",
    identity: null,
  } as never);
  vi.spyOn(api, "feishuListBindings").mockResolvedValue([]);
  vi.spyOn(api, "feishuListItems").mockResolvedValue([]);

  await actions.refresh();

  const el = document.createElement("div");
  document.body.appendChild(el);
  const root = createRoot(el);
  await act(async () => {
    root.render(<FeishuPage initialProject="proj_team" />);
  });
  await act(async () => {
    await new Promise((r) => setTimeout(r, 20));
  });

  expect(el.querySelector('[data-testid="feishu-team-source-banner"]')).not.toBeNull();
  expect(el.querySelector('[data-testid="feishu-personal-warn-banner"]')).toBeNull();
  expect(el.textContent).toContain("团队飞书源由团队中心自动同步");
  expect(el.textContent).toContain("暂无本机文档绑定");

  await act(async () => root.unmount());
  el.remove();
});
