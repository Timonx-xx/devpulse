// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";

vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn(async () => () => {}), emit: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn(async () => []) }));
vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

import {
  api,
  type HubMigrationStatus,
  type HubProbeResult,
  type HubSpaceState,
  type MigrationCounts,
  type MigrationImportReport,
} from "../src/api";
import { ChangeHubUrlDialog } from "../src/components/ChangeHubUrlDialog";
import {
  buildMemberSwitchNotice,
  buildMigrationReportMarkdown,
  HubMigrationWizard,
} from "../src/components/HubMigrationWizard";

let el: HTMLDivElement;
let root: Root;

const baseCounts: MigrationCounts = {
  users_total: 6,
  users_active: 5,
  users_disabled: 1,
  invites_active: 2,
  projects_total: 3,
  projects_active: 3,
  project_members: 12,
  project_env_branches: 4,
  capsules: 18,
  capsule_events: 42,
  capsule_attachments: 5,
  capsule_attachment_objects: 4,
  capsule_attachment_cipher_bytes: 1_500_000,
  kb_entries: 25,
  kb_revisions: 60,
  kb_blobs: 55,
  store_items: 7,
  store_versions: 11,
  store_blobs: 14,
  feishu_configured: true,
  feishu_ws_enabled: true,
  feishu_member_bindings: 5,
  feishu_project_bindings: 3,
  feishu_capsule_cards: 9,
  requirement_batches: 2,
  requirement_items: 15,
  replica_configured: true,
  replica_manifests: 3,
  replica_vaults: 1,
  replica_epoch_certs: 1,
  replica_devices: 5,
  audit_logs: 88,
};

const sampleTeam: HubSpaceState = {
  space_id: "sp_1",
  team_id: "team-aaa-111",
  name: "研发一队",
  url: "https://old-hub.example.com",
  connected: true,
  user: { id: "u1", username: "owner", display_name: "超管", role: "admin" },
};

const setInputValue = (input: HTMLInputElement, value: string) => {
  Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value);
  input.dispatchEvent(new Event("input", { bubbles: true }));
};

const findBtn = (text: string) =>
  [...document.querySelectorAll<HTMLButtonElement>("button")].find((b) =>
    b.textContent?.includes(text),
  );

beforeEach(() => {
  el = document.body.appendChild(document.createElement("div"));
  root = createRoot(el);
});

afterEach(async () => {
  await act(async () => root.unmount());
  el.remove();
  vi.restoreAllMocks();
});

test("ChangeHubUrlDialog 强制校验 team_id 一致性，不一致时拦截切换，一致时允许一步重登切换", async () => {
  const probeMock = vi.spyOn(api, "hubProbe");
  const changeMock = vi.spyOn(api, "hubChangeUrl").mockResolvedValue({
    space: { ...sampleTeam, url: "https://new-hub.example.com" },
    reauthenticated: true,
    synced_projects: 3,
    team_id_verified: true,
    message: "已切换",
  });
  const onSwitched = vi.fn();

  await act(async () => {
    root.render(
      <ChangeHubUrlDialog team={sampleTeam} onClose={() => {}} onSwitched={onSwitched} />,
    );
  });

  const urlInput = document.querySelector<HTMLInputElement>('input[aria-label="新团队中心地址"]')!;
  const passInput = document.querySelector<HTMLInputElement>('input[aria-label="重新登录密码"]')!;

  // 1. 探测到不同 team_id -> 红色阻断，切换按钮保持禁用
  probeMock.mockResolvedValueOnce({
    url: "https://wrong-team.example.com",
    latency_ms: 22,
    version: "0.2.0",
    schema: 8,
    commit: "abc",
    features: ["hub_migration"],
    has_migration_feature: true,
    protocol_ok: true,
    protocol_error: null,
    initialized: true,
    closed: false,
    team_id: "team-zzz-999",
    team_name: "隔壁团队",
    migration_status: "active",
    migrated_to: null,
    team_id_status: "mismatch",
    can_import: false,
    can_switch_to: false,
  } as HubProbeResult);

  await act(async () => setInputValue(urlInput, "https://wrong-team.example.com"));
  await act(async () => findBtn("测试连接并校验团队")!.click());

  expect(document.body.textContent).toContain("团队标识不一致（已拦截切换）");
  expect(findBtn("仅切换地址")!.disabled).toBe(true);
  expect(findBtn("切换并重新登录")!.disabled).toBe(true);

  // 2. 探测到同一 team_id -> 解锁并成功调用 hubChangeUrl
  probeMock.mockResolvedValueOnce({
    url: "https://new-hub.example.com",
    latency_ms: 15,
    version: "0.2.0",
    schema: 8,
    commit: "def",
    features: ["hub_migration"],
    has_migration_feature: true,
    protocol_ok: true,
    protocol_error: null,
    initialized: true,
    closed: false,
    team_id: "team-aaa-111",
    team_name: "研发一队",
    migration_status: "active",
    migrated_to: null,
    team_id_status: "match",
    can_import: false,
    can_switch_to: true,
  } as HubProbeResult);

  await act(async () => setInputValue(urlInput, "https://new-hub.example.com"));
  await act(async () => findBtn("测试连接并校验团队")!.click());
  expect(document.body.textContent).toContain("team_id 一致，可安全切换");
  expect(findBtn("仅切换地址")!.disabled).toBe(false);

  await act(async () => setInputValue(passInput, "SecretPass123"));
  expect(findBtn("切换并重新登录")!.disabled).toBe(false);

  await act(async () => findBtn("切换并重新登录")!.click());
  expect(changeMock).toHaveBeenCalledWith(
    "sp_1",
    "https://new-hub.example.com",
    "owner",
    "SecretPass123",
  );
  expect(onSwitched).toHaveBeenCalledTimes(1);
});

test("HubMigrationWizard 展示完整迁移范围与不迁移清单，并完成导出-导入校验-报告流程", async () => {
  const statusPayload: HubMigrationStatus = {
    team_id: "team-aaa-111",
    team_name: "研发一队",
    is_owner: true,
    is_admin: true,
    status: "active",
    target_hub_url: null,
    frozen_at: null,
    frozen_by: null,
    migrated_at: null,
    bundle_sha256: null,
    note: null,
    updated_at: 1000,
    feishu_ws_enabled: true,
    feishu_ws_connected: true,
    counts: baseCounts,
    not_migrated: [
      { key: "session_tokens", label: "在线登录令牌（tokens）", reason: "迁移后统一清零" },
    ],
    version: "0.2.0",
    schema: 8,
    commit: "abc123",
  };
  let exportedOnce = false;
  const hubMock = vi.spyOn(api, "hub").mockImplementation(async (_m, path) => {
    // 导出后旧中心会带回上次记录的目标地址，不能覆盖用户刚探测过的地址
    if (path === "/api/migration/status") return { ...statusPayload, target_hub_url: exportedOnce ? "https://stale-hub.example.com" : null };
    return { ok: true };
  });
  vi.spyOn(api, "hubMigrationExport").mockResolvedValue({
    file_path: "/tmp/team.dpmig",
    file_size: 2_048_000,
    manifest: {
      format_version: 1,
      bundle_id: "mig_01",
      team_id: "team-aaa-111",
      team_name: "研发一队",
      source_hub_version: "0.2.0",
      source_schema_version: 8,
      exported_at: 2000,
      exported_by: "owner",
      counts: baseCounts,
      hashes: {
        db_sha256: "dbhash",
        master_key_sha256: "keyhash",
        attachments_merkle_sha256: "atthash",
        payload_sha256: "payhash",
        ciphertext_sha256: "cthash",
        manifest_sha256: "manhash",
      },
      not_migrated: statusPayload.not_migrated,
    },
  });
  const importReport: MigrationImportReport = {
    ok: true,
    bundle_id: "mig_01",
    team_id: "team-aaa-111",
    team_name: "研发一队",
    imported_at: 3000,
    counts_matched: true,
    expected_counts: baseCounts,
    actual_counts: baseCounts,
    hashes_verified: {
      db_sha256: "dbhash",
      master_key_sha256: "keyhash",
      attachments_merkle_sha256: "atthash",
      payload_sha256: "payhash",
      ciphertext_sha256: "cthash",
      manifest_sha256: "manhash",
    },
    restored_attachment_files: 4,
    restored_attachment_bytes: 1_500_000,
    feishu_config_verified: true,
    feishu_app_id: "cli_app_1",
    feishu_ws_enabled: true,
    feishu_ws_reconnected: true,
    backup_material_verified: true,
    not_migrated: statusPayload.not_migrated,
  };
  const importMock = vi.spyOn(api, "hubMigrationImport").mockResolvedValue(importReport);

  await act(async () => {
    root.render(
      <HubMigrationWizard team={sampleTeam} onClose={() => {}} onOpenSwitchUrl={() => {}} />,
    );
  });

  // Step 1 显示完整迁移范围与显式不迁移项
  expect(document.body.textContent).toContain("全部胶囊加密附件对象");
  expect(document.body.textContent).toContain("在线登录令牌（tokens）");

  const targetInput = document.querySelector<HTMLInputElement>('input[aria-label="目标新 Hub 地址"]')!;
  const passInput = document.querySelector<HTMLInputElement>('input[aria-label="迁移包加密口令"]')!;
  await act(async () => setInputValue(targetInput, "https://new-hub.example.com"));
  await act(async () => setInputValue(passInput, "MigratePass#2026"));

  vi.spyOn(api, "hubProbe").mockResolvedValue({
    url: "https://new-hub.example.com",
    can_import: true,
    initialized: false,
    setup_token_required: false,
    has_migration_feature: true,
    closed: false,
    latency_ms: 12,
    version: "0.2.96",
    schema: 9,
  } as HubProbeResult);
  const freeze = () => findBtn("冻结旧中心并一键生成迁移包")!;
  expect(freeze().disabled).toBe(true);
  await act(async () => findBtn("探测新中心")!.click());
  expect(freeze().disabled).toBe(false);
  // 改址后必须立即失效旧探测结果，阻止误冻结旧中心（Carbon #2 / Opus C2）
  await act(async () => setInputValue(targetInput, "https://old-hub.example.com"));
  expect(freeze().disabled).toBe(true);
  await act(async () => setInputValue(targetInput, "https://new-hub.example.com"));
  expect(freeze().disabled).toBe(true);
  await act(async () => findBtn("探测新中心")!.click());
  expect(freeze().disabled).toBe(false);

  // Step 1 -> Step 2 导出
  exportedOnce = true;
  await act(async () => findBtn("冻结旧中心并一键生成迁移包")!.click());
  expect(document.body.textContent).toContain("加密迁移包已落盘并完成外层哈希验真");

  // Step 2 -> Step 3 -> Step 4 导入校验
  await act(async () => findBtn("下一步：导入到新中心并校验")!.click());
  await act(async () => findBtn("开始导入新中心并校验")!.click());
  expect(importMock).toHaveBeenCalledWith(
    "https://new-hub.example.com",
    "/tmp/team.dpmig",
    "MigratePass#2026",
    { setupToken: null, reconnectFeishu: true },
  );
  expect(document.body.textContent).toContain("计数与哈希 100% 一致");
  expect(document.body.textContent).toContain("旧中心已断开，新中心已自动重连飞书机器人连接");

  // 导入完成后回到第 1 步改成别的地址：封存与广播仍只能指向实际导入成功的中心
  const step = (n: number) => document.querySelectorAll<HTMLButtonElement>(".mig-step-btn")[n - 1];
  await act(async () => step(1).click());
  await act(async () => setInputValue(document.querySelector<HTMLInputElement>('input[aria-label="目标新 Hub 地址"]')!, "https://never-probed.example.com"));
  await act(async () => step(4).click());

  // 封存旧中心
  await act(async () => findBtn("封存旧中心并向成员广播新地址")!.click());
  expect(hubMock).toHaveBeenCalledWith(
    "POST",
    "/api/migration/complete",
    { target_hub_url: "https://new-hub.example.com", bundle_sha256: "cthash" },
    "sp_1",
  );

  // Markdown 报告与成员切换通知
  const md = buildMigrationReportMarkdown({
    oldUrl: sampleTeam.url,
    newUrl: "https://new-hub.example.com",
    exported: null,
    imported: importReport,
    oldHubSealed: true,
  });
  expect(md).toContain("team-aaa-111");
  expect(md).toContain("dbhash");
  expect(md).toContain("在线登录令牌（tokens）");

  const notice = buildMemberSwitchNotice("研发一队", "team-aaa-111", "https://new-hub.example.com");
  expect(notice).toContain("https://new-hub.example.com");
  expect(notice).toContain("team-aaa-111");
});
