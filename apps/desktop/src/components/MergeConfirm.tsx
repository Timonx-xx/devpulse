import { api, type HookFinding } from "../api";
import { getState } from "../store";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";

/** 合并前是否要走需求偏离检测。个人空间没有关联需求的任务没有可比对的内容，直接普通确认。 */
export async function needsDriftGate(taskId: string, spaceIdHint?: string): Promise<boolean> {
  const { tasks, spaces } = getState();
  const spaceId = tasks.find((t) => t.id === taskId)?.space_id ?? spaceIdHint;
  if (spaces.find((s) => s.id === spaceId)?.kind !== "local") return true;
  return (await api.driftTaskSpecGet(taskId)) !== null;
}

/** 普通合并确认：列出合并前钩子的提示，不生成任何文件。 */
export function confirmMerge(branch: string, into: string, findings: HookFinding[]): Promise<boolean> {
  const blocked = findings.some((f) => f.level === "block");
  return confirmDialog(
    `合并 ${branch} → ${into}`,
    <div>
      <p>执行 <code>git merge --no-ff {branch}</code>。合并前自动创建撤销点，完成后可一键撤销。</p>
      {findings.length > 0 ? (
        <ul className="findings">{findings.map((f, i) => <li key={i} className={f.level}><Icon name={f.level === "block" ? "x" : "alert"} size={14} />{f.message}</li>)}</ul>
      ) : (
        <p className="ok iconline"><Icon name="checkCircle" />合并前钩子检查通过</p>
      )}
    </div>,
    { okText: blocked ? "仍然合并" : "合并", danger: blocked },
  );
}
