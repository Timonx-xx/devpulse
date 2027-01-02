import { useState } from "react";
import { api, errText, type HookFinding } from "../api";
import type { MergeTargetOption } from "../mergeTarget";
import { getState } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { customDialog } from "./Modals";
import { Select } from "./Select";

/** 合并前是否要走需求偏离检测。个人空间没有关联需求的任务没有可比对的内容，直接普通确认。 */
export async function needsDriftGate(taskId: string, spaceIdHint?: string): Promise<boolean> {
  const { tasks, spaces } = getState();
  const spaceId = tasks.find((t) => t.id === taskId)?.space_id ?? spaceIdHint;
  if (spaces.find((s) => s.id === spaceId)?.kind !== "local") return true;
  return (await api.driftTaskSpecGet(taskId)) !== null;
}

export interface ConfirmMergeOptions {
  currentBranch?: string | null;
  targets?: MergeTargetOption[];
  onTargetChange?: (nextTarget: string) => Promise<HookFinding[]>;
}

function MergeConfirmModal({
  branch,
  initialInto,
  initialFindings,
  opts,
  done,
}: {
  branch: string;
  initialInto: string;
  initialFindings: HookFinding[];
  opts?: ConfirmMergeOptions;
  done: (target: string | null) => void;
}) {
  const [into, setInto] = useState(initialInto);
  const [findings, setFindings] = useState<HookFinding[]>(initialFindings);
  const [checking, setChecking] = useState(false);
  const [checkErr, setCheckErr] = useState<string | null>(null);
  const targets = opts?.targets ?? [];
  const canSwitch = targets.length > 1;
  const currentBranch = opts?.currentBranch ?? null;
  const willSwitch = !!currentBranch && into !== "当前分支" && into !== currentBranch;
  const blocked = findings.some((f) => f.level === "block");
  const alreadyMerged = findings.some((f) => f.rule === "empty");

  const handleSelectTarget = async (next: string) => {
    if (next === into) return;
    setInto(next);
    setCheckErr(null);
    if (!opts?.onTargetChange) return;
    setChecking(true);
    try {
      setFindings(await opts.onTargetChange(next));
    } catch (e) {
      setCheckErr(errText(e));
    } finally {
      setChecking(false);
    }
  };

  return (
    <Dialog
      title={`合并 ${branch} → ${into}`}
      onClose={() => done(null)}
      actions={
        <>
          <button className="btn" onClick={() => done(null)}>取消</button>
          <button
            className={"btn primary" + (blocked ? " danger" : "")}
            autoFocus
            disabled={checking || !!checkErr}
            onClick={() => done(into)}
          >
            {checking ? "检查中…" : blocked ? "仍然合并" : "合并"}
          </button>
        </>
      }
    >
      <div>
        {canSwitch && (
          <div className="merge-target-row">
            <span className="merge-target-label">目标分支</span>
            <Select
              label="合并目标分支"
              icon="branch"
              value={into}
              disabled={checking}
              onChange={(v) => void handleSelectTarget(v)}
              options={targets.map((t) => ({
                value: t.name,
                label: t.name,
                badges: [
                  ...(t.current ? ["当前检出"] : []),
                  ...(t.checkedOutElsewhere ? ["其他工作区使用中"] : []),
                ],
              }))}
            />
          </div>
        )}
        <p>
          {willSwitch
            ? <>将先将项目目录从 <code>{currentBranch}</code> 切到 <code>{into}</code>，再执行 <code>git merge --no-ff {branch}</code>。合并前自动创建撤销点，完成后可一键撤销。</>
            : <>执行 <code>git merge --no-ff {branch}</code>。合并前自动创建撤销点，完成后可一键撤销。</>}
        </p>
        {checkErr ? (
          <p className="bad iconline"><Icon name="x" size={14} />切换目标检查失败：{checkErr}</p>
        ) : checking ? (
          <p className="muted iconline"><span className="spin" />正在检查与 {into} 的合并差异…</p>
        ) : findings.length > 0 ? (
          <ul className="findings">
            {findings.map((f, i) => (
              <li key={i} className={f.level}>
                <Icon name={f.level === "block" ? "x" : "alert"} size={14} />
                {f.message}
              </li>
            ))}
          </ul>
        ) : (
          <p className="ok iconline"><Icon name="checkCircle" />合并前钩子检查通过</p>
        )}
        {alreadyMerged && !checking && !checkErr && (
          <p className="muted">提示：该分支的改动已包含在 <code>{into}</code> 中；如需合入其他分支，可在上方切换目标分支。</p>
        )}
      </div>
    </Dialog>
  );
}

/** 普通合并确认（支持切换目标分支）：取消返回 null，确认返回最终选中的目标分支名。 */
export function confirmMergeWithTarget(
  branch: string,
  into: string,
  findings: HookFinding[],
  opts?: ConfirmMergeOptions,
): Promise<string | null> {
  return customDialog<string | null>((done) => (
    <MergeConfirmModal
      branch={branch}
      initialInto={into}
      initialFindings={findings}
      opts={opts}
      done={done}
    />
  ));
}

/** 普通合并确认：列出合并前钩子的提示，不生成任何文件。 */
export async function confirmMerge(branch: string, into: string, findings: HookFinding[]): Promise<boolean> {
  return (await confirmMergeWithTarget(branch, into, findings)) !== null;
}
