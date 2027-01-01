import { useEffect, useState } from "react";
import { api, errText, timeAgo, type CapsuleStorageOverview } from "../api";
import { formatBytesHuman } from "../capsuleAttachments";
import { toast, toastError } from "../store";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";

const MIB = 1024 * 1024;

/** 团队管理员胶囊附件存储治理面板：总用量/去重节省/水位告警/配额可调/按胶囊排行与清理（全部写审计）。 */
export function TeamStoragePanel({ spaceId }: { spaceId: string }) {
  const [data, setData] = useState<CapsuleStorageOverview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [saving, setSaving] = useState(false);
  const [cleaningId, setCleaningId] = useState<string | null>(null);
  const [policyOpen, setPolicyOpen] = useState(false);

  const [maxFileMb, setMaxFileMb] = useState("10");
  const [maxCapsuleMb, setMaxCapsuleMb] = useState("30");
  const [maxCapsuleFiles, setMaxCapsuleFiles] = useState("8");
  const [maxTeamMb, setMaxTeamMb] = useState("1024");
  const [retentionDays, setRetentionDays] = useState("30");
  const [warnPercent, setWarnPercent] = useState("80");

  const load = async () => {
    setLoading(true);
    setError(null);
    try {
      const res: CapsuleStorageOverview = await api.hub("GET", "/api/admin/storage", undefined, spaceId);
      setData(res);
      setMaxFileMb(String(Math.max(1, Math.round(res.policy.max_file_bytes / MIB))));
      setMaxCapsuleMb(String(Math.max(1, Math.round(res.policy.max_capsule_bytes / MIB))));
      setMaxCapsuleFiles(String(res.policy.max_capsule_files));
      setMaxTeamMb(String(Math.max(50, Math.round(res.policy.max_team_bytes / MIB))));
      setRetentionDays(String(res.policy.retention_days));
      setWarnPercent(String(res.policy.warn_percent));
    } catch (e) {
      setError(errText(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, [spaceId]);

  const savePolicy = async () => {
    setSaving(true);
    try {
      await api.hub(
        "PUT",
        "/api/admin/storage/policy",
        {
          max_file_bytes: Math.max(1, Number(maxFileMb) || 10) * MIB,
          max_capsule_bytes: Math.max(1, Number(maxCapsuleMb) || 30) * MIB,
          max_capsule_files: Math.max(1, Number(maxCapsuleFiles) || 8),
          max_team_bytes: Math.max(50, Number(maxTeamMb) || 1024) * MIB,
          retention_days: Math.max(1, Number(retentionDays) || 30),
          warn_percent: Math.min(95, Math.max(50, Number(warnPercent) || 80)),
        },
        spaceId,
      );
      toast("已更新附件存储治理策略", "变更已记录到审计日志", "success");
      await load();
    } catch (e) {
      toastError(e, "更新存储策略失败");
    } finally {
      setSaving(false);
    }
  };

  const runGc = async (capsule?: { capsule_id: string; no: number; title: string }) => {
    if (cleaningId) return;
    if (capsule) {
      const ok = await confirmDialog(
        `清理胶囊 #H-${capsule.no} 的全部附件？`,
        <p>将删除 <b>#H-{capsule.no}「{capsule.title}」</b> 的附件引用，并自动回收不再被引用的加密对象（操作将记入审计日志）。</p>,
        { danger: true, okText: "确认清理" },
      );
      if (!ok) return;
    }
    const key = capsule ? capsule.capsule_id : "__global__";
    setCleaningId(key);
    try {
      const res = await api.hub(
        "POST",
        "/api/admin/storage/gc",
        capsule ? { capsule_id: capsule.capsule_id } : {},
        spaceId,
      );
      const rep = res?.report;
      toast(
        capsule ? `已清理 #H-${capsule.no} 附件` : "已完成过期与孤儿对象清理",
        rep
          ? `清理附件 ${rep.removed_attachments} 条、回收对象 ${rep.removed_objects} 个，释放 ${formatBytesHuman(rep.freed_bytes)}（已入审计）`
          : "操作已记入审计日志",
        "success",
      );
      await load();
    } catch (e) {
      toastError(e, "执行清理失败");
    } finally {
      setCleaningId(null);
    }
  };

  if (loading && !data) {
    return <div className="card"><span className="muted small">正在加载 Hub 附件存储治理数据…</span></div>;
  }
  if (error && !data) {
    return (
      <div className="card">
        <div className="banner warn" style={{ margin: 0 }}>
          <Icon name="alert" />
          <span className="banner-t">无法读取存储治理概览：{error}</span>
          <button type="button" className="btn small" onClick={load}>重试</button>
        </div>
      </div>
    );
  }
  if (!data) return null;

  const { usage, policy, top_capsules, snapshot_inline_limit_bytes } = data;
  const pct = Math.min(100, Math.max(0, usage.usage_percent));
  const barCls = pct >= 95 ? "danger" : usage.warning_triggered ? "warn" : "";

  return (
    <div data-testid="team-storage-panel">
      <div className="card">
        <div className="row-flex" style={{ margin: 0 }}>
          <div>
            <b>胶囊加密附件存储治理</b>
            <div className="muted small">
              Hub 独立加密对象区（内容哈希去重）；多端备份快照仅内联 ≤ {formatBytesHuman(snapshot_inline_limit_bytes)} 小附件，大附件只带元数据与哈希按需拉取，防成员副本膨胀。
            </div>
          </div>
          <div className="spacer" />
          <button type="button" className="btn small" disabled={loading} onClick={load}>
            <Icon name="refresh" size={13} />刷新
          </button>
          <button
            type="button"
            className="btn small primary"
            data-testid="storage-global-gc-btn"
            disabled={cleaningId !== null}
            onClick={() => runGc()}
          >
            <Icon name="trash" size={13} />{cleaningId === "__global__" ? "清理中…" : "清理过期与孤儿对象"}
          </button>
        </div>

        {usage.warning_triggered && (
          <div className="banner warn" role="alert" data-testid="storage-watermark-warn" style={{ margin: "8px 0 6px" }}>
            <Icon name="alert" />
            <span className="banner-t">
              <b>存储水位告警</b>：当前已用 {usage.usage_percent}%（{formatBytesHuman(usage.used_bytes)} / {formatBytesHuman(policy.max_team_bytes)}），已达到告警阈值 {policy.warn_percent}%，请及时清理大附件胶囊或调高团队配额。
            </span>
          </div>
        )}

        <div className="storage-bar" aria-label={`团队附件配额已用 ${usage.usage_percent}%`}>
          <div className={"storage-bar-fill " + barCls} style={{ width: `${pct}%` }} />
        </div>
        <div className="row-flex small muted" style={{ margin: "0 0 8px", justifyContent: "space-between" }}>
          <span>已用（去重后）：<b>{formatBytesHuman(usage.used_bytes)}</b> / {formatBytesHuman(policy.max_team_bytes)}（{usage.usage_percent}%）</span>
          <span>告警水位：{policy.warn_percent}% · 保留期：{policy.retention_days} 天</span>
        </div>

        <div className="storage-kpi-grid">
          <div className="storage-kpi">
            <span className="muted small">密文磁盘占用</span>
            <b>{formatBytesHuman(usage.cipher_bytes)}</b>
          </div>
          <div className="storage-kpi">
            <span className="muted small">逻辑引用总量</span>
            <b>{formatBytesHuman(usage.logical_bytes)}</b>
          </div>
          <div className="storage-kpi">
            <span className="muted small">内容哈希去重节省</span>
            <b className="ok">{formatBytesHuman(usage.dedup_saved_bytes)}</b>
          </div>
          <div className="storage-kpi">
            <span className="muted small">附件 / 加密对象 / 孤儿</span>
            <b>{usage.attachment_count} / {usage.object_count} / {usage.orphan_objects}</b>
          </div>
        </div>
      </div>

      <div className="card">
        <div className="row-flex" style={{ margin: 0 }}>
          <div>
            <b>配额与保留期配置</b>
            <div className="muted small">
              单文件 {maxFileMb} MiB · 单胶囊 {maxCapsuleMb} MiB / {maxCapsuleFiles} 个 · 团队 {maxTeamMb} MiB · 保留 {retentionDays} 天 · 告警 {warnPercent}%
            </div>
          </div>
          <div className="spacer" />
          <button
            type="button"
            className="btn small"
            data-testid="storage-policy-toggle"
            aria-expanded={policyOpen}
            onClick={() => setPolicyOpen((v) => !v)}
          >
            {policyOpen ? "收起配额设置" : "调整配额与保留期"}
          </button>
        </div>
        {policyOpen && (
          <>
            <div className="storage-policy-grid" style={{ marginTop: 10 }}>
              <label className="field">
                单文件上限 (MiB)
                <input className="input" type="number" min={1} max={100} value={maxFileMb} onChange={(e) => setMaxFileMb(e.target.value)} />
              </label>
              <label className="field">
                单胶囊上限 (MiB)
                <input className="input" type="number" min={1} max={500} value={maxCapsuleMb} onChange={(e) => setMaxCapsuleMb(e.target.value)} />
              </label>
              <label className="field">
                单胶囊最多文件数
                <input className="input" type="number" min={1} max={16} value={maxCapsuleFiles} onChange={(e) => setMaxCapsuleFiles(e.target.value)} />
              </label>
              <label className="field">
                团队总配额 (MiB)
                <input className="input" type="number" min={50} max={102400} value={maxTeamMb} onChange={(e) => setMaxTeamMb(e.target.value)} />
              </label>
              <label className="field">
                附件保留期 (天)
                <input className="input" type="number" min={1} max={365} value={retentionDays} onChange={(e) => setRetentionDays(e.target.value)} />
              </label>
              <label className="field">
                水位告警阈值 (%)
                <input className="input" type="number" min={50} max={95} value={warnPercent} onChange={(e) => setWarnPercent(e.target.value)} />
              </label>
            </div>
            <div className="row-flex" style={{ marginTop: 12, marginBottom: 0 }}>
              <button
                type="button"
                className="btn small primary"
                data-testid="storage-save-policy-btn"
                disabled={saving}
                onClick={savePolicy}
              >
                {saving ? "保存中…" : "保存治理策略"}
              </button>
            </div>
          </>
        )}
      </div>

      <div className="card">
        <div className="row-flex" style={{ margin: "0 0 8px" }}>
          <b>按胶囊占用排行（Top 20）</b>
          <span className="muted small">胶囊标记完成、删除、退回或超过保留期后会自动连带清理</span>
        </div>
        {top_capsules.length === 0 ? (
          <p className="muted small" style={{ margin: 0 }}>当前没有占用空间的胶囊附件。</p>
        ) : (
          <div className="list" style={{ padding: 0 }}>
            {top_capsules.map((c) => (
              <div key={c.capsule_id} className="list-row static" data-testid="storage-top-capsule-row">
                <span className="mono small">#H-{c.no}</span>
                <span className="list-t" title={c.title}>{c.title}</span>
                {c.project_name && <span className="pill">{c.project_name}</span>}
                <span className="pill">{c.attachment_count} 附件</span>
                <span className="mono small" style={{ minWidth: 72, textAlign: "right" }}>{formatBytesHuman(c.total_bytes)}</span>
                <span className="muted small" style={{ minWidth: 56, textAlign: "right" }}>{timeAgo(c.updated_at)}</span>
                <button
                  type="button"
                  className="btn small danger"
                  disabled={cleaningId !== null}
                  onClick={() => runGc(c)}
                >
                  {cleaningId === c.capsule_id ? "清理中…" : "清理附件"}
                </button>
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  );
}
