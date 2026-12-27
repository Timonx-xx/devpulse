// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ProjectFeishuBindingsDialog } from "../src/pages/TeamPage";
import { api, type HubFeishuBinding, type HubProject } from "../src/api";

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));
vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));
vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn(() => Promise.resolve()),
}));
vi.mock("../src/components/Modals", () => ({
  confirmDialog: vi.fn(() => Promise.resolve(true)),
  promptDialog: vi.fn(() => Promise.resolve(null)),
}));
vi.mock("../src/store", () => ({
  actions: { go: vi.fn() },
  activeTeamOf: () => null,
  localSpaceOf: () => null,
  scopedProjectsOf: () => [],
  toast: vi.fn(),
  toastError: vi.fn(),
  useStore: () => null,
}));
vi.mock("../src/api", () => ({
  api: {
    hub: vi.fn(),
    hubState: vi.fn(),
  },
  errText: String,
  onHubEvent: vi.fn(() => Promise.resolve(() => {})),
  timeAgo: () => "刚刚",
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

const sampleProject: HubProject = {
  id: "proj_pay",
  slug: "pay",
  name: "支付网关",
  repo_key: null,
  sanitized_remote: null,
  visibility: "private",
  my_role: "maintainer",
  is_member: true,
  member_count: 3,
  archived_at: null,
  created_by: "owner",
  created_at: 1,
  updated_at: 1,
};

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

const flush = () =>
  act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });

function setInputValue(el: HTMLInputElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;
  setter?.call(el, value);
  el.dispatchEvent(new Event("input", { bubbles: true }));
  el.dispatchEvent(new Event("change", { bubbles: true }));
}

test("项目飞书源配置支持版本类默认分组、字段映射及一键读取表格字段", async () => {
  let bindings: HubFeishuBinding[] = [
    {
      id: "bind_1",
      project_id: "proj_pay",
      doc_url: "https://acme.feishu.cn/base/App1?table=tbl_1",
      doc_type: "bitable",
      doc_token: "App1",
      table_id: "tbl_1",
      view_id: null,
      kind: "buglist",
      title: "支付缺陷表",
      intake_form_url: null,
      writeback_enabled: true,
      poll_enabled: true,
      last_synced_at: 1000,
      last_error: null,
      created_by: "owner",
      created_at: 1,
      updated_at: 1,
      intake_config: {
        default_group: "v1.0",
        on_missing_option: "fallback_empty",
        group_semantic: "version",
        field_mapping: { version: "归属迭代", priority: null, assignee: null },
        detected_group: {
          field_name: "归属迭代",
          field_type: 3,
          options: ["v1.0", "v1.1"],
          semantic: "version",
          reason: "已识别「归属迭代」为版本类分组",
        },
      },
    },
  ];
  let savedPayload: any = null;

  vi.mocked(api.hub).mockImplementation(async (method, path, body) => {
    if (method === "GET" && path === "/api/projects/proj_pay/feishu-bindings") {
      return { bindings };
    }
    if (method === "GET" && path.startsWith("/api/projects/proj_pay/feishu-bindings/bind_1/fields")) {
      return {
        table_id: "tbl_1",
        table_name: "缺陷单",
        fields: [
          { field_id: "f1", field_name: "标题", field_type: 1, options: [] },
          {
            field_id: "f2",
            field_name: "迭代版本",
            field_type: 3,
            options: [
              { id: "o1", name: "v1.1" },
              { id: "o2", name: "v1.2" },
            ],
          },
          { field_id: "f3", field_name: "优先级", field_type: 3, options: [{ id: "p0", name: "P0" }] },
        ],
        detected: { version: "迭代版本", priority: "优先级", assignee: null },
        detection: {
          field_name: "迭代版本",
          field_type: 3,
          options: ["v1.1", "v1.2"],
          semantic: "version",
          reason: "已识别「迭代版本」为版本类分组（选项含：v1.1、v1.2）",
        },
      };
    }
    if (method === "PUT" && path === "/api/projects/proj_pay/feishu-bindings/bind_1") {
      savedPayload = body;
      bindings = bindings.map((b) => (b.id === "bind_1" ? { ...b, intake_config: (body as any).intake_config } : b));
      return { binding: bindings[0] };
    }
    return {};
  });

  await act(async () => {
    root.render(
      <ProjectFeishuBindingsDialog spaceId="sp_team" project={sampleProject} canManage onClose={vi.fn()} />,
    );
  });
  await flush();

  expect(document.body.textContent).toContain("分组：版本类");
  expect(document.body.textContent).toContain("默认分组：v1.0");
  expect(document.body.textContent).toContain("分组列：归属迭代");

  const configBtn = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).find((b) => b.textContent?.includes("配置映射"));
  await act(async () => {
    configBtn!.click();
  });

  const inspectBtn = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).find((b) =>
    b.textContent?.includes("读取表格字段"),
  );
  await act(async () => {
    inspectBtn!.click();
  });
  await flush();

  expect(document.body.textContent).toContain("已读取子表「缺陷单」共 3 列");
  const colChip = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button.pill")).find((b) => b.textContent === "迭代版本");
  await act(async () => {
    colChip!.click();
  });
  await flush();

  const optChip = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button.pill")).find((b) => b.textContent === "v1.1");
  await act(async () => {
    optChip!.click();
  });

  const prioInput = document.body.querySelector<HTMLInputElement>('input[placeholder*="优先级"]');
  await act(async () => {
    setInputValue(prioInput!, "优先级");
  });

  const saveBtn = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).find((b) => b.textContent?.includes("保存映射"));
  await act(async () => {
    saveBtn!.click();
  });
  await flush();

  expect(savedPayload.intake_config.default_group).toBe("v1.1");
  expect(savedPayload.intake_config.group_semantic).toBe("version");
  expect(savedPayload.intake_config.field_mapping).toEqual({
    version: "迭代版本",
    priority: "优先级",
    assignee: null,
  });
});

test("状态类分组明示识别结果并支持编辑流转映射；识别不确定时展示待确认提示且空分组兜底", async () => {
  let bindings: HubFeishuBinding[] = [
    {
      id: "bind_status",
      project_id: "proj_pay",
      doc_url: "https://acme.feishu.cn/base/AppSt?table=tbl_st",
      doc_type: "bitable",
      doc_token: "AppSt",
      table_id: "tbl_st",
      view_id: null,
      kind: "buglist",
      title: "状态分组表",
      intake_form_url: null,
      writeback_enabled: true,
      poll_enabled: true,
      last_synced_at: 1000,
      last_error: null,
      created_by: "owner",
      created_at: 1,
      updated_at: 1,
      intake_config: {
        group_semantic: "status",
        status_mapping: { initial: "待实现", in_progress: null, done: "已实现", cancelled: null },
        field_mapping: { version: "分组" },
        detected_group: {
          field_name: "分组",
          field_type: 3,
          options: ["待实现", "已实现", "已通过"],
          semantic: "status",
          reason: "已识别「分组」为状态类分组（选项含：待实现、已实现、已通过）",
          suggested_status_mapping: { initial: "待实现", done: "已实现" },
        },
      },
    },
    {
      id: "bind_uncertain",
      project_id: "proj_pay",
      doc_url: "https://acme.feishu.cn/base/AppUnc?table=tbl_unc",
      doc_type: "bitable",
      doc_token: "AppUnc",
      table_id: "tbl_unc",
      view_id: null,
      kind: "buglist",
      title: "分类缺陷表",
      intake_form_url: null,
      writeback_enabled: true,
      poll_enabled: true,
      last_synced_at: null,
      last_error: null,
      created_by: "owner",
      created_at: 2,
      updated_at: 2,
      intake_config: {
        group_semantic: "auto",
        detected_group: {
          field_name: "分组",
          field_type: 3,
          options: ["前端", "后端"],
          semantic: "uncertain",
          reason: "「分组」选项（前端、后端）无法确定为版本类或状态类，请在配置页手动选择",
        },
      },
    },
  ];
  let savedStatusPayload: any = null;

  vi.mocked(api.hub).mockImplementation(async (method, path, body) => {
    if (method === "GET" && path === "/api/projects/proj_pay/feishu-bindings") {
      return { bindings };
    }
    if (method === "PUT" && path === "/api/projects/proj_pay/feishu-bindings/bind_status") {
      savedStatusPayload = body;
      bindings = bindings.map((b) =>
        b.id === "bind_status" ? { ...b, intake_config: (body as any).intake_config } : b,
      );
      return { binding: bindings[0] };
    }
    return {};
  });

  await act(async () => {
    root.render(
      <ProjectFeishuBindingsDialog spaceId="sp_team" project={sampleProject} canManage onClose={vi.fn()} />,
    );
  });
  await flush();

  // 状态类明示徽标 + 不确定待确认兜底提示
  expect(document.body.textContent).toContain("分组：状态类（初始 待实现）");
  expect(document.body.textContent).toContain("分组语义待确认（空分组兜底）");

  // 打开状态类映射编辑并修改完成映射为「已通过」
  const configBtns = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).filter((b) =>
    b.textContent?.includes("配置映射"),
  );
  await act(async () => {
    configBtns[0]!.click();
  });
  expect(document.body.textContent).toContain("表格已有选项：待实现 / 已实现 / 已通过");
  const doneInput = document.body.querySelector<HTMLInputElement>('input[placeholder*="已实现"]');
  expect(doneInput?.value).toBe("已实现");
  await act(async () => {
    setInputValue(doneInput!, "已通过");
  });

  const saveBtn = Array.from(document.body.querySelectorAll<HTMLButtonElement>("button")).find((b) => b.textContent?.includes("保存映射"));
  await act(async () => {
    saveBtn!.click();
  });
  await flush();

  expect(savedStatusPayload.intake_config.group_semantic).toBe("status");
  expect(savedStatusPayload.intake_config.status_mapping.initial).toBe("待实现");
  expect(savedStatusPayload.intake_config.status_mapping.done).toBe("已通过");
});
