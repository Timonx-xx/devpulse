import { acceptanceFindings } from "../acceptance";
import { useState, type ReactNode } from "react";
import { api, type HookFinding, type TaskDetail } from "../api";
import { candidateMergeTargets, type MergeTargetOption } from "../mergeTarget";
import { raceOpen, settleRace } from "../race";
import { toast, toastError } from "../store";
import { DriftPreActionDialog } from "./DriftWidgets";
import { confirmMergeWithTarget, needsDriftGate } from "./MergeConfirm";

/** 把任务分支合并到选定目标分支（默认项目当前检出分支或任务记忆的目标分支）：支持弹窗内切换目标分支。 */
export function useMergeGate(
  detail: TaskDetail,
  onMerged?: (target: string) => void,
  preferredTarget?: string | null,
): { open: (overrideTarget?: string | null) => Promise<void>; dialog: ReactNode } {
  const [gate, setGate] = useState<{
    target: string;
    currentBranch: string | null;
    targets: MergeTargetOption[];
    findings: HookFinding[];
  } | null>(null);
  const { task } = detail;
  const branch = detail.sessions.at(-1)?.branch;
  const project = `project:${task.project_id}`;

  const fetchFindings = async (target: string, currentBranch: string | null): Promise<HookFinding[]> => {
    if (!branch) return [];
    const targetArg = target && target !== "当前分支" && target !== currentBranch ? target : undefined;
    return [
      ...(await api.gitPreMergeCheck(project, branch, targetArg)),
      ...acceptanceFindings(task.id),
    ];
  };

  const runMerge = async (target: string, currentBranch: string | null) => {
    if (!branch) return;
    const op: Record<string, unknown> = { op: "merge", branch };
    if (target && target !== "当前分支" && target !== currentBranch) {
      op.target_branch = target;
    }
    const r = await api.gitOp(project, op);
    if (r.ok) {
      toast("合并完成", r.message, "success");
      if (target && target !== "当前分支" && typeof api.taskSetMergeTarget === "function") {
        void Promise.resolve(api.taskSetMergeTarget(task.id, target)).catch(() => {});
      }
      onMerged?.(target);
      // 从任务页直接合并也算选定胜者，与赛马栏走同一条收尾
      const lane = (await Promise.resolve(api.raceMemberships?.()).catch(() => undefined))?.[task.id];
      if (lane && raceOpen(lane.status)) {
        await settleRace(lane.race_id, task.id, {
          target: target === "当前分支" ? null : target,
          undoRef: r.undo_ref ?? null,
        });
      }
    } else {
      toast("合并冲突", `${r.message}：${r.conflicts.join(", ")}（可在“代码与分支”中中止或撤销）`, "warn");
    }
  };

  const open = async (overrideTarget?: string | null) => {
    if (!task.project_id || !branch) return;
    let currentBranch: string | null = null;
    let targets: MergeTargetOption[] = [];
    let target = "当前分支";
    let findings: HookFinding[] = [];
    try {
      const ov = await api.gitOverview(project, null, 1);
      currentBranch = ov?.status?.branch ?? null;
      const desired = overrideTarget?.trim() || preferredTarget?.trim() || null;
      targets = candidateMergeTargets(ov?.branches ?? [], branch, {
        currentBranch,
        preferredTarget: desired,
      });
      if (desired && targets.some((t) => t.name === desired)) {
        target = desired;
      } else {
        target = currentBranch ?? targets[0]?.name ?? "当前分支";
      }
      findings = await fetchFindings(target, currentBranch);
      if (await needsDriftGate(task.id, task.space_id)) {
        setGate({ target, currentBranch, targets, findings });
        return;
      }
      const chosen = await confirmMergeWithTarget(branch, target, findings, {
        currentBranch,
        targets,
        onTargetChange: (nextTarget) => fetchFindings(nextTarget, currentBranch),
      });
      if (!chosen) return;
      target = chosen;
    } catch (e) {
      toastError(e, "合并前检查失败");
      return;
    }
    await runMerge(target, currentBranch).catch((e) => toastError(e, "合并失败"));
  };

  const dialog = gate && task.project_id && branch ? (
    <DriftPreActionDialog
      mode="pre_merge"
      taskId={task.id}
      projectId={task.project_id}
      branch={branch}
      targetBranch={gate.target}
      targetOptions={gate.targets}
      currentBranch={gate.currentBranch}
      hookFindings={gate.findings}
      onChangeTargetBranch={async (nextTarget) => {
        const nextFindings = await fetchFindings(nextTarget, gate.currentBranch);
        setGate((cur) => (cur ? { ...cur, target: nextTarget, findings: nextFindings } : cur));
        return nextFindings;
      }}
      onProceed={(_msg, chosenTarget) => runMerge(chosenTarget ?? gate.target, gate.currentBranch)}
      onClose={() => setGate(null)}
    />
  ) : null;
  return { open, dialog };
}
