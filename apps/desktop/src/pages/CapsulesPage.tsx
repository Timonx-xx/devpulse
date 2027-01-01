import { capsuleSource } from "../taskSource";
import { CAPSULE_CATEGORIES, capsuleCategoryOf, categoryLabel, composeCapsuleTitle, splitCapsuleTitle, type CapsuleCategory } from "../capsuleCategory";
import { ClaimButtons } from "../components/ClaimButtons";
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  sameRemoteUrl,
  timeAgo,
  type CapsuleContext,
  type CapsuleItem,
  type CapsuleStoragePolicy,
  type HubProject,
  type ProjectView,
  type TaskDetail,
  type UnpushedPatchPreview,
} from "../api";
import {
  DEFAULT_STORAGE_POLICY,
  downloadAndCacheCapsuleAttachment,
  formatBytesHuman,
  prepareCapsuleAttachment,
  type PendingCapsuleAttachment,
} from "../capsuleAttachments";
import { actions, activeTeamOf, getState, scopedProjectsOf, scopedTasksOf, toast, toastError, useStore } from "../store";
import { LOCAL_SNAPSHOTS_ENABLED } from "../localSnapshots";
import { CollabHeader, SubtaskList, progressText } from "../components/CollabView";
import { CapsuleContextCard } from "../components/CapsuleCard";
import { AgentReadyGuardBanner, AgentSetupRequiredModal, checkLocalAgentReadiness } from "../components/AgentReadyGuard";
import { AgentPicker } from "../components/ModelPicker";
import { Dialog } from "../components/Dialog";
import { FeishuQuickBindDialog } from "../components/FeishuPairPanel";
import { Icon } from "../components/Icon";
import { SourceBadge, resolveCapsuleSourceDisplay } from "../components/SourceBadge";
import { confirmDialog, promptDialog } from "../components/Modals";
import { HumanErrorCard } from "../components/PilotChecklist";
import { Select } from "../components/Select";
import { EmptyState } from "../components/Status";
import { Tag } from "../components/Tag";
import { Menu, MenuItem } from "../components/Menu";
import { Overflow, Toolbar, ViewTabs } from "../components/Toolbar";
import { humanizePilotError } from "../pilot";
import { projectOptions } from "../projects";
import { addProjectFlow } from "./NewTaskPage";

export interface CapsuleDraft {
  title: string;
  body: string;
  project_remote: string | null;
  task_title: string | null;
  source_target?: string | null;
  preloaded_context?: CapsuleContext | null;
  to?: string;
}

export interface LocalCapsule {
  id: string;
  no: number;
  title: string;
  category?: CapsuleCategory | null;
  body: string;
  project_remote: string | null;
  task_title: string | null;
  context: CapsuleContext | null;
  created_at: number;
  updated_at: number;
}

const LOCAL_KEY = "dp.localCapsules.v1";
const LOCAL_MAX = 50;
export const STATUS_LABEL: Record<string, string> = {
  pool: "待认领",
  open: "待接收",
  accepted: "处理中",
  stopping: "终止中",
  done: "已完成",
  declined: "已退回",
  cancelled: "已取消",
  stopped: "已停止",
  tracking: "协作中",
};

/** 胶囊同源展示态：当关联派活已进入 stopping（终止中）时，与任务页/侧栏/飞书卡片一致显示「终止中」。 */
export function capsuleDisplayStatus(c: Pick<CapsuleItem, "status" | "dispatch_status">): string {
  if (c.status === "accepted" && c.dispatch_status === "stopping") return "stopping";
  return c.status;
}

/** 避免胶囊已推进到处理中/终止中/已完成/已取消后仍并排展示过期的飞书初始状态或与当前状态重复的标签。 */
export function shouldShowFeishuStatusPill(
  c: Pick<CapsuleItem, "status" | "dispatch_status">,
  feishuStatus?: string | null,
): boolean {
  const fs = feishuStatus?.trim();
  if (!fs) return false;
  const disp = capsuleDisplayStatus(c);
  if (
    (disp === "accepted" || disp === "stopping" || disp === "done" || disp === "cancelled") &&
    /^(待处理|待认领|未开始|新建|open)$/i.test(fs)
  ) {
    return false;
  }
  if (
    (disp === "done" || disp === "cancelled") &&
    /^(进行中|处理中|分析中|in[_\s-]?progress)$/i.test(fs)
  ) {
    return false;
  }
  return fs !== (STATUS_LABEL[disp] ?? disp) && fs !== (STATUS_LABEL[c.status] ?? c.status);
}

/** 取消确认文案：需求单会连带未完成的子任务，单个子任务不影响其他人。 */
function cancelCopy(c: CapsuleItem): [string, ReactNode] {
  const name = <b>#H-{c.no}「{c.title}」</b>;
  if (c.is_parent) return ["取消整单", <p>确认取消 {name}？未完成的子任务会一起取消并中止本机任务，已完成的保留。</p>];
  if (c.parent) return ["取消子任务", <p>确认取消子任务 {name}？其他成员的子任务不受影响，需求完成时不再计入这一项。</p>];
  return ["取消 / 停止胶囊", <p>确认取消/停止 {name}？关联的未完分析/执行任务将中止，飞书群卡片与多维表状态将同步更新为已取消。</p>];
}

export function canDeletePoolCapsule(c: CapsuleItem, me: any): boolean {
  if (c.status !== "pool" || c.to_user) return false;
  if (!me) return false;
  if (typeof c.can_cancel === "boolean") return c.can_cancel;
  return me.role === "admin" || c.from_user === me.id || c.source_meta?.reporter_user_id === me.id;
}

function formatCapsuleReporter(c: CapsuleItem): string {
  const meta = c.source_meta;
  const raw = (meta?.reporter_name || meta?.sender_name || c.from_name || "").trim() || "飞书用户";
  if (meta?.reporter_unbound && !raw.includes("未绑定")) return `${raw}（飞书未绑定）`;
  return raw;
}

/**
 * 已认领 / 待接收胶囊取消或停止按钮可见性判定：
 * 严格仅认领人（to_user）、提单人（from_user 或服务端匹配的飞书提单人）或管理员（role === "admin"）可见，
 * 其他普通成员与非管理员项目维护者隐藏按钮（服务端亦会 403 拒绝并审计）。
 */
export function canCancelClaimedCapsule(c: CapsuleItem, me: any): boolean {
  if (!["open", "accepted", "tracking"].includes(c.status)) return false;
  if (!me) return false;
  if (typeof c.can_cancel === "boolean") return c.can_cancel;
  return me.role === "admin" || c.to_user === me.id || c.from_user === me.id || c.source_meta?.reporter_user_id === me.id;
}

function isLegacyDefaultProject(p: Pick<HubProject, "slug">): boolean {
  return p.slug.trim().toLowerCase() === "default";
}

function loadLastHubProject(spaceId: string | null): string {
  if (!spaceId) return "";
  try {
    return localStorage.getItem(`dp.lastHubProject.${spaceId}`) ?? "";
  } catch {
    return "";
  }
}

function saveLastHubProject(spaceId: string | null, projectId: string) {
  if (!spaceId || !projectId) return;
  try {
    localStorage.setItem(`dp.lastHubProject.${spaceId}`, projectId);
  } catch {
    /* 忽略受限存储异常 */
  }
}

function buildClaimDispatchPrompt(c: CapsuleItem): string {
  const lines = [`处理协作胶囊 #H-${c.no}：${c.title}`];
  if (c.source_url) lines.push(`飞书原文：${c.source_url}`);
  if (c.source_meta?.priority) lines.push(`优先级：${c.source_meta.priority}`);
  if (c.source_meta?.reporter_name) lines.push(`提出人：${c.source_meta.reporter_name}`);
  if (c.body?.trim()) lines.push("", c.body.trim());
  return lines.join("\n");
}

function CategoryPill({ capsule }: { capsule: { title: string; category?: string | null } }) {
  const label = categoryLabel(capsuleCategoryOf(capsule));
  return label ? <span className="pill cap-cat">{label}</span> : null;
}

/** 列表中类别已由徽标展示，标题只显示内容。 */
function cardTitle(c: { title: string; category?: string | null }): string {
  const { category, content } = splitCapsuleTitle(c.title);
  return category && category === capsuleCategoryOf(c) && content ? content : c.title;
}

let pendingDraft: CapsuleDraft | null = null;

/** 从任务发起接力胶囊：直接跳到左栏一级入口「协作胶囊」并自动采集该任务的结构化现场。 */
export function startCapsuleFromTask(detail: TaskDetail, projectRemote: string | null) {
  if (!LOCAL_SNAPSHOTS_ENABLED && !activeTeamOf(getState())?.connected) return;
  pendingDraft = {
    title: `接力：${detail.task.title}`,
    body: "",
    project_remote: projectRemote,
    task_title: detail.task.title,
    source_target: `task:${detail.task.id}`,
  };
  actions.go({ kind: "capsules" });
}

/** 从团队通讯录向指定成员发起协作胶囊。 */
export function startCapsuleToUser(userId: string) {
  pendingDraft = {
    title: "",
    body: "",
    project_remote: null,
    task_title: null,
    to: userId,
  };
  actions.go({ kind: "capsules" });
}

export function loadLocalCapsules(): LocalCapsule[] {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    if (!raw) return [];
    const parsed = JSON.parse(raw);
    // 旧快照没有类别字段，按标题前缀回填
    return Array.isArray(parsed) ? parsed.map((c: LocalCapsule) => ({ ...c, category: capsuleCategoryOf(c) })) : [];
  } catch {
    return [];
  }
}

function saveLocalCapsules(list: LocalCapsule[]) {
  try {
    localStorage.setItem(LOCAL_KEY, JSON.stringify(list.slice(0, LOCAL_MAX)));
  } catch {
    /* 空间不足时静默保留内存态 */
  }
}

function formatCapsuleMarkdown(tag: string, title: string, body: string, ctx: CapsuleContext | null): string {
  const lines: string[] = [`# 协作胶囊 ${tag}：${title}`];
  if (body.trim()) {
    lines.push("", "## 交接说明", body.trim());
  }
  if (ctx?.conclusion?.summary) {
    lines.push("", "## 结论", ctx.conclusion.summary);
    if (ctx.conclusion.next_step) lines.push(`- 下一步：${ctx.conclusion.next_step}`);
    if (ctx.conclusion.acceptance?.length) {
      lines.push("", "### 验收要点");
      for (const ac of ctx.conclusion.acceptance) lines.push(`- ${ac}`);
    }
  }
  if (ctx?.code_pointers?.length) {
    lines.push("", "## 代码指针");
    for (const cp of ctx.code_pointers) {
      const parts = [cp.repo_id, cp.branch ? `分支 \`${cp.branch}\`` : "", cp.commit ? `提交 \`${cp.commit.slice(0, 12)}\`` : ""].filter(Boolean);
      lines.push(`- ${parts.join(" · ")}`);
      for (const f of cp.files ?? []) {
        lines.push(`  - \`[${f.status ?? "M"}]\` \`${f.path}\``);
      }
      if (cp.files_truncated || cp.total_files > (cp.files?.length ?? 0)) {
        lines.push(`  - …共 ${cp.total_files} 个改动文件`);
      }
    }
  } else if (ctx?.project || ctx?.git) {
    lines.push("", "## 项目与分支现场");
    if (ctx.project?.name) lines.push(`- 项目：${ctx.project.name}${ctx.project.remote_url ? ` (${ctx.project.remote_url})` : ""}`);
    if (ctx.git?.branch) lines.push(`- 分支：\`${ctx.git.branch}\`${ctx.git.head_commit ? ` @ \`${ctx.git.head_commit.slice(0, 8)}\`` : ""}`);
  }
  if (ctx?.env_evidences?.length) {
    lines.push("", "## 环境证据");
    for (const ev of ctx.env_evidences) {
      lines.push(`- ${ev.environment} · ${ev.provider} · ${ev.deployed_version ?? ev.deployed_commit?.slice(0, 8) ?? "未知"} · ${ev.evidence_status}`);
    }
  }
  if (ctx?.ops_summary) {
    lines.push("", "## 业务与运维摘要");
    lines.push(`- 服务：${ctx.ops_summary.service}${ctx.ops_summary.environment ? ` · ${ctx.ops_summary.environment}` : ""}`);
    if (ctx.ops_summary.symptom) lines.push(`- 异常特征：${ctx.ops_summary.symptom}`);
    if (ctx.ops_summary.action_advice) {
      lines.push(`- 处置建议：${ctx.ops_summary.action_advice}${ctx.ops_summary.advice_verified ? "" : "（未验证建议）"}`);
    }
  }
  return lines.join("\n");
}

export function matchLocalProject(projects: ProjectView[], remote: string | null, projectName?: string | null): ProjectView | null {
  if (remote) {
    const byRemoteLocal = projects.find((p) => p.local_path && sameRemoteUrl(p.remote_url, remote));
    if (byRemoteLocal) return byRemoteLocal;
  }
  const name = projectName?.trim().toLowerCase();
  if (name) {
    const byNameLocal = projects.find((p) => p.local_path && p.name.trim().toLowerCase() === name);
    if (byNameLocal) return byNameLocal;
  }
  if (remote) {
    const byRemoteAny = projects.find((p) => sameRemoteUrl(p.remote_url, remote));
    if (byRemoteAny) return byRemoteAny;
  }
  if (name) {
    const byNameAny = projects.find((p) => p.name.trim().toLowerCase() === name);
    if (byNameAny) return byNameAny;
  }
  return null;
}

/** 解析创建胶囊预览卡片对应的本机已绑定项目（优先当前选中的任务/项目与团队项目，再按仓库地址/名称跨空间匹配有本机目录的项目）。 */
export function resolvePreviewLocalProject(opts: {
  source: string;
  hubProjectId?: string;
  tasks: { id: string; project_id: string | null }[];
  scopedProjects: ProjectView[];
  allProjects: ProjectView[];
  context?: CapsuleContext | null;
  fallbackRemote?: string | null;
}): ProjectView | null {
  const { source, hubProjectId, tasks, scopedProjects, allProjects, context, fallbackRemote } = opts;
  const boundScoped = scopedProjects.filter((p) => !!p.local_path);
  const boundAll = allProjects.filter((p) => !!p.local_path);
  const findBoundById = (pid: string | null | undefined) => {
    if (!pid) return null;
    const direct = boundScoped.find((p) => p.id === pid) ?? boundAll.find((p) => p.id === pid);
    if (direct) return direct;
    const raw = scopedProjects.find((p) => p.id === pid) ?? allProjects.find((p) => p.id === pid);
    if (!raw) return null;
    return boundAll.find((p) => p.group_id === raw.id || (raw.group_id && p.id === raw.group_id)) ?? null;
  };
  if (source.startsWith("project:")) {
    const hit = findBoundById(source.slice(8));
    if (hit) return hit;
  } else if (source.startsWith("task:")) {
    const tid = source.slice(5);
    const t = tasks.find((x) => x.id === tid);
    const hit = findBoundById(t?.project_id);
    if (hit) return hit;
  }
  if (hubProjectId) {
    const byHub =
      boundScoped.find((p) => p.hub_project_id === hubProjectId) ??
      boundAll.find((p) => p.hub_project_id === hubProjectId);
    if (byHub) return byHub;
  }
  const remote = context?.project?.remote_url ?? fallbackRemote ?? null;
  const name = context?.project?.name ?? null;
  return matchLocalProject(boundScoped, remote, name) ?? matchLocalProject(boundAll, remote, name);
}

export function CapsulesPage({ openHub, openLocal }: { openHub?: string; openLocal?: string } = {}) {
  const activeTeam = useStore(activeTeamOf);
  const spaceId = activeTeam?.space_id ?? null;
  const connected = !!activeTeam?.connected;
  const [box, setBox] = useState<"pool" | "inbox" | "outbox" | "collab" | "local">(
    LOCAL_SNAPSHOTS_ENABLED ? (connected && !openLocal ? "inbox" : "local") : "inbox",
  );
  const [queue, setQueue] = useState<Awaited<ReturnType<typeof api.capsuleQueue>>>([]);
  useEffect(() => {
    setQueue([]);
    if (!connected || !spaceId) return;
    let live = true;
    const refresh = () => api.capsuleQueue(spaceId).then(q => { if (live) setQueue(q); }).catch(() => {});
    void refresh();
    const timer = setInterval(refresh, 10000);
    return () => { live = false; clearInterval(timer); };
  }, [connected, spaceId, box]);
  const [hubCapsules, setHubCapsules] = useState<CapsuleItem[]>([]);
  const [poolCount, setPoolCount] = useState<number>(0);
  const [claimingId, setClaimingId] = useState<string | null>(null);
  /** 认领飞书单据但还没绑定飞书：就地发口令；next 是关闭后继续的动作。 */
  const [quickBind, setQuickBind] = useState<{ next?: () => void } | null>(null);
  /** 认领并开工时本机无已就绪 Agent：先提示绑定 Agent 并给入口，支持选择「仅认领，暂不开工」。 */
  const [agentNeedPrompt, setAgentNeedPrompt] = useState<{
    title: string;
    reason: string;
    installedUnready: string[];
    onClaimOnly?: () => void;
  } | null>(null);
  const [deletingId, setDeletingId] = useState<string | null>(null);
  const [cancellingId, setCancellingId] = useState<string | null>(null);
  const [hubProjects, setHubProjects] = useState<HubProject[]>([]);
  const [projectFilter, setProjectFilter] = useState<string>("");
  const [categoryFilter, setCategoryFilter] = useState<CapsuleCategory | "">("");
  const [contacts, setContacts] = useState<any[]>([]);
  const [localCapsules, setLocalCapsules] = useState<LocalCapsule[]>(() => loadLocalCapsules());
  const [draft, setDraft] = useState<CapsuleDraft | null>(() => {
    const d = pendingDraft;
    pendingDraft = null;
    return d;
  });
  const [openHubId, setOpenHubId] = useState<string | null>(openHub ?? null);
  const [openLocalId, setOpenLocalId] = useState<string | null>(LOCAL_SNAPSHOTS_ENABLED ? (openLocal ?? null) : null);
  const mounted = useRef(false);
  const [error, setError] = useState<string | null>(null);
  const tasks = useStore(scopedTasksOf);
  const projects = useStore(scopedProjectsOf);
  const deviceId = useStore((s) => s.deviceId);

  useEffect(() => {
    // 首次挂载保留搜索带来的直达条目，之后切换空间才清空
    if (!mounted.current) { mounted.current = true; return; }
    setProjectFilter("");
    setCategoryFilter("");
    setOpenHubId(null);
    if (connected) setBox((cur) => (cur === "local" ? "inbox" : cur));
    else if (LOCAL_SNAPSHOTS_ENABLED) setBox("local");
  }, [spaceId, connected]);

  const loadHub = async (targetBox = box, targetProjectId = projectFilter) => {
    if (!connected || !spaceId || targetBox === "local") return;
    try {
      const q = (targetProjectId ? `&project_id=${encodeURIComponent(targetProjectId)}` : "")
        + (categoryFilter ? `&category=${categoryFilter}` : "");
      const [c, poolRes, u, p] = await Promise.all([
        api.hub("GET", `/api/capsules?box=${targetBox}${targetBox === "outbox" ? "&view=tree" : ""}${q}`, undefined, spaceId),
        targetBox === "pool"
          ? Promise.resolve(null)
          : api.hub("GET", `/api/capsules?box=pool${q}`, undefined, spaceId).catch(() => ({ capsules: [] })),
        api.hub("GET", "/api/contacts", undefined, spaceId),
        api.hub("GET", "/api/projects", undefined, spaceId).catch(() => ({ projects: [] })),
      ]);
      // 旧团队中心会忽略类别参数，这里再筛一次
      const pick = (items?: CapsuleItem[]) => (items ?? []).filter((x) => !categoryFilter || capsuleCategoryOf(x) === categoryFilter);
      const list = pick(c.capsules);
      setHubCapsules(list);
      setPoolCount(targetBox === "pool" ? list.length : pick(poolRes?.capsules).length);
      setContacts(u.users ?? []);
      setHubProjects(p.projects ?? []);
      setError(null);
    } catch (e) {
      const latest = await api.hubState(spaceId).catch(() => null);
      if (latest && !latest.connected) {
        await actions.refreshSpaces().catch(() => {});
        if (LOCAL_SNAPSHOTS_ENABLED) {
          setBox("local");
          toast("团队登录已失效", "已切换到本机快照", "info");
        } else {
          toast("团队登录已失效", "请前往团队管理重新连接", "info");
        }
        return;
      }
      setError(errText(e));
    }
  };

  useEffect(() => {
    if (!connected || !spaceId) return;
    Promise.all([
      api.hub("GET", "/api/contacts", undefined, spaceId),
      api.hub("GET", "/api/projects", undefined, spaceId).catch(() => ({ projects: [] })),
    ]).then(([u, p]) => {
      setContacts(u.users ?? []);
      setHubProjects(p.projects ?? []);
    }).catch(() => {});
  }, [connected, spaceId]);

  useEffect(() => {
    if (!connected || !spaceId || box === "local") return;
    loadHub(box, projectFilter);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const schedule = () => {
      clearTimeout(timer);
      timer = setTimeout(() => loadHub(box, projectFilter), 150);
    };
    const un = onHubEvent((ev) => {
      if (ev.space_id !== spaceId) return;
      if (
        (ev.kind === "event" &&
          (ev.event.kind.startsWith("capsule") || ev.event.kind === "feishu_approval_decision")) ||
        (ev.kind === "signal" && (ev.topic === "projects.updated" || ev.topic === "capsules.updated")) ||
        (ev.kind === "stream_status" && (ev.mode === "sse" || ev.mode === "polling"))
      ) {
        schedule();
      }
    });
    const onFocus = () => schedule();
    const onVisibility = () => {
      if (!document.hidden) schedule();
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      clearTimeout(timer);
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibility);
      un.then((f) => f());
    };
  }, [connected, spaceId, box, projectFilter, categoryFilter]);

  const addLocalCapsule = (entry: Omit<LocalCapsule, "id" | "no" | "created_at" | "updated_at">) => {
    const now = Date.now();
    const nextNo = localCapsules.reduce((m, c) => Math.max(m, c.no), 0) + 1;
    const item: LocalCapsule = {
      ...entry,
      id: `local-${now}-${Math.random().toString(36).slice(2, 7)}`,
      no: nextNo,
      created_at: now,
      updated_at: now,
    };
    const next = [item, ...localCapsules].slice(0, LOCAL_MAX);
    setLocalCapsules(next);
    saveLocalCapsules(next);
    return item;
  };

  const deleteLocalCapsule = (id: string) => {
    const next = localCapsules.filter((c) => c.id !== id);
    setLocalCapsules(next);
    saveLocalCapsules(next);
    if (openLocalId === id) setOpenLocalId(null);
  };

  const [localProj, setLocalProj] = useState("");
  const newBtn = useRef<HTMLButtonElement>(null);
  const [newMenu, setNewMenu] = useState(false);
  const blankDraft = () => setDraft({ title: "", body: "", project_remote: null, task_title: null });
  const quickSources = useMemo(() => {
    const out: { target: string; label: string; sub: string; title: string; remote: string | null }[] = [];
    for (const t of tasks) {
      if (t.scratch || t.archived_at) continue;
      if (deviceId && t.origin_device && t.origin_device !== deviceId) continue;
      const p = projects.find((x) => x.id === t.project_id);
      out.push({
        target: `task:${t.id}`,
        label: t.title,
        sub: p ? `任务 · ${p.name}` : "任务",
        title: `接力：${t.title}`,
        remote: p?.remote_url ?? null,
      });
      if (out.length >= 3) break;
    }
    if (out.length < 3) {
      for (const p of projects) {
        if (!p.local_path) continue;
        out.push({
          target: `project:${p.id}`,
          label: p.name,
          sub: "项目主检出",
          title: `接力：${p.name}`,
          remote: p.remote_url,
        });
        if (out.length >= 3) break;
      }
    }
    return out;
  }, [tasks, projects, deviceId]);

  const claimPoolItem = async (c: CapsuleItem, andDispatch: boolean) => {
    if (!spaceId || claimingId) return;
    if (andDispatch) {
      const readiness = await checkLocalAgentReadiness(null);
      if (readiness.ready_agents.length === 0) {
        setAgentNeedPrompt({
          title: `认领 #H-${c.no}「${c.title}」并开工需先绑定 Agent`,
          reason: readiness.summary,
          installedUnready: readiness.installed_unready.map((a) => a.name),
          onClaimOnly: () => void claimPoolItem(c, false),
        });
        return;
      }
      if (readiness.recommended_agent && !localStorage.getItem("dp.lastAgent")) {
        localStorage.setItem("dp.lastAgent", readiness.recommended_agent);
      }
    }
    setClaimingId(c.id);
    try {
      const res = await api.hub("POST", `/api/capsules/${c.id}/claim`, {}, spaceId);
      if (c.project_id) {
        const claimedProj = hubProjects.find((p) => p.id === c.project_id);
        if (claimedProj && !isLegacyDefaultProject(claimedProj)) {
          saveLastHubProject(spaceId, c.project_id);
        }
      }
      const wb = res?.writeback;
      const unboundAssignee = wb?.attempted && wb?.ok && wb?.assignee_skipped === "unbound";
      const wbMsg = unboundAssignee
        ? "发一句口令绑定飞书，负责人会自动补上"
        : wb?.attempted && wb?.ok
          ? "并已回写飞书负责人与状态"
          : wb?.attempted && !wb?.ok
            ? `（飞书回写未成功：${wb.error ?? "权限不足"}）`
            : undefined;
      toast(`已认领 #H-${c.no}`, wbMsg ?? c.title, unboundAssignee ? "warn" : "success");
      await loadHub(box, projectFilter);
      const dispatch = () => {
        const localProj =
          (c.project_id ? projects.find((p) => p.local_path && p.hub_project_id === c.project_id) : null) ??
          (c.project_id ? projects.find((p) => p.hub_project_id === c.project_id) : null) ??
          matchLocalProject(projects, c.project_remote, c.project_name);
        actions.go({
          kind: "new",
          projectId: localProj?.id,
          prompt: buildClaimDispatchPrompt(c),
          fromCapsule: {
            id: c.id,
            spaceId,
            source: { ...capsuleSource(res?.capsule ?? c), capsule_id: c.id, capsule_no: c.no, space_id: spaceId },
            no: c.no,
            title: c.title,
            note: c.source_url ? "来自飞书待认领池" : "来自项目待认领池",
          },
        });
      };
      if (unboundAssignee) setQuickBind({ next: andDispatch ? dispatch : undefined });
      else if (andDispatch) dispatch();
    } catch (e) {
      const txt = errText(e);
      if (txt.includes("409") || txt.includes("已被他人认领")) {
        toast("已被认领", "已刷新待认领列表", "warn");
        await loadHub(box, projectFilter);
      } else {
        toastError(e, "认领失败");
      }
    } finally {
      setClaimingId(null);
    }
  };

  const deletePoolItem = async (c: CapsuleItem) => {
    if (!spaceId || deletingId) return;
    const ok = await confirmDialog(
      "删除待认领任务",
      <p>确认删除待认领任务 <b>#H-{c.no}「{c.title}」</b>？此操作不可撤销。</p>,
      { danger: true, okText: "确认删除" },
    );
    if (!ok) return;
    setDeletingId(c.id);
    try {
      await api.hub("DELETE", `/api/capsules/${c.id}`, undefined, spaceId);
      toast(`已删除 #H-${c.no}`, c.title, "success");
      if (openHubId === c.id) setOpenHubId(null);
      await loadHub(box, projectFilter);
    } catch (e) {
      toastError(e, "删除失败");
      await loadHub(box, projectFilter);
    } finally {
      setDeletingId(null);
    }
  };

  const cancelClaimedItem = async (c: CapsuleItem) => {
    if (!spaceId || cancellingId) return;
    const ok = await confirmDialog(
      ...cancelCopy(c),
      { danger: true, okText: c.is_parent ? "取消整单" : "确认取消/停止" },
    );
    if (!ok) return;
    setCancellingId(c.id);
    try {
      await api.hub("POST", `/api/capsules/${c.id}/cancel`, {}, spaceId);
      toast(`已取消/停止 #H-${c.no}`, c.title, "info");
      await loadHub(box, projectFilter);
    } catch (e) {
      toastError(e, "取消/停止失败");
      await loadHub(box, projectFilter);
    } finally {
      setCancellingId(null);
    }
  };

  const recentHubProjectId = useMemo(() => {
    const isValidTarget = (id: string | null | undefined): id is string =>
      !!id && hubProjects.some((p) => p.id === id && !isLegacyDefaultProject(p));
    if (isValidTarget(projectFilter)) return projectFilter;
    const saved = loadLastHubProject(spaceId);
    if (isValidTarget(saved)) return saved;
    const fromHistory = hubCapsules.find((c) => isValidTarget(c.project_id));
    return fromHistory?.project_id ?? "";
  }, [hubProjects, projectFilter, spaceId, hubCapsules]);

  const hasCollab = hubProjects.some((p) => typeof p.multi_assignee_enabled === "boolean");
  const localProjs = [...new Set(localCapsules.map((c) => c.context?.project?.name).filter((n): n is string => !!n))];
  const shownLocal = localCapsules.filter((c) => (!categoryFilter || c.category === categoryFilter) && (!localProj || !localProjs.includes(localProj) || c.context?.project?.name === localProj));
  const activeLocal = useMemo(
    () => (LOCAL_SNAPSHOTS_ENABLED ? (localCapsules.find((c) => c.id === openLocalId) ?? null) : null),
    [localCapsules, openLocalId],
  );

  const quickMenu = LOCAL_SNAPSHOTS_ENABLED && box === "local" && quickSources.length > 0;

  if (activeLocal) return (
        <LocalCapsuleView
          capsule={activeLocal}
          connected={connected}
          onClose={() => setOpenLocalId(null)}
          onDelete={() => deleteLocalCapsule(activeLocal.id)}
          onSendToTeam={() => {
            setOpenLocalId(null);
            setDraft({
              title: activeLocal.title,
              body: activeLocal.body,
              project_remote: activeLocal.project_remote,
              task_title: activeLocal.task_title,
              source_target: null,
              preloaded_context: activeLocal.context,
            });
          }}
        />
  );

  return (
    <div className="page">
      {quickBind && spaceId && (
        <FeishuQuickBindDialog spaceId={spaceId} onClose={() => { const { next } = quickBind; setQuickBind(null); void loadHub(box, projectFilter); next?.(); }} />
      )}
      {agentNeedPrompt && (
        <AgentSetupRequiredModal
          title={agentNeedPrompt.title}
          reason={agentNeedPrompt.reason}
          installedUnready={agentNeedPrompt.installedUnready}
          secondaryLabel={agentNeedPrompt.onClaimOnly ? "仅认领，暂不开工" : undefined}
          onSecondary={agentNeedPrompt.onClaimOnly}
          onClose={() => setAgentNeedPrompt(null)}
        />
      )}
      <Toolbar title={activeTeam || !LOCAL_SNAPSHOTS_ENABLED ? "协作胶囊" : "本机快照"}>
        {connected && <ViewTabs label="胶囊视图" foldBelow={640} value={box} onChange={setBox} items={[
          ...(connected ? [
            { key: "pool" as const, label: "待认领池", count: poolCount },
            { key: "inbox" as const, label: "收到的" },
            { key: "outbox" as const, label: "发出的" },
            ...(hasCollab ? [{ key: "collab" as const, label: "协作需求" }] : []),
          ] : []),
          ...(LOCAL_SNAPSHOTS_ENABLED ? [{ key: "local" as const, label: "本机快照", count: localCapsules.length }] : []),
        ]} />}
        <div className="spacer" data-tauri-drag-region />
        {(connected || LOCAL_SNAPSHOTS_ENABLED) && (
          <button ref={newBtn} className="btn primary" aria-haspopup={quickMenu ? "menu" : undefined} onClick={() => (quickMenu ? setNewMenu(true) : blankDraft())}>
            <Icon name="plus" size={14} />{connected ? "提单或发送胶囊" : "新建本机快照"}
          </button>
        )}
        {newMenu && (
          <Menu anchor={{ el: newBtn.current!, align: "right", minWidth: 260 }} onClose={() => setNewMenu(false)}>
            <MenuItem icon="plus" onClick={() => { setNewMenu(false); blankDraft(); }}>{connected ? "空白胶囊…" : "空白快照…"}</MenuItem>
            <hr />
            <div className="menu-caption">从项目或任务创建</div>
            {quickSources.map((q) => (
              <MenuItem key={q.target} icon={q.target.startsWith("task:") ? "spark" : "folder"} onClick={() => {
                setNewMenu(false);
                setDraft({ title: q.title, body: "", project_remote: q.remote, task_title: q.target.startsWith("task:") ? q.label : null, source_target: q.target });
              }}>{q.label}</MenuItem>
            ))}
          </Menu>
        )}
        <Overflow caption={connected ? `${activeTeam?.name} · ${activeTeam?.user?.display_name}` : undefined} items={[
          connected ? { icon: "team", label: "团队管理", onClick: () => actions.go({ kind: "team" }) }
            : activeTeam ? { icon: "team", label: "重新连接团队…", onClick: () => actions.go({ kind: "team" }) }
            : { icon: "team", label: "加入团队…", onClick: () => actions.enterNewTeamConnect() },
        ]} />
      </Toolbar>
      {connected && spaceId && queue.map(row => (
        <div key={row.id} className="banner warn small cap-queue-banner">
          <Icon name="alert" size={14} />
          <span className="banner-t">
            {row.status ? `补发失败（HTTP ${row.status}），请重新创建` : "等待补发"} · {row.title}
          </span>
          {row.status && <button type="button" className="btn compact" onClick={() => api.capsuleQueue(spaceId, row.id).then(setQueue).catch(toastError)}>移除记录</button>}
        </div>
      ))}

      {error && <div className="banner warn"><Icon name="alert" />{error}</div>}

      <div className="page-body cap-page">
        {(connected || LOCAL_SNAPSHOTS_ENABLED) && (
        <div className="cap-filter-row">
          <div className="team-chips" role="group" aria-label="按类别筛选">
            {[{ key: "" as const, label: "全部" }, ...CAPSULE_CATEGORIES].map((x) => (
              <button
                key={x.key}
                type="button"
                className={"team-chip" + (categoryFilter === x.key ? " on" : "")}
                aria-pressed={categoryFilter === x.key}
                onClick={() => setCategoryFilter(x.key)}
              >
                {x.label}
              </button>
            ))}
          </div>
          {box !== "local" && connected && hubProjects.length > 0 && (
            <Select
              label="按项目筛选"
              icon="folder"
              value={projectFilter}
              onChange={setProjectFilter}
              options={[
                { value: "", label: "全部项目" },
                ...hubProjects.map((p) => ({ value: p.id, label: p.name })),
              ]}
            />
          )}
          {LOCAL_SNAPSHOTS_ENABLED && box === "local" && localProjs.length > 1 && (
            <Select label="按项目筛选" icon="folder" value={localProj} onChange={setLocalProj}
              options={[{ value: "", label: "全部项目" }, ...localProjs.map((n) => ({ value: n, label: n }))]} />
          )}
        </div>
        )}

        {!connected && !LOCAL_SNAPSHOTS_ENABLED && (
          <EmptyState
            icon="team"
            title={activeTeam ? "团队未连接" : "协作胶囊仅在团队空间可用"}
            description={activeTeam ? "请先在团队管理中重新连接，再查看或发送协作胶囊。" : "加入或部署团队后，即可在这里与同事流转协作胶囊。"}
            action={
              <button
                type="button"
                className="btn primary"
                onClick={() => (activeTeam ? actions.go({ kind: "team" }) : actions.enterNewTeamConnect())}
              >
                {activeTeam ? "前往团队管理" : "加入或部署团队"}
              </button>
            }
          />
        )}

        {box !== "local" && connected && (
          <>
            {hubCapsules.length === 0 && (
              <EmptyState
                icon="relay"
                title={categoryFilter ? `暂无「${categoryLabel(categoryFilter)}」类胶囊` : box === "pool" ? "暂无待认领事项" : box === "inbox" ? "暂无收到的协作胶囊" : box === "collab" ? "暂无多人协作需求" : "暂无发出的协作胶囊"}
                description={
                  categoryFilter
                    ? "调整类别或项目筛选，或新建一条协作胶囊。"
                    : box === "pool"
                      ? "管理员可在团队项目中绑定飞书文档来同步需求和缺陷。"
                      : box === "collab"
                        ? "在飞书群里 @机器人 并 @多位成员，会拆成每人一个子任务并汇总在这里。"
                        : "发送或收到协作胶囊后会显示在这里。"
                }
              />
            )}
            <div className="cap-grid">
            {hubCapsules.map((c) => {
              const previewText = (c.body || c.context?.task?.last_summary || c.context?.task?.goal || "").replace(/\s+/g, " ").trim();
              const srcDisp = resolveCapsuleSourceDisplay(c);
              const meta = c.source_meta;
              const ptr = c.context?.code_pointers?.[0] ?? null;
              const branch = ptr?.branch ?? c.context?.git?.branch ?? null;
              return (
                <div
                  key={c.id}
                  role="button"
                  tabIndex={0}
                  className="capsule-card"
                  onClick={() => setOpenHubId(c.id)}
                  onKeyDown={(e) => e.key === "Enter" && setOpenHubId(c.id)}
                >
                  <div className="cap-card-top">
                    <CategoryPill capsule={c} />
                    <span className={"cap-st " + capsuleDisplayStatus(c)}>{STATUS_LABEL[capsuleDisplayStatus(c)] ?? c.status}</span>
                    <span className="cap-when">#H-{c.no} · {timeAgo(c.updated_at)}</span>
                  </div>
                  <span className="cap-t" title={c.title}>{cardTitle(c)}</span>
                  {c.is_parent ? (
                    <SubtaskList items={c.subtasks ?? []} onOpen={setOpenHubId} />
                  ) : previewText && <div className="cap-preview">{previewText}</div>}
                  <div className="cap-card-meta">
                    {c.project_name && <Tag>{c.project_name}</Tag>}
                    {branch && <Tag mono><Icon name="branch" size={11} />{branch}</Tag>}
                    <SourceBadge kind={srcDisp.kind} label={srcDisp.label} size={12} />
                    {c.parent && <Tag title={c.parent.title}>属于 #H-{c.parent.no} · {progressText(c.parent.progress)}</Tag>}
                    {c.is_parent && c.progress && <Tag>{progressText(c.progress)}</Tag>}
                    {c.reserved_for && <Tag tone="warning" title="对方绑定飞书后自动转为待接手">已预留给 {c.reserved_for}</Tag>}
                    {!c.parent && meta?.assignee_unbound && meta.assignee_name && !meta.assignee_mismatch && (
                      <Tag tone="warning" title="原负责人未绑定飞书或不在此项目中">
                        原指派：{meta.assignee_name}（未绑定）
                      </Tag>
                    )}
                    {(meta?.assignee_mismatch || meta?.assignee_sync_pending) && (
                      <Tag
                        tone="warning"
                        title={
                          meta.assignee_sync_pending
                            ? "认领时尚未绑定团队飞书账号，飞书原表负责人未回写"
                            : `飞书原表负责人为「${meta.feishu_assignee_name || "空"}」，与当前认领人不一致`
                        }
                      >
                        {meta.feishu_assignee_name
                          ? `飞书原表：${meta.feishu_assignee_name}（不一致）`
                          : "飞书负责人未回写"}
                      </Tag>
                    )}
                    {!meta?.assignee_mismatch &&
                      !meta?.assignee_sync_pending &&
                      !["done", "cancelled"].includes(c.status) &&
                      (() => {
                        const shown =
                          meta?.feishu_account_name ||
                          meta?.feishu_raw_assignee_name ||
                          (c.to_feishu_name && c.to_name && c.to_feishu_name !== c.to_name ? c.to_feishu_name : undefined);
                        if (!shown || !c.to_name || shown.toLowerCase() === c.to_name.toLowerCase()) return null;
                        if (!meta?.feishu_account_mismatch && !(c.to_feishu_name && c.to_feishu_name !== c.to_name)) return null;
                        return (
                          <Tag
                            tone="warning"
                            title={
                              meta?.feishu_account_collision_user
                                ? `桌面负责人「${c.to_name}」绑定的飞书账号实名为「${shown}」，与团队成员「${meta.feishu_account_collision_user}」同名，疑似绑错账号`
                                : `桌面负责人「${c.to_name}」绑定的飞书账号实名为「${shown}」，飞书多维表人员列会显示为「${shown}」`
                            }
                          >
                            {meta?.feishu_account_collision_user
                              ? `疑绑错：飞书实显 ${shown}`
                              : `飞书实显：${shown}`}
                          </Tag>
                        );
                      })()}
                  </div>
                  <div className="cap-card-foot">
                    <span className="muted small">
                      {c.is_parent ? `提单人 ${formatCapsuleReporter(c)}` : box === "pool"
                        ? `${meta?.chat_name ? `群「${meta.chat_name}」 · ` : ""}${meta?.reporter_name || meta?.sender_name || meta?.reporter_unbound ? `提出人 ${formatCapsuleReporter(c)}` : c.from_name}`
                        : box === "inbox"
                          ? `来自 ${c.source_kind?.startsWith("feishu") || meta?.reporter_unbound ? formatCapsuleReporter(c) : c.from_name}`
                          : `给 ${c.to_name ?? "待认领池"}`}
                      {c.comments ? ` · ${c.comments} 条回复` : ""}
                    </span>
                    <div className="row-flex" onClick={(e) => e.stopPropagation()}>
                      {c.source_url && (
                        <button
                          type="button"
                          className="link small"
                          onClick={() => openUrl(c.source_url!).catch(toastError)}
                        >
                          飞书原文
                        </button>
                      )}
                      {box === "pool" && c.can_claim !== false && (
                        <ClaimButtons claiming={claimingId === c.id} deleting={deletingId === c.id}
                          onClaim={(start) => claimPoolItem(c, start)} />
                      )}
                      {canDeletePoolCapsule(c, activeTeam?.user) && (
                        <button
                          type="button"
                          className="btn small danger"
                          disabled={deletingId === c.id || claimingId === c.id}
                          onClick={() => deletePoolItem(c)}
                        >
                          <Icon name="trash" size={13} />{deletingId === c.id ? "删除中…" : "删除"}
                        </button>
                      )}
                      {canCancelClaimedCapsule(c, activeTeam?.user) && (
                        <button
                          type="button"
                          className="btn small danger"
                          disabled={cancellingId === c.id || capsuleDisplayStatus(c) === "stopping"}
                          onClick={() => cancelClaimedItem(c)}
                        >
                          <Icon name="stop" size={12} />
                          {capsuleDisplayStatus(c) === "stopping" ? "终止中…" : cancellingId === c.id ? "取消中…" : c.is_parent ? "取消整单" : c.parent ? "取消子任务" : "取消 / 停止"}
                        </button>
                      )}
                      {box === "inbox" && ["open", "accepted"].includes(c.status) && c.context && (
                        <span className="cap-ready-hint"><Icon name="spark" size={11} />可恢复任务</span>
                      )}
                    </div>
                  </div>
                </div>
              );
            })}
            </div>
          </>
        )}

        {LOCAL_SNAPSHOTS_ENABLED && box === "local" && (
          <>
            {shownLocal.length === 0 && (
              <EmptyState
                icon="relay"
                title={categoryFilter ? `暂无「${categoryLabel(categoryFilter)}」类快照` : "暂无本机快照"}
                description={connected ? "保存项目或任务进度后，可随时从这里恢复继续。" : "保存项目或任务进度后，可随时从这里恢复继续；连接团队后还可发给同事。"}
              />
            )}

            <div className="cap-grid">
            {shownLocal.map((c) => {
              const previewText = (c.body || c.context?.task?.last_summary || c.context?.task?.goal || "").replace(/\s+/g, " ").trim();
              const ptr = c.context?.code_pointers?.[0] ?? null;
              const git = c.context?.git ?? null;
              const branch = ptr?.branch ?? git?.branch ?? null;
              const sha = (ptr?.commit ?? git?.head_commit)?.slice(0, 8);
              const nFiles = c.context?.diff?.total_files ?? ptr?.total_files ?? 0;
              const nAtt = c.context?.attachments?.length ?? 0;
              return (
                <button key={c.id} className="capsule-card" onClick={() => setOpenLocalId(c.id)}>
                  <div className="cap-card-top">
                    <CategoryPill capsule={c} />
                    {ptr?.pushed === false && <Tag tone="warning" title="保存时有本地提交尚未推送到远端">未推送</Tag>}
                    {git?.dirty && <Tag tone="warning" title="保存时工作区有未提交改动">未提交</Tag>}
                    <span className="cap-when" title={`保存于 ${new Date(c.updated_at).toLocaleString()}`}>#L-{c.no} · {timeAgo(c.updated_at)}</span>
                  </div>
                  <span className="cap-t" title={c.title}>{cardTitle(c)}</span>
                  {previewText && <div className="cap-preview">{previewText}</div>}
                  <div className="cap-card-foot">
                    <span className="cap-where" title={branch ? `分支 ${branch}` : undefined}>{[c.context?.project?.name, sha ?? branch, nFiles > 0 && `${nFiles} 文件`, nAtt > 0 && `${nAtt} 附件`].filter(Boolean).join(" · ") || "未关联代码"}</span>
                    <span className="btn small">恢复继续…</span>
                  </div>
                </button>
              );
            })}
            </div>
          </>
        )}
      </div>

      {draft && (
        <NewCapsuleDialog
          draft={draft}
          connected={connected}
          spaceId={spaceId}
          hubProjects={hubProjects}
          recentProjectId={recentHubProjectId}
          contacts={contacts.filter((u) => !u.disabled && u.id !== activeTeam?.user?.id)}
          onClose={() => setDraft(null)}
          onSentHub={(targetBox) => {
            setDraft(null);
            setBox(targetBox);
            loadHub(targetBox, projectFilter);
          }}
          onSavedLocal={(entry) => {
            const saved = addLocalCapsule(entry);
            setDraft(null);
            setBox("local");
            setOpenLocalId(saved.id);
          }}
        />
      )}

      {openHubId && (
        <HubCapsuleView
          id={openHubId}
          spaceId={spaceId}
          me={activeTeam?.user}
          onClose={() => {
            setOpenHubId(null);
            loadHub();
          }}
        />
      )}

    </div>
  );
}

function NewCapsuleDialog({
  draft,
  connected,
  spaceId,
  hubProjects,
  recentProjectId,
  contacts,
  onClose,
  onSentHub,
  onSavedLocal,
}: {
  draft: CapsuleDraft;
  connected: boolean;
  spaceId: string | null;
  hubProjects: HubProject[];
  recentProjectId: string;
  contacts: any[];
  onClose: () => void;
  onSentHub: (targetBox: "pool" | "outbox") => void;
  onSavedLocal: (entry: Omit<LocalCapsule, "id" | "no" | "created_at" | "updated_at">) => void;
}) {
  const localTasks = useStore(scopedTasksOf);
  const localProjects = useStore(scopedProjectsOf);
  const allProjects = useStore((s) => s.projects);
  const deviceId = useStore((s) => s.deviceId);

  const orderedHubProjects = useMemo(
    () => [
      ...hubProjects.filter((p) => !isLegacyDefaultProject(p)),
      ...hubProjects.filter((p) => isLegacyDefaultProject(p)),
    ],
    [hubProjects],
  );
  const isNonDefaultHubProject = (id: string | null | undefined) =>
    !!id && hubProjects.some((p) => p.id === id && !isLegacyDefaultProject(p));

  const POOL_SENTINEL = "__pool__";
  const canSendTeam = connected && (contacts.length > 0 || hubProjects.length > 0);
  const [targetMode, setTargetMode] = useState<"team" | "local">(!LOCAL_SNAPSHOTS_ENABLED || canSendTeam || draft.to ? "team" : "local");
  const [modeTouched, setModeTouched] = useState(false);
  const [to, setTo] = useState(draft.to ?? (hubProjects.length > 0 ? POOL_SENTINEL : contacts[0]?.id ?? ""));
  const [hubProjectId, setHubProjectId] = useState<string>(() =>
    isNonDefaultHubProject(recentProjectId) ? recentProjectId : "",
  );
  const [projectTouched, setProjectTouched] = useState(false);

  useEffect(() => {
    if (!modeTouched && canSendTeam) setTargetMode("team");
  }, [canSendTeam, modeTouched]);

  useEffect(() => {
    if (!projectTouched && !hubProjectId && isNonDefaultHubProject(recentProjectId)) {
      setHubProjectId(recentProjectId);
    } else if (hubProjectId && !hubProjects.some((p) => p.id === hubProjectId)) {
      setHubProjectId("");
    }
  }, [hubProjects, hubProjectId, projectTouched, recentProjectId]);

  useEffect(() => {
    if (to === POOL_SENTINEL) {
      if (hubProjects.length === 0 && contacts.length > 0) setTo(contacts[0].id);
      return;
    }
    if (!contacts.some((u) => u.id === to)) {
      const preferred =
        draft.to && contacts.some((u) => u.id === draft.to)
          ? draft.to
          : hubProjects.length > 0
            ? POOL_SENTINEL
            : contacts[0]?.id ?? "";
      setTo(preferred);
    }
  }, [contacts, hubProjects.length, to, draft.to]);

  const defaultSource = useMemo(() => {
    if (draft.preloaded_context) return "";
    if (draft.source_target !== undefined) return draft.source_target ?? "";
    const recentTask = localTasks.find((t) => !t.scratch && !t.archived_at && (!deviceId || !t.origin_device || t.origin_device === deviceId));
    if (recentTask) return `task:${recentTask.id}`;
    const firstProj = localProjects.find((p) => p.local_path);
    return firstProj ? `project:${firstProj.id}` : "";
  }, [draft.preloaded_context, draft.source_target, localTasks, localProjects, deviceId]);

  const [source, setSource] = useState<string>(defaultSource);
  const [category, setCategory] = useState<CapsuleCategory>(() => splitCapsuleTitle(draft.title).category ?? "relay");
  const [content, setContent] = useState(() => splitCapsuleTitle(draft.title).content);
  const [titleTouched, setTitleTouched] = useState(!!draft.title.trim());
  const title = composeCapsuleTitle(category, content);
  const [body, setBody] = useState(draft.body);
  // 第二层：结构化交接四字段（默认折叠，均可留空）与类别专项
  const [layer2Open, setLayer2Open] = useState(false);
  const [goal, setGoal] = useState("");
  const [progress, setProgress] = useState("");
  const [blockerNext, setBlockerNext] = useState("");
  const [acceptance, setAcceptance] = useState("");
  const [reproSteps, setReproSteps] = useState("");
  const [decisionOptions, setDecisionOptions] = useState("");
  // 第三层：可选深化字段与加密附件
  const [layer3Open, setLayer3Open] = useState(false);
  const [ruledOut, setRuledOut] = useState("");
  const [risks, setRisks] = useState("");
  const [pendingAttachments, setPendingAttachments] = useState<PendingCapsuleAttachment[]>([]);
  const [attErr, setAttErr] = useState<string | null>(null);
  const [storagePolicy, setStoragePolicy] = useState<CapsuleStoragePolicy>(DEFAULT_STORAGE_POLICY);
  const [context, setContext] = useState<CapsuleContext | null>(draft.preloaded_context ?? null);
  const [collecting, setCollecting] = useState(false);
  const [collectErr, setCollectErr] = useState<string | null>(null);
  const [attachUnpushedPatch, setAttachUnpushedPatch] = useState(false);
  const [patchPreview, setPatchPreview] = useState<UnpushedPatchPreview | null>(null);
  const [patchSelectedFiles, setPatchSelectedFiles] = useState<string[]>([]);
  const [patchConfirmed, setPatchConfirmed] = useState(false);
  const [patchLoading, setPatchLoading] = useState(false);
  const [patchErr, setPatchErr] = useState<string | null>(null);
  const [sending, setSending] = useState(false);

  const sourceOptions = useMemo(() => {
    const opts: { value: string; label: string; hint?: string }[] = [
      { value: "", label: draft.preloaded_context ? "保留已附内容" : "不附带代码" },
    ];
    for (const t of localTasks) {
      if (t.scratch || t.archived_at) continue;
      if (deviceId && t.origin_device && t.origin_device !== deviceId) continue;
      const proj = localProjects.find((p) => p.id === t.project_id);
      opts.push({
        value: `task:${t.id}`,
        label: `任务：${t.title}`,
        hint: proj ? `${proj.name} · 附上任务进度${proj.local_path ? "和代码改动" : ""}` : "附上任务进度",
      });
    }
    for (const p of localProjects) {
      opts.push({
        value: `project:${p.id}`,
        label: `项目：${p.name}`,
        hint: p.local_path ? "附上当前分支、最近提交和未提交改动" : "仅附项目信息",
      });
    }
    return opts;
  }, [localTasks, localProjects, deviceId, draft.preloaded_context]);

  const collect = async (target: string) => {
    if (!target) {
      setContext(draft.preloaded_context ?? null);
      setCollectErr(null);
      return;
    }
    setCollecting(true);
    setCollectErr(null);
    try {
      const ctx = await api.capsuleCollectContext(target);
      setContext(ctx);
      if (!projectTouched) {
        if (target.startsWith("task:")) {
          const tid = target.slice(5);
          const t = localTasks.find((x) => x.id === tid);
          const lp = t?.project_id ? localProjects.find((x) => x.id === t.project_id) : null;
          if (lp?.hub_project_id && isNonDefaultHubProject(lp.hub_project_id)) setHubProjectId(lp.hub_project_id);
        } else if (target.startsWith("project:")) {
          const pid = target.slice(8);
          const lp = localProjects.find((x) => x.id === pid);
          if (lp?.hub_project_id && isNonDefaultHubProject(lp.hub_project_id)) setHubProjectId(lp.hub_project_id);
        }
      }
      if (!titleTouched) {
        if (ctx.task?.title) setContent(ctx.task.title);
        else if (ctx.project?.name) setContent(`${ctx.project.name}${ctx.git?.branch ? ` (${ctx.git.branch})` : ""}`);
      }
    } catch (e) {
      setContext(null);
      setCollectErr(errText(e));
    } finally {
      setCollecting(false);
    }
  };

  useEffect(() => {
    collect(source);
    setAttachUnpushedPatch(false);
    setPatchPreview(null);
    setPatchSelectedFiles([]);
    setPatchConfirmed(false);
    setPatchErr(null);
  }, [source]);

  useEffect(() => {
    if (!connected || !spaceId) return;
    api
      .hub("GET", "/api/capsule-storage/policy", undefined, spaceId)
      .then((res) => {
        if (res?.policy) setStoragePolicy(res.policy);
      })
      .catch(() => {});
  }, [connected, spaceId]);

  const effectiveContext = useMemo<CapsuleContext | null>(() => {
    const handoverObj = {
      goal: goal.trim() || undefined,
      progress: progress.trim() || undefined,
      blocker_next: blockerNext.trim() || undefined,
      acceptance: acceptance.trim() || undefined,
      repro_steps: category === "bug" && reproSteps.trim() ? reproSteps.trim() : undefined,
      decision_options: category === "decision" && decisionOptions.trim() ? decisionOptions.trim() : undefined,
    };
    const hasHandover = Object.values(handoverObj).some(Boolean);
    const extrasObj = {
      ruled_out: ruledOut.trim() || undefined,
      risks: risks.trim() || undefined,
    };
    const hasExtras = Object.values(extrasObj).some(Boolean);
    if (!context && !hasHandover && !hasExtras) return null;
    return {
      version: context?.version ?? 2,
      ...(context ?? {}),
      ...(hasHandover ? { handover: handoverObj } : {}),
      ...(hasExtras ? { extras: extrasObj } : {}),
    };
  }, [context, goal, progress, blockerNext, acceptance, reproSteps, decisionOptions, category, ruledOut, risks]);

  const handlePickAttachments = async (files: FileList | null) => {
    if (!files || files.length === 0) return;
    setAttErr(null);
    let count = pendingAttachments.length;
    let totalBytes = pendingAttachments.reduce((s, a) => s + a.sizeBytes, 0);
    const added: PendingCapsuleAttachment[] = [];
    const errors: string[] = [];
    for (const file of Array.from(files)) {
      const res = await prepareCapsuleAttachment(file, {
        compressImages: true,
        policy: storagePolicy,
        existingCount: count,
        existingBytes: totalBytes,
      });
      if (res.error) {
        errors.push(res.error);
      } else if (res.item) {
        added.push(res.item);
        count += 1;
        totalBytes += res.item.sizeBytes;
      }
    }
    if (added.length > 0) setPendingAttachments((prev) => [...prev, ...added]);
    if (errors.length > 0) setAttErr(errors.join("；"));
  };
  const chosenHubProj = useMemo(() => hubProjects.find((p) => p.id === hubProjectId) ?? null, [hubProjects, hubProjectId]);
  const unpushedStatus = useMemo(() => {
    const ptr = effectiveContext?.code_pointers?.[0];
    const hasUnpushedCommit = ptr?.pushed === false;
    const isDirty = !!effectiveContext?.git?.dirty;
    if (!hasUnpushedCommit && !isDirty) return null;
    return {
      branch: ptr?.branch ?? effectiveContext?.git?.branch ?? null,
      commit: ptr?.commit || effectiveContext?.git?.head_commit || null,
      hasUnpushedCommit,
      isDirty,
    };
  }, [effectiveContext]);
  const canOfferUnpushedPatch =
    targetMode === "team" &&
    to !== POOL_SENTINEL &&
    !!to &&
    !!source &&
    !!chosenHubProj?.allow_unpushed_patch;

  const scanUnpushedPatch = async (selected?: string[]) => {
    if (!source) return;
    setPatchLoading(true);
    setPatchErr(null);
    setPatchConfirmed(false);
    try {
      const res = await api.capsulePrepareUnpushedPatch(source, selected ?? null);
      setPatchPreview(res);
      setPatchSelectedFiles(res.files.filter((f) => f.selected).map((f) => f.path));
    } catch (e) {
      setPatchPreview(null);
      setPatchErr(errText(e));
    } finally {
      setPatchLoading(false);
    }
  };

  const previewLocalProject = useMemo(
    () =>
      resolvePreviewLocalProject({
        source,
        hubProjectId,
        tasks: localTasks,
        scopedProjects: localProjects,
        allProjects,
        context: effectiveContext,
        fallbackRemote: draft.project_remote,
      }),
    [source, hubProjectId, localTasks, localProjects, allProjects, effectiveContext, draft.project_remote],
  );

  const submit = async () => {
    if (sending || !title) return;
    const remote = effectiveContext?.project?.remote_url ?? draft.project_remote ?? null;
    const taskTitle = effectiveContext?.task?.title ?? draft.task_title ?? null;

    if (LOCAL_SNAPSHOTS_ENABLED && targetMode === "local") {
      onSavedLocal({
        title,
        category,
        body,
        project_remote: remote,
        task_title: taskTitle,
        context: effectiveContext,
      });
      toast("已保存本机快照", title, "success");
      return;
    }

    const toPool = to === POOL_SENTINEL;
    if (!toPool && !to) return;
    if (!hubProjectId) {
      toast("请先选择团队项目", undefined, "warn");
      return;
    }
    setSending(true);
    try {
      const created = await api.hub("POST", "/api/capsules", {
        to_user: toPool ? null : to,
        title,
        category,
        body,
        project_id: hubProjectId,
        project_remote: remote,
        task_title: taskTitle,
        context: effectiveContext,
      }, spaceId);
      const createdId: string | undefined = created?.capsule?.id;
      const trimNotices: string[] = Array.isArray(created?.trim_notices) ? created.trim_notices : [];

      if (
        createdId &&
        canOfferUnpushedPatch &&
        attachUnpushedPatch &&
        patchConfirmed &&
        patchPreview?.patch_text &&
        patchPreview.base_commit &&
        patchPreview.blocked_reasons.length === 0
      ) {
        try {
          await api.hub(
            "POST",
            `/api/capsules/${createdId}/patch`,
            {
              confirmed: true,
              base_commit: patchPreview.base_commit,
              files: patchSelectedFiles,
              patch_text: patchPreview.patch_text,
              ttl_hours: 24,
            },
            spaceId,
          );
        } catch (pe) {
          toast("胶囊已发送，但未推送 Patch 附件上传失败", errText(pe), "warn");
        }
      }

      if (createdId && pendingAttachments.length > 0) {
        let dedupCount = 0;
        const failedAtts: string[] = [];
        for (const att of pendingAttachments) {
          try {
            const up = await api.hub(
              "POST",
              `/api/capsules/${createdId}/attachments`,
              {
                filename: att.filename,
                mime_type: att.mimeType,
                data_b64: att.dataB64,
                sha256: att.sha256 || undefined,
                width: att.width,
                height: att.height,
                compressed: att.compressed,
              },
              spaceId,
            );
            if (up?.deduplicated) dedupCount += 1;
          } catch (ae) {
            failedAtts.push(`${att.filename}（${errText(ae)}）`);
          }
        }
        if (failedAtts.length > 0) {
          toast("部分加密附件上传失败", failedAtts.join("；"), "warn");
        } else if (dedupCount > 0) {
          toast("加密附件已上传", `共 ${pendingAttachments.length} 个（其中 ${dedupCount} 个命中内容哈希去重）`, "info");
        }
      }

      const chosenProj = hubProjects.find((p) => p.id === hubProjectId);
      if (chosenProj && !isLegacyDefaultProject(chosenProj)) {
        saveLastHubProject(spaceId, hubProjectId);
      }
      if (created?.queued) toast("胶囊已在本机排队", attachUnpushedPatch ? "恢复连接后只补发胶囊，Patch 附件未入队" : "恢复连接后自动补发，请勿重复提交", "info");
      else toast(
        toPool ? "已提交到项目待认领池" : "胶囊已发出",
        trimNotices.length > 0
          ? `${title}（${trimNotices[0]}）`
          : effectiveContext
            ? `${title}（已附代码指针与精简现场）`
            : title,
        "success",
      );
      onSentHub(toPool ? "pool" : "outbox");
    } catch (e) {
      toastError(e, "发送失败");
    } finally {
      setSending(false);
    }
  };

  const toPool = to === POOL_SENTINEL;
  const patchReady =
    !attachUnpushedPatch ||
    (patchConfirmed && !!patchPreview?.patch_text && patchPreview.blocked_reasons.length === 0);
  const canSubmit =
    !!title &&
    !collecting &&
    !sending &&
    !patchLoading &&
    patchReady &&
    ((LOCAL_SNAPSHOTS_ENABLED && targetMode === "local") || (!!hubProjectId && (toPool || !!to)));

  return (
    <Dialog
      title={targetMode === "team" ? "提单或发送胶囊" : "新建本机快照"}
      wide
      onClose={onClose}
      actions={
        <>
          <button className="btn" onClick={onClose}>取消</button>
          <button className="btn primary" disabled={!canSubmit} onClick={submit}>
            {sending ? "发送中…" : targetMode === "team" ? (toPool ? "提交到待认领池" : effectiveContext ? "附上进度并发送" : "发送胶囊") : "保存快照"}
          </button>
        </>
      }
    >
      {connected && LOCAL_SNAPSHOTS_ENABLED && (
        <div className="row-flex">
          <div className="seg">
            <button className={targetMode === "team" ? "on" : ""} onClick={() => { setModeTouched(true); setTargetMode("team"); }}>发送到团队</button>
            <button className={targetMode === "local" ? "on" : ""} onClick={() => { setModeTouched(true); setTargetMode("local"); }}>仅存本机</button>
          </div>
        </div>
      )}

      {targetMode === "team" && hubProjects.length === 0 && (
        <div className="banner warn">
          <Icon name="alert" />
          <span className="banner-t">{LOCAL_SNAPSHOTS_ENABLED ? "请联系管理员创建团队项目，或改为保存本机快照。" : "请联系管理员创建团队项目后再提单或发送胶囊。"}</span>
        </div>
      )}

      <div className={targetMode === "team" ? "cap-form-row" : "cap-form-row single"}>
        {targetMode === "team" && hubProjects.length > 0 && (
          <div className="field">
            团队项目（必选）
            <Select
              block
              label="所属团队项目"
              placeholder="请选择所属团队项目"
              value={hubProjectId}
              onChange={(v) => {
                setProjectTouched(true);
                setHubProjectId(v);
              }}
              options={orderedHubProjects.map((p) => ({
                value: p.id,
                label: isLegacyDefaultProject(p) ? `${p.name}（历史默认项目）` : p.name,
              }))}
            />
          </div>
        )}
        {targetMode === "team" && (
          <div className="field">
            指派对象
            <Select
              block
              label="指派对象"
              value={to}
              onChange={setTo}
              placeholder="选择接收人或待认领池"
              options={[
                ...(hubProjects.length > 0 ? [{ value: POOL_SENTINEL, label: "待认领池（由成员认领）" }] : []),
                ...contacts.map((u) => ({ value: u.id, label: `${u.display_name}（@${u.username}）` })),
              ]}
            />
          </div>
        )}
        <div className="field">
          附带现场（可选）
          <div className="row-flex">
            <Select block label="自动附带现场" value={source} onChange={setSource} options={sourceOptions} />
            {source && (
              <button type="button" className="btn icon ghost" title="重新采集现场" disabled={collecting} onClick={() => collect(source)}>
                <Icon name="refresh" />
              </button>
            )}
          </div>
        </div>
      </div>

      <div className="cap-title-row">
        <div className="field">
          类别
          <Select
            block
            label="胶囊类别"
            value={category}
            onChange={(v) => setCategory(v as CapsuleCategory)}
            options={CAPSULE_CATEGORIES.map((c) => ({ value: c.key, label: c.label }))}
          />
        </div>
        <label className="field">
          内容
          <input
            className="input"
            value={content}
            onChange={(e) => {
              // 粘贴带前缀的完整标题时自动切换类别
              const parsed = splitCapsuleTitle(e.target.value);
              if (parsed.category) setCategory(parsed.category);
              setContent(parsed.category ? parsed.content : e.target.value);
              setTitleTouched(true);
            }}
            placeholder="例如：修复登录超时"
          />
        </label>
      </div>
      {title && <div className="small muted">标题：{title}</div>}

      {/* 第二层：结构化交接四字段（默认折叠，均可留空）与类别专项 */}
      {(() => {
        const layer2FilledCount = [goal, progress, blockerNext, acceptance, reproSteps, decisionOptions].filter((x) => x.trim()).length;
        return (
          <div className="cap-tier-box" data-testid="capsule-create-layer2">
            <button
              type="button"
              className="cap-tier-toggle"
              data-testid="capsule-layer2-toggle"
              aria-expanded={layer2Open}
              onClick={() => setLayer2Open((v) => !v)}
            >
              <Icon name="chevron" size={12} className={"chev" + (layer2Open ? " open" : "")} />
              <b>交接信息（选填）</b>
              <span className="muted small">
                目标 / 进展 / 卡点与下一步 / 验收标准
                {layer2FilledCount > 0 ? `（已填 ${layer2FilledCount} 项）` : "（留空项将在详情页标注「发起方未写」）"}
              </span>
            </button>
            {layer2Open && (
              <div className="cap-tier-body">
                <div className="cap-tier-grid">
                  <label className="field">
                    目标
                    <textarea className="input" rows={2} value={goal} onChange={(e) => setGoal(e.target.value)} placeholder="要解决什么问题 / 达成什么目标（可留空）" />
                  </label>
                  <label className="field">
                    进展
                    <textarea className="input" rows={2} value={progress} onChange={(e) => setProgress(e.target.value)} placeholder="目前已经做到哪一步（可留空）" />
                  </label>
                  <label className="field">
                    卡点与下一步
                    <textarea className="input" rows={2} value={blockerNext} onChange={(e) => setBlockerNext(e.target.value)} placeholder="卡在哪里、接手人第一步建议做什么（可留空）" />
                  </label>
                  <label className="field">
                    验收标准
                    <textarea className="input" rows={2} value={acceptance} onChange={(e) => setAcceptance(e.target.value)} placeholder="怎么判断已经完成（可留空）" />
                  </label>
                </div>
                {category === "bug" && (
                  <label className="field" data-testid="capsule-bug-repro-field">
                    复现步骤（缺陷类别专项）
                    <textarea className="input" rows={2} value={reproSteps} onChange={(e) => setReproSteps(e.target.value)} placeholder="1. 操作步骤 2. 实际现象 3. 期望现象（可留空）" />
                  </label>
                )}
                {category === "decision" && (
                  <label className="field" data-testid="capsule-decision-options-field">
                    选项与结论（决策类别专项）
                    <textarea className="input" rows={2} value={decisionOptions} onChange={(e) => setDecisionOptions(e.target.value)} placeholder="列出候选方案、权衡依据与当前结论（可留空）" />
                  </label>
                )}
              </div>
            )}
          </div>
        );
      })()}

      <label className="field">
        自由补充说明（可选）
        <textarea className="input" rows={2} value={body} onChange={(e) => setBody(e.target.value)} placeholder="保留自由文本区：补充背景、链接或临时备注" />
      </label>

      {/* 第三层：可选深化信息（已排除方案 / 风险提示 / Hub 加密附件与图片） */}
      <div className="cap-tier-box" data-testid="capsule-create-layer3">
        <button
          type="button"
          className="cap-tier-toggle"
          aria-expanded={layer3Open}
          onClick={() => setLayer3Open((v) => !v)}
        >
          <Icon name="chevron" size={12} className={"chev" + (layer3Open ? " open" : "")} />
          <b>深化信息与加密附件（选填）</b>
          <span className="muted small">
            已排除方案 / 风险提示 / 图片与文档附件
            {pendingAttachments.length > 0 ? `（已选 ${pendingAttachments.length} 个）` : ""}
          </span>
        </button>
        {layer3Open && (
          <div className="cap-tier-body">
            <div className="cap-tier-grid">
              <label className="field">
                已排除方案
                <textarea className="input" rows={2} value={ruledOut} onChange={(e) => setRuledOut(e.target.value)} placeholder="已经试过且行不通的思路，避免接手人重复踩坑" />
              </label>
              <label className="field">
                风险提示
                <textarea className="input" rows={2} value={risks} onChange={(e) => setRisks(e.target.value)} placeholder="影响范围、兼容性风险或回滚注意事项" />
              </label>
            </div>
            {targetMode === "team" && (
              <div className="cap-att-uploader">
                <div className="row-flex" style={{ margin: "4px 0 6px", flexWrap: "wrap", gap: 8 }}>
                  <label className="btn small" style={{ cursor: "pointer" }}>
                    <Icon name="clip" size={13} />选择图片 / 附件
                    <input
                      type="file"
                      multiple
                      accept=".png,.jpg,.jpeg,.webp,.gif,.pdf,.txt,.md,.json,.log,.csv,.yaml,.yml,.toml,.zip"
                      style={{ display: "none" }}
                      onChange={(e) => {
                        void handlePickAttachments(e.target.files);
                        e.target.value = "";
                      }}
                    />
                  </label>
                  <span className="muted small">
                    自动压缩超大图 · Hub 加密对象区存储（去重 · 保留 {storagePolicy.retention_days} 天 · 单文件 ≤ {formatBytesHuman(storagePolicy.max_file_bytes)} · 单胶囊 ≤ {formatBytesHuman(storagePolicy.max_capsule_bytes)} / {storagePolicy.max_capsule_files} 个）
                  </span>
                </div>
                {attErr && (
                  <div className="banner warn small" role="alert">
                    <Icon name="alert" size={14} />
                    <span className="banner-t">{attErr}</span>
                  </div>
                )}
                {pendingAttachments.length > 0 && (
                  <div className="cap-att-list">
                    {pendingAttachments.map((att) => (
                      <div key={att.localId} className="cap-att-card">
                        <div className="cap-att-row">
                          {att.previewUrl ? (
                            <img src={att.previewUrl} alt={att.filename} className="cap-att-thumb" />
                          ) : (
                            <Icon name="clip" size={14} />
                          )}
                          <div className="cap-att-info">
                            <div className="cap-att-name">{att.filename}</div>
                            <div className="muted small mono">
                              {formatBytesHuman(att.sizeBytes)}
                              {att.compressed ? `（原 ${formatBytesHuman(att.originalBytes)} 已压缩）` : ""}
                              {att.sha256 ? ` · sha256:${att.sha256.slice(0, 8)}` : ""}
                            </div>
                          </div>
                          <button
                            type="button"
                            className="btn small ghost danger"
                            onClick={() => setPendingAttachments((prev) => prev.filter((x) => x.localId !== att.localId))}
                          >
                            移除
                          </button>
                        </div>
                      </div>
                    ))}
                  </div>
                )}
              </div>
            )}
          </div>
        )}
      </div>

      {collecting && <div className="cap-loading"><span className="spin" />正在整理项目改动和任务进度…</div>}
      {collectErr && <div className="banner warn"><Icon name="alert" />现场采集失败：{collectErr}</div>}

      {effectiveContext && (
        <div className="cap-preview-box">
          {targetMode === "team" && unpushedStatus && (
            <div
              className={"banner " + (attachUnpushedPatch && patchConfirmed ? "info" : "warn")}
              role="alert"
            >
              <Icon name="alert" />
              <div className="banner-t">
                <b>
                  {unpushedStatus.isDirty
                    ? "当前仓库存在未提交改动或未推送提交（跨设备恢复将缺失）"
                    : "当前提交仅存在于本机，尚未推送到远端（跨设备恢复将找不到该基准）"}
                </b>
                <div className="small muted" style={{ marginTop: 2 }}>
                  {unpushedStatus.branch ? `分支 ${unpushedStatus.branch}` : "当前分支"}
                  {unpushedStatus.commit ? ` @ ${unpushedStatus.commit.slice(0, 8)}` : ""}
                  {attachUnpushedPatch && patchConfirmed
                    ? " · 已附加限时 24h Patch 供同事只读预览；如需同事直接基于同一提交创建工作区，仍建议先推送分支。"
                    : canOfferUnpushedPatch
                      ? " · 建议先推送分支到远端，或勾选下方「附加未推送 Patch（限时 24h）」，避免同事跨设备恢复时基准缺失。"
                      : " · 建议先推送当前分支到远端（或联系管理员在团队项目设置中开启限时 Patch 附件），避免同事跨设备恢复时找不到提交。"}
                </div>
              </div>
            </div>
          )}
          <div className="row-flex">
            <span className="small muted">默认仅附带短结论、代码指针（≤20 文件）与免仓摘要，不附提交历史或完整 Diff 正文。</span>
            <div className="spacer" />
            {canOfferUnpushedPatch && (
              <label className="chip small">
                <input
                  type="checkbox"
                  className="switch"
                  checked={attachUnpushedPatch}
                  onChange={(e) => {
                    const next = e.target.checked;
                    setAttachUnpushedPatch(next);
                    if (next) scanUnpushedPatch();
                  }}
                />{" "}
                附加未推送 Patch（限时 24h）
              </label>
            )}
          </div>
          {attachUnpushedPatch && canOfferUnpushedPatch && (
            <div className="cap-sec">
              <div className="cap-sec-h">
                <Icon name="diff" size={14} />
                <b>未推送改动显式确认（排除已推送、敏感/忽略/二进制/生成物，上限 64 KiB）</b>
              </div>
              {patchLoading && <div className="small muted">正在扫描仅未推送改动并执行敏感信息校验…</div>}
              {patchErr && <div className="banner warn"><Icon name="alert" />{patchErr}</div>}
              {patchPreview && !patchPreview.has_unpushed && (
                <div className="small muted">当前仓库无未推送改动，直接传代码指针即可。</div>
              )}
              {patchPreview && patchPreview.has_unpushed && (
                <>
                  <div className="small muted" style={{ marginBottom: 6 }}>
                    基线 <code>{patchPreview.base_commit?.slice(0, 8)}</code> · 已选 {(patchPreview.total_selected_bytes / 1024).toFixed(1)} / {(patchPreview.max_bytes / 1024).toFixed(0)} KiB
                  </div>
                  {patchPreview.blocked_reasons.length > 0 && (
                    <div className="banner warn" style={{ marginBottom: 6 }}>
                      <Icon name="alert" />
                      <div>{patchPreview.blocked_reasons.join("；")}</div>
                    </div>
                  )}
                  <div className="cap-files" style={{ marginBottom: 8 }}>
                    {patchPreview.files.map((f) => (
                      <label key={f.path} className="cap-file" style={{ cursor: f.excluded_reason ? "not-allowed" : "pointer" }}>
                        <input
                          type="checkbox"
                          disabled={!!f.excluded_reason}
                          checked={patchSelectedFiles.includes(f.path)}
                          onChange={(e) => {
                            const next = e.target.checked
                              ? [...patchSelectedFiles, f.path]
                              : patchSelectedFiles.filter((p) => p !== f.path);
                            scanUnpushedPatch(next);
                          }}
                        />
                        <code className="cap-file-p">{f.path}</code>
                        {f.excluded_reason ? (
                          <span className="muted small">{f.excluded_reason}</span>
                        ) : (
                          <span className="mono small muted">{(f.bytes / 1024).toFixed(1)} KiB</span>
                        )}
                      </label>
                    ))}
                  </div>
                  {patchPreview.patch_text && patchPreview.blocked_reasons.length === 0 && (
                    <label className="chip small">
                      <input
                        type="checkbox"
                        checked={patchConfirmed}
                        onChange={(e) => setPatchConfirmed(e.target.checked)}
                      />{" "}
                      我已核对所选未推送文件不含密钥，确认加密限时（24h）仅向当前指定接收人提供只读预览
                    </label>
                  )}
                </>
              )}
            </div>
          )}
          <CapsuleContextCard context={effectiveContext} localProject={previewLocalProject} compact />
        </div>
      )}
    </Dialog>
  );
}

function capsuleBaselineInfo(context: CapsuleContext | null | undefined) {
  const ptr = context?.code_pointers?.[0];
  const branch = ptr?.branch ?? context?.git?.branch ?? null;
  const commit = (ptr?.commit && ptr.commit.trim()) || context?.git?.head_commit || null;
  const pushed = ptr?.pushed ?? null;
  return { branch, commit, pushed, hasBaseline: Boolean(branch || commit) };
}

function buildMissingBaselineReminder(
  tagPrefix: "H" | "L",
  capsuleNo: number,
  title: string,
  plan: import("../api").RestorePlan,
  hasPatch: boolean,
): string {
  const targetParts = [
    plan.target_branch ? `分支 ${plan.target_branch}` : "",
    plan.target_commit ? `提交 ${plan.target_commit.slice(0, 8)}` : "",
  ].filter(Boolean);
  const targetText = targetParts.join(" @ ") || "胶囊代码基准";
  const patchHint = hasPatch ? "（胶囊已附带限时 Patch，但我需要完整基准提交才能建工作区）" : "，或重发胶囊时附带限时 Patch";
  return `协作胶囊 #${tagPrefix}-${capsuleNo}「${title}」需要 ${targetText}，我在本机拉取远端后仍找不到该提交，麻烦推送一下该分支/提交${patchHint}。`;
}

/** 复用的接收方一键恢复现场面板（Hub 胶囊与本机快照共用）。 */
export function RestorePanel({
  capsuleId,
  spaceId,
  capsuleNo,
  source,
  tagPrefix,
  title,
  body,
  fromName,
  context,
  targetProject,
  manualProjectId,
  setManualProjectId,
  onBindProject,
  onBeforeDispatch,
  onClose,
}: {
  capsuleId?: string | null;
  spaceId?: string | null;
  capsuleNo: number;
  source: import("../api").TaskSource;
  tagPrefix: "H" | "L";
  title: string;
  body: string;
  fromName: string;
  context: CapsuleContext | null;
  targetProject: ProjectView | null;
  manualProjectId: string;
  setManualProjectId: (id: string) => void;
  onBindProject: () => void;
  onBeforeDispatch?: () => Promise<void>;
  onClose: () => void;
}) {
  const projects = useStore(scopedProjectsOf);
  const baseline = useMemo(() => capsuleBaselineInfo(context), [context]);
  const [restoring, setRestoring] = useState<"direct" | "edit" | null>(null);
  const [restoreStepKey, setRestoreStepKey] = useState<"fetch" | "sync" | "launch" | null>(null);
  const [restoreStep, setRestoreStep] = useState<string | null>(null);
  const [restoreSlow, setRestoreSlow] = useState(false);
  const [restoreFailure, setRestoreFailure] = useState<{ step: string; mode: "direct" | "edit"; raw: string } | null>(null);
  const [restoreAgentId, setRestoreAgentId] = useState<string>(() => localStorage.getItem("dp.lastAgent") ?? "");
  const [restoreAgentGuard, setRestoreAgentGuard] = useState<import("../api").AgentReadinessReport | null>(null);
  const [preflightConflict, setPreflightConflict] = useState<{
    mode: "direct" | "edit";
    preview: import("../api").CapsuleRestorePreview;
  } | null>(null);
  const [reminderText, setReminderText] = useState<string | null>(null);

  const localProjectOptions = projectOptions(projects);
  const targetHasRepo = !!targetProject?.local_path;

  // 切换目标项目时清空上一次冲突预检与报错态
  useEffect(() => {
    setPreflightConflict(null);
    setReminderText(null);
    setRestoreFailure(null);
  }, [targetProject?.id]);

  // 恢复流程超时提示（超过 18 秒明确指出当前卡在哪一步）
  useEffect(() => {
    if (!restoring) {
      setRestoreSlow(false);
      return;
    }
    const timer = window.setTimeout(() => setRestoreSlow(true), 18_000);
    return () => window.clearTimeout(timer);
  }, [restoring, restoreStepKey]);

  const executeRestoreWithPreview = async (
    mode: "direct" | "edit",
    preview: import("../api").CapsuleRestorePreview,
  ) => {
    if (!targetProject) return;
    if (onBeforeDispatch) {
      setRestoreStepKey("sync");
      setRestoreStep("正在同步胶囊接收状态…");
      await onBeforeDispatch().catch(() => {});
    }

    if (mode === "direct") {
      const readiness = await checkLocalAgentReadiness(restoreAgentId || null);
      const chosenAgent = readiness.selected_ready
        ? readiness.selected_agent
        : readiness.recommended_agent;
      if (!chosenAgent) {
        setRestoreAgentGuard(readiness);
        return;
      }
      if (chosenAgent !== restoreAgentId) {
        setRestoreAgentId(chosenAgent);
        localStorage.setItem("dp.lastAgent", chosenAgent);
      }
      setRestoreAgentGuard(null);
      setRestoreStepKey("launch");
      setRestoreStep(targetHasRepo ? "正在创建隔离工作区并启动 Agent…" : "正在创建空工作区并启动分析…");
      const effectiveSource =
        capsuleId && spaceId
          ? { ...source, capsule_id: capsuleId, capsule_no: capsuleNo, space_id: spaceId }
          : source;
      const preferInPlace = targetHasRepo && targetProject.default_workspace_mode === "in_place";
      const d = await api.createTask(
        {
          source: effectiveSource,
          title: `#${tagPrefix}-${capsuleNo} ${title}`,
          project_id: targetProject.id,
          scratch: false,
          in_place: preferInPlace,
          base_ref: targetHasRepo && !preferInPlace ? preview.plan.matched_ref : null,
          engine: chosenAgent,
        },
        preview.prompt,
      );
      await actions.refresh();
      toast(
        preview.plan.deviated
          ? `已按偏离基准恢复 #${tagPrefix}-${capsuleNo}`
          : `已恢复 #${tagPrefix}-${capsuleNo} 并启动任务`,
        preview.plan.note,
        preview.plan.deviated ? "warn" : "success",
        d.task.id,
      );
      onClose();
      actions.go({ kind: "task", id: d.task.id });
    } else {
      toast(
        preview.plan.deviated
          ? `已按偏离基准准备 #${tagPrefix}-${capsuleNo}`
          : `已准备 #${tagPrefix}-${capsuleNo} 恢复现场`,
        preview.plan.note,
        preview.plan.deviated ? "warn" : "info",
      );
      onClose();
      actions.go({
        kind: "new",
        projectId: targetProject.id,
        prompt: preview.prompt,
        baseRef: targetHasRepo ? (preview.plan.matched_ref ?? undefined) : undefined,
        fromCapsule: {
          id: capsuleId ?? undefined,
          spaceId: spaceId ?? undefined,
          source: capsuleId && spaceId ? { ...source, capsule_id: capsuleId, capsule_no: capsuleNo, space_id: spaceId } : source,
          no: capsuleNo,
          title,
          note: preview.plan.note,
        },
      });
    }
  };

  const runPreflight = async (
    mode: "direct" | "edit",
    opts?: { fetch?: boolean; choice?: import("../api").RestoreBaselineChoice },
  ) => {
    if (!targetProject || restoring) return;
    const shouldFetch = opts?.fetch ?? (targetHasRepo && baseline.hasBaseline);
    setRestoring(mode);
    setReminderText(null);
    setRestoreFailure(null);
    setRestoreStepKey("fetch");
    let currentStepLabel = shouldFetch ? "拉取远端并核对代码基准" : "核对本机代码基准";
    setRestoreStep(shouldFetch ? "正在 fetch 远端并核对代码基准…" : "正在核对本机代码基准…");
    try {
      const preview = await api.capsulePrepareRestore({
        project_id: targetProject.id,
        capsule_no: capsuleNo,
        title,
        body,
        from_name: fromName,
        context,
        fetch: shouldFetch,
        baseline_choice: opts?.choice ?? "strict",
      });

      const needsConfirm =
        targetHasRepo &&
        (preview.plan.requires_confirmation ||
          preview.plan.branch_drifted ||
          preview.plan.repo_mismatch ||
          (baseline.hasBaseline && !preview.plan.reachable && !preview.plan.deviated));

      if (needsConfirm) {
        setPreflightConflict({ mode, preview });
        return;
      }

      setPreflightConflict(null);
      currentStepLabel = mode === "direct" ? (targetHasRepo ? "创建隔离工作区并启动 Agent" : "创建空工作区并启动分析") : "准备恢复现场";
      await executeRestoreWithPreview(mode, preview);
    } catch (e) {
      const raw = errText(e);
      setRestoreFailure({ step: currentStepLabel, mode, raw });
      const hint = humanizePilotError(raw, "dispatch");
      toast(`恢复失败（${currentStepLabel}）`, hint.title, "error");
    } finally {
      setRestoring(null);
      setRestoreStepKey(null);
      setRestoreStep(null);
    }
  };

  const handleChoosePullRemote = async () => {
    if (!preflightConflict || !targetProject || restoring) return;
    const { mode } = preflightConflict;
    setRestoring(mode);
    setRestoreFailure(null);
    setRestoreStepKey("fetch");
    let currentStepLabel = "拉取远端分支并重新核对提交";
    setRestoreStep("正在拉取远端分支并重新核对提交…");
    try {
      // 1) 先强制 fetch 看发起方是否刚把精确提交推上来
      const strictRefetch = await api.capsulePrepareRestore({
        project_id: targetProject.id,
        capsule_no: capsuleNo,
        title,
        body,
        from_name: fromName,
        context,
        fetch: true,
        baseline_choice: "strict",
      });
      if (strictRefetch.plan.reachable && !strictRefetch.plan.requires_confirmation) {
        setPreflightConflict(null);
        currentStepLabel = "创建隔离工作区并启动 Agent";
        await executeRestoreWithPreview(mode, strictRefetch);
        return;
      }
      // 2) 若精确提交仍缺失但远端存在对应分支，基于远端分支继续并显式标注基准偏离
      if (strictRefetch.plan.remote_branch_ref && !strictRefetch.plan.repo_mismatch) {
        const remotePreview = await api.capsulePrepareRestore({
          project_id: targetProject.id,
          capsule_no: capsuleNo,
          title,
          body,
          from_name: fromName,
          context,
          fetch: false,
          baseline_choice: "remote_branch",
        });
        setPreflightConflict(null);
        currentStepLabel = "创建隔离工作区并启动 Agent";
        await executeRestoreWithPreview(mode, remotePreview);
        return;
      }
      // 3) 远端也没有该提交/分支：更新状态并明确提示对方未推送，绝不静默错基准
      setPreflightConflict({ mode, preview: strictRefetch });
      toast(
        "远端仍未找到该提交",
        strictRefetch.plan.fetch_error
          ? `拉取远端失败：${strictRefetch.plan.fetch_error}`
          : "发起方可能尚未推送，可改用当前版本继续（标偏离）或提醒对方推送/附 Patch",
        "warn",
      );
    } catch (e) {
      const raw = errText(e);
      setRestoreFailure({ step: currentStepLabel, mode, raw });
      const hint = humanizePilotError(raw, "dispatch");
      toast(`恢复失败（${currentStepLabel}）`, hint.title, "error");
    } finally {
      setRestoring(null);
      setRestoreStepKey(null);
      setRestoreStep(null);
    }
  };

  const handleChooseCurrentHead = async () => {
    if (!preflightConflict) return;
    await runPreflight(preflightConflict.mode, { fetch: false, choice: "current_head" });
  };

  const handleCancelAndNotifySender = () => {
    if (!preflightConflict) return;
    const msg = buildMissingBaselineReminder(
      tagPrefix,
      capsuleNo,
      title,
      preflightConflict.preview.plan,
      !!context?.patch_attachment,
    );
    setReminderText(msg);
    setPreflightConflict(null);
    navigator.clipboard
      ?.writeText(msg)
      .then(() => toast("已取消恢复并复制催推提示", "可直接发给发起方请其推送分支或附带限时 Patch", "info"))
      .catch(() => toast("已取消恢复", "请复制下方提示提醒发起方推送或附带 Patch", "info"));
  };

  return (
    <div className="cap-restore-box">
      <div className="cap-restore-h">
        <Icon name="spark" size={15} />
        <b>{targetHasRepo ? "恢复任务" : "继续分析"}</b>
      </div>
      {targetProject ? (
        <>
          <p className="muted small cap-restore-desc">
            {targetHasRepo ? (
              <>
                将在本机项目 <b>{targetProject.name}</b> 创建隔离工作区
                {baseline.hasBaseline ? (
                  <>
                    （目标基准 <code>{baseline.branch ?? "提交"}{baseline.commit ? ` @ ${baseline.commit.slice(0, 8)}` : ""}</code>，启动前自动核对，绝不静默错基准）
                  </>
                ) : (
                  "（胶囊未指定提交，将基于当前版本）"
                )}
                ，不影响当前目录。
              </>
            ) : (
              <>
                将参考 <b>{targetProject.name}</b> 的共享资料继续分析，修改代码前需绑定本地目录。
              </>
            )}
          </p>
          <div className="row-flex" style={{ gap: 8, marginBottom: 8, alignItems: "center" }}>
            <span className="muted small">执行 Agent：</span>
            <AgentPicker
              value={restoreAgentId}
              onChange={(id) => {
                setRestoreAgentId(id);
                setRestoreAgentGuard(null);
                if (id) localStorage.setItem("dp.lastAgent", id);
              }}
            />
          </div>
          {restoreAgentGuard && (
            <div style={{ marginBottom: 8 }}>
              <AgentReadyGuardBanner
                report={restoreAgentGuard}
                compact
                onSelectAgent={(id) => {
                  setRestoreAgentId(id);
                  setRestoreAgentGuard(null);
                  localStorage.setItem("dp.lastAgent", id);
                }}
                onDismiss={() => setRestoreAgentGuard(null)}
              />
            </div>
          )}
          {restoreStep && (
            <div className={"banner " + (restoreSlow ? "warn" : "info") + " small"} role="status" style={{ flexDirection: "column", alignItems: "stretch", gap: 6, marginBottom: 8 }}>
              <div className="row-flex" style={{ gap: 6 }}>
                <span className="spin" />
                <span className="banner-t"><b>{restoreStep}</b></span>
              </div>
              <div className="row-flex small muted" style={{ gap: 6, flexWrap: "wrap" }}>
                {(["fetch", "sync", "launch"] as const).map((k, idx) => {
                  const labels = { fetch: "1. fetch 核对基准", sync: "2. 同步胶囊状态", launch: "3. 创建工作区并启动 Agent" };
                  const order = { fetch: 0, sync: 1, launch: 2 };
                  const cur = restoreStepKey ? order[restoreStepKey] : 0;
                  const done = idx < cur;
                  const active = idx === cur;
                  return (
                    <span key={k} className={"pill" + (active ? " team-st-ok" : "")}>
                      {done ? "✓ " : active ? "● " : ""}
                      {labels[k]}
                    </span>
                  );
                })}
              </div>
              {restoreSlow && (
                <div className="small">
                  当前步骤耗时较长（超过 18 秒），可能正在等待远端 Git 拉取或 Agent 启动，请勿重复点击。
                </div>
              )}
            </div>
          )}
          {restoreFailure && (
            <div style={{ marginBottom: 8 }}>
              <div className="small muted" style={{ marginBottom: 4 }}>
                失败步骤：<b>{restoreFailure.step}</b>
              </div>
              <HumanErrorCard
                hint={humanizePilotError(restoreFailure.raw, "dispatch")}
                stage="dispatch"
                compact
                onAction={(kind) => {
                  if (kind === "open_agents") actions.go({ kind: "settings", pane: "engine" });
                  else if (kind === "recheck") {
                    setRestoreFailure(null);
                  }
                }}
                onDismiss={() => setRestoreFailure(null)}
              />
              <div className="row-flex" style={{ marginTop: 6 }}>
                <button
                  type="button"
                  className="btn small primary"
                  disabled={restoring !== null}
                  onClick={() => runPreflight(restoreFailure.mode)}
                >
                  重试恢复
                </button>
              </div>
            </div>
          )}
          {preflightConflict && (
            <div className="banner warn" role="alert" style={{ flexDirection: "column", alignItems: "stretch", gap: 8, marginBottom: 8 }}>
              <div className="row-flex" style={{ gap: 6 }}>
                <Icon name="alert" size={15} />
                <b>
                  {preflightConflict.preview.plan.repo_mismatch
                    ? "仓库地址不一致，已阻止恢复"
                    : preflightConflict.preview.plan.branch_drifted
                      ? "胶囊提交不可达（分支已漂移），请选择恢复基准"
                      : "本机与远端缺失胶囊目标提交，请选择处理方式"}
                </b>
                {preflightConflict.preview.plan.target_pushed === false && (
                  <span className="pill team-st-warn">发起方标注：仅本机未推送</span>
                )}
                {context?.patch_attachment && (
                  <span className="pill">已附带限时 Patch</span>
                )}
              </div>
              <div className="small">
                <div>
                  胶囊定位：
                  <code>
                    {preflightConflict.preview.plan.target_branch ?? "未知分支"}
                    {preflightConflict.preview.plan.target_commit ? ` @ ${preflightConflict.preview.plan.target_commit.slice(0, 8)}` : ""}
                  </code>
                </div>
                <div>
                  本机当前：
                  <code>
                    {preflightConflict.preview.plan.current_branch ?? "detached HEAD"}
                    {preflightConflict.preview.plan.local_head ? ` @ ${preflightConflict.preview.plan.local_head.slice(0, 8)}` : ""}
                  </code>
                  {preflightConflict.preview.plan.remote_branch_ref && (
                    <>
                      {" · "}远端分支 <code>{preflightConflict.preview.plan.remote_branch_ref}</code>
                      {preflightConflict.preview.plan.remote_branch_commit && (
                        <> @ <code>{preflightConflict.preview.plan.remote_branch_commit.slice(0, 8)}</code></>
                      )}
                    </>
                  )}
                </div>
                {preflightConflict.preview.plan.fetch_error && (
                  <div className="muted" style={{ marginTop: 2 }}>
                    远端拉取报错：{preflightConflict.preview.plan.fetch_error}
                  </div>
                )}
                <div className="muted" style={{ marginTop: 2 }}>{preflightConflict.preview.plan.note}</div>
              </div>
              <div className="row-flex" style={{ flexWrap: "wrap", gap: 6 }}>
                {!preflightConflict.preview.plan.repo_mismatch && (
                  <>
                    <button
                      type="button"
                      className="btn primary small"
                      disabled={restoring !== null}
                      onClick={handleChoosePullRemote}
                    >
                      <Icon name="refresh" size={13} />
                      {preflightConflict.preview.plan.remote_branch_ref
                        ? `拉取远端 ${preflightConflict.preview.plan.remote_branch_ref} 继续`
                        : "拉取远端并重试"}
                    </button>
                    <button
                      type="button"
                      className="btn small"
                      disabled={restoring !== null}
                      onClick={handleChooseCurrentHead}
                    >
                      改用当前版本继续（标偏离）
                    </button>
                  </>
                )}
                <button
                  type="button"
                  className="btn small"
                  disabled={restoring !== null}
                  onClick={handleCancelAndNotifySender}
                >
                  取消并提示发起方推送/附 Patch
                </button>
              </div>
            </div>
          )}
          {reminderText && (
            <div className="banner info small" style={{ flexDirection: "column", alignItems: "stretch", gap: 6, marginBottom: 8 }}>
              <div className="row-flex">
                <Icon name="relay" size={14} />
                <b>已取消恢复 · 建议发给发起方的提醒</b>
                <div className="spacer" />
                <button
                  type="button"
                  className="btn small"
                  onClick={() => navigator.clipboard?.writeText(reminderText).then(() => toast("已复制提醒文案", undefined, "success")).catch(toastError)}
                >
                  <Icon name="copy" size={12} />复制
                </button>
                <button type="button" className="link small" onClick={() => setReminderText(null)}>关闭</button>
              </div>
              <div className="small muted">{reminderText}</div>
            </div>
          )}
          <div className="row-flex">
            <button className="btn primary small" disabled={restoring !== null} onClick={() => runPreflight("direct")}>
              {restoring === "direct" ? <span className="spin" /> : <Icon name="relay" size={14} />}
              {targetHasRepo ? "恢复并启动任务" : "开始分析"}
            </button>
            <button className="btn small" disabled={restoring !== null} onClick={() => runPreflight("edit")}>
              {restoring === "edit" ? <span className="spin" /> : <Icon name="compose" size={14} />}
              编辑后再启动…
            </button>
            {localProjectOptions.length > 1 && (
              <div className="cap-proj-pick">
                <Select label="切换目标项目" value={targetProject.id} onChange={setManualProjectId} options={localProjectOptions} />
              </div>
            )}
          </div>
        </>
      ) : (
        <div className="row-flex">
          <span className="muted small">暂未匹配到目标项目：</span>
          {localProjectOptions.length > 0 && (
            <Select label="选择项目" value={manualProjectId} onChange={setManualProjectId} placeholder="选择已有项目…" options={localProjectOptions} />
          )}
          <button className="btn small" onClick={onBindProject}><Icon name="folder" size={14} />绑定本地目录…</button>
        </div>
      )}
    </div>
  );
}

function LocalCapsuleView({
  capsule: c,
  connected,
  onClose,
  onDelete,
  onSendToTeam,
}: {
  capsule: LocalCapsule;
  connected: boolean;
  onClose: () => void;
  onDelete: () => void;
  onSendToTeam: () => void;
}) {
  const projects = useStore(scopedProjectsOf);
  const [manualProjectId, setManualProjectId] = useState("");
  const remote = c.context?.project?.remote_url ?? c.project_remote ?? null;
  const matchedProject = useMemo(() => matchLocalProject(projects, remote, c.context?.project?.name), [projects, remote, c.context?.project?.name]);
  const targetProject = manualProjectId ? (projects.find((p) => p.id === manualProjectId) ?? matchedProject) : matchedProject;

  const bindLocalProject = async () => {
    const pid = await addProjectFlow();
    if (pid) setManualProjectId(pid);
  };

  return (
    <div className="page">
      <Toolbar title={<span className="cap-back"><button className="btn ghost" onClick={onClose}><Icon name="chevron" size={12} className="flip" />返回列表</button>{cardTitle(c)}</span>}>
        <CategoryPill capsule={c} />
        <div className="spacer" data-tauri-drag-region />
        <button
          className="btn"
          onClick={() => {
            const md = formatCapsuleMarkdown(`#L-${c.no}`, c.title, c.body, c.context);
            navigator.clipboard.writeText(md).then(() => toast("已复制 Markdown", "可直接发给同事", "success")).catch(toastError);
          }}
        >
          <Icon name="copy" size={13} />复制 Markdown
        </button>
        {connected && (
          <button className="btn" onClick={onSendToTeam}>
            <Icon name="relay" size={13} />发给同事…
          </button>
        )}
        <button
          className="btn danger"
          onClick={async () => {
            if (await confirmDialog("删除本机快照", <p>确认删除 #L-{c.no}「{c.title}」？</p>, { danger: true, okText: "删除" })) onDelete();
          }}
        >
          <Icon name="trash" size={13} />删除
        </button>
      </Toolbar>
      <div className="page-body cap-page cap-detail">
      <p className="muted small">#L-{c.no} · 保存于 {new Date(c.created_at).toLocaleString()}</p>
      {c.body.trim() && (
        <div className="cap-note-box">
          <div className="cap-block-l">交接说明</div>
          <pre className="capsule-body">{c.body}</pre>
        </div>
      )}

      <CapsuleContextCard
        context={c.context}
        projectRemote={c.project_remote}
        localProject={targetProject}
        onBindProject={bindLocalProject}
      />

      <RestorePanel
        capsuleNo={c.no}
        source={{ kind: "snapshot" }}
        tagPrefix="L"
        title={c.title}
        body={c.body}
        fromName="本机快照"
        context={c.context}
        targetProject={targetProject}
        manualProjectId={manualProjectId}
        setManualProjectId={setManualProjectId}
        onBindProject={bindLocalProject}
        onClose={onClose}
      />
      </div>
    </div>
  );
}

export function HubCapsuleView({ id: openId, spaceId, me, onClose }: { id: string; spaceId: string | null; me: any; onClose: () => void }) {
  // 需求与子任务之间可直接跳转，不必关掉弹窗重开
  const [id, setId] = useState(openId);
  const [data, setData] = useState<{ capsule: CapsuleItem; events: any[] } | null>(null);
  const [reply, setReply] = useState("");
  const [claiming, setClaiming] = useState(false);
  const [agentNeedPrompt, setAgentNeedPrompt] = useState<{
    title: string;
    reason: string;
    installedUnready: string[];
    onClaimOnly?: () => void;
  } | null>(null);
  const [releasing, setReleasing] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [retryingWb, setRetryingWb] = useState(false);
  const [syncingAssignee, setSyncingAssignee] = useState<"adopt_feishu" | "push_hub" | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [distilling, setDistilling] = useState(false);
  const [manualProjectId, setManualProjectId] = useState<string>("");
  const [streamMode, setStreamMode] = useState<string>("sse");
  const projects = useStore(scopedProjectsOf);
  const reqSeqRef = useRef(0);
  const aliveRef = useRef(true);
  const loadedOnceRef = useRef(false);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;

  const openOther = (next: string) => { setData(null); setReply(""); setManualProjectId(""); setId(next); };
  const load = useCallback(async (opts?: { silent?: boolean }) => {
    const seq = ++reqSeqRef.current;
    try {
      const res = await api.hub("GET", `/api/capsules/${id}`, undefined, spaceId);
      if (!aliveRef.current || seq !== reqSeqRef.current) return;
      loadedOnceRef.current = true;
      setData(res);
    } catch (e) {
      if (!aliveRef.current || seq !== reqSeqRef.current) return;
      if (opts?.silent) {
        const msg = errText(e);
        if (
          loadedOnceRef.current &&
          (msg.includes("403") || msg.includes("404") || msg.includes("无权查看") || msg.includes("不存在"))
        ) {
          toast("胶囊状态已更新", "该胶囊已由他人认领或已被删除", "info");
          onCloseRef.current();
        }
        return;
      }
      toastError(e);
    }
  }, [id, spaceId]);

  useEffect(() => {
    aliveRef.current = true;
    loadedOnceRef.current = false;
    void load();
    if (!spaceId) {
      return () => {
        aliveRef.current = false;
      };
    }
    if (typeof api.hubStreamStatus === "function") {
      api
        .hubStreamStatus()
        .then((list) => {
          if (!aliveRef.current || !Array.isArray(list)) return;
          const st = list.find((item) => item.space_id === spaceId);
          if (st?.mode) setStreamMode(st.mode);
        })
        .catch(() => {});
    }
    const un = onHubEvent((ev) => {
      if (ev.space_id !== spaceId) return;
      if (ev.kind === "stream_status") {
        setStreamMode(ev.mode);
        if (ev.mode === "sse" || ev.mode === "polling") {
          void load({ silent: true });
        }
        return;
      }
      if (
        (ev.kind === "event" &&
          (ev.event.ref_id === id ||
            ev.event.kind === "capsule_status" ||
            ev.event.kind === "feishu_approval_decision")) ||
        (ev.kind === "signal" && ev.topic === "capsules.updated")
      ) {
        void load({ silent: true });
      }
    });
    const onFocus = () => {
      void load({ silent: true });
    };
    const onVisibility = () => {
      if (!document.hidden) void load({ silent: true });
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisibility);
    return () => {
      aliveRef.current = false;
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisibility);
      un.then((f) => f());
    };
  }, [id, spaceId, load]);

  // 当实时 SSE 降级为轮询或重连中时，在详情弹窗开启期间启用轻量定时补刷，恢复 SSE 后自动停用
  useEffect(() => {
    if (!spaceId || streamMode === "sse") return;
    const timer = setInterval(() => {
      void load({ silent: true });
    }, 4000);
    return () => clearInterval(timer);
  }, [spaceId, streamMode, load]);

  const c = data?.capsule ?? null;
  const remote = c?.context?.project?.remote_url ?? c?.project_remote ?? null;
  const matchedProject = useMemo(() => {
    if (!c) return null;
    if (c.project_id) {
      const byHubLocal = projects.find((p) => p.local_path && p.hub_project_id === c.project_id);
      if (byHubLocal) return byHubLocal;
      const byHubAny = projects.find((p) => p.hub_project_id === c.project_id);
      if (byHubAny) return byHubAny;
    }
    return matchLocalProject(projects, remote, c.context?.project?.name ?? c.project_name);
  }, [projects, c, remote]);
  const targetProject = manualProjectId ? (projects.find((p) => p.id === manualProjectId) ?? matchedProject) : matchedProject;

  if (!data || !c) return null;
  const isPool = c.status === "pool" && !c.to_user;
  const isReceiver = c.to_user === me?.id;
  const canRestore = isReceiver && ["open", "accepted"].includes(c.status);
  const srcDisp = resolveCapsuleSourceDisplay(c);
  const meta = c.source_meta;

  const setStatus = async (status: string) => {
    let note: string | undefined;
    if (status === "done" && c.source_kind && c.source_kind !== "manual") {
      const input = await promptDialog("完成说明（可选，开启回写后同步到飞书）", "");
      if (input === null) return;
      if (input.trim()) note = input.trim();
    }
    try {
      const res = await api.hub("POST", `/api/capsules/${id}/status`, { status, note }, spaceId);
      const wb = res?.writeback;
      if (wb?.attempted) {
        toast(
          wb.ok ? "已完成并回写飞书" : "已完成（飞书回写失败）",
          wb.ok ? "飞书多维表状态已更新为「待验收」" : wb.error,
          wb.ok ? "success" : "warn",
        );
      }
      load();
    } catch (e) {
      toastError(e);
    }
  };

  const retryWriteback = async () => {
    setRetryingWb(true);
    try {
      await api.hub("POST", `/api/capsules/${id}/writeback/retry`, {}, spaceId);
      toast("已重新提交回写", "稍后会更新结果", "info");
      await new Promise((r) => setTimeout(r, 2500));
      await load();
    } catch (e) {
      toastError(e, "重试失败");
    } finally {
      setRetryingWb(false);
    }
  };

  const syncAssignee = async (direction: "adopt_feishu" | "push_hub") => {
    if (!spaceId || syncingAssignee) return;
    setSyncingAssignee(direction);
    try {
      const res = await api.hub("POST", `/api/capsules/${id}/sync-assignee`, { direction }, spaceId);
      toast(
        direction === "adopt_feishu" ? "已按飞书原表同步负责人" : "已将桌面负责人回写到飞书原表",
        res?.assignee_name ? `当前负责人：${res.assignee_name}` : undefined,
        "success",
      );
      await load();
    } catch (e) {
      toastError(e, "同步负责人失败");
    } finally {
      setSyncingAssignee(null);
    }
  };

  const claimHere = async (andDispatch: boolean) => {
    if (!spaceId || claiming) return;
    if (andDispatch) {
      const readiness = await checkLocalAgentReadiness(null);
      if (readiness.ready_agents.length === 0) {
        setAgentNeedPrompt({
          title: `认领 #H-${c.no}「${c.title}」并开工需先绑定 Agent`,
          reason: readiness.summary,
          installedUnready: readiness.installed_unready.map((a) => a.name),
          onClaimOnly: () => void claimHere(false),
        });
        return;
      }
      if (readiness.recommended_agent && !localStorage.getItem("dp.lastAgent")) {
        localStorage.setItem("dp.lastAgent", readiness.recommended_agent);
      }
    }
    setClaiming(true);
    try {
      const res = await api.hub("POST", `/api/capsules/${id}/claim`, {}, spaceId);
      const wb = res?.writeback;
      const unboundAssignee = wb?.attempted && wb?.ok && wb?.assignee_skipped === "unbound";
      // 领取时后台预拉该胶囊加密附件到本地缓存（校验 SHA-256），不阻塞跳转
      const capAtts = (res?.capsule?.context?.attachments ?? c.context?.attachments ?? []) as import("../api").CapsuleAttachmentRef[];
      if (capAtts.length > 0) {
        void Promise.allSettled(capAtts.map((a) => downloadAndCacheCapsuleAttachment(id, a, spaceId)));
      }
      toast(
        `已认领 #H-${c.no}`,
        unboundAssignee
          ? "发一句口令绑定飞书，负责人会自动补上"
          : wb?.attempted && wb?.ok
            ? "已回写飞书负责人与状态"
            : c.title,
        unboundAssignee ? "warn" : "success",
      );
      if (andDispatch) {
        onClose();
        actions.go({
          kind: "new",
          projectId: targetProject?.id,
          prompt: buildClaimDispatchPrompt(c),
          fromCapsule: {
            id: c.id,
            spaceId,
            source: { ...capsuleSource(res?.capsule ?? c), capsule_id: c.id, capsule_no: c.no, space_id: spaceId },
            no: c.no,
            title: c.title,
            note: "来自项目待认领池",
          },
        });
      } else {
        load();
      }
    } catch (e) {
      toastError(e, "认领失败");
      load();
    } finally {
      setClaiming(false);
    }
  };

  const releaseHere = async () => {
    if (!spaceId || releasing) return;
    const ok = await confirmDialog(
      "释放回待认领池",
      <p>确认将 <b>#H-{c.no}「{c.title}」</b> 释放回项目待认领池？关联的未完分析任务将中止，飞书群卡片与多维表负责人将同步清空。</p>,
      { okText: "确认释放" },
    );
    if (!ok) return;
    setReleasing(true);
    try {
      await api.hub("POST", `/api/capsules/${id}/release`, {}, spaceId);
      toast(`已释放 #H-${c.no} 回待认领池`, c.title, "info");
      load();
    } catch (e) {
      toastError(e, "释放失败");
      load();
    } finally {
      setReleasing(false);
    }
  };

  const cancelHere = async () => {
    if (!spaceId || cancelling) return;
    const ok = await confirmDialog(
      ...cancelCopy(c),
      { danger: true, okText: c.is_parent ? "取消整单" : "确认取消/停止" },
    );
    if (!ok) return;
    setCancelling(true);
    try {
      await api.hub("POST", `/api/capsules/${id}/cancel`, {}, spaceId);
      toast(`已取消/停止 #H-${c.no}`, c.title, "info");
      load();
    } catch (e) {
      toastError(e, "取消/停止失败");
      load();
    } finally {
      setCancelling(false);
    }
  };

  const deleteHere = async () => {
    if (!spaceId || deleting) return;
    const ok = await confirmDialog(
      "删除待认领任务",
      <p>确认删除待认领任务 <b>#H-{c.no}「{c.title}」</b>？此操作不可撤销。</p>,
      { danger: true, okText: "确认删除" },
    );
    if (!ok) return;
    setDeleting(true);
    try {
      await api.hub("DELETE", `/api/capsules/${id}`, undefined, spaceId);
      toast(`已删除 #H-${c.no}`, c.title, "success");
      onClose();
    } catch (e) {
      toastError(e, "删除失败");
      load();
    } finally {
      setDeleting(false);
    }
  };

  const distillToKb = async () => {
    if (!spaceId || distilling) return;
    const summary = await promptDialog("保存到项目知识库（可补充原因和解决方法）", "");
    if (summary === null) return;
    setDistilling(true);
    try {
      const res = await api.hub(
        "POST",
        `/api/capsules/${id}/distill`,
        { category: "pitfall", summary: summary.trim() || undefined },
        spaceId,
      );
      await api.hubKbPull(spaceId, c.project_id ?? null).catch(() => {});
      toast("已保存到项目知识库", res?.entry?.path ?? `@capsules/H-${c.no}.md`, "success");
      load();
    } catch (e) {
      toastError(e, "沉淀知识词条失败");
    } finally {
      setDistilling(false);
    }
  };

  const rename = async () => {
    const title = (await promptDialog("修改子任务标题", c.title))?.trim();
    if (!title || title === c.title) return;
    try {
      await api.hub("PATCH", `/api/capsules/${id}/title`, { title }, spaceId);
      load();
    } catch (e) {
      toastError(e, "修改标题失败");
    }
  };

  const bindLocalProject = async () => {
    const pid = await addProjectFlow();
    if (pid) setManualProjectId(pid);
  };

  return (
    <Dialog title={`#H-${c.no} ${c.title}`} onClose={onClose} wide>
      <div className="cap-detail-meta">
        <span>
          <b>{c.source_kind?.startsWith("feishu") || meta?.reporter_unbound ? formatCapsuleReporter(c) : c.from_name}</b>
          {" → "}
          <b>{c.is_parent ? `${c.subtasks?.length ?? 0} 人协作` : c.to_name ?? c.reserved_for ?? "待认领池"}</b>
          {c.to_feishu_name && c.to_name && c.to_feishu_name !== c.to_name && (
            <span
              className="muted small"
              style={{ marginLeft: 4 }}
              title={`该成员绑定的飞书账号昵称为「${c.to_feishu_name}」，飞书多维表人员列会显示该飞书账号名`}
            >
              （飞书账号：{c.to_feishu_name}）
            </span>
          )}
        </span>
        {meta?.chat_name && <span className="pill">群「{meta.chat_name}」</span>}
        <CategoryPill capsule={c} />
        {c.project_name && <span className="pill">{c.project_name}</span>}
        <SourceBadge kind={srcDisp.kind} label={srcDisp.label} size={13} />
        {meta?.priority && <span className="pill">{meta.priority}</span>}
        {shouldShowFeishuStatusPill(c, meta?.feishu_status) && (
          <span className="pill">{meta!.feishu_status}</span>
        )}
        <span className={"cap-st " + capsuleDisplayStatus(c)}>{STATUS_LABEL[capsuleDisplayStatus(c)] ?? c.status}</span>
        <span className="muted small">{new Date(c.created_at).toLocaleString()}</span>
        <div className="spacer" />
        {c.source_url && (
          <button className="btn small" onClick={() => openUrl(c.source_url!).catch(toastError)}>
            打开飞书原文
          </button>
        )}
        <button
          className="btn small"
          onClick={() => {
            const md = formatCapsuleMarkdown(`#H-${c.no}`, c.title, c.body, c.context ?? null);
            navigator.clipboard.writeText(md).then(() => toast("已复制 Markdown", undefined, "success")).catch(toastError);
          }}
        >
          <Icon name="copy" size={13} />复制 Markdown
        </button>
      </div>

      <CollabHeader capsule={c} onOpen={openOther} />

      {!c.parent && meta?.assignee_unbound && meta.assignee_name && !meta.assignee_mismatch && (
        <div className="banner warn">
          <Icon name="alert" />
          原负责人「{meta.assignee_name}」未绑定飞书或不在本项目中，认领前请先确认分工。
        </div>
      )}

      {(meta?.assignee_mismatch || meta?.assignee_sync_pending) && !["done", "cancelled"].includes(c.status) && (
        <div className="banner warn">
          <Icon name="alert" />
          <span>
            {meta.assignee_sync_pending && !meta.feishu_assignee_name
              ? `认领时尚未绑定团队飞书账号，飞书原表负责人未回写（当前桌面负责人：${c.to_name ?? "未指派"}）。绑定飞书后可一键回写。`
              : `桌面负责人「${c.to_name ?? "未指派"}」与飞书原表负责人「${meta.feishu_assignee_name || "空"}」不一致。`}
          </span>
          <div className="spacer" />
          {meta.feishu_assignee_name && (
            <button
              className="btn small"
              disabled={syncingAssignee !== null}
              onClick={() => syncAssignee("adopt_feishu")}
            >
              {syncingAssignee === "adopt_feishu" ? "同步中…" : `按飞书同步（${meta.feishu_assignee_name}）`}
            </button>
          )}
          {c.to_user && (
            <button
              className="btn small"
              disabled={syncingAssignee !== null}
              onClick={() => syncAssignee("push_hub")}
            >
              {syncingAssignee === "push_hub" ? "回写中…" : `回写「${c.to_name ?? "当前负责人"}」到飞书`}
            </button>
          )}
        </div>
      )}

      {!meta?.assignee_mismatch &&
        !meta?.assignee_sync_pending &&
        !["done", "cancelled"].includes(c.status) &&
        (() => {
          const shown =
            meta?.feishu_account_name ||
            meta?.feishu_raw_assignee_name ||
            (c.to_feishu_name && c.to_name && c.to_feishu_name !== c.to_name ? c.to_feishu_name : undefined);
          if (!shown || !c.to_name || shown.toLowerCase() === c.to_name.toLowerCase()) return null;
          if (!meta?.feishu_account_mismatch && !(c.to_feishu_name && c.to_feishu_name !== c.to_name)) return null;
          const tailNote = c.to_feishu_open_id_tail ? `（尾号 …${c.to_feishu_open_id_tail}）` : "";
          const fieldNote = meta?.assignee_field ? `「${meta.assignee_field}」列` : "负责人列";
          return (
            <div className="banner warn">
              <Icon name="alert" />
              <span>
                飞书多维表{fieldNote}当前实际显示为「<b>{shown}</b>」：桌面负责人「<b>{c.to_name}</b>」绑定的飞书账号{tailNote}实名为「<b>{shown}</b>」
                {meta?.feishu_account_collision_user
                  ? `，且与团队成员「${meta.feishu_account_collision_user}」同名，疑似绑错飞书账号！`
                  : "。"}
                多维表人员列由绑定的飞书账号决定，单纯重新回写仍会显示「{shown}」；如绑错请前往「团队 → 飞书」解绑后由本人重新绑定。
              </span>
            </div>
          );
        })()}

      {meta?.feishu_name_missing &&
        !meta.feishu_account_mismatch &&
        !meta.assignee_mismatch &&
        !meta.assignee_sync_pending &&
        c.source_kind === "feishu_record" &&
        c.to_name &&
        !["done", "cancelled"].includes(c.status) && (
          <div className="banner">
            <Icon name="info" />
            <span>
              飞书没有返回「<b>{c.to_name}</b>」所绑账号{c.to_feishu_open_id_tail ? `（尾号 …${c.to_feishu_open_id_tail}）` : ""}的昵称，原表
              {meta.assignee_field ? `「${meta.assignee_field}」列` : "负责人列"}可能显示为「飞书个人用户」。这不代表绑错账号，重新回写也不会改变；想在表里看到姓名，可在项目飞书源里把负责人改映射到文本列。
            </span>
          </div>
        )}

      {meta?.last_writeback?.ok === false && meta.last_writeback.state && (
        <div className="banner warn">
          <Icon name="alert" />
          <span>
            {meta.last_writeback.state === "blocked"
              ? "飞书回写未成功，需要处理后重试："
              : "飞书回写未完成，正在自动重试："}
            {meta.last_writeback.error ?? "未知原因"}
          </span>
          <div className="spacer" />
          <button className="btn small" disabled={retryingWb} onClick={retryWriteback}>{retryingWb ? "正在重试…" : "立即重试"}</button>
        </div>
      )}

      {c.body.trim() && (
        <div className="cap-note-box">
          <div className="cap-block-l">{srcDisp.isFeishu ? "飞书源头详情" : "交接说明"}</div>
          <pre className="capsule-body">{c.body}</pre>
        </div>
      )}

      <CapsuleContextCard
        context={c.context}
        category={capsuleCategoryOf(c)}
        showEmptyHandover
        projectRemote={c.project_remote}
        localProject={targetProject}
        onBindProject={canRestore ? bindLocalProject : undefined}
        capsuleId={c.id}
        spaceId={spaceId}
        canRevokePatch={c.from_user === me?.id || me?.role === "admin"}
        onPatchChanged={load}
      />

      {canRestore && (
        <RestorePanel
          capsuleId={c.id}
          spaceId={spaceId}
          capsuleNo={c.no}
          source={capsuleSource(c)}
          tagPrefix="H"
          title={c.title}
          body={c.body}
          fromName={c.from_name}
          context={c.context ?? null}
          targetProject={targetProject}
          manualProjectId={manualProjectId}
          setManualProjectId={setManualProjectId}
          onBindProject={bindLocalProject}
          onBeforeDispatch={c.status === "open" ? async () => { await api.hub("POST", `/api/capsules/${id}/status`, { status: "accepted" }, spaceId); } : undefined}
          onClose={onClose}
        />
      )}

      <div className="row-flex cap-status-bar">
        {agentNeedPrompt && (
          <AgentSetupRequiredModal
            title={agentNeedPrompt.title}
            reason={agentNeedPrompt.reason}
            installedUnready={agentNeedPrompt.installedUnready}
            secondaryLabel={agentNeedPrompt.onClaimOnly ? "仅认领，暂不开工" : undefined}
            onSecondary={agentNeedPrompt.onClaimOnly}
            onClose={() => setAgentNeedPrompt(null)}
          />
        )}
        {isPool && (
          <>
            {c.can_claim !== false && (
              <>
                <button className="btn small" disabled={claiming || deleting} onClick={() => claimHere(false)}>
                  {claiming ? "认领中…" : "认领此事项"}
                </button>
                <button className="btn primary small" disabled={claiming || deleting} onClick={() => claimHere(true)}>
                  认领并让 Agent 开工
                </button>
              </>
            )}
            {canDeletePoolCapsule(c, me) && (
              <button className="btn small danger" disabled={deleting || claiming} onClick={deleteHere}>
                <Icon name="trash" size={13} />{deleting ? "删除中…" : "删除"}
              </button>
            )}
          </>
        )}
        {isReceiver && c.status === "open" && (
          <>
            <button className="btn small" onClick={() => setStatus("accepted")}>仅标记接收</button>
            {!c.parent && <button className="btn small" onClick={() => setStatus("declined")}>退回</button>}
          </>
        )}
        {isReceiver && c.status === "accepted" && <button className="btn primary small" onClick={() => setStatus("done")}>标记完成</button>}
        {c.can_rename && <button className="btn small" onClick={rename}>修改标题</button>}
        {c.project_id && (c.can_release ?? (["open", "accepted"].includes(c.status) && (isReceiver || me?.role === "admin"))) && (
          <button className="btn small" disabled={releasing || cancelling} onClick={releaseHere}>
            {releasing ? "释放中…" : "释放回待认领池"}
          </button>
        )}
        {canCancelClaimedCapsule(c, me) && (
          <button
            className="btn small danger"
            disabled={cancelling || releasing || capsuleDisplayStatus(c) === "stopping"}
            onClick={cancelHere}
          >
            <Icon name="stop" size={12} />
            {capsuleDisplayStatus(c) === "stopping" ? "终止中…" : cancelling ? "取消中…" : c.is_parent ? "取消整单" : c.parent ? "取消子任务" : "取消 / 停止"}
          </button>
        )}
        {!c.is_parent && c.project_id && ["accepted", "done"].includes(c.status) && (
          <button className="btn small" disabled={distilling} onClick={distillToKb}>
            <Icon name="book" size={13} />{distilling ? "沉淀中…" : "沉淀为知识词条"}
          </button>
        )}
        {(c.can_reopen ?? (c.from_user === me?.id && ["done", "declined", "cancelled"].includes(c.status))) && <button className="btn small" onClick={() => setStatus("open")}>重新打开</button>}
      </div>

      <div className="cap-events">
        {(data.events ?? []).map((e: any) => (
          <div key={e.id} className="cap-ev">
            <b>{e.user_name}</b> <span className="muted small">{e.subtask_no ? `#H-${e.subtask_no} · ` : ""}{timeAgo(e.created_at)}</span>
            <div>{e.kind === "status" ? `将状态改为「${STATUS_LABEL[e.body] ?? e.body}」` : e.body}</div>
          </div>
        ))}
      </div>
      <div className="row-flex">
        <input className="input block" placeholder="回复，Enter 发送" value={reply} onChange={(e) => setReply(e.target.value)} onKeyDown={async (e) => {
          if (e.key === "Enter" && reply.trim()) {
            try { await api.hub("POST", `/api/capsules/${id}/comments`, { body: reply }, spaceId); setReply(""); load(); } catch (err) { toastError(err); }
          }
        }} />
      </div>
    </Dialog>
  );
}
