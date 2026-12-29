import { useEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  api,
  onDriftAuditEvent,
  timeAgo,
  type AcceptanceCriterion,
  type DriftReport,
  type EffectiveDriftPolicy,
  type HookFinding,
  type QaAgentInfo,
  type RequirementCandidate,
  type TaskRequirementSpec,
  type UpsertTaskRequirement,
} from "../api";
import { actions, toast, toastError } from "../store";
import { isMacUi } from "../macos";
import { Menu, MenuItem } from "./Menu";
import { Select } from "./Select";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";

export const VERDICT_META: Record<string, { label: string; cls: string }> = {
  compliant: { label: "符合", cls: "drift-ok" },
  pass: { label: "通过", cls: "drift-ok" },
  drifted: { label: "偏离", cls: "drift-bad" },
  drift: { label: "偏离", cls: "drift-bad" },
  inconclusive: { label: "无法判断", cls: "drift-warn" },
  warn: { label: "需关注", cls: "drift-warn" },
  skipped: { label: "跳过", cls: "drift-muted" },
};

const TRIGGER_LABEL: Record<string, string> = {
  pre_commit: "提交前",
  pre_merge: "合并前",
  manual: "手动审计",
};

const ACTION_LABEL: Record<string, string> = {
  pending: "待处理",
  proceeded_with_ack: "已确认风险继续",
  change_flow_started: "已走需求变更流程",
  blocked: "策略阻断",
};

const SOURCE_LABEL: Record<string, string> = {
  breakdown: "需求拆解",
  feishu: "飞书需求",
  manual: "手动填写",
};

function splitLines(raw: string): string[] {
  return raw
    .split(/[\n,，]+/)
    .map((s) => s.trim())
    .filter(Boolean);
}

// ------------------------------------------------------------------ 需求关联与验收标准弹窗

export interface DraftRequirementValue {
  source: string;
  requirement_id: string;
  requirement_title: string;
  requirement_summary: string;
  baseline_doc_path: string | null;
  baseline_hash: string | null;
  baseline_snapshot: string | null;
  feishu_item_id: string | null;
  acceptance_criteria: AcceptanceCriterion[];
  allowed_paths: string[];
  forbidden_paths: string[];
}

export function TaskRequirementModal({
  projectId,
  initial,
  canDelete,
  onSave,
  onDelete,
  onClose,
}: {
  projectId: string | null;
  initial: DraftRequirementValue | null;
  canDelete?: boolean;
  onSave: (val: DraftRequirementValue) => Promise<void> | void;
  onDelete?: () => Promise<void> | void;
  onClose: () => void;
}) {
  const [tab, setTab] = useState<"import" | "manual">(initial?.requirement_id || initial?.acceptance_criteria.length ? "manual" : projectId ? "import" : "manual");
  const [candidates, setCandidates] = useState<RequirementCandidate[]>([]);
  const [loadingCand, setLoadingCand] = useState(false);
  const [candQuery, setCandQuery] = useState("");
  const [kbDocs, setKbDocs] = useState<string[]>([]);

  const [source, setSource] = useState(initial?.source ?? "manual");
  const [reqId, setReqId] = useState(initial?.requirement_id ?? "");
  const [reqTitle, setReqTitle] = useState(initial?.requirement_title ?? "");
  const [reqSummary, setReqSummary] = useState(initial?.requirement_summary ?? "");
  const [baselineDoc, setBaselineDoc] = useState(initial?.baseline_doc_path ?? "");
  const [baselineHash, setBaselineHash] = useState(initial?.baseline_hash ?? "");
  const [baselineSnap, setBaselineSnap] = useState(initial?.baseline_snapshot ?? "");
  const [feishuItemId, setFeishuItemId] = useState(initial?.feishu_item_id ?? "");
  const [criteria, setCriteria] = useState<AcceptanceCriterion[]>(
    initial?.acceptance_criteria?.length
      ? initial.acceptance_criteria
      : [{ id: "AC-1", text: "", required: true }],
  );
  const [allowedText, setAllowedText] = useState((initial?.allowed_paths ?? []).join("\n"));
  const [forbiddenText, setForbiddenText] = useState((initial?.forbidden_paths ?? []).join("\n"));
  const [hashing, setHashing] = useState(false);
  const [saving, setSaving] = useState(false);

  useEffect(() => {
    if (!projectId) return;
    setLoadingCand(true);
    Promise.all([
      api.driftCandidates(projectId).catch(() => [] as RequirementCandidate[]),
      api.projectDocs(projectId).then((d) => d.files).catch(() => [] as string[]),
    ])
      .then(([cands, docs]) => {
        setCandidates(cands);
        setKbDocs(docs);
      })
      .finally(() => setLoadingCand(false));
  }, [projectId]);

  const filteredCandidates = useMemo(() => {
    const q = candQuery.trim().toLowerCase();
    if (!q) return candidates;
    return candidates.filter((c) =>
      `${c.requirement_id} ${c.title} ${c.doc_path ?? ""} ${c.summary}`.toLowerCase().includes(q),
    );
  }, [candidates, candQuery]);

  const applyCandidate = (c: RequirementCandidate) => {
    setSource(c.source);
    setReqId(c.requirement_id);
    setReqTitle(c.title);
    setReqSummary(c.summary);
    setBaselineDoc(c.doc_path ?? "");
    setBaselineHash(c.baseline_hash ?? "");
    setBaselineSnap(c.summary);
    setFeishuItemId(c.feishu_item_id ?? "");
    setCriteria(
      c.acceptance_criteria.length > 0
        ? c.acceptance_criteria
        : [{ id: "AC-1", text: "", required: true }],
    );
    setAllowedText(c.allowed_paths.join("\n"));
    setTab("manual");
    toast("已载入需求条目", `${c.requirement_id || c.title}（可继续补充验收标准与路径范围）`, "success");
  };

  const lockBaselineHash = async (docOverride?: string) => {
    const targetDoc = (docOverride ?? baselineDoc).trim();
    if (!projectId || !targetDoc) return;
    setHashing(true);
    try {
      const r = await api.driftDocHash(projectId, targetDoc);
      setBaselineDoc(r.path);
      setBaselineHash(r.hash);
      setBaselineSnap(r.snapshot);
      toast("已锁定基线哈希", `${r.path} · ${r.hash.slice(0, 12)}`, "success");
    } catch (e) {
      toastError(e, "计算基线哈希失败");
    } finally {
      setHashing(false);
    }
  };

  const addCriterion = () => {
    setCriteria((prev) => [...prev, { id: `AC-${prev.length + 1}`, text: "", required: true }]);
  };

  const updateCriterion = (idx: number, patch: Partial<AcceptanceCriterion>) => {
    setCriteria((prev) => prev.map((c, i) => (i === idx ? { ...c, ...patch } : c)));
  };

  const removeCriterion = (idx: number) => {
    setCriteria((prev) => prev.filter((_, i) => i !== idx));
  };

  const handleSave = async () => {
    const cleanCriteria = criteria
      .map((c, idx) => ({
        id: c.id.trim() || `AC-${idx + 1}`,
        text: c.text.trim(),
        required: c.required,
      }))
      .filter((c) => c.text.length > 0);

    if (!reqId.trim() && !reqTitle.trim() && cleanCriteria.length === 0) {
      toast("请填写需求信息", "至少填写需求单号、标题或一条验收标准", "warn");
      return;
    }

    setSaving(true);
    try {
      await onSave({
        source,
        requirement_id: reqId.trim(),
        requirement_title: reqTitle.trim(),
        requirement_summary: reqSummary.trim(),
        baseline_doc_path: baselineDoc.trim() || null,
        baseline_hash: baselineHash.trim() || null,
        baseline_snapshot: baselineSnap.trim() || null,
        feishu_item_id: feishuItemId.trim() || null,
        acceptance_criteria: cleanCriteria,
        allowed_paths: splitLines(allowedText),
        forbidden_paths: splitLines(forbiddenText),
      });
      onClose();
    } catch (e) {
      toastError(e, "保存需求关联失败");
    } finally {
      setSaving(false);
    }
  };

  return (
    <Dialog
      title="关联需求条目与验收标准"
      wide
      onClose={onClose}
      actions={
        <>
          {canDelete && onDelete && (
            <button
              className="btn danger"
              style={{ marginRight: "auto" }}
              disabled={saving}
              onClick={async () => {
                setSaving(true);
                try {
                  await onDelete();
                  onClose();
                } catch (e) {
                  toastError(e, "解除关联失败");
                } finally {
                  setSaving(false);
                }
              }}
            >
              解除关联
            </button>
          )}
          <button className="btn" onClick={onClose}>取消</button>
          <button className="btn primary" disabled={saving} onClick={handleSave}>
            {saving ? "保存中…" : "保存关联"}
          </button>
        </>
      }
    >
      <div className="drift-modal">
        <div className="seg" style={{ marginBottom: 12 }}>
          <button type="button" className={tab === "import" ? "on" : ""} onClick={() => setTab("import")}>
            从需求拆解 / 飞书导入 ({candidates.length})
          </button>
          <button type="button" className={tab === "manual" ? "on" : ""} onClick={() => setTab("manual")}>
            手动填写 / 编辑详情
          </button>
        </div>

        {tab === "import" ? (
          <div className="drift-import-pane">
            {!projectId ? (
              <p className="muted small">当前为临时/独立任务，请切换到「手动填写 / 编辑详情」。</p>
            ) : (
              <>
                <input
                  className="input"
                  value={candQuery}
                  onChange={(e) => setCandQuery(e.target.value)}
                  placeholder="搜索需求单号、标题或文档路径（自动扫描 docs/requirements/、.ai/、飞书需求表）"
                />
                {loadingCand ? (
                  <p className="muted small" style={{ padding: "16px 0" }}>正在扫描项目需求拆解文档与飞书需求条目…</p>
                ) : filteredCandidates.length === 0 ? (
                  <div className="drift-empty-box">
                    <p className="muted small">未扫描到需求拆解文档或飞书需求条目。</p>
                    <p className="muted small">你可以在项目 <code>docs/requirements/</code> 维护含 <code>## REQ-xxx</code> 与 <code>### 验收标准</code> 的拆解文档，或直接点击上方「手动填写」。</p>
                  </div>
                ) : (
                  <div className="drift-cand-list">
                    {filteredCandidates.map((c, i) => (
                      <button
                        key={`${c.source}-${c.requirement_id}-${c.doc_path ?? i}`}
                        type="button"
                        className="drift-cand-item"
                        onClick={() => applyCandidate(c)}
                      >
                        <div className="drift-cand-top">
                          <span className="pill">{SOURCE_LABEL[c.source] ?? c.source}</span>
                          {c.requirement_id && <code>{c.requirement_id}</code>}
                          <b>{c.title}</b>
                          <div className="spacer" />
                          <span className="muted small">{c.acceptance_criteria.length} 条验收标准</span>
                        </div>
                        {c.summary && <p className="muted small drift-cand-sum">{c.summary}</p>}
                        <div className="drift-cand-meta muted small">
                          {c.doc_path && <span>基线文档：{c.doc_path}</span>}
                          {c.baseline_hash && <span>哈希：{c.baseline_hash.slice(0, 10)}</span>}
                          {c.allowed_paths.length > 0 && <span>路径规则：{c.allowed_paths.join("、")}</span>}
                        </div>
                      </button>
                    ))}
                  </div>
                )}
              </>
            )}
          </div>
        ) : (
          <div className="drift-form">
            <div className="drift-form-row">
              <label className="field" style={{ flex: "0 0 180px" }}>
                需求单号
                <input
                  className="input"
                  value={reqId}
                  onChange={(e) => setReqId(e.target.value)}
                  placeholder="如 REQ-102 / CR-04"
                />
              </label>
              <label className="field" style={{ flex: 1 }}>
                需求标题
                <input
                  className="input"
                  value={reqTitle}
                  onChange={(e) => setReqTitle(e.target.value)}
                  placeholder="简述本次需求目标"
                />
              </label>
            </div>

            <label className="field">
              需求摘要 / 背景说明（选填）
              <textarea
                className="input"
                rows={2}
                value={reqSummary}
                onChange={(e) => setReqSummary(e.target.value)}
                placeholder="补充约束与边界，辅助 AI 只读审计 Diff"
              />
            </label>

            <div className="field">
              <div className="drift-sec-head">
                <span>需求基线文档与 SHA-256 哈希（用于检测基线变更）</span>
                {baselineHash && <code className="drift-hash-pill">锁定：{baselineHash.slice(0, 12)}</code>}
              </div>
              <div className="drift-form-row">
                <input
                  className="input"
                  style={{ flex: 1 }}
                  list="dp-kb-baseline-docs"
                  value={baselineDoc}
                  onChange={(e) => setBaselineDoc(e.target.value)}
                  placeholder="如 docs/requirements/req-102.md"
                />
                <datalist id="dp-kb-baseline-docs">
                  {kbDocs.map((p) => (
                    <option key={p} value={p} />
                  ))}
                </datalist>
                <button
                  type="button"
                  className="btn small"
                  disabled={!projectId || !baselineDoc.trim() || hashing}
                  onClick={() => lockBaselineHash()}
                >
                  {hashing ? "计算中…" : baselineHash ? "刷新锁定哈希" : "锁定基线哈希"}
                </button>
              </div>
            </div>

            <div className="field">
              <div className="drift-sec-head">
                <span>验收标准（AI 只读审计将逐条核对 Diff 并给出符合 / 偏离 / 无法判断与证据）</span>
                <button type="button" className="btn small" onClick={addCriterion}>
                  <Icon name="plus" size={12} />新增一条
                </button>
              </div>
              <div className="drift-ac-list">
                {criteria.map((c, idx) => (
                  <div key={idx} className="drift-ac-row">
                    <input
                      className="input drift-ac-id"
                      value={c.id}
                      onChange={(e) => updateCriterion(idx, { id: e.target.value })}
                      placeholder={`AC-${idx + 1}`}
                    />
                    <input
                      className="input drift-ac-text"
                      value={c.text}
                      onChange={(e) => updateCriterion(idx, { text: e.target.value })}
                      placeholder="具体、可核验的验收条件"
                    />
                    <label className="chip small" title="必选验收项">
                      <input
                        type="checkbox"
                        checked={c.required}
                        onChange={(e) => updateCriterion(idx, { required: e.target.checked })}
                      />
                      必选
                    </label>
                    <button
                      type="button"
                      className="btn icon ghost mini"
                      aria-label="删除验收标准"
                      onClick={() => removeCriterion(idx)}
                    >
                      <Icon name="x" size={12} />
                    </button>
                  </div>
                ))}
              </div>
            </div>

            <div className="drift-form-row">
              <label className="field" style={{ flex: 1 }}>
                允许改动路径（每行一条，支持目录前缀与 glob 如 `crates/devpulse-runner/`、`apps/desktop/src/**/*.tsx`）
                <textarea
                  className="input"
                  rows={3}
                  value={allowedText}
                  onChange={(e) => setAllowedText(e.target.value)}
                  placeholder="留空表示不限制允许改动目录"
                />
              </label>
              <label className="field" style={{ flex: 1 }}>
                禁止触碰路径（每行一条，选填）
                <textarea
                  className="input"
                  rows={3}
                  value={forbiddenText}
                  onChange={(e) => setForbiddenText(e.target.value)}
                  placeholder="如 crates/devpulse-hub/"
                />
              </label>
            </div>
          </div>
        )}
      </div>
    </Dialog>
  );
}

// ------------------------------------------------------------------ 偏离报告正文渲染（面板 & 弹窗共用）

export function DriftReportBody({
  report,
  projectId,
  onStartChangeFlow,
  onRefreshBaseline,
  onOpenKb,
  busyAction,
}: {
  report: DriftReport;
  projectId: string | null;
  onStartChangeFlow?: () => void;
  onRefreshBaseline?: () => void;
  onOpenKb?: (path: string) => void;
  busyAction?: boolean;
}) {
  const overall = VERDICT_META[report.overall_status] ?? VERDICT_META.inconclusive;
  const isDrifted = report.overall_status === "drifted";
  const hasBaselineDrift = report.deterministic_checks.some(
    (c) => c.rule === "baseline_hash" && c.status === "drift",
  );

  return (
    <div className="drift-report-body">
      <div className={`drift-summary-card ${overall.cls}`}>
        <div className="drift-summary-top">
          <span className={`pill ${overall.cls}`}>{overall.label}</span>
          <b>
            {report.requirement_id ? `${report.requirement_id} · ` : ""}
            {report.requirement_title || "需求偏离检测报告"}
          </b>
          <div className="spacer" />
          <span className="pill">{TRIGGER_LABEL[report.trigger] ?? report.trigger}</span>
          <span className="pill">
            {report.enforcement_mode === "block" ? "管理员强制阻断" : "提示确认"}
          </span>
        </div>
        <div className="drift-summary-meta muted small">
          <span>变动文件 {report.changed_files.length} 个</span>
          {report.target_branch && <span>分支 <code>{report.target_branch}</code></span>}
          {report.head_commit && <span>提交 <code>{report.head_commit.slice(0, 8)}</code></span>}
          <span>处理状态：{ACTION_LABEL[report.user_action] ?? report.user_action}</span>
          <span>{timeAgo(report.created_at)}</span>
        </div>
        {report.user_note && (
          <div className="drift-user-note small">处理说明：{report.user_note}</div>
        )}
      </div>

      {isDrifted && (
        <div className="banner warn drift-change-banner">
          <Icon name="alert" />
          <span className="banner-t">
            <b>检测到需求偏离</b>：建议先走<b>需求变更流程</b>更新需求基线并经负责人确认，再回来刷新基线哈希并复测；不静默放行，默认亦不硬阻断（除非管理员设为强制）。
          </span>
          {onStartChangeFlow && (
            <button className="btn small primary" disabled={busyAction} onClick={onStartChangeFlow}>
              走需求变更流程更新基线
            </button>
          )}
          {hasBaselineDrift && onRefreshBaseline && (
            <button className="btn small" disabled={busyAction} onClick={onRefreshBaseline}>
              刷新锁定基线哈希
            </button>
          )}
        </div>
      )}

      <section className="drift-sec">
        <div className="drift-sec-title">一、确定性检查（需求单号 / 改动路径越界 / 基线哈希变化）</div>
        <div className="drift-det-list">
          {report.deterministic_checks.map((chk) => {
            const vm = VERDICT_META[chk.status] ?? VERDICT_META.inconclusive;
            return (
              <div key={chk.rule} className={`drift-det-item ${vm.cls}`}>
                <div className="drift-det-h">
                  <span className={`pill ${vm.cls}`}>{vm.label}</span>
                  <b>{chk.label}</b>
                  <span className="drift-det-msg">{chk.message}</span>
                </div>
                {chk.evidence.length > 0 && (
                  <ul className="drift-ev-list">
                    {chk.evidence.map((ev, i) => (
                      <li key={i}>{ev}</li>
                    ))}
                  </ul>
                )}
              </div>
            );
          })}
        </div>
      </section>

      <section className="drift-sec">
        <div className="drift-sec-title">
          二、AI 只读 Diff 审计（对照验收标准逐条给证据）
          {report.ai_audit && (
            <span className="muted small" style={{ marginLeft: 8 }}>
              Agent：{report.ai_audit.agent}
              {report.ai_audit.model ? ` / ${report.ai_audit.model}` : ""}
            </span>
          )}
        </div>
        {!report.ai_audit ? (
          <p className="muted small">本次仅运行了确定性检查（未启用 AI 只读 Diff 审计或尚未关联验收标准）。</p>
        ) : (
          <>
            <p className="drift-ai-sum">{report.ai_audit.summary}</p>
            {report.ai_audit.error && (
              <div className="banner warn small">{report.ai_audit.error}</div>
            )}
            {report.ai_audit.items.length > 0 && (
              <div className="drift-verdict-list">
                {report.ai_audit.items.map((it, i) => {
                  const vm = VERDICT_META[it.verdict] ?? VERDICT_META.inconclusive;
                  return (
                    <div key={`${it.criterion_id}-${i}`} className={`drift-verdict-item ${vm.cls}`}>
                      <div className="drift-verdict-h">
                        <code>{it.criterion_id}</code>
                        <span className={`pill ${vm.cls}`}>{vm.label}</span>
                        <b>{it.criterion_text}</b>
                      </div>
                      <div className="drift-verdict-ev">
                        <span className="muted small">证据：</span>
                        <span>{it.evidence}</span>
                      </div>
                      {it.suggestion && (
                        <div className="drift-verdict-sug small">
                          <span className="muted">建议：</span>
                          <span>{it.suggestion}</span>
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
            {report.ai_audit.extra_scope_findings.length > 0 && (
              <div className="drift-extra-box">
                <b className="small">Diff 中额外改动提醒：</b>
                <ul className="drift-ev-list">
                  {report.ai_audit.extra_scope_findings.map((f, i) => (
                    <li key={i}>{f}</li>
                  ))}
                </ul>
              </div>
            )}
          </>
        )}
      </section>

      {report.kb_doc_path && projectId && onOpenKb && (
        <div className="drift-kb-foot">
          <span className="muted small">
            <Icon name="book" size={12} /> 已写入知识库演进记录：<code>{report.kb_doc_path}</code>
          </span>
          <button type="button" className="link small" onClick={() => onOpenKb(report.kb_doc_path!)}>
            在知识库中查看
          </button>
        </div>
      )}
    </div>
  );
}

// ------------------------------------------------------------------ 任务页顶部需求条 + 报告弹窗

export function TaskRequirementBar({
  taskId,
  projectId,
  disabled,
  slot,
  onReportCreated,
}: {
  taskId: string;
  projectId: string | null;
  disabled?: boolean;
  /** macOS：顶栏里的挂载点，不再单独占一行 */
  slot?: HTMLElement | null;
  onReportCreated?: (r: DriftReport) => void;
}) {
  const [spec, setSpec] = useState<TaskRequirementSpec | null>(null);
  const [reports, setReports] = useState<DriftReport[]>([]);
  const [policy, setPolicy] = useState<EffectiveDriftPolicy | null>(null);
  const [editOpen, setEditOpen] = useState(false);
  const [reportOpen, setReportOpen] = useState(false);
  const [selectedReportId, setSelectedReportId] = useState<string | null>(null);
  const [checking, setChecking] = useState(false);
  const [auditStatus, setAuditStatus] = useState<string>("");
  const [activeAuditId, setActiveAuditId] = useState<string | null>(null);
  const [busyAction, setBusyAction] = useState(false);
  const [menuOpen, setMenuOpen] = useState(false);
  const chipRef = useRef<HTMLButtonElement>(null);

  const reload = async () => {
    try {
      const [sp, reps, pol] = await Promise.all([
        api.driftTaskSpecGet(taskId),
        api.driftReportsList(taskId),
        api.driftPolicyGet(projectId),
      ]);
      setSpec(sp);
      setReports(reps);
      setPolicy(pol);
      if (reps.length > 0 && !reps.some((r) => r.id === selectedReportId)) {
        setSelectedReportId(reps[0].id);
      }
    } catch {
      /* 忽略加载失败 */
    }
  };

  useEffect(() => {
    reload();
    const onUpdated = (ev: Event) => {
      const detail = (ev as CustomEvent<{ taskId?: string }>).detail;
      if (!detail?.taskId || detail.taskId === taskId) reload();
    };
    const onOpenReport = (ev: Event) => {
      const detail = (ev as CustomEvent<{ taskId: string; reportId?: string }>).detail;
      if (detail?.taskId === taskId) {
        if (detail.reportId) setSelectedReportId(detail.reportId);
        reload().then(() => setReportOpen(true));
      }
    };
    window.addEventListener("dp-drift-updated", onUpdated);
    window.addEventListener("dp-drift-open-report", onOpenReport);
    return () => {
      window.removeEventListener("dp-drift-updated", onUpdated);
      window.removeEventListener("dp-drift-open-report", onOpenReport);
    };
  }, [taskId, projectId]);

  useEffect(() => {
    let alive = true;
    const un = onDriftAuditEvent((ev) => {
      if (!alive || ev.task_id !== taskId) return;
      setActiveAuditId(ev.audit_id);
      if (ev.phase === "status") setAuditStatus(ev.text);
      else if (ev.phase === "done") setActiveAuditId(null);
    });
    return () => {
      alive = false;
      un.then((f) => f());
    };
  }, [taskId]);

  const latest = reports[0] ?? null;
  const activeReport = reports.find((r) => r.id === selectedReportId) ?? latest;

  const runAudit = async (runAi = true) => {
    if (checking) return;
    setChecking(true);
    setAuditStatus(runAi ? "正在执行确定性检查与 AI 只读 Diff 审计…" : "正在执行确定性检查…");
    try {
      const rep = await api.driftRunCheck({
        task_id: taskId,
        trigger: "manual",
        run_ai: runAi,
        sync_kb: true,
      });
      setReports((prev) => [rep, ...prev.filter((x) => x.id !== rep.id)]);
      setSelectedReportId(rep.id);
      setReportOpen(true);
      onReportCreated?.(rep);
      window.dispatchEvent(new CustomEvent("dp-drift-updated", { detail: { taskId } }));
      const vm = VERDICT_META[rep.overall_status] ?? VERDICT_META.inconclusive;
      toast(
        `偏离检测完成：${vm.label}`,
        rep.kb_doc_path ? `报告已写入任务界面与知识库演进记录（${rep.kb_doc_path}）` : "报告已保存至任务界面",
        rep.overall_status === "compliant" ? "success" : rep.overall_status === "drifted" ? "warn" : "info",
      );
    } catch (e) {
      toastError(e, "运行偏离检测失败");
    } finally {
      setChecking(false);
      setAuditStatus("");
      setActiveAuditId(null);
    }
  };

  const handleSaveSpec = async (draft: DraftRequirementValue) => {
    const payload: UpsertTaskRequirement = { task_id: taskId, ...draft };
    const saved = await api.driftTaskSpecSave(payload);
    setSpec(saved);
    toast("已保存需求关联", saved.requirement_id || saved.requirement_title, "success");
    window.dispatchEvent(new CustomEvent("dp-drift-updated", { detail: { taskId } }));
  };

  const handleDeleteSpec = async () => {
    await api.driftTaskSpecDelete(taskId);
    setSpec(null);
    toast("已解除需求关联", undefined, "info");
    window.dispatchEvent(new CustomEvent("dp-drift-updated", { detail: { taskId } }));
  };

  const handleRefreshBaseline = async () => {
    setBusyAction(true);
    try {
      const updated = await api.driftTaskSpecRefreshBaseline(taskId);
      setSpec(updated);
      toast(
        "已刷新锁定基线哈希",
        updated.baseline_hash ? `新哈希：${updated.baseline_hash.slice(0, 12)}` : undefined,
        "success",
      );
    } catch (e) {
      toastError(e, "刷新基线哈希失败");
    } finally {
      setBusyAction(false);
    }
  };

  const handleStartChangeFlow = async (rep: DriftReport) => {
    setBusyAction(true);
    try {
      const res = await api.driftStartChangeFlow(taskId, rep.id);
      setReports((prev) => prev.map((r) => (r.id === res.report.id ? res.report : r)));
      toast(
        "已发起需求变更流程",
        res.cr_doc_path
          ? `已生成变更草稿 ${res.cr_doc_path}，更新基线后可回来刷新基线哈希`
          : "已标记变更流程状态，请更新需求基线文档后刷新哈希",
        "success",
      );
      if (projectId && (res.cr_doc_path || res.baseline_doc_path)) {
        setReportOpen(false);
        actions.go({ kind: "docs", projectId, path: res.cr_doc_path ?? res.baseline_doc_path ?? undefined });
      }
    } catch (e) {
      toastError(e, "发起需求变更流程失败");
    } finally {
      setBusyAction(false);
    }
  };

  const latestMeta = latest ? (VERDICT_META[latest.overall_status] ?? VERDICT_META.inconclusive) : null;

  // macOS：需求与偏离状态收成顶栏一枚入口，明细和操作在菜单里；只有明确偏离才用警示色
  const label = spec ? spec.requirement_title || spec.requirement_id || "已关联需求" : "";
  const tone = !checking && latestMeta?.cls === "drift-bad" ? " bad" : "";
  const chip = slot && (
    <>
      <button ref={chipRef} type="button" className={"drift-chip" + tone} data-testid="drift-chip" aria-haspopup="menu" aria-expanded={menuOpen}
        aria-label="需求与偏离检测" title={spec ? [label, latestMeta && `偏离检测：${latestMeta.label}`].filter(Boolean).join(" · ") : "关联需求与验收标准"}
        onClick={() => setMenuOpen(true)}>
        {checking ? <span className="spin" /> : <Icon name="shield" size={14} />}
        {checking ? <span>检测中</span> : latestMeta && <span>需求{latestMeta.label}</span>}
      </button>
      {menuOpen && chipRef.current && (
        <Menu anchor={{ el: chipRef.current, align: "right", minWidth: 248 }} onClose={() => setMenuOpen(false)}>
          <div className="drift-card">
            {spec ? <>
              <b>{label}</b>
              <small>{[
                SOURCE_LABEL[spec.source] ?? spec.source,
                spec.requirement_title && spec.requirement_id,
                `验收 ${spec.acceptance_criteria.length} 条`,
                spec.allowed_paths.length > 0 && `路径规则 ${spec.allowed_paths.length} 条`,
                spec.baseline_hash && `基线 ${spec.baseline_hash.slice(0, 8)}`,
              ].filter(Boolean).join(" · ")}</small>
              {checking ? <small>{auditStatus || "检测中…"}</small> : latestMeta && <small>偏离检测：{latestMeta.label}</small>}
              {policy?.mode === "block" && <small className="bad">{policy.locked_by_admin ? "管理员强制" : "强制阻断"}：{policy.reason}</small>}
            </> : <><b>尚未关联需求</b><small>关联后，提交前会自动检查改动是否偏离</small></>}
          </div>
          <hr />
          {reports.length > 0 && <MenuItem icon="list" onClick={() => { setMenuOpen(false); setReportOpen(true); }}>查看报告（{reports.length}）</MenuItem>}
          {!disabled && <MenuItem icon="link" onClick={() => { setMenuOpen(false); setEditOpen(true); }}>{spec ? "编辑需求…" : "关联需求…"}</MenuItem>}
          {!disabled && <MenuItem icon="checkCircle" disabled={checking} onClick={() => { setMenuOpen(false); void runAudit(true); }}>运行偏离检测</MenuItem>}
          {checking && activeAuditId && <MenuItem icon="stop" danger onClick={() => { setMenuOpen(false); api.driftCheckStop(activeAuditId).catch(() => {}); }}>停止检测</MenuItem>}
        </Menu>
      )}
    </>
  );

  return (
    <>
      {isMacUi() ? slot && createPortal(chip, slot) : <div className="drift-bar">
        <Icon name="shield" size={14} />
        {spec ? (
          <div className="drift-bar-info">
            <span className="pill">{SOURCE_LABEL[spec.source] ?? spec.source}</span>
            {spec.requirement_id && <code className="drift-req-id">{spec.requirement_id}</code>}
            <b className="drift-req-title" title={spec.requirement_title}>{spec.requirement_title || "已关联需求"}</b>
            <span className="muted small">验收 {spec.acceptance_criteria.length} 条</span>
            {spec.allowed_paths.length > 0 && (
              <span className="muted small">路径规则 {spec.allowed_paths.length} 条</span>
            )}
            {spec.baseline_hash && (
              <span className="muted small" title={`锁定基线 SHA-256：${spec.baseline_hash}`}>
                基线 <code>{spec.baseline_hash.slice(0, 8)}</code>
              </span>
            )}
            {latest && latestMeta && (
              <button
                type="button"
                className={`pill clickable ${latestMeta.cls}`}
                onClick={() => setReportOpen(true)}
                title="点击查看完整偏离报告"
              >
                偏离检测：{latestMeta.label}
              </button>
            )}
            {policy?.mode === "block" && (
              <span className="pill drift-bad" title={policy.reason}>
                {policy.locked_by_admin ? "管理员强制" : "强制阻断"}
              </span>
            )}
          </div>
        ) : (
          <span className="drift-bar-empty muted small" title="关联后可在提交或合并前自动检查单号、路径越界、基线哈希，并做 AI 只读 Diff 审计">
            尚未关联需求与验收标准，关联后可在提交前自动检查改动是否偏离
          </span>
        )}
        <div className="spacer" />
        {checking && (
          <span className="muted small drift-auditing">
            <span className="spin" /> {auditStatus || "审计中…"}
            {activeAuditId && (
              <button
                type="button"
                className="link small"
                onClick={() => api.driftCheckStop(activeAuditId).catch(() => {})}
              >
                停止
              </button>
            )}
          </span>
        )}
        {!disabled && (
          <>
            <button type="button" className="btn small ghost" onClick={() => setEditOpen(true)}>
              <Icon name="link" size={12} />{spec ? "编辑需求" : "关联需求"}
            </button>
            <button
              type="button"
              className="btn small"
              disabled={checking}
              onClick={() => runAudit(true)}
              title="运行确定性检查 + AI 只读 Diff 审计并写入知识库演进记录"
            >
              <Icon name="checkCircle" size={12} />偏离检测
            </button>
            {reports.length > 0 && (
              <button type="button" className="btn small" onClick={() => setReportOpen(true)}>
                报告 ({reports.length})
              </button>
            )}
          </>
        )}
      </div>}

      {editOpen && (
        <TaskRequirementModal
          projectId={projectId}
          initial={spec}
          canDelete={!!spec}
          onSave={handleSaveSpec}
          onDelete={handleDeleteSpec}
          onClose={() => setEditOpen(false)}
        />
      )}

      {reportOpen && activeReport && (
        <Dialog
          title="需求偏离检测报告"
          wide
          onClose={() => setReportOpen(false)}
          actions={
            <>
              <button
                className="btn"
                disabled={checking}
                onClick={() => runAudit(true)}
              >
                {checking ? "检测中…" : "重新运行 AI 偏离检测"}
              </button>
              {projectId && (
                <button
                  className="btn"
                  disabled={busyAction}
                  onClick={async () => {
                    setBusyAction(true);
                    try {
                      const updated = await api.driftSyncReportToKb(activeReport.id);
                      setReports((prev) => prev.map((r) => (r.id === updated.id ? updated : r)));
                      toast("已同步到知识库演进记录", updated.kb_doc_path ?? undefined, "success");
                    } catch (e) {
                      toastError(e, "写入知识库演进记录失败");
                    } finally {
                      setBusyAction(false);
                    }
                  }}
                >
                  <Icon name="book" size={13} />同步演进记录
                </button>
              )}
              <button className="btn primary" onClick={() => setReportOpen(false)}>关闭</button>
            </>
          }
        >
          {reports.length > 1 && (
            <div className="drift-hist-tabs">
              {reports.slice(0, 8).map((r) => {
                const vm = VERDICT_META[r.overall_status] ?? VERDICT_META.inconclusive;
                return (
                  <button
                    key={r.id}
                    type="button"
                    className={"drift-hist-tab" + (r.id === activeReport.id ? " on" : "")}
                    aria-pressed={r.id === activeReport.id}
                    onClick={() => setSelectedReportId(r.id)}
                  >
                    <span className={`dot-mini ${vm.cls}`} />
                    <span>{TRIGGER_LABEL[r.trigger] ?? r.trigger}</span>
                    <small>{timeAgo(r.created_at)}</small>
                  </button>
                );
              })}
            </div>
          )}
          <DriftReportBody
            report={activeReport}
            projectId={projectId}
            busyAction={busyAction}
            onStartChangeFlow={() => handleStartChangeFlow(activeReport)}
            onRefreshBaseline={spec?.baseline_doc_path || spec?.feishu_item_id ? handleRefreshBaseline : undefined}
            onOpenKb={
              projectId
                ? (path) => {
                    setReportOpen(false);
                    actions.go({ kind: "docs", projectId, path });
                  }
                : undefined
            }
          />
        </Dialog>
      )}
    </>
  );
}

// ------------------------------------------------------------------ 提交前 / 合并前统一偏离门禁弹窗

export function DriftPreActionDialog({
  mode,
  taskId,
  projectId,
  branch,
  targetBranch,
  hookFindings,
  onProceed,
  onClose,
}: {
  mode: "pre_commit" | "pre_merge";
  taskId: string;
  projectId: string | null;
  branch?: string | null;
  targetBranch?: string | null;
  hookFindings?: HookFinding[];
  onProceed: (commitMessage?: string) => Promise<void>;
  onClose: () => void;
}) {
  const [spec, setSpec] = useState<TaskRequirementSpec | null>(null);
  const [policy, setPolicy] = useState<EffectiveDriftPolicy | null>(null);
  const [agents, setAgents] = useState<QaAgentInfo[]>([]);
  const [agentId, setAgentId] = useState<string>("");
  const [commitMsg, setCommitMsg] = useState("");
  const [report, setReport] = useState<DriftReport | null>(null);
  const [checking, setChecking] = useState(false);
  const [statusText, setStatusText] = useState("");
  const [activeAuditId, setActiveAuditId] = useState<string | null>(null);
  const [ackChecked, setAckChecked] = useState(false);
  const [ackNote, setAckNote] = useState("");
  const [proceeding, setProceeding] = useState(false);

  useEffect(() => {
    let alive = true;
    Promise.all([
      api.driftTaskSpecGet(taskId).catch(() => null),
      api.driftPolicyGet(projectId).catch(() => null),
      api.kbQaAgents().catch(() => [] as QaAgentInfo[]),
    ]).then(([sp, pol, ags]) => {
      if (!alive) return;
      setSpec(sp);
      setPolicy(pol);
      setAgents(ags);
      const firstAvail = ags.find((a) => a.available)?.id ?? "";
      setAgentId(firstAvail);
      if (mode === "pre_commit" && sp?.requirement_id && !commitMsg) {
        setCommitMsg(`feat: ${sp.requirement_title || "完成需求改动"} (${sp.requirement_id})`);
      }
      // 合并前自动立即跑一次确定性 + AI 只读审计；提交前先跑一次确定性检查，输入提交信息后可随时点「运行完整检测」
      runCheck(mode === "pre_merge" && !!sp?.acceptance_criteria.length && !!firstAvail, firstAvail, mode === "pre_commit" && sp?.requirement_id ? `feat: ${sp.requirement_title || "完成需求改动"} (${sp.requirement_id})` : undefined);
    });
    return () => {
      alive = false;
    };
  }, [taskId, projectId, mode]);

  useEffect(() => {
    let alive = true;
    const un = onDriftAuditEvent((ev) => {
      if (!alive || ev.task_id !== taskId) return;
      setActiveAuditId(ev.audit_id);
      if (ev.phase === "status") setStatusText(ev.text);
      else if (ev.phase === "done") setActiveAuditId(null);
    });
    return () => {
      alive = false;
      un.then((f) => f());
    };
  }, [taskId]);

  const runCheck = async (runAi: boolean, agentOverride?: string, msgOverride?: string) => {
    setChecking(true);
    setAckChecked(false);
    setStatusText(runAi ? "正在运行确定性检查与 AI 只读 Diff 审计…" : "正在运行确定性检查…");
    try {
      const rep = await api.driftRunCheck({
        task_id: taskId,
        trigger: mode,
        commit_message: mode === "pre_commit" ? (msgOverride ?? commitMsg).trim() || null : null,
        branch: branch ?? null,
        run_ai: runAi,
        agent: (agentOverride ?? agentId) || null,
        sync_kb: true,
      });
      setReport(rep);
      window.dispatchEvent(new CustomEvent("dp-drift-updated", { detail: { taskId } }));
    } catch (e) {
      toastError(e, "偏离检测执行失败");
    } finally {
      setChecking(false);
      setStatusText("");
      setActiveAuditId(null);
    }
  };

  const isDrifted = report?.overall_status === "drifted";
  const isInconclusive = report?.overall_status === "inconclusive";
  const needsConfirm = isDrifted || isInconclusive;
  const hardBlocked = (policy?.mode === "block" || report?.enforcement_mode === "block") && isDrifted;
  const hookBlocked = (hookFindings ?? []).some((f) => f.level === "block" && !f.rule.startsWith("drift-"));

  const canSubmit =
    !checking &&
    !proceeding &&
    !hardBlocked &&
    (mode !== "pre_commit" || commitMsg.trim().length > 0) &&
    (!needsConfirm || ackChecked);

  const handleProceed = async () => {
    if (!canSubmit) return;
    setProceeding(true);
    try {
      // 提交前若用户修改了 commit message，先重新校验确定性单号，确保最新 message 被校验与留痕
      let finalRep = report;
      if (mode === "pre_commit") {
        finalRep = await api.driftRunCheck({
          task_id: taskId,
          trigger: "pre_commit",
          commit_message: commitMsg.trim(),
          branch: branch ?? null,
          run_ai: false,
          sync_kb: true,
        });
        setReport(finalRep);
        if (finalRep.overall_status === "drifted" && (policy?.mode === "block" || finalRep.enforcement_mode === "block")) {
          toast("管理员强制策略阻断", "当前提交信息或改动存在偏离，无法提交", "warn");
          setProceeding(false);
          return;
        }
        if (finalRep.overall_status === "drifted" && !ackChecked) {
          toast("检测到偏离", "请先阅读偏离报告并勾选确认，或走需求变更流程更新基线", "warn");
          setProceeding(false);
          return;
        }
      }
      if (finalRep && (finalRep.overall_status === "drifted" || finalRep.overall_status === "inconclusive")) {
        await api.driftRecordDecision(
          finalRep.id,
          "proceeded_with_ack",
          ackNote.trim() || "用户已阅读偏离证据并明确确认继续",
        );
      }
      await onProceed(mode === "pre_commit" ? commitMsg.trim() : undefined);
      window.dispatchEvent(new CustomEvent("dp-drift-updated", { detail: { taskId } }));
      onClose();
    } catch (e) {
      toastError(e, mode === "pre_commit" ? "提交失败" : "合并失败");
    } finally {
      setProceeding(false);
    }
  };

  const handleChangeFlow = async () => {
    if (!report) return;
    setProceeding(true);
    try {
      const res = await api.driftStartChangeFlow(taskId, report.id, ackNote.trim() || undefined);
      setReport(res.report);
      toast(
        "已发起需求变更流程",
        res.cr_doc_path ? `已生成变更申请草稿 ${res.cr_doc_path}` : "已记录变更流程状态",
        "success",
      );
      if (projectId && (res.cr_doc_path || res.baseline_doc_path)) {
        onClose();
        actions.go({ kind: "docs", projectId, path: res.cr_doc_path ?? res.baseline_doc_path ?? undefined });
      }
    } catch (e) {
      toastError(e, "发起需求变更流程失败");
    } finally {
      setProceeding(false);
    }
  };

  const title =
    mode === "pre_commit"
      ? `提交前偏离检查 · ${branch ?? "当前分支"}`
      : `合并前偏离检查 · ${branch ?? "源分支"} → ${targetBranch ?? "当前分支"}`;

  return (
    <Dialog
      title={title}
      wide
      onClose={() => { if (!proceeding) onClose(); }}
      actions={
        <>
          <button className="btn" disabled={proceeding} onClick={onClose}>取消</button>
          <button
            className={"btn " + (isDrifted || hookBlocked ? "danger" : "primary")}
            disabled={!canSubmit}
            onClick={handleProceed}
          >
            {proceeding
              ? mode === "pre_commit" ? "提交中…" : "合并中…"
              : hardBlocked
                ? "已由管理员策略阻断"
                : mode === "pre_commit"
                  ? isDrifted ? "确认偏离并提交" : "提交改动"
                  : isDrifted ? "确认偏离并合并" : "执行合并"}
          </button>
        </>
      }
    >
      <div className="drift-pre-box">
        {mode === "pre_commit" && (
          <label className="field">
            提交信息（将执行 git add -A 后提交；建议包含需求单号 {spec?.requirement_id || "REQ-xxx"}）
            <input
              className="input"
              value={commitMsg}
              onChange={(e) => setCommitMsg(e.target.value)}
              placeholder="feat(scope): 中文摘要 (REQ-102)"
            />
          </label>
        )}

        <div className="drift-pre-toolbar">
          <button
            type="button"
            className="btn small"
            disabled={checking}
            onClick={() => runCheck(false)}
          >
            仅确定性复查
          </button>
          <button
            type="button"
            className="btn small primary"
            disabled={checking}
            onClick={() => runCheck(true)}
          >
            <Icon name="spark" size={12} />
            {checking ? "AI 只读审计中…" : "运行 AI 只读 Diff 审计"}
          </button>
          {agents.some((a) => a.available) && (
            <Select
              label="只读审计 Agent"
              className="form-sel drift-agent-sel"
              value={agentId}
              onChange={setAgentId}
              options={agents
                .filter((a) => a.available)
                .map((a) => ({ value: a.id, label: `审计 Agent：${a.name}` }))}
            />
          )}
          <div className="spacer" />
          {checking && activeAuditId && (
            <button
              type="button"
              className="btn small"
              onClick={() => api.driftCheckStop(activeAuditId).catch(() => {})}
            >
              停止审计
            </button>
          )}
        </div>

        {checking && (
          <div className="banner info small">
            <span className="spin" />
            <span className="banner-t">{statusText || "正在执行偏离检测…"}</span>
          </div>
        )}

        {hookFindings && hookFindings.filter((f) => !f.rule.startsWith("drift-")).length > 0 && (
          <div className="drift-sec">
            <div className="drift-sec-title">常规合并前钩子检查</div>
            <ul className="findings">
              {hookFindings
                .filter((f) => !f.rule.startsWith("drift-"))
                .map((f, i) => (
                  <li key={i} className={f.level}>
                    <Icon name={f.level === "block" ? "x" : "alert"} size={14} />
                    {f.message}
                  </li>
                ))}
            </ul>
          </div>
        )}

        {report && (
          <DriftReportBody
            report={report}
            projectId={projectId}
            busyAction={proceeding}
            onStartChangeFlow={handleChangeFlow}
            onOpenKb={
              projectId
                ? (path) => {
                    onClose();
                    actions.go({ kind: "docs", projectId, path });
                  }
                : undefined
            }
          />
        )}

        {hardBlocked && (
          <div className="banner warn">
            <Icon name="shield" />
            <span className="banner-t">
              <b>管理员强制阻断生效中</b>：{policy?.reason ?? "当前项目策略禁止在存在需求偏离时直接提交/合并。请先修复实现或点击「走需求变更流程更新基线」并在修订基线后重新检测。"}
            </span>
          </div>
        )}

        {needsConfirm && !hardBlocked && (
          <div className="drift-ack-box">
            <label className="drift-ack-check">
              <input
                type="checkbox"
                checked={ackChecked}
                onChange={(e) => setAckChecked(e.target.checked)}
              />
              <span>
                {isDrifted
                  ? "我已阅读上述偏离证据，确认暂不走需求变更更新基线并继续操作（本次确认将写入任务与知识库演进记录，绝不静默放行）"
                  : "我已复核上述「无法判断 / 需关注」项，确认继续操作"}
              </span>
            </label>
            <input
              className="input"
              value={ackNote}
              onChange={(e) => setAckNote(e.target.value)}
              placeholder="可选：填写确认继续的原因或后续基线同步计划（将一并写入知识库演进记录）"
            />
          </div>
        )}
      </div>
    </Dialog>
  );
}
