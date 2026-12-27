import { useSyncExternalStore } from "react";
import { api, errText, type OpResult } from "./api";
import { actions, toast } from "./store";

/** Git 操作的执行状态。放在页面之外并按仓库隔离：切走页面或项目再回来，进行中与结果都还在。 */
export type GitOpArgs = { op: string } & Record<string, unknown>;
export interface GitRun {
  label: string;
  args: GitOpArgs;
  phase: "running" | "ok" | "warn" | "error";
  startedAt: number;
  /** 用时（毫秒），结束后才有。 */
  took: number;
  message: string;
  details: string[];
  /** 失败时的处理建议。 */
  hint?: string;
  /** 失败时的 git 原始输出。 */
  raw?: string;
  undoRef?: string | null;
}
export interface GitUndo {
  ref: string;
  label: string;
  restore: boolean;
  branch?: string | null;
  before?: string | null;
  after?: string | null;
}
interface Repo { run?: GitRun; undo?: GitUndo; /** 每次操作结束加一，页面据此重新读取。 */ tick: number }

const EMPTY: Repo = { tick: 0 };
const repos = new Map<string, Repo>();
const subs = new Set<() => void>();
/** 正在显示的仓库；操作结束时若不在眼前，改用通知告知。 */
let visible: string | null = null;

const get = (t: string) => repos.get(t) ?? EMPTY;
function patch(t: string, p: Partial<Repo>) {
  repos.set(t, { ...get(t), ...p });
  subs.forEach((f) => f());
}

export function useGitRepo(target: string): Repo {
  return useSyncExternalStore((cb) => (subs.add(cb), () => subs.delete(cb)), () => get(target));
}
export const setVisibleRepo = (t: string | null) => { visible = t; };
export const dismissRun = (t: string) => { if (get(t).run?.phase !== "running") patch(t, { run: undefined }); };
export const dismissUndo = (t: string) => patch(t, { undo: undefined });

/** 执行一次操作。同一仓库同时只跑一个；需要强制删除时返回结果，由页面确认后再次调用。 */
export async function runGit(target: string, label: string, args: GitOpArgs, projectName?: string): Promise<OpResult | null> {
  if (get(target).run?.phase === "running") return null;
  const startedAt = Date.now();
  const base: GitRun = { label, args, phase: "running", startedAt, took: 0, message: "", details: [] };
  patch(target, { run: base });
  let r: OpResult | null = null;
  let end: GitRun | undefined;
  let undo = get(target).undo;
  try {
    r = await api.gitOp(target, args);
    if (!r.needs_force) {
      if (args.op === "undo" && r.ok) undo = undefined;
      if (r.ok && !undo?.restore && (args.op === "checkout" || args.op === "commit" || args.op === "merge_abort")) {
        undo = undefined;
      }
      if (r.undo_ref) {
        undo = {
          ref: r.undo_ref,
          label,
          restore: args.op === "delete_branch",
          branch: r.undo_branch ?? null,
          before: r.undo_before ?? null,
          after: r.undo_after ?? null,
        };
      }
      end = { ...base, phase: r.ok ? "ok" : "warn", message: r.message, details: r.ok ? r.details ?? [] : r.conflicts, undoRef: r.undo_ref };
    }
  } catch (e) {
    end = { ...base, phase: "error", ...explainGitError(errText(e)) };
  }
  if (end) end.took = Date.now() - startedAt;
  patch(target, { run: end, undo, tick: get(target).tick + 1 });
  if (end?.phase === "ok") actions?.refreshGitMarks?.();
  if (end && visible !== target) {
    const title = projectName ? `${projectName} · ${runTitle(end)}` : runTitle(end);
    toast(title, end.message, end.phase === "ok" ? "success" : end.phase);
  }
  return r;
}

export const runTitle = (r: GitRun) => `${r.label}${{ running: "中", ok: "完成", warn: "：需要处理", error: "失败" }[r.phase]}`;

const SLOW = 15_000;
const NETWORK = new Set(["fetch", "pull", "push"]);

/** 执行期间的实时说明：开始即可见，网络操作超过 15 秒补慢速提示。 */
export function runningHint(args: GitOpArgs, spentMs: number): string {
  const op = String(args.op);
  if (spentMs > SLOW && NETWORK.has(op)) return "仍在等待远程响应，可能是网络较慢或仓库内容较多…";
  switch (op) {
    case "fetch": return "正在连接远程仓库，检查分支与标签更新…";
    case "pull": return "正在从远程拉取并快进更新当前分支…";
    case "push": return "正在向远程仓库推送提交…";
    case "checkout": return "正在切换工作区分支…";
    case "merge": return "正在执行分支合并并检查冲突…";
    case "merge_abort": return "正在中止当前合并并恢复工作区…";
    case "commit": return "正在暂存改动并创建提交…";
    case "undo": return "正在回到撤销点…";
    case "create_branch": return "正在创建新分支…";
    case "delete_branch": return "正在删除分支并保存恢复点…";
    default: return "正在执行 Git 操作，请稍候…";
  }
}

/** 用时：不到 1 秒 / 2.3 秒 / 1 分 5 秒。 */
export function took(ms: number): string {
  if (ms < 1000) return "不到 1 秒";
  if (ms < 59_950) return `${(ms / 1000).toFixed(1)} 秒`;
  const s = Math.round(ms / 1000);
  return `${Math.floor(s / 60)} 分 ${s % 60} 秒`;
}

/** 按 git 的英文输出（后端固定 LC_ALL=C）归纳原因与建议；从上到下取第一条匹配。 */
const REASONS: [RegExp, string, string][] = [
  [/protected branch|GH006|pre-receive hook declined|push declined/i, "远程拒绝了这次推送", "目标可能是受保护分支或未通过仓库规则。请推送到新分支，再到代码平台上发起合并。"],
  [/\(fetch first\)|\(non-fast-forward\)|tip of your current branch is behind/i, "远程有本地还没有的提交", "本地没有新提交时，直接拉取即可；两边都有新提交时，需要先在终端合并或变基，再推送。"],
  [/not possible to fast-forward|diverging branches/i, "本地和远程各有新提交，无法直接快进", "本地内容没有改动。请先在终端合并或变基远程分支，再重试。"],
  [/refusing to merge unrelated histories/i, "本地与远程提交历史不相关，无法直接合并", "请确认远程仓库地址是否正确，或在终端手动处理历史后再重试。"],
  [/would be overwritten by|you have unstaged changes|uncommitted changes/i, "工作区有未提交的改动，已停止操作", "请先提交或暂存当前改动，再重试。"],
  [/no tracking information/i, "当前分支没有上游分支", "先推送一次即可建立与远程的关联。"],
  [/not currently on a branch/i, "当前不在任何分支上", "请先切换到一个本地分支再执行此操作。"],
  [/couldn't find remote ref/i, "远程不存在对应的分支或引用", "请先点击「获取」同步远程分支列表，或确认目标分支名是否正确。"],
  [/index\.lock|cannot lock ref/i, "仓库正被另一个 Git 操作占用", "等它结束后重试。如果没有其他操作，可能是上次异常退出留下了锁文件。"],
  [/host key verification failed/i, "无法确认远程主机的身份", "请在终端连接一次该主机并确认指纹，再重试。"],
  [/permission denied|authentication failed|could not read (username|password)|terminal prompts disabled|invalid credentials|returned error: 40[13]/i, "没有通过远程仓库的身份验证", "请检查本机的 Git 登录凭据、SSH 密钥和仓库权限，再重试。"],
  [/repository .*not found|does not appear to be a git repository|no such remote|no configured push destination|no remote repository specified|returned error: 404/i, "找不到远程仓库", "请检查远程地址是否正确，以及是否有访问权限。"],
  [/could not resolve (host|proxy)|proxy .*failed|connection (refused|reset|timed out|closed)|operation timed out|timed out|failed to connect|couldn't connect|recv failure|network is unreachable|ssl|tls|early eof|hung up|unable to access/i, "连不上远程仓库", "请检查网络、VPN 或代理设置，再重试。"],
  [/remote rejected/i, "远程仓库拒绝了此次更新", "请展开下方原始输出查看具体规则提示，调整后再重试。"],
];

export function explainGitError(text: string): { message: string; hint?: string; raw?: string } {
  const raw = text.replace(/(\w+:\/\/)[^/@\s]+@/g, "$1").trim(); // 不显示地址里的账号与令牌
  const hit = REASONS.find(([re]) => re.test(raw));
  if (hit) return { message: hit[1], hint: hit[2], raw };
  return /^git .* 失败：/s.test(raw) ? { message: "Git 返回了错误", hint: "可展开下方原始输出查看具体报错，排查后点击重试。", raw } : { message: raw };
}
