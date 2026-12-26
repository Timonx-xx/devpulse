// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type CapsuleItem } from "../src/api";
import { canCancelClaimedCapsule, canDeletePoolCapsule, HubCapsuleView } from "../src/pages/CapsulesPage";
import { AuditDialog } from "../src/components/TeamOwner";
import * as Modals from "../src/components/Modals";

let el: HTMLDivElement;
let root: Root;

beforeEach(() => {
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});

afterEach(() => {
  act(() => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});

function mkCapsule(overrides: Partial<CapsuleItem> = {}): CapsuleItem {
  return {
    id: "cap_1",
    no: 42,
    from_user: "u_reporter",
    from_name: "提单人",
    to_user: "u_claimer",
    to_name: "认领人",
    title: "修复支付超时",
    body: "复现步骤",
    project_id: "p1",
    project_name: "支付网关",
    project_remote: null,
    task_title: null,
    status: "accepted",
    source_kind: "manual",
    created_at: 1_700_000_000_000,
    updated_at: 1_700_000_000_000,
    comments: 0,
    ...overrides,
  };
}

describe("claimed capsule cancel/stop permission guard", () => {
  it("only permits claimer, reporter, or admin and rejects unrelated members or terminal states", () => {
    const cap = mkCapsule();
    expect(canCancelClaimedCapsule(cap, { id: "u_claimer", role: "member" })).toBe(true);
    expect(canCancelClaimedCapsule(cap, { id: "u_reporter", role: "member" })).toBe(true);
    expect(canCancelClaimedCapsule(cap, { id: "u_admin", role: "admin" })).toBe(true);
    // 普通项目维护者（role='member' 且非认领人/提单人）不得显示取消/停止按钮
    expect(canCancelClaimedCapsule(cap, { id: "u_maintainer", role: "member", project_role: "maintainer" })).toBe(false);
    expect(canCancelClaimedCapsule(cap, { id: "u_other", role: "member" })).toBe(false);
    // 终态不可取消
    expect(canCancelClaimedCapsule(mkCapsule({ status: "done" }), { id: "u_admin", role: "admin" })).toBe(false);
    expect(canCancelClaimedCapsule(mkCapsule({ status: "cancelled" }), { id: "u_claimer", role: "member" })).toBe(false);
    expect(canCancelClaimedCapsule(mkCapsule({ status: "pool", to_user: null }), { id: "u_admin", role: "admin" })).toBe(false);
    // 优先信任服务端 can_cancel 标记（例如飞书绑定提单人或服务端拒绝）
    expect(canCancelClaimedCapsule(mkCapsule({ from_user: "feishu-sync", can_cancel: true }), { id: "u_bound_rep", role: "member" })).toBe(true);
    expect(canCancelClaimedCapsule(mkCapsule({ can_cancel: false }), { id: "u_other", role: "member" })).toBe(false);

    // 待认领池删除权限同步兼容 can_cancel
    expect(canDeletePoolCapsule(mkCapsule({ status: "pool", to_user: null, from_user: "feishu-sync", can_cancel: true }), { id: "u_bound_rep", role: "member" })).toBe(true);
    expect(canDeletePoolCapsule(mkCapsule({ status: "pool", to_user: null, can_cancel: false }), { id: "u_other", role: "member" })).toBe(false);
  });

  it("hides cancel/stop button in HubCapsuleView for unauthorized users and calls /cancel for authorized claimer", async () => {
    const capUnauthorized = mkCapsule({ can_cancel: false });
    const hubSpy = vi.spyOn(api, "hub").mockResolvedValue({ capsule: capUnauthorized, events: [] });

    await act(async () => {
      root.render(
        <HubCapsuleView id="cap_1" spaceId="sp_1" me={{ id: "u_other", role: "member" }} onClose={() => {}} />,
      );
    });
    const denyBtn = [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      b.textContent?.includes("取消 / 停止"),
    );
    expect(denyBtn).toBeUndefined();

    // 认领人视角：按钮可见，点击确认后调用 POST /api/capsules/cap_1/cancel
    const capClaimer = mkCapsule({ can_cancel: true });
    hubSpy.mockReset();
    hubSpy.mockImplementation(async (method, path) => {
      if (method === "GET") return { capsule: capClaimer, events: [] };
      if (method === "POST" && path === "/api/capsules/cap_1/cancel") {
        return { ok: true, capsule: { ...capClaimer, status: "cancelled", can_cancel: false } };
      }
      return {};
    });
    vi.spyOn(Modals, "confirmDialog").mockResolvedValue(true);

    await act(async () => {
      root.render(
        <HubCapsuleView key="claimer" id="cap_1" spaceId="sp_1" me={{ id: "u_claimer", role: "member" }} onClose={() => {}} />,
      );
    });
    const allowBtn = [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
      b.textContent?.includes("取消 / 停止"),
    );
    expect(allowBtn).toBeTruthy();

    await act(async () => {
      allowBtn!.click();
    });
    expect(hubSpy).toHaveBeenCalledWith("POST", "/api/capsules/cap_1/cancel", {}, "sp_1");
  });

  it("renders capsule cancel and cancel_denied audit entries in readable Chinese", async () => {
    vi.spyOn(api, "hub").mockResolvedValue({
      logs: [
        {
          seq: 2,
          at: Date.now(),
          actor_id: "u_other",
          actor_name: "无关成员",
          action: "capsule.cancel_denied",
          target_kind: "capsule",
          target_id: "cap_1",
          project_id: "p1",
          detail: { no: 42, reason: "仅认领人、提单人或管理员可取消/停止" },
        },
        {
          seq: 1,
          at: Date.now() - 1000,
          actor_id: "u_claimer",
          actor_name: "认领人",
          action: "capsule.cancel",
          target_kind: "capsule",
          target_id: "cap_1",
          project_id: "p1",
          detail: { no: 42, role_label: "认领人" },
        },
      ],
      has_more: false,
    });

    await act(async () => {
      root.render(<AuditDialog spaceId="sp_1" isAdmin={true} onClose={() => {}} />);
    });
    expect(document.body.textContent).toContain("越权尝试取消/停止协作胶囊 #H-42");
    expect(document.body.textContent).toContain("取消/停止协作胶囊 #H-42（身份：认领人）");
  });
});
