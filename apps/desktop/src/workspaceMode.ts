import type { ProjectView, Session, WorktreePreflight } from "./api";
import { toast } from "./store";

const PROTECTED_EXACT = new Set([
  "main",
  "master",
  "develop",
  "dev",
  "prod",
  "production",
  "trunk",
  "staging",
]);

const PROTECTED_PREFIXES = ["release/", "release-", "hotfix/", "prod/", "production/"];

export function isProtectedBranch(branch?: string | null): boolean {
  const clean = branch?.trim();
  if (!clean) return false;
  const low = clean.toLowerCase();
  return PROTECTED_EXACT.has(low) || PROTECTED_PREFIXES.some((p) => low.startsWith(p));
}

export function branchProtectionNotice(branch?: string | null): {
  protectedBranch: boolean;
  notice: string;
} {
  const clean = branch?.trim() || null;
  const protectedBranch = isProtectedBranch(clean);
  if (clean && protectedBranch) {
    return {
      protectedBranch: true,
      notice: `分支保护提醒：当前直接在受保护分支「${clean}」的原项目目录修改（无独立工作区隔离）；严禁擅自切/删分支、git push 或改写历史，建议先切出开发分支或在提交前逐项核对改动。`,
    };
  }
  if (clean) {
    return {
      protectedBranch: false,
      notice: `分支保护提醒：当前直接在原项目目录的「${clean}」分支修改，与你本地工作区共用文件；Agent 已被约束严禁擅自切/合/删分支或 git push，提交前请核对改动。`,
    };
  }
  return {
    protectedBranch: false,
    notice: "目录保护提醒：当前直接在原项目目录修改（无独立工作区隔离）；Agent 已被约束严禁擅自切分支或执行破坏性 Git 操作，修改后请及时核对文件变更。",
  };
}

export function workspaceModeLabel(
  mode: Session["workspace_mode"],
  degraded = false,
): string {
  switch (mode) {
    case "remote_bot": return "外部执行（不占本机工作区）";
    case "worktree":
      return "隔离工作区";
    case "in_place":
      return degraded ? "直接改原目录（已自动降级）" : "直接改原项目目录";
    case "empty_dir":
      return "空工作区（免仓库）";
    case "scratch_dir":
      return "临时目录";
  }
}

export function preflightRawLines(pf?: WorktreePreflight | null): string[] {
  if (!pf) return [];
  const lines: string[] = [];
  for (const c of pf.checks ?? []) {
    if (!c.ok) {
      lines.push(`${c.label}：${c.detail}`);
      if (c.raw_error) lines.push(c.raw_error);
    }
  }
  if (pf.raw_error && !lines.includes(pf.raw_error)) {
    lines.push(pf.raw_error);
  }
  for (const s of pf.suggestions ?? []) {
    lines.push(`建议：${s}`);
  }
  return lines;
}

/** 绑定/添加本地目录后的显性反馈：若独立工作区预检不通过，绝不静默，明确告知已默认降级为直接改原目录。 */
export function notifyProjectBindResult(
  project: ProjectView,
  opts?: { action?: "add" | "bind"; suffix?: string },
) {
  const pf = project.worktree_preflight;
  const action = opts?.action ?? "bind";
  if (pf && !pf.supported) {
    const reason = pf.reason?.trim() || "当前目录暂不支持建立独立工作区";
    const branchPart = pf.current_branch ? `（当前分支：${pf.current_branch}，已保留分支保护提示）` : "（已保留目录保护提示）";
    toast(
      action === "add" ? "已添加项目，默认直接改原目录" : "已绑定目录，默认直接改原目录",
      `${project.name}：${reason}${branchPart}`,
      "warn",
    );
    return;
  }
  const title = action === "add" ? "已添加项目" : "已绑定本地代码目录";
  const body = opts?.suffix
    ? `${project.name}（${opts.suffix}）`
    : action === "bind" && project.local_path
      ? `${project.name} → ${project.local_path}`
      : project.name;
  toast(title, body, "success");
}
