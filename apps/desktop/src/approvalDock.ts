import type { EngineSettings, TaskDetail, TaskSecurityPolicy, TurnItem } from "./api";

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

/**
 * 提取当前任务所有尚未处理的活跃审批请求，按回合与条目顺序排列（最新在末尾）。
 * 已处理或已失效的历史审批保留在对话时间线中作为留痕，不进入吸底审批区。
 */
export function resolvePendingApprovals(
  detail: TaskDetail | undefined,
  pending: Set<string>,
): PendingApprovalsView {
  if (!detail || !pending || pending.size === 0) {
    return { items: [], ids: new Set() };
  }

  const resolved = new Set<string>();
  for (const item of detail.items) {
    if (
      item.kind === "notice" &&
      item.payload?.type === "approvalResolved" &&
      typeof item.payload?.approvalId === "string"
    ) {
      resolved.add(item.payload.approvalId);
    }
  }

  const turnOrder = new Map<string, number>();
  detail.turns.forEach((turn, idx) => {
    turnOrder.set(turn.id, turn.ordinal || idx + 1);
  });

  const orderedItems: TurnItem[] = [];
  const seenItemIds = new Set<string>();
  for (const turn of detail.turns) {
    for (const item of detail.items) {
      if (item.turn_id === turn.id && !seenItemIds.has(item.id)) {
        seenItemIds.add(item.id);
        orderedItems.push(item);
      }
    }
  }
  for (const item of detail.items) {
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
    if (resolved.has(approvalId) || !pending.has(approvalId)) continue;
    if (byApprovalId.has(approvalId)) {
      byApprovalId.delete(approvalId);
    }
    byApprovalId.set(approvalId, {
      itemId: item.id,
      turnId: item.turn_id,
      turnOrdinal: turnOrder.get(item.turn_id) ?? 0,
      approvalId,
      payload: item.payload,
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
