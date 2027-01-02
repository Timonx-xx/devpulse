import { useEffect, useState } from "react";
import { api, type TaskDetail, type TaskGlance, type TaskReport, type TurnItem } from "../api";
import { DiffCount } from "./DeliveryCard";
import { Icon } from "./Icon";
import { useMergeGate } from "./MergeGate";
import { resolveDisplayMergeTarget } from "../mergeTarget";
import { usePane } from "../pane";

// 只统计独立测试命令的退出状态，不用 Agent 文案或复合命令末尾的退出码判断通过。
export function testRuns(items: TurnItem[]) {
  const results: string[] = [];
  for (const { kind, payload: p } of items) {
    if (kind !== "command" || typeof p?.command !== "string") continue;
    const cmd = p.command.trim().replace(/^\S*(?:sh|powershell|cmd)(?:\.exe)?\s+(?:-\w*c|\/c|-command)\s+(['"]?)([\s\S]*)\1$/i, "$2")
      .replace(/^cd [^;&|\n]+&&\s*/, "");
    if (!/^(?:(?:cargo|go|dotnet|mvn|gradle[w]?|bun|deno) test|(?:npm|pnpm|yarn)(?: run)? (?:test|vitest|jest)|(?:pnpm exec |npx )?(?:jest|vitest)|(?:python3? -m )?(?:pytest|unittest)|node --test)(?:\s|$)/i.test(cmd)) continue;
    results.push(/[;&|\n]/.test(cmd) || !Number.isInteger(p.exitCode) ? "未知" : p.exitCode === 0 ? "通过" : "失败");
  }
  return ["通过", "失败", "未知"].flatMap(label => {
    const n = results.filter(x => x === label).length;
    return n ? [label + " " + n] : [];
  }).join(" · ") || "未检测到测试命令";
}

export function ReportFiles({ report }: { report: TaskReport }) {
  const { files, commits } = report;
  return <>
    <details><summary>{commits.length}{report.truncated ? "+" : ""} 次提交</summary>
      {commits.map(c => <div key={c.hash}><code title={c.hash}>{c.short}</code> {c.subject}</div>)}
      {report.truncated && <small>仅显示最近 200 次非合并提交</small>}
    </details>
    <details><summary>{files.length} 个文件 <b className="add">+{files.reduce((n,f) => n + f.additions, 0)}</b> <b className="del">−{files.reduce((n,f) => n + f.deletions, 0)}</b></summary>
      {files.map(f => <div key={f.path}><code>{f.path}</code> {f.binary ? "二进制" : <><span className="add">+{f.additions}</span> <span className="del">−{f.deletions}</span></>}</div>)}
    </details>
  </>;
}

/** 回合末尾主按钮：每种状态只给一个去向，没有可做的就不显示。 */
export type NextStep = "commit" | "merge" | "merged" | null;
export function nextStep(g: TaskGlance | null | undefined, canMerge: boolean): NextStep {
  if (!g) return null;
  if ((g.dirty_files ?? 0) > 0) return "commit";
  if (g.git_state === "merged") return "merged";
  return g.commits > 0 && canMerge ? "merge" : null;
}

const METRICS = [["输入", "input"], ["其中缓存", "cached"], ["输出", "output"], ["调用次数", "calls"]] as const;

/** 回合结束后的操作条：累计改动量、看改动、提交或合并；点开是用量与提交明细。 */
export function SessionSummary({ detail, glance, fresh = false, onShowChanges, onCommit, onMerged }: {
  detail: TaskDetail;
  /** undefined 读取中，null 工作区不可用。 */
  glance?: TaskGlance | null;
  /** 本回合刚在眼前结束，淡入一次；重新打开任务时不播。 */
  fresh?: boolean;
  onShowChanges?: () => void; onCommit?: () => void; onMerged?: () => void;
}) {
  const { task, usage, items, sessions, turns } = detail;
  const session = sessions.at(-1)!;
  const git = !!session.base_commit && (session.workspace_mode === "worktree" || session.workspace_mode === "in_place");
  const [report, setReport] = useState<TaskReport | null>();
  const [open, setOpen] = useState(false);
  const [enter] = useState(fresh);
  const [mergedTo, setMergedTo] = useState<string | null>(null);
  // 合并默认落在用户指定目标或项目目录当前检出的分支上，按钮照实写并支持在弹窗中切换
  const canMerge = git && session.workspace_mode === "worktree" && !!task.project_id && !!session.branch;
  const step = mergedTo ? "merged" : git ? nextStep(glance, canMerge) : null;
  const [checkout, setCheckout] = useState<string | null>(null);
  useEffect(() => {
    setMergedTo(null);
  }, [task.id, glance?.target_ref, glance?.target_pinned]);
  useEffect(() => {
    if (step !== "merge") return;
    if (glance?.target_pinned || glance?.project_branch) {
      setCheckout(glance.project_branch ?? null);
      return;
    }
    let active = true;
    api.gitCurrentBranch(`project:${task.project_id}`).then((b) => { if (active) setCheckout(b); }, () => {});
    return () => { active = false; };
  }, [step, task.project_id, glance?.target_pinned, glance?.project_branch]);
  const mergeTarget = resolveDisplayMergeTarget(glance, checkout, session.branch);
  const merge = useMergeGate(detail, (target) => { setMergedTo(target); onMerged?.(); }, mergeTarget);
  useEffect(() => {
    if (!open || !git) return;
    let active = true;
    api.taskReport(task.id).then((r) => { if (active) setReport(r); }, () => { if (active) setReport(null); });
    return () => { active = false; };
  }, [open, git, task.id, glance]);

  const tests = testRuns(items);
  // 本回合没跑通时不突出合并
  const shaky = tests.includes("失败") || turns.at(-1)?.status !== "completed";
  const changed = !!glance && glance.files > 0;
  // 多格并排时不让每格都有一个蓝色主按钮
  const main = usePane().count > 1 ? "" : " primary";
  return <section className={"session-summary turn-bar" + (enter ? " enter" : "")} aria-label="改动与用量" data-testid="turn-bar">
    <div className="tb-main">
      {!git ? <span className="muted">会话汇总</span>
        : glance === undefined ? <span className="muted">读取改动…</span>
        : glance === null ? <span className="muted">当前工作区不可用</span>
        : changed ? <span className="tb-n" title="相对任务起点的累计改动"><Icon name="diff" size={15} /><b>累计 {glance.files} <i>个</i>文件<i>{step === "commit" ? "未提交" : "改动"}</i></b> <DiffCount add={glance.additions} del={glance.deletions} /></span>
        : <span className="muted">当前工作区干净，没有代码改动</span>}
      {tests.includes("失败") && <span className="bad tb-test">测试{tests}</span>}
      <span className="tb-acts">
        {changed && onShowChanges && <button type="button" className="btn small" onClick={onShowChanges}>看改动</button>}
        {step === "commit" && onCommit && <button type="button" className={"btn small" + main} onClick={onCommit}>提交…</button>}
        {step === "merge" && <button type="button" className={"btn small" + (shaky ? "" : main)} onClick={() => void merge.open(mergeTarget)}>合并到 {mergeTarget ?? "项目目录"}…</button>}
        {step === "merged" && <span className="tb-done"><Icon name="merge" size={14} />已合并到 {mergedTo ?? glance?.merged_into ?? glance?.target_ref ?? "目标分支"}</span>}
        <button type="button" className="btn icon ghost" aria-expanded={open} aria-label={open ? "收起用量与提交明细" : "展开用量与提交明细"} title={open ? "收起明细" : "用量与提交明细"} onClick={() => setOpen(!open)}><Icon name="chevronDown" size={14} className={open ? "flip" : ""} /></button>
      </span>
    </div>
    {open && <div className="tb-more">
      {git && <div className="report-git">
        <code><Icon name="branch" size={14} /> {report?.branch ?? session.branch ?? "工作区"}</code>
        {report ? <ReportFiles report={report} /> : <span className="muted">{report === null ? "当前工作区不可用" : "读取改动…"}</span>}
      </div>}
      <div className="report-metrics" aria-label="Token 用量">{METRICS.map(([label, k]) =>
        <div key={k}>{label}<b>{usage.some((u) => u[k] != null) ? usage.reduce((n, u) => n + (u[k] ?? 0), 0).toLocaleString() : "—"}</b></div>)}</div>
      <footer>累计 {turns.length} 回合 · 测试命令 {tests}{usage.length < turns.length && <span className="muted"> · Token 已上报 {usage.length}/{turns.length} 回合</span>}</footer>
    </div>}
    {merge.dialog}
  </section>;
}
