// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(async () => {}) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import { api, type CapsuleItem } from "../src/api";
import { HubCapsuleView } from "../src/pages/CapsulesPage";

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

const capsule = (state?: "retrying" | "blocked") =>
  ({
    id: "cap_1", no: 7, from_user: "u1", from_name: "甲", to_user: "u1", to_name: "甲", title: "t", body: "b",
    project_remote: null, task_title: null, status: "done", source_kind: "feishu_record", created_at: 1, updated_at: 1, comments: 0,
    source_meta: { last_writeback: { attempted: true, ok: false, state, error: "记录已被删除" } },
  }) as unknown as CapsuleItem;

it("回写待处理时显示原因，并可手动重试", async () => {
  const hub = vi.spyOn(api, "hub").mockImplementation(async (method) =>
    method === "GET" ? { capsule: capsule("blocked"), events: [] } : { ok: true, queued: 1 });
  await act(async () => root.render(<HubCapsuleView id="cap_1" spaceId="sp" me={{ id: "u1", role: "member" }} onClose={() => {}} />));
  expect(document.body.textContent).toContain("需要处理后重试：记录已被删除");
  const btn = [...document.querySelectorAll("button")].find((b) => b.textContent === "立即重试")!;
  await act(async () => btn.click());
  expect(hub).toHaveBeenCalledWith("POST", "/api/capsules/cap_1/writeback/retry", {}, "sp");
});

it("旧版 Hub 不返回状态时不显示重试入口", async () => {
  vi.spyOn(api, "hub").mockResolvedValue({ capsule: capsule(undefined), events: [] });
  await act(async () => root.render(<HubCapsuleView id="cap_1" spaceId="sp" me={{ id: "u1", role: "member" }} onClose={() => {}} />));
  expect(document.body.textContent).not.toContain("立即重试");
});

it("#H-57 桌面负责人与飞书原表不一致时展示差异横幅、飞书昵称提示并支持双向一键对齐", async () => {
  const mismatchCapsule = {
    id: "cap_57",
    no: 57,
    from_user: "feishu-sync",
    from_name: "测试小王",
    to_user: "member_b",
    to_name: "成员乙",
    to_feishu_name: "成员甲",
    title: "首页白屏排查",
    body: "- 负责人：成员甲",
    project_remote: null,
    task_title: null,
    status: "accepted",
    source_kind: "feishu_record",
    created_at: 1,
    updated_at: 1,
    comments: 0,
    source_meta: {
      assignee_mismatch: true,
      feishu_assignee_name: "成员甲",
      feishu_assignee_user_id: "pengpeng",
    },
  } as unknown as CapsuleItem;

  const hub = vi.spyOn(api, "hub").mockImplementation(async (method, path) => {
    if (method === "GET") return { capsule: mismatchCapsule, events: [] };
    if (path === "/api/capsules/cap_57/sync-assignee") return { ok: true, assignee_name: "成员甲" };
    return { ok: true };
  });

  await act(async () =>
    root.render(<HubCapsuleView id="cap_57" spaceId="sp" me={{ id: "member_b", role: "member" }} onClose={() => {}} />),
  );
  expect(document.body.textContent).toContain("（飞书账号：成员甲）");
  expect(document.body.textContent).toContain("桌面负责人「成员乙」与飞书原表负责人「成员甲」不一致");

  const adoptBtn = [...document.querySelectorAll("button")].find((b) => b.textContent?.includes("按飞书同步（成员甲）"))!;
  await act(async () => adoptBtn.click());
  expect(hub).toHaveBeenCalledWith(
    "POST",
    "/api/capsules/cap_57/sync-assignee",
    { direction: "adopt_feishu" },
    "sp",
  );

  const pushBtn = [...document.querySelectorAll("button")].find((b) => b.textContent?.includes("回写「成员乙」到飞书"))!;
  await act(async () => pushBtn.click());
  expect(hub).toHaveBeenCalledWith(
    "POST",
    "/api/capsules/cap_57/sync-assignee",
    { direction: "push_hub" },
    "sp",
  );
});

it("v0.2.104 飞书绑错/串绑账号时明确提示多维表实显姓名与撞名成员并引导解绑重绑", async () => {
  const crossBoundCapsule = {
    id: "cap_66",
    no: 66,
    from_user: "peng",
    from_name: "成员甲",
    to_user: "member_b",
    to_name: "成员乙",
    to_feishu_name: "成员甲",
    to_feishu_open_id_tail: "cc97",
    title: "DP101-C8-MAP 负责人映射实测",
    body: "- 负责人：成员乙",
    project_remote: null,
    task_title: null,
    status: "accepted",
    source_kind: "feishu_record",
    created_at: 1,
    updated_at: 1,
    comments: 0,
    source_meta: {
      assignee_field: "负责人",
      feishu_raw_assignee_name: "成员甲",
      feishu_account_mismatch: true,
      feishu_account_name: "成员甲",
      feishu_account_collision_user: "成员甲",
    },
  } as unknown as CapsuleItem;

  vi.spyOn(api, "hub").mockResolvedValue({ capsule: crossBoundCapsule, events: [] });
  await act(async () =>
    root.render(<HubCapsuleView id="cap_66" spaceId="sp" me={{ id: "member_b", role: "member" }} onClose={() => {}} />),
  );
  const text = document.body.textContent ?? "";
  expect(text).toContain("飞书多维表「负责人」列当前实际显示为「成员甲」");
  expect(text).toContain("尾号 …cc97");
  expect(text).toContain("与团队成员「成员甲」同名，疑似绑错飞书账号");
  expect(text).toContain("请前往「团队 → 飞书」解绑后由本人重新绑定");
});

it("飞书未返回昵称时只说明显示限制，不提示绑错账号", async () => {
  const capsule = {
    id: "cap_74", no: 74, from_user: "peng", from_name: "成员甲", to_user: "member_b", to_name: "成员乙",
    to_feishu_name: null, to_feishu_open_id_tail: "576f", title: "C8-NICK", body: "", project_remote: null, task_title: null,
    status: "accepted", source_kind: "feishu_record", created_at: 1, updated_at: 1, comments: 0,
    source_meta: { assignee_field: "负责人", assignee_name: "成员乙", feishu_name_missing: true },
  } as unknown as CapsuleItem;
  vi.spyOn(api, "hub").mockResolvedValue({ capsule, events: [] });
  await act(async () =>
    root.render(<HubCapsuleView id="cap_74" spaceId="sp" me={{ id: "member_b", role: "member" }} onClose={() => {}} />),
  );
  const text = document.body.textContent ?? "";
  expect(text).toContain("飞书没有返回「成员乙」所绑账号（尾号 …576f）的昵称");
  expect(text).toContain("这不代表绑错账号");
  expect(text).not.toContain("疑似绑错");
  expect(text).not.toContain("当前实际显示为");
});
