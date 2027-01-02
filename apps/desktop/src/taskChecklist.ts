import type { TaskDetail, TurnItem } from "./api";
import type { Live } from "./store";

export type ChecklistStepStatus = "pending" | "in_progress" | "completed" | "skipped" | "failed";

export interface ChecklistStep {
  id: string;
  title: string;
  activeForm?: string;
  status: ChecklistStepStatus;
}

export interface TaskChecklistData {
  steps: ChecklistStep[];
  explanation?: string;
}

export interface ChecklistSummary {
  total: number;
  completed: number;
  inProgress: number;
  failed: number;
  skipped: number;
  pending: number;
  /** 进度百分比 0..100 */
  percent: number;
  activeStep: ChecklistStep | null;
  failedStep: ChecklistStep | null;
  nextPendingStep: ChecklistStep | null;
  state: "running" | "completed" | "failed" | "paused";
}

export interface DockedChecklistState {
  data: TaskChecklistData;
  isLive: boolean;
  /** 切换任务或回合时用于重置默认展开态的稳定标识 */
  scopeKey: string;
  /** 若来源为最新回合的持久化 planSnapshot，记录对应 itemId 供线程内去重 */
  persistedItemId: string | null;
}

export function normalizeStepStatus(raw: unknown): ChecklistStepStatus {
  const s = typeof raw === "string" ? raw.trim() : "";
  switch (s) {
    case "inProgress":
    case "in_progress":
    case "running":
    case "active":
      return "in_progress";
    case "completed":
    case "done":
      return "completed";
    case "skipped":
    case "cancelled":
    case "canceled":
      return "skipped";
    case "failed":
    case "error":
      return "failed";
    default:
      return "pending";
  }
}

/**
 * 将 Codex (`turn/plan/updated` / `planSnapshot`)、ACP (`plan`)、Claude (`TodoWrite` / `TaskCreate`)
 * 以及 `update_steps` 等多源计划载荷归一化为统一的任务进度清单结构。
 */
export function normalizePlanPayload(raw: unknown): TaskChecklistData | null {
  if (!raw) return null;

  let list: unknown[] | null = null;
  let explanation: string | undefined;

  if (Array.isArray(raw)) {
    list = raw;
  } else if (typeof raw === "object") {
    const obj = raw as Record<string, unknown>;
    if (Array.isArray(obj.plan)) list = obj.plan;
    else if (Array.isArray(obj.steps)) list = obj.steps;
    else if (Array.isArray(obj.todos)) list = obj.todos;
    else if (Array.isArray(obj.entries)) list = obj.entries;

    if (typeof obj.explanation === "string" && obj.explanation.trim()) {
      explanation = obj.explanation.trim();
    }
  }

  if (!list || list.length === 0) return null;

  const steps: ChecklistStep[] = [];
  for (let i = 0; i < list.length; i++) {
    const entry = list[i];
    if (!entry || typeof entry !== "object") continue;
    const item = entry as Record<string, unknown>;
    const titleRaw =
      typeof item.step === "string"
        ? item.step
        : typeof item.title === "string"
          ? item.title
          : typeof item.content === "string"
            ? item.content
            : typeof item.subject === "string"
              ? item.subject
              : "";
    const title = titleRaw.trim();
    if (!title) continue;

    const idRaw = typeof item.id === "string" ? item.id.trim() : typeof item.id === "number" ? String(item.id) : "";
    const activeFormRaw = typeof item.activeForm === "string" ? item.activeForm.trim() : "";

    steps.push({
      id: idRaw || String(i + 1),
      title,
      activeForm: activeFormRaw && activeFormRaw !== title ? activeFormRaw : undefined,
      status: normalizeStepStatus(item.status),
    });
  }

  if (steps.length === 0) return null;
  return explanation ? { steps, explanation } : { steps };
}

export function summarizeChecklist(data: TaskChecklistData, isLive: boolean): ChecklistSummary {
  let completed = 0;
  let inProgress = 0;
  let failed = 0;
  let skipped = 0;
  let pending = 0;
  let activeStep: ChecklistStep | null = null;
  let failedStep: ChecklistStep | null = null;
  let nextPendingStep: ChecklistStep | null = null;

  for (const s of data.steps) {
    if (s.status === "completed") {
      completed++;
    } else if (s.status === "in_progress") {
      inProgress++;
      if (!activeStep) activeStep = s;
    } else if (s.status === "failed") {
      failed++;
      if (!failedStep) failedStep = s;
    } else if (s.status === "skipped") {
      skipped++;
    } else {
      pending++;
      if (!nextPendingStep) nextPendingStep = s;
    }
  }

  const total = data.steps.length;
  const settled = completed + skipped;
  const percent = total > 0 ? (settled === total ? 100 : Math.round((completed / total) * 100)) : 0;

  let state: ChecklistSummary["state"];
  if (failed > 0) {
    state = "failed";
  } else if (isLive && (inProgress > 0 || settled < total)) {
    state = "running";
  } else if (total > 0 && settled === total) {
    state = "completed";
  } else {
    state = "paused";
  }

  return {
    total,
    completed,
    inProgress,
    failed,
    skipped,
    pending,
    percent,
    activeStep,
    failedStep,
    nextPendingStep,
    state,
  };
}

/** 折叠态标题摘要文案（对齐 Hermesh 单行紧凑预览）。 */
export function checklistHeadline(summary: ChecklistSummary, isLive: boolean): string {
  if (isLive && summary.activeStep) {
    return summary.activeStep.activeForm ?? summary.activeStep.title;
  }
  if (summary.state === "failed" && summary.failedStep) {
    return summary.failedStep.title;
  }
  if (summary.state === "completed") {
    return "全部步骤已完成";
  }
  if (!isLive && summary.state === "paused") {
    return `结束时完成 ${summary.completed}/${summary.total}`;
  }
  if (isLive && summary.nextPendingStep) {
    return summary.nextPendingStep.title;
  }
  if (summary.nextPendingStep) {
    return summary.nextPendingStep.title;
  }
  return "任务进度";
}

/** 状态角标文案（仅对进行中 / 跳过 / 失败等非默认项显示）。 */
export function stepStatusLabel(status: ChecklistStepStatus): string | null {
  switch (status) {
    case "in_progress":
      return "进行中";
    case "skipped":
      return "已跳过";
    case "failed":
      return "失败";
    default:
      return null;
  }
}

const NON_PLAN_TOOL_KINDS = new Set([
  "execute",
  "read",
  "edit",
  "delete",
  "search",
  "fetch",
  "move",
  "write",
  "shell",
  "command",
  "bash",
]);

function isFullPlanToolCallType(raw: unknown): boolean {
  if (typeof raw !== "string") return false;
  let s = raw.trim();
  if (!s) return false;
  const low = s.toLowerCase();
  for (const prefix of ["run ", "call ", "invoke ", "tool "]) {
    if (low.startsWith(prefix)) {
      s = s.slice(prefix.length).trim();
      break;
    }
  }
  if (!/\s/.test(s)) {
    const doubleIdx = s.lastIndexOf("__");
    if (doubleIdx >= 0) s = s.slice(doubleIdx + 2);
    const sepIdx = Math.max(s.lastIndexOf(":"), s.lastIndexOf("/"), s.lastIndexOf("."));
    if (sepIdx >= 0) s = s.slice(sepIdx + 1);
  }
  const norm = s.trim().toLowerCase().replace(/[-\s]+/g, "_");
  return (
    norm === "update_steps" ||
    norm === "updatesteps" ||
    norm === "update_plan" ||
    norm === "updateplan" ||
    norm === "todowrite" ||
    norm === "todo_write"
  );
}

function extractPlanFromToolCallPayload(payload: Record<string, unknown> | null | undefined): TaskChecklistData | null {
  if (!payload || typeof payload !== "object") return null;
  const kind = typeof payload.kind === "string" ? payload.kind.trim().toLowerCase() : "";
  if (kind && NON_PLAN_TOOL_KINDS.has(kind)) return null;
  const nameCandidates = [payload.name, payload.toolName, payload.type];
  if (!nameCandidates.some(isFullPlanToolCallType)) return null;
  for (const raw of [payload.rawInput, payload.input, payload.arguments]) {
    if (raw && typeof raw === "object") {
      const normalized = normalizePlanPayload(raw);
      if (normalized) return normalized;
    } else if (typeof raw === "string") {
      const trimmed = raw.trim();
      if (trimmed.startsWith("{")) {
        try {
          const parsed = JSON.parse(trimmed);
          const normalized = normalizePlanPayload(parsed);
          if (normalized) return normalized;
        } catch {
          // 忽略非 JSON 字符串
        }
      }
    }
  }
  return null;
}

/**
 * 解析当前任务底部停靠清单（Hermesh 风格：紧贴输入框上方常驻，避免滚动丢进度）。
 * - 实时执行中优先取 `live.plan`（缺省时回填 `detail.live_plan` 内存快照）；
 * - 回合结束后无缝承接最新回合的 `planSnapshot`（全完成时自动折叠为 1 行，未完成/失败时保持展开）；
 * - 若历史 ACP 回合尚未落盘 `planSnapshot`，则兜底读取最新 `update_steps` / `update_plan` / `TodoWrite` 工具调用入参。
 */
export function resolveDockedChecklist(
  detail: TaskDetail | undefined,
  live: Live,
  isLiveTurn: boolean,
): DockedChecklistState | null {
  if (!detail) return null;
  const lastTurn = detail.turns[detail.turns.length - 1];
  const turnKey = lastTurn ? `${detail.task.id}:${lastTurn.id}` : detail.task.id;

  const livePlan = live.plan ?? detail.live_plan ?? null;
  if (isLiveTurn && livePlan) {
    const normalized = normalizePlanPayload(livePlan);
    if (normalized) {
      return {
        data: normalized,
        isLive: true,
        scopeKey: turnKey,
        persistedItemId: null,
      };
    }
  }

  if (!lastTurn) return null;
  let latestSnapshot: TurnItem | null = null;
  for (let i = detail.items.length - 1; i >= 0; i--) {
    const it = detail.items[i];
    if (it.turn_id === lastTurn.id && it.kind === "todo" && it.payload?.type === "planSnapshot") {
      latestSnapshot = it;
      break;
    }
  }
  if (latestSnapshot) {
    const normalized = normalizePlanPayload(latestSnapshot.payload);
    if (normalized) {
      return {
        data: normalized,
        isLive: isLiveTurn,
        scopeKey: turnKey,
        persistedItemId: latestSnapshot.id,
      };
    }
  }

  for (let i = detail.items.length - 1; i >= 0; i--) {
    const it = detail.items[i];
    if (it.turn_id === lastTurn.id && it.kind === "tool_call") {
      const normalized = extractPlanFromToolCallPayload(it.payload);
      if (normalized) {
        return {
          data: normalized,
          isLive: isLiveTurn,
          scopeKey: turnKey,
          persistedItemId: null,
        };
      }
    }
  }
  return null;
}
