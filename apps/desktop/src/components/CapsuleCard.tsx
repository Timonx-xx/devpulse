import { useState } from "react";
import { openPath } from "@tauri-apps/plugin-opener";
import { api, errText, timeAgo, type CapsuleAttachmentRef, type CapsuleContext, type ProjectView, type TaskResultPage, type VerifiedPatchPreview } from "../api";
import { downloadAndCacheCapsuleAttachment, formatBytesHuman, isImageAttachment } from "../capsuleAttachments";
import type { CapsuleCategory } from "../capsuleCategory";
import { toast, toastError } from "../store";
import { DiffView } from "./DiffView";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";

const VERIFY_LABEL: Record<string, string> = { passed: "已验证通过", failed: "验证失败", unverified: "尚未复测", skipped: "已跳过验证" };
const ENV_STATUS_LABEL: Record<string, string> = { verified: "已核验", unverified: "待确认", mock: "模拟数据", unknown: "未知", mismatch: "版本不一致" };

function shortHash(h?: string | null): string {
  return h ? h.slice(0, 8) : "";
}

function repoLabel(remote?: string | null): string {
  if (!remote) return "";
  return remote.replace(/^https?:\/\//, "").replace(/^ssh:\/\//, "").replace(/\.git$/, "");
}

function copyText(label: string, val: string) {
  navigator.clipboard.writeText(val).then(() => toast(`已复制${label}`, val, "info")).catch(() => {});
}

/** 胶囊列表卡片中的精简结构化标签条（支持 v2 指针与 v1 历史兼容）。 */
export function CapsuleMetaPills({ context, projectRemote }: { context?: CapsuleContext | null; projectRemote?: string | null }) {
  const ptr = context?.code_pointers?.[0] ?? null;
  const envEv = context?.env_evidences?.[0] ?? null;
  const projName = context?.project?.name || (projectRemote ? repoLabel(projectRemote).split("/").slice(-1)[0] : "");
  const branch = ptr?.branch ?? context?.git?.branch;
  const head = shortHash(ptr?.commit || context?.git?.head_commit);
  const envName = envEv?.environment ?? context?.environment ?? null;
  const totalFiles = ptr?.total_files ?? context?.diff?.total_files ?? 0;
  const diff = context?.diff;
  const task = context?.task;
  const hasPatch = !!context?.patch_attachment;
  const attCount = context?.attachments?.length ?? 0;

  if (!projName && !branch && !head && !envName && !totalFiles && !task && !hasPatch && attCount === 0) return null;

  return (
    <div className="cap-pills">
      {projName && <span className="cap-pill"><Icon name="folder" size={12} />{projName}</span>}
      {envName && (
        <span className={"cap-pill" + (envEv?.evidence_status === "mock" ? " warn" : "")}>
          环境：{envName}
          {envEv?.deployed_version ? ` · ${envEv.deployed_version}` : envEv?.deployed_commit ? ` · ${shortHash(envEv.deployed_commit)}` : ""}
        </span>
      )}
      {branch && (
        <span className="cap-pill mono">
          <Icon name="branch" size={12} />
          {branch}
          {head && <span className="cap-sha">@{head}</span>}
        </span>
      )}
      {!branch && head && <span className="cap-pill mono">@{head}</span>}
      {(ptr?.pushed === false || context?.git?.dirty) && <span className="cap-pill warn">仅本机未推送</span>}
      {totalFiles > 0 && (
        <span className="cap-pill mono">
          <Icon name="diff" size={12} />
          {totalFiles} 文件
          {diff && (diff.additions > 0 || diff.deletions > 0) && (
            <>
              <span className="add">+{diff.additions}</span>
              <span className="del">-{diff.deletions}</span>
            </>
          )}
        </span>
      )}
      {hasPatch && <span className="cap-pill warn">附限时 Patch</span>}
      {attCount > 0 && <span className="cap-pill"><Icon name="clip" size={12} />{attCount} 个加密附件</span>}
      {task && (task.turns ?? 0) > 0 && <span className="cap-pill"><Icon name="spark" size={12} />{task.turns} 轮对话</span>}
    </div>
  );
}

/** 胶囊详情与发送预览共用的结构化现场卡片（v2 指针 + 免仓运维摘要 + 按需 Patch 预览 + v1 兼容）。 */
export function CapsuleContextCard({
  context,
  category,
  showEmptyHandover = false,
  projectRemote,
  localProject,
  onBindProject,
  compact = false,
  capsuleId,
  spaceId,
  canRevokePatch = false,
  onPatchChanged,
}: {
  context?: CapsuleContext | null;
  category?: CapsuleCategory | null;
  /** 详情页为 true：第二层四字段即使留空也显式展示「发起方未写」 */
  showEmptyHandover?: boolean;
  projectRemote?: string | null;
  localProject?: ProjectView | null;
  onBindProject?: () => void;
  compact?: boolean;
  capsuleId?: string | null;
  spaceId?: string | null;
  canRevokePatch?: boolean;
  onPatchChanged?: () => void;
}) {
  const [showAllFiles, setShowAllFiles] = useState(false);
  const [showLegacyDiff, setShowLegacyDiff] = useState(false);
  const [attState, setAttState] = useState<
    Record<string, { loading?: boolean; dataUrl?: string; localPath?: string | null; fromCache?: boolean; error?: string }>
  >({});
  const [deletingAttId, setDeletingAttId] = useState<string | null>(null);
  const [patchState, setPatchState] = useState<{
    loading: boolean;
    text: string | null;
    verified: VerifiedPatchPreview | null;
    error: string | null;
  }>({ loading: false, text: null, verified: null, error: null });
  const [revokingPatch, setRevokingPatch] = useState(false);
  const [resultPage, setResultPage] = useState<TaskResultPage | null>(null);
  const [loadingResult, setLoadingResult] = useState(false);

  const remote = context?.project?.remote_url ?? projectRemote ?? null;
  const pointers = context?.code_pointers ?? [];
  const envs = context?.env_evidences ?? [];
  const conclusion = context?.conclusion ?? null;
  const ops = context?.ops_summary ?? null;
  const patchRef = context?.patch_attachment ?? null;
  const handover = context?.handover ?? null;
  const extras = context?.extras ?? null;
  const attachments = context?.attachments ?? [];
  const resultRef = context?.result_ref ?? null;
  const git = context?.git ?? null;
  const diff = context?.diff ?? null;
  const task = context?.task ?? null;
  const hasAny = !!(
    showEmptyHandover ||
    context?.project ||
    remote ||
    conclusion ||
    handover ||
    extras ||
    attachments.length > 0 ||
    pointers.length > 0 ||
    envs.length > 0 ||
    ops ||
    patchRef ||
    resultRef ||
    git ||
    diff ||
    task
  );

  if (!hasAny) return null;

  const loadAttachment = async (att: CapsuleAttachmentRef) => {
    if (!capsuleId) return;
    setAttState((prev) => ({ ...prev, [att.id]: { ...prev[att.id], loading: true, error: undefined } }));
    try {
      const res = await downloadAndCacheCapsuleAttachment(capsuleId, att, spaceId ?? null);
      setAttState((prev) => ({
        ...prev,
        [att.id]: { loading: false, dataUrl: res.dataUrl, localPath: res.localPath, fromCache: res.fromCache },
      }));
      if (!isImageAttachment(att.mime_type, att.filename) && res.localPath) {
        toast(res.fromCache ? "已命中本地缓存" : "已解密并缓存到本地", res.localPath, "success");
      }
    } catch (e) {
      setAttState((prev) => ({ ...prev, [att.id]: { loading: false, error: errText(e) } }));
    }
  };

  const removeAttachment = async (att: CapsuleAttachmentRef) => {
    if (!capsuleId || deletingAttId) return;
    setDeletingAttId(att.id);
    try {
      await api.hub("DELETE", `/api/capsules/${capsuleId}/attachments/${att.id}`, undefined, spaceId ?? null);
      toast("已删除加密附件", att.filename, "success");
      onPatchChanged?.();
    } catch (e) {
      toastError(e, "删除附件失败");
    } finally {
      setDeletingAttId(null);
    }
  };

  const handoverRows: { key: string; label: string; value: string | null | undefined }[] = [
    { key: "goal", label: "目标", value: handover?.goal },
    { key: "progress", label: "进展", value: handover?.progress },
    { key: "blocker_next", label: "卡点与下一步", value: handover?.blocker_next },
    { key: "acceptance", label: "验收标准", value: handover?.acceptance },
    ...(category === "bug" || handover?.repro_steps
      ? [{ key: "repro_steps", label: "复现步骤（缺陷）", value: handover?.repro_steps }]
      : []),
    ...(category === "decision" || handover?.decision_options
      ? [{ key: "decision_options", label: "选项与结论（决策）", value: handover?.decision_options }]
      : []),
  ];
  const showHandoverSec = showEmptyHandover || handoverRows.some((r) => !!r.value?.trim());
  const showExtrasSec = !!(extras?.ruled_out?.trim() || extras?.risks?.trim() || attachments.length > 0);

  const loadPatchOnDemand = async () => {
    if (!capsuleId || !patchRef || patchState.loading) return;
    setPatchState({ loading: true, text: null, verified: null, error: null });
    try {
      const resp = await api.hub(
        "GET",
        `/api/capsules/${capsuleId}/patch/${patchRef.attachment_id}`,
        undefined,
        spaceId,
      );
      const text: string = resp.patch_text ?? "";
      const verified = await api.capsuleVerifyPatchPreview(localProject?.id ?? null, patchRef, text);
      setPatchState({ loading: false, text, verified, error: null });
    } catch (e) {
      setPatchState({ loading: false, text: null, verified: null, error: errText(e) });
    }
  };

  const revokePatch = async () => {
    if (!capsuleId || !patchRef || revokingPatch) return;
    setRevokingPatch(true);
    try {
      await api.hub("DELETE", `/api/capsules/${capsuleId}/patch/${patchRef.attachment_id}`, undefined, spaceId);
      setPatchState({ loading: false, text: null, verified: null, error: null });
      toast("已撤销 Patch 附件", "中心密文与现场引用已清理", "success");
      onPatchChanged?.();
    } catch (e) {
      toastError(e, "撤销附件失败");
    } finally {
      setRevokingPatch(false);
    }
  };

  const loadFullResultOnDemand = async (startChar = 0) => {
    if (!resultRef?.run_id || loadingResult) return;
    setLoadingResult(true);
    try {
      const page = await api.taskReadResultPage(resultRef.run_id, { startChar, maxChars: 4000 });
      setResultPage((prev) =>
        prev && startChar > 0 ? { ...page, text: prev.text + page.text } : page,
      );
    } catch (e) {
      toast("原任务完整结果仅在本机任务页可读", errText(e), "info");
    } finally {
      setLoadingResult(false);
    }
  };

  return (
    <div className={"cap-ctx" + (compact ? " compact" : "")}>
      {/* 第二层：结构化交接四字段（目标/进展/卡点下一步/验收 + 类别专项），留空显式标注「发起方未写」 */}
      {showHandoverSec && (
        <div className="cap-sec" data-testid="capsule-layer2-handover">
          <div className="cap-sec-h">
            <Icon name="list" size={14} />
            <b>结构化交接（第二层）</b>
            <span className="muted small">四字段与类别专项</span>
          </div>
          <div className="cap-handover-grid">
            {handoverRows.map((row) => {
              const val = row.value?.trim();
              return (
                <div key={row.key} className={"cap-handover-item" + (val ? "" : " missing")}>
                  <div className="cap-handover-k">{row.label}</div>
                  {val ? (
                    <div className="cap-handover-v">{val}</div>
                  ) : (
                    <div className="cap-handover-empty" data-testid={`handover-empty-${row.key}`}>
                      发起方未写
                    </div>
                  )}
                </div>
              );
            })}
          </div>
        </div>
      )}

      {/* 第三层：已排除方案、风险提示与 Hub 加密附件（按需解密本地缓存） */}
      {showExtrasSec && (
        <div className="cap-sec" data-testid="capsule-layer3-extras">
          <div className="cap-sec-h">
            <Icon name="shield" size={14} />
            <b>深化信息与加密附件（第三层）</b>
            {attachments.length > 0 && <span className="muted small">{attachments.length} 个 Hub 加密对象</span>}
          </div>
          {extras?.ruled_out?.trim() && (
            <div className="cap-kv">
              <span>已排除方案</span>
              <div className="small cap-pre-wrap">{extras.ruled_out}</div>
            </div>
          )}
          {extras?.risks?.trim() && (
            <div className="cap-kv">
              <span>风险提示</span>
              <div className="small cap-pre-wrap cap-risk-text">{extras.risks}</div>
            </div>
          )}
          {attachments.length > 0 && (
            <div className="cap-att-list" data-testid="capsule-attachments-list">
              {attachments.map((att) => {
                const st = attState[att.id];
                const isImg = isImageAttachment(att.mime_type, att.filename);
                return (
                  <div key={att.id} className="cap-att-card">
                    <div className="cap-att-row">
                      <Icon name={isImg ? "image" : "clip"} size={14} />
                      <div className="cap-att-info">
                        <div className="cap-att-name" title={att.filename}>{att.filename}</div>
                        <div className="muted small mono">
                          {formatBytesHuman(att.size_bytes)} · {att.mime_type}
                          {att.width && att.height ? ` · ${att.width}×${att.height}` : ""}
                          {att.compressed ? " · 已压缩" : ""}
                          {" · "}sha256:{shortHash(att.sha256)}
                          {st?.fromCache ? " · 本地缓存" : ""}
                        </div>
                      </div>
                      <div className="row-flex" style={{ margin: 0, gap: 4 }}>
                        {!compact && capsuleId && (
                          <button
                            type="button"
                            className="btn small"
                            disabled={st?.loading}
                            onClick={() => loadAttachment(att)}
                          >
                            {st?.loading ? "解密中…" : st?.dataUrl ? "刷新缓存" : isImg ? "解密预览" : "下载到本地缓存"}
                          </button>
                        )}
                        {st?.localPath && (
                          <button
                            type="button"
                            className="btn small"
                            onClick={() => openPath(st.localPath!).catch(toastError)}
                          >
                            打开文件
                          </button>
                        )}
                        {!compact && capsuleId && canRevokePatch && (
                          <button
                            type="button"
                            className="btn small danger"
                            disabled={deletingAttId === att.id}
                            onClick={() => removeAttachment(att)}
                          >
                            {deletingAttId === att.id ? "删除中…" : "删除"}
                          </button>
                        )}
                      </div>
                    </div>
                    {st?.error && <div className="err-card" style={{ marginTop: 6 }}><Icon name="alert" /><span>{st.error}</span></div>}
                    {isImg && st?.dataUrl && (
                      <div className="cap-att-preview">
                        <img src={st.dataUrl} alt={att.filename} />
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}
        </div>
      )}

      {/* 1. 短结论与验收要点 */}
      {(conclusion || resultRef) && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="spark" size={14} />
            <b>结论与验证</b>
            {(conclusion?.verification_status || resultRef?.verification_status) && (
              <span className="cap-tag">
                {VERIFY_LABEL[(conclusion?.verification_status || resultRef?.verification_status)!] ??
                  conclusion?.verification_status ??
                  resultRef?.verification_status}
              </span>
            )}
            <div className="spacer" />
            {resultRef?.has_full_result && resultRef.run_id && !compact && (
              <button
                type="button"
                className="btn small"
                disabled={loadingResult}
                onClick={() => loadFullResultOnDemand(0)}
              >
                {loadingResult ? "读取中…" : resultPage ? "刷新本机原文" : "按需查看本机原文"}
              </button>
            )}
          </div>
          <div className="cap-task-body">
            {(conclusion?.summary || resultRef?.summary) && (
              <div className="cap-block">
                <div className="cap-block-v">{conclusion?.summary || resultRef?.summary}</div>
              </div>
            )}
            {conclusion?.impact && (
              <div className="cap-kv"><span>影响</span><div className="small">{conclusion.impact}</div></div>
            )}
            {conclusion?.next_step && (
              <div className="cap-kv"><span>下一步</span><div className="small">{conclusion.next_step}</div></div>
            )}
            {(conclusion?.acceptance?.length ?? 0) > 0 && (
              <div className="cap-block">
                <div className="cap-block-l">验收要点</div>
                <ul className="small" style={{ margin: "4px 0 0 18px", padding: 0 }}>
                  {conclusion!.acceptance!.map((ac, i) => <li key={i}>{ac}</li>)}
                </ul>
              </div>
            )}
            {resultPage && (
              <div className="cap-block">
                <div className="cap-block-l">
                  本机完整结果（仅任务所有者按需读取 · {resultPage.end_char}/{resultPage.total_chars} 字）
                </div>
                <div className="cap-block-md"><Markdown text={resultPage.text} /></div>
                {resultPage.has_more && resultPage.next_start_char !== null && (
                  <button
                    type="button"
                    className="link small"
                    disabled={loadingResult}
                    onClick={() => loadFullResultOnDemand(resultPage.next_start_char!)}
                  >
                    继续加载剩余内容…
                  </button>
                )}
              </div>
            )}
          </div>
        </div>
      )}

      {/* 2. 代码指针（有仓定位） */}
      {(pointers.length > 0 || context?.project || remote || git) && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="folder" size={14} />
            <b>代码指针</b>
            <div className="spacer" />
            {localProject ? (
              <span className="cap-match ok"><span className="dot dot-ok" />本机项目：{localProject.name}</span>
            ) : remote ? (
              <span className="cap-match warn">
                <span className="dot dot-w" />本机未绑定该仓库
                {onBindProject && <button type="button" className="link small" onClick={onBindProject}>绑定目录…</button>}
              </span>
            ) : null}
          </div>
          {pointers.length > 0 ? (
            pointers.map((cp, idx) => {
              const cpFiles = cp.files ?? [];
              const shownFiles = showAllFiles ? cpFiles : cpFiles.slice(0, compact ? 6 : 12);
              return (
                <div key={`${cp.repo_id}-${idx}`} className="cap-meta-grid">
                  <div className="cap-kv">
                    <span>仓库</span>
                    <div>
                      <b>{context?.project?.name || repoLabel(cp.repo_id)}</b>
                      {cp.repo_id && <code className="cap-remote" title={cp.repo_id}>{repoLabel(cp.repo_id)}</code>}
                    </div>
                  </div>
                  {(cp.branch || cp.commit) && (
                    <div className="cap-kv">
                      <span>提交定位</span>
                      <div className="cap-inline">
                        {cp.branch && (
                          <button type="button" className="cap-code-btn" title="点击复制分支名" onClick={() => copyText("分支名", cp.branch!)}>
                            <Icon name="branch" size={12} /><code>{cp.branch}</code>
                          </button>
                        )}
                        {cp.commit && (
                          <button type="button" className="cap-code-btn" title={cp.commit} onClick={() => copyText("提交哈希", cp.commit)}>
                            <code>{shortHash(cp.commit)}</code>
                          </button>
                        )}
                        {cp.base_commit && cp.base_commit !== cp.commit && (
                          <span className="muted small mono">基线 {shortHash(cp.base_commit)}</span>
                        )}
                        {cp.pushed === true && <span className="cap-tag">已推送</span>}
                        {cp.pushed === false && <span className="cap-dirty-note">仅本机未推送</span>}
                      </div>
                    </div>
                  )}
                  {shownFiles.length > 0 && (
                    <div className="cap-files" style={{ gridColumn: "1 / -1" }}>
                      {shownFiles.map((f) => {
                        const st = f.status === "?" ? "A" : (f.status || "M");
                        return (
                          <div key={f.path} className="cap-file">
                            <span className={"st st-" + st}>{st}</span>
                            <code className="cap-file-p" title={f.path}>{f.path}</code>
                            {f.line_range && <span className="mono small muted">L{f.line_range[0]}-{f.line_range[1]}</span>}
                          </div>
                        );
                      })}
                      {(cpFiles.length > shownFiles.length || cp.files_truncated) && (
                        <div className="cap-files-more">
                          {cpFiles.length > shownFiles.length && (
                            <button type="button" className="link small" onClick={() => setShowAllFiles(true)}>
                              显示全部 {cpFiles.length} 个关键文件
                            </button>
                          )}
                          {cp.total_files > cpFiles.length && (
                            <span className="muted small">共 {cp.total_files} 个改动文件（已按指针上限截断，可在本地按基线查看全量 Diff）</span>
                          )}
                        </div>
                      )}
                    </div>
                  )}
                </div>
              );
            })
          ) : (
            <div className="cap-meta-grid">
              {(context?.project?.name || remote) && (
                <div className="cap-kv">
                  <span>项目</span>
                  <div>
                    <b>{context?.project?.name || repoLabel(remote)}</b>
                    {remote && <code className="cap-remote" title={remote}>{repoLabel(remote)}</code>}
                  </div>
                </div>
              )}
              {git?.branch && (
                <div className="cap-kv">
                  <span>分支</span>
                  <div className="cap-inline">
                    <button type="button" className="cap-code-btn" onClick={() => copyText("分支名", git.branch!)}>
                      <Icon name="branch" size={12} /><code>{git.branch}</code>
                    </button>
                    {git.head_commit && <code>{shortHash(git.head_commit)}</code>}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      )}

      {/* 3. 环境与部署证据 */}
      {envs.length > 0 && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="clock" size={14} />
            <b>环境部署证据</b>
          </div>
          <div className="cap-meta-grid">
            {envs.map((ev, idx) => (
              <div key={`${ev.environment}-${idx}`} className="cap-kv">
                <span>{ev.environment}</span>
                <div className="small">
                  <b>{ev.deployed_version || (ev.deployed_commit ? shortHash(ev.deployed_commit) : "未知")}</b>
                  {" · "}
                  <span className="muted">来源 {ev.provider} · {ENV_STATUS_LABEL[ev.evidence_status] ?? ev.evidence_status}</span>
                  {ev.observed_at > 0 && <span className="muted"> · {timeAgo(ev.observed_at)}</span>}
                  {ev.note && <div className="muted">{ev.note}</div>}
                </div>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* 4. 业务与运维摘要（免仓视图） */}
      {ops && !compact && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="shield" size={14} />
            <b>业务与运维摘要（免仓可读）</b>
            <div className="spacer" />
            {ops.action_advice && !ops.advice_verified && <span className="cap-pill warn">含未验证建议</span>}
          </div>
          <div className="cap-meta-grid">
            <div className="cap-kv"><span>服务</span><div className="small"><b>{ops.service}</b>{ops.environment ? ` · ${ops.environment}` : ""}</div></div>
            {ops.deployed_version && <div className="cap-kv"><span>运行版本</span><div className="small mono">{ops.deployed_version}{ops.deployed_commit ? ` (${shortHash(ops.deployed_commit)})` : ""}</div></div>}
            {ops.impact_scope && <div className="cap-kv"><span>影响范围</span><div className="small">{ops.impact_scope}</div></div>}
            {ops.symptom && <div className="cap-kv"><span>异常特征</span><div className="small">{ops.symptom}</div></div>}
            {ops.action_advice && (
              <div className="cap-kv">
                <span>处置建议</span>
                <div className="small">
                  {ops.action_advice}
                  {!ops.advice_verified && <span className="muted">（未验证建议，执行前请复核）</span>}
                </div>
              </div>
            )}
            {ops.owner && <div className="cap-kv"><span>负责人</span><div className="small">{ops.owner}</div></div>}
            {ops.contact_hint && <div className="cap-kv"><span>联系协助</span><div className="small muted">{ops.contact_hint}</div></div>}
          </div>
        </div>
      )}

      {/* 5. 可选未推送 Patch 附件（只读按需下载校验，绝不自动应用或送模型） */}
      {patchRef && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="diff" size={14} />
            <b>未推送 Patch 临时附件</b>
            <span className="muted small mono">
              {patchRef.file_count} 文件 · {(patchRef.size_bytes / 1024).toFixed(1)} KiB · 基线 {shortHash(patchRef.base_commit)}
            </span>
            <div className="spacer" />
            {!compact && capsuleId && (
              <>
                <button type="button" className="btn small" disabled={patchState.loading} onClick={loadPatchOnDemand}>
                  {patchState.loading ? "校验下载中…" : patchState.text ? "重新校验" : "按需校验并预览"}
                </button>
                {canRevokePatch && (
                  <button type="button" className="btn small danger" disabled={revokingPatch} onClick={revokePatch}>
                    {revokingPatch ? "撤销中…" : "撤销附件"}
                  </button>
                )}
              </>
            )}
          </div>
          <div className="small muted" style={{ marginBottom: 6 }}>
            有效期至 {new Date(patchRef.expires_at).toLocaleString()} · SHA-256 <code>{shortHash(patchRef.sha256)}</code> · 仅供人工只读预览，不自动应用、不送入模型
          </div>
          {patchState.error && <div className="err-card"><Icon name="alert" /><span>{patchState.error}</span></div>}
          {patchState.verified?.warning && <div className="cap-warn-line"><Icon name="alert" size={13} />{patchState.verified.warning}</div>}
          {patchState.text && (
            <div className="cap-diff-wrap">
              <DiffView diff={patchState.text} />
            </div>
          )}
        </div>
      )}

      {/* 6. 历史 v1 兼容：仅在旧记录确实自带内联 diff.summary 时提供折叠查看 */}
      {diff && diff.summary && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="diff" size={14} />
            <b>历史 Diff 摘要（v1 兼容）</b>
            <div className="spacer" />
            <button type="button" className="btn small" onClick={() => setShowLegacyDiff((v) => !v)}>
              {showLegacyDiff ? "收起" : "展开查看"}
            </button>
          </div>
          {showLegacyDiff && (
            <div className="cap-diff-wrap">
              <DiffView diff={diff.summary} />
            </div>
          )}
        </div>
      )}

      {/* 7. 历史 v1 兼容任务失败提示 */}
      {task?.failure && (
        <div className="cap-sec">
          <div className="err-card">
            <Icon name="alert" />
            <span>上次中断/失败：{task.failure}</span>
          </div>
        </div>
      )}
    </div>
  );
}
