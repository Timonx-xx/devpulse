import { useCallback, useEffect, useRef, useState } from "react";
import {
  api,
  errText,
  type HubMigrationStatus,
  type HubProbeResult,
  type HubSpaceState,
  type MigrationCounts,
  type MigrationExportResult,
  type MigrationImportReport,
} from "../api";
import { formatBytesHuman } from "../capsuleAttachments";
import { toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";

type WizardStep = 1 | 2 | 3 | 4;

interface CountRowSpec {
  key: keyof MigrationCounts;
  label: string;
  format?: (v: number | boolean) => string;
}

export const MIGRATION_COUNT_ROWS: CountRowSpec[] = [
  { key: "users_total", label: "成员账号（含密码哈希）" },
  { key: "users_disabled", label: "已停用成员" },
  { key: "invites_active", label: "有效邀请码" },
  { key: "projects_total", label: "团队项目" },
  { key: "project_members", label: "项目成员授权" },
  { key: "project_env_branches", label: "环境分支映射" },
  { key: "capsules", label: "协作胶囊" },
  { key: "capsule_events", label: "胶囊回复与事件" },
  { key: "capsule_attachments", label: "胶囊附件记录" },
  { key: "capsule_attachment_objects", label: "附件加密对象文件" },
  {
    key: "capsule_attachment_cipher_bytes",
    label: "附件加密总大小",
    format: (v) => formatBytesHuman(Number(v) || 0),
  },
  { key: "kb_entries", label: "共享知识库条目" },
  { key: "kb_revisions", label: "共享知识库历史修订" },
  { key: "kb_blobs", label: "共享知识库正文对象" },
  { key: "store_items", label: "共享中心条目" },
  { key: "store_versions", label: "共享中心版本" },
  { key: "store_blobs", label: "共享中心文件对象" },
  {
    key: "feishu_configured",
    label: "飞书应用加密配置",
    format: (v) => (v ? "已配置" : "未配置"),
  },
  {
    key: "feishu_ws_enabled",
    label: "飞书机器人连接开关",
    format: (v) => (v ? "已开启" : "未开启"),
  },
  { key: "feishu_member_bindings", label: "飞书成员身份绑定" },
  { key: "feishu_project_bindings", label: "飞书项目文档源绑定" },
  { key: "feishu_capsule_cards", label: "飞书交互卡片状态" },
  { key: "requirement_batches", label: "需求拆解批次" },
  { key: "requirement_items", label: "需求拆解条目" },
  {
    key: "replica_configured",
    label: "多端备份密钥材料",
    format: (v) => (v ? "已配置" : "未配置"),
  },
  { key: "replica_manifests", label: "多端备份清单" },
  { key: "replica_vaults", label: "备份密钥保险箱" },
  { key: "replica_epoch_certs", label: "备份纪元证书" },
  { key: "audit_logs", label: "审计日志" },
];

function fmtCountVal(spec: CountRowSpec, counts: MigrationCounts): string {
  const val = counts[spec.key];
  if (spec.format) return spec.format(val);
  return String(val);
}

function generateStrongPassphrase(): string {
  const alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";
  const bytes = new Uint8Array(24);
  if (typeof crypto !== "undefined" && crypto.getRandomValues) {
    crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  const chars = Array.from(bytes, (b) => alphabet[b % alphabet.length]);
  return `${chars.slice(0, 6).join("")}-${chars.slice(6, 12).join("")}-${chars.slice(12, 18).join("")}-${chars.slice(18, 24).join("")}`;
}

export function buildMigrationReportMarkdown(params: {
  oldUrl: string;
  newUrl: string;
  exported: MigrationExportResult | null;
  imported: MigrationImportReport;
  oldHubSealed: boolean;
}): string {
  const { oldUrl, newUrl, exported, imported, oldHubSealed } = params;
  const rows = MIGRATION_COUNT_ROWS.map((spec) => {
    const exp = fmtCountVal(spec, imported.expected_counts);
    const act = fmtCountVal(spec, imported.actual_counts);
    const ok = exp === act ? "✅ 一致" : "❌ 不一致";
    return `| ${spec.label} | ${exp} | ${act} | ${ok} |`;
  });
  const notMigrated = imported.not_migrated
    .map((item) => `- **${item.label}**：${item.reason}`)
    .join("\n");
  return [
    `# Miaomo 团队中心换服务器迁移报告`,
    ``,
    `- **团队名称**：${imported.team_name}`,
    `- **团队标识（team_id）**：\`${imported.team_id}\``,
    `- **迁移包编号**：\`${imported.bundle_id}\``,
    `- **原中心地址**：${oldUrl}（当前状态：${oldHubSealed ? "已只读封存并广播新地址" : "只读冻结中"}）`,
    `- **新中心地址**：${newUrl}`,
    `- **导入校验时间**：${new Date(imported.imported_at).toLocaleString()}`,
    exported ? `- **本地迁移包**：\`${exported.file_path}\`（${formatBytesHuman(exported.file_size)}）` : "",
    ``,
    `## 1. 完整性哈希校验（全部通过）`,
    `- 数据库快照 SHA-256：\`${imported.hashes_verified.db_sha256}\``,
    `- 主密钥材料 SHA-256：\`${imported.hashes_verified.master_key_sha256}\``,
    `- 附件集合汇总哈希：\`${imported.hashes_verified.attachments_merkle_sha256}\``,
    `- 内层载荷 SHA-256：\`${imported.hashes_verified.payload_sha256}\``,
    `- 加密包密文 SHA-256：\`${imported.hashes_verified.ciphertext_sha256}\``,
    ``,
    `## 2. 飞书与备份材料核验`,
    `- 飞书加密配置解密校验：${imported.feishu_config_verified ? `✅ 通过（App ID: \`${imported.feishu_app_id || "未填"}\`）` : "未配置飞书"}`,
    `- 飞书机器人连接切换：${imported.feishu_ws_enabled ? (imported.feishu_ws_reconnected ? "✅ 旧中心已断开，新中心已自动重连" : "⚠️ 已开启但未自动重连，请在新中心飞书页手动重连") : "未启用飞书机器人"}`,
    `- 附件加密对象落盘校验：已恢复 ${imported.restored_attachment_files} 个对象（${formatBytesHuman(imported.restored_attachment_bytes)}）`,
    `- 多端备份密钥材料校验：${imported.backup_material_verified ? "✅ 通过" : "⚠️ 请检查"}`,
    ``,
    `## 3. 逐项条目计数核对（${imported.counts_matched ? "全部一致" : "存在差异"}）`,
    `| 数据项 | 导出清单 | 新中心实测 | 校验结果 |`,
    `| --- | ---: | ---: | :---: |`,
    ...rows,
    ``,
    `## 4. 不迁移或自动重置项（显式说明）`,
    notMigrated,
  ]
    .filter((line) => line !== "")
    .join("\n");
}

export function buildMemberSwitchNotice(teamName: string, teamId: string, newUrl: string): string {
  return [
    `【Miaomo 团队中心迁移通知】`,
    `团队「${teamName}」已迁至新服务器地址：`,
    `新中心地址：${newUrl}`,
    `团队标识（team_id）：${teamId}`,
    ``,
    `请各位同事在 Miaomo 客户端完成地址切换（10 秒搞定，本机仓库绑定与历史任务不会丢失）：`,
    `1. 打开左侧「团队」页，点击顶部迁移提示条的「立即切换到新地址」（或在「团队中心地址」卡片点击「更换地址…」）；`,
    `2. 粘贴上方新中心地址并点击「测试连接并校验团队」，确认显示 team_id 一致；`,
    `3. 输入你原来的用户名和密码点击「切换并重新登录」，项目、共享知识库、协作胶囊、共享中心与飞书绑定均已自动就绪。`,
  ].join("\n");
}

export function HubMigrationWizard({
  team,
  onClose,
  onOpenSwitchUrl,
  onStatusChanged,
}: {
  team: HubSpaceState;
  onClose: () => void;
  onOpenSwitchUrl: (targetUrl: string) => void;
  onStatusChanged?: () => void;
}) {
  const [step, setStep] = useState<WizardStep>(1);
  const [status, setStatus] = useState<HubMigrationStatus | null>(null);
  const [loadingStatus, setLoadingStatus] = useState(true);
  const [statusErr, setStatusErr] = useState<string | null>(null);

  const [targetUrl, setTargetUrl] = useState("");
  const targetRef = useRef("");
  const [setupToken, setSetupToken] = useState("");
  const [probingTarget, setProbingTarget] = useState(false);
  const [targetProbe, setTargetProbe] = useState<HubProbeResult | null>(null);
  const [targetProbeErr, setTargetProbeErr] = useState<string | null>(null);

  const [passphrase, setPassphrase] = useState("");
  const [freezeOnExport, setFreezeOnExport] = useState(true);
  const [reconnectFeishu, setReconnectFeishu] = useState(true);
  const [showStep1Adv, setShowStep1Adv] = useState(false);
  const [showStep2Details, setShowStep2Details] = useState(false);
  const [editStep3Params, setEditStep3Params] = useState(false);
  const [showStep3Adv, setShowStep3Adv] = useState(false);

  const [busy, setBusy] = useState(false);
  const [actionErr, setActionErr] = useState<string | null>(null);
  const [exported, setExported] = useState<MigrationExportResult | null>(null);
  const [imported, setImported] = useState<MigrationImportReport | null>(null);
  const [oldHubSealed, setOldHubSealed] = useState(false);
  // 实际导入成功的地址。之后再改输入框，也只能封存、切换到这个地址
  const [importedUrl, setImportedUrl] = useState("");

  const loadStatus = useCallback(async () => {
    setLoadingStatus(true);
    setStatusErr(null);
    try {
      const res = await api.hub<HubMigrationStatus>("GET", "/api/migration/status", undefined, team.space_id);
      setStatus(res);
      // 用 ref 读最新输入：导出后刷新状态不能清掉已完成的探测与初始化口令
      if (res.target_hub_url && !targetRef.current) {
        changeTarget(res.target_hub_url);
      }
      if (res.status === "migrated") {
        setOldHubSealed(true);
      }
    } catch (e) {
      setStatusErr(errText(e));
    } finally {
      setLoadingStatus(false);
    }
  }, [team.space_id]);

  useEffect(() => {
    void loadStatus();
  }, [loadStatus]);

  const changeTarget = (url: string) => {
    targetRef.current = url;
    setTargetUrl(url);
    setTargetProbe(null);
    setTargetProbeErr(null);
    setSetupToken("");
  };

  const probeTarget = async () => {
    const clean = targetUrl.trim().replace(/\/+$/, "");
    if (!clean || !(clean.startsWith("http://") || clean.startsWith("https://"))) {
      setTargetProbe(null);
      setTargetProbeErr("请输入以 http:// 或 https:// 开头的新 Hub 地址");
      return;
    }
    setProbingTarget(true);
    setTargetProbeErr(null);
    try {
      const p = await api.hubProbe(clean, null);
      setTargetProbe(p);
      if (p.setup_token_required === false) {
        setSetupToken("");
      }
    } catch (e) {
      setTargetProbe(null);
      setTargetProbeErr(errText(e));
    } finally {
      setProbingTarget(false);
    }
  };

  const handleExport = async () => {
    if (targetUrl.trim() && !targetReady) {
      setActionErr("请重新探测并确认目标为空白中心");
      return;
    }
    if ([...passphrase.trim()].length < 8) {
      setActionErr("请先设置至少 8 位的迁移包加密口令（可点右侧一键生成）");
      return;
    }
    setBusy(true);
    setActionErr(null);
    try {
      const res = await api.hubMigrationExport(team.space_id, passphrase.trim(), {
        targetHubUrl: targetUrl.trim() || null,
        freeze: freezeOnExport,
        pickSavePath: true,
      });
      setExported(res);
      toast(
        "加密迁移包已导出并验签落盘",
        freezeOnExport ? "旧中心已只读冻结并断开飞书机器人连接" : `文件大小 ${formatBytesHuman(res.file_size)}`,
        "success",
      );
      await loadStatus();
      onStatusChanged?.();
      setStep(2);
    } catch (e) {
      const msg = errText(e);
      if (!msg.includes("已取消")) {
        setActionErr(msg);
        toastError(e, "导出迁移包失败");
      }
    } finally {
      setBusy(false);
    }
  };

  const handlePickExistingBundle = async () => {
    setBusy(true);
    setActionErr(null);
    try {
      const res = await api.hubMigrationPickFile();
      if (status?.team_id && res.manifest.team_id !== status.team_id) {
        setActionErr(
          `所选迁移包的 team_id（${res.manifest.team_id}）与当前团队（${status.team_id}）不一致，已拦截`,
        );
        return;
      }
      setExported(res);
      toast("已加载本地迁移包", `清单与密文哈希校验通过（${formatBytesHuman(res.file_size)}）`, "success");
      setStep(3);
    } catch (e) {
      const msg = errText(e);
      if (!msg.includes("已取消")) {
        setActionErr(msg);
      }
    } finally {
      setBusy(false);
    }
  };

  const handleImport = async () => {
    if (!exported) {
      setActionErr("请先导出或选择 .dpmig 迁移包");
      return;
    }
    const cleanTarget = targetUrl.trim().replace(/\/+$/, "");
    if (!targetReady) {
      setActionErr("请重新探测并确认目标为空白中心");
      return;
    }
    if (!passphrase.trim()) {
      setActionErr("请输入迁移包加密口令");
      return;
    }
    if (targetProbe?.setup_token_required === true && !setupToken.trim()) {
      setActionErr("目标新 Hub 已开启初始化口令保护，请填写新中心初始化口令后再导入");
      return;
    }
    setBusy(true);
    setActionErr(null);
    try {
      const report = await api.hubMigrationImport(cleanTarget, exported.file_path, passphrase.trim(), {
        setupToken: targetProbe?.setup_token_required === false ? null : (setupToken.trim() || null),
        reconnectFeishu,
      });
      setImported(report);
      setImportedUrl(cleanTarget);
      toast("新中心导入并校验通过", "所有哈希、条目计数、飞书密文与附件对象均核验一致", "success");
      setStep(4);
    } catch (e) {
      const msg = errText(e);
      setActionErr(msg);
      toastError(e, "导入新中心失败（旧中心可一键回滚继续服务）");
    } finally {
      setBusy(false);
    }
  };

  const handleRollbackOldHub = async () => {
    const ok = await confirmDialog(
      "回滚并解冻旧中心继续服务",
      <>
        <p>确认解除旧中心（<code>{team.url}</code>）的只读冻结并恢复读写？</p>
        <p className="muted small">
          如果新中心已经启动了飞书机器人连接，请先停止新中心容器再解冻旧中心，防止双机器人同时响应同一飞书群。
        </p>
      </>,
      { okText: "确认回滚解冻", danger: true },
    );
    if (!ok) return;
    setBusy(true);
    setActionErr(null);
    try {
      await api.hub("POST", "/api/migration/unfreeze", {}, team.space_id);
      setOldHubSealed(false);
      toast("已回滚解冻旧中心", "旧中心已恢复正常写入并重连飞书机器人连接", "success");
      await loadStatus();
      onStatusChanged?.();
    } catch (e) {
      setActionErr(errText(e));
      toastError(e, "回滚解冻失败");
    } finally {
      setBusy(false);
    }
  };

  const handleSealOldHub = async () => {
    if (!importedUrl) {
      setActionErr("请先完成新中心导入校验");
      return;
    }
    setBusy(true);
    setActionErr(null);
    try {
      await api.hub(
        "POST",
        "/api/migration/complete",
        {
          target_hub_url: importedUrl,
          bundle_sha256: exported?.manifest.hashes.ciphertext_sha256 ?? imported?.hashes_verified.ciphertext_sha256,
        },
        team.space_id,
      );
      setOldHubSealed(true);
      toast("旧中心已只读封存并广播新地址", "成员端将自动看到一键切换提示", "success");
      await loadStatus();
      onStatusChanged?.();
    } catch (e) {
      setActionErr(errText(e));
      toastError(e, "封存旧中心失败");
    } finally {
      setBusy(false);
    }
  };

  const copyText = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast(`已复制${label}`, undefined, "success");
    } catch {
      toast("复制失败", "请手动选中复制", "warn");
    }
  };

  const tooLarge = (status?.estimated_bundle_bytes ?? 0) > (status?.max_bundle_bytes ?? Infinity);
  const isFrozenOrMigrated = status?.status === "frozen" || status?.status === "migrated";
  const cleanTarget = targetUrl.trim().replace(/\/+$/, "");
  const targetReady = !probingTarget && !!targetProbe && targetProbe.url.replace(/\/+$/, "") === cleanTarget && targetProbe.can_import;

  return (
    <Dialog
      title={`换服务器完整迁移向导 · ${team.name}`}
      wide
      onClose={onClose}
      actions={
        <>
          {isFrozenOrMigrated && !oldHubSealed && (
            <button
              type="button"
              className="btn danger"
              disabled={busy}
              onClick={handleRollbackOldHub}
            >
              回滚：解冻旧中心继续服务
            </button>
          )}
          <div className="spacer" />
          <button type="button" className="btn" disabled={busy} onClick={onClose}>
            关闭
          </button>
        </>
      }
    >
      <div className="mig-wizard">
        <div className="mig-stepper" role="tablist" aria-label="迁移步骤">
          {(
            [
              [1, "1. 检查范围与目标"],
              [2, "2. 冻结并导出迁移包"],
              [3, "3. 导入新中心与校验"],
              [4, "4. 封存切换与迁移报告"],
            ] as [WizardStep, string][]
          ).map(([n, label]) => (
            <button
              key={n}
              type="button"
              role="tab"
              aria-selected={step === n}
              className={"mig-step-btn" + (step === n ? " on" : "") + (step > n ? " done" : "")}
              onClick={() => setStep(n)}
            >
              {label}
            </button>
          ))}
        </div>

        {loadingStatus && !status && <p className="muted small">正在读取旧中心迁移状态与条目统计…</p>}
        {statusErr && (
          <div className="banner danger small" role="alert">
            <Icon name="alert" size={14} />
            <span className="banner-t">
              无法读取旧中心迁移状态：{statusErr}（请确认旧中心 Hub 已升级至支持 hub_migration 能力的镜像）
            </span>
            <button type="button" className="btn small" onClick={loadStatus}>重试</button>
          </div>
        )}

        {status && !status.is_owner && (
          <div className="banner warn small" role="alert">
            <Icon name="shield" size={14} />
            <span className="banner-t">仅团队超级管理员可执行整站导出、冻结、封存与回滚操作。</span>
          </div>
        )}

        {status && isFrozenOrMigrated && (
          <div className="banner warn small">
            <Icon name="shield" size={14} />
            <span className="banner-t">
              旧中心当前状态：<b>{status.status === "migrated" ? "已只读封存" : "迁移只读冻结中"}</b>
              （已拦截业务写入并断开旧中心飞书机器人连接，防双写防双机器人）
              {status.target_hub_url ? ` · 目标：${status.target_hub_url}` : ""}
            </span>
          </div>
        )}

        {actionErr && (
          <div className="banner danger small" role="alert">
            <Icon name="alert" size={14} />
            <span className="banner-t">{actionErr}</span>
          </div>
        )}

        {/* Step 1: 范围检查与目标新中心探测 */}
        {tooLarge && status && (
          <div className="mig-probe-card is-danger" role="alert">
            <b>数据太大，无法用迁移包搬迁</b>
            <p className="small">
              团队数据约 {formatBytesHuman(status.estimated_bundle_bytes ?? 0)}，新中心最多接收 {formatBytesHuman(status.max_bundle_bytes ?? 0)}。
              请先清理不需要的胶囊附件，或请运维停服后复制整个数据目录到新服务器。旧中心不受影响。
            </p>
          </div>
        )}

        {step === 1 && status && (
          <div className="mig-stack">
            <div className="mig-scope-grid">
              <div className="mig-scope-card is-included">
                <b>✅ 随迁移包完整迁移（加密 + 哈希与计数校验）</b>
                <ul>
                  <li>团队元数据、<code>team_id</code>、超级管理员归属与审计日志（{status.counts.audit_logs} 条）</li>
                  <li>全部成员账号与密码哈希（{status.counts.users_total} 人，迁移后原密码直接登录）、有效邀请码（{status.counts.invites_active} 个）</li>
                  <li>项目（{status.counts.projects_total} 个）、成员权限、环境分支映射与共享知识库（{status.counts.kb_entries} 篇）</li>
                  <li>协作胶囊（{status.counts.capsules} 条）、回复、需求拆解批次与<b>全部胶囊加密附件对象</b>（{status.counts.capsule_attachment_objects} 个，含 &gt;256 KiB 大附件，共 {formatBytesHuman(status.counts.capsule_attachment_cipher_bytes)}）</li>
                  <li>共享中心全部条目（{status.counts.store_items} 个）、历史版本与文件对象</li>
                  <li>飞书应用加密配置（{status.counts.feishu_configured ? "已配置" : "未配置"}）、成员绑定（{status.counts.feishu_member_bindings} 人）、项目飞书源与交互卡片状态</li>
                  <li>主密钥（<code>.hub-secret.key</code>）与多端备份密钥材料（{status.counts.replica_configured ? "已配置" : "未配置"}）</li>
                </ul>
              </div>
              <div className="mig-scope-card is-excluded">
                <b>⚠️ 迁移后自动重置 / 不随包搬迁（显式标注）</b>
                <ul>
                  {status.not_migrated.map((item) => (
                    <li key={item.key}>
                      <b>{item.label}</b>：{item.reason}
                    </li>
                  ))}
                </ul>
              </div>
            </div>

            <div className="mig-form-card">
              <h4>配置目标新 Hub 与迁移包加密口令</h4>
              <label className="field">
                <span>目标新 Hub 地址（已部署全新空白容器）</span>
                <div className="mig-inline">
                  <input
                    className="input"
                    aria-label="目标新 Hub 地址"
                    value={targetUrl}
                    onChange={(e) => changeTarget(e.target.value)}
                    placeholder="例如 https://new-hub.example.com"
                    disabled={busy || probingTarget}
                  />
                  <button
                    type="button"
                    className="btn small"
                    disabled={probingTarget || busy || !targetUrl.trim()}
                    onClick={probeTarget}
                  >
                    {probingTarget ? "探测中…" : "探测新中心"}
                  </button>
                </div>
              </label>

              {targetUrl.trim() && !targetProbe && !probingTarget && <p className="muted small">请探测目标中心，离线导出可留空地址。</p>}
              {targetProbeErr && <p className="danger small" role="alert">新中心探测失败：{targetProbeErr}</p>}
              {targetProbe && targetProbe.url.replace(/\/+$/, "") === cleanTarget && (
                <div className={"mig-probe-card " + (targetReady ? "is-ok" : "is-danger")} role="status">
                  <div className="mig-probe-head">
                    <b>
                      {targetReady
                        ? "新中心就绪：全新空白实例，支持整站迁移导入"
                        : targetProbe.initialized
                          ? "新中心已有数据：请勿覆盖已有团队，请使用空白新实例"
                          : !targetProbe.has_migration_feature
                            ? "新中心镜像过旧：缺少 hub_migration 能力，请先更新镜像"
                            : "新中心不可导入"}
                    </b>
                    <span className="muted small">
                      {targetProbe.latency_ms} ms · v{targetProbe.version} (Schema v{targetProbe.schema})
                    </span>
                  </div>
                </div>
              )}

              <div className="team-form-grid">
                <label className="field">
                  <span>迁移包加密口令（至少 8 位，导出和导入共用）</span>
                  <div className="mig-inline">
                    <input
                      className="input team-mono-input"
                      aria-label="迁移包加密口令"
                      type="text"
                      autoComplete="off"
                      value={passphrase}
                      onChange={(e) => setPassphrase(e.target.value)}
                      placeholder="输入至少 8 位强口令或点击生成"
                      disabled={busy}
                    />
                    <button
                      type="button"
                      className="btn small"
                      disabled={busy}
                      onClick={() => setPassphrase(generateStrongPassphrase())}
                    >
                      随机生成
                    </button>
                    {passphrase.trim() && (
                      <button
                        type="button"
                        className="btn small"
                        onClick={() => copyText(passphrase.trim(), "迁移口令")}
                      >
                        复制
                      </button>
                    )}
                  </div>
                </label>

                {!targetReady && <p role="status">{targetProbeErr || "请探测并确认目标为空白中心后再导入"}</p>}
              {targetProbe && !targetProbe.initialized && !targetProbe.closed && targetProbe.setup_token_required === true && (
                  <label className="field">
                    <span>
                      新中心初始化口令<em className="team-req" aria-hidden="true">*</em>
                      <span className="muted small">（必填）</span>
                    </span>
                    <input
                      className="input"
                      aria-label="新中心初始化口令"
                      aria-required="true"
                      required
                      type="password"
                      autoComplete="off"
                      value={setupToken}
                      onChange={(e) => setSetupToken(e.target.value)}
                      placeholder="请输入新服务器配置的 DEVPULSE_HUB_SETUP_TOKEN"
                      disabled={busy}
                    />
                  </label>
                )}
                {targetProbe && !targetProbe.initialized && !targetProbe.closed && targetProbe.setup_token_required == null && (
                  <label className="field">
                    <span>新中心初始化口令（旧版 Hub 兼容 · 选填）</span>
                    <input
                      className="input"
                      aria-label="新中心初始化口令"
                      type="password"
                      autoComplete="off"
                      value={setupToken}
                      onChange={(e) => setSetupToken(e.target.value)}
                      placeholder="若新服务器设置了 DEVPULSE_HUB_SETUP_TOKEN 请填写，未设置可留空"
                      disabled={busy}
                    />
                  </label>
                )}
              </div>

              <div>
                <button
                  type="button"
                  className="link small"
                  aria-expanded={showStep1Adv}
                  onClick={() => setShowStep1Adv((v) => !v)}
                >
                  {showStep1Adv ? "收起高级迁移选项" : "高级迁移选项（默认导出前只读冻结旧中心）"}
                </button>
                {showStep1Adv && (
                  <label className="mig-check" style={{ marginTop: 6 }}>
                    <input
                      type="checkbox"
                      checked={freezeOnExport}
                      onChange={(e) => setFreezeOnExport(e.target.checked)}
                      disabled={busy}
                    />
                    <span>导出前自动将旧中心设为只读冻结并断开旧中心飞书机器人连接（强烈推荐，彻底防双写与双机器人）</span>
                  </label>
                )}
              </div>

              <div className="team-panel-acts">
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy || tooLarge || (!!targetUrl.trim() && !targetReady) || !status.is_owner || [...passphrase.trim()].length < 8}
                  onClick={handleExport}
                >
                  {busy ? "正在冻结并生成加密迁移包…" : "冻结旧中心并一键生成迁移包 (.dpmig)"}
                </button>
                <button
                  type="button"
                  className="btn"
                  disabled={busy}
                  onClick={handlePickExistingBundle}
                >
                  已有本地 .dpmig 文件，直接去导入…
                </button>
              </div>
            </div>
          </div>
        )}

        {/* Step 2: 导出完成核验清单 */}
        {step === 2 && (
          <div className="mig-stack">
            {!exported ? (
              <div className="mig-form-card">
                <p className="muted">尚未导出迁移包。请先返回第 1 步一键生成，或加载已有本地迁移包。</p>
                <div className="team-panel-acts">
                  <button type="button" className="btn primary" onClick={() => setStep(1)}>返回第 1 步</button>
                  <button type="button" className="btn" onClick={handlePickExistingBundle}>选择已有 .dpmig 文件</button>
                </div>
              </div>
            ) : (
              <>
                <div className="mig-probe-card is-ok">
                  <div className="mig-probe-head">
                    <b>加密迁移包已落盘并完成外层哈希验真</b>
                    <span className="muted small">{formatBytesHuman(exported.file_size)}</span>
                  </div>
                  <div className="mig-hash-list small">
                    <div>本地路径：<code>{exported.file_path}</code></div>
                    <div>
                      成员 {exported.manifest.counts.users_total} 人 · 项目 {exported.manifest.counts.projects_total} 个 · 胶囊 {exported.manifest.counts.capsules} 条 · 知识库 {exported.manifest.counts.kb_entries} 篇 · 附件对象 {exported.manifest.counts.capsule_attachment_objects} 个
                    </div>
                  </div>
                  <button
                    type="button"
                    className="link small"
                    data-testid="mig-step2-details-toggle"
                    aria-expanded={showStep2Details}
                    onClick={() => setShowStep2Details((v) => !v)}
                  >
                    {showStep2Details ? "收起详细计数与 SHA-256 哈希" : `查看全部 ${MIGRATION_COUNT_ROWS.length} 项计数与 SHA-256 哈希`}
                  </button>
                </div>

                {showStep2Details && (
                  <>
                    <div className="mig-hash-list small">
                      <div>迁移包编号：<code>{exported.manifest.bundle_id}</code></div>
                      <div>密文 SHA-256：<code>{exported.manifest.hashes.ciphertext_sha256}</code></div>
                      <div>数据库 SHA-256：<code>{exported.manifest.hashes.db_sha256}</code></div>
                      <div>附件集合哈希：<code>{exported.manifest.hashes.attachments_merkle_sha256}</code></div>
                    </div>
                    <div className="mig-table-wrap">
                      <table className="mig-table">
                        <thead>
                          <tr>
                            <th>数据项</th>
                            <th style={{ textAlign: "right" }}>导出清单计数</th>
                          </tr>
                        </thead>
                        <tbody>
                          {MIGRATION_COUNT_ROWS.map((spec) => (
                            <tr key={spec.key}>
                              <td>{spec.label}</td>
                              <td style={{ textAlign: "right" }}>{fmtCountVal(spec, exported.manifest.counts)}</td>
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  </>
                )}

                <div className="team-panel-acts">
                  <button type="button" className="btn primary" onClick={() => setStep(3)}>
                    下一步：导入到新中心并校验
                  </button>
                  <button type="button" className="btn" onClick={handleExport} disabled={busy}>
                    重新导出迁移包
                  </button>
                </div>
              </>
            )}
          </div>
        )}

        {/* Step 3: 导入新中心并校验 */}
        {step === 3 && (() => {
          const step3ReadyFromStep1 = targetReady && passphrase.trim().length >= 8 && !(targetProbe?.setup_token_required === true && !setupToken.trim());
          const showStep3Inputs = editStep3Params || !step3ReadyFromStep1;
          return (
          <div className="mig-stack">
            <div className="mig-form-card">
              <h4>向全新空白 Hub 导入迁移包并执行完整性校验</h4>
              <div className="mig-meta-box small" data-testid="mig-step3-summary">
                <div>
                  <span className="muted">本地迁移包：</span>
                  <code>{exported ? exported.file_path : "尚未选择"}</code>
                </div>
                <div>
                  <span className="muted">目标新中心：</span>
                  <code>{cleanTarget || "尚未填写"}</code>
                  {targetReady && <span className="pill team-st-ok" style={{ marginLeft: 6 }}>已探测就绪</span>}
                </div>
                {step3ReadyFromStep1 && !editStep3Params && (
                  <div className="row-flex" style={{ margin: "4px 0 0", justifyContent: "space-between" }}>
                    <span className="muted">已复用第 1 步校验通过的新中心地址与加密口令，无需重复填写。</span>
                    <button
                      type="button"
                      className="link small"
                      data-testid="mig-step3-edit-toggle"
                      onClick={() => setEditStep3Params(true)}
                    >
                      修改目标或口令
                    </button>
                  </div>
                )}
              </div>

              {showStep3Inputs && (
                <>
                  <div className="team-form-grid">
                    <label className="field">
                      <span>目标新 Hub 地址</span>
                      <div className="mig-inline">
                        <input
                          className="input"
                          value={targetUrl}
                          onChange={(e) => changeTarget(e.target.value)}
                          placeholder="https://new-hub.example.com"
                          disabled={busy || probingTarget}
                        />
                        <button type="button" className="btn small" disabled={probingTarget || busy} onClick={probeTarget}>
                          {probingTarget ? "探测中…" : "探测"}
                        </button>
                      </div>
                    </label>
                    <label className="field">
                      <span>迁移包加密口令</span>
                      <input
                        className="input team-mono-input"
                        type="password"
                        autoComplete="off"
                        value={passphrase}
                        onChange={(e) => setPassphrase(e.target.value)}
                        placeholder="与导出时相同的口令"
                        disabled={busy}
                      />
                    </label>
                  </div>

                  {!targetReady && <p role="status">{targetProbeErr || "请探测并确认目标为空白中心后再导入"}</p>}
                  {targetProbe && !targetProbe.initialized && !targetProbe.closed && targetProbe.setup_token_required === true && (
                    <label className="field">
                      <span>
                        新中心初始化口令<em className="team-req" aria-hidden="true">*</em>
                        <span className="muted small">（必填）</span>
                      </span>
                      <input
                        className="input"
                        aria-label="新中心初始化口令"
                        aria-required="true"
                        required
                        type="password"
                        autoComplete="off"
                        value={setupToken}
                        onChange={(e) => setSetupToken(e.target.value)}
                        placeholder="请输入新服务器配置的初始化口令"
                        disabled={busy}
                      />
                    </label>
                  )}
                  {targetProbe && !targetProbe.initialized && !targetProbe.closed && targetProbe.setup_token_required == null && (
                    <label className="field">
                      <span>新中心初始化口令（旧版 Hub 兼容 · 选填）</span>
                      <input
                        className="input"
                        aria-label="新中心初始化口令"
                        type="password"
                        autoComplete="off"
                        value={setupToken}
                        onChange={(e) => setSetupToken(e.target.value)}
                        placeholder="若新服务器设置了初始化口令请填写，未设置可留空"
                        disabled={busy}
                      />
                    </label>
                  )}
                  {step3ReadyFromStep1 && editStep3Params && (
                    <button type="button" className="link small" onClick={() => setEditStep3Params(false)}>
                      完成修改
                    </button>
                  )}
                </>
              )}

              <div>
                <button
                  type="button"
                  className="link small"
                  aria-expanded={showStep3Adv}
                  onClick={() => setShowStep3Adv((v) => !v)}
                >
                  {showStep3Adv ? "收起高级迁移选项" : "高级迁移选项（默认导入后自动重连飞书机器人）"}
                </button>
                {showStep3Adv && (
                  <label className="mig-check" style={{ marginTop: 6 }}>
                    <input
                      type="checkbox"
                      checked={reconnectFeishu}
                      onChange={(e) => setReconnectFeishu(e.target.checked)}
                      disabled={busy}
                    />
                    <span>导入校验通过后，在新中心自动重连飞书机器人连接（旧中心已断开，确保单机器人在线）</span>
                  </label>
                )}
              </div>

              <p className="muted small">
                新中心会先在隔离暂存库解密并逐项校验全部 SHA-256 哈希、条目计数与飞书/备份密文可解密性；若任何一项失败，新中心保持完全空白，旧中心可随时一键回滚解冻继续服务。
              </p>

              <div className="team-panel-acts">
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy || !exported || !targetReady || !passphrase.trim()}
                  onClick={handleImport}
                >
                  {busy ? "正在上传、解密并逐项校验导入…" : "开始导入新中心并校验"}
                </button>
                <button type="button" className="btn" disabled={busy} onClick={handlePickExistingBundle}>
                  更换本地 .dpmig 文件
                </button>
              </div>
            </div>
          </div>
          );
        })()}

        {/* Step 4: 校验结果、封存旧中心、切换与迁移报告 */}
        {step === 4 && (
          <div className="mig-stack">
            {!imported ? (
              <div className="mig-form-card">
                <p className="muted">尚未完成新中心导入校验，请先在第 3 步执行导入。</p>
                <button type="button" className="btn primary" onClick={() => setStep(3)}>返回第 3 步</button>
              </div>
            ) : (
              <>
                <div className="mig-probe-card is-ok">
                  <div className="mig-probe-head">
                    <b>新中心导入恢复并校验通过（team_id: {imported.team_id}）</b>
                    <span className="pill s-done">计数与哈希 100% 一致</span>
                  </div>
                  <div className="mig-hash-list small">
                    <div>附件恢复：{imported.restored_attachment_files} 个加密对象（{formatBytesHuman(imported.restored_attachment_bytes)}）已落盘回读验签</div>
                    <div>
                      飞书切换：
                      {imported.feishu_ws_enabled
                        ? imported.feishu_ws_reconnected
                          ? "旧中心已断开，新中心已自动重连飞书机器人连接"
                          : "已开启但未自动重连，请在新中心飞书页手动重连"
                        : imported.feishu_config_verified
                          ? "飞书加密配置已核验恢复"
                          : "未配置飞书"}
                    </div>
                    <div>备份材料：{imported.backup_material_verified ? "主密钥与多端备份材料校验通过" : "请复核备份状态"}</div>
                  </div>
                </div>

                <div className="mig-table-wrap">
                  <table className="mig-table">
                    <thead>
                      <tr>
                        <th>数据项</th>
                        <th style={{ textAlign: "right" }}>旧中心清单</th>
                        <th style={{ textAlign: "right" }}>新中心实测</th>
                        <th style={{ textAlign: "center" }}>核对</th>
                      </tr>
                    </thead>
                    <tbody>
                      {MIGRATION_COUNT_ROWS.map((spec) => {
                        const exp = fmtCountVal(spec, imported.expected_counts);
                        const act = fmtCountVal(spec, imported.actual_counts);
                        const ok = exp === act;
                        return (
                          <tr key={spec.key}>
                            <td>{spec.label}</td>
                            <td style={{ textAlign: "right" }}>{exp}</td>
                            <td style={{ textAlign: "right" }}>{act}</td>
                            <td style={{ textAlign: "center" }}>{ok ? "✓" : "✗"}</td>
                          </tr>
                        );
                      })}
                    </tbody>
                  </table>
                </div>

                <div className="mig-form-card">
                  <h4>收尾切换与迁移报告</h4>
                  <div className="team-panel-acts" style={{ flexWrap: "wrap" }}>
                    {!oldHubSealed && status?.is_owner && (
                      <button
                        type="button"
                        className="btn primary"
                        disabled={busy}
                        onClick={handleSealOldHub}
                      >
                        1. 封存旧中心并向成员广播新地址
                      </button>
                    )}
                    <button
                      type="button"
                      className={"btn " + (oldHubSealed ? "primary" : "")}
                      disabled={busy || !importedUrl}
                      onClick={() => {
                        onClose();
                        onOpenSwitchUrl(importedUrl);
                      }}
                    >
                      {oldHubSealed ? "将本机切换到新中心并重新登录" : "2. 将本机切换到新中心"}
                    </button>
                    <button
                      type="button"
                      className="btn"
                      onClick={() =>
                        copyText(
                          buildMigrationReportMarkdown({
                            oldUrl: team.url,
                            newUrl: importedUrl,
                            exported,
                            imported,
                            oldHubSealed,
                          }),
                          "完整迁移报告（Markdown）",
                        )
                      }
                    >
                      <Icon name="copy" size={13} />复制迁移报告
                    </button>
                    <button
                      type="button"
                      className="btn"
                      onClick={() =>
                        copyText(
                          buildMemberSwitchNotice(imported.team_name, imported.team_id, importedUrl),
                          "成员切换通知",
                        )
                      }
                    >
                      <Icon name="copy" size={13} />复制成员切换通知
                    </button>
                  </div>
                </div>
              </>
            )}
          </div>
        )}
      </div>
    </Dialog>
  );
}
