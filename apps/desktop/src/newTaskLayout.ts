import type { Task, TaskBrief, TaskGlance } from "./api";
import { needsConfirmation } from "./taskGroups";

/**
 * 新任务页设计画布等比缩放计算：
 * 以固定设计基准（1280×810 主内容区，内容组基准宽 720px）为参照，
 * 按容器当前宽高取统一缩放系数 s = min(W / BASE_W, H / BASE_H)，
 * 保证 1080p / 1440p / 4K 及窗口缩放下内容组位置、宽占比、间距与字号比例一致；
 * 极小或半屏窄窗保可用缩放下限，必要时收窄逻辑宽度并由外层纵向滚动。
 */
export const NEW_TASK_CANVAS = {
  baseWidth: 1280,
  baseHeight: 810,
  stageWidth: 720,
  minScale: 0.85,
  maxScale: 3.0,
  edgePadX: 16,
  minStageWidth: 320,
  narrowStageThreshold: 580,
} as const;

export interface NewTaskCanvasLayout {
  scale: number;
  stageWidth: number;
  scaledWidth: number;
  narrow: boolean;
  clampedMin: boolean;
}

export function computeNewTaskCanvasLayout(viewportWidth: number, viewportHeight: number): NewTaskCanvasLayout {
  const {
    baseWidth,
    baseHeight,
    stageWidth: baseStageW,
    minScale,
    maxScale,
    edgePadX,
    minStageWidth,
    narrowStageThreshold,
  } = NEW_TASK_CANVAS;

  if (!Number.isFinite(viewportWidth) || !Number.isFinite(viewportHeight) || viewportWidth <= 0 || viewportHeight <= 0) {
    return { scale: 1, stageWidth: baseStageW, scaledWidth: baseStageW, narrow: false, clampedMin: false };
  }

  const rawScale = Math.min(viewportWidth / baseWidth, viewportHeight / baseHeight);
  const clampedMin = rawScale < minScale;
  const scale = Math.round(Math.min(maxScale, Math.max(minScale, rawScale)) * 10000) / 10000;
  const availableW = Math.max(minStageWidth * scale, viewportWidth - edgePadX * 2);
  const maxLogicalStageW = Math.floor(availableW / scale);
  const stageWidth = Math.max(minStageWidth, Math.min(baseStageW, maxLogicalStageW));
  const scaledWidth = Math.round(stageWidth * scale * 100) / 100;

  return {
    scale,
    stageWidth,
    scaledWidth,
    narrow: stageWidth < narrowStageThreshold,
    clampedMin,
  };
}

/** 刚完成任务在冷启动未点开时的待查看窗口（15 分钟）。 */
export const JUST_DONE_WINDOW_MS = 15 * 60 * 1000;
export const MAX_CONTINUABLE_TASKS = 3;

export type ContinuableKind = "confirm" | "uncommitted" | "just_done";

export interface ContinuableTaskItem {
  task: Task;
  kind: ContinuableKind;
  badge: string;
  nextStep: string;
  priority: number;
}

const viewedTasks = new Map<string, number>();

export function markTaskViewed(taskId: string, at = Date.now()) {
  viewedTasks.set(taskId, at);
}

export function resetViewedTasks() {
  viewedTasks.clear();
}

/**
 * 筛选新任务页「可继续」的最近任务：
 * 只保留三类真正需要下一步动作的任务——待确认、有未提交改动、刚完成待查看；
 * 最多返回 3 条，且每条写清明确下一步；无可继续时返回空数组（整块消失）。
 */
export function selectContinuableTasks({
  tasks,
  briefs,
  unread,
  pendingApprovals,
  glances,
  nowMs = Date.now(),
}: {
  tasks: Task[];
  briefs: Record<string, TaskBrief>;
  unread: Record<string, boolean>;
  pendingApprovals?: ReadonlySet<string>;
  glances: Record<string, TaskGlance | null | undefined>;
  nowMs?: number;
}): ContinuableTaskItem[] {
  const result: ContinuableTaskItem[] = [];

  for (const t of tasks) {
    if (t.archived_at || t.status === "active") continue;
    const b = briefs[t.id];
    const g = glances[t.id];
    const hasPendingApproval = Boolean(pendingApprovals?.has(t.id) || b?.turn_status === "waiting_input");
    const isConfirm = hasPendingApproval || needsConfirmation(t, b) || t.status === "attention";
    const uncommittedFiles = g?.files ?? 0;

    if (isConfirm) {
      const nextStep = hasPendingApproval
        ? "等待你审批操作，点击确认后继续"
        : b?.turn_status === "failed"
          ? "上次执行受阻，点击查看原因并重试"
          : "等待你确认方案，点击继续处理";
      result.push({
        task: t,
        kind: "confirm",
        badge: hasPendingApproval ? "待审批" : "待确认",
        nextStep,
        priority: 0,
      });
      continue;
    }

    if (uncommittedFiles > 0) {
      result.push({
        task: t,
        kind: "uncommitted",
        badge: `${uncommittedFiles} 处改动`,
        nextStep: `有 ${uncommittedFiles} 个文件未提交，点击查看并提交`,
        priority: 1,
      });
      continue;
    }

    if (t.status === "done") {
      const finishedAt = b?.ended_at ?? t.last_activity_at ?? t.updated_at ?? 0;
      const viewedAt = viewedTasks.get(t.id) ?? 0;
      const isUnread = Boolean(unread[t.id]);
      const isFreshUnseen = finishedAt > 0 && nowMs - finishedAt <= JUST_DONE_WINDOW_MS && viewedAt < finishedAt;
      if (isUnread || isFreshUnseen) {
        result.push({
          task: t,
          kind: "just_done",
          badge: "刚完成",
          nextStep: "结果已生成，点击查看详情",
          priority: 2,
        });
      }
    }
  }

  result.sort((a, b) => {
    if (a.priority !== b.priority) return a.priority - b.priority;
    return (b.task.last_activity_at ?? b.task.updated_at ?? 0) - (a.task.last_activity_at ?? a.task.updated_at ?? 0);
  });

  return result.slice(0, MAX_CONTINUABLE_TASKS);
}
