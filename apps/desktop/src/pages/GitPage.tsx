import { useEffect, useMemo, useState } from "react";
import { api, timeAgo, type BranchInfo, type CommitInfo, type GitOverview, type HookFinding, errText } from "../api";
import { toast, toastError, useStore } from "../store";
import { confirmDialog, promptDialog } from "../components/Modals";
import { Dialog } from "../components/Dialog";
import { DiffView } from "../components/DiffView";
import { addProjectFlow } from "./NewTaskPage";

const COLORS = ["#4a66ff", "#17924f", "#d0700a", "#b04ad6", "#d7333f", "#0e9bb0", "#8a6d3b"];
const LANE_W = 14;
const ROW_H = 30;

interface GraphRow { lane: number; before: (string | null)[]; after: (string | null)[]; parentLanes: number[] }

/** 计算提交图车道（拓扑序输入）。 */
function computeGraph(commits: CommitInfo[]): { rows: GraphRow[]; width: number } {
  let lanes: (string | null)[] = [];
  const rows: GraphRow[] = [];
  let max = 1;
  for (const c of commits) {
    const before = lanes.slice();
    let lane = lanes.indexOf(c.hash);
    if (lane < 0) {
      lane = lanes.indexOf(null);
      if (lane < 0) lane = lanes.length;
      lanes[lane] = c.hash;
    }
    // 其他等待同一提交的车道在此汇合
    lanes = lanes.map((h, i) => (h === c.hash && i !== lane ? null : h));
    const parentLanes: number[] = [];
    c.parents.forEach((p, idx) => {
      if (idx === 0) {
        lanes[lane] = p;
        parentLanes.push(lane);
      } else {
        let l = lanes.indexOf(p);
        if (l < 0) {
          l = lanes.indexOf(null);
          if (l < 0) l = lanes.length;
          lanes[l] = p;
        }
        parentLanes.push(l);
      }
    });
    if (c.parents.length === 0) lanes[lane] = null;
    while (lanes.length && lanes[lanes.length - 1] === null) lanes.pop();
    max = Math.max(max, before.length, lanes.length, lane + 1);
    rows.push({ lane, before, after: lanes.slice(), parentLanes });
  }
  return { rows, width: Math.min(max, 12) * LANE_W + 8 };
}

function GraphCell({ row, width }: { row: GraphRow; width: number }) {
  const x = (i: number) => 4 + i * LANE_W + LANE_W / 2;
  const mid = ROW_H / 2;
  return (
    <svg width={width} height={ROW_H} className="graph">
      {row.before.map((h, i) => h && <line key={"b" + i} x1={x(i)} y1={0} x2={x(i)} y2={mid} stroke={COLORS[i % COLORS.length]} strokeWidth={2} />)}
      {row.after.map((h, i) =>
        h && !row.parentLanes.includes(i) ? <line key={"a" + i} x1={x(i)} y1={mid} x2={x(i)} y2={ROW_H} stroke={COLORS[i % COLORS.length]} strokeWidth={2} /> : null,
      )}
      {row.parentLanes.map((l, i) => (
        <path key={"p" + i} d={`M${x(row.lane)} ${mid} C ${x(row.lane)} ${ROW_H}, ${x(l)} ${mid}, ${x(l)} ${ROW_H}`} stroke={COLORS[l % COLORS.length]} strokeWidth={2} fill="none" />
      ))}
      <circle cx={x(row.lane)} cy={mid} r={4.5} fill={COLORS[row.lane % COLORS.length]} stroke="var(--win)" strokeWidth={1.5} />
    </svg>
  );
}

export function GitPage({ initialProject }: { initialProject?: string }) {
  const projects = useStore((s) => s.projects);
  const [pid, setPid] = useState(initialProject ?? localStorage.getItem("dp.gitProject") ?? "");
  const [ov, setOv] = useState<GitOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [rev, setRev] = useState<string>("");
  const [lastUndo, setLastUndo] = useState<{ ref: string; label: string; target: string; restore: boolean } | null>(null);
  const [showCommit, setShowCommit] = useState<CommitInfo | null>(null);
  const [showRemote, setShowRemote] = useState(false);

  useEffect(() => {
    if (projects.length && !projects.some((p) => p.id === pid)) setPid(projects[0].id);
  }, [projects, pid]);
  const target = `project:${pid}`;
  const load = async () => {
    if (!pid) return;
    try {
      setOv(await api.gitOverview(target, rev || null, 400));
      setError(null);
    } catch (e) {
      setOv(null);
      setError(errText(e));
    }
  };
  useEffect(() => {
    localStorage.setItem("dp.gitProject", pid);
    load();
  }, [pid, rev]);

  const run = async (label: string, op: Record<string, unknown>) => {
    setBusy(true);
    try {
      let r = await api.gitOp(target, op);
      if (op.op === "delete_branch" && r.needs_force) {
        if (!await confirmDialog(`强制删除分支 ${op.branch}？`, <p>{r.message}</p>, { danger: true, okText: "强制删除" })) return;
        r = await api.gitOp(target, { ...op, force: true });
      }
      if (op.op === "undo" && r.ok) setLastUndo(null);
      if (r.undo_ref) setLastUndo({ ref: r.undo_ref, label, target, restore: op.op === "delete_branch" });
      if (r.ok) toast(label, r.message, "success");
      else toast(`${label}：需要处理`, `${r.message}${r.conflicts.length ? "：" + r.conflicts.join(", ") : ""}`, "warn");
    } catch (e) {
      toastError(e, `${label}失败`);
    } finally {
      setBusy(false);
      load();
    }
  };

  const merge = async (b: BranchInfo) => {
    const cur = ov?.status.branch ?? "当前分支";
    let findings: HookFinding[] = [];
    try {
      findings = await api.gitPreMergeCheck(target, b.name);
    } catch (e) {
      toastError(e, "合并前检查失败");
      return;
    }
    const blocked = findings.some((f) => f.level === "block");
    const ok = await confirmDialog(
      `合并 ${b.name} → ${cur}`,
      <div>
        <p>执行 <code>git merge --no-ff {b.name}</code>。合并前自动创建撤销点，完成后可一键撤销。</p>
        {findings.length > 0 ? (
          <ul className="findings">{findings.map((f, i) => <li key={i} className={f.level}>{f.level === "block" ? "⛔" : "⚠"} {f.message}</li>)}</ul>
        ) : (
          <p className="ok">✓ 合并前钩子检查通过</p>
        )}
      </div>,
      { okText: blocked ? "仍然合并" : "合并", danger: blocked },
    );
    if (ok) run(`合并 ${b.name}`, { op: "merge", branch: b.name });
  };

  const graph = useMemo(() => computeGraph(ov?.commits ?? []), [ov]);
  const st = ov?.status;
  const local = ov?.branches.filter((b) => !b.remote) ?? [];
  const remote = ov?.branches.filter((b) => b.remote) ?? [];

  return (
    <div className="page gitpage">
      <div className="ctool" data-tauri-drag-region>
        <div className="ctool-title">代码与分支</div>
        <select value={pid} onChange={(e) => setPid(e.target.value)}>
          {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
        <div className="spacer" data-tauri-drag-region />
        <button className="btn small" disabled={busy || !ov} onClick={() => run("获取远程", { op: "fetch" })}>获取</button>
        <button className="btn small" disabled={busy || !ov} onClick={() => run("拉取", { op: "pull" })}>拉取</button>
        <button
          className="btn small"
          disabled={busy || !ov}
          onClick={async () => {
            if (await confirmDialog("推送到远程", <p>将当前分支 <code>{st?.branch}</code> 推送到 origin（git push -u）。</p>, { okText: "推送" })) run("推送", { op: "push" });
          }}
        >
          推送
        </button>
        <button className="btn small" onClick={load}>刷新</button>
      </div>
      {projects.length === 0 ? (
        <div className="center">
          <p className="muted">还没有绑定仓库</p>
          <button className="btn primary" onClick={async () => { const id = await addProjectFlow(); if (id) setPid(id); }}>添加项目…</button>
        </div>
      ) : error ? (
        <div className="pad muted">{error}</div>
      ) : !ov ? (
        <div className="center muted">加载中…</div>
      ) : (
        <div className="git-body">
          <div className="git-side">
            <div className="git-status">
              <div><b>{st?.branch ?? "（游离 HEAD）"}</b></div>
              <div className="muted small">
                {st?.upstream ? `${st.upstream} · ↑${st.ahead} ↓${st.behind}` : "无上游分支"}
              </div>
              <div className="muted small">
                暂存 {st?.staged} · 未暂存 {st?.unstaged} · 未跟踪 {st?.untracked}
              </div>
              {st?.merging && (
                <div className="banner warn small">
                  合并进行中{st.conflicted.length ? `，冲突：${st.conflicted.join(", ")}` : ""}
                  <button className="btn small" onClick={() => run("中止合并", { op: "merge_abort" })}>中止合并</button>
                </div>
              )}
              {(st?.staged ?? 0) + (st?.unstaged ?? 0) + (st?.untracked ?? 0) > 0 && !st?.merging && (
                <button
                  className="btn small"
                  onClick={async () => {
                    const m = await promptDialog("提交全部改动", "", { body: <p className="muted">git add -A 后提交到 {st?.branch}。格式：feat(scope): 中文摘要</p> });
                    if (m) run("提交", { op: "commit", message: m });
                  }}
                >
                  提交全部改动…
                </button>
              )}
              {st?.merging && (st?.conflicted.length ?? 0) === 0 && (
                <button className="btn small primary" onClick={async () => { const m = await promptDialog("完成合并提交", "Merge"); if (m) run("完成合并", { op: "commit", message: m }); }}>完成合并提交</button>
              )}
            </div>
            {lastUndo?.target === target && (
              <div className="banner info small">
                {lastUndo.label} 可撤销
                <button
                  className="btn small"
                  onClick={async () => {
                    const confirmed = lastUndo.restore
                      ? await confirmDialog("恢复分支", <p>将按删除时的提交重建分支，当前分支与工作区保持不变。</p>, { okText: "恢复" })
                      : await confirmDialog("撤销操作", <p>将执行 <code>git reset --hard</code> 回到“{lastUndo.label}”之前的状态，期间的工作区改动会丢失。</p>, { danger: true, okText: "撤销" });
                    if (confirmed) {
                      await run("撤销", { op: "undo", undo_ref: lastUndo.ref });
                    }
                  }}
                >
                  撤销
                </button>
                <button className="link small" onClick={() => setLastUndo(null)}>忽略</button>
              </div>
            )}
            <div className="sec-h">
              本地分支 <span className="sec-n">{local.length}</span>
              <div className="spacer" />
              <button
                className="link small"
                onClick={async () => {
                  const n = await promptDialog("新建分支（基于当前 HEAD）", "feat/");
                  if (n) run("新建分支", { op: "create_branch", name: n });
                }}
              >
                ＋新建
              </button>
            </div>
            {local.map((b) => <BranchRow key={b.name} b={b} busy={busy} onView={() => setRev(b.name)} onCheckout={() => run(`切换到 ${b.name}`, { op: "checkout", branch: b.name })} onMerge={() => merge(b)} onDelete={async () => {
              if (await confirmDialog(`删除分支 ${b.name}`, <p>删除前会记录撤销点，可恢复。未合并的分支需强制删除。</p>, { danger: true, okText: "删除" })) run(`删除 ${b.name}`, { op: "delete_branch", branch: b.name, force: false });
            }} />)}
            <div className="sec-h clickable" onClick={() => setShowRemote(!showRemote)}>
              远程分支 <span className="sec-n">{remote.length}</span> <span className="chev">{showRemote ? "▾" : "▸"}</span>
            </div>
            {showRemote && remote.map((b) => <BranchRow key={b.name} b={b} busy={busy} onView={() => setRev(b.name)} onCheckout={() => run(`检出 ${b.name}`, { op: "checkout", branch: b.name })} onMerge={() => merge(b)} />)}
          </div>
          <div className="git-log">
            <div className="git-log-h">
              <span>{rev ? <>提交：<code>{rev}</code> <button className="link small" onClick={() => setRev("")}>显示全部分支</button></> : "全部分支提交"}</span>
              <span className="muted small">{ov.commits.length} 条</span>
            </div>
            <div className="git-rows">
              {ov.commits.map((c, i) => (
                <div key={c.hash} className="git-row" onClick={() => setShowCommit(c)}>
                  <GraphCell row={graph.rows[i]} width={graph.width} />
                  <div className="git-subj">
                    {c.refs.map((r) => <span key={r} className={"ref" + (r.startsWith("tag:") ? " tag" : r.includes("/") && !r.startsWith("devpulse/") ? " remote" : "")}>{r.replace("tag: ", "🏷 ")}</span>)}
                    {c.subject}
                  </div>
                  <div className="git-meta muted small">{c.author}</div>
                  <div className="git-meta muted small">{timeAgo(c.committed_at)}</div>
                  <code className="git-hash">{c.short}</code>
                </div>
              ))}
            </div>
          </div>
        </div>
      )}
      {showCommit && <CommitDialog target={target} commit={showCommit} onClose={() => setShowCommit(null)} />}
    </div>
  );
}

function BranchRow({ b, busy, onView, onCheckout, onMerge, onDelete }: { b: BranchInfo; busy: boolean; onView: () => void; onCheckout: () => void; onMerge: () => void; onDelete?: () => void }) {
  return (
    <div className={"branch" + (b.current ? " cur" : "")}>
      <button className="branch-n" onClick={onView} title={b.subject}>
        {b.current && "● "}
        {b.name}
        {(b.ahead > 0 || b.behind > 0) && <span className="muted small"> ↑{b.ahead} ↓{b.behind}</span>}
      </button>
      {!b.current && (
        <span className="branch-a">
          <button className="link small" disabled={busy} onClick={onCheckout}>切换</button>
          <button className="link small" disabled={busy} onClick={onMerge}>合并到当前</button>
          {onDelete && <button className="link small danger" disabled={busy} onClick={onDelete}>删除</button>}
        </span>
      )}
    </div>
  );
}

function CommitDialog({ target, commit, onClose }: { target: string; commit: CommitInfo; onClose: () => void }) {
  const [text, setText] = useState<string | null>(null);
  useEffect(() => {
    api.gitCommitDiff(target, commit.hash).then(setText).catch((e) => setText(errText(e)));
  }, [commit.hash]);
  const idx = text?.indexOf("\ndiff --git") ?? -1;
  return (
    <Dialog title={`${commit.short} ${commit.subject}`} onClose={onClose} wide>
      {text === null ? <p className="muted">加载中…</p> : (
        <>
          <pre className="out">{idx > 0 ? text.slice(0, idx) : text}</pre>
          {idx > 0 && <DiffView diff={text.slice(idx + 1)} />}
        </>
      )}
    </Dialog>
  );
}
