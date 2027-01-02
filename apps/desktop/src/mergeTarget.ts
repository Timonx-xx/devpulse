import type { BranchInfo, TaskGlance } from "./api";

const SESSION_PREFIXES = ["hermesh/", "devpulse/", "codex/", "claude/"];

export interface MergeTargetOption {
  name: string;
  current: boolean;
  isDefault: boolean;
  checkedOutElsewhere: boolean;
}

export function isSessionBranchName(name: string): boolean {
  return SESSION_PREFIXES.some((p) => name.startsWith(p));
}

/**
 * 构建合并目标候选分支列表：
 * - 仅包含本地分支，排除源分支自身；
 * - 默认过滤其他会话临时分支（除非其正是当前项目检出分支或用户已指定目标）；
 * - 排序：当前项目检出分支 > main / master > 其他本地分支按最近提交倒序。
 */
export function candidateMergeTargets(
  branches: BranchInfo[],
  sourceBranch?: string | null,
  opts?: { currentBranch?: string | null; preferredTarget?: string | null },
): MergeTargetOption[] {
  const src = sourceBranch?.trim() || null;
  const cur = opts?.currentBranch?.trim() || null;
  const pref = opts?.preferredTarget?.trim() || null;

  const byName = new Map<string, MergeTargetOption & { committedAt: number }>();

  for (const b of branches) {
    if (b.remote) continue;
    const name = b.name.trim();
    if (!name || name === src) continue;
    const isCur = b.current || (cur !== null && name === cur);
    const isPref = pref !== null && name === pref;
    if (isSessionBranchName(name) && !isCur && !isPref) continue;
    byName.set(name, {
      name,
      current: isCur,
      isDefault: name === "main" || name === "master",
      checkedOutElsewhere: !!b.checked_out && !isCur,
      committedAt: b.committed_at ?? 0,
    });
  }

  if (cur && cur !== src && !byName.has(cur)) {
    byName.set(cur, {
      name: cur,
      current: true,
      isDefault: cur === "main" || cur === "master",
      checkedOutElsewhere: false,
      committedAt: Number.MAX_SAFE_INTEGER,
    });
  }
  if (pref && pref !== src && !byName.has(pref)) {
    byName.set(pref, {
      name: pref,
      current: cur === pref,
      isDefault: pref === "main" || pref === "master",
      checkedOutElsewhere: false,
      committedAt: 0,
    });
  }

  return [...byName.values()]
    .sort((a, b) => {
      if (a.current !== b.current) return a.current ? -1 : 1;
      if (a.isDefault !== b.isDefault) return a.isDefault ? -1 : 1;
      if (a.committedAt !== b.committedAt) return b.committedAt - a.committedAt;
      return a.name.localeCompare(b.name);
    })
    .map(({ committedAt: _c, ...rest }) => rest);
}

/**
 * 统一解析任务界面要显示的实际合并目标分支：
 * - 用户显式锁定目标时优先显示锁定目标；
 * - 已合并时显示实际合入分支；
 * - 否则优先项目主目录当前检出分支，其次 glance.target_ref。
 */
export function resolveDisplayMergeTarget(
  glance?: TaskGlance | null,
  checkoutBranch?: string | null,
  sourceBranch?: string | null,
): string | null {
  const src = sourceBranch?.trim() || glance?.branch?.trim() || null;
  const pick = (v?: string | null) => {
    const s = v?.trim();
    return s && s !== src ? s : null;
  };
  if (glance?.target_pinned) {
    return pick(glance.target_ref) ?? pick(checkoutBranch) ?? pick(glance.project_branch);
  }
  if (glance?.git_state === "merged") {
    return pick(glance.merged_into) ?? pick(glance.target_ref) ?? pick(checkoutBranch) ?? pick(glance.project_branch);
  }
  return pick(checkoutBranch) ?? pick(glance?.project_branch) ?? pick(glance?.target_ref);
}
