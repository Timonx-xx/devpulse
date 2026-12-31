import { EmptyState, Loading, SkeletonList } from "../components/Status";
import { Menu } from "../components/Menu";
import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { api, errText, onHubEvent, onKbProgress, onKbUpdated, timeAgo, type DocsState, type HubProjectEnv, type HubProjectEnvsResponse, type KbCategory, type KbEntry, type KbHit, type KbPolicy, type KbRoot } from "../api";
import { actions, activeTeamOf, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { applyFreshnessUpdates, getCachedKbSnapshot, kbCacheKey, patchCachedKbFreshness, setCachedKbSnapshot } from "../kbCache";
import { Dialog } from "../components/Dialog";
import { FilterTabs } from "../components/FilterTabs";
import { Icon, type IconName } from "../components/Icon";
import { SourceBadge, resolveKbSourceDisplay } from "../components/SourceBadge";
import { KbHealthPanel } from "../components/KbHealthPanel";
import { KbQaPanel } from "../components/KbQaPanel";
import { MethodTag } from "../components/MethodTag";
import { Markdown } from "../components/Markdown";
import { confirmDialog } from "../components/Modals";
import { ProjectHistoryPanel } from "../components/ProjectHistoryPanel";
import { RequirementSplitPanel } from "../components/RequirementSplitPanel";
import { Select } from "../components/Select";
import { Splitter, usePaneWidth } from "../components/Splitter";
import { useNarrow, Overflow, Toolbar, ViewTabs } from "../components/Toolbar";
import { projectOptions, validProjectId } from "../projects";
import { ATTR_LABEL, CAT_LABEL } from "../kbLabels";
import { layout } from "../layout";

/** 键序即页签、分组与表单中的展示顺序，常用在前。 */
export const CATS: Record<KbCategory, { label: string; icon: IconName; hint: string }> = {
  rule: { label: CAT_LABEL.rule, icon: "shield", hint: "AGENT_RULES 规范入口，派活必读" },
  sop: { label: CAT_LABEL.sop, icon: "checkCircle", hint: "标准步骤与交付流程，派活必读" },
  contract: { label: CAT_LABEL.contract, icon: "swap", hint: "接口、数据与兼容约定" },
  guide: { label: CAT_LABEL.guide, icon: "file", hint: "其他文档" },
  pitfall: { label: CAT_LABEL.pitfall, icon: "alert", hint: "现象、原因与如何避免" },
  decision: { label: CAT_LABEL.decision, icon: "merge", hint: "为什么这么选，放弃了什么" },
  architecture: { label: CAT_LABEL.architecture, icon: "overview", hint: "模块职责、结构与约束" },
};
const CAT_KEYS = Object.keys(CATS) as KbCategory[];
/** 属性筛选：与类型相互独立，可多选，命中任一即显示。 */
type Attr = "priority" | "stale" | "search_only";
const ATTRS: { key: Attr; label: string; tip: string; test: (e: KbEntry) => boolean }[] = [
  { key: "priority", label: ATTR_LABEL.priority, tip: "派活时优先注入的规范与操作规程", test: (e) => e.policy === "priority" },
  { key: "stale", label: ATTR_LABEL.stale, tip: "关联代码在文档之后有改动", test: (e) => e.freshness.state === "stale" },
  { key: "search_only", label: ATTR_LABEL.search_only, tip: "历史快照，只参与检索，不参与派活注入", test: (e) => e.policy === "search_only" },
];
const POLICY_META: Record<KbPolicy, { label: string; short: string; cls: string; tip: string }> = {
  priority: { label: ATTR_LABEL.priority, short: ATTR_LABEL.priority, cls: "priority", tip: "规范与操作规程，派活时优先注入" },
  normal: { label: "常规注入", short: "", cls: "normal", tip: "按任务相关性注入" },
  demoted: { label: "流水降权", short: "降权", cls: "demoted", tip: "变更流水类条目，派活与排序显著降权" },
  search_only: { label: ATTR_LABEL.search_only, short: ATTR_LABEL.search_only, cls: "search-only", tip: "历史快照条目，仅参与全文检索，不参与派活注入" },
};
const FRESH = { fresh: "与代码一致", stale: ATTR_LABEL.stale, unlinked: "未关联代码", unknown: "无法比对" } as const;
const body = (t: string) => t.replace(/^\uFEFF?---\r?\n(?=[^\n]*:)[\s\S]*?\r?\n---\r?\n/, "");
const words = (s: string) => s.split(/[,，、\n]/).map((x) => x.trim()).filter(Boolean);

function matchEntryPath(list: KbEntry[], want: string | null): string | null {
  if (!want) return null;
  const hit = list.find((e) => e.path === want || e.path === `docs/${want}`);
  return hit ? hit.path : null;
}

const NAV = { min: 220, max: 560, def: 268 };
const QA = { min: 320, max: 720, def: 332 };
/** 与 styles.css 中 --kb-nav / --kb-qa 的百分比上限一致，保证正文始终可见。 */
const navLimit = (el: HTMLElement) => el.clientWidth * 0.4;
const qaLimit = (el: HTMLElement) => el.clientWidth * (window.matchMedia("(max-width: 1080px)").matches ? 0.88 : 0.42);

type GroupBy = "cat" | "dir" | "mod";
interface Group { key: string; label: string; items: KbEntry[]; subs?: Group[] }
/** 接口多于此数时，各模块默认收起。 */
const MODULES_OPEN_MAX = 60;

function groupOf(list: KbEntry[], prefix: string, of: (e: KbEntry) => string): Group[] {
  const m = new Map<string, KbEntry[]>();
  for (const e of list) {
    const k = of(e);
    const l = m.get(k);
    if (l) l.push(e);
    else m.set(k, [e]);
  }
  return [...m].sort((a, b) => a[0].localeCompare(b[0], "zh")).map(([k, items]) => ({ key: prefix + k, label: k, items }));
}
/** 含接口的分组再按模块分一层，其余条目直接列出。 */
function withModules(g: Group): Group {
  const apis = g.items.filter((e) => e.api);
  if (!apis.length) return g;
  return { ...g, items: g.items.filter((e) => !e.api), subs: groupOf(apis, "mod:", (e) => e.api!.module) };
}
function buildGroups(list: KbEntry[], by: GroupBy): Group[] {
  if (by === "dir") return groupOf(list, "dir:", (e) => e.path.slice(0, Math.max(0, e.path.lastIndexOf("/"))) || "/").map(withModules);
  if (by === "mod") {
    const rest = list.filter((e) => !e.api);
    return [
      ...groupOf(list.filter((e) => e.api), "mod:", (e) => e.api!.module),
      ...(rest.length ? [{ key: "rest", label: "其他文档", items: rest }] : []),
    ];
  }
  return CAT_KEYS.map((k) => ({ key: `cat:${k}`, label: CATS[k].label, items: list.filter((e) => e.category === k) })).filter((g) => g.items.length).map(withModules);
}
const sizeOf = (g: Group): number => g.items.length + (g.subs?.reduce((n, s) => n + s.items.length, 0) ?? 0);

type Folds = Record<string, boolean>;
function readFolds(pid: string): Folds {
  try {
    const v = JSON.parse(localStorage.getItem(`dp.kbFold.${pid}`) ?? "{}");
    return v && typeof v === "object" ? v : {};
  } catch { return {}; }
}

function isReadOnlyEntry(e: KbEntry): boolean {
  return !["docs", "ai"].includes(e.source_kind);
}

export function DocsPage({ initialProject, initialPath }: { initialProject?: string; initialPath?: string }) {
  const activeTeam = useStore(activeTeamOf);
  const isTeamAdmin = activeTeam?.user?.role === "admin";
  const allSpaceProjects = useStore(scopedProjectsOf);
  const projects = useMemo(
    () => (activeTeam ? allSpaceProjects : allSpaceProjects.filter((p) => !!p.local_path)),
    [allSpaceProjects, activeTeam],
  );
  const settings = useStore((s) => s.settings);
  const [pid, setPid] = useState(initialProject ?? localStorage.getItem("dp.docsProject") ?? "");
  const [extraProjectIds, setExtraProjectIds] = useState<string[]>([]);
  const [projectEnvs, setProjectEnvs] = useState<HubProjectEnvsResponse | null>(null);
  const [selectedEnvKey, setSelectedEnvKey] = useState<string | null>(null);
  const [docs, setDocs] = useState<DocsState | null>(null);
  const [entries, setEntries] = useState<KbEntry[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [sel, setSel] = useState<string | null>(initialPath ?? null);
  const [text, setText] = useState<string | null>(null);
  const [draft, setDraft] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<KbHit[] | null>(null);
  const [cat, setCat] = useState<KbCategory | "all">("all");
  const [attrs, setAttrs] = useState<Attr[]>([]);
  const [rootFilter, setRootFilter] = useState("");
  const [tag, setTag] = useState("");
  const [apifox, setApifox] = useState<string | null>(null);
  const imported = entries.find(e => e.source_kind === "apifox")?.path.split("/")[1];
  const [form, setForm] = useState<"new" | "meta" | "team_new" | null>(null);
  const [syncingHub, setSyncingHub] = useState(false);
  const [pullingHub, setPullingHub] = useState(false);
  const [kbProgress, setKbProgress] = useState<{ processed: number; total: number; stage: "freshness" | "refresh" } | null>(null);
  const [healthTick, setHealthTick] = useState(0);
  const [busy, setBusy] = useState(false);
  const [qaOpen, setQaOpen] = useState(false);
  /** 问答打开且正文放不下时先收起条目列表；用户可手动展开。 */
  const [navPinned, setNavPinned] = useState(false);
  const tight = useNarrow(1080);
  const hideNav = qaOpen && tight && !navPinned;
  const [qaFocusTick, setQaFocusTick] = useState(0);
  const [viewMode, setViewMode] = useState<"docs" | "history" | "health" | "requirements">("docs");
  const [navW, setNavW] = usePaneWidth("dp.kbNavWidth", NAV);
  const [qaW, setQaW] = usePaneWidth("dp.kbQaWidth", QA);
  const [groupPref, setGroupPref] = useState<GroupBy>(() => {
    const v = localStorage.getItem("dp.kbGroup");
    return v === "dir" || v === "mod" ? v : "cat";
  });
  /** 用户手动展开/收起过的分组（true = 收起），按项目记住。 */
  const [folds, setFolds] = useState<Folds>(() => readFolds(pid));
  const seq = useRef(0);
  const autoScaffolded = useRef(new Set<string>());

  const extraKey = extraProjectIds.join(",");
  const curProject = projects.find((p) => p.id === pid);
  const activeEnvs: HubProjectEnv[] = projectEnvs?.active_envs ?? [];
  const showEnvSwitcher = activeEnvs.length >= 2;
  const effectiveEnvKey = useMemo<string | null>(() => {
    if (activeEnvs.length === 0) return null;
    if (selectedEnvKey && activeEnvs.some((e) => e.env_key === selectedEnvKey)) {
      return selectedEnvKey;
    }
    if (!curProject?.local_path) {
      return projectEnvs?.default_env_key || activeEnvs[0]?.env_key || null;
    }
    return null;
  }, [activeEnvs, selectedEnvKey, curProject?.local_path, projectEnvs?.default_env_key]);
  const envKeyParam = effectiveEnvKey ?? "";
  const siblingHubProjects = useMemo(
    () => (activeTeam ? projects.filter((p) => p.id !== pid && !!p.hub_project_id) : []),
    [activeTeam, projects, pid],
  );

  // 加载当前团队项目已激活的环境分支映射（单分支或未启用时隐藏环境切换器）
  useEffect(() => {
    let off = false;
    if (!activeTeam?.connected || !curProject?.hub_project_id) {
      setProjectEnvs(null);
      setSelectedEnvKey(null);
      return;
    }
    const hpid = curProject.hub_project_id;
    const savedKey = localStorage.getItem(`dp.kbEnv.${pid}`) || "";
    api
      .hub<HubProjectEnvsResponse>("GET", `/api/projects/${hpid}/envs`, undefined, activeTeam.space_id)
      .then((res) => {
        if (off) return;
        setProjectEnvs(res);
        const list = res.active_envs ?? [];
        if (list.length === 0) {
          setSelectedEnvKey(null);
        } else if (savedKey && list.some((e) => e.env_key === savedKey)) {
          setSelectedEnvKey(savedKey);
        } else if (!curProject.local_path) {
          setSelectedEnvKey(res.default_env_key || list[0]?.env_key || null);
        } else {
          setSelectedEnvKey(null);
        }
      })
      .catch(() => {
        if (!off) {
          setProjectEnvs(null);
          setSelectedEnvKey(null);
        }
      });
    return () => {
      off = true;
    };
  }, [activeTeam?.connected, activeTeam?.space_id, curProject?.hub_project_id, curProject?.local_path, pid]);

  useEffect(() => {
    setExtraProjectIds((cur) => {
      const next = cur.filter((id) => id !== pid && siblingHubProjects.some((p) => p.id === id));
      return next.length === cur.length ? cur : next;
    });
  }, [pid, siblingHubProjects]);

  useEffect(() => {
    if (qaOpen) return layout.acquirePanel();
  }, [qaOpen]);

  useEffect(() => {
    setPid((cur) => validProjectId(projects, cur));
  }, [projects, pid]);

  useEffect(() => {
    if (viewMode === "history" && curProject && !curProject.local_path) setViewMode("docs");
  }, [viewMode, curProject]);

  const load = async (select?: string, pullFirst = false, forceRefresh = false) => {
    if (!pid || !projects.some((p) => p.id === pid)) return;
    const n = ++seq.current;
    const extras = extraProjectIds.length ? extraProjectIds : undefined;
    const targetProj = projects.find((p) => p.id === pid);
    const curEnv = effectiveEnvKey;
    const applyLoaded = (d: DocsState, list: KbEntry[], freshnessReady: boolean, processed: number, total: number, refreshing: boolean) => {
      setCachedKbSnapshot(pid, extras, { docs: d, entries: list, freshness_ready: freshnessReady, processed, total }, curEnv);
      setDocs(d);
      setEntries(list);
      setError(null);
      setHealthTick((t) => t + 1);
      if (!freshnessReady && total > 0) {
        setKbProgress({ stage: "freshness", processed, total });
      } else if (refreshing) {
        setKbProgress({ stage: "refresh", processed, total });
      } else {
        setKbProgress(null);
      }
      setSel((cur) => {
        const want = select ?? cur;
        return (
          matchEntryPath(list, want) ??
          list.find((e) => e.policy === "priority" && e.category === "rule")?.path ??
          list.find((e) => e.path.toLowerCase().endsWith("/overview.md"))?.path ??
          list[0]?.path ??
          null
        );
      });
    };

    try {
      // 首屏先加载本地缓存/快速快照（不等待远端 Hub 拉取与阻塞式 git diff），秒出已有数据
      let snap = typeof api.kbSnapshot === "function"
        ? await api.kbSnapshot(pid, extras, forceRefresh, curEnv)
        : await Promise.all([api.projectDocs(pid, extras, curEnv), api.kbList(pid, extras, curEnv)]).then(([d, list]) => ({
            docs: d,
            entries: list,
            cached: false,
            refreshing: false,
            freshness_ready: true,
            processed: list.length,
            total: list.length,
          }));
      if (n !== seq.current) return;

      // 仅对本机已检出且无目录的项目执行自动补齐骨架（非远端环境快照视图）
      if (!curEnv && targetProj?.local_path && !snap.docs.has_kb_dirs && settings?.auto_scaffold_kb && !autoScaffolded.current.has(pid)) {
        autoScaffolded.current.add(pid);
        try {
          const created = await api.scaffoldDocs(pid);
          if (created.length) {
            toast("已自动创建 .ai 与 docs 骨架", created.join("、"), "success");
            snap = typeof api.kbSnapshot === "function"
              ? await api.kbSnapshot(pid, extras, true, curEnv)
              : await Promise.all([api.projectDocs(pid, extras, curEnv), api.kbList(pid, extras, curEnv)]).then(([d, list]) => ({
                  docs: d,
                  entries: list,
                  cached: false,
                  refreshing: false,
                  freshness_ready: true,
                  processed: list.length,
                  total: list.length,
                }));
            if (n !== seq.current) return;
          }
        } catch (e) {
          toastError(e, "自动创建骨架失败");
        }
      }

      applyLoaded(snap.docs, snap.entries, snap.freshness_ready, snap.processed, snap.total, snap.refreshing);

      // 团队共享镜像拉取改为后台异步执行，仅当确有文件变化或首屏尚无镜像时静默重刷，不阻塞首屏
      if (pullFirst && activeTeam?.connected) {
        const sid = activeTeam.space_id;
        const hubPid = extras ? null : (targetProj?.hub_project_id ?? null);
        const hadDocs = snap.docs.has_kb_dirs || snap.entries.length > 0;
        setPullingHub(true);
        api
          .hubKbPull(sid, hubPid, hubPid ? curEnv : null)
          .then((res) => {
            if (n !== seq.current) return;
            setPullingHub(false);
            const changed = res?.changed ?? res?.pulled ?? 0;
            if (changed > 0 || (!hadDocs && (res?.pulled ?? 0) > 0)) {
              load(undefined, false, true);
            }
          })
          .catch(() => {
            if (n === seq.current) setPullingHub(false);
          });
      } else {
        setPullingHub(false);
      }
    } catch (e) {
      if (n === seq.current) {
        setPullingHub(false);
        setKbProgress(null);
        // 已有缓存数据时保留首屏内容，避免瞬时错误清空页面
        if (!getCachedKbSnapshot(pid, extras, curEnv)) {
          setDocs(null);
          setEntries([]);
          setError(errText(e));
        } else {
          toastError(e, "刷新知识库失败");
        }
      }
    }
  };

  useEffect(() => {
    if (pid) localStorage.setItem("dp.docsProject", pid);
    setFolds(readFolds(pid));
    const extras = extraProjectIds.length ? extraProjectIds : undefined;
    const cached = getCachedKbSnapshot(pid, extras, effectiveEnvKey);
    if (cached) {
      // 命中前端内存缓存：切回项目或重进页面 0ms 展示已有数据
      setDocs(cached.docs);
      setEntries(cached.entries);
      setError(null);
      setKbProgress(!cached.freshness_ready && cached.total > 0 ? { stage: "freshness", processed: cached.processed, total: cached.total } : null);
      setSel((cur) => matchEntryPath(cached.entries, cur) ?? cached.entries[0]?.path ?? null);
    } else {
      setDocs(null);
      setEntries([]);
      setKbProgress(null);
    }
    setTag("");
    setRootFilter("");
    setCat("all"); setAttrs([]);
    setDraft(null);
    load(undefined, !!activeTeam?.connected, false);
  }, [pid, projects.length, settings?.auto_scaffold_kb, extraKey, activeTeam?.space_id, envKeyParam]);

  // 订阅后台分批保鲜与增量重扫进度事件
  useEffect(() => {
    if (!pid || typeof onKbProgress !== "function") return;
    const myKey = kbCacheKey(pid, extraProjectIds, effectiveEnvKey);
    const un = onKbProgress((ev) => {
      if (kbCacheKey(ev.project_id, ev.extra_project_ids, ev.env_key ?? null) !== myKey) return;
      if (ev.stage === "indexed" && ev.docs && ev.entries) {
        setCachedKbSnapshot(
          pid,
          extraProjectIds,
          {
            docs: ev.docs,
            entries: ev.entries,
            freshness_ready: ev.freshness_ready,
            processed: ev.processed,
            total: ev.total,
          },
          effectiveEnvKey,
        );
        setDocs(ev.docs);
        setEntries(ev.entries);
        setError(null);
        setHealthTick((t) => t + 1);
        setKbProgress(!ev.freshness_ready && ev.total > 0 ? { stage: "freshness", processed: ev.processed, total: ev.total } : null);
      } else if (ev.stage === "freshness") {
        patchCachedKbFreshness(pid, extraProjectIds, ev.updates, ev.processed, ev.total, ev.freshness_ready, effectiveEnvKey);
        if (ev.updates?.length) {
          setEntries((prev) => applyFreshnessUpdates(prev, ev.updates));
        }
        setKbProgress(ev.freshness_ready ? null : { stage: "freshness", processed: ev.processed, total: ev.total });
      } else if (ev.stage === "done") {
        patchCachedKbFreshness(pid, extraProjectIds, undefined, ev.processed, ev.total, true, effectiveEnvKey);
        setKbProgress(null);
        setHealthTick((t) => t + 1);
      } else if (ev.stage === "error") {
        setKbProgress(null);
      }
    });
    return () => {
      un.then((f) => f());
    };
  }, [pid, extraKey, envKeyParam]);

  // 监听一键提交落盘变更记录或骨架创建事件，自动刷新知识库索引
  useEffect(() => {
    const un = onKbUpdated((ev) => {
      if (!ev.project_id || ev.project_id === pid) {
        load(undefined, false, true);
      }
    });
    return () => {
      un.then((f) => f());
    };
  }, [pid, extraKey]);

  // 监听 SSE kb.updated 信号，实时刷新两级共享知识库
  useEffect(() => {
    if (!activeTeam?.connected) return;
    const sid = activeTeam.space_id;
    const un = onHubEvent((ev) => {
      if (ev.space_id === sid && ev.kind === "signal" && (ev.topic === "kb.updated" || ev.topic === "projects.updated")) {
        load(undefined, true, false);
      }
    });
    return () => {
      un.then((f) => f());
    };
  }, [activeTeam?.space_id, activeTeam?.connected, pid, extraKey]);

  const syncWithHub = async () => {
    if (!activeTeam?.connected || syncingHub) return;
    setSyncingHub(true);
    try {
      if (curProject?.local_path && curProject.hub_project_id) {
        const res = await api.hubKbPush(curProject.id, effectiveEnvKey);
        const r = res.report;
        const blocked = r.blocked_sensitive ?? [];
        const skipped = r.skipped_non_ff ?? [];
        const extraWarn = [
          blocked.length ? `已拦截 ${blocked.length} 个敏感文件` : "",
          r.prune_skipped ? `${r.prune_skipped} 篇已删除的文档仍保留（一次清理较多，需项目维护者同步）` : "",
          skipped.length ? `${skipped.length} 个环境非快进已跳过（请管理员在「团队 → 环境分支」核查）` : "",
        ].filter(Boolean).join(" · ");
        toast(
          "已同步共享知识库",
          `新增 ${r.created} · 更新 ${r.updated} · 未变 ${r.unchanged}${extraWarn ? ` · ${extraWarn}` : ""}`,
          blocked.length || skipped.length || r.prune_skipped ? "warn" : "success",
        );
      } else {
        const r = await api.hubKbPull(activeTeam.space_id, curProject?.hub_project_id ?? null, effectiveEnvKey);
        toast("已拉取团队共享知识库", `同步 ${r.pulled} 篇文档`, "success");
      }
      await load(undefined, false, true);
    } catch (e) {
      toastError(e, "同步共享知识库失败");
    } finally {
      setSyncingHub(false);
    }
  };

  const cur = entries.find((e) => e.path === sel);
  const canPushKb = !!curProject?.local_path && !!curProject.hub_project_id;
  const askCurrentDoc = () => {
    setQaOpen(true);
    setQaFocusTick((n) => n + 1);
  };
  useEffect(() => {
    let off = false;
    setDraft(null);
    setText(null);
    if (sel && pid) {
      const extras = extraProjectIds.length ? extraProjectIds : undefined;
      api.readDoc(pid, sel, extras, effectiveEnvKey).then((t) => !off && setText(t)).catch((e) => !off && setText(`读取失败：${errText(e)}`));
    }
    return () => { off = true; };
  }, [sel, pid, cur?.updated_at, extraKey, envKeyParam]);

  useEffect(() => {
    if (!query.trim() || !pid) return setHits(null);
    let off = false;
    const extras = extraProjectIds.length ? extraProjectIds : undefined;
    const t = setTimeout(() => api.kbSearch(pid, query, extras, effectiveEnvKey).then((h) => !off && setHits(h)).catch(toastError), 160);
    return () => { off = true; clearTimeout(t); };
  }, [query, pid, entries, extraKey, envKeyParam]);

  const tags = useMemo(() => {
    const m = new Map<string, number>();
    for (const e of entries) for (const t of e.tags) m.set(t, (m.get(t) ?? 0) + 1);
    return [...m].sort((a, b) => b[1] - a[1]);
  }, [entries]);
  const rootCounts = useMemo(() => {
    const m = new Map<string, number>();
    for (const e of entries) m.set(e.root, (m.get(e.root) ?? 0) + 1);
    return m;
  }, [entries]);
  const inCat = (e: KbEntry) => cat === "all" || e.category === cat;
  const inAttrs = (e: KbEntry) => !attrs.length || ATTRS.some((a) => attrs.includes(a.key) && a.test(e));
  // 两层计数互相联动：类型数按已选属性统计，属性数按当前类型统计
  const attrPool = entries.filter(inAttrs);
  const typeTabs = [
    { key: "all" as const, label: "全部", count: attrPool.length },
    ...CAT_KEYS.filter((k) => cat === k || entries.some((e) => e.category === k)).map((k) => ({ key: k, label: CATS[k].label, count: attrPool.filter((e) => e.category === k).length })),
  ];
  const attrBtns = ATTRS.filter((a) => attrs.includes(a.key) || entries.some(a.test)).map((a) => ({ ...a, count: entries.filter((e) => inCat(e) && a.test(e)).length }));
  const snippet = new Map(hits?.map((h) => [h.path, h]));
  const order = hits ? (hits.map((h) => entries.find((e) => e.path === h.path)).filter(Boolean) as KbEntry[]) : entries;
  const shown = order.filter((e) => {
    return inCat(e) && inAttrs(e) && (!rootFilter || e.root === rootFilter) && (!tag || e.tags.includes(tag));
  });
  const apiCount = entries.filter((e) => e.api).length;
  const groupBy: GroupBy = groupPref === "mod" && !apiCount ? "cat" : groupPref;
  const groups = buildGroups(shown, groupBy);
  // 已用分类标签筛到单一分类时，不再套一层同名分组
  const soloCat = groupBy === "cat" && groups.length === 1 && groups[0].key === `cat:${cat}`;
  const folded = (key: string) => folds[key] ?? (key.startsWith("mod:") && apiCount > MODULES_OPEN_MAX);
  const saveFolds = (patch: Folds) => {
    const next = { ...folds, ...patch };
    setFolds(next);
    try { localStorage.setItem(`dp.kbFold.${pid}`, JSON.stringify(next)); } catch { /* 忽略 */ }
  };
  const foldKeys = groups.flatMap((g) => [...(soloCat ? [] : [g.key]), ...(g.subs?.map((s) => s.key) ?? [])]);
  const anyOpen = foldKeys.some((k) => !folded(k));

  const leave = async () => draft === null || draft === text || confirmDialog("放弃未保存的修改？", <p>当前文档的改动还没有保存。</p>, { danger: true, okText: "放弃" });
  const pick = async (path: string) => { if (path !== sel && (await leave())) setSel(path); };
  /** 从问答等列表外部跳转时，展开目标所在分组。 */
  const reveal = (path: string) => {
    const open: Folds = {};
    for (const g of buildGroups(entries.filter((e) => e.path === path), groupBy)) for (const k of [g.key, ...(g.subs?.map((s) => s.key) ?? [])]) if (folded(k)) open[k] = false;
    if (Object.keys(open).length) saveFolds(open);
    pick(path);
  };
  const clearFilters = () => { setQuery(""); setCat("all"); setAttrs([]); setTag(""); setRootFilter(""); setExtraProjectIds([]); };
  const [filterOpen, setFilterOpen] = useState(false);
  const filterBtnRef = useRef<HTMLButtonElement>(null);
  const extraFilterCount = attrs.length + (rootFilter ? 1 : 0) + (tag ? 1 : 0) + extraProjectIds.length;
  const hasExtraFilters = attrBtns.length > 0 || (docs?.kb_roots.length ?? 0) > 1 || tags.length > 0 || siblingHubProjects.length > 0;
  const act = async (f: () => Promise<unknown>) => { setBusy(true); try { await f(); } catch (e) { toastError(e); } finally { setBusy(false); } };

  // 仅当项目根及全部子项目均不存在 .ai/ 或 docs/ 时提示骨架缺失；任一存在即不再催补根骨架
  const missingItems: string[] = [];

  const row = (e: KbEntry) => {
    if (e.api) {
      const { method, path, name, module } = e.api;
      return (
        <button key={e.path} className={"kb-row kb-api" + (sel === e.path ? " sel" : "")} aria-current={sel === e.path || undefined} title={`${method} ${path}${name ? `\n${name}` : ""}\n模块：${module}`} onClick={() => pick(e.path)}>
          <span className="kb-row-t"><MethodTag method={method} /><b className={name ? "" : "mono"}>{name || path}</b></span>
          {name && <span className="kb-api-p">{path}</span>}
          {hits && <small>{module}</small>}
        </button>
      );
    }
    const pm = POLICY_META[e.policy] ?? POLICY_META.normal;
    const srcDisp = resolveKbSourceDisplay(e.source_kind);
    return (
      <button key={e.path} className={"kb-row" + (sel === e.path ? " sel" : "")} aria-current={sel === e.path || undefined} title={[e.path, e.tags.length > 0 && e.tags.map((t) => `#${t}`).join(" "), e.summary, pm.tip].filter(Boolean).join("\n")} onClick={() => pick(e.path)}>
        <span className="kb-row-t">
          <b>{e.title}</b>
          {srcDisp && <SourceBadge kind={srcDisp.kind} label={srcDisp.label} size={11} className="kb-src-badge" />}
          {pm.short && <em className={"kb-pol " + pm.cls}>{pm.short}</em>}
          {e.freshness.state === "stale" && <i className="dot dot-w" title={ATTR_LABEL.stale} />}
        </span>
        <small className={snippet.get(e.path)?.snippet ? "" : "mono"}>{snippet.get(e.path)?.snippet || e.path}</small>
      </button>
    );
  };

  const group = (g: Group, sub = false) => {
    const bare = soloCat && !sub;
    const closed = !bare && folded(g.key);
    return (
      <div key={g.key} className={sub ? "kb-sub" : "sec"}>
        {!bare && (
          <button className="sec-h clickable kb-gh" aria-expanded={!closed} title={g.label} onClick={() => saveFolds({ [g.key]: !closed })}>
            <span className="kb-gh-t">{g.label}</span><span className="kb-gh-n">· {sizeOf(g)}</span><Icon name="chevron" size={11} className="chev" />
          </button>
        )}
        {!closed && <>{g.items.map(row)}{g.subs?.map((s) => group(s, true))}</>}
      </div>
    );
  };
  const paneVars = { "--kb-nav-w": `${navW}px`, "--kb-qa-w": `${qaW}px` } as CSSProperties;
  const qaSplitter = <Splitter className="kb-split-qa" label="调整问答面板宽度" cssVar="--kb-qa-w" edge="right" size={QA} width={qaW} onCommit={setQaW} limit={qaLimit} />;

  return (
    <div className="page docspage">
      <Toolbar title="项目知识库">
        <Select
          label="项目"
          icon="folder"
          value={pid}
          onChange={async (v) => { if (await leave()) { setSel(null); setPid(v); } }}
          placeholder="还没有项目"
          options={projectOptions(projects)}
        />
        {pid && curProject && (
          <ViewTabs
            label="知识库视图"
            foldBelow={760}
            value={viewMode}
            onChange={async (k) => {
              if (k === viewMode) return;
              if (k !== "docs" && !(await leave())) return;
              if (k === "health") setDraft(null);
              setViewMode(k);
            }}
            items={[
              { key: "docs", label: "文档库" },
              { key: "history", label: "项目历史", disabled: !curProject.local_path, title: curProject.local_path ? "按时间查看代码提交，可让 Agent 总结成演进记录" : "没有绑定本地目录，暂时看不到提交历史" },
              { key: "health", label: "健康度", title: "文档数量、需复核占比、模块覆盖、引用与篇幅" },
              { key: "requirements", label: "需求拆解", title: "导入需求文档，在本机拆解，确认后写入多维表并分发胶囊" },
            ]}
          />
        )}
        <div className="spacer" data-tauri-drag-region />
        {(viewMode === "docs" || viewMode === "health") && (
          <button className="btn icon ghost" title="刷新" aria-label="刷新" onClick={async () => { if (viewMode === "health" || (await leave())) load(undefined, !!activeTeam?.connected, true); }}><Icon name="refresh" /></button>
        )}
        {viewMode === "docs" && (
          <>
            {pid && curProject && (
              <button
                className={"btn " + (qaOpen ? "on" : draft !== null ? "" : "primary")}
                title="让本机 Agent 结合知识库回答问题"
                aria-pressed={qaOpen}
                onClick={() => setQaOpen((v) => !v)}
              >
                <Icon name="spark" size={14} />问知识库
              </button>
            )}
            <Overflow items={[
              !!curProject?.local_path && !!docs?.has_kb_dirs && { icon: "plus", label: "新建条目…", onClick: () => setForm("new") },
              !!activeTeam?.connected && isTeamAdmin && { icon: "team", label: "新建团队规范…", onClick: () => setForm("team_new") },
              !!activeTeam?.connected && {
                icon: "refresh", disabled: syncingHub, onClick: syncWithHub,
                label: syncingHub ? "同步中…" : canPushKb ? "同步到团队中心" : "拉取团队知识库",
                hint: canPushKb ? "上传已提交的文档，并取回最新内容" : "取回团队公共与授权项目的文档",
              },
              !!pid && { icon: "link", label: imported ? "Apifox 接口（已启用）…" : "导入 Apifox 接口…", onClick: async () => { if (await leave()) setApifox(imported ?? ""); } },
            ]} />
          </>
        )}
      </Toolbar>
      {apifox !== null && <Dialog title="Apifox 接口文档" onClose={() => { if (!busy) setApifox(null); }} actions={<>
        {imported && <button className="btn" disabled={busy} onClick={() => act(async () => {
          await api.kbApifox(pid, null); setApifox(null); await load();
        })}>关闭并清除接口</button>}
        <button className="btn primary" disabled={busy || !/^[0-9]{1,20}$/.test(apifox)} onClick={() => act(async () => {
          const count = await api.kbApifox(pid, apifox);
          setApifox(null); setQuery(""); setCat("all"); setAttrs([]); setTag(""); setRootFilter("");
          await load(); toast("已导入 Apifox 接口", count + " 条", "success");
        })}>{busy ? "处理中…" : imported ? "刷新并替换" : "启用并导入"}</button>
      </>}>
        <p>请先安装并登录 apifox-cli。手动导入主分支接口摘要保存在本机，供当前项目的知识库检索、问答和免仓库/有仓派活按需引用（无需本地 Git 仓库）。命中的内容会发送给所选模型。</p>
        <label>Apifox 项目 ID <input disabled={busy} value={apifox} onChange={e => setApifox(e.target.value.trim())} /></label>
      </Dialog>}
      {(pullingHub || kbProgress) && docs && (docs.has_kb_dirs || imported) && (
        <div className="kb-prog" role="status" aria-live="polite">
          <span className="spin" />
          <span className="kb-prog-t">
            {pullingHub
              ? "正在后台同步团队共享镜像…已先展示已有数据"
              : kbProgress?.stage === "freshness" && kbProgress.total > 0
                ? `后台分批校验代码保鲜度 ${kbProgress.processed}/${kbProgress.total}（${Math.round((kbProgress.processed / kbProgress.total) * 100)}%）…已先展示全部文档`
                : "正在后台刷新知识库索引…已先展示缓存数据"}
          </span>
          {kbProgress?.stage === "freshness" && kbProgress.total > 0 && (
            <span className="kb-prog-bar" aria-hidden="true">
              <i style={{ width: `${Math.min(100, Math.round((kbProgress.processed / kbProgress.total) * 100))}%` }} />
            </span>
          )}
        </div>
      )}
      {viewMode === "requirements" && pid && curProject ? (
        <RequirementSplitPanel
          projectId={pid}
          projectName={curProject.name}
          hubProjectId={activeTeam?.connected ? curProject.hub_project_id ?? null : null}
          spaceId={activeTeam?.connected ? activeTeam.space_id : null}
        />
      ) : viewMode === "history" && pid && curProject?.local_path ? (
        <ProjectHistoryPanel
          projectId={pid}
          projectName={curProject.name}
          kbRoots={docs?.kb_roots ?? []}
          onDocWritten={async (writtenPath) => {
            setViewMode("docs");
            setQuery("");
            setCat("all");
            setAttrs([]);
            setTag("");
            setRootFilter("");
            await load(writtenPath, false, true);
          }}
        />
      ) : error ? <div className="center muted">{error}</div> : !docs ? (
        projects.length ? <div className="docs-skel-wrap"><SkeletonList rows={5} label="正在读取本地知识库索引" /></div> : (
          <EmptyState
            icon="book"
            title={activeTeam ? "暂无已授权项目" : "还没有项目"}
            description={activeTeam ? "请联系管理员在「团队管理 → 项目」中分配项目权限。" : "先在「新任务」中添加本地项目，即可浏览与检索知识库。"}
          />
        )
      ) : !docs.has_kb_dirs && !imported && pullingHub ? (
        <div className="center muted"><Loading>正在首次拉取项目知识库</Loading></div>
      ) : !docs.has_kb_dirs && !imported ? (
        <div className={"docs-empty-wrap" + (qaOpen ? " with-qa" : "")} style={paneVars}>
          <div className="center">
            <Icon name="book" size={28} className="empty-i" />
            {curProject?.local_path ? (
              <>
                <p>这个项目还没有 <code>.ai/</code> 与 <code>docs/</code> 目录</p>
                <p className="muted small">DevPulse 支持自动发现项目内 <code>docs/</code> 与根/子项目 <code>.ai/</code>。现在创建可一键生成规范入口（<code>.ai/AGENT_RULES.md</code>）、操作规程模板（<code>.ai/sop/</code>）与项目速览骨架。</p>
                <div className="row gap">
                  <button className="btn primary" disabled={busy} onClick={() => act(async () => { const c = await api.scaffoldDocs(pid); toast("已创建 .ai 与 docs 骨架", c.join("、"), "success"); await load(); })}>创建 .ai 与 docs 骨架</button>
                  <button className="btn" onClick={() => setViewMode("history")}><Icon name="clock" size={14} />查看项目历史</button>
                  <button className="btn" onClick={() => setQaOpen(true)}><Icon name="spark" size={14} />直接问 Agent 总结项目</button>
                  <button className="btn" onClick={() => actions.go({ kind: "settings", pane: "prompt" })}>设置自动创建开关</button>
                </div>
              </>
            ) : (
              <>
                <p>项目「{curProject?.name}」暂未同步到共享知识库条目</p>
                <p className="muted small">无需本地仓库。可拉取团队资料、导入 Apifox 摘要或绑定飞书文档。</p>
                <div className="row gap">
                  {activeTeam?.connected && (
                    <button className="btn primary" disabled={syncingHub} onClick={syncWithHub}>
                      <Icon name="refresh" size={14} />{syncingHub ? "拉取中…" : "拉取团队共享镜像"}
                    </button>
                  )}
                  <button className="btn" onClick={() => setApifox(imported ?? "")}>导入 Apifox 接口</button>
                  <button className="btn" onClick={() => actions.go({ kind: "feishu", projectId: pid })}>去飞书文档</button>
                </div>
              </>
            )}
          </div>
          {qaOpen && curProject && (
            <KbQaPanel
              projectId={pid}
              projectName={curProject.name}
              envKey={effectiveEnvKey}
              entries={entries}
              onSelectDoc={reveal}
              onClose={() => setQaOpen(false)}
            />
          )}
          {qaOpen && curProject && qaSplitter}
        </div>
      ) : viewMode === "health" ? (
        <KbHealthPanel
          projectId={pid}
          version={healthTick}
          syncing={pullingHub || !!kbProgress}
          progress={kbProgress?.stage === "freshness" ? kbProgress : null}
          onOpenDoc={(path) => { clearFilters(); setViewMode("docs"); reveal(path); }}
          onShowCategory={(c, staleOnly) => { clearFilters(); setCat(c); if (staleOnly) setAttrs(["stale"]); setViewMode("docs"); }}
        />
      ) : (
        <div className={"docs-body" + (qaOpen ? " with-qa" : "") + (hideNav ? " no-nav" : "")} style={paneVars}>
          {!hideNav && <div className="docs-nav">
            <div className="kb-top">
              <div className="kb-search-row">
                <label className="side-filter">
                  <Icon name="search" size={14} />
                  <input placeholder="搜索标题、标签、路径和正文" aria-label="搜索知识库" value={query} onChange={(e) => setQuery(e.target.value)} onKeyDown={(e) => e.key === "Escape" && setQuery("")} />
                  {query && <button aria-label="清空搜索" onClick={() => setQuery("")}><Icon name="x" size={12} /></button>}
                </label>
                {hasExtraFilters && (
                  <button
                    ref={filterBtnRef}
                    type="button"
                    className={"btn kb-filter-btn" + (extraFilterCount > 0 ? " on" : "")}
                    aria-haspopup="menu"
                    aria-expanded={filterOpen}
                    aria-label={extraFilterCount > 0 ? `筛选，已启用 ${extraFilterCount} 项` : "筛选"}
                    title="目录、标签、属性与跨项目筛选"
                    onClick={() => setFilterOpen((v) => !v)}
                  >
                    <Icon name="sliders" size={13} />
                    <span>筛选</span>
                    {extraFilterCount > 0 && <em className="kb-filter-cnt">{extraFilterCount}</em>}
                  </button>
                )}
                {!hits && foldKeys.length > 0 && <button type="button" className="btn icon ghost kb-fold" title={anyOpen ? "全部收起" : "全部展开"} aria-label={anyOpen ? "全部收起" : "全部展开"} onClick={() => saveFolds(Object.fromEntries(foldKeys.map((k) => [k, anyOpen])))}><Icon name="chevUD" size={14} /></button>}
              </div>
              {showEnvSwitcher && curProject && (
                <div className="seg kb-env" role="group" aria-label="环境分支快照">
                  {curProject.local_path && (
                    <button
                      className={!effectiveEnvKey ? "on" : ""}
                      aria-pressed={!effectiveEnvKey}
                      title="优先阅读本机当前代码工作区文档"
                      onClick={async () => {
                        if (await leave()) {
                          setSelectedEnvKey(null);
                          try { localStorage.removeItem(`dp.kbEnv.${pid}`); } catch { /* 忽略 */ }
                        }
                      }}
                    >
                      本地
                    </button>
                  )}
                  {activeEnvs.map((env) => {
                    const on = effectiveEnvKey === env.env_key;
                    const shortSha = env.head_commit ? env.head_commit.slice(0, 7) : "待同步";
                    return (
                      <button
                        key={env.env_key}
                        className={on ? "on" : ""}
                        aria-pressed={on}
                        title={`环境 ${env.label} · 分支 ${env.branch_name} @ ${shortSha}（${env.doc_count} 篇）`}
                        onClick={async () => {
                          if (await leave()) {
                            setSelectedEnvKey(env.env_key);
                            try { localStorage.setItem(`dp.kbEnv.${pid}`, env.env_key); } catch { /* 忽略 */ }
                          }
                        }}
                      >
                        {env.label}{env.is_default ? " · 基准" : ""}
                      </button>
                    );
                  })}
                </div>
              )}
              {curProject && activeEnvs.length === 1 && (
                <p className="kb-env-one" title={`只有一个环境，分支 ${activeEnvs[0].branch_name}`}>
                  <Icon name="branch" size={14} />{activeEnvs[0].branch_name}{activeEnvs[0].head_commit ? ` @ ${activeEnvs[0].head_commit.slice(0, 7)}` : ""}
                </p>
              )}
              <div className="kb-types">
                <FilterTabs label="类型" value={cat} items={typeTabs} onChange={setCat} />
                {!hits && shown.length > 0 && (
                  <div className="seg" role="group" aria-label="分组方式">
                    {([["cat", "分类"], ["dir", "目录"], ...(apiCount ? [["mod", "模块"] as const] : [])] as const).map(([k, label]) => (
                      <button key={k} className={groupBy === k ? "on" : ""} aria-pressed={groupBy === k} title={`按${k === "mod" ? "接口模块" : label}分组`} onClick={() => { setGroupPref(k); try { localStorage.setItem("dp.kbGroup", k); } catch { /* 忽略 */ } }}>{label}</button>
                    ))}
                  </div>
                )}
              </div>
              {filterOpen && filterBtnRef.current && (
                <Menu anchor={{ el: filterBtnRef.current, align: "right", minWidth: 276 }} onClose={() => setFilterOpen(false)}>
                  <div className="kb-filter-pop" onClick={(e) => e.stopPropagation()}>
                    <div className="kb-filter-pop-h">
                      <b>筛选条件</b>
                      {extraFilterCount > 0 && (
                        <button
                          type="button"
                          className="link"
                          onClick={() => { setAttrs([]); setRootFilter(""); setTag(""); setExtraProjectIds([]); }}
                        >
                          清除筛选
                        </button>
                      )}
                    </div>
                    {attrBtns.length > 0 && (
                      <div className="kb-filter-sec">
                        <span className="kb-filter-lbl">属性</span>
                        <div className="kb-attrs" role="group" aria-label="属性">
                          {attrBtns.map((a) => {
                            const on = attrs.includes(a.key);
                            return <button key={a.key} type="button" className={on ? "on" : ""} aria-pressed={on} title={a.tip} onClick={() => setAttrs(on ? attrs.filter((x) => x !== a.key) : [...attrs, a.key])}><i>{on && <Icon name="check" size={9} />}</i>{a.label}<em>{a.count}</em></button>;
                          })}
                        </div>
                      </div>
                    )}
                    {(docs.kb_roots.length > 1 || tags.length > 0) && (
                      <div className="kb-filter-sec">
                        <span className="kb-filter-lbl">目录与标签</span>
                        <div className="kb-selects">
                          {docs.kb_roots.length > 1 && (
                            <Select
                              label="目录"
                              icon="folder"
                              value={rootFilter}
                              onChange={setRootFilter}
                              options={[
                                { value: "", label: "全部目录" },
                                ...docs.kb_roots.map((r) => ({
                                  value: r.path,
                                  label: `${r.path}/`,
                                  hint: `${r.kind === "ai" ? "AI 规范" : "文档"} · ${rootCounts.get(r.path) ?? 0} 篇`,
                                })),
                              ]}
                            />
                          )}
                          {tags.length > 0 && <Select label="标签" icon="tag" value={tag} onChange={setTag} options={[{ value: "", label: "全部标签" }, ...tags.map(([t, n]) => ({ value: t, label: t, hint: `${n} 篇` }))]} />}
                        </div>
                      </div>
                    )}
                    {siblingHubProjects.length > 0 && (
                      <div className="kb-filter-sec">
                        <span className="kb-filter-lbl">参考项目</span>
                        <div className="kb-attrs" role="group" aria-label="跨项目参考">
                          {siblingHubProjects.map((sp) => {
                            const on = extraProjectIds.includes(sp.id);
                            return (
                              <button
                                key={sp.id}
                                type="button"
                                className={on ? "on" : ""}
                                aria-pressed={on}
                                title={`勾选后将同步纳入「${sp.name}」的项目知识库用于检索与 AI 问答`}
                                onClick={() => setExtraProjectIds((curIds) => (on ? curIds.filter((x) => x !== sp.id) : [...curIds, sp.id]))}
                              >
                                <i>{on && <Icon name="check" size={9} />}</i>{sp.name}
                              </button>
                            );
                          })}
                        </div>
                      </div>
                    )}
                  </div>
                </Menu>
              )}
            </div>
            <div className="kb-list">
              {shown.length === 0 && <p className="sec-empty">{query ? `没有找到“${query}”` : "没有符合条件的条目"}</p>}
              {hits ? shown.map(row) : groups.map((g) => group(g))}
              {missingItems.length > 0 && (
                <p className="kb-miss">缺少 {missingItems.join("、")}
                  <button className="link" onClick={() => act(async () => { const c = await api.scaffoldDocs(pid); toast("已补齐骨架", c.join("、") || "无需新建", "success"); await load(); })}>补齐骨架</button></p>
              )}
            </div>
          </div>}
          <div className="docs-content">
            {!cur ? <p className="muted center">已发现的目录里还没有 Markdown 文档，点右上角“新建条目”开始</p> : (
              <>
                <header className="kb-h">
                  <div className="kb-h-row">
                  {hideNav && <button className="btn small" title="展开左侧条目列表" onClick={() => setNavPinned(true)}><Icon name="list" size={13} />条目</button>}
                  <span className="pill">{CATS[cur.category].label}</span>
                  {(() => {
                    const sd = resolveKbSourceDisplay(cur.source_kind);
                    return sd ? <SourceBadge kind={sd.kind} label={sd.label} size={12} /> : null;
                  })()}
                  <span className={"kb-pol " + (POLICY_META[cur.policy]?.cls ?? "normal")} title={POLICY_META[cur.policy]?.tip}>{POLICY_META[cur.policy]?.label ?? "常规"}</span>
                  <span className="kb-path" title={cur.path}>{cur.api ? "导入于" : `${cur.path} ·`} {timeAgo(cur.updated_at)}</span>
                  <span className="spacer" />
                  {draft === null && !isReadOnlyEntry(cur) && cur.freshness.state !== "stale" && <FreshHint e={cur} onSet={() => setForm("meta")} />}
                  </div>
                  <div className="kb-h-row">
                  {draft === null ? <>
                    <button className="btn small" title="打开问答面板并附带当前文档" onClick={askCurrentDoc}><Icon name="spark" size={12} />问这篇</button>
                    {!isReadOnlyEntry(cur) && <><button className="btn small" onClick={() => setForm("meta")}>属性</button>
                    <button className="btn small" disabled={text === null} onClick={() => setDraft(text)}>编辑</button></>}
                  </> : <>
                    <button className="btn small" onClick={async () => { if (await leave()) setDraft(null); }}>取消</button>
                    <button className="btn small primary" disabled={busy || draft === text} onClick={() => act(async () => { await api.kbSave(pid, cur.path, draft, text ?? ""); setText(draft); setDraft(null); await load(); })}>保存</button>
                  </>}
                  <span className="spacer" />
                  {cur.tags.map((t) => <button key={t} className="kb-tag" onClick={() => setTag(tag === t ? "" : t)}>#{t}</button>)}
                  </div>
                </header>
              <article className="kb-doc">
                {cur.api && (
                  <div className="kb-api-h">
                    <h1>{cur.api.name || cur.api.path}</h1>
                    <p><MethodTag method={cur.api.method} /><code>{cur.api.path}</code></p>
                    <p className="muted small">所属模块：{cur.api.module}</p>
                  </div>
                )}
                {draft === null && !isReadOnlyEntry(cur) && cur.freshness.state === "stale" && <Fresh e={cur} busy={busy}
                  onVerify={() => act(async () => { await api.kbVerify(pid, cur.path); await load(); toast("已标记核对", "核对记录写在文档头部，记得随代码提交", "success"); })}
                  onDispatch={() => actions.go({ kind: "new", projectId: pid, prompt: `${cur.path} 写成之后，这些关联代码有改动：${cur.freshness.changed.join("、")}。请对照当前代码核对这篇文档，原位更新不一致的内容；如果没有不一致，说明核对结论即可，不要改代码。` })} />}
                {draft !== null ? <textarea className="kb-edit" aria-label="编辑文档" autoFocus spellCheck={false} value={draft} onChange={(e) => setDraft(e.target.value)} /> : text !== null && <Markdown text={cur.api ? body(text).replace(/^\s*# .*\n/, "") : body(text)} />}
              </article>
              </>
            )}
          </div>
          {qaOpen && curProject && (
            <KbQaPanel
              projectId={pid}
              projectName={curProject.name}
              extraProjectIds={extraProjectIds}
              envKey={effectiveEnvKey}
              entries={entries}
              currentEntry={cur}
              focusTick={qaFocusTick}
              onSelectDoc={reveal}
              onClose={() => setQaOpen(false)}
            />
          )}
          {!hideNav && <Splitter className="kb-split-nav" label="调整条目列表宽度" cssVar="--kb-nav-w" size={NAV} width={navW} onCommit={setNavW} limit={navLimit} />}
          {qaOpen && curProject && qaSplitter}
        </div>
      )}
      {(form === "new" || form === "meta") && <EntryForm entry={form === "meta" ? cur : undefined} roots={docs?.kb_roots ?? []} defaultRoot={rootFilter} onClose={() => setForm(null)} onSubmit={async (m) => {
        if (form === "meta" && cur) { await api.kbMeta(pid, cur.path, m); await load(); }
        else if (await leave()) { const p = await api.kbCreate(pid, m); setQuery(""); setCat("all"); setAttrs([]); setTag(""); setRootFilter(""); await load(p); toast("已新建条目", p, "success"); }
        setForm(null);
      }} />}
      {form === "team_new" && activeTeam?.connected && (
        <TeamKbDialog
          spaceId={activeTeam.space_id}
          onClose={() => setForm(null)}
          onSaved={async (savedPath) => {
            setForm(null);
            await api.hubKbPull(activeTeam.space_id).catch(() => {});
            await load(savedPath, false);
          }}
        />
      )}
    </div>
  );
}

function TeamKbDialog({
  spaceId,
  onClose,
  onSaved,
}: {
  spaceId: string;
  onClose: () => void;
  onSaved: (path: string) => Promise<void>;
}) {
  const [title, setTitle] = useState("");
  const [path, setPath] = useState("rules/team-guide.md");
  const [category, setCategory] = useState<KbCategory>("rule");
  const [tags, setTags] = useState("团队规范");
  const [content, setContent] = useState("# 团队公共规范\n\n- ");
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    if (!title.trim() || !path.trim() || !content.trim() || busy) return;
    setBusy(true);
    try {
      const res = await api.hub(
        "POST",
        "/api/kb/entries",
        {
          scope: "team",
          path: path.trim(),
          title: title.trim(),
          category,
          policy: ["rule", "sop"].includes(category) ? "priority" : "normal",
          tags: words(tags),
          content,
        },
        spaceId,
      );
      toast("已发布团队公共规范", res?.entry?.path ?? path, "success");
      await onSaved(res?.entry?.path ?? path);
    } catch (e) {
      toastError(e, "发布团队规范失败");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      title="发布团队公共规范（@team）"
      wide
      onClose={onClose}
      actions={
        <>
          <button className="btn" onClick={onClose}>取消</button>
          <button className="btn primary" disabled={busy || !title.trim() || !content.trim()} onClick={submit}>
            {busy ? "发布中…" : "发布至全团队"}
          </button>
        </>
      }
    >
      <p className="muted small" style={{ marginBottom: 8 }}>
        团队公共层对全团队成员只读可见，自动同步到本地镜像并参与派活注入与 AI 问答；系统会自动拦截疑似密钥内容。
      </p>
      <div className="team-form-grid">
        <label className="field">
          <span>标题</span>
          <input className="input" value={title} onChange={(e) => setTitle(e.target.value)} placeholder="如：统一接口错误码规范" />
        </label>
        <label className="field">
          <span>路径（自动归入 @team/）</span>
          <input className="input" value={path} onChange={(e) => setPath(e.target.value)} placeholder="rules/error-codes.md" />
        </label>
      </div>
      <div className="team-form-grid" style={{ marginTop: 8 }}>
        <label className="field">
          <span>分类</span>
          <Select
            block
            label="分类"
            value={category}
            onChange={(v) => setCategory(v as KbCategory)}
            options={CAT_KEYS.map((k) => ({ value: k, label: CATS[k].label }))}
          />
        </label>
        <label className="field">
          <span>标签</span>
          <input className="input" value={tags} onChange={(e) => setTags(e.target.value)} placeholder="逗号分隔" />
        </label>
      </div>
      <label className="field" style={{ marginTop: 8 }}>
        <span>Markdown 正文</span>
        <textarea className="input" rows={8} value={content} onChange={(e) => setContent(e.target.value)} />
      </label>
    </Dialog>
  );
}

/** 保鲜状态：一致时只占一行小字，需复核时给出原因与两种处理方式。 */
/** 保鲜状态并进标题行：未关联代码时可点开属性去填。 */
function FreshHint({ e, onSet }: { e: KbEntry; onSet: () => void }) {
  const st = e.freshness.state as Exclude<KbEntry["freshness"]["state"], "stale">;
  const why = st === "fresh" ? `关联 ${e.covers.length} 处代码，文档之后没有改动` : st === "unlinked" ? "在“属性”里填写关联代码后，可自动提醒更新" : "不是 git 仓库，或文档还没有提交记录";
  const body = <><span className={"dot " + (st === "fresh" ? "dot-ok" : "dot-n")} />{FRESH[st]}{st === "unlinked" && "（点击设置）"}</>;
  return st === "unlinked" ? <button type="button" className="kb-ok" title={why} onClick={onSet}>{body}</button> : <span className="kb-ok" title={why}>{body}</span>;
}

function Fresh({ e, busy, onVerify, onDispatch }: { e: KbEntry; busy: boolean; onVerify: () => void; onDispatch: () => void }) {
  const f = e.freshness;
  return (
    <div className="banner warn kb-stale">
      <Icon name="alert" />
      <span className="banner-t"><b>{ATTR_LABEL.stale}</b> 文档之后，关联代码有改动{e.inferred && "（关联由正文中的路径推断）"}
        <small>{f.changed.slice(0, 5).map((c) => <code key={c}>{c}</code>)}{f.changed.length > 5 && ` 等 ${f.changed.length} 个文件`}</small></span>
      <button className="btn small" disabled={busy} onClick={onVerify}>内容仍正确</button>
      <button className="btn small primary" onClick={onDispatch}>派活更新…</button>
    </div>
  );
}

function EntryForm({
  entry,
  roots,
  defaultRoot,
  onClose,
  onSubmit,
}: {
  entry?: KbEntry;
  roots: KbRoot[];
  defaultRoot: string;
  onClose: () => void;
  onSubmit: (m: { category: string; title: string; tags: string[]; covers: string[]; target_root?: string | null }) => Promise<void>;
}) {
  const [category, setCategory] = useState<KbCategory>(entry?.category ?? "decision");
  const [title, setTitle] = useState("");
  const [tags, setTags] = useState(entry?.tags.join("，") ?? "");
  const [covers, setCovers] = useState(entry?.covers.join("\n") ?? "");
  const [targetRoot, setTargetRoot] = useState(defaultRoot);
  const [busy, setBusy] = useState(false);
  const ok = !!entry || !!title.trim();
  const submit = async () => {
    if (!ok || busy) return;
    setBusy(true);
    try { await onSubmit({ category, title, tags: words(tags), covers: words(covers), target_root: targetRoot || null }); } catch (e) { toastError(e); } finally { setBusy(false); }
  };
  return (
    <Dialog title={entry ? `属性：${entry.title}` : "新建条目"} onClose={onClose} actions={<><button className="btn" onClick={onClose}>取消</button><button className="btn primary" disabled={!ok || busy} onClick={submit}>{entry ? "保存" : "按模板创建"}</button></>}>
      <div className="kb-cats" role="radiogroup" aria-label="分类">
        {CAT_KEYS.map((k) => (
          <button key={k} type="button" role="radio" aria-checked={category === k} className={category === k ? "on" : ""} onClick={() => setCategory(k)}>
            <Icon name={CATS[k].icon} /><b>{CATS[k].label}</b><small>{CATS[k].hint}</small>
          </button>
        ))}
      </div>
      {!entry && roots.length > 1 && (
        <label className="field">保存目录
          <Select
            label="保存目录"
            icon="folder"
            value={targetRoot}
            onChange={setTargetRoot}
            options={[
              { value: "", label: "自动（规范/操作规程存 .ai/，其余存 docs/）" },
              ...roots.map((r) => ({ value: r.path, label: `${r.path}/`, hint: r.kind === "ai" ? "AI 规范目录" : "文档目录" })),
            ]}
          />
        </label>
      )}
      {!entry && <label className="field">标题<input className="input" autoFocus value={title} onChange={(e) => setTitle(e.target.value)} onKeyDown={(e) => e.key === "Enter" && submit()} placeholder="一句话说清结论或主题" /></label>}
      <label className="field">标签<input className="input" value={tags} onChange={(e) => setTags(e.target.value)} placeholder="用逗号分隔，例如：登录，支付" /></label>
      <label className="field">关联代码<textarea className="input" rows={3} value={covers} onChange={(e) => setCovers(e.target.value)} placeholder={"每行一个文件或目录，例如：\nsrc/auth/session.ts"} /></label>
      <p className="muted small">关联代码改动而文档没有更新时，会标为{ATTR_LABEL.stale}。</p>
    </Dialog>
  );
}
