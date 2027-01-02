import { acceptanceFindings } from "../acceptance";
import { useState, type ReactNode } from "react";
import { api, type HookFinding, type TaskDetail } from "../api";
import { raceOpen, settleRace } from "../race";
import { toast, toastError } from "../store";
import { DriftPreActionDialog } from "./DriftWidgets";
import { confirmMerge, needsDriftGate } from "./MergeConfirm";

/** 把任务分支合并到项目目录当前检出的分支：先跑合并前检查，个人空间无需求走普通确认，其余走偏离门禁。 */
export function useMergeGate(detail: TaskDetail, onMerged?: (target: string) => void): { open: () => Promise<void>; dialog: ReactNode } {
  const [gate, setGate] = useState<{ target: string; findings: HookFinding[] } | null>(null);
  const { task } = detail;
  const branch = detail.sessions.at(-1)?.branch;
  const project = `project:${task.project_id}`;
  const runMerge = async (target: string) => {
    if (!branch) return;
    const r = await api.gitOp(project, { op: "merge", branch });
    if (r.ok) {
      toast("合并完成", r.message, "success");
      onMerged?.(target);
      // 从任务页直接合并也算选定胜者，与赛马栏走同一条收尾
      const lane = (await Promise.resolve(api.raceMemberships?.()).catch(() => undefined))?.[task.id];
      if (lane && raceOpen(lane.status)) await settleRace(lane.race_id, task.id, { target: target === "当前分支" ? null : target, undoRef: r.undo_ref ?? null });
    } else toast("合并冲突", `${r.message}：${r.conflicts.join(", ")}（可在“代码与分支”中中止或撤销）`, "warn");
  };
  const open = async () => {
    if (!task.project_id || !branch) return;
    let target = "当前分支";
    let findings: HookFinding[] = [];
    try {
      const ov = await api.gitOverview(project, null, 1);
      target = ov.status.branch ?? "当前分支";
      findings = [...await api.gitPreMergeCheck(project, branch), ...acceptanceFindings(task.id)];
      if (await needsDriftGate(task.id, task.space_id)) {
        setGate({ target, findings });
        return;
      }
      if (!(await confirmMerge(branch, target, findings))) return;
    } catch (e) {
      toastError(e, "合并前检查失败");
      return;
    }
    await runMerge(target).catch((e) => toastError(e, "合并失败"));
  };
  const dialog = gate && task.project_id && branch ? (
    <DriftPreActionDialog
      mode="pre_merge"
      taskId={task.id}
      projectId={task.project_id}
      branch={branch}
      targetBranch={gate.target}
      hookFindings={gate.findings}
      onProceed={() => runMerge(gate.target)}
      onClose={() => setGate(null)}
    />
  ) : null;
  return { open, dialog };
}
