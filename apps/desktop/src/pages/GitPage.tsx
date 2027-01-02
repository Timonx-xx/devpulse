import { acceptanceFindings, acceptanceTaskForBranch } from "../acceptance";
import { useEffect, useMemo, useRef, useState, type MouseEvent, type ReactNode } from "react";
import { api, timeAgo, type BranchInfo, type CommitInfo, type GitOverview, type HookFinding, errText } from "../api";
import { actions, activeTeamOf, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { confirmDialog, promptDialog } from "../components/Modals";
import { Menu, MenuItem, type Anchor } from "../components/Menu";
import { Loading, Avatar } from "../components/Status";
import { DiffView } from "../components/DiffView";
import { CommitDialog, PushConfirmDialog } from "../components/CommitDialog";
import { DriftPreActionDialog } from "../components/DriftWidgets";
import { confirmMergeWithTarget, needsDriftGate } from "../components/MergeConfirm";
import { candidateMergeTargets, type MergeTargetOption } from "../mergeTarget";
import { addProjectFlow } from "./NewTaskPage";
import { Icon, type IconName } from "../components/Icon";
import { GitRunBar } from "../components/GitRunBar";
import { dismissRun, dismissUndo, runGit, setVisibleRepo, useGitRepo, type GitOpArgs } from "../gitOps";
import { Select } from "../components/Select";
import { paneVar, Splitter, usePaneWidth } from "../components/Splitter";
import { Overflow, Toolbar, useNarrow } from "../components/Toolbar";
import { projectOptions, validProjectId } from "../projects";

const SIDE = { min: 180, max: 520, def: 248 };
/** 与 styles.css 中 --git-side 的百分比上限一致。 */
const sideLimit = (el: HTMLElement) => el.clientWidth * 0.5;
const sideNow = (el: HTMLElement) => el.querySelector<HTMLElement>(":scope > .git-side")?.offsetWidth;
const COLORS = [1, 2, 3, 4, 5, 6, 7].map((n) => `var(--series-${n})`);
const LANE_W = 15;
const ROW_H = 36;

/** nextLanes：本行向下连出的车道（父提交；时钟偏差下也可能是排在下方的子提交）。 */
interface GraphRow { lane: number; before: (string | null)[]; after: (string | null)[]; nextLanes: number[] }

/**
 * 计算提交图车道，行序与列表一致（提交时间倒序）。
 * 每条父子连线都从靠上的一行引向靠下的一行；父提交因时钟偏差排在子提交上方时，改由父提交向下连到子提交。
 */
export function computeGraph(commits: CommitInfo[]): { rows: GraphRow[]; width: number } {
  let lanes: (string | null)[] = [];
  const rows: GraphRow[] = [];
  let max = 1;
  const rowOf = new Map(commits.map((c, i) => [c.hash, i]));
  const childrenBelow = new Map<string, string[]>();
  commits.forEach((c, i) => c.parents.forEach((p) => {
    if ((rowOf.get(p) ?? Infinity) < i) childrenBelow.set(p, [...(childrenBelow.get(p) ?? []), c.hash]);
  }));
  for (const [row, c] of commits.entries()) {
    const before = lanes.slice();
    let lane = lanes.indexOf(c.hash);
    if (lane < 0) {
      lane = lanes.indexOf(null);
      if (lane < 0) lane = lanes.length;
      lanes[lane] = c.hash;
    }
    // 其他等待同一提交的车道在此汇合
    lanes = lanes.map((h, i) => (h === c.hash && i !== lane ? null : h));
    const nextLanes: number[] = [];
    const next = [...c.parents.filter((p) => (rowOf.get(p) ?? Infinity) > row), ...(childrenBelow.get(c.hash) ?? [])];
    next.forEach((p, idx) => {
      if (idx === 0) {
        lanes[lane] = p;
        nextLanes.push(lane);
      } else {
        let l = lanes.indexOf(p);
        if (l < 0) {
          l = lanes.indexOf(null);
          if (l < 0) l = lanes.length;
          lanes[l] = p;
        }
        nextLanes.push(l);
      }
    });
    if (next.length === 0) lanes[lane] = null;
    while (lanes.length && lanes[lanes.length - 1] === null) lanes.pop();
    max = Math.max(max, before.length, lanes.length, lane + 1);
    rows.push({ lane, before, after: lanes.slice(), nextLanes });
  }
  return { rows, width: Math.min(max, 12) * LANE_W + 8 };
}

const laneX = (i: number) => 7 + i * LANE_W + LANE_W / 2;
const stroke = (i: number) => ({ stroke: COLORS[i % COLORS.length], strokeWidth: 1.8, fill: "none", strokeLinecap: "round" as const });

function GraphCell({ row, width, head, merge }: { row: GraphRow; width: number; head: boolean; merge: boolean }) {
  const x = laneX, mid = ROW_H / 2, me = x(row.lane), color = COLORS[row.lane % COLORS.length];
  return (
    <svg width={width} height={ROW_H} className="graph" aria-hidden="true">
      {row.before.map((h, i) => h && (i !== row.lane && h === row.before[row.lane]
        ? <path key={"b" + i} d={`M${x(i)} 0C${x(i)} ${mid} ${me} ${mid * 0.3} ${me} ${mid}`} {...stroke(i)} />
        : <path key={"b" + i} d={`M${x(i)} 0V${mid}`} {...stroke(i)} />))}
      {row.after.map((h, i) => h && (!row.nextLanes.includes(i) || (i !== row.lane && row.before[i] === h)) ? <path key={"a" + i} d={`M${x(i)} ${mid}V${ROW_H}`} {...stroke(i)} /> : null)}
      {row.nextLanes.map((l, i) => <path key={"p" + i} d={l === row.lane ? `M${me} ${mid}V${ROW_H}` : `M${me} ${mid}C${me} ${ROW_H * 0.86} ${x(l)} ${mid} ${x(l)} ${ROW_H}`} {...stroke(l)} />)}
      {head && <circle cx={me} cy={mid} r={8} fill={color} opacity={0.22} />}
      <circle cx={me} cy={mid} r={merge ? 3.4 : 4.6} fill={merge ? "var(--bg-canvas)" : color} stroke={merge ? color : "var(--bg-canvas)"} strokeWidth={merge ? 1.8 : 1.6} />
    </svg>
  );
}

const SESSION: [string, string][] = [["hermesh/", "Hermesh 会话"], ["miaomo/", "Miaomo 任务"], ["devpulse/", "Miaomo 任务"], ["codex/", "Codex 会话"], ["claude/", "Claude 会话"]];
const bare = (b: BranchInfo) => (b.remote ? b.name.slice(b.name.indexOf("/") + 1) : b.name);
const sessionOf = (name: string) => SESSION.find(([p]) => name.startsWith(p))?.[0];
interface Group { id: string; name: string; list: BranchInfo[]; session?: boolean; closed?: boolean }

/** 分组：常用在前，同前缀两条以上单独成组，会话分支与远程分支默认折叠。 */
function groupBranches(all: BranchInfo[]): Group[] {
  const by = (a: BranchInfo, b: BranchInfo) => Number(b.current) - Number(a.current) || b.committed_at - a.committed_at;
  const local = all.filter((b) => !b.remote).sort(by);
  const names = new Set(local.map((b) => b.name));
  const plain = local.filter((b) => b.current || !sessionOf(b.name));
  const pre = (b: BranchInfo) => (b.current || !b.name.includes("/") ? "" : b.name.slice(0, b.name.indexOf("/") + 1));
  const count = new Map<string, number>();
  for (const b of plain) count.set(pre(b), (count.get(pre(b)) ?? 0) + 1);
  const common = plain.filter((b) => !pre(b) || count.get(pre(b))! < 2);
  const out: Group[] = [{ id: "common", name: "本地分支", list: common }];
  for (const [p, n] of [...count].sort()) if (p && n >= 2) out.push({ id: p, name: p, list: plain.filter((b) => pre(b) === p) });
  for (const [p, name] of SESSION) out.push({ id: p, name, session: true, closed: true, list: local.filter((b) => !b.current && b.name.startsWith(p)) });
  out.push({ id: "remote", name: "仅在远程", closed: true, list: all.filter((b) => b.remote && !names.has(bare(b)) && !b.name.endsWith("/HEAD")).sort(by) });
  return out.filter((g) => g.list.length);
}

/** 本地与同名远程合成一枚；会话分支与标签各有样式。 */
function mergeRefs(refs: string[], remotes: Set<string>) {
  const isRemote = (r: string) => remotes.has(r) || r.startsWith("origin/");
  const list = refs.map((r) => r.replace("HEAD -> ", "")).filter((r) => r !== "HEAD" && !r.endsWith("/HEAD"));
  const local = list.filter((r) => !isRemote(r));
  return [
    ...local.map((r) => (r.startsWith("tag: ") ? { name: r.slice(5), cls: " tag", icon: "tag" as const, both: false } : { name: r, cls: sessionOf(r) ? " remote" : "", icon: "branch" as const, both: list.some((x) => isRemote(x) && x.slice(x.indexOf("/") + 1) === r) })),
    ...list.filter((r) => isRemote(r) && !local.includes(r.slice(r.indexOf("/") + 1))).map((r) => ({ name: r, cls: " remote", icon: "branch" as const, both: false })),
  ];
}
function dayName(ms: number) {
  const d = new Date(ms), t = new Date();
  const n = Math.round((new Date(t.getFullYear(), t.getMonth(), t.getDate()).getTime() - new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()) / 86400000);
  return n === 0 ? "今天" : n === 1 ? "昨天" : `${d.getFullYear() === t.getFullYear() ? "" : `${d.getFullYear()}年`}${d.getMonth() + 1}月${d.getDate()}日`;
}
const hm = (ms: number) => new Date(ms).toTimeString().slice(0, 5);

export function GitPage({ initialProject }: { initialProject?: string }) {
  const allSpaceProjects = useStore(scopedProjectsOf);
  const activeTeam = useStore(activeTeamOf);
  const projects = useMemo(() => allSpaceProjects.filter((p) => !!p.local_path), [allSpaceProjects]);
  const [pid, setPid] = useState(initialProject ?? localStorage.getItem("dp.gitProject") ?? "");
  const [sideW, setSideW] = usePaneWidth("dp.gitSideWidth", SIDE);
  const [ov, setOv] = useState<GitOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [loading, setLoading] = useState(false);
  const [rev, setRev] = useState<string>("");
  /** undefined：未选过，宽窗默认显示最新一条；null：已手动关闭。 */
  const [picked, setPicked] = useState<CommitInfo | null | undefined>(undefined);
  const [sessions, setSessions] = useState(false);
  const [q, setQ] = useState("");
  const [flip, setFlip] = useState<Record<string, boolean>>({});
  const [all, setAll] = useState<Record<string, boolean>>({});
    const [commitOpen, setCommitOpen] = useState(false);
  const [pushOpen, setPushOpen] = useState(false);
  const [mergeGate, setMergeGate] = useState<{
    taskId: string;
    branch: BranchInfo;
    targetBranch: string;
    currentBranch: string | null;
    targets: MergeTargetOption[];
    findings: HookFinding[];
  } | null>(null);
  const seq = useRef(0);

  useEffect(() => {
    setPid((cur) => validProjectId(projects, cur));
  }, [projects, pid]);
  const target = `project:${pid}`;
  const { run: cur, undo, tick } = useGitRepo(target);
  const busy = cur?.phase === "running";
  const narrow = useNarrow(600);
  const docked = !useNarrow(960);
  useEffect(() => { setVisibleRepo(target); return () => setVisibleRepo(null); }, [target]);
  const load = async () => {
    if (!pid) return;
    const n = ++seq.current;
    setLoading(true);
    try {
      const o = await api.gitOverview(target, rev || null, 400, sessions);
      if (n !== seq.current) return;
      setOv(o);
      setError(null);
    } catch (e) {
      if (n !== seq.current) return;
      setOv(null);
      setError(errText(e));
    } finally {
      if (n === seq.current) setLoading(false);
    }
  };
  useEffect(() => {
    localStorage.setItem("dp.gitProject", pid);
    load();
  }, [pid, rev, sessions, tick]);

  const projectName = projects.find((p) => p.id === pid)?.name;
  const run = async (label: string, op: GitOpArgs) => {
    const r = await runGit(target, label, op, projectName);
    if (r?.needs_force && await confirmDialog(`强制删除分支 ${op.branch}？`, <p>{r.message}</p>, { danger: true, okText: "强制删除" })) await runGit(target, label, { ...op, force: true }, projectName);
  };
  const undoLast = async () => {
    if (!undo) return;
    const beforeShort = undo.before ? undo.before.slice(0, 8) : null;
    const afterShort = undo.after ? undo.after.slice(0, 8) : null;
    const branchLabel = undo.branch ? <>分支 <code>{undo.branch}</code></> : "当前分支";
    const shaDetail = beforeShort
      ? <>（{afterShort ? <><code>{afterShort}</code> → </> : null}<code>{beforeShort}</code>）</>
      : null;
    const ok = undo.restore
      ? await confirmDialog("恢复分支", <p>将按删除时的提交重建{branchLabel}{beforeShort ? <>（<code>{beforeShort}</code>）</> : null}，当前分支与工作区保持不变。</p>, { okText: "恢复" })
      : await confirmDialog("撤销操作", <p>将对{branchLabel}执行 <code>git reset --hard</code> 回到“{undo.label}”之前的状态{shaDetail}，期间的工作区改动会丢失。</p>, { danger: true, okText: "撤销" });
    if (ok) run("撤销", { op: "undo", undo_ref: undo.ref });
  };
  /** 结果条里已带撤销按钮时，不再单独显示撤销提示。 */
  const undoInBar = !!undo && cur?.undoRef === undo.ref;

  const merge = async (b: BranchInfo) => {
    const currentBranch = ov?.status.branch ?? null;
    const into = currentBranch ?? "当前分支";
    const targets = candidateMergeTargets(ov?.branches ?? [], b.name, { currentBranch });
    const fetchFindings = async (nextTarget: string) => [
      ...(await api.gitPreMergeCheck(target, b.name, nextTarget !== currentBranch && nextTarget !== "当前分支" ? nextTarget : undefined)),
      ...acceptanceFindings(acceptanceTaskForBranch(pid, b.name)),
    ];
    let findings: HookFinding[] = [];
    let linkedTaskId: string | null = null;
    try {
      findings = await fetchFindings(into);
      linkedTaskId = pid ? await api.driftFindTaskForBranch(pid, b.name).catch(() => null) : null;
      if (linkedTaskId && !(await needsDriftGate(linkedTaskId))) linkedTaskId = null;
    } catch (e) {
      toastError(e, "合并前检查失败");
      return;
    }
    if (linkedTaskId) {
      setMergeGate({ taskId: linkedTaskId, branch: b, targetBranch: into, currentBranch, targets, findings });
      return;
    }
    const chosen = await confirmMergeWithTarget(b.name, into, findings, {
      currentBranch,
      targets,
      onTargetChange: fetchFindings,
    });
    if (chosen) {
      const op: GitOpArgs =
        chosen !== "当前分支" && chosen !== currentBranch
          ? { op: "merge", branch: b.name, target_branch: chosen }
          : { op: "merge", branch: b.name };
      run(`合并 ${b.name}`, op);
    }
  };

  const showCommit = picked ?? (picked === undefined && docked ? ov?.commits[0] ?? null : null);
  const graph = useMemo(() => computeGraph(ov?.commits ?? []), [ov]);
  const st = ov?.status;
  const groups = useMemo(() => groupBranches(ov?.branches ?? []), [ov]);
  const remoteNames = useMemo(() => new Set(ov?.branches.filter((b) => b.remote).map((b) => b.name)), [ov]);
  const needle = q.trim().toLowerCase();
  const shown = groups.map((g) => ({ ...g, list: needle ? g.list.filter((b) => (b.name + " " + b.subject).toLowerCase().includes(needle)) : g.list })).filter((g) => g.list.length);
  const nSessions = groups.filter((g) => g.session).reduce((n, g) => n + g.list.length, 0);
  const changes = st?.files.length ?? 0;
  const pickProject = (id: string) => { setOv(null); setRev(""); setQ(""); setPicked(undefined); setPid(id); };
  const remove = async (b: BranchInfo) => {
    if (await confirmDialog(`删除分支 ${b.name}`, <p>删除前会记录撤销点，可恢复。未合并的分支需强制删除。</p>, { danger: true, okText: "删除" })) run(`删除 ${b.name}`, { op: "delete_branch", branch: b.name, force: false });
  };

  return (
    <div className="page gitpage">
      <Toolbar title="代码与分支">
        <Select label="项目" icon="folder" value={pid} onChange={pickProject} placeholder="还没有项目" options={projectOptions(projects)} />
        {st && !narrow && <span className="git-cur" title={st.upstream ? `上游 ${st.upstream}，领先 ${st.ahead}、落后 ${st.behind}` : "没有上游分支"}><b>{st.branch ?? "游离 HEAD"}</b> · {st.upstream ? `↑${st.ahead} ↓${st.behind}` : "无上游"}</span>}
        <div className="spacer" data-tauri-drag-region />
        {!narrow && <OpButton op="fetch" label="获取" running={busy ? cur?.args.op : undefined} disabled={!ov} onClick={() => run("获取", { op: "fetch" })} />}
        <OpButton op="pull" label="拉取" icon="arrowDown" running={busy ? cur?.args.op : undefined} disabled={!ov} onClick={() => run("拉取", { op: "pull" })}>{!!st?.behind && <em className="num">{st.behind}</em>}</OpButton>
        <OpButton op="push" label="推送" icon="arrowUp" primary={!!st?.ahead && !st.files.length} running={busy ? cur?.args.op : undefined} disabled={!ov} onClick={() => setPushOpen(true)}>{!!st?.ahead && <em className="num">{st.ahead}</em>}</OpButton>
        <button className="btn icon ghost" title="刷新" aria-label="刷新" aria-busy={loading} disabled={loading} onClick={load}>{loading ? <span className="spin" /> : <Icon name="refresh" />}</button>
        {narrow && <Overflow items={[{ icon: "refresh", label: "获取远端更新", disabled: !ov || !!busy, onClick: () => run("获取", { op: "fetch" }) }]} />}
      </Toolbar>
      {cur && <GitRunBar run={cur} onRetry={() => run(cur.label, cur.args)} onUndo={undoInBar ? undoLast : undefined} onClose={() => dismissRun(target)} />}
      {projects.length === 0 ? (
        <div className="center">
          <Icon name="branch" size={28} className="empty-i" />
          {activeTeam && allSpaceProjects.length > 0 ? (
            <>
              <p>当前团队项目均处于免仓库模式</p>
              <p className="muted small">「代码与分支」仅面向需要改代码与审阅分支的开发人员；非开发成员无需绑定本地仓库。如需查看提交图，请在「团队管理 → 项目」展开「高级：本地代码目录绑定」。</p>
              <button className="btn primary" onClick={() => actions.go({ kind: "team" })}>前往团队项目设置…</button>
            </>
          ) : (
            <>
              <p className="muted">还没有绑定本地 Git 仓库</p>
              <button className="btn primary" onClick={async () => { const id = await addProjectFlow(); if (id) setPid(id); }}>添加本地仓库…</button>
            </>
          )}
        </div>
      ) : error ? (
        <div className="center muted"><Icon name="alert" size={24} className="empty-i" />{error}</div>
      ) : !ov ? (
        <div className="center"><Loading /></div>
      ) : (
        <>
          {st?.merging && (
            <div className="banner warn small gs-b">
              <span className="banner-t">合并进行中{st.conflicted.length ? `，冲突：${st.conflicted.join(", ")}` : "，冲突已全部解决"}</span>
              <button className={"btn small" + (st.conflicted.length > 0 ? " danger" : "")} disabled={busy} onClick={() => run("中止合并", { op: "merge_abort" })}>中止合并</button>
              {st.conflicted.length === 0 && <button className="btn small primary" disabled={busy} onClick={async () => { const m = await promptDialog("完成合并提交", "Merge"); if (m) run("完成合并", { op: "commit", message: m }); }}>完成合并提交</button>}
            </div>
          )}
          <div className={"git-body" + (docked && showCommit ? " docked" : "")} style={paneVar("--git-side-w", sideW, SIDE)}>
            <Splitter className="git-split" label="调整分支列表宽度" cssVar="--git-side-w" size={SIDE} width={sideW} onCommit={setSideW} limit={sideLimit} current={sideNow} />
            <div className="git-side">
              <div className="gb-top">
                <label className="gb-q"><Icon name="search" size={13} /><input value={q} onChange={(e) => setQ(e.target.value)} placeholder="筛选分支" aria-label="筛选分支" />{q && <button aria-label="清除" onClick={() => setQ("")}><Icon name="x" size={11} /></button>}</label>
                <button className="btn icon ghost" title="新建分支" aria-label="新建分支" disabled={busy} onClick={async () => { const n = await promptDialog("新建分支（基于当前 HEAD）", "feat/"); if (n) run("新建分支", { op: "create_branch", name: n }); }}><Icon name="plus" /></button>
              </div>
              {changes > 0 ? (
                <details className="gb-dirty">
                  <summary title="展开查看改动的文件"><Icon name="diff" size={13} /><b>未提交改动 ({changes})</b>
                    {!st?.merging && <button className="btn small" disabled={busy} onClick={(e) => { e.preventDefault(); setCommitOpen(true); }}>提交…</button>}</summary>
                  <div className="gs-files">{st!.files.map(([c, f]) => { const k = c.trim()[0] ?? "M"; return <div key={f} title={f}><span className={`st st-${k === "?" ? "A" : k}`}>{k === "?" ? "新" : k}</span><span>{f}</span></div>; })}</div>
                </details>
              ) : <p className="gb-clean"><Icon name="checkCircle" size={13} />工作区干净</p>}
              <button className={"gb-all" + (rev ? "" : " on")} aria-pressed={!rev} onClick={() => setRev("")}><Icon name="merge" size={14} />全部提交</button>
              {shown.map((g) => {
                const open = needle ? true : flip[g.id] ? !!g.closed : !g.closed;
                const cap = needle || all[g.id] ? Infinity : 30;
                return (
                  <section key={g.id}>
                    <button className="sec-h clickable" aria-expanded={open} onClick={() => setFlip({ ...flip, [g.id]: !flip[g.id] })}><Icon name="chevron" size={11} className="chev" />{g.name}<span className="sec-n">{g.list.length}</span></button>
                    {open && g.list.slice(0, cap).map((b) => (
                      <BranchRow key={b.name} b={b} prefix={g.id.endsWith("/") ? g.id : ""} session={!!g.session} on={rev === b.name} busy={busy} onView={() => setRev(b.name)}
                        onCheckout={() => run(`切换到 ${b.name}`, { op: "checkout", branch: b.name })} onMerge={() => merge(b)} onDelete={b.remote ? undefined : () => remove(b)} />
                    ))}
                    {open && g.list.length > cap && <button className="link small" onClick={() => setAll({ ...all, [g.id]: true })}>再显示 {g.list.length - cap} 条</button>}
                  </section>
                );
              })}
              {shown.length === 0 && <p className="muted small pad">没有匹配的分支</p>}
            </div>
            <div className="git-log">
              {undo && !undoInBar && !busy && (
                <div className="git-undo">
                  <span title={undo.label}>{undo.label} 可撤销{undo.before && <>：<code>{undo.before.slice(0, 8)}</code></>}</span>
                  <button className="link small" onClick={() => dismissUndo(target)}>忽略</button>
                  <button className="btn small" disabled={busy} onClick={undoLast}>撤销…</button>
                </div>
              )}
              <div className="git-log-h">
                <b title={rev}>{rev || "全部提交"}</b><span>{ov.commits.length}{ov.commits.length >= 400 ? "+" : ""} 条</span>
                <div className="spacer" />
                {!rev && nSessions > 0 && <label className="gl-s">含 {nSessions} 条会话分支<input type="checkbox" className="switch" checked={sessions} onChange={(e) => setSessions(e.target.checked)} /></label>}
              </div>
              <div className="git-rows">
                {ov.commits.map((c, i) => {
                  const refs = mergeRefs(c.refs, remoteNames);
                  return (
                    <button key={c.hash} className={"git-row" + (c.parents.length > 1 ? " mg" : "") + (showCommit?.hash === c.hash ? " on" : "")} onClick={() => setPicked(c)}>
                      <GraphCell row={graph.rows[i]} width={graph.width} head={c.hash === st?.head} merge={c.parents.length > 1} />
                      <span className="git-subj" title={c.subject}>{c.subject}</span>
                      <span className="git-refs">
                        {refs.slice(0, 2).map((r) => <span key={r.name} className={"ref" + r.cls + (r.name === st?.branch ? " cur" : "")} title={r.name + (r.both ? "，与远程一致" : "")}>{r.icon === "tag" && <Icon name="tag" size={10} />}<i>{r.name}</i>{r.both && <Icon name="check" size={10} />}</span>)}
                        {refs.length > 2 && <span className="ref remote" title={refs.slice(2).map((r) => r.name).join("\n")}>+{refs.length - 2}</span>}
                      </span>
                      <span className="git-who" title={c.author}><i>{c.author}</i></span>
                      <code className="git-hash">{c.short}</code>
                      <time title={new Date(c.committed_at).toLocaleString()}>{dayName(c.committed_at)} {hm(c.committed_at)}</time>
                    </button>
                  );
                })}
                {ov.commits.length === 0 && <p className="muted pad">还没有提交</p>}
              </div>
            </div>
            {showCommit && <CommitPanel key={showCommit.hash} target={target} commit={showCommit} docked={docked} onClose={() => setPicked(null)} />}
          </div>
          {commitOpen && (
            <CommitDialog
              target={target}
              onClose={() => setCommitOpen(false)}
              onCommitted={() => load()}
              onPushed={() => load()}
            />
          )}
          {pushOpen && (
            <PushConfirmDialog
              target={target}
              onClose={() => setPushOpen(false)}
              onPushed={() => load()}
            />
          )}
        </>
      )}
      {mergeGate && (
        <DriftPreActionDialog
          mode="pre_merge"
          taskId={mergeGate.taskId}
          projectId={pid || null}
          branch={mergeGate.branch.name}
          targetBranch={mergeGate.targetBranch}
          targetOptions={mergeGate.targets}
          currentBranch={mergeGate.currentBranch}
          hookFindings={mergeGate.findings}
          onChangeTargetBranch={async (nextTarget) => {
            const nextFindings = [
              ...(await api.gitPreMergeCheck(
                target,
                mergeGate.branch.name,
                nextTarget !== mergeGate.currentBranch && nextTarget !== "当前分支" ? nextTarget : undefined,
              )),
              ...acceptanceFindings(acceptanceTaskForBranch(pid, mergeGate.branch.name)),
            ];
            setMergeGate((cur) => (cur ? { ...cur, targetBranch: nextTarget, findings: nextFindings } : cur));
            return nextFindings;
          }}
          onProceed={async (_msg, chosenTarget) => {
            const dest = chosenTarget ?? mergeGate.targetBranch;
            const op: GitOpArgs =
              dest && dest !== "当前分支" && dest !== mergeGate.currentBranch
                ? { op: "merge", branch: mergeGate.branch.name, target_branch: dest }
                : { op: "merge", branch: mergeGate.branch.name };
            await run(`合并 ${mergeGate.branch.name}`, op);
          }}
          onClose={() => setMergeGate(null)}
        />
      )}
    </div>
  );
}

/** 远程操作按钮：执行中原位换成加载动画与“…中”，其余按钮置灰。 */
function OpButton({ op, label, icon, primary, running, disabled, onClick, children }: { op: string; label: string; icon?: IconName; primary?: boolean; running?: string; disabled: boolean; onClick: () => void; children?: ReactNode }) {
  const on = running === op;
  return (
    <button className={"btn" + (on ? " busy" : primary ? " primary" : "")} aria-busy={on} disabled={disabled || !!running} onClick={onClick}>
      {on ? <><span className="spin" aria-hidden="true" />{label}中…</> : <>{icon && <Icon name={icon} size={14} />}{label}{children}</>}
    </button>
  );
}

function BranchRow({ b, prefix, session, on, busy, onView, onCheckout, onMerge, onDelete }: { b: BranchInfo; prefix: string; session: boolean; on: boolean; busy: boolean; onView: () => void; onCheckout: () => void; onMerge: () => void; onDelete?: () => void }) {
  const [menu, setMenu] = useState<Anchor | null>(null);
  const short = b.name.slice(prefix.length);
  const act = (f: () => void) => () => { setMenu(null); f(); };
  const more = (e: MouseEvent<HTMLElement>) => { e.preventDefault(); setMenu(e.type === "contextmenu" ? { x: e.clientX, y: e.clientY } : { el: e.currentTarget, align: "right" }); };
  return (
    <div className={"br" + (on ? " on" : "") + (b.current ? " cur" : "") + (session ? " two" : "") + (menu ? " open" : "")} onContextMenu={more}>
      <button className="br-n" aria-pressed={on} onClick={onView} title={`${b.name}\n${b.subject}`}>
        {!session && <Icon name={b.current ? "check" : "branch"} size={13} />}
        <span className="br-t"><b>{session ? b.subject : short}</b>{session && <small>{timeAgo(b.committed_at)} · {short}</small>}</span>
        {(b.ahead > 0 || b.behind > 0) && <small className="br-ab">{b.ahead > 0 && `↑${b.ahead}`}{b.behind > 0 && ` ↓${b.behind}`}</small>}
        {b.checked_out && !b.current ? <em title="正被另一个工作树使用，不能切换或删除">使用中</em> : b.merged && !b.current ? <em className="ok" title="提交已全部包含在当前分支里">已合并</em> : null}
      </button>
      {!b.current && <button className="btn icon ghost mini br-m" aria-label={`${b.name} 的操作`} onClick={more}><Icon name="more" size={14} /></button>}
      {menu && (
        <Menu anchor={menu} onClose={() => setMenu(null)}>
          {!b.current && <MenuItem icon="swap" disabled={busy || b.checked_out} onClick={act(onCheckout)}>切换到此分支</MenuItem>}
          {!b.current && <MenuItem icon="merge" disabled={busy || b.merged} onClick={act(onMerge)}>合并到当前分支…</MenuItem>}
          <MenuItem icon="copy" onClick={act(() => navigator.clipboard.writeText(b.name).then(() => toast("已复制分支名"), toastError))}>复制分支名</MenuItem>
          {onDelete && !b.current && <><hr /><MenuItem icon="trash" danger disabled={busy || b.checked_out} onClick={act(onDelete)}>删除分支…</MenuItem></>}
        </Menu>
      )}
    </div>
  );
}

function CommitPanel({ target, commit: c, docked, onClose }: { target: string; commit: CommitInfo; docked: boolean; onClose: () => void }) {
  const [text, setText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const ref = useRef<HTMLElement>(null);
  useEffect(() => {
    let off = false;
    api.gitCommitDiff(target, c.hash).then((t) => !off && setText(t)).catch((e) => !off && setError(errText(e)));
    const key = (e: KeyboardEvent) => e.key === "Escape" && !document.querySelector(".menu-scrim, .dialog") && onClose();
    window.addEventListener("keydown", key);
    return () => { off = true; window.removeEventListener("keydown", key); };
  }, []);
  // 并排常驻时不抢焦点，盖在提交图上时才接管键盘
  useEffect(() => { if (!docked) ref.current?.focus({ preventScroll: true }); }, [docked]);
  const at = text === null ? -1 : text.startsWith("diff --git") ? 0 : text.indexOf("\ndiff --git");
  const diffs = at < 0 ? [] : text!.slice(at).trim().split(/\n(?=diff --git )/);
  return (
    <aside ref={ref} className="cp" tabIndex={-1} aria-label="提交详情">
      <div className="cp-h">
        <b>提交详情</b>
        <button className="cp-sha" title="复制完整提交号" onClick={() => navigator.clipboard.writeText(c.hash).then(() => toast("已复制提交号"), toastError)}><code>{c.short}</code><Icon name="copy" size={12} /></button>
        <button className="btn icon ghost mini" aria-label="关闭" title="关闭" onClick={onClose}><Icon name="x" size={14} /></button>
      </div>
      <div className="cp-b">
        <h2>{c.subject}</h2>
        <p className="cp-by"><Avatar name={c.author} />{c.author} · {new Date(c.committed_at).toLocaleString()}{c.parents.length > 1 && " · 合并提交"}</p>
        {diffs.length > 0 && <div className="cp-n">改动文件（{diffs.length}）</div>}
        {error ? <p className="bad">{error}</p> : text === null ? <p><Loading /></p> : diffs.length === 0 ? <pre className="out">{text}</pre> : diffs.map((d, i) => {
          const name = /^diff --git .* "?b\/(.*?)"?$/m.exec(d)?.[1] ?? "文件";
          const body = d.indexOf("\n@@");
          const add = (d.match(/^\+(?!\+\+ )/gm) ?? []).length, del = (d.match(/^-(?!-- )/gm) ?? []).length;
          return (
            <details key={i} open={diffs.length <= 6 && d.length < 40_000}>
              <summary><Icon name="chevron" size={11} className="chev" /><span title={name}>{name}</span><b className="add">+{add}</b><b className="del">−{del}</b></summary>
              {body < 0 ? <p className="muted small pad">没有文本差异（二进制、重命名或权限变化）</p> : <DiffView diff={d.slice(body + 1)} />}
            </details>
          );
        })}
      </div>
    </aside>
  );
}
