import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type TaskStatus = "active" | "attention" | "done";
export type ItemKind =
  | "user_message" | "agent_message" | "reasoning" | "command" | "tool_call"
  | "file_change" | "todo" | "approval_request" | "error" | "notice";

export interface Task {
  id: string; space_id: string; project_id: string | null; title: string;
  title_source: "auto" | "user"; status: TaskStatus; scratch: boolean; pinned: boolean;
  archived_at: number | null; last_activity_at: number; created_at: number; updated_at: number;
  rev: number; origin_device: string;
}
export interface Session {
  id: string; task_id: string; engine: string; engine_thread_id: string | null; exec_device: string;
  workspace_mode: "worktree" | "in_place" | "scratch_dir"; cwd: string | null; branch: string | null;
  base_commit: string | null; status: "idle" | "running" | "waiting_input" | "crashed" | "closed";
  created_at: number; updated_at: number; rev: number;
}
export interface Turn {
  id: string; session_id: string; ordinal: number; intent: string;
  status: "queued" | "running" | "waiting_input" | "completed" | "failed" | "interrupted";
  prompt: string; engine_turn_id: string | null; failure_kind: string | null; failure_message: string | null;
  started_at: number | null; ended_at: number | null; created_at: number;
}
export interface TurnItem {
  id: string; session_id: string; turn_id: string; seq: number; kind: ItemKind; payload: any; created_at: number;
}
export interface TaskDetail { task: Task; sessions: Session[]; turns: Turn[]; items: TurnItem[] }
export interface ProjectView {
  id: string; space_id: string; name: string; remote_url: string | null; created_at: number;
  updated_at: number; rev: number; local_path: string | null;
}
export interface FileStat { path: string; status: string; additions: number; deletions: number; binary: boolean }
export interface CodexProbe {
  found: boolean; binary_path: string | null; native: boolean; version: string | null; app_server_ok: boolean;
  account_type: string | null; plan_type: string | null; logged_in: boolean; error: string | null; elapsed_ms: number;
}
export interface EngineSettings { mode: "supervised" | "auto" | "full_access"; model: string | null; extra_instructions: string | null }
export interface BranchInfo {
  name: string; remote: boolean; current: boolean; upstream: string | null; ahead: number; behind: number;
  head: string; subject: string; committed_at: number;
}
export interface CommitInfo { hash: string; short: string; parents: string[]; author: string; committed_at: number; subject: string; refs: string[] }
export interface RepoStatus {
  branch: string | null; head: string | null; upstream: string | null; ahead: number; behind: number;
  staged: number; unstaged: number; untracked: number; conflicted: string[]; merging: boolean; files: [string, string][];
}
export interface GitOverview { path: string; status: RepoStatus; branches: BranchInfo[]; commits: CommitInfo[] }
export interface OpResult { needs_force: boolean; ok: boolean; message: string; undo_ref: string | null; conflicts: string[] }
export interface HookFinding { level: "warn" | "block"; rule: string; message: string }
export interface DocsState { has_docs_dir: boolean; has_overview: boolean; has_changelog: boolean; has_agents_md: boolean; files: string[] }
export interface HubState { url: string | null; connected: boolean; user: any }
export interface SyncStatus {
  enabled: boolean; target: string | null; device_name: string; last_ok_at: number | null; last_error: string | null;
  devices: Record<string, { seq: number; name: string; last_push_at: number }>;
}
export interface SyncReport { pushed: number; applied: number; kept_local: number; rejected: number; warnings: string[] }
export interface AppInfo { version: string; device_id: string; data_dir: string; os: string }

export type EngineEvent =
  | { type: "task_updated"; task: Task }
  | { type: "task_removed"; task_id: string }
  | { type: "session_updated"; task_id: string; session: Session }
  | { type: "turn_updated"; task_id: string; turn: Turn }
  | { type: "item_appended"; task_id: string; item: TurnItem }
  | { type: "item_live"; task_id: string; turn_id: string; item: any }
  | { type: "delta"; task_id: string; turn_id: string; item_id: string; kind: string; delta: string }
  | { type: "plan_updated"; task_id: string; turn_id: string; plan: any }
  | { type: "diff_updated"; task_id: string; turn_id: string }
  | { type: "notify"; task_id: string; title: string; body: string; level: string }
  | { type: "engine_status"; running: boolean; message: string | null };

export const api = {
  appInfo: () => invoke<AppInfo>("app_info"),
  codexProbe: () => invoke<CodexProbe>("codex_probe"),
  getSettings: () => invoke<EngineSettings>("get_settings"),
  saveSettings: (settings: EngineSettings) => invoke<void>("save_settings", { settings }),
  basePrompt: () => invoke<string>("base_prompt"),
  listProjects: () => invoke<ProjectView[]>("list_projects"),
  addProject: (path: string) => invoke<ProjectView>("add_project", { path }),
  removeProject: (id: string) => invoke<void>("remove_project", { id }),
  projectDocs: (id: string) => invoke<DocsState>("project_docs", { id }),
  readDoc: (id: string, path: string) => invoke<string>("read_doc", { id, path }),
  scaffoldDocs: (id: string) => invoke<string[]>("scaffold_docs", { id }),
  listTasks: () => invoke<Task[]>("list_tasks"),
  taskDetail: (id: string) => invoke<TaskDetail>("task_detail", { id }),
  createTask: (input: { title?: string | null; project_id?: string | null; scratch?: boolean; in_place?: boolean }, prompt: string) =>
    invoke<TaskDetail>("create_task", { input, prompt }),
  dispatch: (taskId: string, text: string, intent?: string) => invoke<Turn>("dispatch", { taskId, input: { text, intent } }),
  interrupt: (taskId: string) => invoke<void>("interrupt", { taskId }),
  respondApproval: (approvalId: string, decision: string) => invoke<void>("respond_approval", { approvalId, decision }),
  pendingApprovals: () => invoke<string[]>("pending_approvals"),
  updateTask: (id: string, update: Record<string, unknown>) => invoke<Task>("update_task", { id, update }),
  deleteTask: (id: string) => invoke<string | null>("delete_task", { id }),
  diffStat: (taskId: string) => invoke<FileStat[]>("diff_stat", { taskId }),
  diffFile: (taskId: string, path: string) => invoke<string>("diff_file", { taskId, path }),
  gitOverview: (target: string, rev?: string | null, limit?: number) => invoke<GitOverview>("git_overview", { target, rev, limit }),
  gitPreMergeCheck: (target: string, branch: string) => invoke<HookFinding[]>("git_pre_merge_check", { target, branch }),
  gitOp: (target: string, op: Record<string, unknown>) => invoke<OpResult>("git_op", { target, op }),
  gitCommitDiff: (target: string, hash: string) => invoke<string>("git_commit_diff", { target, hash }),
  syncStatus: () => invoke<SyncStatus>("sync_status"),
  syncConfigure: (url: string, name: string) => invoke<void>("sync_configure", { url, name }),
  syncDisable: () => invoke<void>("sync_disable"),
  syncNow: () => invoke<SyncReport | null>("sync_now"),
  hubState: () => invoke<HubState>("hub_state"),
  hubAuth: (url: string, kind: string, body: Record<string, unknown>) => invoke<HubState>("hub_auth", { url, kind, body }),
  hubLogout: () => invoke<void>("hub_logout"),
  hub: <T = any>(method: string, path: string, body?: unknown) => invoke<T>("hub_request", { method, path, body }),
};

export function onEngineEvent(cb: (e: EngineEvent) => void): Promise<UnlistenFn> {
  return listen<EngineEvent>("dp-event", (ev) => cb(ev.payload));
}

export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object" && "message" in e) return String((e as any).message);
  return JSON.stringify(e);
}

export function timeAgo(ms: number): string {
  const d = Date.now() - ms;
  if (d < 60_000) return "刚刚";
  if (d < 3_600_000) return `${Math.floor(d / 60_000)} 分钟前`;
  if (d < 86_400_000) return `${Math.floor(d / 3_600_000)} 小时前`;
  return `${Math.floor(d / 86_400_000)} 天前`;
}
