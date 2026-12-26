import type { Session, Task, TaskBrief, Turn } from "./api";
import type { Live } from "./store";

export interface TaskExecutionView {
  /** 终止指令已发出且尚未完成回收结算 */
  isStopping: boolean;
  /** 进入终止中态时冻结计时的时间戳（毫秒） */
  frozenAt: number | null;
  /** 存在活跃中的回合或会话（终态/归档任务恒为 false） */
  isRunning: boolean;
  /** 处于 0 回合准备/启动阶段（终态/归档任务恒为 false，防止已停任务继续读秒） */
  isPreparing: boolean;
  /** 顶栏/主区/输入框是否应展示活跃或终止中态 */
  isActiveOrStopping: boolean;
  /** 计时器是否允许继续每秒读秒（终止中或终态立即冻结） */
  shouldTick: boolean;
  /** 顶部/右侧/列表/悬浮卡同源统一状态文案 */
  statusLabel: string;
}

export function isTerminalTask(task: Pick<Task, "status" | "archived_at">): boolean {
  return !!task.archived_at || task.status === "stopped" || task.status === "done";
}

export function isTaskStopping(task: Pick<Task, "status" | "archived_at">, live?: Live | null): boolean {
  return !isTerminalTask(task) && live?.progress?.stage === "stopping";
}

export function frozenAtOf(task: Pick<Task, "status" | "archived_at">, live?: Live | null): number | null {
  if (!isTaskStopping(task, live)) return null;
  return live?.progress?.frozenAt ?? live?.progress?.lastActivityAt ?? null;
}

export function resolveTaskExecutionView(
  task: Pick<Task, "status" | "archived_at">,
  session?: Pick<Session, "status"> | null,
  lastTurn?: Pick<Turn, "status"> | null,
  live?: Live | null,
  brief?: Pick<TaskBrief, "turn_status"> | null,
): TaskExecutionView {
  const terminal = isTerminalTask(task);
  const isStopping = !terminal && live?.progress?.stage === "stopping";
  const frozenAt = isStopping ? (live?.progress?.frozenAt ?? live?.progress?.lastActivityAt ?? null) : null;

  const hasLiveTurn =
    !terminal &&
    (lastTurn?.status === "running" || lastTurn?.status === "waiting_input" || lastTurn?.status === "queued");
  const hasLiveSession = !terminal && (session?.status === "running" || session?.status === "waiting_input");
  const isRunning = !terminal && (hasLiveTurn || hasLiveSession);
  const isPreparing =
    !terminal &&
    !isRunning &&
    ((task.status === "active" && !lastTurn) ||
      (!!live?.progress && !["done", "stopped"].includes(live.progress.stage)));
  const isActiveOrStopping = isStopping || isRunning || isPreparing;
  const shouldTick = isActiveOrStopping && !isStopping;

  let statusLabel: string;
  if (task.archived_at) {
    statusLabel = "已归档";
  } else if (task.status === "stopped") {
    statusLabel = "已停止";
  } else if (task.status === "done") {
    statusLabel = "已完成";
  } else if (isStopping) {
    statusLabel = "终止中";
  } else if (lastTurn?.status === "failed" || brief?.turn_status === "failed") {
    statusLabel = "执行失败";
  } else if (
    lastTurn?.status === "waiting_input" ||
    session?.status === "waiting_input" ||
    brief?.turn_status === "waiting_input"
  ) {
    statusLabel = "等待审批";
  } else if (task.status === "attention") {
    statusLabel = "待处理";
  } else {
    statusLabel = "进行中";
  }

  return {
    isStopping,
    frozenAt,
    isRunning,
    isPreparing,
    isActiveOrStopping,
    shouldTick,
    statusLabel,
  };
}
