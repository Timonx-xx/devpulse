// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import {
  api,
  type AgentDiscovery,
  type AgentProbe,
  type CapsuleStorageOverview,
  type EngineSettings,
  type HubMigrationStatus,
  type HubProbeResult,
  type HubSpaceState,
  type MigrationCounts,
  type TaskDetail,
} from "../src/api";
import { setAllExpertFlags, setExpertFlag } from "../src/expertMode";
import { actions, getState } from "../src/store";
import { AgentsSection } from "../src/pages/AgentsSection";
import { SessionInfo } from "../src/components/SessionInfo";
import { SyncSection } from "../src/pages/SyncSection";
import { PersonalDocsAdvanced } from "../src/pages/PersonalDocsAdvanced";
import { TeamStoragePanel } from "../src/components/TeamStoragePanel";
import { HubMigrationWizard } from "../src/components/HubMigrationWizard";
import { DEFAULT_STORAGE_POLICY } from "../src/capsuleAttachments";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: vi.fn(), openPath: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));

let el: HTMLDivElement;
let root: Root;

beforeEach(() => {
  localStorage.clear();
  setAllExpertFlags(false);
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});

test("P0: Agent 详情页探活失败点设置按钮展开驱动参数而非自我跳转，且默认权限命名统一", async () => {
  const goSpy = vi.spyOn(actions, "go").mockImplementation(() => {});
  const agent = {
    id: "codex",
    name: "Codex",
    vendor: "OpenAI",
    driver: "codex_app_server",
    driver_label: "原生 Codex App-Server",
    builtin: true,
    enabled: true,
    found: true,
    binary_path: "/opt/homebrew/bin/codex",
    args: [],
    custom_models: [],
  } as unknown as AgentDiscovery;
  const failedProbe: AgentProbe = {
    id: "codex",
    name: "Codex",
    driver: "codex_app_server",
    found: true,
    state: "unavailable",
    ok: false,
    binary_path: "/opt/homebrew/bin/codex",
    version: "0.35.0",
    account_summary: null,
    protocol_info: null,
    capabilities: [],
    error: "连接超时",
    elapsed_ms: 1200,
    diagnostics: { root_cause_summary: "连接超时", suggestions: [] },
  };
  vi.spyOn(api, "agentsScan").mockResolvedValue([agent]);
  vi.spyOn(api, "agentsCheckVersions").mockResolvedValue([]);
  vi.spyOn(api, "agentModels").mockResolvedValue([]);
  vi.spyOn(api, "agentProbe").mockResolvedValue(failedProbe);
  vi.spyOn(api, "agentProfileInspect").mockResolvedValue({
    agent_id: "codex",
    project_id: null,
    watch_fingerprint: "fp",
    capability: { tier: "hard_isolation", badge: "硬隔离", can_toggle_skills: true, can_toggle_mcp: true, note: "" },
    rules: [],
    skills: [],
    mcps: [],
    total_rules_tokens: 0,
    total_skills_dir_tokens: 0,
    total_mcp_schema_tokens: 0,
    has_unknown_mcp_tools: false,
    scanned_at_ms: 1,
  });
  vi.spyOn(api, "agentExtensionOverridesGet").mockResolvedValue({ global: {}, projects: {} });
  Object.assign(getState(), { discoveredAgents: [agent], agentProbes: { codex: failedProbe }, agentVersions: {}, agentUpgrading: {}, projects: [] });

  await act(async () => {
    root.render(<AgentsSection s={{ mode: "auto" } as EngineSettings} save={vi.fn()} />);
  });

  // 默认权限命名与 SecurityPolicyPicker 统一
  expect(el.textContent).toContain("每次询问");
  expect(el.textContent).toContain("工作区自动");
  expect(el.textContent).toContain("全部允许");
  expect(el.textContent).not.toContain("严格监督");
  expect(el.textContent).not.toContain("完全放开");

  // 进入详情页，点击探活面板中的「展开驱动与启动参数」，直接展开高级配置而非触发 actions.go 自我跳转
  await act(async () => el.querySelector<HTMLButtonElement>(".agent-row-btn")!.click());
  const openBtn = [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("展开驱动与启动参数"),
  )!;
  expect(openBtn).toBeTruthy();
  await act(async () => openBtn.click());
  expect(goSpy).not.toHaveBeenCalled();
  expect(el.textContent).toContain("驱动协议（原生 / ACP）");
});

test("P1: SessionInfo 原始 Token 计数受 expertMode.tokenBill 门控", async () => {
  Object.assign(getState(), { deviceId: "d", devices: { d: "开发机" }, agents: [], live: {}, details: {} });
  const detail = {
    task: { id: "t1", title: "测试", status: "done", project_id: "p1", last_activity_at: Date.now() },
    sessions: [{ id: "s1", exec_device: "d", engine: "codex", branch: "main", workspace_mode: "worktree", status: "idle" }],
    turns: [{ id: "u1", session_id: "s1", status: "completed", started_at: Date.now() - 5000, ended_at: Date.now() }],
    items: [],
    usage: [{ turn_id: "u1", model: "gpt-5.4", effort: "high", input: 1000, cached: 0, output: 500, reasoning: 0, total: 1500 }],
  } as unknown as TaskDetail;

  await act(async () => {
    root.render(<SessionInfo detail={detail} project="支付网关" close={() => {}} />);
  });
  expect(el.querySelector('[data-testid="info-elapsed"]')?.textContent).not.toContain("Token");

  await act(async () => setExpertFlag("tokenBill", true));
  expect(el.querySelector('[data-testid="info-elapsed"]')?.textContent).toContain("Token");
});

test("P1/P2: PersonalDocsAdvanced 单应用模式下折叠独立文档应用配置并隐藏回调端口 17879", async () => {
  vi.spyOn(api, "feishuConfig").mockResolvedValue({
    app_id: "cli_demo",
    has_app_secret: true,
    oauth_port: 17879,
    poll_enabled: true,
    poll_interval_secs: 300,
    shared_with_bot: true,
    user_authorized: true,
    identity: { name: "张三", bound_at: Date.now() },
  } as never);

  await act(async () => {
    root.render(<PersonalDocsAdvanced />);
  });
  expect(el.textContent).toContain("已与聊天机器人共用同一飞书应用");
  expect(el.querySelector('input[aria-label="飞书 App ID"]')).toBeNull();
  expect(el.textContent).not.toContain("本地回调端口");

  const toggle = [...el.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes("改用独立文档应用"),
  )!;
  await act(async () => toggle.click());
  expect(el.querySelector('input[aria-label="飞书 App ID"]')).not.toBeNull();
  expect(el.textContent).not.toContain("本地回调端口");
});

test("P2: SyncSection 隐藏同步仓历史压缩行与立即压缩按钮", async () => {
  vi.spyOn(api, "syncStatus").mockResolvedValue({
    enabled: true,
    target: "git@github.com:demo/sync.git",
    device_name: "MacMini",
    share_task_titles: false,
    last_ok_at: Date.now(),
    last_error: null,
    devices: {},
    conflicts: [],
    history_commits: 42,
    compact_trigger_commits: 200,
    keep_recent_commits: 30,
    last_compact_at: null,
  } as never);

  await act(async () => {
    root.render(<SyncSection />);
  });
  expect(el.textContent).toContain("立即同步");
  expect(el.textContent).not.toContain("同步仓历史压缩");
  expect(el.textContent).not.toContain("立即压缩");
});

test("P2: TeamStoragePanel 配额 6 参数默认折叠，点击后展开保存", async () => {
  const overview: CapsuleStorageOverview = {
    policy: DEFAULT_STORAGE_POLICY,
    usage: {
      used_bytes: 100 * 1024 * 1024,
      cipher_bytes: 101 * 1024 * 1024,
      logical_bytes: 120 * 1024 * 1024,
      dedup_saved_bytes: 20 * 1024 * 1024,
      object_count: 5,
      attachment_count: 6,
      orphan_objects: 0,
      usage_percent: 10,
      warning_triggered: false,
    },
    top_capsules: [],
    snapshot_inline_limit_bytes: 256 * 1024,
  };
  vi.spyOn(api, "hub").mockResolvedValue(overview as never);

  await act(async () => {
    root.render(<TeamStoragePanel spaceId="sp-1" />);
  });
  expect(el.querySelector('[data-testid="storage-save-policy-btn"]')).toBeNull();
  await act(async () => el.querySelector<HTMLButtonElement>('[data-testid="storage-policy-toggle"]')!.click());
  expect(el.querySelector('[data-testid="storage-save-policy-btn"]')).not.toBeNull();
});

test("P2: HubMigrationWizard Step 3 复用 Step 1 地址与口令不重复表单，Step 2 折叠 29 行计数表", async () => {
  const counts: MigrationCounts = {
    users_total: 2, users_active: 2, users_disabled: 0, invites_active: 0, projects_total: 1, projects_active: 1,
    project_members: 2, project_env_branches: 0, capsules: 1, capsule_events: 1, capsule_attachments: 0,
    capsule_attachment_objects: 0, capsule_attachment_cipher_bytes: 0, kb_entries: 1, kb_revisions: 1, kb_blobs: 1,
    store_items: 0, store_versions: 0, store_blobs: 0, feishu_configured: false, feishu_ws_enabled: false,
    feishu_member_bindings: 0, feishu_project_bindings: 0, feishu_capsule_cards: 0, requirement_batches: 0,
    requirement_items: 0, replica_configured: false, replica_manifests: 0, replica_vaults: 0, replica_epoch_certs: 0,
    replica_devices: 0, audit_logs: 1,
  };
  const team: HubSpaceState = {
    space_id: "sp_1", team_id: "team-1", name: "研发队", url: "https://old.example.com", connected: true,
    user: { id: "u1", username: "owner", display_name: "超管", role: "admin" },
  };
  vi.spyOn(api, "hub").mockResolvedValue({
    team_id: "team-1", team_name: "研发队", is_owner: true, is_admin: true, status: "active",
    target_hub_url: null, frozen_at: null, frozen_by: null, migrated_at: null, bundle_sha256: null, note: null,
    updated_at: 1, feishu_ws_enabled: false, feishu_ws_connected: false, counts, not_migrated: [],
    version: "0.2.0", schema: 13, commit: "abc",
  } as HubMigrationStatus as never);
  vi.spyOn(api, "hubProbe").mockResolvedValue({
    url: "https://new.example.com", can_import: true, initialized: false, setup_token_required: false,
    has_migration_feature: true, closed: false, latency_ms: 10, version: "0.2.0", schema: 13,
  } as HubProbeResult);
  vi.spyOn(api, "hubMigrationExport").mockResolvedValue({
    file_path: "/tmp/m.dpmig",
    file_size: 1024,
    manifest: {
      format_version: 1, bundle_id: "b1", team_id: "team-1", team_name: "研发队",
      source_hub_version: "0.2.0", source_schema_version: 13, exported_at: 1, exported_by: "owner",
      counts,
      hashes: { db_sha256: "dbh", master_key_sha256: "mkh", attachments_merkle_sha256: "amh", payload_sha256: "ph", ciphertext_sha256: "ch", manifest_sha256: "mh" },
      not_migrated: [],
    },
  });

  await act(async () => {
    root.render(<HubMigrationWizard team={team} onClose={() => {}} onOpenSwitchUrl={() => {}} />);
  });
  const setVal = (inp: HTMLInputElement, val: string) => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(inp, val);
    inp.dispatchEvent(new Event("input", { bubbles: true }));
  };
  await act(async () => setVal(document.querySelector<HTMLInputElement>('input[aria-label="目标新 Hub 地址"]')!, "https://new.example.com"));
  await act(async () => setVal(document.querySelector<HTMLInputElement>('input[aria-label="迁移包加密口令"]')!, "StrongPass#2027"));
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("探测新中心"))!.click());
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("冻结旧中心并一键生成迁移包"))!.click());

  // Step 2: 详细 29 行计数表与 SHA-256 默认折叠
  expect(document.querySelector(".mig-table")).toBeNull();
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="mig-step2-details-toggle"]')!.click());
  expect(document.querySelector(".mig-table")).not.toBeNull();

  // Step 3: 自动复用 Step 1 地址与口令，不再渲染重复输入框；点击「修改目标或口令」可展开编辑
  await act(async () => [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) => b.textContent?.includes("下一步：导入到新中心并校验"))!.click());
  expect(document.querySelector('[data-testid="mig-step3-summary"]')?.textContent).toContain("已复用第 1 步");
  expect(document.querySelector('input[placeholder="与导出时相同的口令"]')).toBeNull();
  await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="mig-step3-edit-toggle"]')!.click());
  expect(document.querySelector('input[placeholder="与导出时相同的口令"]')).not.toBeNull();
});
