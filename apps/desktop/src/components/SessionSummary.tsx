import { useEffect, useState } from "react";
import { api, type TaskDetail, type TaskReport, type TurnItem } from "../api";
import { isMacUi } from "../macos";
import { Icon } from "./Icon";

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

export function SessionSummary({ detail, tick }: { detail: TaskDetail; tick: number }) {
  const { task, usage, items, sessions, turns } = detail;
  const session = sessions.at(-1)!;
  const [report, setReport] = useState<TaskReport | null>();
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    if (!session.base_commit) return;
    let active = true;
    api.taskReport(task.id).then(r => { if (active) setReport(r); }, () => { if (active) setReport(null); });
    return () => { active = false; };
  }, [task.id, session.base_commit, tick, refresh]);
  // macOS：默认一行（分支 + 改动量），点开再看用量与提交明细
  const [open, setOpen] = useState(!isMacUi());
  const tests = testRuns(items);
  if (!open) {
    const sum = (k: "additions" | "deletions") => (report?.files ?? []).reduce((n, f) => n + f[k], 0);
    return <button type="button" className="summary-pill" data-testid="session-summary-pill" aria-expanded={false} title="展开会话汇总" onClick={() => setOpen(true)}>
      {session.base_commit
        ? <><Icon name="branch" size={14} /><code>{report?.branch ?? session.branch ?? "工作区"}</code></>
        : <><Icon name="list" size={14} /><span>会话汇总</span></>}
      {report && report.files.length > 0 && <><i /><span>{report.files.length} 个文件</span><b className="add">+{sum("additions").toLocaleString()}</b><b className="del">−{sum("deletions").toLocaleString()}</b></>}
      {tests.includes("失败") && <><i /><span className="bad">测试{tests}</span></>}
      <Icon name="chevronDown" size={12} />
    </button>;
  }
  const metrics = [["输入","input"],["其中缓存","cached"],["输出","output"],["调用次数","calls"]] as const;
  return <section className="session-summary" aria-label="会话汇总">
    <header><strong>会话汇总</strong><span className="muted">累计 {turns.length} 回合</span>
      {session.base_commit && <button className="btn ghost icon" aria-label="刷新工作区汇总" onClick={() => setRefresh(x => x + 1)}><Icon name="refresh" size={14} /></button>}
      {isMacUi() && <button className="btn ghost icon" aria-label="收起会话汇总" title="收起" onClick={() => setOpen(false)}><Icon name="chevronDown" size={14} className="flip" /></button>}
    </header>
    {session.base_commit && <div className="report-git">
      <code><Icon name="branch" size={14} /> {report?.branch ?? session.branch ?? "工作区"}</code>
      {report ? <ReportFiles report={report} /> : <span className="muted">{report === null ? "当前工作区不可用" : "读取改动…"}</span>}
    </div>}
    <div className="report-metrics" aria-label="Token 用量">{metrics.map(([label,k]) =>
      <div key={k}>{label}<b>{usage.some(u => u[k] != null) ? usage.reduce((n,u) => n + (u[k] ?? 0), 0).toLocaleString() : "—"}</b></div>)}</div>
    <footer>测试命令 · {tests}{usage.length < turns.length && <span className="muted"> · Token 已上报 {usage.length}/{turns.length} 回合</span>}</footer>
  </section>;
}
