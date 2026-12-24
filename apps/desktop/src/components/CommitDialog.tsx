import { useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  errText,
  type CommitFileItem,
  type CommitPreview,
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
        <p className="muted">正在读取远端与分支信息…</p>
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

/** 一键提交弹窗（提交与推送严格分离）：
 * - 提交前：文件清单、diff 统计、单文件 diff 审阅、敏感文件默认排除与醒目告警、自动生成 Conventional Commit（可改）、自动生成变更记录预览；
 * - 提交后：展示提交哈希、落盘记录与知识库刷新状态，并提供独立的「推送…」按钮。
 */
export function CommitDialog({
  target,
  taskTitle,
  onClose,
  onCommitted,
  onPushed,
}: {
  target: string;
  taskTitle?: string | null;
  onClose: () => void;
  onCommitted?: (res: ExecuteCommitResult) => void;
  onPushed?: (res: OpResult) => void;
}) {
  const [preview, setPreview] = useState<CommitPreview | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [selected, setSelected] = useState<Set<string>>(new Set());
  const [message, setMessage] = useState("");
  const [userEditedMsg, setUserEditedMsg] = useState(false);
  const [genChangelog, setGenChangelog] = useState(true);
  const [showChangelogPreview, setShowChangelogPreview] = useState(false);
  const [diffPath, setDiffPath] = useState<string | null>(null);
  const [diffText, setDiffText] = useState<string>("");
  const [diffLoading, setDiffLoading] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [result, setResult] = useState<ExecuteCommitResult | null>(null);
  const [pushModal, setPushModal] = useState(false);
  const [pushedMsg, setPushedMsg] = useState<string | null>(null);
  const seq = useRef(0);

  const loadPreview = async (selectedOverride?: string[]) => {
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
      }
      if (!userEditedMsg) {
        setMessage(p.suggested_message);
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
    loadPreview();
  }, [target, taskTitle]);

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

  const toggleFile = async (f: CommitFileItem) => {
    if (f.sensitive && !selected.has(f.path)) {
      const ok = await confirmDialog(
        "确认包含敏感文件？",
        <p>
          <code>{f.path}</code> 被识别为敏感文件（{f.sensitive_reason ?? "疑似密钥/凭据"}）。强烈建议保持排除，避免将密钥或环境变量提交到 Git 历史。
        </p>,
        { danger: true, okText: "仍然勾选" },
      );
      if (!ok) return;
    }
    const next = new Set(selected);
    if (next.has(f.path)) next.delete(f.path);
    else next.add(f.path);
    setSelected(next);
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

  const submit = async () => {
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
    try {
      const res = await api.gitCommitExecute(target, {
        message: trimmed,
        selected_paths: selectedItems.map((f) => f.path),
        generate_changelog: preview.enforced_by_team ? true : genChangelog,
        allow_sensitive: hasExplicitSensitive,
        task_title: taskTitle ?? null,
      });
      setResult(res);
      toast(
        `已提交 ${res.short_hash}`,
        res.changelog_path
          ? `变更记录已入库并刷新知识库：${res.changelog_path}`
          : res.message,
        "success",
      );
      onCommitted?.(res);
    } catch (e) {
      const msg = errText(e);
      setError(msg);
      toastError(e, "提交失败");
    } finally {
      setSubmitting(false);
    }
  };

  if (result) {
    return (
      <>
        <Dialog
          title="提交完成（尚未推送）"
          wide
          onClose={onClose}
          actions={
            <>
              <button className="btn" onClick={onClose}>
                完成
              </button>
              <button
                className="btn primary"
                disabled={!result.push_info.can_push || !!pushedMsg}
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
                  已创建本地提交 <code>{result.short_hash}</code>
                  {result.branch ? `（分支 ${result.branch}）` : ""}
                </b>
                <div className="small muted">{result.message}</div>
              </div>
            </div>

            <div className="commit-done-meta">
              <div>
                <span>本次入库文件</span>
                <b>{result.committed_files.length} 个</b>
              </div>
              {result.excluded_sensitive.length > 0 && (
                <div>
                  <span>已自动排除敏感文件</span>
                  <b className="bad">{result.excluded_sensitive.join("、")}</b>
                </div>
              )}
              <div>
                <span>变更记录</span>
                {result.changelog_path ? (
                  <span className="commit-kb-hit">
                    <code>{result.changelog_path}</code>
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
                            path: result.changelog_path!,
                          });
                        }}
                      >
                        去知识库查看
                      </button>
                    )}
                  </span>
                ) : (
                  <span className="muted">
                    {result.changelog_skipped_reason ?? "未生成"}
                  </span>
                )}
              </div>
              {result.scaffolded_files.length > 0 && (
                <div>
                  <span>自动补齐骨架</span>
                  <span>{result.scaffolded_files.join("、")}</span>
                </div>
              )}
            </div>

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
                  目标：{result.push_info.remote_name}
                  {result.push_info.remote_url ? `（${result.push_info.remote_url}）` : ""} ·{" "}
                  <code>
                    {result.push_info.branch ?? "游离 HEAD"} → {result.push_info.remote_name}/
                    {result.push_info.remote_branch ?? result.push_info.branch ?? "?"}
                  </code>
                  {result.push_info.ahead > 0 ? ` · 待推送 ${result.push_info.ahead} 个提交` : ""}
                </p>
              )}
              {!result.push_info.can_push && result.push_info.reason && (
                <p className="bad small">{result.push_info.reason}</p>
              )}
            </div>
          </div>
        </Dialog>
        {pushModal && (
          <PushConfirmDialog
            target={target}
            initialInfo={result.push_info}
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

  return (
    <Dialog
      title={`一键提交${preview?.branch ? ` · ${preview.branch}` : ""}`}
      wide
      onClose={onClose}
      actions={
        <>
          <span className="muted small" style={{ marginRight: "auto" }}>
            仅创建本地提交，不自动推送
          </span>
          <button className="btn" disabled={submitting} onClick={onClose}>
            取消
          </button>
          <button
            className="btn primary"
            disabled={loading || submitting || selectedItems.length === 0 || !message.trim()}
            onClick={submit}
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

          {/* 2. 改动文件清单与 diff 统计 */}
          <section className="commit-sec">
            <div className="commit-sec-h">
              <b>改动文件清单</b>
              <span className="muted small">
                已选 {selectedItems.length}/{preview.total_files} 个 ·{" "}
                <span className="add">+{stats.add}</span>{" "}
                <span className="del">-{stats.del}</span>
              </span>
              <div className="spacer" />
              {preview.files.some((f) => !f.sensitive) && (
                <button type="button" className="link small" onClick={toggleAllSafe}>
                  {preview.files.filter((f) => !f.sensitive).every((f) => selected.has(f.path))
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
                {preview.files.map((f) => {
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
                        <span className="kb-badge guard" title={f.sensitive_reason ?? undefined}>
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

          {/* 3. 自动生成 Conventional Commit 信息（允许人工修改） */}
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

          {/* 4. 变更记录落盘预览 */}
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
        </div>
      ) : null}
    </Dialog>
  );
}
