import { type GitRun, runningHint, runTitle, took } from "../gitOps";
import { clock, useNow } from "../time";
import { Icon } from "./Icon";

/** 操作状态条：执行中显示进度、当前步骤与已用时间；结束后留在原处说明更新内容或失败原因，并提供撤销/重试。 */
export function GitRunBar({ run, onRetry, onUndo, onClose }: { run: GitRun; onRetry: () => void; onUndo?: () => void; onClose: () => void }) {
  const running = run.phase === "running";
  const spent = Math.max(0, useNow(running) - run.startedAt);
  const msg = running ? runningHint(run.args, spent) : run.message;
  return (
    <div className={"gr " + run.phase} role={run.phase === "error" ? "alert" : "status"} aria-live={run.phase === "error" ? "assertive" : "polite"}>
      {running ? <span className="spin" aria-hidden="true" /> : <Icon name={run.phase === "ok" ? "checkCircle" : "alert"} />}
      <div className="gr-t">
        <p className="gr-head">
          <b>{runTitle(run)}</b>
          {running ? <time aria-hidden="true">已用 {clock(spent)}</time> : <time>用时 {took(run.took)}</time>}
        </p>
        {msg && <p className="gr-m">{msg}</p>}
        {!running && run.hint && <p className="gr-h">{run.hint}</p>}
        {!running && run.details.length > 0 && (
          <ul>{run.details.map((d, i) => <li key={i} title={d}>{d}</li>)}</ul>
        )}
        {!running && run.raw && (
          <details>
            <summary><Icon name="chevron" size={11} className="chev" />Git 原始输出</summary>
            <pre>{run.raw}</pre>
          </details>
        )}
      </div>
      <div className="gr-acts">
        {!running && onUndo && <button className="btn small" onClick={onUndo}>撤销</button>}
        {run.phase === "error" && <button className="btn small" onClick={onRetry}><Icon name="refresh" size={13} />重试</button>}
        {!running && <button className="btn icon ghost mini" title="关闭" aria-label="关闭操作结果" onClick={onClose}><Icon name="x" size={13} /></button>}
      </div>
      {running && <i className="gr-bar" aria-hidden="true" />}
    </div>
  );
}
