import type { EngineSettings, PendingApprovalSnapshot, TaskDetail, TaskSecurityPolicy, TurnItem } from "./api";

export interface PendingApprovalItem {
  itemId: string;
  turnId: string;
  turnOrdinal: number;
  approvalId: string;
  payload: any;
}

export interface PendingApprovalsView {
  /** 按对话时间顺序排列的待审批条目，最后一项始终为最新待审批。 */
  items: PendingApprovalItem[];
  /** 当前挂在底部吸底审批区中的 approvalId 集合（用于在对话流中去重，避免卡在对话中间）。 */
  ids: Set<string>;
}

function payloadFromSnapshot(snap: PendingApprovalSnapshot): any {
  const baseParams = snap.params && typeof snap.params === "object" ? { ...snap.params } : {};
  if (snap.command && !baseParams.command) baseParams.command = snap.command;
  if (snap.reason && !baseParams.reason) baseParams.reason = snap.reason;
  if (snap.grant_root && !baseParams.grantRoot) baseParams.grantRoot = snap.grant_root;
  return {
    type: "approvalRequest",
    approvalId: snap.approval_id,
    method: snap.method,
    botManaged: Boolean(snap.bot_managed),
    canBotApprove: Boolean(snap.can_bot_approve),
    approvalLocation: snap.approval_location ?? (snap.can_bot_approve ? "desktop_or_bot" : "desktop_only"),
    dangerous: Boolean(snap.dangerous),
    dangerReason: snap.danger_reason ?? null,
    params: baseParams,
  };
}

function mergeSnapshotIntoPayload(payload: any, snap?: PendingApprovalSnapshot): any {
  if (!snap) return payload;
  const mergedParams = {
    ...(snap.params && typeof snap.params === "object" ? snap.params : {}),
    ...(payload?.params && typeof payload.params === "object" ? payload.params : {}),
  };
  if (snap.command && !mergedParams.command) mergedParams.command = snap.command;
  if (snap.reason && !mergedParams.reason) mergedParams.reason = snap.reason;
  if (snap.grant_root && !mergedParams.grantRoot) mergedParams.grantRoot = snap.grant_root;
  return {
    ...payload,
    method: payload?.method || snap.method,
    botManaged: payload?.botManaged ?? Boolean(snap.bot_managed),
    canBotApprove: payload?.canBotApprove ?? Boolean(snap.can_bot_approve),
    approvalLocation: payload?.approvalLocation ?? snap.approval_location ?? undefined,
    dangerous: payload?.dangerous ?? Boolean(snap.dangerous),
    dangerReason: payload?.dangerReason ?? snap.danger_reason ?? null,
    params: mergedParams,
  };
}

/** 统一提取审批卡的操作摘要文本（兼容 Codex / ACP / Claude Code）。 */
export function approvalSummaryText(payload: any): string {
  const params = payload?.params ?? {};
  const direct = params.command ?? params?.toolCall?.title ?? payload?.command;
  if (typeof direct === "string" && direct.trim()) return direct.trim();
  if (payload?.method?.includes("fileChange")) return "请求修改文件";
  if (payload?.method === "item/permissions/requestApproval") return "请求额外权限";
  if (payload?.method === "claude/can_use_tool") return "请求调用工具";
  if (payload?.method === "session/request_permission") return "请求执行受限操作";
  return "请求操作确认";
}

/**
 * 提取当前任务所有尚未处理的活跃审批请求，按回合与条目顺序排列（最新在末尾）。
 * 同时融合前端实时 `pending` 集合与后端 `detail.pending_approvals` 内存态快照，
 * 避免漏接事件或刷新覆盖导致待处理审批卡不可见；已处理的历史审批保留在对话时间线中作为留痕。
 */
export function resolvePendingApprovals(
  detail: TaskDetail | undefined,
  pending?: ReadonlySet<string>,
): PendingApprovalsView {
  if (!detail) {
    return { items: [], ids: new Set() };
  }

  const snapshots = Array.isArray(detail.pending_approvals) ? detail.pending_approvals : [];
  const snapshotById = new Map<string, PendingApprovalSnapshot>();
  const activeIds = new Set<string>(pending ?? []);
  for (const snap of snapshots) {
    if (snap && typeof snap.approval_id === "string" && snap.approval_id) {
      snapshotById.set(snap.approval_id, snap);
      activeIds.add(snap.approval_id);
    }
  }
  if (activeIds.size === 0) {
    return { items: [], ids: new Set() };
  }

  const resolved = new Set<string>();
  const allItems = Array.isArray(detail.items) ? detail.items : [];
  const allTurns = Array.isArray(detail.turns) ? detail.turns : [];
  for (const item of allItems) {
    if (
      item.kind === "notice" &&
      item.payload?.type === "approvalResolved" &&
      typeof item.payload?.approvalId === "string"
    ) {
      resolved.add(item.payload.approvalId);
    }
  }

  const turnOrder = new Map<string, number>();
  allTurns.forEach((turn, idx) => {
    turnOrder.set(turn.id, turn.ordinal || idx + 1);
  });

  const orderedItems: TurnItem[] = [];
  const seenItemIds = new Set<string>();
  for (const turn of allTurns) {
    for (const item of allItems) {
      if (item.turn_id === turn.id && !seenItemIds.has(item.id)) {
        seenItemIds.add(item.id);
        orderedItems.push(item);
      }
    }
  }
  for (const item of allItems) {
    if (!seenItemIds.has(item.id)) {
      seenItemIds.add(item.id);
      orderedItems.push(item);
    }
  }

  // 若同一 approvalId 重复出现，保留最新位置
  const byApprovalId = new Map<string, PendingApprovalItem>();
  for (const item of orderedItems) {
    if (item.kind !== "approval_request") continue;
    const approvalId = item.payload?.approvalId;
    if (typeof approvalId !== "string" || !approvalId) continue;
    if (resolved.has(approvalId) || !activeIds.has(approvalId)) continue;
    if (byApprovalId.has(approvalId)) {
      byApprovalId.delete(approvalId);
    }
    byApprovalId.set(approvalId, {
      itemId: item.id,
      turnId: item.turn_id,
      turnOrdinal: turnOrder.get(item.turn_id) ?? 0,
      approvalId,
      payload: mergeSnapshotIntoPayload(item.payload, snapshotById.get(approvalId)),
    });
  }

  // 兜底：后端内存已有活跃审批但 detail.items 尚未落盘/同步到对应条目时，仍直接展示审批卡
  for (const snap of snapshots) {
    if (!snap?.approval_id || resolved.has(snap.approval_id) || byApprovalId.has(snap.approval_id)) continue;
    byApprovalId.set(snap.approval_id, {
      itemId: `live:${snap.approval_id}`,
      turnId: snap.turn_id,
      turnOrdinal: turnOrder.get(snap.turn_id) ?? allTurns.length,
      approvalId: snap.approval_id,
      payload: payloadFromSnapshot(snap),
    });
  }

  const items = Array.from(byApprovalId.values());
  return {
    items,
    ids: new Set(items.map((x) => x.approvalId)),
  };
}

export interface SecurityPolicyOption {
  value: TaskSecurityPolicy;
  label: string;
  hint: string;
}

export const SECURITY_POLICY_OPTIONS: readonly SecurityPolicyOption[] = [
  {
    value: "read_only",
    label: "只读",
    hint: "仅查阅分析代码，禁止修改文件与写操作",
  },
  {
    value: "supervised",
    label: "每次询问",
    hint: "每条命令和每次改动都先询问你",
  },
  {
    value: "auto",
    label: "工作区自动",
    hint: "工作区内自动执行，联网或越界时询问",
  },
  {
    value: "full_access",
    label: "全部允许",
    hint: "不询问且不限沙箱，仅在可信环境使用",
  },
];

export function securityPolicyLabel(policy: TaskSecurityPolicy): string {
  return SECURITY_POLICY_OPTIONS.find((o) => o.value === policy)?.label ?? "工作区自动";
}

/**
 * 解析当前对话生效的安全策略：
 * 1. 优先取本对话显式保存的 `detail.security_policy`；
 * 2. 若未显式设置且当前处于只读分析阶段（如飞书只读分析或「先看方案」），显示「只读」；
 * 3. 否则继承全局默认权限 `settings.mode`（默认 `auto`；私人 Bot 发起且未在桌面手动覆盖时，不继承全局 `full_access`，回落 `auto`）。
 */
export function resolveEffectiveTaskPolicy(
  detail: (Pick<TaskDetail, "security_policy"> & Partial<Pick<TaskDetail, "source">>) | undefined,
  inAnalysisPhase: boolean,
  globalMode: EngineSettings["mode"] | undefined,
): TaskSecurityPolicy {
  const explicit = detail?.security_policy;
  if (explicit === "read_only" || explicit === "supervised" || explicit === "auto" || explicit === "full_access") {
    return explicit;
  }
  if (inAnalysisPhase) return "read_only";
  if (globalMode === "supervised" || globalMode === "auto" || globalMode === "full_access") {
    if (globalMode === "full_access" && detail?.source?.kind === "private_bot") {
      return "auto";
    }
    return globalMode;
  }
  return "auto";
}
