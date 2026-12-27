import { Loading } from "./Status";
import { useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  errText,
  type CommitFileItem,
  type CommitModuleGroup,
  type CommitPreview,
  type ExecuteCommitReq,
  type ExecuteCommitResult,
  type OpResult,
  type PushTargetInfo,
} from "../api";
import { actions, toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { DiffView } from "./DiffView";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";

/** 独立推送确认弹窗：推送前展示远端地址、本地与远端分支及待推送提交数，明确禁止 force push。 */
export function PushConfirmDialog({
  target,
  initialInfo,
  onClose,
  onPushed,
}: {
  target: string;
  initialInfo?: PushTargetInfo | null;
  onClose: () => void;
  onPushed?: (res: OpResult) => void;
}) {
  const [info, setInfo] = useState<PushTargetInfo | null>(initialInfo ?? null);
  const [loading, setLoading] = useState(!initialInfo);
  const [pushing, setPushing] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let alive = true;
    setLoading(true);
    api
      .gitPushInfo(target)
      .then((res) => {
        if (!alive) return;
        setInfo(res);
        setError(null);
      })
      .catch((e) => {
        if (!alive) return;
        setError(errText(e));
      })
      .finally(() => {
        if (alive) setLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [target]);

  const doPush = async () => {
    if (!info?.can_push || !info.branch || pushing) return;
    setPushing(true);
    setError(null);
    try {
      const res = await api.gitSafePush(target, {
        remote: info.remote_name,
        branch: info.branch,
      });
      toast("推送完成", res.message, "success");
      actions?.refreshGitMarks?.();
      onPushed?.(res);
      onClose();
    } catch (e) {
      const msg = errText(e);
      setError(msg);
      toastError(e, "推送失败");
    } finally {
      setPushing(false);
    }
  };

  return (
    <Dialog
      title="推送到远程仓库"
      onClose={onClose}
      actions={
        <>
          <button className="btn" disabled={pushing} onClick={onClose}>
            取消
          </button>
          <button
            className="btn primary"
            disabled={loading || pushing || !info?.can_push}
            onClick={doPush}
          >
            {pushing ? (
              <>
                <span className="spin" aria-hidden="true" />
                推送中…
              </>
            ) : (
              <>
                <Icon name="arrowUp" size={14} />
                确认推送
              </>
            )}
          </button>
        </>
      }
    >
      {loading && !info ? (
        <p><Loading>正在读取远端与分支信息</Loading></p>
      ) : info ? (
        <div className="commit-push-box">
          <div className="commit-push-kv">
            <div>
              <span>目标远端</span>
              <b>{info.remote_name}</b>
              {info.remote_url && <code className="commit-remote-url">{info.remote_url}</code>}
            </div>
            <div>
              <span>推送分支</span>
              <code>
                {info.branch ?? "游离 HEAD"} → {info.remote_name}/{info.remote_branch ?? info.branch ?? "?"}
              </code>
            </div>
            <div>
              <span>同步状态</span>
              <span>
                {info.upstream ? (
                  <>
                    上游 <code>{info.upstream}</code> ·{" "}
                    {info.ahead > 0 ? `领先 ${info.ahead} 个提交` : "无待推送新提交"}
                    {info.behind > 0 ? `（落后远端 ${info.behind} 个提交）` : ""}
                  </>
                ) : (
                  <>尚未建立远端跟踪，将执行安全首次推送（-u）</>
                )}
              </span>
            </div>
          </div>
          {!info.can_push && info.reason && (
            <div className="banner warn small">
              <Icon name="alert" size={14} />
              <span className="banner-t">{info.reason}</span>
            </div>
          )}
          {info.behind > 0 && (
            <div className="banner warn small">
              <Icon name="alert" size={14} />
              <span className="banner-t">
                本地落后远端 {info.behind} 个提交，安全推送将拒绝覆盖远端历史；请先拉取或合并后再推。
              </span>
            </div>
          )}
          <div className="banner info small">
            <Icon name="shield" size={14} />
            <span className="banner-t">
              已启用安全推送策略：严格<b>禁止 force push</b>，绝不改写远端历史。
            </span>
          </div>
        </div>
      ) : null}
      {error && (
        <div className="banner danger small" style={{ marginTop: 10 }}>
          <Icon name="alert" size={14} />
          <span className="banner-t">{error}</span>
        </div>
      )}
    </Dialog>
  );
}

interface BatchFailure {
  index: number;
  message: string;
  error: string;
}

/** 一键提交弹窗（提交与推送严格分离）：
 * - 按目录/模块预分组展示文件，支持单次提交（跨模块只提示不阻断）与按模块分批提交（每批独立提交信息与变更记录）；
 * - 提交前：文件清单、diff 统计、单文件 diff 审阅、敏感文件默认排除与醒目告警、自动生成 Conventional Commit（可改）、自动生成变更记录预览；
 * - 提交后：展示每批提交哈希、落盘记录与知识库刷新状态，有剩余文件时支持直接继续提交下一批，并提供独立的「推送…」按钮。
 */
export function CommitDialog({
  target,
  taskTitle,
  initialMode = "single",
  onClose,
  onCommitted,
  onPushed,
}: {
  target: string;
  taskTitle?: string | null;
  initialMode?: "single" | "batch";
  onClose: () => void;
  onCommitted?: (res: ExecuteCommitResult) => void;
  onPushed?: (res: OpResult) => void;
}) {
  const [preview, setPreview] = useState<CommitPreview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [mode, setMode] = useState<"single" | "batch">(initialMode);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [message, setMessage] = useState("");
  const [userEditedMsg, setUserEditedMsg] = useState(false);
  const [appendCoAuthor, setAppendCoAuthor] = useState(true);
  const [genChangelog, setGenChangelog] = useState(true);
  const [showChangelogPreview, setShowChangelogPreview] = useState(false);
  const [diffPath, setDiffPath] = useState<string | null>(null);
  const [diffText, setDiffText] = useState<string>("");
  const [diffLoading, setDiffLoading] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  // 分批提交状态（按模块分组键索引）
  const [batchEnabled, setBatchEnabled] = useState<Record<string, boolean>>({});
  const [batchMessages, setBatchMessages] = useState<Record<string, string>>({});
  const [batchEdited, setBatchEdited] = useState<Record<string, boolean>>({});
  const [batchSelectedFiles, setBatchSelectedFiles] = useState<Record<string, Set<string>>>({});
  // 提交结果（支持多次单批提交累计或一次分批提交多条结果）
  const [committedList, setCommittedList] = useState<ExecuteCommitResult[]>([]);
  const [showDoneView, setShowDoneView] = useState(false);
  const [batchFailure, setBatchFailure] = useState<BatchFailure | null>(null);
  const [remainingFiles, setRemainingFiles] = useState(0);
  const [lastPushInfo, setLastPushInfo] = useState<PushTargetInfo | null>(null);
  const [pushModal, setPushModal] = useState(false);
  const [pushedMsg, setPushedMsg] = useState<string | null>(null);
  const seq = useRef(0);

  const syncBatchStateFromPreview = (p: CommitPreview, resetEdited: boolean) => {
    setBatchEnabled((prev) => {
      const next: Record<string, boolean> = {};
      for (const g of p.groups) {
        next[g.key] = !resetEdited && g.key in prev ? prev[g.key] : g.safe_paths.length > 0;
      }
      return next;
    });
    setBatchMessages((prev) => {
      const next: Record<string, string> = {};
      for (const g of p.groups) {
        next[g.key] = !resetEdited && batchEdited[g.key] && prev[g.key] != null
          ? prev[g.key]
          : g.suggested_message;
      }
      return next;
    });
    if (resetEdited) setBatchEdited({});
    setBatchSelectedFiles((prev) => {
      const next: Record<string, Set<string>> = {};
      for (const g of p.groups) {
        if (!resetEdited && prev[g.key]) {
          const valid = new Set(g.paths);
          const kept = [...prev[g.key]].filter((path) => valid.has(path));
          next[g.key] = new Set(kept);
        } else {
          next[g.key] = new Set(g.safe_paths);
        }
      }
      return next;
    });
  };

  const loadPreview = async (selectedOverride?: string[], resetAll = false) => {
    const n = ++seq.current;
    setLoading(true);
    try {
      const p = await api.gitCommitPrepare(target, {
        taskTitle: taskTitle ?? null,
        selectedPaths: selectedOverride ?? null,
      });
      if (n !== seq.current) return;
      setPreview(p);
      setError(null);
      if (!selectedOverride) {
        setSelected(new Set(p.files.filter((f) => f.selected).map((f) => f.path)));
        syncBatchStateFromPreview(p, resetAll);
        if (p.groups.length <= 1) {
          setMode("single");
        }
      }
      if (resetAll || !userEditedMsg) {
        setMessage(p.suggested_message);
        if (resetAll) setUserEditedMsg(false);
      }
      if (p.enforced_by_team) {
        setGenChangelog(true);
      }
    } catch (e) {
      if (n !== seq.current) return;
      setError(errText(e));
    } finally {
      if (n === seq.current) setLoading(false);
    }
  };

  useEffect(() => {
    setMode(initialMode);
    loadPreview(undefined, true);
  }, [target, taskTitle, initialMode]);

  useEffect(() => {
    if (!diffPath) {
      setDiffText("");
      return;
    }
    let alive = true;
    setDiffLoading(true);
    api
      .gitWorkingDiffFile(target, diffPath)
      .then((t) => {
        if (alive) setDiffText(t);
      })
      .catch((e) => {
        if (alive) setDiffText(`读取差异失败：${errText(e)}`);
      })
      .finally(() => {
        if (alive) setDiffLoading(false);
      });
    return () => {
      alive = false;
    };
  }, [target, diffPath]);

  const fileMap = useMemo(() => {
    const m = new Map<string, CommitFileItem>();
    for (const f of preview?.files ?? []) m.set(f.path, f);
    return m;
  }, [preview]);

  const confirmSensitiveIfNeeded = async (f: CommitFileItem, currentlyChecked: boolean) => {
    if (!f.sensitive || currentlyChecked) return true;
    return confirmDialog(
      "确认包含敏感文件？",
      <p>
        <code>{f.path}</code> 被识别为敏感文件（{f.sensitive_reason ?? "疑似密钥/凭据"}）。强烈建议保持排除，避免将密钥或环境变量提交到 Git 历史。
      </p>,
      { danger: true, okText: "仍然勾选" },
    );
  };

  const toggleFile = async (f: CommitFileItem) => {
    const checked = selected.has(f.path);
    if (!(await confirmSensitiveIfNeeded(f, checked))) return;
    const next = new Set(selected);
    if (checked) next.delete(f.path);
    else next.add(f.path);
    setSelected(next);
    loadPreview([...next]);
  };

  const toggleGroupInSingleMode = (g: CommitModuleGroup) => {
    if (g.safe_paths.length === 0) return;
    const allChecked = g.safe_paths.every((p) => selected.has(p));
    const next = new Set(selected);
    if (allChecked) {
      for (const p of g.paths) next.delete(p);
    } else {
      for (const p of g.safe_paths) next.add(p);
    }
    setSelected(next);
    loadPreview([...next]);
  };

  const selectOnlyGroup = (g: CommitModuleGroup) => {
    const next = new Set(g.safe_paths);
    setSelected(next);
    setUserEditedMsg(false);
    loadPreview([...next]);
  };

  const toggleAllSafe = () => {
    if (!preview) return;
    const safePaths = preview.files.filter((f) => !f.sensitive).map((f) => f.path);
    const allChecked = safePaths.length > 0 && safePaths.every((p) => selected.has(p));
    const next = allChecked ? new Set<string>() : new Set(safePaths);
    setSelected(next);
    loadPreview([...next]);
  };

  const toggleBatchFile = async (groupKey: string, f: CommitFileItem) => {
    const cur = batchSelectedFiles[groupKey] ?? new Set<string>();
    const checked = cur.has(f.path);
    if (!(await confirmSensitiveIfNeeded(f, checked))) return;
    const next = new Set(cur);
    if (checked) next.delete(f.path);
    else next.add(f.path);
    setBatchSelectedFiles((prev) => ({ ...prev, [groupKey]: next }));
    if (next.size > 0 && !batchEnabled[groupKey]) {
      setBatchEnabled((prev) => ({ ...prev, [groupKey]: true }));
    }
  };

  const selectedItems = useMemo(
    () => (preview?.files ?? []).filter((f) => selected.has(f.path)),
    [preview, selected],
  );
  const hasExplicitSensitive = selectedItems.some((f) => f.sensitive);
  const stats = useMemo(
    () =>
      selectedItems.reduce(
        (acc, f) => ({ add: acc.add + f.additions, del: acc.del + f.deletions }),
        { add: 0, del: 0 },
      ),
    [selectedItems],
  );

  // 分批模式当前可提交的批次
  const activeBatches = useMemo(() => {
    if (!preview) return [];
    return preview.groups
      .filter((g) => batchEnabled[g.key])
      .map((g) => {
        const picked = [...(batchSelectedFiles[g.key] ?? new Set(g.safe_paths))];
        const msg = (batchMessages[g.key] ?? g.suggested_message).trim();
        const allowSensitive = picked.some((p) => fileMap.get(p)?.sensitive);
        return { group: g, picked, msg, allowSensitive };
      })
      .filter((b) => b.picked.length > 0);
  }, [preview, batchEnabled, batchSelectedFiles, batchMessages, fileMap]);

  const activeBatchFileCount = useMemo(
    () => activeBatches.reduce((sum, b) => sum + b.picked.length, 0),
    [activeBatches],
  );
  const batchHasEmptyMsg = activeBatches.some((b) => !b.msg);

  const submitSingle = async () => {
    if (!preview || submitting) return;
    const trimmed = message.trim();
    if (!trimmed) {
      toast("请填写提交信息", undefined, "warn");
      return;
    }
    if (selectedItems.length === 0) {
      toast("请至少勾选一个要提交的文件", undefined, "warn");
      return;
    }
    setSubmitting(true);
    setError(null);
    setBatchFailure(null);
    try {
      const res = await api.gitCommitExecute(target, {
        message: trimmed,
        selected_paths: selectedItems.map((f) => f.path),
        generate_changelog: preview.enforced_by_team ? true : genChangelog,
        allow_sensitive: hasExplicitSensitive,
        task_title: taskTitle ?? null,
        ...(preview.co_author
          ? {
              append_co_author: appendCoAuthor,
              co_author_trailer: appendCoAuthor ? preview.co_author.trailer : null,
            }
          : {}),
      });
      setCommittedList((prev) => [...prev, res]);
      setRemainingFiles(res.remaining_files);
      setLastPushInfo(res.push_info);
      setShowDoneView(true);
      toast(
        `已提交 ${res.short_hash}`,
        res.changelog_path
          ? `变更记录已入库并刷新知识库：${res.changelog_path}`
          : res.message,
        "success",
      );
      actions?.refreshGitMarks?.();
      onCommitted?.(res);
    } catch (e) {
      const msg = errText(e);
      setError(msg);
      toastError(e, "提交失败");
    } finally {
      setSubmitting(false);
    }
  };

  const submitBatches = async () => {
    if (!preview || submitting) return;
    if (activeBatches.length === 0) {
      toast("请至少勾选一个包含改动文件的模块批次", undefined, "warn");
      return;
    }
    if (batchHasEmptyMsg) {
      toast("请为每个勾选的模块填写提交信息", undefined, "warn");
      return;
    }
    setSubmitting(true);
    setError(null);
    setBatchFailure(null);
    try {
      const batches: ExecuteCommitReq[] = activeBatches.map((b) => ({
        message: b.msg,
        selected_paths: b.picked,
        generate_changelog: preview.enforced_by_team ? true : genChangelog,
        allow_sensitive: b.allowSensitive,
        task_title: taskTitle ?? null,
        ...(preview.co_author
          ? {
              append_co_author: appendCoAuthor,
              co_author_trailer: appendCoAuthor ? preview.co_author.trailer : null,
            }
          : {}),
      }));
      const res = await api.gitCommitExecuteBatch(target, { batches });
      setCommittedList((prev) => [...prev, ...res.committed]);
      setRemainingFiles(res.remaining_files);
      setLastPushInfo(res.push_info);
      if (res.failed_index != null && res.failed_error) {
        setBatchFailure({
          index: res.failed_index,
          message: res.failed_message ?? "",
          error: res.failed_error,
        });
      }
      setShowDoneView(true);
      actions?.refreshGitMarks?.();
      const last = res.committed[res.committed.length - 1];
      if (last) onCommitted?.(last);
      toast(
        `已完成 ${res.committed.length} 批提交`,
        res.failed_error
          ? `第 ${res.failed_index! + 1} 批失败：${res.failed_error}`
          : res.remaining_files > 0
            ? `工作区还剩 ${res.remaining_files} 个未提交文件`
            : "每批对应变更记录已随提交入库",
        res.failed_error ? "warn" : "success",
      );
    } catch (e) {
      const msg = errText(e);
      setError(msg);
      toastError(e, "分批提交失败");
    } finally {
      setSubmitting(false);
    }
  };

  const continueRemaining = () => {
    setShowDoneView(false);
    setBatchFailure(null);
    setDiffPath(null);
    setPushedMsg(null);
    loadPreview(undefined, true);
  };

  if (showDoneView && committedList.length > 0 && lastPushInfo) {
    const latest = committedList[committedList.length - 1];
    return (
      <>
        <Dialog
          title={
            committedList.length > 1
              ? `已完成 ${committedList.length} 批提交（尚未推送）`
              : "提交完成（尚未推送）"
          }
          wide
          onClose={onClose}
          actions={
            <>
              <button className="btn" onClick={onClose}>
                完成
              </button>
              {remainingFiles > 0 && (
                <button className="btn" onClick={continueRemaining}>
                  <Icon name="branch" size={14} />
                  继续提交剩余 {remainingFiles} 个文件
                </button>
              )}
              <button
                className="btn primary"
                disabled={!lastPushInfo.can_push || !!pushedMsg}
                onClick={() => setPushModal(true)}
              >
                <Icon name="arrowUp" size={14} />
                {pushedMsg ? "已推送" : "推送到远端…"}
              </button>
            </>
          }
        >
          <div className="commit-done">
            <div className="banner ok">
              <Icon name="checkCircle" />
              <div className="banner-t">
                <b>
                  {committedList.length > 1
                    ? `已按模块顺序创建 ${committedList.length} 个本地提交`
                    : `已创建本地提交 ${latest.short_hash}`}
                  {latest.branch ? `（分支 ${latest.branch}）` : ""}
                </b>
                <div className="small muted">
                  {committedList.length > 1
                    ? `最新提交：${latest.short_hash} · ${latest.message}`
                    : latest.message}
                </div>
              </div>
            </div>

            {batchFailure && (
              <div className="banner danger small" role="alert">
                <Icon name="alert" size={14} />
                <span className="banner-t">
                  第 {batchFailure.index + 1} 批（{batchFailure.message || "未命名"}）提交失败：{batchFailure.error}；前 {committedList.length} 批已保留。
                </span>
              </div>
            )}

            <div className="commit-done-list">
              {committedList.map((item, idx) => (
                <div key={item.commit_hash + idx} className="commit-done-meta">
                  <div className="commit-done-row-h">
                    {committedList.length > 1 && <span className="kb-badge l0">第 {idx + 1} 批</span>}
                    <code>{item.short_hash}</code>
                    <b>{item.message}</b>
                    <span className="muted small">（{item.committed_files.length} 个文件）</span>
                  </div>
                  {item.co_author && (
                    <div>
                      <span>Agent 署名</span>
                      <code>{item.co_author}</code>
                    </div>
                  )}
                  {item.cross_module_warning && (
                    <div className="muted small">
                      提示：{item.cross_module_warning}
                    </div>
                  )}
                  {item.excluded_sensitive.length > 0 && (
                    <div>
                      <span>已自动排除敏感文件</span>
                      <b className="bad">{item.excluded_sensitive.join("、")}</b>
                    </div>
                  )}
                  <div>
                    <span>变更记录</span>
                    {item.changelog_path ? (
                      <span className="commit-kb-hit">
                        <code>{item.changelog_path}</code>
                        <span className="kb-badge manual">知识库索引已刷新</span>
                        {preview?.project_id && (
                          <button
                            type="button"
                            className="link small"
                            onClick={() => {
                              onClose();
                              actions.go({
                                kind: "docs",
                                projectId: preview.project_id!,
                                path: item.changelog_path!,
                              });
                            }}
                          >
                            去知识库查看
                          </button>
                        )}
                      </span>
                    ) : (
                      <span className="muted">
                        {item.changelog_skipped_reason ?? "未生成"}
                      </span>
                    )}
                  </div>
                  {item.scaffolded_files.length > 0 && (
                    <div>
                      <span>自动补齐骨架</span>
                      <span>{item.scaffolded_files.join("、")}</span>
                    </div>
                  )}
                </div>
              ))}
            </div>

            {remainingFiles > 0 && (
              <div className="banner info small">
                <Icon name="branch" size={14} />
                <span className="banner-t">
                  工作区还有 <b>{remainingFiles}</b> 个未提交文件，可点击「继续提交剩余文件」继续按模块分批提交。
                </span>
              </div>
            )}

            <div className="commit-push-sep">
              <div className="commit-push-sep-head">
                <Icon name="arrowUp" size={14} />
                <b>下一步（可选）：独立推送到远端</b>
                <span className="kb-badge l0">禁止 force push</span>
              </div>
              {pushedMsg ? (
                <p className="ok small">{pushedMsg}</p>
              ) : (
                <p className="muted small">
                  目标：{lastPushInfo.remote_name}
                  {lastPushInfo.remote_url ? `（${lastPushInfo.remote_url}）` : ""} ·{" "}
                  <code>
                    {lastPushInfo.branch ?? "游离 HEAD"} → {lastPushInfo.remote_name}/
                    {lastPushInfo.remote_branch ?? lastPushInfo.branch ?? "?"}
                  </code>
                  {lastPushInfo.ahead > 0 ? ` · 待推送 ${lastPushInfo.ahead} 个提交` : ""}
                </p>
              )}
              {!lastPushInfo.can_push && lastPushInfo.reason && (
                <p className="bad small">{lastPushInfo.reason}</p>
              )}
            </div>
          </div>
        </Dialog>
        {pushModal && (
          <PushConfirmDialog
            target={target}
            initialInfo={lastPushInfo}
            onClose={() => setPushModal(false)}
            onPushed={(r) => {
              setPushedMsg(r.message);
              onPushed?.(r);
            }}
          />
        )}
      </>
    );
  }

  const canBatchMode = (preview?.groups.length ?? 0) >= 2;

  return (
    <Dialog
      title={`一键提交${preview?.branch ? ` · ${preview.branch}` : ""}`}
      wide
      onClose={onClose}
      actions={
        <>
          <span className="muted small" style={{ marginRight: "auto" }}>
            仅创建本地提交，不自动推送
            {committedList.length > 0 ? ` · 本次已提交 ${committedList.length} 批` : ""}
          </span>
          <button className="btn" disabled={submitting} onClick={onClose}>
            取消
          </button>
          {mode === "batch" && canBatchMode ? (
            <button
              className="btn primary"
              disabled={loading || submitting || activeBatches.length === 0 || batchHasEmptyMsg}
              onClick={submitBatches}
            >
              {submitting ? (
                <>
                  <span className="spin" aria-hidden="true" />
                  分批提交中…
                </>
              ) : (
                <>
                  <Icon name="check" size={14} />
                  按模块分批提交（{activeBatches.length} 批 · {activeBatchFileCount} 个文件）
                </>
              )}
            </button>
          ) : (
            <button
              className="btn primary"
              disabled={loading || submitting || selectedItems.length === 0 || !message.trim()}
              onClick={submitSingle}
            >
              {submitting ? (
                <>
                  <span className="spin" aria-hidden="true" />
                  提交中…
                </>
              ) : (
                <>
                  <Icon name="check" size={14} />
                  一键提交（{selectedItems.length} 个文件）
                </>
              )}
            </button>
          )}
        </>
      }
    >
      {error && (
        <div className="banner danger small" style={{ marginBottom: 10 }}>
          <Icon name="alert" size={14} />
          <span className="banner-t">{error}</span>
        </div>
      )}

      {loading && !preview ? (
        <p className="muted">正在扫描工作区改动与敏感文件…</p>
      ) : preview ? (
        <div className="commit-flow">
          {/* 0. 多模块模式切换条 */}
          {canBatchMode && (
            <div className="commit-mode-bar">
              <div className="commit-mode-tabs" role="tablist" aria-label="提交方式">
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode === "single"}
                  className={"commit-mode-tab" + (mode === "single" ? " on" : "")}
                  onClick={() => setMode("single")}
                >
                  单次提交
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={mode === "batch"}
                  className={"commit-mode-tab" + (mode === "batch" ? " on" : "")}
                  onClick={() => setMode("batch")}
                >
                  按模块分批提交（{preview.groups.length} 组）
                </button>
              </div>
              <span className="muted small">
                {mode === "batch"
                  ? "按目录/模块预分组，每批独立提交并生成对应变更记录"
                  : "已按目录/模块预分组，可按组勾选或切到分批提交"}
              </span>
            </div>
          )}

          {/* 1. 敏感文件醒目提示 */}
          {preview.sensitive_files.length > 0 && (
            <div className="commit-sensitive-alert" role="alert">
              <div className="commit-sensitive-head">
                <Icon name="shield" size={15} />
                <b>
                  检测到 {preview.sensitive_files.length} 个敏感文件（.env / 私钥 / 凭据类），已默认排除
                </b>
              </div>
              <ul>
                {preview.sensitive_files.map((sf) => (
                  <li key={sf.path}>
                    <code>{sf.path}</code>
                    <span>{sf.sensitive_reason}</span>
                  </li>
                ))}
              </ul>
            </div>
          )}

          {/* 2. 单次提交跨模块 / 超阈值非阻断提示（③ 只提示不阻断） */}
          {mode === "single" && preview.selection_split.should_split && preview.selection_split.reason && (
            <div className="banner warn small" role="status">
              <Icon name="alert" size={14} />
              <span className="banner-t">{preview.selection_split.reason}</span>
              {canBatchMode && (
                <button
                  type="button"
                  className="btn small"
                  onClick={() => setMode("batch")}
                >
                  切到按模块分批提交
                </button>
              )}
            </div>
          )}

          {/* 3A. 分批提交视图 */}
          {mode === "batch" && canBatchMode ? (
            <section className="commit-sec">
              <div className="commit-sec-h">
                <b>按目录 / 模块预分组</b>
                <span className="muted small">
                  已勾选 {activeBatches.length}/{preview.groups.length} 批 · 共 {activeBatchFileCount} 个文件
                </span>
                <div className="spacer" />
                <button
                  type="button"
                  className="btn icon ghost mini"
                  title="重新扫描"
                  disabled={loading}
                  onClick={() => loadPreview(undefined, false)}
                >
                  <Icon name="refresh" size={13} />
                </button>
              </div>
              <div className="commit-batch-list">
                {preview.groups.map((g) => {
                  const enabled = !!batchEnabled[g.key];
                  const pickedSet = batchSelectedFiles[g.key] ?? new Set(g.safe_paths);
                  const msgVal = batchMessages[g.key] ?? g.suggested_message;
                  const groupFiles = g.paths
                    .map((p) => fileMap.get(p))
                    .filter((f): f is CommitFileItem => !!f);
                  const willGenCl =
                    (preview.enforced_by_team || genChangelog) && g.changelog_will_generate;
                  return (
                    <div
                      key={g.key}
                      className={"commit-batch-card" + (enabled ? " on" : "")}
                    >
                      <div className="commit-batch-h">
                        <label className="commit-check-label">
                          <input
                            type="checkbox"
                            checked={enabled}
                            disabled={g.paths.length === 0}
                            aria-label={`勾选模块批次 ${g.label}`}
                            onChange={(e) =>
                              setBatchEnabled((prev) => ({
                                ...prev,
                                [g.key]: e.target.checked,
                              }))
                            }
                          />
                          <b>{g.label}</b>
                        </label>
                        <span className="muted small">
                          {pickedSet.size}/{g.file_count} 个文件 ·{" "}
                          <span className="add">+{g.additions}</span>{" "}
                          <span className="del">-{g.deletions}</span>
                        </span>
                        <div className="spacer" />
                        {batchEdited[g.key] && (
                          <button
                            type="button"
                            className="link small"
                            onClick={() => {
                              setBatchEdited((prev) => ({ ...prev, [g.key]: false }));
                              setBatchMessages((prev) => ({
                                ...prev,
                                [g.key]: g.suggested_message,
                              }));
                            }}
                          >
                            恢复自动生成
                          </button>
                        )}
                      </div>

                      <input
                        type="text"
                        className="input commit-batch-msg"
                        disabled={!enabled}
                        aria-label={`${g.label} 提交信息`}
                        value={msgVal}
                        placeholder="feat(scope): 中文摘要"
                        onChange={(e) => {
                          setBatchEdited((prev) => ({ ...prev, [g.key]: true }));
                          setBatchMessages((prev) => ({ ...prev, [g.key]: e.target.value }));
                        }}
                      />

                      <div className="commit-batch-cl muted small">
                        {willGenCl ? (
                          <>
                            变更记录：<b>{g.changelog_end_label}</b> →{" "}
                            <code>{g.changelog_target}</code>
                          </>
                        ) : (
                          <>
                            变更记录：
                            {!preview.enforced_by_team && !genChangelog
                              ? "已关闭"
                              : g.changelog_skip_reason ?? "自动跳过"}
                          </>
                        )}
                      </div>

                      <div className="commit-batch-files">
                        {groupFiles.map((f) => {
                          const checked = pickedSet.has(f.path);
                          const active = diffPath === f.path;
                          const code = f.status === "?" ? "A" : f.status;
                          return (
                            <div
                              key={f.path}
                              className={
                                "commit-file-row" +
                                (f.sensitive ? " is-sensitive" : "") +
                                (active ? " sel" : "")
                              }
                            >
                              <input
                                type="checkbox"
                                checked={checked}
                                disabled={!enabled}
                                aria-label={`在 ${g.label} 中选择 ${f.path}`}
                                onChange={() => toggleBatchFile(g.key, f)}
                              />
                              <span className={"st st-" + code}>{code}</span>
                              <button
                                type="button"
                                className="commit-file-path"
                                title={`${f.path}（点击查看 Diff）`}
                                onClick={() => setDiffPath(active ? null : f.path)}
                              >
                                {f.path}
                              </button>
                              {f.sensitive && (
                                <span
                                  className="kb-badge guard"
                                  title={f.sensitive_reason ?? undefined}
                                >
                                  敏感·{checked ? "已强制勾选" : "已排除"}
                                </span>
                              )}
                              <span className="commit-file-stat">
                                {f.binary ? (
                                  <span className="muted">二进制</span>
                                ) : (
                                  <>
                                    <span className="add">+{f.additions}</span>{" "}
                                    <span className="del">-{f.deletions}</span>
                                  </>
                                )}
                              </span>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  );
                })}
              </div>

              {diffPath && (
                <div className="commit-diff-preview">
                  <div className="commit-diff-h">
                    <code>{diffPath}</code>
                    <button
                      type="button"
                      className="btn icon ghost mini"
                      aria-label="收起差异"
                      onClick={() => setDiffPath(null)}
                    >
                      <Icon name="x" size={12} />
                    </button>
                  </div>
                  {diffLoading ? (
                    <p className="muted small pad">加载差异中…</p>
                  ) : (
                    <DiffView diff={diffText} />
                  )}
                </div>
              )}

              <div className="commit-sec commit-changelog-card">
                <div className="commit-sec-h">
                  <label className="commit-check-label">
                    <input
                      type="checkbox"
                      checked={preview.enforced_by_team ? true : genChangelog}
                      disabled={preview.enforced_by_team}
                      onChange={(e) => setGenChangelog(e.target.checked)}
                    />
                    <b>每批自动生成对应变更记录并随各批提交入库</b>
                  </label>
                  {preview.enforced_by_team && (
                    <span className="kb-badge guard">团队管理员强制</span>
                  )}
                </div>
                <div className="commit-hook-foot muted small">
                  <Icon name="branch" size={12} />
                  <span>双轨 pre-commit 钩子：{preview.hook_status.message}</span>
                </div>
              </div>
            </section>
          ) : (
            <>
              {/* 3B. 单次提交视图：按目录/模块预分组展示文件清单 */}
              <section className="commit-sec">
                <div className="commit-sec-h">
                  <b>改动文件清单（按目录 / 模块分组）</b>
                  <span className="muted small">
                    已选 {selectedItems.length}/{preview.total_files} 个 ·{" "}
                    <span className="add">+{stats.add}</span>{" "}
                    <span className="del">-{stats.del}</span>
                  </span>
                  <div className="spacer" />
                  {preview.files.some((f) => !f.sensitive) && (
                    <button type="button" className="link small" onClick={toggleAllSafe}>
                      {preview.files
                        .filter((f) => !f.sensitive)
                        .every((f) => selected.has(f.path))
                        ? "取消全选"
                        : "全选安全文件"}
                    </button>
                  )}
                  <button
                    type="button"
                    className="btn icon ghost mini"
                    title="重新扫描"
                    disabled={loading}
                    onClick={() => loadPreview()}
                  >
                    <Icon name="refresh" size={13} />
                  </button>
                </div>

                {preview.files.length === 0 ? (
                  <p className="muted small">当前工作区干净，没有未提交改动。</p>
                ) : (
                  <div className="commit-files">
                    {preview.groups.map((g) => {
                      const groupFiles = g.paths
                        .map((p) => fileMap.get(p))
                        .filter((f): f is CommitFileItem => !!f);
                      const checkedInGroup = groupFiles.filter((f) => selected.has(f.path)).length;
                      const allSafeChecked =
                        g.safe_paths.length > 0 && g.safe_paths.every((p) => selected.has(p));
                      return (
                        <div key={g.key} className="commit-group">
                          <div className="commit-group-h">
                            <label className="commit-check-label">
                              <input
                                type="checkbox"
                                checked={allSafeChecked}
                                disabled={g.safe_paths.length === 0}
                                aria-label={`选择分组 ${g.label}`}
                                onChange={() => toggleGroupInSingleMode(g)}
                              />
                              <b>{g.label}</b>
                            </label>
                            <span className="muted small">
                              {checkedInGroup}/{g.file_count}
                            </span>
                            <div className="spacer" />
                            {preview.groups.length >= 2 && g.safe_paths.length > 0 && (
                              <button
                                type="button"
                                className="link small"
                                onClick={() => selectOnlyGroup(g)}
                              >
                                仅选此组
                              </button>
                            )}
                          </div>
                          {groupFiles.map((f) => {
                            const checked = selected.has(f.path);
                            const active = diffPath === f.path;
                            const code = f.status === "?" ? "A" : f.status;
                            return (
                              <div
                                key={f.path}
                                className={
                                  "commit-file-row" +
                                  (f.sensitive ? " is-sensitive" : "") +
                                  (active ? " sel" : "")
                                }
                              >
                                <input
                                  type="checkbox"
                                  checked={checked}
                                  aria-label={`选择 ${f.path}`}
                                  onChange={() => toggleFile(f)}
                                />
                                <span className={"st st-" + code}>{code}</span>
                                <button
                                  type="button"
                                  className="commit-file-path"
                                  title={`${f.path}（点击查看 Diff）`}
                                  onClick={() => setDiffPath(active ? null : f.path)}
                                >
                                  {f.path}
                                </button>
                                {f.sensitive && (
                                  <span
                                    className="kb-badge guard"
                                    title={f.sensitive_reason ?? undefined}
                                  >
                                    敏感·{checked ? "已强制勾选" : "已排除"}
                                  </span>
                                )}
                                {f.end_name && <span className="hist-end-tag">{f.end_name}</span>}
                                <span className="commit-file-stat">
                                  {f.binary ? (
                                    <span className="muted">二进制</span>
                                  ) : (
                                    <>
                                      <span className="add">+{f.additions}</span>{" "}
                                      <span className="del">-{f.deletions}</span>
                                    </>
                                  )}
                                </span>
                              </div>
                            );
                          })}
                        </div>
                      );
                    })}
                  </div>
                )}

                {diffPath && (
                  <div className="commit-diff-preview">
                    <div className="commit-diff-h">
                      <code>{diffPath}</code>
                      <button
                        type="button"
                        className="btn icon ghost mini"
                        aria-label="收起差异"
                        onClick={() => setDiffPath(null)}
                      >
                        <Icon name="x" size={12} />
                      </button>
                    </div>
                    {diffLoading ? (
                      <p className="muted small pad">加载差异中…</p>
                    ) : (
                      <DiffView diff={diffText} />
                    )}
                  </div>
                )}
              </section>

              {/* 4. 自动生成 Conventional Commit 信息（允许人工修改） */}
              <section className="commit-sec">
                <div className="commit-sec-h">
                  <b>提交信息（Conventional Commits）</b>
                  {preview.inferred_scopes.length > 0 && (
                    <span className="kb-badge l0">
                      scope: {preview.inferred_scopes.join(",")}
                    </span>
                  )}
                  <div className="spacer" />
                  {userEditedMsg && (
                    <button
                      type="button"
                      className="link small"
                      onClick={() => {
                        setUserEditedMsg(false);
                        setMessage(preview.suggested_message);
                      }}
                    >
                      恢复自动生成
                    </button>
                  )}
                </div>
                <textarea
                  className="input commit-msg-input"
                  rows={3}
                  value={message}
                  placeholder="feat(scope): 中文摘要"
                  onChange={(e) => {
                    setUserEditedMsg(true);
                    setMessage(e.target.value);
                  }}
                />
              </section>

              {/* 5. 变更记录落盘预览 */}
              <section className="commit-sec commit-changelog-card">
                <div className="commit-sec-h">
                  <label className="commit-check-label">
                    <input
                      type="checkbox"
                      checked={preview.enforced_by_team ? true : genChangelog}
                      disabled={preview.enforced_by_team || !preview.changelog.will_generate}
                      onChange={(e) => setGenChangelog(e.target.checked)}
                    />
                    <b>自动生成变更记录并随同一次提交入库</b>
                  </label>
                  {preview.enforced_by_team && (
                    <span className="kb-badge guard">团队管理员强制</span>
                  )}
                  {preview.changelog.will_scaffold_kb && (
                    <span className="kb-badge warn">自动创建 .ai/ 与 docs/ 骨架</span>
                  )}
                  <div className="spacer" />
                  {preview.changelog.will_generate && preview.changelog.preview_entry && (
                    <button
                      type="button"
                      className="link small"
                      onClick={() => setShowChangelogPreview((v) => !v)}
                    >
                      {showChangelogPreview ? "收起预览" : "预览记录"}
                    </button>
                  )}
                </div>
                {preview.changelog.will_generate ? (
                  <div className="muted small">
                    归档端：<b>{preview.changelog.end_label}</b> · 落盘路径：
                    <code>{preview.changelog.target_path}</code>（提交后自动刷新知识库索引）
                  </div>
                ) : (
                  <div className="muted small">
                    自动跳过：{preview.changelog.skip_reason ?? "当前改动无需写入变更记录"}
                  </div>
                )}
                {showChangelogPreview && preview.changelog.preview_entry && (
                  <pre className="out commit-cl-pre">{preview.changelog.preview_entry}</pre>
                )}
                <div className="commit-hook-foot muted small">
                  <Icon name="branch" size={12} />
                  <span>双轨 pre-commit 钩子：{preview.hook_status.message}</span>
                </div>
              </section>
            </>
          )}

          {preview.co_author && (
            <div className="commit-coauthor-box">
              <label className="commit-check-label">
                <input
                  type="checkbox"
                  checked={appendCoAuthor}
                  aria-label="自动追加当前执行 Agent 署名"
                  onChange={(e) => setAppendCoAuthor(e.target.checked)}
                />
                <span>自动追加当前执行 Agent 署名</span>
              </label>
              <code className="commit-coauthor-trailer">{preview.co_author.trailer}</code>
            </div>
          )}
        </div>
      ) : null}
    </Dialog>
  );
}
