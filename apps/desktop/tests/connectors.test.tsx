// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { ConnectorListResponse, ConnectorView } from "../src/api";
import { ConnectorsSection, parseArgsInput } from "../src/pages/ConnectorsSection";

const mocks = vi.hoisted(() => ({
  connectorsList: vi.fn(),
  connectorsSave: vi.fn(),
  connectorsSetEnabled: vi.fn(),
  connectorsDelete: vi.fn(),
  connectorsTestConnection: vi.fn(),
  connectorsOpenEnvSettings: vi.fn(),
  confirmDialog: vi.fn(),
  toast: vi.fn(),
  toastError: vi.fn(),
}));

vi.mock("../src/api", () => ({
  api: {
    connectorsList: mocks.connectorsList,
    connectorsSave: mocks.connectorsSave,
    connectorsSetEnabled: mocks.connectorsSetEnabled,
    connectorsDelete: mocks.connectorsDelete,
    connectorsTestConnection: mocks.connectorsTestConnection,
    connectorsOpenEnvSettings: mocks.connectorsOpenEnvSettings,
  },
  timeAgo: () => "刚刚",
  errText: String,
}));

vi.mock("../src/store", () => {
  const state = {
    projects: [
      {
        id: "proj-1",
        name: "示例项目",
        local_path: "/tmp/demo",
        remote_url: null,
        space_id: "personal",
        default_branch: "main",
        created_at: 1,
        updated_at: 1,
      },
    ],
  };
  return {
    useStore: (sel: (s: typeof state) => unknown) => sel(state),
    getState: () => state,
    toast: mocks.toast,
    toastError: mocks.toastError,
  };
});

vi.mock("../src/components/Modals", () => ({
  confirmDialog: mocks.confirmDialog,
}));

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

let container: HTMLDivElement;
let root: ReturnType<typeof createRoot>;

beforeEach(() => {
  container = document.createElement("div");
  document.body.append(container);
  root = createRoot(container);
  mocks.confirmDialog.mockResolvedValue(true);
});

afterEach(async () => {
  await act(() => root.unmount());
  container.remove();
  vi.clearAllMocks();
});

const emptyResp = (): ConnectorListResponse => ({
  connectors: [],
  credential_backend: "macos_keychain",
  credential_backend_label: "macOS 系统钥匙串",
  windows_env_settings_supported: false,
});

const makeConnector = (overrides: Partial<ConnectorView> = {}): ConnectorView => ({
  id: "conn-1",
  name: "工单 MCP",
  server_name: "mcp_ticket",
  enabled: true,
  transport: "mcp_http",
  url: "https://mcp.example.com/mcp",
  command: "",
  args: [],
  auth_mode: "keyring",
  token_env_var: "",
  env_var_present: false,
  token_configured: true,
  credential_error: null,
  readonly_only: false,
  project_scope: "all",
  enabled_project_ids: [],
  discovered_tools: [],
  last_checked_at: null,
  last_error: null,
  legacy_source: null,
  grafana: null,
  created_at: 1,
  updated_at: 1,
  ...overrides,
});

function setInputValue(el: HTMLInputElement | HTMLTextAreaElement, value: string) {
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, "value")!.set!;
  setter.call(el, value);
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

test("空状态不展示 PDS/Grafana/Apifox 预设卡片，仅提供添加连接器入口", async () => {
  mocks.connectorsList.mockResolvedValue(emptyResp());
  await act(async () => {
    root.render(<ConnectorsSection />);
  });

  const text = container.textContent ?? "";
  expect(text).toContain("尚未添加连接器");
  expect(text).toContain("可连接远程服务或运行本机命令");
  expect(text).not.toMatch(/挂载|预塞|MCP|Stdio/);
  expect(text).toContain("添加连接器");
  expect(text).not.toContain("PDS");
  expect(text).not.toContain("Grafana");
  expect(text).not.toContain("Apifox");
});

test("自定义添加保存后才出现在列表，并支持启停、测试连接、编辑与删除", async () => {
  let stored: ConnectorView[] = [];
  mocks.connectorsList.mockImplementation(async () => ({
    ...emptyResp(),
    connectors: stored,
  }));
  mocks.connectorsSave.mockImplementation(async (req) => {
    const item = makeConnector({
      id: req.id ?? "conn-new",
      name: req.name ?? "工单 MCP",
      url: req.url ?? "https://mcp.example.com/mcp",
      auth_mode: req.auth_mode ?? "none",
      enabled: req.enabled ?? true,
    });
    const idx = stored.findIndex((x) => x.id === item.id);
    if (idx >= 0) stored[idx] = item;
    else stored = [...stored, item];
    return item;
  });
  mocks.connectorsSetEnabled.mockImplementation(async (id, enabled) => {
    stored = stored.map((x) => (x.id === id ? { ...x, enabled } : x));
    return stored.find((x) => x.id === id)!;
  });
  mocks.connectorsTestConnection.mockResolvedValue({
    ok: true,
    message: "连接成功：发现 2 个可用工具",
    server_name: "ticket-mcp",
    server_version: "1.0",
    protocol_version: "2025-03-26",
    latency_ms: 42,
    tools: [],
    readonly_count: 2,
    filtered_write_count: 0,
    sample_labels: [],
  });
  mocks.connectorsDelete.mockImplementation(async (id) => {
    stored = stored.filter((x) => x.id !== id);
  });

  await act(async () => {
    root.render(<ConnectorsSection />);
  });

  // 1. 点击「添加连接器」进入表单，填写名称与 MCP 地址后保存
  const addBtn = [...container.querySelectorAll("button")].find((b) =>
    b.textContent?.includes("添加连接器"),
  )!;
  await act(async () => addBtn.click());

  const nameInput = container.querySelector<HTMLInputElement>('input[aria-label="连接器名称"]')!;
  const urlInput = container.querySelector<HTMLInputElement>('input[aria-label="MCP 服务地址"]')!;
  await act(async () => {
    setInputValue(nameInput, "工单 MCP");
    setInputValue(urlInput, "https://mcp.example.com/mcp");
  });

  const saveBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "保存")!;
  await act(async () => saveBtn.click());

  expect(mocks.connectorsSave).toHaveBeenCalledWith(
    expect.objectContaining({
      name: "工单 MCP",
      transport: "mcp_http",
      url: "https://mcp.example.com/mcp",
    }),
  );
  expect(container.textContent).toContain("工单 MCP");
  expect(container.textContent).toContain("https://mcp.example.com/mcp");

  // 2. 列表内测试连接
  const testBtn = container.querySelector<HTMLButtonElement>('button[aria-label="测试连接 工单 MCP"]')!;
  await act(async () => testBtn.click());
  expect(mocks.connectorsTestConnection).toHaveBeenCalledWith("conn-new");
  expect(mocks.toast).toHaveBeenCalledWith("工单 MCP 连接正常", "连接成功：发现 2 个可用工具", "success");

  // 3. 列表内停用开关
  const toggle = container.querySelector<HTMLInputElement>('input[aria-label="启用 工单 MCP"]')!;
  await act(async () => toggle.click());
  expect(mocks.connectorsSetEnabled).toHaveBeenCalledWith("conn-new", false);

  // 4. 列表内编辑名称并保存
  const editBtn = container.querySelector<HTMLButtonElement>('button[aria-label="编辑 工单 MCP"]')!;
  await act(async () => editBtn.click());
  const editName = container.querySelector<HTMLInputElement>('input[aria-label="连接器名称"]')!;
  await act(async () => setInputValue(editName, "工单中心"));
  const saveEditBtn = [...container.querySelectorAll("button")].find((b) => b.textContent?.trim() === "保存")!;
  await act(async () => saveEditBtn.click());
  expect(container.textContent).toContain("工单中心");

  // 5. 删除后回到空状态
  const delBtn = container.querySelector<HTMLButtonElement>('button[aria-label="删除 工单中心"]')!;
  await act(async () => delBtn.click());
  expect(mocks.connectorsDelete).toHaveBeenCalledWith("conn-new");
  expect(container.textContent).toContain("尚未添加连接器");
});

test("已有已迁移的连接器直接显示在列表中且可正常管理", async () => {
  mocks.connectorsList.mockResolvedValue({
    ...emptyResp(),
    connectors: [
      makeConnector({
        id: "legacy-pds",
        name: "PDS",
        server_name: "pds",
        url: "https://pds.internal/mcp",
        auth_mode: "env_var",
        token_env_var: "DEVPULSE_PDS_MCP_TOKEN",
        env_var_present: true,
        readonly_only: true,
        project_scope: "selected",
        enabled_project_ids: ["proj-1"],
        legacy_source: "legacy_pds",
      }),
    ],
  });

  await act(async () => {
    root.render(<ConnectorsSection />);
  });

  const text = container.textContent ?? "";
  expect(text).toContain("PDS");
  expect(text).toContain("https://pds.internal/mcp");
  expect(text).toContain("环境变量 DEVPULSE_PDS_MCP_TOKEN");
  expect(text).toContain("已启用 · 仅 1 个项目");
  expect(text).not.toContain("Grafana");
});

test("parseArgsInput 正确解析空格、引号与多行参数", () => {
  expect(parseArgsInput("")).toEqual([]);
  expect(parseArgsInput("-y @scope/mcp-server --port 8080")).toEqual(["-y", "@scope/mcp-server", "--port", "8080"]);
  expect(parseArgsInput('--dir "/my path/a b" --flag')).toEqual(["--dir", "/my path/a b", "--flag"]);
  expect(parseArgsInput("-y\n@scope/mcp-server\n/path with space")).toEqual([
    "-y",
    "@scope/mcp-server",
    "/path with space",
  ]);
});
