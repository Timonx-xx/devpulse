import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export type TaskStatus = "active" | "attention" | "stopped" | "done";
export type ItemKind =
  | "user_message" | "agent_message" | "reasoning" | "command" | "tool_call"
  | "file_change" | "todo" | "approval_request" | "error" | "notice";

/** 从备份重建团队中心的结果；新密码只返回这一次。 */
export interface HubRestoreResult {
  accounts: { username: string; display_name: string; role: string; password: string }[];
  switched: boolean; url: string; snapshot_at: number;
}
export interface Task {
  id: string; space_id: string; project_id: string | null; title: string;
  title_source: "auto" | "user"; status: TaskStatus; scratch: boolean; pinned: boolean;
  archived_at: number | null; last_activity_at: number; created_at: number; updated_at: number;
  rev: number; origin_device: string;
}
export interface Session {
  id: string; task_id: string; engine: string; engine_thread_id: string | null; exec_device: string;
  workspace_mode: "remote_bot" | "worktree" | "in_place" | "scratch_dir" | "empty_dir"; cwd: string | null; branch: string | null;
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
export type KbCategory = "rule" | "sop" | "decision" | "architecture" | "pitfall" | "contract" | "guide";
export type KbPolicy = "priority" | "normal" | "demoted" | "search_only";
export interface KbRoot { path: string; kind: "docs" | "ai" | string; scope: string }
/** 知识库条目（docs/ 与根/子项目 .ai/ 下的一篇 Markdown）。 */
/** Apifox 接口条目的结构化信息；`module` 以 `/` 开头表示按路径推断。 */
export interface KbApi { method: string; path: string; name: string; module: string }
export interface KbEntry {
  path: string; root: string; source_kind: string; scope: string;
  title: string; category: KbCategory; policy: KbPolicy; weight: number;
  tags: string[]; covers: string[]; inferred: boolean; description?: string; summary: string; updated_at: number; verified: string | null;
  freshness: { state: "fresh" | "stale" | "unlinked" | "unknown"; changed: string[] };
  api: KbApi | null;
}
/** 知识库健康度，字段含义见 Rust 侧 kb_health.rs。 */
export interface KbHealth {
  total: number; api_entries: number;
  categories: { category: KbCategory; count: number; stale: number }[];
  fresh: number; stale: number; unlinked: number; unknown: number;
  modules: { name: string; paths: string[]; docs: number; stale: number }[] | null;
  refs: { path: string; title: string; category: KbCategory; uses: number; links: number }[];
  unreferenced: number;
  long_docs: { path: string; title: string; tokens: number; limit: number; bytes: number; reason: "budget" | "read" | "skipped" }[];
  indexability_issues?: { path: string; title: string; reason: "generic_title" | "duplicate_title" | "missing_headings" | string; detail: string }[];
}
export interface KbHit { path: string; line: number | null; snippet: string; title?: string; category?: KbCategory }
export interface KbSnapshot {
  docs: DocsState;
  entries: KbEntry[];
  cached: boolean;
  refreshing: boolean;
  freshness_ready: boolean;
  processed: number;
  total: number;
}
export interface KbFreshnessUpdate {
  path: string;
  freshness: KbEntry["freshness"];
}
export interface KbProgressEvent {
  project_id: string;
  extra_project_ids: string[];
  env_key?: string | null;
  stage: "indexed" | "freshness" | "done" | "error";
  processed: number;
  total: number;
  freshness_ready: boolean;
  docs?: DocsState;
  entries?: KbEntry[];
  updates?: KbFreshnessUpdate[];
  message?: string;
}
export interface KnowledgeManifestItem {
  path: string;
  title: string;
  category: string;
  policy: string;
  layer: "L0" | "L1" | string;
  mode: "full" | "partial_pointer" | "pointer_degraded" | "index" | string;
  guardrail: boolean;
  manual: boolean;
  stale: boolean;
  estimated_tokens: number;
  full_tokens: number;
  summary: string;
}
export type ExplorerTier = "native_explorer" | "guided_explorer" | "repo_free";
export type TaskProfile = "locate" | "small_edit" | "standard_edit" | "knowledge_qa" | "requirement_split";
export type RuleArbitrationMode = "trust_native" | "devpulse_first" | "granular";

export interface IgnoredConflictEntry {
  key: string;
  label: string;
  winner_path?: string | null;
  loser_path?: string | null;
}

export interface RuleResolutionEntry {
  slot: string;
  kind: "dedup_skipped" | "conflict_overridden" | "readonly_suspended" | string;
  winner_layer: string;
  winner_label: string;
  winner_source_path?: string | null;
  overridden_label: string;
  overridden_source_path?: string | null;
  saved_tokens: number;
  overridable: boolean;
  flipped?: boolean;
  conflict_key?: string | null;
  winner_raw_path?: string | null;
  overridden_raw_path?: string | null;
  disable_target_kind?: "skill_path" | "rule_path" | "mcp_name" | "mcp_path" | string | null;
  disable_target_value?: string | null;
}

export interface NativeTaxSummary {
  rules_tokens: number;
  skills_dir_tokens: number;
  mcp_schema_tokens: number;
  total_tokens: number;
  rules_count: number;
  skills_count: number;
  mcp_count: number;
  has_unknown_mcp: boolean;
  recommend_slim: boolean;
}

export interface AgentCapabilityTier {
  tier: "hard_isolation" | "soft_suppression" | "readonly_only" | string;
  badge: string;
  can_toggle_skills: boolean;
  can_toggle_mcp: boolean;
  note: string;
}

export interface NativeRuleItem {
  path: string;
  raw_path: string;
  layer: "user_global" | "project_root" | "project_subdir" | "plugin" | string;
  trigger: "always_on" | "on_demand" | string;
  bytes: number;
  estimated_tokens: number;
  modified_ms: number;
  truncation_warning?: string | null;
  actually_loaded: boolean;
  content_hash: string;
  overridden?: boolean;
}

export interface NativeSkillItem {
  name: string;
  description: string;
  path: string;
  raw_path: string;
  source: "project_dir" | "project_manifest" | "user_global" | "plugin_bundled" | "shadowed" | string;
  shadowed_by?: string | null;
  dir_tokens: number;
  body_tokens: number;
  native_enabled: boolean;
  effective_enabled: boolean;
  overridden: boolean;
}

export interface NativeMcpView {
  name: string;
  source: string;
  source_path: string;
  raw_source_path?: string;
  transport: "http" | "stdio" | "unknown" | string;
  sanitized_target: string;
  target_key: string;
  env_keys: string[];
  header_keys: string[];
  tools_count?: number | null;
  tools_unknown: boolean;
  confirmed_readonly: boolean;
  estimated_schema_tokens: number;
  native_enabled: boolean;
  effective_enabled: boolean;
  overridden: boolean;
}

export interface NativeConflictItem {
  area: "rules" | "skills" | "mcp";
  kind: string;
  title: string;
  winner: string;
  winner_path?: string | null;
  loser: string;
  loser_path?: string | null;
  advice: string;
  conflict_key?: string | null;
  disable_target_kind?: "skill_path" | "rule_path" | "mcp_name" | "mcp_path" | string | null;
  disable_target_value?: string | null;
}

export interface AgentNativeProfile {
  agent_id: string;
  project_id?: string | null;
  watch_fingerprint: string;
  capability: AgentCapabilityTier;
  rules: NativeRuleItem[];
  skills: NativeSkillItem[];
  mcps: NativeMcpView[];
  stale_override_skills?: string[];
  stale_override_mcps?: string[];
  total_rules_tokens: number;
  total_skills_dir_tokens: number;
  total_mcp_schema_tokens: number;
  has_unknown_mcp_tools: boolean;
  scanned_at_ms: number;
  conflicts?: NativeConflictItem[];
}

export interface AgentOverrideScope {
  disabled_skills: string[];
  disabled_skill_paths?: string[];
  disabled_rule_paths?: string[];
  disabled_mcps: string[];
  disabled_mcp_paths?: string[];
  readonly_marked_mcps: string[];
  arbitration_mode?: RuleArbitrationMode | null;
  slot_overrides: Record<string, string>;
  ignored_conflicts?: IgnoredConflictEntry[];
}

export interface AgentExtensionOverrides {
  global: Record<string, AgentOverrideScope>;
  projects: Record<string, Record<string, AgentOverrideScope>>;
}

export interface CollapsedBucket {
  label: string;
  prefix: string;
  kind: "changes" | "archive" | "apifox" | "directory" | "other" | string;
  count: number;
  sample_titles?: string[];
}

export interface KnowledgeManifest {
  total_kb_entries: number;
  l0_count: number;
  l0_tokens: number;
  l0_degraded_count: number;
  l1_count: number;
  l1_tokens: number;
  guardrail_count: number;
  injected_count: number;
  injected_tokens: number;
  full_corpus_tokens: number;
  saved_percent: number;
  l0_budget: number;
  l1_budget: number;
  total_budget: number;
  skipped_low_relevance: number;
  items: KnowledgeManifestItem[];
  l2_expanded_paths?: string[];
  agent_tier?: ExplorerTier | string;
  task_profile?: TaskProfile | string;
  profile_overridden?: boolean;
  system_prompt_tokens?: number;
  mcp_mounted?: string[];
  mcp_schema_tokens?: number;
  native_dedup_paths?: string[];
  native_dedup_saved_tokens?: number;
  l1_hit_paths?: string[];
  arbitration_mode?: RuleArbitrationMode;
  native_prefix_estimated_tokens?: number;
  native_tax?: NativeTaxSummary;
  resolutions?: RuleResolutionEntry[];
  ignored_conflicts?: IgnoredConflictEntry[];
  disabled_native_extensions?: string[];
  plugin_injected_tokens?: number;
  plugin_degraded_count?: number;
  index_mode?: "static_index" | string;
  collapsed_count?: number;
  collapsed_buckets?: CollapsedBucket[];
}
export interface TaskKbPrefs {
  pinned: string[];
  excluded: string[];
  task_profile?: TaskProfile | null;
  slot_overrides?: Record<string, string>;
}
export interface KbQaCitation {
  path: string; title: string; category: string; policy: string; stale: boolean;
  reason: "manual" | "focus" | "search" | "relevant" | "selected" | "overview" | string;
}
export interface KbQaContext { total_entries: number; citations: KbQaCitation[]; context_markdown: string }
export interface QaAgentInfo {
  id: string; name: string; available: boolean; binary_path: string | null; detail: string; supports_model: boolean;
}
export interface QaUsage {
  calls: number;
  input: number;
  cached: number;
  output: number;
  reasoning: number;
  total: number;
}
export interface KbQaStartResult {
  qa_id: string; agent: string; model: string | null; citations: KbQaCitation[]; total_entries: number;
  thread_id?: string | null;
}
export type KbQaEvent =
  | { type: "started"; qa_id: string; agent: string; model: string | null; citations: KbQaCitation[]; total_entries: number; thread_id?: string | null }
  | { type: "status"; qa_id: string; text: string }
  | { type: "delta"; qa_id: string; kind: "agent" | "reasoning" | string; delta: string }
  | { type: "done"; qa_id: string; status: "completed" | "interrupted" | "failed" | string; error: string | null; usage?: QaUsage | null };

/** 任务最新会话与最新回合摘要。 */
export interface TaskSource {
  kind: keyof typeof import("./taskSource").sourceLabels;
  name?: string | null;
  group?: string | null;
  capsule_id?: string | null;
  capsule_no?: number | null;
  space_id?: string | null;
}
export interface DiffLineTotals {
  additions: number;
  deletions: number;
}
export interface TaskBrief {
  awaiting_confirmation?: boolean;
  source?: TaskSource | null;
  task_id: string; engine: string; model: string | null; exec_device: string; branch: string | null; turns: number;
  turn_status: Turn["status"] | null; started_at: number | null; ended_at: number | null; failure_message: string | null;
  additions?: number | null;
  deletions?: number | null;
  /** 进行中或刚跑完的接力，仅本机任务有。 */
  relay?: RelayBrief | null;
  /** 核验状态，仅本机开了核验的任务有。 */
  acceptance?: AcceptanceBrief | null;
}
export type AcceptanceState = "running" | "verifying" | "gap" | "passed" | "accepted";
/** `headline` 是各处共用的结论文案；`stale` 为通过之后内容又变过。 */
export interface AcceptanceBrief { state: AcceptanceState; stale: boolean; headline: string; total: number; ok: number; gaps: number }
export type AcceptanceItemKind = "feature" | "ui" | "platform" | "git" | "release" | "scope";
export type AcceptanceDecision = "tested" | "waived" | "dropped";
export interface AcceptanceItem {
  id: string; ordinal: number; quote: string; text: string; kind: AcceptanceItemKind; platform: string | null; required: boolean;
  passed: boolean | null; reason: string; evidence: { code: string[]; tests: string[]; note: string };
  decision: AcceptanceDecision | "deferred" | null; origin_item_id: string | null;
  standing: "pending" | "gap" | "passed" | "tested" | "waived" | "deferred" | "dropped";
}
/** 项目里的未完成项；只在本机显示。 */
export type OpenAcceptanceItem = Omit<AcceptanceItem, "standing"> & { task_id: string; task_title: string };
export interface NewAcceptanceItem { text: string; kind: AcceptanceItemKind; platform?: string | null; required: boolean }
/** 一次核验的整体事实；`waiting` 说明命令为什么没有运行。 */
export interface AcceptanceReport {
  tree: string; commands: RelayVerifyRun["results"]; cases: number | null; mutated: string[]; skips: string[];
  waiting: "commands" | "scripts" | "approval" | "disk" | "unsupported" | null; scripts: string[]; truncated: string[];
  review: "done" | "failed" | "unavailable" | "skipped" | null; reviewer: string | null; review_note: string; blocked: boolean; at: number;
}
export interface AcceptanceView {
  task_id: string; state: AcceptanceState; note: string; drafting: boolean; stale: boolean; report: AcceptanceReport;
  headline: string; tally: { total: number; ok: number; waived: number; deferred: number; gaps: number }; items: AcceptanceItem[]; missing: string[];
}
/** 派活时打开核验：`criteria` 为关联需求的验收标准，`carry` 为带入的未完成项。 */
export interface AcceptanceOptions { criteria?: AcceptanceCriterion[]; carry?: string[] }
export interface RelayBriefLeg { role: RelayRole; engine: string; status: RelayLeg["status"] }
/** 接力进度摘要，概览与小组件用；`held` 为全自动在当前棒停下。 */
export interface RelayBrief { status: "running" | "awaiting" | "done"; current: number; held: boolean; failure: string | null; legs: RelayBriefLeg[] }
/** 任务工作区一瞥；commits 为基线之后的提交数，为 0 时 last_commit 是基线侧提交。 */
export type TaskGitState = "clean" | "dirty" | "unpushed" | "pushed" | "merged";
export interface TaskGitMark {
  state: TaskGitState;
  branch?: string | null;
  target_ref?: string | null;
  dirty_files?: number;
  commits_ahead?: number;
}
export interface TaskReport { branch: string | null; files: FileStat[]; commits: CommitInfo[]; truncated: boolean }
export interface FoundRepo { path: string; name: string; branch: string | null; last_used_at: number; added: boolean }
export interface RepoScanReport { repos: FoundRepo[]; scanned_dirs: number; denied: number; truncated: boolean; cancelled: boolean }
export interface TaskGlance {
  branch: string | null;
  files: number;
  additions: number;
  deletions: number;
  commits: number;
  last_commit: CommitInfo | null;
  dirty_files?: number;
  commits_ahead?: number;
  target_ref?: string | null;
  project_branch?: string | null;
  target_pinned?: boolean;
  merged_into?: string | null;
  git_state?: TaskGitState;
}
/** 一个回合的 Token；cached 含在 input 内，reasoning 含在 output 内；last_context/peak_context 为单次调用上下文占用（仅账单展示，不做闸门）。 */
export interface TurnUsage {
  turn_id: string;
  model: string | null;
  effort: string | null;
  input: number;
  cached: number;
  output: number;
  reasoning: number;
  total: number;
  calls?: number;
  last_context?: number;
  peak_context?: number;
  context_window?: number | null;
}
export interface ModelInfo { id: string; name: string; description: string; efforts: { id: string; description: string }[]; default_effort: string | null; images: boolean; is_default: boolean }
export interface Attachment { name: string; path: string; kind: "image" | "file"; size: number }
export interface AgentQuotaWindow {
  group: string | null;
  minutes: number;
  used_percent: number;
  left_percent: number;
  resets_at: number | null;
}
export type QuotaStatus = "ok" | "stale" | "not_yet" | "no_compliant_query" | "unsupported" | "error";
export interface AgentQuotaCard {
  agent: string;
  name: string;
  plan: string | null;
  allowed: boolean | null;
  reached: string | null;
  status: QuotaStatus;
  error: string | null;
  windows: AgentQuotaWindow[];
  credits_unlimited: boolean;
  credits: string | null;
  resets: number;
  observed_at: number | null;
}
export interface TurnActivity {
  /** `turn` 为任务回合，其余为辅助调用（只计 Token）。 */
  purpose: string;
  task_id: string;
  project_id: string | null;
  /** 同仓项目共用的分组键，与 `UsageFilter.project` 一致。 */
  project_key: string | null;
  engine: string;
  exec_device: string;
  task_status: TaskStatus | "deleted";
  status: Turn["status"];
  created_at: number;
  started_at: number | null;
  ended_at: number | null;
  usage: TurnUsage | null;
}
/** `input = fresh + cache_read + cache_write`，`total = input + output`，推理含在输出内；空值表示上游没有上报。 */
export interface UsageSum {
  total: number;
  input: number;
  fresh: number;
  cache_read: number | null;
  cache_write: number | null;
  /** 命中率分母：上报了缓存读取的输入合计。 */
  cache_base: number;
  output: number;
  reasoning: number;
  requests: number;
  requests_estimated: boolean;
  tasks: number;
  turns: number;
  turns_ended: number;
  turns_recorded: number;
  completed: number;
  failed: number;
  interrupted: number;
  busy_ms: number;
}
export interface UsageFilter {
  engine: string | null;
  /** 项目分组键；空串为无项目。 */
  project: string | null;
  space: string | null;
  purpose: string | null;
}
export interface UsageQuery {
  /** 各柱的毫秒边界，n 根柱有 n+1 个。 */
  edges: number[];
  previous: [number, number] | null;
  filter: UsageFilter;
}
export interface UsageModelRow {
  vendor: string;
  model: string;
  name: string;
  raw_ids: string[];
  /** 空串为未上报。 */
  effort: string;
  effort_requested: boolean;
  sum: UsageSum;
}
export interface UsageProjectRef { key: string; name: string }
export interface UsageProjectRow extends UsageProjectRef { sum: UsageSum }
export interface UsageGroupRow { key: string; sum: UsageSum }
export interface UsageTaskRow { task_id: string | null; title: string; sum: UsageSum }
export interface UsageStats {
  sum: UsageSum;
  previous: UsageSum | null;
  buckets: number[];
  models: UsageModelRow[];
  projects: UsageProjectRow[];
  engines: UsageGroupRow[];
  purposes: UsageGroupRow[];
  tasks: UsageTaskRow[];
  /** 全部历史的每日 Token，本地日期升序。 */
  days: [string, number][];
  /** 台账中出现过的全部项目，按首次出现排序。 */
  directory: UsageProjectRef[];
  spaces: string[];
  first_at: number | null;
  foreign_turns: number;
}
export interface UsageCommitCount { count: number; partial: boolean; failed: string[] }
export interface Space {
  id: string;
  kind: "local" | "team";
  name: string;
  hub_url: string | null;
  team_id?: string | null;
  created_at: number;
  updated_at: number;
  rev: number;
}
export interface HubSpaceState {
  space_id: string;
  team_id: string | null;
  name: string;
  url: string;
  connected: boolean;
  user: any;
  require_commit_hook?: boolean;
  personal?: boolean;
}
export interface TeamActivityItem {
  id: string;
  kind: "capsule" | "claim" | "intake" | "pool" | "kb" | string;
  ref_id: string;
  badge: string;
  title: string;
  summary: string;
  status: string;
  source_kind?: string;
  actor_id?: string;
  actor_name: string;
  from_user?: string | null;
  to_user?: string | null;
  related_to_me?: boolean;
  project_id: string | null;
  project_name: string | null;
  source_url: string | null;
  at: number;
}
export interface HubKbSyncReport {
  created: number;
  updated: number;
  unchanged: number;
  pruned: number;
  prune_skipped?: number;
  blocked_sensitive: string[];
  envs?: { env_key: string; branch_name: string; head_commit: string; status: string }[];
  skipped_non_ff?: { env_key: string; branch_name: string; expected_head?: string | null; reason: string }[];
}
export interface HubProjectEnv {
  project_id: string;
  env_key: string;
  label: string;
  branch_name: string;
  state: "candidate" | "active";
  is_default: boolean;
  mapping_version: number;
  sync_seq: number;
  sort_order: number;
  head_commit: string | null;
  head_commit_at: number | null;
  doc_count: number;
  last_synced_at: number | null;
  last_synced_by: string | null;
  updated_at: number;
}
export interface HubProjectEnvsResponse {
  project_id: string;
  default_env_key: string;
  can_manage: boolean;
  active_envs: HubProjectEnv[];
  candidate_envs: HubProjectEnv[];
}
export interface HubStreamStatus {
  space_id: string;
  mode: "sse" | "polling" | "reconnecting" | "disconnected" | "expired" | string;
  connected: boolean;
  last_seq: number;
  error: string | null;
}
export type HubEventPayload =
  | {
      kind: "event";
      space_id: string;
      space_name: string;
      event: { seq: number; kind: string; ref_id: string | null; title: string; body: string; created_at: number };
    }
  | {
      kind: "signal";
      space_id: string;
      topic: "tasks.updated" | "projects.updated" | "contacts.updated" | "capsules.updated" | "kb.updated" | string;
      project_ids: string[];
      actor_id: string;
    }
  | {
      kind: "stream_status";
      space_id: string;
      mode: HubStreamStatus["mode"];
      connected: boolean;
      last_seq: number;
      error: string | null;
    };
export interface HubProject {
  id: string;
  slug: string;
  name: string;
  repo_key: string | null;
  sanitized_remote: string | null;
  visibility: "private" | "team";
  drift_policy?: "warn_confirm" | "block";
  allow_unpushed_patch?: boolean;
  /** 群里 @多人时拆成协作单；旧团队中心不返回，此时不显示相关入口。 */
  multi_assignee_enabled?: boolean;
  archived_at: number | null;
  created_by: string;
  created_at: number;
  updated_at: number;
  my_role: "maintainer" | "developer" | null;
  is_member: boolean;
  member_count: number;
  default_env_key?: string;
  active_env_count?: number;
}
export interface HubProjectMember {
  user_id: string;
  username: string;
  display_name: string;
  role: string;
  project_role: "maintainer" | "developer";
  added_at: number;
  disabled: boolean;
}
/** 共享中心条目 */
export interface StoreItem {
  id: string; kind: "rule" | "skill" | "mcp" | "plugin"; scope: "general" | "project"; project_id: string | null; project_name: string | null;
  slug: string; name: string; summary: string; author_id: string; author_name: string; author_active: boolean; forked_credit: string | null;
  latest_version: number; agents: string[] | null; has_script: boolean; status: "listed" | "withdrawn" | "removed"; security: boolean;
  status_reason: string | null; recommended: boolean; created_at: number; updated_at: number; can_edit: boolean; can_moderate: boolean;
}
/** `scan` 为空表示这一版发布时还没有扫描。 */
export interface StoreVersion { version: number; digest: string; changelog: string; published_at: number; published_by?: string; scan?: StoreScanReport["findings"] | null }
export interface StoreManifest { agents: string[]; files: { path: string; script: boolean; sha256: string; size: number }[]; format: number; kind: string; mcp?: StoreMcp }
/** MCP 模板只有变量名，没有存放值的字段。 */
export interface StoreMcpVar { key: string; note: string; required: boolean }
export interface StoreMcp { transport: "stdio" | "http"; command: string; args: string[]; url: string; env: StoreMcpVar[]; headers: StoreMcpVar[] }
export interface StoreImportedMcp {
  name: string; template: StoreMcp;
}
export interface StoreScanMetadata { name?: string; summary?: string; slug?: string; changelog?: string }
export interface StoreScanReport {
  findings: { severity: "block" | "warning"; code: string; location: string; message: string }[];
  warning_digest: string | null;
}
export interface StoreInspection { manifest: StoreManifest; report: StoreScanReport }
/** `content` 为 Base64 */
export interface StoreFile { path: string; content: string; exec?: boolean; script?: boolean }
/** 本机扫描到的规则或技能；`raw_path` 只用于读取正文，不上传。 */
export interface StoreLocalItem {
  kind: "rule" | "skill" | "mcp"; agents: string[]; source: "user" | "project"; name: string; description: string;
  path: string; raw_path: string; bytes: number; blocked: string | null; mcp: StoreMcp | null;
}
export type JobStatus = "running" | "completed" | "failed" | "stopped";
/** Agent 在本机启动的一条命令或子智能体。 */
export interface TaskJob {
  id: string; task_id: string; session_id: string; turn_id: string;
  kind: string; title: string; command: string;
  /** 已脱离回合在后台运行 */
  background: boolean;
  status: JobStatus; exit_code: number | null; started_at: number; ended_at: number | null;
}
export interface JobOutput { job: TaskJob; text: string; truncated: boolean }
export interface TaskHighlight {
  id: string;
  task_id: string;
  turn_id: string;
  item_id: string;
  turn_ordinal: number;
  source_role: "user" | "agent";
  agent_id: string | null;
  quote: string;
  prefix: string;
  suffix: string;
  start_offset: number;
  end_offset: number;
  color: string;
  created_at: number;
}
export interface NewTaskHighlight {
  task_id: string;
  turn_id: string;
  item_id: string;
  turn_ordinal: number;
  source_role: "user" | "agent";
  agent_id?: string | null;
  quote: string;
  prefix?: string;
  suffix?: string;
  start_offset?: number;
  end_offset?: number;
  color?: string;
}
/** 独立工作区（git worktree）单维度预检明细（仅本机）。 */
export interface WorktreePreflightCheck {
  id: "worktree_support" | "lock_files" | "permissions" | "disk_space" | string;
  label: string;
  ok: boolean;
  detail: string;
  raw_error?: string | null;
}

/** 绑定目录与建任务兜底的独立工作区预检报告（仅本机）。 */
export interface WorktreePreflight {
  supported: boolean;
  recommended_mode: "worktree" | "in_place" | "scratch_dir" | "empty_dir";
  reason?: string | null;
  raw_error?: string | null;
  suggestions?: string[];
  checks?: WorktreePreflightCheck[];
  current_branch?: string | null;
  protected_branch?: boolean;
  branch_protection_notice?: string | null;
  checked_at: number;
}

/** 会话由隔离工作区自动降级为直接改原目录时的显性说明（仅本机）。 */
export interface WorkspaceFallbackInfo {
  source: "bind_preflight" | "task_preflight" | "runtime_fallback" | string;
  reason: string;
  raw_error?: string | null;
  branch?: string | null;
  protected_branch?: boolean;
  branch_protection_notice: string;
  occurred_at: number;
}

/** 分叉来源：首条消息沿用其 Agent 模型与强度 */
export interface TaskFork { source_task_id: string; source_title: string; source_engine: string; model: string | null; effort: string | null }
/** 单对话安全策略（对标 Hermesh：只读 / 每次询问 / 工作区自动 / 全部允许） */
export type TaskSecurityPolicy = "read_only" | "supervised" | "auto" | "full_access";
export interface TaskLiveProgress {
  stage: string;
  label: string;
  model?: string | null;
  effort?: string | null;
  started_at: number;
  last_activity_at: number;
  frozen_at?: number | null;
}
export interface PendingApprovalSnapshot {
  approval_id: string;
  turn_id: string;
  method: string;
  command?: string | null;
  reason?: string | null;
  grant_root?: string | null;
  dangerous?: boolean;
  danger_reason?: string | null;
  bot_managed?: boolean;
  can_bot_approve?: boolean;
  approval_location?: string | null;
  params?: any;
}
export interface TaskDetail {
  source?: TaskSource | null;
  fork?: TaskFork | null;
  workspace_fallback?: WorkspaceFallbackInfo | null;
  security_policy?: TaskSecurityPolicy | null;
  live_progress?: TaskLiveProgress | null;
  live_plan?: unknown | null;
  pending_approvals?: PendingApprovalSnapshot[];
  task: Task;
  sessions: Session[];
  turns: Turn[];
  items: TurnItem[];
  usage: TurnUsage[];
}
export interface ProjectView {
  id: string; space_id: string; name: string; remote_url: string | null;
  hub_project_id?: string | null;
  hub_slug?: string | null;
  created_at: number; updated_at: number; rev: number; local_path: string | null;
  /** 绑定目录预检决定的本机默认工作区模式 */
  default_workspace_mode?: "worktree" | "in_place" | null;
  /** 最近一次独立工作区预检报告 */
  worktree_preflight?: WorktreePreflight | null;
  /** 与其同属一个项目的团队项目 ID（仅项目列表返回） */
  group_id?: string | null;
  /** 已并入本项目的旧项目 ID（仅项目列表返回） */
  merged_ids?: string[];
}
export interface FileStat { path: string; status: string; additions: number; deletions: number; binary: boolean }
/** `unavailable`：超时、进程未就绪等没探测成的情况，登录状态未知。 */
export type ProbeState = "ready" | "not_logged_in" | "not_found" | "unavailable";
export interface CodexProbe {
  state?: ProbeState;
  found: boolean; binary_path: string | null; native: boolean; version: string | null; app_server_ok: boolean;
  account_type: string | null; plan_type: string | null; logged_in: boolean; error: string | null; elapsed_ms: number;
}
export type AgentDriver = "external_bot" | "codex_app_server" | "claude_stream" | "grok_stream" | "acp";

export interface AgentConfig {
  id: string;
  name: string;
  vendor: string;
  builtin: boolean;
  enabled: boolean;
  driver: AgentDriver;
  explorer_tier?: ExplorerTier | null;
  command: string | null;
  args: string[];
  default_model: string | null;
  default_effort: string | null;
  custom_models: string[];
}

export interface AgentDiscovery {
  id: string;
  name: string;
  vendor: string;
  driver: AgentDriver;
  driver_label: string;
  explorer_tier?: ExplorerTier;
  builtin: boolean;
  enabled: boolean;
  found: boolean;
  binary_path: string | null;
  command: string | null;
  args: string[];
  version: string | null;
  install_hint: string;
  login_hint: string;
  /** 未安装时的补充说明，例如只装了同名桌面应用 */
  note?: string | null;
  default_model: string | null;
  default_effort: string | null;
  custom_models: string[];
}

export interface ResolvedCoAuthor {
  agent_id: string;
  model: string | null;
  matched_key: string | null;
  display_name: string;
  email: string;
  trailer: string;
}

export interface CodexConfigContextLine {
  line_no: number;
  text: string;
  is_error_line: boolean;
}

export interface CodexConfigIssue {
  key_path: string;
  actual_type: "table" | "string" | "integer" | "float" | "array" | "other" | string;
  actual_type_label: string;
  line?: number | null;
  end_line?: number | null;
  column?: number | null;
  inferred_value?: boolean | null;
  reason: string;
  context_lines: CodexConfigContextLine[];
}

export interface CodexConfigBoolChoice {
  key_path: string;
  value: boolean;
}

export interface CodexConfigDiagnosis {
  config_path: string;
  config_dir: string;
  exists: boolean;
  status: "ok" | "missing" | "wrong_bool" | "parse_error" | "other_error" | "timeout" | string;
  issue_keys: string[];
  can_auto_repair: boolean;
  can_choose_repair?: boolean;
  summary: string;
  issues?: CodexConfigIssue[];
  error_line?: number | null;
  error_column?: number | null;
  error_key_path?: string | null;
  raw_error?: string | null;
  context_lines?: CodexConfigContextLine[];
}

export interface CodexConfigRepairResult {
  config_path: string;
  config_dir: string;
  backup_file: string;
  fixed_keys: string[];
  verified?: boolean;
  remaining_issues?: number;
  message: string;
}

export interface ProbeStageResult {
  id: string;
  label: string;
  status: "pending" | "running" | "ok" | "failed" | "skipped" | string;
  elapsed_ms?: number | null;
  timeout_ms?: number | null;
  detail?: string | null;
}

export interface LoginCheckStatus {
  status: "logged_in" | "not_logged_in" | "unknown" | "not_applicable" | string;
  summary: string;
  command?: string | null;
}

export interface ProxyEnvInspection {
  source: "process_env" | "windows_registry_env" | "windows_system_proxy" | "macos_system_proxy" | "none" | string;
  http_proxy?: string | null;
  https_proxy?: string | null;
  all_proxy?: string | null;
  no_proxy?: string | null;
  inherited_into_child: boolean;
  summary: string;
}

export interface ProbeDiagnostics {
  root_cause_kind?: "auth_required" | "welcome_prompt" | "proxy_or_network" | "cold_start_timeout" | "binary_missing" | "process_crash" | "unknown" | string | null;
  root_cause_summary?: string | null;
  terminal_command?: string | null;
  login_check?: LoginCheckStatus | null;
  proxy_check?: ProxyEnvInspection | null;
  stderr_excerpt?: string | null;
  log_file_path?: string | null;
  suggestions: string[];
}

export interface AgentProbeStageEvent {
  probe_id?: string | null;
  agent_id: string;
  current_stage_id: string;
  current_stage_label: string;
  status: string;
  stages: ProbeStageResult[];
  elapsed_ms: number;
  cold_start_relaxed: boolean;
}

export interface AgentProbeLogView {
  log_path: string;
  logs_dir: string;
  content: string;
}

export interface AgentProbe {
  id: string;
  name: string;
  driver: AgentDriver;
  found: boolean;
  state?: ProbeState;
  ok: boolean;
  binary_path: string | null;
  version: string | null;
  account_summary: string | null;
  protocol_info: string | null;
  capabilities: string[];
  error: string | null;
  elapsed_ms: number;
  stages?: ProbeStageResult[];
  failed_stage?: string | null;
  cold_start_relaxed?: boolean;
  init_timeout_ms?: number | null;
  session_new_timeout_ms?: number | null;
  diagnostics?: ProbeDiagnostics | null;
}

export type AgentUpdateStatus = "update_available" | "up_to_date" | "not_installed" | "unknown";

export interface AgentVersionInfo {
  id: string;
  name: string;
  found: boolean;
  binary_path: string | null;
  current_raw: string | null;
  current_version: string | null;
  latest_version: string | null;
  has_update: boolean;
  status: AgentUpdateStatus;
  source_label: string | null;
  release_url: string | null;
  install_method: string | null;
  can_upgrade: boolean;
  upgrade_command: string | null;
  error: string | null;
  checked_at: number;
}

export interface AgentUpgradeResult {
  id: string;
  name: string;
  ok: boolean;
  command: string;
  before_version: string | null;
  after_version: string | null;
  after_raw: string | null;
  upgraded: boolean;
  output: string;
  error: string | null;
  elapsed_ms: number;
}

export interface EngineSettings {
  mode: "supervised" | "auto" | "full_access";
  default_agent?: string | null;
  model: string | null;
  effort: string | null;
  extra_instructions: string | null;
  knowledge_off: boolean;
  kb_l0_max_tokens: number;
  kb_l1_max_tokens: number;
  kb_budget_customized?: boolean;
  kb_budget_version?: number;
  auto_scaffold_kb: boolean;
  auto_archive_enabled: boolean;
  auto_archive_days: number;
  worktree_quota_mb?: number;
  worktree_max_count?: number;
  worktree_auto_clean_enabled?: boolean;
  worktree_auto_clean_limit?: number;
  drift_enforcement?: "warn_confirm" | "block";
  stall_detection_enabled: boolean;
  readonly_wrap_up_calls: number;
  readonly_stop_calls: number;
  task_timeout_mins: number;
  tool_timeout_mins?: number;
  rule_arbitration_mode?: RuleArbitrationMode;
  acp_init_timeout_secs?: number;
  acp_session_new_timeout_secs?: number;
  acp_cold_start_relax?: boolean;
  expert_mode?: boolean;
}

export interface AcpAgentAdaptiveSnapshot {
  agent_id: string;
  is_cold: boolean;
  success_count: number;
  consecutive_timeouts: number;
  last_init_ms: number | null;
  avg_init_ms: number | null;
  last_session_new_ms: number | null;
  avg_session_new_ms: number | null;
  current_init_budget_secs: number;
  current_session_new_budget_secs: number;
  adaptive_relaxed: boolean;
  cold_start_relaxed: boolean;
  last_success_ms: number | null;
}

export interface AcpAdaptiveStatus {
  default_init_secs: number;
  default_session_new_secs: number;
  max_init_secs: number;
  max_session_new_secs: number;
  cold_idle_expiry_mins: number;
  agents: AcpAgentAdaptiveSnapshot[];
}
export type AutoArchiveStatus = "ready" | "upcoming" | "protected";
export interface AutoArchiveCandidate {
  task_id: string;
  space_id: string;
  project_id: string | null;
  project_name: string | null;
  title: string;
  task_status: TaskStatus;
  workspace_mode: Session["workspace_mode"];
  branch: string | null;
  worktree_exists: boolean;
  pinned: boolean;
  last_activity_at: number;
  idle_ms: number;
  remaining_ms: number;
  status: AutoArchiveStatus;
  reason_code: string | null;
  reason: string;
  dirty_count: number;
}
export interface AutoArchivePreview {
  enabled: boolean;
  days: number;
  checked_at: number;
  ready: AutoArchiveCandidate[];
  upcoming: AutoArchiveCandidate[];
  protected: AutoArchiveCandidate[];
}
export interface AutoArchiveReport {
  archived_count: number;
  released_worktrees: number;
  archived_task_ids: string[];
  skipped: string[];
  errors: string[];
}
export interface ArchiveTaskResult {
  task: Task;
  worktree_released: boolean;
  worktree_restored: boolean;
  note: string | null;
}
export interface WorktreeQuotaEntry {
  task_id: string | null;
  title: string;
  project_name: string | null;
  path: string;
  branch: string | null;
  bytes: number;
  files: number;
  last_activity_at: number;
  archived: boolean;
  orphan: boolean;
  reclaimable: boolean;
  protected_reason: string | null;
}
export interface WorktreeQuotaStatus {
  quota_mb: number;
  quota_bytes: number;
  used_bytes: number;
  worktree_count: number;
  max_count: number;
  auto_clean_enabled: boolean;
  auto_clean_limit: number;
  over_quota: boolean;
  over_count: boolean;
  reclaimable_bytes: number;
  reclaimable_count: number;
  entries: WorktreeQuotaEntry[];
  checked_at: number;
}
export interface WorktreeQuotaCleanReport {
  cleaned_count: number;
  freed_bytes: number;
  cleaned_task_ids: string[];
  cleaned_paths: string[];
  skipped: string[];
  errors: string[];
  before_bytes: number;
  after_bytes: number;
  hit_clean_limit: boolean;
}
export interface BranchInfo {
  name: string; remote: boolean; current: boolean; upstream: string | null; ahead: number; behind: number;
  head: string; subject: string; committed_at: number; merged: boolean; checked_out: boolean;
}
export interface CommitInfo { hash: string; short: string; parents: string[]; author: string; committed_at: number; subject: string; refs: string[] }
export interface LocalProjectCommit {
  project_id: string;
  project_name: string;
  hash: string;
  short: string;
  subject: string;
  author: string;
  committed_at: number;
  is_merge: boolean;
  branches: string[];
}
export interface LocalProjectCommitsMeta {
  project_id: string;
  project_name: string;
  current_branch: string | null;
  /** 判定「本人」所用的 Git 身份；仓库可读但为空表示未设置身份。 */
  identity: string | null;
  branches: string[];
  has_local_repo: boolean;
  truncated: boolean;
  error: string | null;
}
export interface LocalGitCommitsOverview {
  projects: LocalProjectCommitsMeta[];
  commits: LocalProjectCommit[];
  fetched_at: number;
}
export interface RepoStatus {
  branch: string | null; head: string | null; upstream: string | null; ahead: number; behind: number;
  staged: number; unstaged: number; untracked: number; conflicted: string[]; merging: boolean; files: [string, string][];
}
export interface GitOverview { path: string; status: RepoStatus; branches: BranchInfo[]; commits: CommitInfo[] }
export interface OpResult {
  needs_force: boolean;
  ok: boolean;
  message: string;
  undo_ref: string | null;
  undo_branch?: string | null;
  undo_before?: string | null;
  undo_after?: string | null;
  conflicts: string[];
  details?: string[];
}
export interface PushTargetInfo {
  branch: string | null;
  remote_name: string;
  remote_url: string | null;
  upstream: string | null;
  remote_branch: string | null;
  ahead: number;
  behind: number;
  can_push: boolean;
  reason: string | null;
}
export interface CommitFileItem {
  path: string;
  status: string;
  staged: boolean;
  unstaged: boolean;
  additions: number;
  deletions: number;
  binary: boolean;
  sensitive: boolean;
  sensitive_reason: string | null;
  end_id: string | null;
  end_name: string | null;
  module_key: string;
  module_label: string;
  selected: boolean;
}
export interface CommitModuleGroup {
  key: string;
  label: string;
  paths: string[];
  safe_paths: string[];
  file_count: number;
  additions: number;
  deletions: number;
  suggested_message: string;
  end_id: string | null;
  end_name: string | null;
  changelog_will_generate: boolean;
  changelog_target: string | null;
  changelog_end_label: string;
  changelog_skip_reason: string | null;
}
export interface CommitSplitAdvice {
  should_split: boolean;
  cross_module: boolean;
  over_file_threshold: boolean;
  file_count: number;
  file_threshold: number;
  module_count: number;
  modules: string[];
  reason: string | null;
}
export interface ChangelogPlan {
  will_generate: boolean;
  skip_reason: string | null;
  target_path: string | null;
  end_label: string;
  end_ids: string[];
  cross_end: boolean;
  will_scaffold_kb: boolean;
  preview_entry: string | null;
}
export interface HookStatus {
  installed: boolean;
  enabled: boolean;
  hooks_path: string | null;
  prev_hooks_path: string | null;
  chained_user_hook: boolean;
  chained_targets: string[];
  binary_path: string | null;
  enforced_by_team: boolean;
  can_disable: boolean;
  message: string;
}
export interface CommitPreview {
  repo_path: string;
  branch: string | null;
  head: string | null;
  files: CommitFileItem[];
  sensitive_files: CommitFileItem[];
  groups: CommitModuleGroup[];
  workspace_split: CommitSplitAdvice;
  selection_split: CommitSplitAdvice;
  total_files: number;
  selected_files: number;
  total_additions: number;
  total_deletions: number;
  suggested_message: string;
  inferred_type: string;
  inferred_scopes: string[];
  changelog: ChangelogPlan;
  push_info: PushTargetInfo;
  in_progress_op: string | null;
  project_id: string | null;
  co_author?: ResolvedCoAuthor | null;
  enforced_by_team: boolean;
  hook_status: HookStatus;
}
export interface ExecuteCommitReq {
  message: string;
  selected_paths: string[];
  generate_changelog: boolean;
  allow_sensitive?: boolean;
  task_title?: string | null;
  append_co_author?: boolean;
  co_author_trailer?: string | null;
}
export interface ExecuteCommitResult {
  commit_hash: string;
  short_hash: string;
  branch: string | null;
  message: string;
  co_author?: string | null;
  committed_files: string[];
  excluded_sensitive: string[];
  changelog_path: string | null;
  changelog_skipped_reason: string | null;
  scaffolded_files: string[];
  kb_refreshed: boolean;
  cross_module_warning: string | null;
  remaining_files: number;
  push_info: PushTargetInfo;
}
export interface ExecuteCommitBatchReq {
  batches: ExecuteCommitReq[];
}
export interface ExecuteCommitBatchResult {
  committed: ExecuteCommitResult[];
  failed_index: number | null;
  failed_message: string | null;
  failed_error: string | null;
  remaining_files: number;
  kb_refreshed: boolean;
  push_info: PushTargetInfo;
}
export interface ProjectHookStatus {
  project_id: string;
  project_name: string;
  space_id: string;
  space_name: string;
  is_team: boolean;
  badges?: string[];
  member_project_ids?: string[];
  local_path: string;
  status: HookStatus;
}
export interface KbUpdatedEvent {
  project_id: string | null;
  changelog_path: string | null;
  scaffolded_files: string[];
}
export interface HookFinding { level: "warn" | "block"; rule: string; message: string }
export interface HistoryEnd {
  id: string;
  name: string;
  paths: string[];
  role: string;
  auto: boolean;
}
export interface HistoryMilestoneRule {
  id: string;
  label: string;
  level: "tag" | "milestone" | string;
  condition: string;
  detail: string;
}
export interface HistoryEndsConfig {
  ends: HistoryEnd[];
  custom: boolean;
  detected: HistoryEnd[];
  dirs: string[];
  milestone_rules?: HistoryMilestoneRule[];
}
export interface HistoryTag {
  name: string;
  hash: string;
  short: string;
  committed_at: number;
  subject: string;
}
export interface HistoryAuthor {
  name: string;
  email: string;
  count: number;
}
export type HistoryImportance = "tag" | "milestone" | "normal";
export interface HistoryCommit {
  hash: string;
  short: string;
  parents: string[];
  author: string;
  author_email?: string;
  authored_at: number;
  committed_at: number;
  subject: string;
  tags: string[];
  importance: HistoryImportance;
  importance_reason: string | null;
  importance_detail?: string | null;
  commit_kind: string;
  ends: string[];
  cross_end: boolean;
  end_file_counts: Record<string, number>;
  unmatched_files: number;
  file_count: number;
  sample_files: string[];
}
export interface HistoryQuery {
  rev?: string | null;
  end_id?: string | null;
  only_important?: boolean;
  author?: string | null;
  query?: string | null;
  cursor?: number;
  limit?: number;
}
export interface HistoryPage {
  rev: string;
  items: HistoryCommit[];
  next_cursor: number | null;
  has_more: boolean;
  scanned: number;
  total_commits: number | null;
  tags: HistoryTag[];
  authors?: HistoryAuthor[];
}
export interface HistorySummarizeStartResult {
  summary_id: string;
  agent: string;
  model: string | null;
  commit_count: number;
  title: string;
}
export interface HistoryWriteDocResult {
  path: string;
  title: string;
  commit_count: number | null;
}
export interface DocsState {
  has_docs_dir: boolean;
  has_ai_dir: boolean;
  has_kb_dirs: boolean;
  has_overview: boolean;
  has_changelog: boolean;
  has_agents_md: boolean;
  has_agent_rules: boolean;
  has_sop: boolean;
  kb_roots: KbRoot[];
  files: string[];
}
export interface HubProbeResult {
  url: string;
  latency_ms: number;
  version: string;
  schema: number;
  commit: string | null;
  features: string[];
  has_migration_feature: boolean;
  protocol_ok: boolean;
  protocol_error: string | null;
  initialized: boolean;
  closed: boolean;
  personal?: boolean | null;
  team_id: string | null;
  team_name: string | null;
  migration_status: "active" | "frozen" | "migrated" | string;
  migrated_to: string | null;
  team_id_status: "match" | "mismatch" | "uninitialized" | "unknown" | "unverified";
  can_import: boolean;
  can_switch_to: boolean;
  /** Hub `/api/health` 声明是否设置了初始化口令：`true` 必填、`false` 未设置、`null`/`undefined` 为旧版 Hub */
  setup_token_required?: boolean | null;
}

export interface HubSwitchResult {
  space: HubSpaceState;
  reauthenticated: boolean;
  synced_projects: number;
  team_id_verified: boolean;
  message: string;
}

export interface MigrationCounts {
  users_total: number;
  users_active: number;
  users_disabled: number;
  invites_active: number;
  projects_total: number;
  projects_active: number;
  project_members: number;
  project_env_branches: number;
  capsules: number;
  capsule_events: number;
  capsule_attachments: number;
  capsule_attachment_objects: number;
  capsule_attachment_cipher_bytes: number;
  kb_entries: number;
  kb_revisions: number;
  kb_blobs: number;
  store_items: number;
  store_versions: number;
  store_blobs: number;
  feishu_configured: boolean;
  feishu_ws_enabled: boolean;
  feishu_member_bindings: number;
  feishu_project_bindings: number;
  feishu_capsule_cards: number;
  requirement_batches: number;
  requirement_items: number;
  replica_configured: boolean;
  replica_manifests: number;
  replica_vaults: number;
  replica_epoch_certs: number;
  replica_devices: number;
  audit_logs: number;
}

export interface MigrationHashes {
  db_sha256: string;
  master_key_sha256: string;
  attachments_merkle_sha256: string;
  payload_sha256: string;
  ciphertext_sha256: string;
  manifest_sha256: string;
}

export interface MigrationNotMigratedItem {
  key: string;
  label: string;
  reason: string;
}

export interface MigrationManifest {
  format_version: number;
  bundle_id: string;
  team_id: string;
  team_name: string;
  source_hub_version: string;
  source_schema_version: number;
  source_commit?: string | null;
  exported_at: number;
  exported_by: string;
  counts: MigrationCounts;
  hashes: MigrationHashes;
  not_migrated: MigrationNotMigratedItem[];
}

export interface MigrationExportResult {
  file_path: string;
  file_size: number;
  manifest: MigrationManifest;
}

export interface HubMigrationStatus {
  team_id: string;
  team_name: string;
  is_owner: boolean;
  is_admin: boolean;
  status: "active" | "frozen" | "migrated" | string;
  target_hub_url: string | null;
  frozen_at: number | null;
  frozen_by: string | null;
  migrated_at: number | null;
  bundle_sha256: string | null;
  note: string | null;
  updated_at: number;
  feishu_ws_enabled: boolean;
  feishu_ws_connected: boolean;
  counts: MigrationCounts;
  estimated_bundle_bytes?: number;
  max_bundle_bytes?: number;
  not_migrated: MigrationNotMigratedItem[];
  version: string;
  schema: number;
  commit: string | null;
}

export interface MigrationImportReport {
  ok: boolean;
  bundle_id: string;
  team_id: string;
  team_name: string;
  imported_at: number;
  counts_matched: boolean;
  expected_counts: MigrationCounts;
  actual_counts: MigrationCounts;
  hashes_verified: MigrationHashes;
  restored_attachment_files: number;
  restored_attachment_bytes: number;
  feishu_config_verified: boolean;
  feishu_app_id: string;
  feishu_ws_enabled: boolean;
  feishu_ws_reconnected: boolean;
  backup_material_verified: boolean;
  not_migrated: MigrationNotMigratedItem[];
}

export interface HubState {
  space_id?: string | null;
  team_id?: string | null;
  name?: string | null;
  url: string | null;
  connected: boolean;
  user: any;
  require_commit_hook?: boolean;
}
export interface CapsuleProject { name: string; remote_url?: string | null }
export interface CapsuleCommit { hash: string; short: string; author: string; committed_at: number; subject: string }
export interface CapsuleConclusion {
  summary: string;
  impact?: string | null;
  next_step?: string | null;
  verification_status?: "unverified" | "passed" | "failed" | "skipped" | string | null;
  verification_note?: string | null;
  acceptance?: string[];
}
export interface CapsuleFilePointer {
  path: string;
  status?: string | null;
  symbol?: string | null;
  line_range?: [number, number] | null;
}
export interface CapsuleCodePointer {
  repo_id: string;
  branch?: string | null;
  commit: string;
  base_commit?: string | null;
  files?: CapsuleFilePointer[];
  total_files: number;
  files_truncated?: boolean;
  pushed?: boolean | null;
}
export interface CapsuleEnvEvidence {
  project_id?: string | null;
  environment: string;
  provider: "pds" | "local" | "mock" | "unknown" | string;
  observed_at: number;
  deployed_version?: string | null;
  deployed_commit?: string | null;
  evidence_status: "verified" | "unverified" | "mock" | "unknown" | "mismatch" | string;
  call_id?: string | null;
  note?: string | null;
}
export interface CapsuleOpsSummary {
  service: string;
  impact_scope?: string | null;
  environment?: string | null;
  deployed_at?: number | null;
  deployed_version?: string | null;
  deployed_commit?: string | null;
  symptom?: string | null;
  action_advice?: string | null;
  advice_verified?: boolean;
  owner?: string | null;
  verification_steps?: string[];
  contact_hint?: string | null;
}
export interface CapsulePatchRef {
  attachment_id: string;
  base_commit: string;
  file_count: number;
  files?: string[];
  size_bytes: number;
  sha256: string;
  expires_at: number;
}
export interface CapsuleResultRef {
  run_id: string;
  summary?: string;
  verification_status?: string;
  has_full_result?: boolean;
  owner_only?: boolean;
}
export interface CapsuleGit {
  branch?: string | null; head_commit?: string | null; base_commit?: string | null;
  dirty?: boolean; staged?: number; unstaged?: number; untracked?: number;
  recent_commits?: CapsuleCommit[];
}
export interface CapsuleFile { path: string; status: string; additions: number; deletions: number; binary?: boolean }
export interface CapsuleDiff {
  total_files: number; additions: number; deletions: number;
  files?: CapsuleFile[]; omitted_files?: number; summary?: string;
  truncated?: boolean; has_summary?: boolean; skipped_sensitive?: string[];
}
export interface CapsulePlanStep { step: string; status: string }
export interface CapsuleTask {
  title: string; status?: string | null; workspace_mode?: string | null; turns?: number;
  goal?: string | null; last_prompt?: string | null; last_summary?: string | null;
  plan?: CapsulePlanStep[]; failure?: string | null;
}
export interface CapsuleHandover {
  goal?: string | null;
  progress?: string | null;
  blocker_next?: string | null;
  acceptance?: string | null;
  repro_steps?: string | null;
  decision_options?: string | null;
}
export interface CapsuleExtras {
  ruled_out?: string | null;
  risks?: string | null;
}
export interface CapsuleAttachmentRef {
  id: string;
  filename: string;
  mime_type: string;
  size_bytes: number;
  sha256: string;
  width?: number | null;
  height?: number | null;
  compressed?: boolean;
  created_at?: number;
  expires_at?: number | null;
}
export interface CapsuleStoragePolicy {
  max_file_bytes: number;
  max_capsule_bytes: number;
  max_capsule_files: number;
  max_team_bytes: number;
  retention_days: number;
  warn_percent: number;
  updated_at: number;
}
export interface CapsuleStorageOverview {
  policy: CapsuleStoragePolicy;
  usage: {
    used_bytes: number;
    cipher_bytes: number;
    logical_bytes: number;
    dedup_saved_bytes: number;
    object_count: number;
    attachment_count: number;
    orphan_objects: number;
    usage_percent: number;
    warning_triggered: boolean;
  };
  top_capsules: {
    capsule_id: string;
    no: number;
    title: string;
    status: string;
    project_name: string;
    attachment_count: number;
    total_bytes: number;
    updated_at: number;
  }[];
  snapshot_inline_limit_bytes: number;
}
export interface CapsuleContext {
  version?: number;
  project?: CapsuleProject | null;
  conclusion?: CapsuleConclusion | null;
  code_pointers?: CapsuleCodePointer[];
  env_evidences?: CapsuleEnvEvidence[];
  ops_summary?: CapsuleOpsSummary | null;
  patch_attachment?: CapsulePatchRef | null;
  handover?: CapsuleHandover | null;
  extras?: CapsuleExtras | null;
  attachments?: CapsuleAttachmentRef[];
  result_ref?: CapsuleResultRef | null;
  summary?: string | null;
  environment?: string | null;
  revision?: string | null;
  git?: CapsuleGit | null;
  diff?: CapsuleDiff | null;
  task?: CapsuleTask | null;
}
export interface UnpushedPatchCandidate {
  path: string;
  status: string;
  additions: number;
  deletions: number;
  bytes: number;
  binary: boolean;
  excluded_reason?: string | null;
  selected: boolean;
}
export interface UnpushedPatchPreview {
  has_unpushed: boolean;
  base_commit: string | null;
  files: UnpushedPatchCandidate[];
  total_selected_bytes: number;
  max_bytes: number;
  blocked_reasons: string[];
  sha256: string | null;
  patch_text: string | null;
}
export interface VerifiedPatchPreview {
  valid_digest: boolean;
  base_reachable: boolean;
  base_commit: string;
  size_bytes: number;
  files: string[];
  line_count: number;
  warning: string | null;
}
export interface TaskResultPage {
  task_id: string;
  turn_id: string | null;
  start_char: number;
  end_char: number;
  total_chars: number;
  has_more: boolean;
  next_start_char: number | null;
  text: string;
}
export interface CapsuleSourceMeta {
  req_batch_id?: string;
  sender_name?: string;
  chat_name?: string;
  binding_id?: string;
  binding_title?: string;
  app_token?: string;
  table_id?: string;
  table_name?: string;
  record_id?: string;
  assignee_name?: string;
  assignee_open_ids?: string[];
  assignee_unbound?: boolean;
  /** 桌面当前认领人与飞书原表负责人不一致（如飞书改派或未绑定跳过回写）。 */
  assignee_mismatch?: boolean;
  feishu_assignee_name?: string;
  feishu_assignee_user_id?: string;
  assignee_sync_pending?: boolean;
  assignee_skipped?: string;
  /** 本次认领回写命中的飞书多维表负责人列名与列类型。 */
  assignee_field?: string;
  assignee_field_type?: number;
  /** 飞书多维表人员列原生渲染的真实姓名（不经 Hub display_name 覆盖）。 */
  feishu_raw_assignee_name?: string;
  /** 桌面当前负责人绑定了同 open_id，但该飞书账号实名与 Hub display_name 不一致（疑似串绑/昵称不同）。 */
  feishu_account_mismatch?: boolean;
  feishu_account_name?: string;
  /** 飞书账号实名与同团队另一活跃成员 display_name 同名时标注该成员名。 */
  feishu_account_collision_user?: string;
  /** 已写到负责人绑定的飞书账号，但飞书没有返回该账号昵称（不代表绑错）。 */
  feishu_name_missing?: boolean;
  reporter_name?: string;
  reporter_open_id?: string;
  reporter_unbound?: boolean;
  reporter_user_id?: string;
  priority?: string;
  feishu_status?: string;
  /** state：retrying 自动重试中，blocked 需人工处理；旧版 Hub 不返回。 */
  last_writeback?: { attempted?: boolean; ok?: boolean; stage?: string; state?: "retrying" | "blocked"; error?: string; next_retry_at?: number | null; at?: number; status_written?: string | null; desc_marked?: boolean; note_written?: boolean; degraded?: boolean; assignee_written?: boolean; assignee_skipped?: string };
  last_card_sync?: { ok?: boolean; stage?: string; revision?: number; card_message_id?: string; via?: string; error?: string; at?: number };
}
export interface CollabProgress { total: number; done: number; active: number; waiting: number; unclaimed: number; cancelled: number }
export interface CollabSubtask {
  id: string; no: number; title: string; status: string; role_label?: string | null;
  to_user?: string | null; holder_name?: string | null; reserved?: boolean; updated_at: number;
}
export interface CapsuleItem {
  id: string; no: number; from_user: string; from_name: string; to_user: string | null; to_name: string | null;
  /** 接收人已绑定飞书账号的飞书实名（与 display_name 不同时用于提示，避免误判或掩盖串绑）。 */
  to_feishu_name?: string | null;
  /** 接收人已绑定飞书账号 open_id 末尾 4 位脱敏标识。 */
  to_feishu_open_id_tail?: string | null;
  title: string; body: string; project_id?: string | null; project_name?: string | null;
  project_remote: string | null; task_title: string | null;
  status: "pool" | "open" | "accepted" | "stopping" | "done" | "declined" | "cancelled" | string;
  /** 关联在途飞书派活状态（如 stopping / running / awaiting_confirm）；旧版 Hub 可能不返回。 */
  dispatch_status?: string | null;
  source_kind?: "manual" | "feishu_record" | "feishu_mention" | string;
  source_ref?: string | null;
  source_url?: string | null;
  source_meta?: CapsuleSourceMeta | null;
  claimed_at?: number | null;
  /** 服务端计算的取消/停止权限（仅认领人/提单人/管理员为 true）；旧版 Hub 可能不返回。 */
  can_cancel?: boolean;
  /** 多人协作单：需求（父胶囊）带进度与子任务，子任务带所属需求。普通胶囊没有这些字段。 */
  is_parent?: boolean;
  progress?: CollabProgress;
  subtasks?: CollabSubtask[];
  collab_notice?: string[];
  parent_id?: string | null;
  parent?: { id: string; no: number; title: string; status: string; progress: CollabProgress };
  role_label?: string | null;
  /** 预留给尚未绑定飞书的成员，其他人不能认领。 */
  reserved_for?: string | null;
  can_claim?: boolean;
  can_release?: boolean;
  can_reopen?: boolean;
  can_rename?: boolean;
  /** 类别键；旧团队中心不返回 */
  category?: string | null;
  created_at: number; updated_at: number; comments: number;
  context?: CapsuleContext | null;
}
export type FeishuMissingOptionPolicy = "fallback_empty" | "create";
export type FeishuGroupSemantic = "auto" | "version" | "status" | "custom";
export type FeishuDetectedGroupSemantic = "version" | "status" | "uncertain";
export interface HubFeishuGroupStatusMapping {
  initial?: string | null;
  in_progress?: string | null;
  done?: string | null;
  cancelled?: string | null;
}
export interface HubFeishuGroupDetection {
  field_name?: string | null;
  field_type?: number | null;
  options: string[];
  semantic: FeishuDetectedGroupSemantic;
  reason: string;
  suggested_status_mapping?: HubFeishuGroupStatusMapping;
  suggested_default_group?: string | null;
  candidate_fields?: string[];
}
export interface HubFeishuIntakeFieldMapping {
  version?: string | null;
  priority?: string | null;
  assignee?: string | null;
}
export interface HubFeishuIntakeConfig {
  default_group?: string | null;
  on_missing_option?: FeishuMissingOptionPolicy;
  group_semantic?: FeishuGroupSemantic;
  status_mapping?: HubFeishuGroupStatusMapping;
  field_mapping?: HubFeishuIntakeFieldMapping;
  detected_group?: HubFeishuGroupDetection | null;
}
export interface HubFeishuBitableSelectOption {
  id?: string | null;
  name: string;
  color?: number | null;
}
export interface HubFeishuBitableFieldMeta {
  field_id: string;
  field_name: string;
  field_type: number;
  options: HubFeishuBitableSelectOption[];
}
export interface HubFeishuBindingFieldsResp {
  table_id: string;
  table_name: string;
  fields: HubFeishuBitableFieldMeta[];
  detected: {
    version?: string | null;
    priority?: string | null;
    assignee?: string | null;
  };
  detection?: HubFeishuGroupDetection | null;
}
export interface HubFeishuBinding {
  id: string;
  project_id: string;
  doc_url: string;
  doc_type: FeishuDocType;
  doc_token: string;
  table_id: string | null;
  view_id: string | null;
  kind: FeishuDocKind;
  title: string;
  intake_form_url: string | null;
  writeback_enabled: boolean;
  poll_enabled: boolean;
  last_synced_at: number | null;
  last_error: string | null;
  created_by: string;
  created_at: number;
  updated_at: number;
  intake_config?: HubFeishuIntakeConfig;
}
export type RestoreBaselineChoice = "strict" | "remote_branch" | "current_head";
export interface RestorePlan {
  matched_ref: string | null; matched_commit: string | null; current_branch: string | null;
  local_head?: string | null;
  target_branch?: string | null;
  target_commit?: string | null;
  target_pushed?: boolean | null;
  remote_branch_ref?: string | null;
  remote_branch_commit?: string | null;
  fetched: boolean;
  fetch_attempted?: boolean;
  fetch_error?: string | null;
  exact_commit: boolean;
  reachable?: boolean; branch_drifted?: boolean; repo_mismatch?: boolean;
  base_reachable?: boolean; is_shallow?: boolean;
  baseline_status?: string;
  requires_confirmation?: boolean;
  deviated?: boolean;
  deviation_note?: string | null;
  note: string;
}
export interface CapsuleRestorePreview { plan: RestorePlan; prompt: string }
export type SyncFieldSide = "local" | "remote";
export interface SyncConflict {
  id: string;
  entity: "task" | "project" | string;
  entity_id: string;
  entity_label: string;
  conflict_fields: string[];
  base: Record<string, unknown> | null;
  local: Record<string, unknown>;
  remote: Record<string, unknown>;
  remote_device: string;
  remote_name: string;
  remote_rev: number;
  remote_seq: number;
  created_at: number;
  updated_at: number;
}
export type ConflictResolution =
  | { mode: "local" }
  | { mode: "remote" }
  | { mode: "fields"; fields: Record<string, SyncFieldSide> };
export interface CompactReport {
  before_commits: number;
  after_commits: number;
  squashed_commits: number;
}
export interface SyncStatus {
  enabled: boolean; target: string | null; device_name: string;
  share_task_titles: boolean;
  last_ok_at: number | null; last_error: string | null;
  last_compact_at: number | null;
  history_commits: number | null;
  keep_recent_commits: number;
  compact_trigger_commits: number;
  devices: Record<string, { seq: number; name: string; last_push_at: number }>;
  conflicts: SyncConflict[];
}
export interface SyncReport {
  pushed: number; applied: number; auto_merged: number; conflicts: number;
  projects_merged: number; kept_local: number; rejected: number; compacted_commits: number;
  warnings: string[];
}
export interface AppInfo {
  version: string;
  build_tag?: string | null;
  build_commit?: string | null;
  device_id: string;
  machine_name?: string | null;
  data_dir: string;
  os: string;
  arch?: string;
}
export interface GitProbe {
  found: boolean;
  ok: boolean;
  version: string | null;
  raw_output: string | null;
  error: string | null;
  longpaths_enabled?: boolean | null;
  longpaths_state?: "enabled" | "auto_enabled" | "disabled" | "unset" | string | null;
}
export interface DirPermissionCheck {
  id: string;
  label: string;
  path: string;
  exists: boolean;
  readable: boolean;
  writable: boolean;
  is_git_repo?: boolean | null;
  ok: boolean;
  warning?: string | null;
  fix_hint?: string | null;
}

export interface FeishuLocalSummary {
  bot_enabled: boolean;
  bot_configured: boolean;
  bot_state: string;
  bot_name?: string | null;
  bot_owner_name?: string | null;
  bot_reason?: string | null;
  doc_configured: boolean;
  doc_oauth_bound: boolean;
}

export interface HubCheckItem {
  space_id: string;
  name: string;
  url: string;
  connected: boolean;
  stream_mode: string;
  error?: string | null;
}

export interface EnvSelfCheckReport {
  checked_at: number;
  app_version: string;
  os: string;
  arch: string;
  git: GitProbe;
  default_agent: string;
  default_model?: string | null;
  default_effort?: string | null;
  codex_config?: CodexConfigDiagnosis | null;
  data_dir: string;
  exec_dir: string;
  data_dir_on_c_drive: boolean;
  directories: DirPermissionCheck[];
  feishu_local: FeishuLocalSummary;
  hub_spaces: HubCheckItem[];
}

export interface AgentConnectivityResult {
  ok: boolean;
  agent_id: string;
  agent_name: string;
  model?: string | null;
  elapsed_ms: number;
  timed_out: boolean;
  reply_preview?: string | null;
  mode: string;
  summary: string;
  error?: string | null;
  fix_hint?: string | null;
  fix_action?: "install" | "login" | "repair_codex_config" | "open_agents" | "retry" | string | null;
  checked_at: number;
}

export interface PilotEnvCheck {
  app_version: string;
  build_tag?: string | null;
  build_commit?: string | null;
  os: string;
  arch: string;
  git: GitProbe;
  data_dir_on_c_drive: boolean;
  data_dir_source: "default" | "custom" | "env" | string;
}

export interface DiagnosticLogEntry {
  ts_ms: number;
  level: string;
  source: string;
  message: string;
}

export interface StatusTransition {
  ts_ms: number;
  entity: string;
  entity_id: string;
  from_status: string | null;
  to_status: string;
  detail: string | null;
}

export interface DiagnosticAppInfo {
  version: string;
  build_tag: string | null;
  build_commit: string | null;
  os: string;
  arch: string;
  schema_version: number;
  protocol_version: number;
  device_id: string;
}

export interface DiagnosticTurnBrief {
  turn_id: string;
  ordinal: number;
  intent: string;
  status: string;
  model: string | null;
  effort: string | null;
  failure_kind: string | null;
  failure_message: string | null;
  started_at: number | null;
  ended_at: number | null;
}

export interface DiagnosticTaskContext {
  task_id: string;
  task_status: string;
  task_scratch: boolean;
  space_id: string;
  space_kind: string;
  session_id: string | null;
  session_status: string | null;
  engine: string | null;
  engine_thread_id: string | null;
  workspace_mode: string | null;
  turn_id: string | null;
  turn_ordinal: number | null;
  turn_status: string | null;
  failure_kind: string | null;
  failure_message: string | null;
  model: string | null;
  effort: string | null;
  recent_turns: DiagnosticTurnBrief[];
}

export interface DiagnosticAgentBrief {
  id: string;
  name: string;
  driver: string;
  found: boolean;
  enabled: boolean;
  version: string | null;
  default_model: string | null;
}

export interface DiagnosticAgentsSummary {
  default_agent: string;
  default_model: string | null;
  default_effort: string | null;
  runtime_mode: string;
  installed_count: number;
  enabled_count: number;
  items: DiagnosticAgentBrief[];
}

export interface DiagnosticConfigCheck {
  git_ok: boolean;
  git_version: string | null;
  git_error: string | null;
  git_longpaths_enabled?: boolean | null;
  git_longpaths_state?: string | null;
  codex_config_status: string;
  codex_config_exists: boolean;
  codex_config_issue_keys: string[];
  codex_config_can_auto_repair: boolean;
  codex_config_summary: string;
  data_dir_source: string;
  data_dir_on_c_drive: boolean;
  exec_dir_separate: boolean;
  should_prompt_location: boolean;
  hub_migration_pending: boolean;
}

export interface DiagnosticHubStatus {
  space_id: string;
  team_name: string;
  url_masked: string;
  connected: boolean;
  reachable: boolean;
  latency_ms: number | null;
  version: string | null;
  commit: string | null;
  schema: number | null;
  protocol_ok: boolean | null;
  protocol_error: string | null;
  initialized: boolean | null;
  closed: boolean | null;
  migration_status: string | null;
  features: string[];
  health_error: string | null;
  stream_mode: string | null;
  stream_connected: boolean | null;
  stream_last_seq: number | null;
  stream_error: string | null;
}

export interface DiagnosticFeishuBotStatus {
  configured: boolean;
  enabled: boolean;
  brand: string;
  state: string;
  stage: string | null;
  last_attempt_at: number | null;
  connected_at: number | null;
  last_error: string | null;
  last_error_code: string | null;
  next_retry_at: number | null;
  reconnects: number;
  events_received: number;
}

export interface DiagnosticFeishuDocsStatus {
  configured: boolean;
  oauth_bound: boolean;
  poll_enabled: boolean;
  poll_interval_secs: number;
  binding_count: number;
}

export interface DiagnosticHubFeishuStatus {
  space_id: string;
  team_name: string;
  configured: boolean;
  enabled: boolean;
  brand: string | null;
  state: string;
  stage: string | null;
  last_attempt_at: number | null;
  connected_at: number | null;
  last_error: string | null;
  last_error_code: string | null;
  next_retry_at: number | null;
  reconnects: number | null;
  events_received: number | null;
  probe_error: string | null;
}

export interface DiagnosticFeishuSummary {
  personal_bot: DiagnosticFeishuBotStatus;
  personal_docs: DiagnosticFeishuDocsStatus;
  hub_bots: DiagnosticHubFeishuStatus[];
}

export interface DiagnosticErrorItem {
  source: string;
  message: string;
  ts_ms: number | null;
}

export interface DiagnosticSnapshot {
  format: number;
  collected_at_ms: number;
  app: DiagnosticAppInfo;
  active_context: DiagnosticTaskContext | null;
  agents: DiagnosticAgentsSummary;
  config_check: DiagnosticConfigCheck;
  hubs: DiagnosticHubStatus[];
  feishu: DiagnosticFeishuSummary;
  raw_errors: DiagnosticErrorItem[];
  recent_transitions: StatusTransition[];
  log_tail: DiagnosticLogEntry[];
}

export interface DiagnosticCollectRequest {
  task_id?: string | null;
  space_id?: string | null;
  error_raw?: string | null;
  stage?: string | null;
}

export interface FeedbackPayload {
  category?: string | null;
  title?: string | null;
  phenomenon?: string | null;
  expected?: string | null;
  repro_steps?: string | null;
}

export interface ExportDiagnosticsBundleRequest {
  task_id?: string | null;
  space_id?: string | null;
  error_raw?: string | null;
  stage?: string | null;
  feedback?: FeedbackPayload | null;
  markdown?: string | null;
  format?: "json" | "markdown";
  save_with_dialog?: boolean;
}

export interface ExportDiagnosticsResult {
  path: string;
  dir: string;
  bytes: number;
  format: "json" | "markdown" | string;
}
export interface DataDirUsage {
  total_bytes: number;
  total_files: number;
  db_bytes: number;
  worktrees_bytes: number;
  attachments_bytes: number;
  other_bytes: number;
}
export interface StorageInfo {
  data_dir: string;
  default_dir: string;
  configured_dir: string | null;
  from_env: boolean;
  /** 是否正承接旧版 DevPulse 默认数据目录 */
  legacy_data_dir?: boolean;
  on_c_drive: boolean;
  should_prompt_location: boolean;
  suggested_dir: string | null;
  usage: DataDirUsage;
  /** 数据目录中除执行区外的占用 */
  data_only_bytes: number;
  data_only_files: number;
  exec_dir: string;
  /** 是否单独指定了执行区目录（否则跟随数据目录） */
  exec_configured: boolean;
  suggested_exec_dir: string | null;
  /** 当前执行区排第一，其后为仍有存量文件的旧位置 */
  exec_roots: ExecRootUsage[];
}
export interface ExecRootUsage {
  dir: string;
  current: boolean;
  available: boolean;
  bytes: number;
  files: number;
  worktrees_bytes: number;
}
export interface MigrationReport {
  old_dir: string;
  new_dir: string;
  migrated: boolean;
  cleaned_old: boolean;
  copied_files: number;
  copied_bytes: number;
  rewritten_sessions: number;
  repaired_worktrees: number;
  warnings: string[];
}

export interface TelemetryPayload {
  install_id: string;
  device_model: string;
  os_version: string;
  app_version: string;
}

export interface TelemetryConfig {
  enabled: boolean;
  env_disabled: boolean;
  endpoint: string;
  preview: TelemetryPayload;
}

export interface UpdateConfig {
  repo: string;
  default_repo: string;
  include_prerelease: boolean;
  auto_check?: boolean;
  check_interval_hours?: number;
  dismissed_tag: string | null;
  manual_download_url: string;
}
export interface UpdateAsset {
  name: string;
  size: number | null;
  download_url: string;
  target: string;
  signed: boolean;
}
export interface ReleaseInfo {
  tag_name: string;
  version: string;
  name: string;
  body: string;
  html_url: string;
  published_at: string | null;
  prerelease: boolean;
  asset: UpdateAsset | null;
  unavailable_reason?: string | null;
}
export interface UpdateCheckResult {
  current_version: string;
  current_tag: string | null;
  current_commit: string | null;
  repo: string;
  include_prerelease: boolean;
  has_update: boolean;
  dismissed: boolean;
  checked_at: number;
  manual_download_url: string;
  latest: ReleaseInfo | null;
}
export interface UpdateProgress {
  stage: "checking" | "downloading" | "verifying" | "installing" | "relaunching" | "ready" | "error" | string;
  downloaded: number;
  total: number | null;
  percent: number | null;
  message: string;
}
export interface InstallUpdateResult {
  tag_name: string;
  version: string;
  verified: boolean;
  action: "relaunching" | "installer_launched" | string;
  message: string;
  should_exit: boolean;
  manual_download_url: string;
}
export interface RollbackNotice {
  from_version: string;
  from_tag: string | null;
  target_version: string;
  target_tag: string;
  restored: boolean;
  reason: string;
  rolled_back_at: number;
  manual_download_url: string;
}

export type FeishuDocType = "docx" | "bitable" | "sheet" | "wiki";
export type FeishuDocKind = "buglist" | "requirement" | "doc";
export type FeishuItemSource = "comment" | "mention" | "record" | "section";
export type FeishuItemType = "bug" | "requirement" | "comment" | "mention";
export type FeishuItemStatus = "open" | "converted" | "dismissed";

export interface FeishuIdentity {
  open_id: string; union_id: string | null; tenant_key: string | null;
  name: string; avatar_url: string | null; bound_at: number;
  token_expires_at: number | null; has_refresh_token: boolean;
}
export interface FeishuConfigView {
  app_id: string; has_app_secret: boolean; api_base: string; oauth_port: number;
  redirect_uri: string; poll_enabled: boolean; poll_interval_secs: number;
  storage_backend: string; identity: FeishuIdentity | null;
  /** 读取文档与聊天机器人是同一个应用。 */
  shared_with_bot?: boolean;
  /** 身份来自浏览器授权。 */
  user_authorized?: boolean;
}
/** 关联前对单篇文档的核验结果。 */
export interface FeishuDocProbe {
  ok: boolean;
  status: "ok" | "missing_app_scope" | "missing_collaborator" | "error";
  doc_type: string;
  title: string | null;
  subtable_count: number | null;
  can_write: boolean | null;
  error_code: string | null;
  detail: string | null;
  fix_url: string | null;
}
/** 个人版聊天机器人与文档应用的关系。 */
export interface FeishuAppLink {
  state: "none" | "single" | "bot_only" | "doc_only" | "split";
  doc_app_tail: string | null;
  can_rollback: boolean;
  reuse_dismissed: boolean;
}
export interface FeishuMergeDocCheck { binding_id: string; title: string; url: string; probe: FeishuDocProbe }
/** 团队管理员向导的实时进度。 */
export interface HubFeishuOnboarding {
  visibility: "open" | "creator_only" | "unknown";
  pending_review: boolean;
  scope_confirmed: boolean;
  chats: BotChatSummary[] | null;
  chats_ok: boolean;
  bot_name: string | null;
  console_url: string;
}
export interface FeishuTestResult { ok: boolean; message: string; tenant_token_ok: boolean; user_bound: boolean }
export interface FeishuOAuthStart { authorize_url: string; redirect_uri: string; state: string; expires_at: number }
export interface FeishuSubTable {
  table_id: string; name: string; kind: FeishuDocKind; record_count: number;
}
export interface FeishuBinding {
  id: string; project_id: string; doc_url: string; doc_type: FeishuDocType; doc_token: string;
  table_id: string | null; view_id: string | null; kind: FeishuDocKind; title: string;
  tables: FeishuSubTable[];
  sync_to_kb: boolean; kb_path: string | null; poll_enabled: boolean;
  last_polled_at: number | null; last_synced_at: number | null; last_revision: string | null;
  last_error: string | null; created_at: number; updated_at: number;
}
export interface FeishuItem {
  id: string; binding_id: string; project_id: string;
  table_id: string | null; table_name: string | null;
  source_kind: FeishuItemSource; external_id: string;
  item_type: FeishuItemType; title: string; content: string;
  author_name: string | null; author_open_id: string | null; mentioned_me: boolean;
  /** 飞书源头已完成 / 已解决 / 已删除，不算待处理 */
  source_closed?: boolean;
  status: FeishuItemStatus; source_url: string; revision_hash: string; linked_task_id: string | null;
  raw_meta: Record<string, any> | null; source_updated_at: number; first_seen_at: number; updated_at: number;
}
/** 待处理的 @我 / 指派给我条目来源，按文档汇总。 */
export interface FeishuMentionSource { project_id: string; project_name: string; binding_id: string; title: string; count: number }
export interface FeishuSyncReport {
  binding: FeishuBinding; fetched_items: number; new_items: number; changed_items: number;
  new_mentions: FeishuItem[]; kb_synced: boolean; kb_path: string | null;
}
export interface FeishuTaskDraft {
  item_id: string; project_id: string; title: string; prompt: string;
  source_url: string; binding_title: string; table_name: string | null; item_type: FeishuItemType;
}
export interface HubFeishuCapabilities {
  mode: string; app_id_configured: boolean; oauth_configured: boolean;
  callback_configured: boolean; signature_enforced: boolean; callback_path: string;
  ws_enabled?: boolean; brand?: FeishuBrand;
  app_id_tail?: string | null;
  app_display_name?: string | null;
  oauth_redirect_confirmed?: boolean;
  scope_confirmed?: boolean;
}
export interface HubFeishuConfigView {
  app_id: string;
  has_app_secret: boolean;
  has_verification_token: boolean;
  has_encrypt_key: boolean;
  storage_backend: string;
  callback_path: string;
  updated_at: number | null;
  updated_by: string | null;
  updated_by_name: string | null;
  ws_enabled?: boolean;
  brand?: FeishuBrand;
  app_display_name?: string | null;
  oauth_redirect_confirmed?: boolean;
  scope_confirmed?: boolean;
}
export interface HubFeishuMemberBinding {
  user_id: string;
  open_id: string;
  union_id: string | null;
  tenant_key: string | null;
  feishu_name: string;
  avatar_url: string | null;
  bound_at: number;
  updated_at: number;
}
export interface HubFeishuIdentityCheck {
  real_feishu_name?: string | null;
  open_id_tail?: string | null;
  name_mismatch?: boolean;
  collision_with?: string | null;
}
export interface HubFeishuOAuthStart {
  space_id: string;
  authorize_url: string;
  redirect_uri: string;
  state: string;
  expires_at: number;
  brand: FeishuBrand | string;
}
export interface HubFeishuPairCode {
  code: string;
  expires_at: number;
  command_hint: string;
  bot_name?: string | null;
  bot_connected?: boolean;
  ws_enabled?: boolean;
  brand?: FeishuBrand | string;
}

export type FeishuBrand = "feishu" | "lark";
export type BotConnectionState =
  | "disconnected"
  | "connecting"
  | "connected"
  | "reconnecting"
  | "not_ready"
  | "unauthorized"
  | "failed";
export type BotConnectionStage = "fetch_token" | "dial_ws" | "wait_first_frame";
export interface BotChatSummary {
  chat_id: string;
  name: string;
}

export interface FeishuDocDiagItem {
  title: string;
  url: string;
  status: "ok" | "missing_app_scope" | "missing_collaborator" | "error";
  summary: string;
  error_code?: string | null;
  fix_steps: string[];
  fix_url?: string | null;
}

export interface FeishuDiagCheck {
  id: string;
  title: string;
  status: "ok" | "warn" | "error" | "skipped";
  summary: string;
  detail?: string | null;
  error_code?: string | null;
  fix_label?: string | null;
  fix_url?: string | null;
  fix_steps: string[];
}

export interface FeishuDiagnosticsReport {
  checked_at: number;
  brand: FeishuBrand;
  app_id: string;
  bot_name?: string | null;
  bot_open_id?: string | null;
  overall_ok: boolean;
  checks: FeishuDiagCheck[];
  chats: BotChatSummary[];
  docs: FeishuDocDiagItem[];
  console_version_url: string;
  console_auth_url: string;
  console_security_url: string;
}

export interface FeishuVerifyPingView {
  ping_id?: string | null;
  message_id?: string | null;
  status: "idle" | "sent" | "confirmed" | "expired";
  sent_at?: number | null;
  expires_at?: number | null;
  confirmed_at?: number | null;
  confirmed_by?: string | null;
  last_verified_at?: number | null;
}

export interface BotStatusSnapshot {
  state: BotConnectionState;
  reason: string | null;
  stage?: BotConnectionStage | null;
  brand: FeishuBrand;
  bot_open_id: string | null;
  bot_name: string | null;
  connected_at: number | null;
  last_attempt_at?: number | null;
  last_error?: string | null;
  last_error_code?: string | null;
  next_retry_at?: number | null;
  last_event_at: number | null;
  events_received: number;
  reconnects: number;
  last_send_error?: string | null;
  last_send_error_at?: number | null;
}
export interface FeishuManualSetupGuide {
  scopes_import_json: Record<string, any>;
  events: string[];
  callbacks: string[];
}
export interface FeishuPairingCodeView {
  code: string;
  expires_at: number;
  command_hint: string;
}
export interface FeishuBotConfigView {
  enabled: boolean;
  app_id: string;
  has_app_secret: boolean;
  brand: FeishuBrand;
  owner_open_id: string | null;
  owner_name: string | null;
  default_project_id: string | null;
  allow_others: boolean;
  storage_backend: string;
  status: BotStatusSnapshot;
  pairing: FeishuPairingCodeView | null;
  manual_guide: FeishuManualSetupGuide;
}
export interface FeishuRegistrationView {
  session_id: string;
  qr_url: string;
  qr_svg: string;
  expires_at: number;
  interval_secs: number;
  brand: FeishuBrand;
}
export interface FeishuQrPollResponse {
  status: "pending" | "completed" | "expired" | "denied" | "error";
  interval_secs?: number | null;
  brand?: FeishuBrand | null;
  message?: string | null;
  config?: FeishuBotConfigView | null;
}
export interface HubFeishuDispatchSummary {
  id: string;
  target_user_id: string;
  target_user_name: string;
  sender_name: string | null;
  chat_type: string;
  chat_name: string | null;
  project_hint: string | null;
  prompt: string;
  status: string;
  task_title: string | null;
  branch: string | null;
  created_at: number;
  updated_at: number;
}

export interface GrafanaDatasource {
  uid: string; id: number | null; name: string; ds_type: string; is_default: boolean;
}
export interface GrafanaConfigView {
  enabled: boolean;
  url: string;
  token_configured: boolean;
  credential_backend: string;
  credential_backend_label: string;
  credential_error: string | null;
  datasource_uid: string;
  datasource_name: string;
  discovered_datasources: GrafanaDatasource[];
  enabled_project_ids: string[];
  default_window_minutes: number;
  max_window_minutes: number;
  max_lines: number;
  last_checked_at: number | null;
  last_error: string | null;
}

export type ConnectorTransport = "mcp_http" | "mcp_stdio" | "legacy_grafana";
export type ConnectorAuthMode = "none" | "env_var" | "keyring";
export type ConnectorProjectScope = "all" | "selected";

export interface ConnectorToolInfo {
  name: string;
  description: string;
  read_only: boolean;
  reason: string;
}

export interface ConnectorView {
  id: string;
  name: string;
  server_name: string;
  enabled: boolean;
  transport: ConnectorTransport;
  url: string;
  command: string;
  args: string[];
  auth_mode: ConnectorAuthMode;
  token_env_var: string;
  env_var_present: boolean;
  token_configured: boolean;
  credential_error: string | null;
  readonly_only: boolean;
  project_scope: ConnectorProjectScope;
  enabled_project_ids: string[];
  discovered_tools: ConnectorToolInfo[];
  last_checked_at: number | null;
  last_error: string | null;
  legacy_source: string | null;
  grafana: GrafanaConfigView | null;
  created_at: number;
  updated_at: number;
}

export interface ConnectorListResponse {
  connectors: ConnectorView[];
  credential_backend: string;
  credential_backend_label: string;
  windows_env_settings_supported: boolean;
}

export interface SaveConnectorRequest {
  id?: string;
  name?: string;
  enabled?: boolean;
  transport?: ConnectorTransport;
  url?: string;
  command?: string;
  args?: string[];
  auth_mode?: ConnectorAuthMode;
  token_env_var?: string;
  token?: string;
  clear_token?: boolean;
  readonly_only?: boolean;
  project_scope?: ConnectorProjectScope;
  enabled_project_ids?: string[];
  datasource_uid?: string;
  datasource_name?: string;
  default_window_minutes?: number;
  max_window_minutes?: number;
  max_lines?: number;
}

export interface ConnectorTestResult {
  ok: boolean;
  message: string;
  server_name: string | null;
  server_version: string | null;
  protocol_version: string | null;
  latency_ms: number;
  tools: ConnectorToolInfo[];
  readonly_count: number;
  filtered_write_count: number;
  sample_labels: string[];
}

export interface PluginConfigProperty {
  type: "string" | "number" | "integer" | "boolean" | string;
  prop_type?: string;
  title: string;
  description?: string | null;
  default?: unknown;
  enum?: string[];
  enum_values?: string[];
  required?: boolean;
}

export interface PluginSecretDecl {
  key: string;
  label: string;
  required: boolean;
  inject_header?: string | null;
}

export interface PluginProcessPerm {
  runtime: string;
  entrypoint: string;
  args: string[];
}

export interface PluginPermissions {
  fs: string[];
  net: string[];
  secrets: PluginSecretDecl[];
  process?: PluginProcessPerm | null;
}

export interface PluginPermissionDiff {
  has_escalation: boolean;
  added_fs: string[];
  added_net: string[];
  added_secrets: string[];
  process_changed: boolean;
}

export interface PluginManifest {
  slug: string;
  name: string;
  version: string;
  plugin_api_version: string;
  summary: string;
  author: string;
  homepage?: string | null;
  activation_events: string[];
  permissions: PluginPermissions;
  contributes: {
    agents: { id: string; name: string; driver: string; command: string; args: string[]; rule_dir?: string | null; skills_dir?: string | null }[];
    channels: { id: string; title: string; supports_cards: boolean; supports_webhook: boolean }[];
    mcp: { id: string; title: string; transport: string; url: string; command: string; args: string[]; readonly_only: boolean; env_guard: boolean }[];
    hooks: { event: string; protocol: string; timeout_ms?: number | null }[];
    kb_sources: { id: string; title: string }[];
    commands: { id: string; title: string }[];
  };
  config_schema: {
    properties: Record<string, PluginConfigProperty>;
  };
}

export interface PluginRuntimeCheck {
  runtime: string;
  available?: boolean;
  found?: boolean;
  resolved_binary?: string | null;
  resolved_path?: string | null;
  hint?: string | null;
}

export interface PluginSecretStatus {
  key: string;
  label: string;
  required: boolean;
  configured: boolean;
  inject_header?: string | null;
}

export interface PluginView {
  slug: string;
  name: string;
  version: string;
  plugin_api_version: string;
  api_compatible: boolean;
  summary: string;
  author: string;
  author_pubkey?: string | null;
  digest: string;
  source_kind: "mpkg" | "url" | "dev_link" | "hub_store" | string;
  source_ref: string;
  hub_space_id?: string | null;
  hub_item_id?: string | null;
  hub_version?: number | null;
  enabled: boolean;
  running: boolean;
  disabled_reason?: string | null;
  security_flagged: boolean;
  crash_count: number;
  last_error?: string | null;
  stderr_tail?: string | null;
  capabilities: string[];
  manifest: PluginManifest;
  granted_permissions: PluginPermissions;
  pending_permissions?: PluginPermissions | null;
  pending_permission_diff?: PluginPermissionDiff | null;
  runtime_check?: PluginRuntimeCheck | null;
  secrets_status: PluginSecretStatus[];
  project_scope: "all" | "selected" | string;
  enabled_project_ids: string[];
  config: Record<string, unknown>;
  installed_at: number;
  updated_at: number;
}

export interface PluginListResponse {
  developer_mode: boolean;
  credential_backend_label: string;
  plugins: PluginView[];
}

export interface PluginPreviewResponse {
  manifest: PluginManifest;
  digest: string;
  author_pubkey?: string | null;
  signed: boolean;
  api_compatible: boolean;
  capabilities: string[];
  is_upgrade: boolean;
  existing_version?: string | null;
  permission_diff: PluginPermissionDiff;
  runtime_check?: PluginRuntimeCheck | null;
  scan_report: StoreScanReport;
}

export interface PluginInstallOutcome {
  record: {
    slug: string;
    name: string;
    version: string;
  };
  is_upgrade: boolean;
  suspended_for_permissions: boolean;
  suspended_for_api_version: boolean;
  permission_diff?: PluginPermissionDiff | null;
}

export interface ContributedCommandView {
  plugin_slug: string;
  plugin_name: string;
  command_id: string;
  title: string;
}

export interface HubPluginStatusEntry {
  item_id: string;
  security: boolean;
  status_reason?: string | null;
  latest_version?: number | null;
}

export interface StorePluginPackageRead {
  name: string;
  summary: string;
  slug: string;
  version: string;
  files: StoreFile[];
}

export type EngineEvent =
  | { type: "task_updated"; task: Task }
  | { type: "task_removed"; task_id: string }
  | { type: "session_updated"; task_id: string; session: Session }
  | { type: "turn_updated"; task_id: string; turn: Turn }
  | { type: "quota_changed" }
  | { type: "race_updated"; race_id: string; status: RaceGroup["status"] }
  | { type: "relay_updated"; task_id: string; done?: boolean }
  | { type: "acceptance_updated"; task_id: string }
  | { type: "usage_updated"; task_id: string; usage: TurnUsage }
  | { type: "item_appended"; task_id: string; item: TurnItem }
  | { type: "job_updated"; task_id: string; job: TaskJob }
  | {
      type: "task_progress";
      task_id: string;
      stage: string;
      label: string;
      model?: string | null;
      effort?: string | null;
      started_at: number;
      frozen_at?: number | null;
    }
  | { type: "item_live"; task_id: string; turn_id: string; item: any }
  | { type: "delta"; task_id: string; turn_id: string; item_id: string; kind: string; delta: string }
  | { type: "plan_updated"; task_id: string; turn_id: string; plan: any }
  | { type: "diff_updated"; task_id: string; turn_id: string }
  | {
      type: "notify";
      task_id: string;
      title: string;
      body: string;
      level: string;
      engine?: string | null;
      additions?: number | null;
      deletions?: number | null;
    }
  | {
      type: "agent_setup_required";
      source: string;
      title: string;
      reason: string;
      capsule_no?: number | null;
      dispatch_id?: string | null;
      installed_unready?: string[];
    }
  | { type: "engine_status"; running: boolean; message: string | null };

export interface ReadyAgentSummary {
  id: string;
  name: string;
  vendor: string;
  version?: string | null;
  account_summary?: string | null;
}

export interface UnreadyAgentSummary {
  id: string;
  name: string;
  vendor: string;
  enabled: boolean;
  found: boolean;
  state: ProbeState;
  reason: string;
  install_hint: string;
  login_hint: string;
}

export interface AgentReadinessReport {
  selected_agent: string | null;
  selected_ready: boolean;
  selected_name: string | null;
  selected_enabled: boolean;
  selected_found: boolean;
  selected_state: ProbeState | null;
  selected_reason: string | null;
  selected_install_hint: string | null;
  selected_login_hint: string | null;
  ready_agents: ReadyAgentSummary[];
  installed_unready: UnreadyAgentSummary[];
  recommended_agent: string | null;
  summary: string;
}

export type CloseBehavior = "ask" | "minimize" | "quit";

export interface AutostartState {
  enabled: boolean;
  start_minimized: boolean;
  supported: boolean;
  mechanism: string;
}

export interface DesktopCapabilities {
  os: string;
  tray_ready: boolean;
  notifications_enabled: boolean;
  aumid_registered: boolean;
  autostart: AutostartState;
  dpi_awareness: string;
  scale_factor: number;
}

/** 边聊提问时附带的引用：选中的文字，或单个文件的改动 */
export interface SideContext { turn_id?: string; item_id?: string; turn_ordinal?: number; source_label?: string; quote?: string; file_path?: string }
export interface SideChat {
  id: string; task_id: string; title: string; agent: string; model: string | null; effort: string | null;
  context: SideContext | null; created_at: number; updated_at: number; question_count: number; streaming: boolean;
}
export interface SideMessage {
  id: string; chat_id: string; ordinal: number; role: "user" | "assistant"; content: string; reasoning: string | null;
  status: "streaming" | "completed" | "interrupted" | "failed"; error: string | null; citations: string[]; usage: QaUsage | null;
  created_at: number; updated_at: number;
}
export interface RaceGroup {
  id: string;
  space_id: string;
  project_id: string | null;
  title: string;
  prompt: string;
  base_ref: string | null;
  base_commit: string | null;
  scratch: boolean;
  read_only_start: boolean;
  /** `all_failed`：全部停下且没有一路完成，可重试或结束 */
  status: "running" | "ready_to_pick" | "all_failed" | "merged" | "picked" | "abandoned";
  winner_task_id: string | null;
  target_branch: string | null;
  undo_ref: string | null;
  losers_cleaned_at: number | null;
  created_at: number;
  updated_at: number;
}
export interface RaceEntryScorecard {
  ordinal: number;
  task_id: string;
  engine: string;
  model: string | null;
  effort: string | null;
  disposition: "pending" | "winner" | "discarded";
  task_status: Task["status"];
  turn_status: Turn["status"] | null;
  busy: boolean;
  branch: string | null;
  cwd_exists: boolean;
  archived: boolean;
  /** 已结束回合的累计用时；进行中的部分按 running_since 计 */
  elapsed_ms: number;
  running_since: number | null;
  total_tokens: number;
  changed_files: number;
  additions: number;
  deletions: number;
  dirty_count: number;
  test_passed: number;
  test_failed: number;
  drift_status: string | null;
}
export interface RaceGroupDetail { group: RaceGroup; entries: RaceEntryScorecard[] }
export interface RaceMembership { race_id: string; ordinal: number; total: number; disposition: RaceEntryScorecard["disposition"]; status: RaceGroup["status"]; title: string }
export interface RaceFileRow { path: string; cells: { ordinal: number; status: string; additions: number; deletions: number; binary: boolean }[] }
export interface RaceCleanupReport { cleaned: number; snapshots: number; kept: { task_id: string; ordinal: number; reason: string }[] }
export interface CreateRaceRequest {
  input: { source?: TaskSource; title?: string | null; project_id?: string | null; space_id?: string | null; scratch?: boolean; base_ref?: string | null };
  first: { text: string; attachments: string[]; read_only: boolean; pinned_kb: string[]; excluded_kb: string[]; task_profile: TaskProfile | null; slot_overrides: Record<string, string> | null };
  contestants: { engine: string; model: string | null; effort: string | null }[];
}

export type RelayRole = "plan" | "execute" | "review";
export interface NewRelayLeg { role: RelayRole; engine: string; model: string | null; effort: string | null; instruction: string }
/** `auto` 缺省即全自动 */
export interface RelayPlan { auto?: boolean; legs: NewRelayLeg[]; criteria: string[]; allowed_paths: string[]; forbidden_paths: string[]; verify_commands: string[] }
export interface FilePointer { path: string; lines: string | null; why: string }
/** 前棒按固定格式产出的交接内容 */
export interface HandoffPacket {
  summary: string; steps: string[]; must_read: FilePointer[]; optional_read: FilePointer[];
  inferences: { claim: string; path: string | null }[]; ruled_out: { what: string; why: string }[];
  risks: string[]; questions: string[]; acceptance: { id: string; status: string; evidence: string }[];
  proposed_criteria: string[]; proposed_verify: string[]; verdict: string | null; blocked: string | null;
}
export interface RelayChecks {
  changed: { path: string; status: string; additions: number; deletions: number }[];
  violations: { path: string; reason: string }[]; between: string[]; head_moved: string | null;
  refs: { path: string; source: string; exists: boolean; read: string; changed: boolean }[];
  missing_criteria: string[]; snapshot_error: string | null;
}
export interface RelayLeg {
  ordinal: number; role: RelayRole; engine: string; model: string | null; effort: string | null;
  status: "pending" | "running" | "awaiting" | "interrupted" | "confirmed"; turn_id: string | null;
  instruction: string; attempt: number; before: { tree: string } | null; after: { tree: string } | null; output: string;
  packet: HandoffPacket | null; packet_error: string | null; checks: RelayChecks | null; note: string; accepted_violations: boolean; auto_passed?: boolean; /** 全自动在本棒停下的原因 */ hold?: string | null;
  failure_kind: string | null; failure: string | null; started_at: number | null; ended_at: number | null;
}
export interface RelayVerifyRun { tree: string; results: { command: string; exit_code: number | null; note: string | null; duration_ms: number; output: string }[]; mutated: string[]; at: number }
export interface RelayChain {
  id: string; task_id: string; status: "running" | "awaiting" | "done" | "ended"; current: number; auto: boolean;
  spec: { goal: string; background: string | null; criteria: { id: string; text: string }[]; allowed_paths: string[]; forbidden_paths: string[]; verify_commands: string[] };
  verify: RelayVerifyRun | null; rollbacks: { ordinal: number; saved: { reference: string }; files: string[]; at: number; undone: boolean; partial: boolean }[];
  legs: RelayLeg[]; created_at: number; updated_at: number;
}
export interface RelayView { chain: RelayChain; busy: boolean; verifying: boolean; verify_fresh: boolean; drifted: string[]; in_place: boolean }
export interface RelayDecision {
  ordinal: number; packet?: HandoffPacket; note: string; accept_violations: boolean;
  criteria?: string[]; allowed_paths?: string[]; forbidden_paths?: string[]; verify_commands?: string[]; append?: NewRelayLeg[]; next?: NewRelayLeg;
}

export interface SideChatDetail { chat: SideChat; messages: SideMessage[] }
export type SideChatEvent =
  | { type: "status"; chat_id: string; message_id: string; text: string }
  | { type: "delta"; chat_id: string; message_id: string; kind: "agent" | "reasoning"; offset: number; delta: string }
  | { type: "done"; chat_id: string; task_id: string; message: SideMessage };

/** 任务在本机可打开的目录；不存在或在其他设备上时为 null */
export interface TaskPlaces { project: string | null; worktree: string | null; session: string | null }

/** 单 Agent 代理设置；密码只存本机，界面只知道是否已设置。 */
export interface AgentProxy { mode: "inherit" | "direct" | "custom"; url: string; no_proxy: string; username: string; has_password: boolean }

/** 终端里已有的 Claude Code / Codex 会话，按目录分组。 */
export interface NativeSessionGroup {
  dir: string; display: string; exists: boolean; project_id?: string | null; project_name?: string | null;
  sessions: { engine: string; id: string; title: string; turns: number; started_at: number; last_at: number; branch?: string | null; automated: boolean; task_id?: string | null }[];
}

export const api = {
  appInfo: () => invoke<AppInfo>("app_info"),
  pilotEnvCheck: () => invoke<PilotEnvCheck>("pilot_env_check"),
  gitEnableLongpaths: () => invoke<GitProbe>("git_enable_longpaths"),
  envSelfCheck: () => invoke<EnvSelfCheckReport>("env_self_check"),
  agentConnectivityTest: (req: { agentId: string; model?: string | null; effort?: string | null; timeoutMs?: number }) =>
    invoke<AgentConnectivityResult>("agent_connectivity_test", {
      agentId: req.agentId,
      model: req.model ?? null,
      effort: req.effort ?? null,
      timeoutMs: req.timeoutMs ?? 5000,
    }),
  desktopFrontendReady: () => invoke<void>("desktop_frontend_ready"),
  desktopCapabilities: () => invoke<DesktopCapabilities>("desktop_capabilities"),
  getAutostart: () => invoke<AutostartState>("get_autostart"),
  setAutostart: (enabled: boolean, startMinimized = true) =>
    invoke<AutostartState>("set_autostart", { enabled, startMinimized }),
  onboardingDone: () => invoke<boolean>("onboarding_done"),
  onboardingComplete: () => invoke<void>("onboarding_complete"),
  getNotificationsEnabled: () => invoke<boolean>("get_notifications_enabled"),
  setNotificationsEnabled: (enabled: boolean) =>
    invoke<boolean>("set_notifications_enabled", { enabled }),
  getAwayFeishu: () => invoke<{ enabled: boolean; ready: boolean }>("get_away_feishu"),
  setAwayFeishu: (enabled: boolean) => invoke<boolean>("set_away_feishu", { enabled }),
  notifyTest: () => invoke<void>("notify_test"),
  getCloseBehavior: () => invoke<CloseBehavior>("get_close_behavior"),
  setCloseBehavior: (behavior: CloseBehavior) => invoke<CloseBehavior>("set_close_behavior", { behavior }),
  confirmWindowClose: (action: "minimize" | "quit", remember: boolean) =>
    invoke<void>("confirm_window_close", { action, remember }),
  collectDiagnosticsSnapshot: (req?: DiagnosticCollectRequest) =>
    invoke<DiagnosticSnapshot>("collect_diagnostics_snapshot", { req: req ?? null }),
  diagnosticsRecordClientEvent: (level: string, source: string, message: string) =>
    invoke<void>("diagnostics_record_client_event", { level, source, message }),
  copyToClipboard: (text: string) => invoke<void>("copy_to_clipboard", { text }),
  exportDiagnosticsBundle: (req?: ExportDiagnosticsBundleRequest) =>
    invoke<ExportDiagnosticsResult>("export_diagnostics_bundle", { req: req ?? null }),
  exportDiagnostics: () => invoke<string>("export_diagnostics"),
  storageInfo: () => invoke<StorageInfo>("storage_info"),
  storageSetExecDir: (dir: string | null) => invoke<StorageInfo>("storage_set_exec_dir", { dir }),
  storageMigrate: (targetDir: string, migrateExisting: boolean, cleanupOld: boolean) =>
    invoke<MigrationReport>("storage_migrate", { targetDir, migrateExisting, cleanupOld }),
  codexProbe: () => invoke<CodexProbe>("codex_probe"),
  codexConfigDiagnose: (errorHint?: string | null) =>
    invoke<CodexConfigDiagnosis>("codex_config_diagnose", { errorHint: errorHint ?? null }),
  codexConfigRepair: (choices?: CodexConfigBoolChoice[] | null) =>
    invoke<CodexConfigRepairResult>("codex_config_repair", { choices: choices ?? null }),
  agentQuotas: () => invoke<AgentQuotaCard[]>("agent_quotas"),
  agentsList: () => invoke<AgentConfig[]>("agents_list"),
  agentSetupCommand: (agentId: string, action: "install" | "login") => invoke<string | null>("agent_setup_command", { agentId, action }),
  agentSetupRun: (agentId: string, action: "install" | "login") => invoke<void>("agent_setup_run", { agentId, action }),
  agentInstallCommand: (agentId: string) => invoke<string | null>("agent_install_command", { agentId }),
  agentInstall: (agentId: string) => invoke<AgentUpgradeResult>("agent_install", { agentId }),
  agentUpgradeWhenIdle: (agentId: string) => invoke<boolean>("agent_upgrade_when_idle", { agentId }),
  agentUpgradeCancel: (agentId: string) => invoke<boolean>("agent_upgrade_cancel", { agentId }),
  agentUpgradesQueued: () => invoke<string[]>("agent_upgrades_queued"),
  agentProxyGet: (agentId: string) => invoke<AgentProxy>("agent_proxy_get", { agentId }),
  agentProxySave: (agentId: string, proxy: AgentProxy, password: string | null) => invoke<AgentProxy>("agent_proxy_save", { agentId, proxy, password }),
  agentProxyTest: (agentId: string, proxy: AgentProxy, password: string | null) => invoke<number>("agent_proxy_test", { agentId, proxy, password }),
  nativeSessionsScan: (days: number) => invoke<NativeSessionGroup[]>("native_sessions_scan", { days }),
  nativeSessionsImport: (picks: { engine: string; id: string }[]) =>
    invoke<{ imported: number; skipped: number; failed: string[]; task_id?: string | null }>("native_sessions_import", { picks }),
  agentsScan: (forceRefresh = false) => invoke<AgentDiscovery[]>("agents_scan", { forceRefresh }),
  agentProfileInspect: (agentId: string, projectId?: string | null, forceRefresh = false) =>
    invoke<AgentNativeProfile>("agent_profile_inspect", {
      agentId,
      projectId: projectId ?? null,
      forceRefresh,
    }),
  agentRulePreview: (agentId: string, rawPath: string, projectId?: string | null) =>
    invoke<string>("agent_rule_preview", {
      agentId,
      rawPath,
      projectId: projectId ?? null,
    }),
  agentExtensionOverridesGet: () => invoke<AgentExtensionOverrides>("agent_extension_overrides_get"),
  agentExtensionOverridesSave: (agentId: string, projectId: string | null, scope: AgentOverrideScope) =>
    invoke<AgentExtensionOverrides>("agent_extension_overrides_save", { agentId, projectId, scope }),
  openRuleInEditor: (agentId: string, rawPath: string, projectId?: string | null) =>
    invoke<void>("open_rule_in_editor", {
      agentId,
      rawPath,
      projectId: projectId ?? null,
    }),
  revealAgentConflictPaths: (agentId: string, paths: string[], projectId?: string | null) =>
    invoke<number>("reveal_agent_conflict_paths", {
      agentId,
      paths,
      projectId: projectId ?? null,
    }),
  agentsSave: (config: AgentConfig) => invoke<AgentConfig[]>("agents_save", { config }),
  agentsToggle: (id: string, enabled: boolean) => invoke<AgentConfig[]>("agents_toggle", { id, enabled }),
  agentsRemove: (id: string) => invoke<AgentConfig[]>("agents_remove", { id }),
  agentsEnableDetected: () => invoke<AgentDiscovery[]>("agents_enable_detected"),
  agentsReadinessCheck: (agentId?: string | null, refresh = false) =>
    invoke<AgentReadinessReport>("agents_readiness_check", {
      agentId: agentId ?? null,
      refresh,
    }),
  agentProbe: (agentId: string, opts?: { probeId?: string; relaxTimeout?: boolean }) =>
    invoke<AgentProbe>("agent_probe", {
      agentId,
      probeId: opts?.probeId ?? null,
      relaxTimeout: opts?.relaxTimeout ?? false,
    }),
  acpAdaptiveStatus: () => invoke<AcpAdaptiveStatus>("acp_adaptive_status"),
  acpResetAdaptiveDefaults: () => invoke<AcpAdaptiveStatus>("acp_reset_adaptive_defaults"),
  openAgentProbeLogDir: () => invoke<string>("open_agent_probe_log_dir"),
  readAgentProbeLog: (maxBytes?: number) =>
    invoke<AgentProbeLogView>("read_agent_probe_log", { maxBytes: maxBytes ?? 16384 }),
  agentsCheckVersions: (agentId?: string | null) =>
    invoke<AgentVersionInfo[]>("agents_check_versions", { agentId: agentId ?? null }),
  agentUpgrade: (agentId: string) => invoke<AgentUpgradeResult>("agent_upgrade", { agentId }),
  agentModels: (agentId: string, refresh = false) => invoke<ModelInfo[]>("agent_models", { agentId, refresh }),
  attachInspect: (paths: string[]) => invoke<({ Ok: Attachment } | { Err: string })[]>("attach_inspect", { paths }),
  attachPaste: (name: string, data: string) => invoke<Attachment>("attach_paste", { name, data }),
  attachPreview: (path: string) => invoke<string>("attach_preview", { path }),
  getSettings: () => invoke<EngineSettings>("get_settings"),
  saveSettings: (settings: EngineSettings) => invoke<void>("save_settings", { settings }),
  basePrompt: () => invoke<string>("base_prompt"),
  listSpaces: () => invoke<Space[]>("list_spaces"),
  listProjects: () => invoke<ProjectView[]>("list_projects"),
  addProject: (path: string, spaceId?: string | null) => invoke<ProjectView>("add_project", { path, spaceId: spaceId ?? null }),
  /** 查找本机 Git 仓库；不传目录时用默认范围。只在用户点扫描后调用。 */
  scanLocalRepos: (root?: string | null) => invoke<RepoScanReport>("scan_local_repos", { root: root ?? null }),
  /** 去掉本机路径与凭据，返回可直接预览、复制、保存的文本。 */
  exportPreview: (text: string, workspace: string | null, project: string | null) => invoke<string>("export_preview", { text, workspace, project }),
  /** 由系统对话框选位置；取消返回 null，成功返回文件名。 */
  exportSave: (name: string, text: string) => invoke<string | null>("export_save", { name, text }),
  cancelRepoScan: () => invoke<void>("cancel_repo_scan"),
  bindProjectPath: (projectId: string, path: string) => invoke<ProjectView>("bind_project_path", { projectId, path }),
  recheckProjectWorktree: (projectId: string) => invoke<ProjectView>("recheck_project_worktree", { projectId }),
  unbindProjectPath: (projectId: string) => invoke<ProjectView>("unbind_project_path", { projectId }),
  removeProject: (id: string) => invoke<void>("remove_project", { id }),
  projectDocs: (id: string, extraProjectIds?: string[], envKey?: string | null) =>
    invoke<DocsState>("project_docs", { id, extraProjectIds: extraProjectIds ?? null, envKey: envKey ?? null }),
  readDoc: (id: string, path: string, extraProjectIds?: string[], envKey?: string | null) =>
    invoke<string>("read_doc", { id, path, extraProjectIds: extraProjectIds ?? null, envKey: envKey ?? null }),
  kbApifox: (id: string, project: string | null) => invoke<number>("kb_apifox", { id, project }),
  kbSnapshot: (id: string, extraProjectIds?: string[], refresh = false, envKey?: string | null) =>
    invoke<KbSnapshot>("kb_snapshot", { id, extraProjectIds: extraProjectIds ?? null, refresh, envKey: envKey ?? null }),
  kbList: (id: string, extraProjectIds?: string[], envKey?: string | null) =>
    invoke<KbEntry[]>("kb_list", { id, extraProjectIds: extraProjectIds ?? null, envKey: envKey ?? null }),
  kbHealth: (id: string, envKey?: string | null) => invoke<KbHealth>("kb_health", { id, envKey: envKey ?? null }),
  kbSearch: (id: string, query: string, extraProjectIds?: string[], envKey?: string | null) =>
    invoke<KbHit[]>("kb_search", { id, query, extraProjectIds: extraProjectIds ?? null, envKey: envKey ?? null }),
  kbPlan: (
    id: string,
    prompt: string,
    opts?: {
      pinned?: string[] | null;
      excluded?: string[] | null;
      taskId?: string | null;
      agent?: string | null;
      readOnly?: boolean;
      taskProfile?: TaskProfile | "auto" | null;
      hasRequirementLink?: boolean;
      isCapsuleRelay?: boolean;
      slotOverrides?: Record<string, string> | null;
    },
  ) =>
    invoke<KnowledgeManifest>("kb_plan", {
      id,
      prompt,
      pinned: opts?.pinned ?? null,
      excluded: opts?.excluded ?? null,
      taskId: opts?.taskId ?? null,
      agent: opts?.agent ?? null,
      readOnly: opts?.readOnly ?? null,
      taskProfile: opts?.taskProfile ?? null,
      hasRequirementLink: opts?.hasRequirementLink ?? null,
      isCapsuleRelay: opts?.isCapsuleRelay ?? null,
      slotOverrides: opts?.slotOverrides ?? null,
    }),
  taskKbPrefsGet: (taskId: string) => invoke<TaskKbPrefs>("task_kb_prefs_get", { taskId }),
  taskKbPrefsSet: (
    taskId: string,
    pinned: string[],
    excluded: string[],
    taskProfile?: TaskProfile | "auto" | null,
    slotOverrides?: Record<string, string> | null,
  ) =>
    invoke<TaskKbPrefs>("task_kb_prefs_set", {
      taskId,
      pinned,
      excluded,
      taskProfile: taskProfile ?? null,
      slotOverrides: slotOverrides ?? null,
    }),
  kbCreate: (id: string, m: { category: string; title: string; tags: string[]; covers: string[]; target_root?: string | null }) =>
    invoke<string>("kb_create", { id, category: m.category, title: m.title, tags: m.tags, covers: m.covers, targetRoot: m.target_root ?? null }),
  kbSave: (id: string, path: string, content: string, expected: string) => invoke<void>("kb_save", { id, path, content, expected }),
  kbMeta: (id: string, path: string, m: { category: string; tags: string[]; covers: string[] }) => invoke<void>("kb_meta", { id, path, ...m }),
  kbVerify: (id: string, path: string) => invoke<void>("kb_verify", { id, path }),
  kbQaAgents: () => invoke<QaAgentInfo[]>("kb_qa_agents"),
  kbQaPreview: (id: string, question: string, focusPath?: string | null, extraProjectIds?: string[], envKey?: string | null) =>
    invoke<KbQaContext>("kb_qa_preview", {
      id,
      question,
      focusPath: focusPath ?? null,
      extraProjectIds: extraProjectIds ?? null,
      envKey: envKey ?? null,
    }),
  kbQaAsk: (req: {
    project_id: string; extra_project_ids?: string[]; env_key?: string | null; agent: string; model?: string | null; effort?: string | null;
    question: string; focus_path?: string | null;
    selected_paths?: string[] | null; manual_paths?: string[];
    history?: { question: string; answer: string }[];
    thread_id?: string | null;
  }) => invoke<KbQaStartResult>("kb_qa_ask", { req }),
  taskPlaces: (taskId: string) => invoke<TaskPlaces>("task_places", { taskId }),
  taskOpenFolder: (taskId: string, place: "project" | "worktree") => invoke<void>("task_open_folder", { taskId, place }),
  taskOpenTerminal: (taskId: string) => invoke<void>("task_open_terminal", { taskId }),
  relayCreate: (input: CreateRaceRequest["input"] & { in_place?: boolean }, first: CreateRaceRequest["first"], plan: RelayPlan) => invoke<TaskDetail>("relay_create", { input, first, plan }),
  relayStart: (taskId: string, first: { text: string; attachments: string[] }, plan: RelayPlan) => invoke<RelayView>("relay_start", { taskId, first, plan }),
  acceptanceView: (taskId: string) => invoke<AcceptanceView | null>("acceptance_view", { taskId }),
  acceptanceAdd: (taskId: string, item: NewAcceptanceItem) => invoke<AcceptanceView>("acceptance_add", { taskId, item }),
  acceptanceEdit: (taskId: string, itemId: string, item: NewAcceptanceItem) => invoke<AcceptanceView>("acceptance_edit", { taskId, itemId, item }),
  acceptanceDecide: (taskId: string, itemIds: string[], decision: AcceptanceDecision | null) => invoke<AcceptanceView>("acceptance_decide", { taskId, itemIds, decision }),
  acceptanceAccept: (taskId: string) => invoke<AcceptanceView>("acceptance_accept", { taskId }),
  acceptanceReturn: (taskId: string, note: string) => invoke<Turn>("acceptance_return", { taskId, note }),
  acceptanceCommands: (taskId: string) => invoke<{ commands: string[]; confirmed: boolean }>("acceptance_commands", { taskId }),
  acceptanceSetCommands: (taskId: string, commands: string[]) => invoke<AcceptanceView>("acceptance_set_commands", { taskId, commands }),
  acceptanceApprove: (taskId: string) => invoke<AcceptanceView>("acceptance_approve", { taskId }),
  acceptanceOpen: (projectId: string) => invoke<OpenAcceptanceItem[]>("acceptance_open", { projectId }),
  acceptanceClose: (itemId: string) => invoke<void>("acceptance_close", { itemId }),
  acceptanceRerun: (taskId: string) => invoke<AcceptanceView>("acceptance_rerun", { taskId }),
  acceptanceStop: (taskId: string) => invoke<boolean>("acceptance_stop", { taskId }),
  relayView: (taskId: string) => invoke<RelayView | null>("relay_view", { taskId }),
  relayConfirm: (taskId: string, decision: RelayDecision) => invoke<RelayView>("relay_confirm", { taskId, decision }),
  relayRun: (taskId: string, mode: "start" | "continue" | "redo", agent: { engine: string; model: string | null; effort: string | null } | null) => invoke<RelayView>("relay_run", { taskId, mode, agent }),
  relaySetAuto: (taskId: string, auto: boolean) => invoke<RelayView>("relay_set_auto", { taskId, auto }),
  relayVerify: (taskId: string, commands: string[] | null) => invoke<RelayView>("relay_verify", { taskId, commands }),
  relayStopVerify: (taskId: string) => invoke<void>("relay_stop_verify", { taskId }),
  relayRollback: (taskId: string, ordinal: number, onlyViolations: boolean) => invoke<RelayView>("relay_rollback", { taskId, ordinal, onlyViolations }),
  relayUndoRollback: (taskId: string) => invoke<RelayView>("relay_undo_rollback", { taskId }),
  relayEnd: (taskId: string) => invoke<RelayView>("relay_end", { taskId }),
  relayVerifyDefaults: (projectId: string) => invoke<string[]>("relay_verify_defaults", { projectId }),
  raceCreate: (req: CreateRaceRequest) => invoke<RaceGroupDetail>("race_create", { req }),
  raceDetail: (raceId: string) => invoke<RaceGroupDetail>("race_detail", { raceId }),
  raceMemberships: () => invoke<Record<string, RaceMembership>>("race_memberships"),
  raceCompareFiles: (raceId: string) => invoke<RaceFileRow[]>("race_compare_files", { raceId }),
  raceFileDiff: (raceId: string, taskId: string, path: string) => invoke<string>("race_file_diff", { raceId, taskId, path }),
  raceTakeFile: (raceId: string, fromTask: string, toTask: string, path: string) => invoke<void>("race_take_file", { raceId, fromTask, toTask, path }),
  racePickWinner: (raceId: string, taskId: string, targetBranch: string | null, undoRef: string | null) =>
    invoke<RaceGroupDetail>("race_pick_winner", { raceId, taskId, targetBranch, undoRef }),
  raceCleanupLosers: (raceId: string) => invoke<RaceCleanupReport>("race_cleanup_losers", { raceId }),
  raceUndoMerge: (raceId: string) => invoke<{ detail: RaceGroupDetail; message: string; warnings: string[] }>("race_undo_merge", { raceId }),
  raceAbandon: (raceId: string) => invoke<RaceGroup>("race_abandon", { raceId }),
  sidechatList: (taskId: string) => invoke<SideChat[]>("sidechat_list", { taskId }),
  sidechatDetail: (chatId: string) => invoke<SideChatDetail>("sidechat_detail", { chatId }),
  sidechatAsk: (req: { task_id: string; chat_id: string | null; agent: string; model: string | null; effort: string | null; question: string; context: SideContext | null }) =>
    invoke<SideChatDetail>("sidechat_ask", { req }),
  sidechatStop: (chatId: string) => invoke<void>("sidechat_stop", { chatId }),
  sidechatDelete: (chatId: string) => invoke<boolean>("sidechat_delete", { chatId }),
  kbQaStop: (qaId: string) => invoke<void>("kb_qa_stop", { qaId }),
  projectHistoryEnds: (id: string) => invoke<HistoryEndsConfig>("project_history_ends", { id }),
  projectHistorySaveEnds: (id: string, ends: HistoryEnd[] | null) =>
    invoke<HistoryEndsConfig>("project_history_save_ends", { id, ends }),
  projectHistoryPage: (id: string, query: HistoryQuery) =>
    invoke<HistoryPage>("project_history_page", { id, query }),
  projectHistoryBranches: (id: string) => invoke<BranchInfo[]>("project_history_branches", { id }),
  projectHistorySummarizeStart: (req: {
    project_id: string;
    agent: string;
    model?: string | null;
    effort?: string | null;
    rev?: string | null;
    end_id?: string | null;
    only_important?: boolean;
    max_commits?: number | null;
    title?: string | null;
  }) => invoke<HistorySummarizeStartResult>("project_history_summarize_start", { req }),
  projectHistorySummarizeStop: (summaryId: string) =>
    invoke<void>("project_history_summarize_stop", { summaryId }),
  projectHistoryWriteDoc: (req: {
    project_id: string;
    target_root?: string | null;
    end_id?: string | null;
    rev?: string | null;
    only_important?: boolean;
    max_commits?: number | null;
    title?: string | null;
    slug?: string | null;
    tags?: string[];
    content?: string | null;
    overwrite?: boolean;
  }) => invoke<HistoryWriteDocResult>("project_history_write_doc", { req }),
  scaffoldDocs: (id: string) => invoke<string[]>("scaffold_docs", { id }),
  listTasks: () => invoke<Task[]>("list_tasks"),
  taskBriefs: () => invoke<TaskBrief[]>("task_briefs"),
  taskReport: (id: string) => invoke<TaskReport>("task_report", { id }),
  taskGlance: (id: string, targetBranch?: string | null) =>
    invoke<TaskGlance | null>("task_glance", targetBranch ? { id, targetBranch } : { id }),
  taskSetMergeTarget: (id: string, targetBranch: string | null) =>
    invoke<void>("task_set_merge_target", { id, targetBranch }),
  taskGitMarks: () => invoke<Record<string, TaskGitMark>>("task_git_marks"),
  taskDiffTotals: (taskIds?: string[]) =>
    invoke<Record<string, DiffLineTotals>>("task_diff_totals", { taskIds: taskIds ?? null }),
  turnActivity: (since: number) => invoke<TurnActivity[]>("turn_activity", { since }),
  usageStats: (query: UsageQuery) => invoke<UsageStats>("usage_stats", { query }),
  usageCommitCount: (from: number, to: number, space: string | null, project: string | null) =>
    invoke<UsageCommitCount>("usage_commit_count", { from, to, space, project }),
  /** 弹出保存对话框；取消时返回 false。 */
  saveUsageImage: (png: Uint8Array, name: string) =>
    invoke<boolean>("save_usage_image", png, { headers: { "x-file-name": encodeURIComponent(name) } }),
  copyUsageImage: (png: Uint8Array) => invoke<void>("copy_usage_image", png),
  localGitCommits: (since: number, spaceId?: string | null) =>
    invoke<LocalGitCommitsOverview>("local_git_commits", { since, spaceId: spaceId ?? null }),
  taskDetail: (id: string) => invoke<TaskDetail>("task_detail", { id }),
  createTask: (
    input: { source?: TaskSource; title?: string | null; project_id?: string | null; space_id?: string | null; scratch?: boolean; in_place?: boolean; base_ref?: string | null; engine?: string | null },
    prompt: string,
    attachments: string[] = [],
    model?: string | null,
    effort?: string | null,
    opts?: {
      read_only?: boolean;
      pinned_kb?: string[];
      excluded_kb?: string[];
      task_profile?: TaskProfile | null;
      slot_overrides?: Record<string, string>;
      security_policy?: TaskSecurityPolicy | null;
      acceptance?: AcceptanceOptions | null;
    },
  ) =>
    invoke<TaskDetail>("create_task", {
      input,
      prompt,
      attachments,
      model: model ?? null,
      effort: effort ?? null,
      readOnly: opts?.read_only ?? null,
      pinnedKb: opts?.pinned_kb ?? null,
      excludedKb: opts?.excluded_kb ?? null,
      taskProfile: opts?.task_profile ?? null,
      slotOverrides: opts?.slot_overrides && Object.keys(opts.slot_overrides).length > 0 ? opts.slot_overrides : null,
      securityPolicy: opts?.security_policy ?? null,
      acceptance: opts?.acceptance ?? null,
    }),
  dispatch: (
    taskId: string,
    text: string,
    intent?: string,
    attachments: string[] = [],
    opts?: { agent?: string | null; model?: string | null; effort?: string | null; read_only?: boolean; pinned_kb?: string[]; excluded_kb?: string[]; task_profile?: TaskProfile | null; security_policy?: TaskSecurityPolicy | null },
  ) =>
    invoke<Turn>("dispatch", {
      taskId,
      input: {
        text,
        intent,
        attachments,
        agent: opts?.agent ?? null,
        model: opts?.model ?? null,
        effort: opts?.effort ?? null,
        read_only: opts?.read_only ?? false,
        pinned_kb: opts?.pinned_kb ?? [],
        excluded_kb: opts?.excluded_kb ?? [],
        task_profile: opts?.task_profile ?? null,
        security_policy: opts?.security_policy ?? null,
      },
    }),
  taskSecurityPolicySet: (taskId: string, policy: TaskSecurityPolicy | null) =>
    invoke<TaskSecurityPolicy | null>("task_security_policy_set", { taskId, policy }),
  taskConfirmExecute: (taskId: string, prompt?: string | null) =>
    invoke<Turn>("task_confirm_execute", { taskId, prompt: prompt ?? null }),
  compactTask: (taskId: string) => invoke<Turn>("compact_task", { taskId }),
  taskFork: (taskId: string) => invoke<TaskDetail>("task_fork", { taskId }),
  taskJobs: (taskId: string) => invoke<TaskJob[]>("task_jobs", { taskId }),
  taskJobOutput: (jobId: string) => invoke<JobOutput>("task_job_output", { jobId }),
  /** 不传 jobId 时停止该任务全部运行中作业 */
  taskJobStop: (taskId: string, jobId?: string) => invoke<void>("task_job_stop", { taskId, jobId: jobId ?? null }),
  taskHighlightsList: (taskId: string) => invoke<TaskHighlight[]>("task_highlights_list", { taskId }),
  taskHighlightsAdd: (input: NewTaskHighlight) => invoke<TaskHighlight>("task_highlights_add", { input }),
  taskHighlightsRemove: (taskId: string, highlightId: string) =>
    invoke<boolean>("task_highlights_remove", { taskId, highlightId }),
  interrupt: (taskId: string) => invoke<void>("interrupt", { taskId }),
  respondApproval: (approvalId: string, decision: string) => invoke<void>("respond_approval", { approvalId, decision }),
  pendingApprovals: () => invoke<string[]>("pending_approvals"),
  updateTask: (id: string, update: Record<string, unknown>) => invoke<Task>("update_task", { id, update }),
  deleteTask: (id: string) => invoke<string | null>("delete_task", { id }),
  autoArchivePreview: (days?: number | null) =>
    invoke<AutoArchivePreview>("auto_archive_preview", { days: days ?? null }),
  autoArchiveRun: () => invoke<AutoArchiveReport>("auto_archive_run"),
  taskArchive: (id: string) => invoke<ArchiveTaskResult>("task_archive", { id }),
  taskUnarchive: (id: string) => invoke<ArchiveTaskResult>("task_unarchive", { id }),
  taskWorkspaceReleased: (id: string) => invoke<boolean>("task_workspace_released", { id }),
  worktreeQuotaStatus: () => invoke<WorktreeQuotaStatus>("worktree_quota_status"),
  worktreeQuotaClean: () => invoke<WorktreeQuotaCleanReport>("worktree_quota_clean"),
  diffStat: (taskId: string) => invoke<FileStat[]>("diff_stat", { taskId }),
  diffFile: (taskId: string, path: string) => invoke<string>("diff_file", { taskId, path }),
  gitCurrentBranch: (target: string) => invoke<string | null>("git_current_branch", { target }),
  gitOverview: (target: string, rev?: string | null, limit?: number, sessions = false) => invoke<GitOverview>("git_overview", { target, rev, limit, sessions }),
  gitPreMergeCheck: (target: string, branch: string, targetBranch?: string | null) =>
    invoke<HookFinding[]>("git_pre_merge_check", targetBranch ? { target, branch, targetBranch } : { target, branch }),
  gitOp: (target: string, op: Record<string, unknown>) => invoke<OpResult>("git_op", { target, op }),
  gitCommitDiff: (target: string, hash: string) => invoke<string>("git_commit_diff", { target, hash }),
  gitCommitPrepare: (target: string, opts?: { taskTitle?: string | null; selectedPaths?: string[] | null }) =>
    invoke<CommitPreview>("git_commit_prepare", {
      target,
      taskTitle: opts?.taskTitle ?? null,
      selectedPaths: opts?.selectedPaths ?? null,
    }),
  gitCommitExecute: (target: string, req: ExecuteCommitReq) =>
    invoke<ExecuteCommitResult>("git_commit_execute", { target, req }),
  gitCommitExecuteBatch: (target: string, req: ExecuteCommitBatchReq) =>
    invoke<ExecuteCommitBatchResult>("git_commit_execute_batch", { target, req }),
  gitWorkspaceSplitCheck: (target: string) =>
    invoke<CommitSplitAdvice>("git_workspace_split_check", { target }),
  gitWorkingDiffFile: (target: string, path: string) =>
    invoke<string>("git_working_diff_file", { target, path }),
  gitPushInfo: (target: string, branch?: string | null) =>
    invoke<PushTargetInfo>("git_push_info", { target, branch: branch ?? null }),
  gitSafePush: (target: string, opts?: { remote?: string | null; branch?: string | null }) =>
    invoke<OpResult>("git_safe_push", {
      target,
      remote: opts?.remote ?? null,
      branch: opts?.branch ?? null,
    }),
  gitHookSet: (projectId: string, enabled: boolean) => invoke<HookStatus>("git_hook_set", { projectId, enabled }),
  gitHookListAll: () => invoke<ProjectHookStatus[]>("git_hook_list_all"),
  driftCandidates: (projectId: string) => invoke<RequirementCandidate[]>("drift_candidates", { projectId }),
  driftDocHash: (projectId: string, docPath: string) =>
    invoke<{ path: string; hash: string; snapshot: string }>("drift_doc_hash", { projectId, docPath }),
  driftTaskSpecGet: (taskId: string) => invoke<TaskRequirementSpec | null>("drift_task_spec_get", { taskId }),
  driftTaskSpecSave: (input: UpsertTaskRequirement) =>
    invoke<TaskRequirementSpec>("drift_task_spec_save", { input }),
  driftTaskSpecDelete: (taskId: string) => invoke<void>("drift_task_spec_delete", { taskId }),
  driftTaskSpecRefreshBaseline: (taskId: string) =>
    invoke<TaskRequirementSpec>("drift_task_spec_refresh_baseline", { taskId }),
  driftPolicyGet: (projectId?: string | null) =>
    invoke<EffectiveDriftPolicy>("drift_policy_get", { projectId: projectId ?? null }),
  driftFindTaskForBranch: (projectId: string, branch: string) =>
    invoke<string | null>("drift_find_task_for_branch", { projectId, branch }),
  driftReportsList: (taskId: string) => invoke<DriftReport[]>("drift_reports_list", { taskId }),
  driftRunCheck: (req: DriftRunReq) => invoke<DriftReport>("drift_run_check", { req }),
  driftCheckStop: (auditId: string) => invoke<void>("drift_check_stop", { auditId }),
  driftRecordDecision: (reportId: string, userAction: string, userNote?: string | null) =>
    invoke<DriftReport>("drift_record_decision", {
      reportId,
      userAction,
      userNote: userNote ?? null,
    }),
  driftStartChangeFlow: (taskId: string, reportId: string, note?: string | null) =>
    invoke<DriftChangeFlowResult>("drift_start_change_flow", {
      taskId,
      reportId,
      note: note ?? null,
    }),
  driftSyncReportToKb: (reportId: string) =>
    invoke<DriftReport>("drift_sync_report_to_kb", { reportId }),
  syncStatus: () => invoke<SyncStatus>("sync_status"),
  syncConfigure: (url: string, name: string) => invoke<void>("sync_configure", { url, name }),
  syncDisable: () => invoke<void>("sync_disable"),
  syncNow: () => invoke<SyncReport | null>("sync_now"),
  syncSetShareTitles: (enabled: boolean) => invoke<number>("sync_set_share_titles", { enabled }),
  syncResolveConflict: (conflictId: string, resolution: ConflictResolution) =>
    invoke<void>("sync_resolve_conflict", { conflictId, resolution }),
  syncCompactNow: () => invoke<CompactReport>("sync_compact_now"),
  hubSpaces: () => invoke<HubSpaceState[]>("hub_spaces"),
  capsuleQueue: (spaceId: string, discard?: string) =>
    invoke<{ id: string; title: string; status: number | null }[]>("capsule_queue", { spaceId, discard }),
  hubStreamStatus: () => invoke<HubStreamStatus[]>("hub_stream_status"),
  hubKbPull: (spaceId: string, hubProjectId?: string | null, envKey?: string | null) =>
    invoke<{ ok?: boolean; pulled: number; changed?: number }>("hub_kb_pull", {
      spaceId,
      hubProjectId: hubProjectId ?? null,
      envKey: envKey ?? null,
    }),
  hubKbPush: (projectId: string, envKey?: string | null, forceReset = false) =>
    invoke<{ ok: boolean; report: HubKbSyncReport }>("hub_kb_push", {
      projectId,
      envKey: envKey ?? null,
      forceReset,
    }),
  hubProjectEnvsGuess: (projectId: string) =>
    invoke<HubProjectEnvsResponse>("hub_project_envs_guess", { projectId }),
  hubProjectLocalBranches: (projectId: string) =>
    invoke<string[]>("hub_project_local_branches", { projectId }),
  hubState: (spaceId?: string | null) => invoke<HubState>("hub_state", { spaceId: spaceId ?? null }),
  hubAuth: (url: string, kind: string, body: Record<string, unknown>) =>
    invoke<HubSpaceState>("hub_auth", { url, kind, body }),
  hubLogout: (spaceId?: string | null, removeSpace = false) =>
    invoke<void>("hub_logout", { spaceId: spaceId ?? null, removeSpace }),
  hubSyncProjects: (spaceId: string) => invoke<ProjectView[]>("hub_sync_projects", { spaceId }),
  hubFeishuOAuthStart: (spaceId?: string | null, port?: number | null) =>
    invoke<HubFeishuOAuthStart>("hub_feishu_oauth_start", { spaceId: spaceId ?? null, port: port ?? null }),
  hubFeishuOAuthComplete: (input: string, spaceId?: string | null, state?: string | null) =>
    invoke<HubFeishuMemberBinding>("hub_feishu_oauth_complete", {
      input,
      spaceId: spaceId ?? null,
      state: state ?? null,
    }),
  hubFeishuOAuthCancel: () => invoke<void>("hub_feishu_oauth_cancel"),
  hubBackup: (spaceId: string, action: "initialize" | "refresh" | "sync" | "drill" | "reseal", password?: string) =>
    invoke<void>("hub_backup", { spaceId, action, password }),
  hubRestore: (spaceId: string, newUrl: string, password: string, setupToken?: string) =>
    invoke<HubRestoreResult>("hub_restore", { spaceId, newUrl, password, setupToken: setupToken || null }),
  hubProbe: (url: string, expectedTeamId?: string | null) =>
    invoke<HubProbeResult>("hub_probe", { url, expectedTeamId: expectedTeamId ?? null }),
  hubChangeUrl: (
    spaceId: string,
    newUrl: string,
    username?: string | null,
    password?: string | null,
  ) =>
    invoke<HubSwitchResult>("hub_change_url", {
      spaceId,
      newUrl,
      username: username ?? null,
      password: password ?? null,
    }),
  hubMigrationExport: (
    spaceId: string,
    passphrase: string,
    opts?: { targetHubUrl?: string | null; freeze?: boolean; pickSavePath?: boolean },
  ) =>
    invoke<MigrationExportResult>("hub_migration_export", {
      spaceId,
      passphrase,
      targetHubUrl: opts?.targetHubUrl ?? null,
      freeze: opts?.freeze ?? true,
      pickSavePath: opts?.pickSavePath ?? true,
    }),
  hubMigrationPickFile: () => invoke<MigrationExportResult>("hub_migration_pick_file"),
  hubMigrationImport: (
    newUrl: string,
    filePath: string,
    passphrase: string,
    opts?: { setupToken?: string | null; reconnectFeishu?: boolean },
  ) =>
    invoke<MigrationImportReport>("hub_migration_import", {
      newUrl,
      filePath,
      passphrase,
      setupToken: opts?.setupToken ?? null,
      reconnectFeishu: opts?.reconnectFeishu ?? true,
    }),
  hub: <T = any>(method: string, path: string, body?: unknown, spaceId?: string | null) =>
    invoke<T>("hub_request", { method, path, body, spaceId: spaceId ?? null }),
  storeCheck: (kind: string, agents: string[], files: StoreFile[], metadata: StoreScanMetadata, mcp: StoreMcp | null = null) =>
    invoke<StoreInspection>("store_check", { kind, agents, files, metadata, mcp }),
  storeCheckMetadata: (metadata: StoreScanMetadata) => invoke<StoreScanReport>("store_check_metadata", { metadata }),
  storeReadMcp: (path: string) => invoke<StoreImportedMcp[]>("store_read_mcp", { path }),
  storeInstall: <T = void>(request: Record<string, unknown>) => invoke<T>("store_install", { request }),
  storeLocalList: (projectId: string | null) => invoke<StoreLocalItem[]>("store_local_list", { projectId }),
  storeLocalRead: (projectId: string | null, rawPath: string) => invoke<{ name: string; files: StoreFile[] }>("store_local_read", { projectId, rawPath }),
  storeReadSkill: (dir: string) => invoke<{ name: string; files: StoreFile[] }>("store_read_skill", { dir }),
  capsuleCollectContext: (target: string) => invoke<CapsuleContext>("capsule_collect_context", { target }),
  capsulePrepareRestore: (req: {
    project_id: string; capsule_no: number; title: string; body: string; from_name: string;
    context?: CapsuleContext | null; fetch?: boolean; baseline_choice?: RestoreBaselineChoice;
  }) => invoke<CapsuleRestorePreview>("capsule_prepare_restore", { req }),
  capsulePrepareUnpushedPatch: (target: string, selectedPaths?: string[] | null) =>
    invoke<UnpushedPatchPreview>("capsule_prepare_unpushed_patch", {
      target,
      selectedPaths: selectedPaths ?? null,
    }),
  capsuleVerifyPatchPreview: (projectId: string | null, patchRef: CapsulePatchRef, patchText: string) =>
    invoke<VerifiedPatchPreview>("capsule_verify_patch_preview", {
      projectId,
      patchRef,
      patchText,
    }),
  capsuleAttachmentCacheWrite: (sha256: string, filename: string, dataB64: string) =>
    invoke<string>("capsule_attachment_cache_write", { sha256, filename, dataB64 }),
  capsuleAttachmentCacheRead: (sha256: string) =>
    invoke<{ path: string; data_b64: string } | null>("capsule_attachment_cache_read", { sha256 }),
  taskReadResultPage: (taskId: string, opts?: { turnId?: string | null; startChar?: number; maxChars?: number }) =>
    invoke<TaskResultPage>("task_read_result_page", {
      taskId,
      turnId: opts?.turnId ?? null,
      startChar: opts?.startChar ?? null,
      maxChars: opts?.maxChars ?? null,
    }),
  feishuConfig: () => invoke<FeishuConfigView>("feishu_config"),
  feishuSaveConfig: (req: {
    app_id: string; app_secret?: string | null; clear_secret?: boolean;
    api_base?: string | null; oauth_port?: number | null;
    poll_enabled?: boolean | null; poll_interval_secs?: number | null;
  }) => invoke<FeishuConfigView>("feishu_save_config", { req }),
  feishuTestConnection: () => invoke<FeishuTestResult>("feishu_test_connection"),
  feishuOAuthStart: () => invoke<FeishuOAuthStart>("feishu_oauth_start"),
  feishuOAuthComplete: (input: string) => invoke<FeishuIdentity>("feishu_oauth_complete", { input }),
  feishuOAuthUnbind: () => invoke<void>("feishu_oauth_unbind"),
  feishuListBindings: (projectId?: string | null) => invoke<FeishuBinding[]>("feishu_list_bindings", { projectId: projectId ?? null }),
  feishuAddBinding: (input: { project_id: string; doc_url: string; kind: FeishuDocKind; title?: string | null; sync_to_kb?: boolean; poll_enabled?: boolean }) =>
    invoke<FeishuBinding>("feishu_add_binding", { input }),
  feishuUpdateBinding: (id: string, patch: { title?: string | null; kind?: FeishuDocKind | null; sync_to_kb?: boolean | null; poll_enabled?: boolean | null }) =>
    invoke<FeishuBinding>("feishu_update_binding", { id, ...patch }),
  feishuRemoveBinding: (id: string) => invoke<void>("feishu_remove_binding", { id }),
  feishuListItems: (projectId?: string | null, bindingId?: string | null) =>
    invoke<FeishuItem[]>("feishu_list_items", { projectId: projectId ?? null, bindingId: bindingId ?? null }),
  feishuSyncBinding: (id: string) => invoke<FeishuSyncReport>("feishu_sync_binding", { id }),
  feishuPrepareTaskDraft: (itemId: string) => invoke<FeishuTaskDraft>("feishu_prepare_task_draft", { itemId }),
  feishuSetItemStatus: (id: string, status: FeishuItemStatus, linkedTaskId?: string | null) =>
    invoke<FeishuItem>("feishu_set_item_status", { id, status, linkedTaskId: linkedTaskId ?? null }),
  feishuMentionSources: () => invoke<FeishuMentionSource[]>("feishu_mention_sources"),
  feishuBotConfig: () => invoke<FeishuBotConfigView>("feishu_bot_config"),
  feishuBotSaveConfig: (req: {
    enabled?: boolean | null;
    app_id?: string | null;
    app_secret?: string | null;
    clear_secret?: boolean;
    reuse_doc_app?: boolean;
    brand?: FeishuBrand | null;
    default_project_id?: string | null;
    allow_others?: boolean | null;
  }) => invoke<FeishuBotConfigView>("feishu_bot_save_config", { req }),
  feishuBotQrBegin: (opts?: { brand?: FeishuBrand; name?: string; desc?: string }) =>
    invoke<FeishuRegistrationView>("feishu_bot_qr_begin", {
      brand: opts?.brand ?? null,
      name: opts?.name ?? null,
      desc: opts?.desc ?? null,
    }),
  feishuBotQrPoll: (sessionId: string) =>
    invoke<FeishuQrPollResponse>("feishu_bot_qr_poll", { sessionId }),
  feishuBotQrCancel: () => invoke<void>("feishu_bot_qr_cancel"),
  feishuBotPairingCode: () => invoke<FeishuPairingCodeView>("feishu_bot_pairing_code"),
  feishuBotUnbindOwner: () => invoke<FeishuBotConfigView>("feishu_bot_unbind_owner"),
  feishuBotReconnect: () => invoke<BotStatusSnapshot>("feishu_bot_reconnect"),
  feishuBotDiagnostics: () => invoke<FeishuDiagnosticsReport>("feishu_bot_diagnostics"),
  feishuBotVerifySend: (demo = false) => invoke<FeishuVerifyPingView>("feishu_bot_verify_send", { demo }),
  feishuProbeDocUrl: (url: string) => invoke<FeishuDocProbe>("feishu_probe_doc_url", { url }),
  feishuAppLink: () => invoke<FeishuAppLink>("feishu_app_link"),
  feishuDismissReuse: () => invoke<FeishuAppLink>("feishu_dismiss_reuse"),
  feishuMergePreview: () => invoke<FeishuMergeDocCheck[]>("feishu_merge_preview"),
  feishuMergeApply: () => invoke<FeishuAppLink>("feishu_merge_apply"),
  feishuMergeRollback: () => invoke<FeishuAppLink>("feishu_merge_rollback"),
  feishuBotVerifyStatus: (pingId?: string | null) =>
    invoke<FeishuVerifyPingView>("feishu_bot_verify_status", { pingId: pingId ?? null }),
  reqImportLocalFile: (path: string) => invoke<ImportedRequirementDoc>("req_import_local_file", { path }),
  reqImportFeishuDoc: (url: string) => invoke<ImportedRequirementDoc>("req_import_feishu_doc", { url }),
  reqProjectEnds: (projectId: string) =>
    invoke<{ id: string; name: string; paths: string[] }[]>("req_project_ends", { projectId }),
  reqDecomposeStart: (req: {
    project_id: string;
    doc: ImportedRequirementDoc;
    mode: "agent" | "deterministic";
    agent?: string;
    model?: string | null;
    effort?: string | null;
    extra_instructions?: string | null;
  }) => invoke<ReqDecomposeStartResult>("req_decompose_start", { req }),
  reqDecomposeStop: (runId: string) => invoke<void>("req_decompose_stop", { runId }),
  reqParseOutput: (raw: string, sourceTitle: string, sourceUrl?: string | null) =>
    invoke<DecompositionResult>("req_parse_output", {
      raw,
      sourceTitle,
      sourceUrl: sourceUrl ?? null,
    }),
  reqMergeItems: (items: RequirementDraftItem[], indices: number[]) =>
    invoke<RequirementDraftItem[]>("req_merge_items", { items, indices }),
  reqConfirmLocal: (req: {
    idempotency_key?: string;
    project_id: string;
    batch_title: string;
    source_kind: RequirementSourceKind;
    source_title: string;
    source_ref?: string | null;
    source_url?: string | null;
    agent?: string | null;
    target_binding_id?: string | null;
    write_bitable: boolean;
    items: RequirementDraftItem[];
  }) => invoke<RequirementBatch>("req_confirm_local", { req }),
  reqListLocalBatches: (projectId: string) => invoke<RequirementBatch[]>("req_list_local_batches", { projectId }),
  reqUpdateLocalItemStatus: (
    itemId: string,
    status: string,
    linkedTaskId?: string | null,
    note?: string | null,
    writeback = true,
  ) =>
    invoke<RequirementRecord>("req_update_local_item_status", {
      itemId,
      status,
      linkedTaskId: linkedTaskId ?? null,
      note: note ?? null,
      writeback,
    }),
  connectorsList: () => invoke<ConnectorListResponse>("connectors_list"),
  connectorsSave: (req: SaveConnectorRequest) => invoke<ConnectorView>("connectors_save", { req }),
  connectorsSetEnabled: (id: string, enabled: boolean) =>
    invoke<ConnectorView>("connectors_set_enabled", { id, enabled }),
  connectorsDelete: (id: string) => invoke<void>("connectors_delete", { id }),
  connectorsTestConnection: (id: string) =>
    invoke<ConnectorTestResult>("connectors_test_connection", { id }),
  connectorsOpenEnvSettings: () => invoke<string>("connectors_open_env_settings"),
  pluginsList: () => invoke<PluginListResponse>("plugins_list"),
  pluginsSetDevMode: (enabled: boolean) => invoke<boolean>("plugins_set_dev_mode", { enabled }),
  pluginsPreviewMpkg: (path: string) => invoke<PluginPreviewResponse>("plugins_preview_mpkg", { path }),
  pluginsReadMpkgForStore: (path: string) =>
    invoke<StorePluginPackageRead>("plugins_read_mpkg_for_store", { path }),
  pluginsPreviewFiles: (files: StoreFile[]) =>
    invoke<PluginPreviewResponse>("plugins_preview_files", { files }),
  pluginsInstallMpkg: (path: string, permissionsConfirmed: boolean) =>
    invoke<PluginInstallOutcome>("plugins_install_mpkg", { path, permissionsConfirmed }),
  pluginsInstallUrl: (url: string, permissionsConfirmed: boolean) =>
    invoke<PluginInstallOutcome>("plugins_install_url", { url, permissionsConfirmed }),
  pluginsInstallFromStore: (req: {
    space_id: string;
    item_id: string;
    version: number;
    files: StoreFile[];
    permissions_confirmed: boolean;
    secrets?: Record<string, string>;
  }) => invoke<PluginInstallOutcome>("plugins_install_from_store", { req }),
  pluginsPreviewDevDir: (dir: string) => invoke<PluginPreviewResponse>("plugins_preview_dev_dir", { dir }),
  pluginsLinkDevDir: (dir: string, permissionsConfirmed: boolean) =>
    invoke<PluginInstallOutcome>("plugins_link_dev_dir", { dir, permissionsConfirmed }),
  pluginsReloadDev: (slug: string) => invoke<PluginView>("plugins_reload_dev", { slug }),
  pluginsConfirmPermissions: (slug: string) => invoke<PluginView>("plugins_confirm_permissions", { slug }),
  pluginsSetEnabled: (slug: string, enabled: boolean) =>
    invoke<PluginView>("plugins_set_enabled", { slug, enabled }),
  pluginsSaveSettings: (req: {
    slug: string;
    project_scope: string;
    enabled_project_ids: string[];
    config: Record<string, unknown>;
    secrets?: Record<string, string>;
    clear_secrets?: string[];
  }) => invoke<PluginView>("plugins_save_settings", { req }),
  pluginsRemove: (slug: string, deleteData = true) =>
    invoke<void>("plugins_remove", { slug, deleteData }),
  pluginsSyncKb: (slug: string, projectId?: string | null) =>
    invoke<number>("plugins_sync_kb", { slug, projectId: projectId ?? null }),
  pluginsListCommands: (projectId?: string | null) =>
    invoke<ContributedCommandView[]>("plugins_list_commands", { projectId: projectId ?? null }),
  pluginsExecuteCommand: (slug: string, commandId: string, projectId?: string | null) =>
    invoke<Record<string, unknown>>("plugins_execute_command", {
      slug,
      commandId,
      projectId: projectId ?? null,
    }),
  pluginsSyncHubUpdates: (spaceId: string, updates: HubPluginStatusEntry[]) =>
    invoke<PluginView[]>("plugins_sync_hub_updates", { spaceId, updates }),
  telemetryGetConfig: () => invoke<TelemetryConfig>("telemetry_get_config"),
  telemetrySetEnabled: (enabled: boolean) =>
    invoke<TelemetryConfig>("telemetry_set_enabled", { enabled }),
  updateConfig: () => invoke<UpdateConfig>("update_config"),
  updateSaveConfig: (req: { include_prerelease?: boolean; auto_check?: boolean }) =>
    invoke<UpdateConfig>("update_save_config", { req }),
  updateDismiss: (tag?: string | null) => invoke<void>("update_dismiss", { tag: tag ?? null }),
  updateCheck: () => invoke<UpdateCheckResult>("update_check"),
  updateDownloadInstall: (force: boolean) =>
    invoke<InstallUpdateResult>("update_download_install", { force }),
  updateRunningTasks: () => invoke<string[]>("update_running_tasks"),
  updateBusyResolve: (choice: "force" | "cancel") => invoke<void>("update_busy_resolve", { choice }),
  updateRollbackStatus: () =>
    invoke<RollbackNotice | null>("update_rollback_status"),
  updateRollbackAck: () =>
    invoke<void>("update_rollback_ack"),
  widgetGetState: () =>
    invoke<import("./widget/widgetModel").WidgetStatePayload>("widget_get_state"),
  widgetSaveConfig: (patch: import("./widget/widgetModel").WidgetConfigPatch) =>
    invoke<import("./widget/widgetModel").WidgetStatePayload>("widget_save_config", { patch }),
  widgetResetPosition: () =>
    invoke<import("./widget/widgetModel").WidgetStatePayload>("widget_reset_position"),
  widgetReady: () =>
    invoke<{
      state: import("./widget/widgetModel").WidgetStatePayload;
      snapshot: import("./widget/widgetModel").WidgetSnapshot;
    }>("widget_ready"),
  widgetGetSnapshot: () =>
    invoke<import("./widget/widgetModel").WidgetSnapshot>("widget_get_snapshot"),
  widgetPublishSnapshot: (snapshot: import("./widget/widgetModel").WidgetSnapshot) =>
    invoke<void>("widget_publish_snapshot", { snapshot }),
  widgetSetHitRegions: (regions: import("./widget/widgetModel").HitRegion[], interactiveLock: boolean) =>
    invoke<void>("widget_set_hit_regions", { regions, interactiveLock }),
  widgetOpenTask: (taskId: string | null, action: string | null) =>
    invoke<void>("widget_open_task", { taskId, action }),
  widgetOnboardingCompleted: () =>
    invoke<void>("widget_onboarding_completed"),
  widgetShowContextMenu: () =>
    invoke<void>("widget_show_context_menu"),
};

export type RequirementSourceKind = "local_file" | "feishu_doc";
export type RequirementDispatchMode = "pool" | "directed";

export interface ImportedRequirementDoc {
  source_kind: RequirementSourceKind;
  source_title: string;
  source_ref: string;
  source_url: string | null;
  content: string;
  char_count: number;
  truncated: boolean;
  warnings: string[];
}

export interface RequirementDraftItem {
  code: string;
  title: string;
  description: string;
  acceptance_criteria: string[];
  source_quote: string;
  source_anchor: string | null;
  suggested_end: string;
  suggested_module: string;
  priority: "P0" | "P1" | "P2" | "P3" | string;
  dispatch_mode: RequirementDispatchMode;
  assignee_user_id: string | null;
  assignee_name: string | null;
  assignee_open_id: string | null;
}

export interface DecompositionResult {
  summary: string;
  items: RequirementDraftItem[];
  warnings: string[];
}

export interface ReqDecomposeStartResult {
  run_id: string;
  mode: "agent" | "deterministic" | string;
  agent: string | null;
  model: string | null;
  detected_ends: { id: string; name: string; paths: string[] }[];
  immediate: DecompositionResult | null;
}

export interface RequirementRecord {
  id: string;
  batch_id: string;
  project_id: string;
  code: string;
  title: string;
  description: string;
  acceptance_criteria: string[];
  source_quote: string;
  source_anchor: string | null;
  suggested_end: string;
  suggested_module: string;
  priority: string;
  dispatch_mode: RequirementDispatchMode;
  assignee_user_id: string | null;
  assignee_name: string | null;
  bitable_binding_id: string | null;
  bitable_record_id: string | null;
  bitable_url: string | null;
  bitable_status: string;
  bitable_error: string | null;
  capsule_id: string | null;
  capsule_no: number | null;
  linked_task_id: string | null;
  status: string;
  writeback_status: string | null;
  created_at: number;
  updated_at: number;
}

export interface RequirementBatch {
  id: string;
  project_id: string;
  title: string;
  source_kind: RequirementSourceKind;
  source_title: string;
  source_ref: string | null;
  source_url: string | null;
  agent: string | null;
  target_binding_id: string | null;
  confirmed_at: number;
  created_at: number;
  updated_at: number;
  items: RequirementRecord[];
}

export interface HubRequirementItem {
  id: string;
  batch_id: string;
  code: string;
  title: string;
  description: string;
  acceptance_criteria: string[];
  source_quote: string;
  source_anchor: string | null;
  suggested_end: string;
  suggested_module: string;
  priority: string;
  dispatch_mode: RequirementDispatchMode;
  assignee_user_id: string | null;
  assignee_name?: string | null;
  bitable_record_id: string | null;
  bitable_url: string | null;
  bitable_status: string;
  bitable_error: string | null;
  capsule_id: string | null;
  capsule_no: number | null;
  capsule_status: string;
  current_assignee_id: string | null;
  current_assignee_name: string | null;
  claimed_at?: number | null;
  capsule_updated_at?: number | null;
  last_writeback?: { attempted?: boolean; ok?: boolean; stage?: string; error?: string; reason?: string; at?: number } | null;
  created_at: number;
  updated_at: number;
}

export interface HubRequirementBatch {
  id: string;
  project_id: string;
  title: string;
  source_kind: RequirementSourceKind;
  source_title: string;
  source_url: string | null;
  binding_id: string | null;
  created_by: string;
  created_by_name: string;
  confirmed_at: number;
  created_at: number;
  updated_at: number;
  items: HubRequirementItem[];
}

export function onEngineEvent(cb: (e: EngineEvent) => void): Promise<UnlistenFn> {
  return listen<EngineEvent>("dp-event", (ev) => cb(ev.payload));
}

export function onKbQaEvent(cb: (e: KbQaEvent) => void): Promise<UnlistenFn> {
  return listen<KbQaEvent>("dp-kb-qa", (ev) => cb(ev.payload));
}

export function onSideChatEvent(cb: (e: SideChatEvent) => void): Promise<UnlistenFn> {
  return listen<SideChatEvent>("dp-sidechat", (ev) => cb(ev.payload));
}

export function onHistorySummaryEvent(cb: (e: KbQaEvent) => void): Promise<UnlistenFn> {
  return listen<KbQaEvent>("dp-history-summary", (ev) => cb(ev.payload));
}

export function onReqDecomposeEvent(cb: (e: KbQaEvent) => void): Promise<UnlistenFn> {
  return listen<KbQaEvent>("dp-req-decompose", (ev) => cb(ev.payload));
}

export function onHubEvent(cb: (e: HubEventPayload) => void): Promise<UnlistenFn> {
  return listen<HubEventPayload>("dp-hub-event", (ev) => cb(ev.payload));
}

export function onKbUpdated(cb: (e: KbUpdatedEvent) => void): Promise<UnlistenFn> {
  return listen<KbUpdatedEvent>("dp-kb-updated", (ev) => cb(ev.payload));
}

export function onKbProgress(cb: (e: KbProgressEvent) => void): Promise<UnlistenFn> {
  return listen<KbProgressEvent>("dp-kb-progress", (ev) => cb(ev.payload));
}

export interface AcceptanceCriterion {
  id: string;
  text: string;
  required: boolean;
}

export interface TaskRequirementSpec {
  task_id: string;
  source: "breakdown" | "manual" | "feishu" | string;
  requirement_id: string;
  requirement_title: string;
  requirement_summary: string;
  baseline_doc_path: string | null;
  baseline_hash: string | null;
  baseline_snapshot: string | null;
  feishu_item_id: string | null;
  acceptance_criteria: AcceptanceCriterion[];
  allowed_paths: string[];
  forbidden_paths: string[];
  created_at: number;
  updated_at: number;
}

export interface UpsertTaskRequirement {
  task_id: string;
  source?: string;
  requirement_id?: string;
  requirement_title?: string;
  requirement_summary?: string;
  baseline_doc_path?: string | null;
  baseline_hash?: string | null;
  baseline_snapshot?: string | null;
  feishu_item_id?: string | null;
  acceptance_criteria?: AcceptanceCriterion[];
  allowed_paths?: string[];
  forbidden_paths?: string[];
}

export interface DeterministicCheck {
  rule: "requirement_id" | "path_scope" | "baseline_hash" | string;
  label: string;
  status: "pass" | "drift" | "warn" | "skipped" | string;
  message: string;
  evidence: string[];
}

export interface CriterionVerdict {
  criterion_id: string;
  criterion_text: string;
  verdict: "compliant" | "drifted" | "inconclusive" | string;
  evidence: string;
  suggestion: string | null;
}

export interface AiAuditResult {
  agent: string;
  model: string | null;
  status: "completed" | "skipped" | "failed" | string;
  summary: string;
  items: CriterionVerdict[];
  extra_scope_findings: string[];
  error: string | null;
}

export interface DriftReport {
  id: string;
  task_id: string;
  project_id: string | null;
  trigger: "pre_commit" | "pre_merge" | "manual" | string;
  requirement_id: string | null;
  requirement_title: string | null;
  target_branch: string | null;
  base_commit: string | null;
  head_commit: string | null;
  changed_files: string[];
  deterministic_checks: DeterministicCheck[];
  ai_audit: AiAuditResult | null;
  overall_status: "compliant" | "drifted" | "inconclusive" | string;
  enforcement_mode: "warn_confirm" | "block" | string;
  user_action: "pending" | "proceeded_with_ack" | "change_flow_started" | "blocked" | string;
  user_note: string | null;
  kb_doc_path: string | null;
  created_at: number;
  updated_at: number;
}

export interface RequirementCandidate {
  source: "breakdown" | "feishu" | string;
  requirement_id: string;
  title: string;
  summary: string;
  doc_path: string | null;
  baseline_hash: string | null;
  feishu_item_id: string | null;
  source_url: string | null;
  acceptance_criteria: AcceptanceCriterion[];
  allowed_paths: string[];
}

export interface EffectiveDriftPolicy {
  mode: "warn_confirm" | "block" | string;
  source: "hub_admin" | "local_setting" | "default" | string;
  locked_by_admin: boolean;
  reason: string;
}

export interface DriftRunReq {
  task_id: string;
  trigger?: "pre_commit" | "pre_merge" | "manual";
  commit_message?: string | null;
  branch?: string | null;
  run_ai?: boolean;
  agent?: string | null;
  model?: string | null;
  effort?: string | null;
  sync_kb?: boolean;
}

export interface DriftChangeFlowResult {
  cr_doc_path: string | null;
  baseline_doc_path: string | null;
  report: DriftReport;
}

export interface DriftAuditStreamEvent {
  task_id: string;
  audit_id: string;
  phase: "status" | "delta" | "done" | string;
  text: string;
}

export function onDriftAuditEvent(cb: (e: DriftAuditStreamEvent) => void): Promise<UnlistenFn> {
  return listen<DriftAuditStreamEvent>("dp-drift-audit", (ev) => cb(ev.payload));
}

export function errText(e: unknown): string {
  if (typeof e === "string") return e;
  if (e && typeof e === "object" && "message" in e) return String((e as any).message);
  return JSON.stringify(e);
}

/** 归一化仓库远端地址（忽略协议、用户名、.git、尾斜杠与大小写），使 SSH 与 HTTPS 能匹配同一项目。 */
export function canonicalRemote(raw?: string | null): string | null {
  if (!raw) return null;
  let s = raw.trim().replace(/\/+$/, "");
  if (!s) return null;
  const scheme = s.indexOf("://");
  let body = "";
  if (scheme >= 0) {
    const rest = s.slice(scheme + 3);
    const slash = rest.search(/[/?#]/);
    const authEnd = slash >= 0 ? slash : rest.length;
    const at = rest.lastIndexOf("@", authEnd - 1);
    body = at >= 0 ? rest.slice(at + 1) : rest;
  } else {
    const colon = s.indexOf(":");
    if (colon <= 1 || s.slice(0, colon).includes("/") || s.slice(0, colon).includes("\\")) return null;
    const hostPart = s.slice(0, colon);
    const at = hostPart.lastIndexOf("@");
    const host = at >= 0 ? hostPart.slice(at + 1) : hostPart;
    body = `${host}/${s.slice(colon + 1)}`;
  }
  const lower = body.replace(/\/+$/, "").toLowerCase().replace(/\.git$/, "").replace(/\/+$/, "");
  return lower || null;
}

export function sameRemoteUrl(a?: string | null, b?: string | null): boolean {
  if (!a || !b) return false;
  const ca = canonicalRemote(a);
  const cb = canonicalRemote(b);
  if (ca && cb) return ca === cb;
  return a.trim() === b.trim();
}

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB"];
  let value = bytes;
  let idx = 0;
  while (value >= 1024 && idx < units.length - 1) {
    value /= 1024;
    idx++;
  }
  return `${value >= 10 || idx === 0 ? value.toFixed(0) : value.toFixed(1)} ${units[idx]}`;
}

export function timeAgo(ms: number): string {
  const d = Date.now() - ms;
  if (d < 60_000) return "刚刚";
  if (d < 3_600_000) return `${Math.floor(d / 60_000)} 分钟前`;
  if (d < 86_400_000) return `${Math.floor(d / 3_600_000)} 小时前`;
  const days = Math.floor(d / 86_400_000);
  if (days === 1) return "昨天";
  if (days < 7) return `${days} 天前`;
  const at = new Date(ms);
  return `${at.getFullYear() === new Date().getFullYear() ? "" : `${at.getFullYear()}年`}${at.getMonth() + 1}月${at.getDate()}日`;
}
