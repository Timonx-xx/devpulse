import { useState, type ReactNode } from "react";
import { api, type HookFinding, type TaskDetail } from "../api";
import { toast, toastError } from "../store";
import { DriftPreActionDialog } from "./DriftWidgets";

/** 把任务分支合并到项目目录当前检出的分支：先跑合并前检查，再由用户确认。 */
export function useMergeGate(detail: TaskDetail, onMerged?: (target: string) => void): { open: () => Promise<void>; dialog: ReactNode } {
  const [gate, setGate] = useState<{ target: string; findings: HookFinding[] } | null>(null);
  const { task } = detail;
  const branch = detail.sessions.at(-1)?.branch;
  const project = `project:${task.project_id}`;
  const open = async () => {
    if (!task.project_id || !branch) return;
    try {
      const ov = await api.gitOverview(project, null, 1);
      setGate({ target: ov.status.branch ?? "当前分支", findings: await api.gitPreMergeCheck(project, branch) });
    } catch (e) {
      toastError(e, "合并前检查失败");
    }
  };
  const dialog = gate && task.project_id && branch ? (
    <DriftPreActionDialog
      mode="pre_merge"
      taskId={task.id}
      projectId={task.project_id}
      branch={branch}
      targetBranch={gate.target}
      hookFindings={gate.findings}
      onProceed={async () => {
        const r = await api.gitOp(project, { op: "merge", branch });
        if (r.ok) {
          toast("合并完成", r.message, "success");
          onMerged?.(gate.target);
        } else toast("合并冲突", `${r.message}：${r.conflicts.join(", ")}（可在“代码与分支”中中止或撤销）`, "warn");
      }}
      onClose={() => setGate(null)}
    />
  ) : null;
  return { open, dialog };
}
