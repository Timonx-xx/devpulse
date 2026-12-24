import { useState } from "react";
import { timeAgo, type CapsuleContext, type ProjectView } from "../api";
import { toast } from "../store";
import { DiffView } from "./DiffView";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";

const TASK_STATUS_LABEL: Record<string, string> = { active: "进行中", attention: "待处理", stopped: "已停止", done: "已完成" };
const WORKSPACE_LABEL: Record<string, string> = { worktree: "隔离工作区", in_place: "直接改项目目录", scratch_dir: "临时目录", empty_dir: "空工作区（免仓库）" };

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

/** 胶囊列表卡片中的精简结构化标签条。 */
export function CapsuleMetaPills({ context, projectRemote }: { context?: CapsuleContext | null; projectRemote?: string | null }) {
  const projName = context?.project?.name || (projectRemote ? repoLabel(projectRemote).split("/").slice(-1)[0] : "");
  const branch = context?.git?.branch;
  const head = shortHash(context?.git?.head_commit);
  const diff = context?.diff;
  const task = context?.task;
  const commits = context?.git?.recent_commits?.length ?? 0;

  if (!projName && !branch && !diff && !task) return null;

  return (
    <div className="cap-pills">
      {projName && <span className="cap-pill"><Icon name="folder" size={12} />{projName}</span>}
      {branch && (
        <span className="cap-pill mono">
          <Icon name="branch" size={12} />
          {branch}
          {head && <span className="cap-sha">@{head}</span>}
        </span>
      )}
      {!branch && head && <span className="cap-pill mono">@{head}</span>}
      {context?.git?.dirty && <span className="cap-pill warn">含未提交改动</span>}
      {diff && diff.total_files > 0 && (
        <span className="cap-pill mono">
          <Icon name="diff" size={12} />
          {diff.total_files} 文件
          <span className="add">+{diff.additions}</span>
          <span className="del">-{diff.deletions}</span>
        </span>
      )}
      {commits > 0 && <span className="cap-pill">{commits} 条最近提交</span>}
      {task && (task.turns ?? 0) > 0 && <span className="cap-pill"><Icon name="spark" size={12} />{task.turns} 轮上下文</span>}
    </div>
  );
}

/** 胶囊详情与发送预览共用的结构化现场卡片。 */
export function CapsuleContextCard({
  context,
  projectRemote,
  localProject,
  onBindProject,
  compact = false,
}: {
  context?: CapsuleContext | null;
  projectRemote?: string | null;
  localProject?: ProjectView | null;
  onBindProject?: () => void;
  compact?: boolean;
}) {
  const [showAllCommits, setShowAllCommits] = useState(false);
  const [showAllFiles, setShowAllFiles] = useState(false);
  const [showDiff, setShowDiff] = useState(!compact && (context?.diff?.summary?.length ?? 0) > 0 && (context?.diff?.summary?.length ?? 0) <= 2200);

  const remote = context?.project?.remote_url ?? projectRemote ?? null;
  const git = context?.git ?? null;
  const diff = context?.diff ?? null;
  const task = context?.task ?? null;
  const hasAny = !!(context?.project || remote || git || diff || task);

  if (!hasAny) return null;

  const commits = git?.recent_commits ?? [];
  const visibleCommits = showAllCommits ? commits : commits.slice(0, compact ? 3 : 4);
  const files = diff?.files ?? [];
  const visibleFiles = showAllFiles ? files : files.slice(0, compact ? 6 : 12);
  const diffSummary = diff?.summary ?? "";

  return (
    <div className={"cap-ctx" + (compact ? " compact" : "")}>
      {/* 项目与仓库 + Git 定位 */}
      {(context?.project || remote || git) && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="folder" size={14} />
            <b>项目与分支现场</b>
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
                  <button type="button" className="cap-code-btn" title="点击复制分支名" onClick={() => copyText("分支名", git.branch!)}>
                    <Icon name="branch" size={12} /><code>{git.branch}</code>
                  </button>
                  {git.head_commit && (
                    <button type="button" className="cap-code-btn" title="点击复制提交哈希" onClick={() => copyText("提交哈希", git.head_commit!)}>
                      <code>HEAD {shortHash(git.head_commit)}</code>
                    </button>
                  )}
                  {git.base_commit && git.base_commit !== git.head_commit && (
                    <span className="muted small mono">基线 {shortHash(git.base_commit)}</span>
                  )}
                </div>
              </div>
            )}
            {git && (
              <div className="cap-kv">
                <span>工作区</span>
                <div className="small">
                  {git.dirty ? (
                    <span className="cap-dirty-note">
                      含未提交改动（暂存 {git.staged ?? 0} · 未暂存 {git.unstaged ?? 0} · 未跟踪 {git.untracked ?? 0}）
                    </span>
                  ) : (
                    <span className="muted">工作区干净</span>
                  )}
                </div>
              </div>
            )}
          </div>
        </div>
      )}

      {/* 最近提交 */}
      {commits.length > 0 && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="clock" size={14} />
            <b>最近提交</b>
            <span className="muted small">{commits.length} 条</span>
            <div className="spacer" />
            {commits.length > visibleCommits.length && (
              <button type="button" className="link small" onClick={() => setShowAllCommits(true)}>展开全部</button>
            )}
            {showAllCommits && commits.length > 4 && (
              <button type="button" className="link small" onClick={() => setShowAllCommits(false)}>收起</button>
            )}
          </div>
          <div className="cap-commits">
            {visibleCommits.map((cm) => (
              <div key={cm.hash} className="cap-commit">
                <button type="button" className="cap-sha-btn" title={cm.hash} onClick={() => copyText("提交哈希", cm.hash)}>
                  {cm.short || shortHash(cm.hash)}
                </button>
                <span className="cap-commit-s" title={cm.subject}>{cm.subject}</span>
                <span className="muted small cap-commit-m">{cm.author}{cm.committed_at ? ` · ${timeAgo(cm.committed_at)}` : ""}</span>
              </div>
            ))}
          </div>
        </div>
      )}

      {/* 改动文件清单与 Diff 摘要 */}
      {diff && (diff.total_files > 0 || (diff.skipped_sensitive?.length ?? 0) > 0) && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="diff" size={14} />
            <b>改动文件与 Diff 摘要</b>
            <span className="muted small mono">
              {diff.total_files} 个文件 <span className="add">+{diff.additions}</span> <span className="del">-{diff.deletions}</span>
            </span>
            {diff.truncated && <span className="cap-tag">已限长截断</span>}
            <div className="spacer" />
            {diffSummary && (
              <button type="button" className="btn small" onClick={() => setShowDiff((v) => !v)}>
                {showDiff ? "收起 Diff 摘要" : "展开 Diff 摘要"}
              </button>
            )}
          </div>
          {(diff.skipped_sensitive?.length ?? 0) > 0 && (
            <div className="cap-warn-line">
              <Icon name="shield" size={13} />
              已自动跳过敏感文件内容：{diff.skipped_sensitive!.join("、")}
            </div>
          )}
          {visibleFiles.length > 0 && (
            <div className="cap-files">
              {visibleFiles.map((f) => {
                const st = f.status === "?" ? "A" : f.status;
                return (
                  <div key={f.path} className="cap-file">
                    <span className={"st st-" + st}>{st}</span>
                    <code className="cap-file-p" title={f.path}>{f.path}</code>
                    {f.binary ? (
                      <span className="muted small">二进制</span>
                    ) : (
                      <span className="mono small"><span className="add">+{f.additions}</span> <span className="del">-{f.deletions}</span></span>
                    )}
                  </div>
                );
              })}
              {(files.length > visibleFiles.length || (diff.omitted_files ?? 0) > 0) && (
                <div className="cap-files-more">
                  {files.length > visibleFiles.length ? (
                    <button type="button" className="link small" onClick={() => setShowAllFiles(true)}>
                      显示全部 {files.length} 个已采集文件
                    </button>
                  ) : null}
                  {(diff.omitted_files ?? 0) > 0 && <span className="muted small">另有 {diff.omitted_files} 个文件未列入摘要</span>}
                </div>
              )}
            </div>
          )}
          {showDiff && diffSummary && (
            <div className="cap-diff-wrap">
              <DiffView diff={diffSummary} />
            </div>
          )}
        </div>
      )}

      {/* 任务上下文 */}
      {task && (
        <div className="cap-sec">
          <div className="cap-sec-h">
            <Icon name="spark" size={14} />
            <b>任务上下文</b>
            {task.status && <span className="cap-tag">{TASK_STATUS_LABEL[task.status] ?? task.status}</span>}
            {task.workspace_mode && <span className="muted small">{WORKSPACE_LABEL[task.workspace_mode] ?? task.workspace_mode}</span>}
            {(task.turns ?? 0) > 0 && <span className="muted small">· {task.turns} 轮</span>}
          </div>
          <div className="cap-task-body">
            {task.goal && (
              <div className="cap-block">
                <div className="cap-block-l">原任务目标</div>
                <div className="cap-block-v">{task.goal}</div>
              </div>
            )}
            {task.last_prompt && (
              <div className="cap-block">
                <div className="cap-block-l">最近补充指令</div>
                <div className="cap-block-v">{task.last_prompt}</div>
              </div>
            )}
            {task.last_summary && (
              <div className="cap-block">
                <div className="cap-block-l">最近进展摘要</div>
                <div className="cap-block-md"><Markdown text={task.last_summary} /></div>
              </div>
            )}
            {(task.plan?.length ?? 0) > 0 && (
              <div className="cap-block">
                <div className="cap-block-l">待办计划</div>
                <div className="todo cap-plan">
                  {task.plan!.map((s, idx) => (
                    <div key={idx} className={"todo-i " + s.status}>
                      <span className="todo-mark">
                        <Icon name={s.status === "completed" ? "checkCircle" : s.status === "inProgress" ? "clock" : "circle"} size={13} />
                      </span>
                      <span>{s.step}</span>
                    </div>
                  ))}
                </div>
              </div>
            )}
            {task.failure && (
              <div className="err-card">
                <Icon name="alert" />
                <span>上次中断/失败：{task.failure}</span>
              </div>
            )}
          </div>
        </div>
      )}
    </div>
  );
}
