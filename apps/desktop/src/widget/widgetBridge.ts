/**
 * 主窗口 → Rust → 桌面小组件的状态同步桥：
 * - 复用 store 的完整实时态（进行中步骤、计划爪印进度 3/5、待审批、执行失败、刚完成未读 +add/-del）
 * - 仅在摘要变化时同步，且流式文本 delta 不触发跨窗 IPC，确保平时低耗省电
 * - 待审批 / 失败 / 刚完成等高优提醒立即推送（0ms 延迟），普通步骤 80ms 合并防抖
 */

import { api, type DiffLineTotals, type Task, type TaskBrief, type TaskDetail } from "../api";
import { runningStep } from "../liveStep";
import { phaseLabel, relayPhase, stoppedHint } from "../relayTrack";
import { getState, type Live } from "../store";
import { checklistHeadline, normalizePlanPayload, summarizeChecklist } from "../taskChecklist";
import { acceptanceStatus } from "../acceptance";
import { resolveTaskExecutionView } from "../taskState";
import {
  parseExitCode,
  widgetSnapshotDigest,
  type WidgetSnapshot,
  type WidgetTaskItem,
  type WidgetTaskStatus,
} from "./widgetModel";

export interface WidgetStoreSlice {
  tasks: Task[];
  briefs: Record<string, TaskBrief>;
  details: Record<string, TaskDetail>;
  live: Record<string, Live>;
  diffTotals: Record<string, DiffLineTotals>;
  unread: Record<string, boolean>;
  pendingApprovals: Set<string>;
}

/** 从主 store 切片构建桌面小组件所需快照（纯函数，便于单测）。 */
export function buildWidgetSnapshotFromStore(
  slice: WidgetStoreSlice,
  theme: string,
  nowMs = Date.now(),
): WidgetSnapshot {
  const items: WidgetTaskItem[] = [];

  for (const task of slice.tasks) {
    if (task.archived_at) continue;
    const brief = slice.briefs[task.id];
    const detail = slice.details[task.id];
    const live = slice.live[task.id];
    const session = detail?.sessions[detail.sessions.length - 1] ?? null;
    const lastTurn = detail?.turns[detail.turns.length - 1] ?? null;
    const exec = resolveTaskExecutionView(task, session, lastTurn, live, brief, brief?.acceptance);
    const checked = acceptanceStatus(brief?.acceptance, task.status);
    const verifying = brief?.acceptance?.state === "verifying";

    const engine = brief?.engine || session?.engine || "codex";
    const isBot = engine.startsWith("bot:");
    const isUnread = Boolean(slice.unread[task.id]);
    const relay = brief?.relay ?? null;
    const relayBroken = !!relay && relayPhase(relay) === "broken";
    const latestPendingApproval = detail?.items
      ?.slice()
      .reverse()
      .find((it) => it.kind === "approval_request" && typeof it.payload?.approvalId === "string" && slice.pendingApprovals.has(it.payload.approvalId));
    const quietBotApproval =
      task.status === "active" &&
      Boolean(latestPendingApproval?.payload?.botManaged && latestPendingApproval?.payload?.canBotApprove);
    const hasPendingApproval =
      !relayBroken &&
      !quietBotApproval && (
      slice.pendingApprovals.has(task.id) ||
      brief?.awaiting_confirmation === true ||
      lastTurn?.status === "waiting_input" ||
      session?.status === "waiting_input" ||
      brief?.turn_status === "waiting_input" ||
      task.status === "attention");
    const isFailed =
      !exec.isStopping &&
      !hasPendingApproval &&
      relay?.status !== "running" &&
      (relayBroken || lastTurn?.status === "failed" || brief?.turn_status === "failed");
    const isRunning = !hasPendingApproval && !isFailed && (exec.isActiveOrStopping || verifying || relay?.status === "running");
    const isUnreadDone =
      !hasPendingApproval &&
      !isFailed &&
      !isRunning &&
      isUnread &&
      (task.status === "done" || lastTurn?.status === "completed" || brief?.turn_status === "completed");

    let status: WidgetTaskStatus | null = null;
    if (hasPendingApproval) status = "attention";
    else if (isFailed) status = "failed";
    else if (isRunning) status = "running";
    else if (isUnreadDone) status = "unread";

    if (!status) continue;

    // 计划进度（支持 Codex / ACP / Claude Code 全引擎实时计划）
    let progressDone: number | null = null;
    let progressTotal: number | null = null;
    let planHeadline: string | null = null;
    const planData = normalizePlanPayload(live?.plan);
    if (planData) {
      const summary = summarizeChecklist(planData, status === "running");
      progressDone = summary.completed;
      progressTotal = summary.total;
      planHeadline = checklistHeadline(summary, status === "running");
    }

    // 审批指令摘要或实时一步描述
    let step: string | null = null;
    if (relay && status === "attention" && relay.status === "awaiting") {
      step = stoppedHint(relay);
    } else if (relayBroken && status === "failed") {
      step = `${phaseLabel(relay!)}，${stoppedHint(relay!)}`;
    } else if (status === "attention" && checked && brief?.turn_status !== "waiting_input") {
      step = checked.label;
    } else if (status === "attention") {
      const pendingItem = detail?.items
        ?.slice()
        .reverse()
        .find((it) => it.kind === "approval_request");
      const cmd = pendingItem?.payload?.command ?? pendingItem?.payload?.description ?? pendingItem?.payload?.title;
      step = typeof cmd === "string" && cmd.trim() ? cmd.trim().slice(0, 64) : (isBot ? "等待回复确认" : "等待审批操作");
    } else if (status === "failed") {
      const msg = lastTurn?.failure_message || brief?.failure_message || "执行异常中断";
      step = msg.split(/\r?\n/)[0].trim().slice(0, 72) || "执行异常中断";
    } else if (status === "running") {
      step = (verifying && checked?.label) || runningStep(live) || planHeadline || live?.progress?.label || "正在思考处理…";
    }

    const diff = slice.diffTotals[task.id];
    const additions = diff?.additions ?? brief?.additions ?? null;
    const deletions = diff?.deletions ?? brief?.deletions ?? null;
    const startedAt = live?.progress?.startedAt ?? lastTurn?.started_at ?? brief?.started_at ?? task.last_activity_at;
    const endedAt = lastTurn?.ended_at ?? brief?.ended_at ?? null;
    const exitCode = status === "failed" ? parseExitCode(lastTurn?.failure_message ?? brief?.failure_message) : null;

    items.push({
      id: task.id,
      space_id: task.space_id,
      title: task.title || "未命名任务",
      engine,
      status,
      step,
      started_at: startedAt ?? null,
      ended_at: endedAt,
      progress_done: progressDone,
      progress_total: progressTotal,
      additions,
      deletions,
      files_changed: null,
      exit_code: exitCode,
      is_bot: isBot,
      updated_at: Math.max(task.last_activity_at || 0, task.updated_at || 0),
      relay,
      acceptance: task.status === "stopped" ? null : brief?.acceptance?.headline ?? null,
    });
  }

  items.sort((a, b) => b.updated_at - a.updated_at);
  return {
    theme,
    tasks: items,
    updated_at: nowMs,
  };
}

/** 启动主窗口状态向小组件的节流推送器。 */
export function startWidgetBridge(opts: {
  subscribeStore: (cb: () => void) => () => void;
  subscribeTheme: (cb: () => void) => () => void;
  getTheme: () => string;
}): () => void {
  if (typeof api.widgetPublishSnapshot !== "function") {
    return () => {};
  }

  let lastDigest = "";
  let lastUrgentKey = "";
  let timer: ReturnType<typeof setTimeout> | null = null;
  let stopped = false;

  const publishNow = () => {
    if (stopped) return;
    const st = getState();
    const snap = buildWidgetSnapshotFromStore(st, opts.getTheme());
    const digest = widgetSnapshotDigest(snap);
    if (digest === lastDigest) return;
    lastDigest = digest;
    api.widgetPublishSnapshot?.(snap).catch(() => {});
  };

  const schedule = () => {
    if (stopped) return;
    const st = getState();
    const urgentKey = `${st.pendingApprovals.size}:${Object.keys(st.unread).length}`;
    if (urgentKey !== lastUrgentKey) {
      lastUrgentKey = urgentKey;
      if (timer) {
        clearTimeout(timer);
        timer = null;
      }
      publishNow();
      return;
    }
    if (timer) return;
    timer = setTimeout(() => {
      timer = null;
      publishNow();
    }, 80);
  };

  publishNow();
  const unStore = opts.subscribeStore(schedule);
  const unTheme = opts.subscribeTheme(() => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
    publishNow();
  });

  return () => {
    stopped = true;
    if (timer) clearTimeout(timer);
    unStore();
    unTheme();
  };
}
