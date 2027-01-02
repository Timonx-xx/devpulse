import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { agentDisplayName } from "../agent";
import { api, errText, timeAgo, type ContributedCommandView, type FeishuItem, type KbCategory, type StoreItem, type CapsuleItem, type TaskGlance } from "../api";
import { CAPSULE_CATEGORIES, categoryLabel } from "../capsuleCategory";
import { projectOptions } from "../projects";
import {
  NO_FILTERS, PERIODS, SOURCES, STATUSES, capsuleHit, docHit, feishuHit, searchGroups, snapshotHit, storeHit, taskHit,
  type SearchFilters, type SearchHit, type SearchSource,
} from "../search";
import { detectIsMac } from "../shortcuts";
import { actions, activeTeamOf, scopedProjectsOf, scopedTasksOf, toast, toastError, useStore } from "../store";
import { mentionSourcesOf } from "../mentions";
import { acceptanceStatus } from "../acceptance";
import { sidebarGitMark, taskSignal } from "../taskGroups";
import { STATUS_LABEL as CAPSULE_LABEL, loadLocalCapsules } from "../pages/CapsulesPage";
import { LOCAL_SNAPSHOTS_ENABLED } from "../localSnapshots";
import { AgentMark } from "./AgentMark";
import { Icon, type IconName } from "./Icon";
import { Select } from "./Select";
import { FeishuLogo, isFeishuSourceKind, resolveCapsuleSourceDisplay } from "./SourceBadge";
import { STATUS_TEXT } from "./Status";
import { exportTaskFlow } from "./ExportDialog";
import { plainText } from "../progress";

/** 「全部」视图里每组最多显示的条数，完整列表切到对应来源查看。 */
const PREVIEW = { task: 30, capsule: 6, feishu: 6, doc: 6, store: 6 } satisfies Record<SearchSource, number>;
const LIST_MAX = 200;
/** 未选项目时知识库检索的项目数上限（按任务最近活跃排序）。 */
const DOC_PROJECTS = 8;
const DOC_LABEL: Partial<Record<KbCategory, string>> = { rule: "规范", sop: "SOP", decision: "决策", architecture: "架构", pitfall: "避坑", contract: "契约", guide: "指南" };
const ICON: Record<SearchSource, IconName> = { task: "list", capsule: "relay", feishu: "link", doc: "book", store: "layers" };
/** 输入这些词时，结果顶部给出直达「设置 → 飞书」的命令。 */
const FEISHU_CMD = /飞书|feishu|lark|绑定|诊断|体检/i;
const EXPORT_CMD = /^\s*(导出|export|markdown|md$)/i;
const KIND: Record<string, string> = { rule: "规则", skill: "技能", mcp: "MCP", plugin: "插件" };

/** 读取一个来源；失败时保留空结果并给出说明，不影响其他来源。 */
function useSource<T>(load: () => Promise<T[]>, deps: unknown[]) {
  const [state, set] = useState<{ list: T[]; error: string | null; loading: boolean }>({ list: [], error: null, loading: true });
  useEffect(() => {
    let live = true;
    set((s) => ({ ...s, loading: true }));
    load().then((list) => { if (live) set({ list, error: null, loading: false }); }, (e) => { if (live) set({ list: [], error: errText(e), loading: false }); });
    return () => { live = false; };
  }, deps);
  return state;
}

export function SearchPanel({ source, onClose }: { source?: SearchSource; onClose: () => void }) {
  const tasks = useStore(scopedTasksOf);
  const projects = useStore(scopedProjectsOf);
  const briefs = useStore((s) => s.briefs);
  const gitMarks = useStore((s) => s.gitMarks);
  const unread = useStore((s) => s.unread);
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const deviceId = useStore((s) => s.deviceId);
  const mentions = useStore((s) => s.feishuMentions);
  const team = useStore(activeTeamOf);
  const space = team?.connected ? team.space_id : null;
  const me: string | null = team?.user?.id ?? null;

  const [query, setQuery] = useState("");
  const [f, setF] = useState<SearchFilters>({ ...NO_FILTERS, source: source ?? "" });
  const [picked, setPicked] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const patch = (p: Partial<SearchFilters>) => { setF((x) => ({ ...x, ...p })); input.current?.focus(); };
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const deviceName = (id?: string) => (id ? devices[id] ?? (id === deviceId ? "本机" : "其他设备") : "暂无会话");
  const projectOf = (id: string | null) => (id ? projects.find((p) => p.id === id || p.merged_ids?.includes(id)) : undefined);

  // 已打开时从别处再次唤起（如点黄灯），切到对应来源
  useEffect(() => { if (source) setF({ ...NO_FILTERS, source }); }, [source]);

  const capsules = useSource<CapsuleItem>(async () => {
    if (!space) return [];
    const boxes = await Promise.all(["pool", "inbox", "outbox"].map((b) => api.hub("GET", `/api/capsules?box=${b}`, undefined, space)));
    // 多人协作需求单独取；旧团队中心不支持时忽略
    boxes.push(await api.hub("GET", "/api/capsules?box=collab", undefined, space).catch(() => null));
    return [...new Map(boxes.flatMap((r): CapsuleItem[] => r?.capsules ?? []).map((c) => [c.id, c])).values()];
  }, [space]);
  const snapshots = useMemo(() => (LOCAL_SNAPSHOTS_ENABLED ? loadLocalCapsules() : []), []);
  const sources = useMemo(() => mentionSourcesOf(mentions, projects), [mentions, projects]);
  const feishu = useSource<FeishuItem>(async () => {
    const ids = [...new Set(sources.map((s) => s.project_id))];
    const all = (await Promise.all(ids.map((id) => api.feishuListItems(id)))).flat();
    return all.filter((i) => i.status === "open" && i.mentioned_me && !i.source_closed);
  }, [sources]);
  const store = useSource<StoreItem>(async () => {
    if (!space) return [];
    const all: StoreItem[] = [];
    for (let offset = 0; ;) {
      const r = await api.hub("GET", `/api/store/items?offset=${offset}`, undefined, space);
      all.push(...(r?.items ?? []));
      if (!r?.has_more) return all.filter((i) => i.status === "listed");
      offset = r.next_offset;
    }
  }, [space]);

  const [term, setTerm] = useState("");
  useEffect(() => {
    const t = setTimeout(() => setTerm(query.trim()), 250);
    return () => clearTimeout(t);
  }, [query]);
  const docProjects = useMemo(() => {
    if (f.project) return projects.filter((p) => p.id === f.project);
    const at = (id: string) => Math.max(0, ...tasks.filter((t) => t.project_id === id).map((t) => t.last_activity_at));
    return projects.map((p) => [at(p.id), p] as const).sort((a, b) => b[0] - a[0]).slice(0, DOC_PROJECTS).map((x) => x[1]);
  }, [projects, f.project, tasks.length]);
  const docs = useSource<SearchHit>(async () => {
    if (!term) return [];
    const per = await Promise.allSettled(docProjects.map(async (p) => ((await api.kbSearch(p.id, term)) ?? []).map((h) => docHit(h, p))));
    if (per.length && per.every((r) => r.status === "rejected")) throw (per[0] as PromiseRejectedResult).reason;
    return per.flatMap((r) => (r.status === "fulfilled" ? r.value : []));
  }, [term, docProjects]);

  const hits = useMemo<SearchHit[]>(() => [
    ...tasks.map((t) => taskHit(t, briefs[t.id], { project: projectOf, agents, unread: !!unread[t.id] })),
    ...capsules.list.map((c) => capsuleHit(c, me, projects)),
    ...snapshots.map(snapshotHit),
    ...feishu.list.map((i) => feishuHit(i, projectOf(i.project_id)?.name ?? "", sources.find((s) => s.binding_id === i.binding_id)?.title ?? "")),
    ...(query.trim() ? docs.list : []),
    ...store.list.map((i) => storeHit(i, me, projects)),
  ], [tasks, briefs, unread, agents, projects, capsules.list, snapshots, feishu.list, sources, docs.list, store.list, me, query]);

  const groups = useMemo(() => searchGroups(hits, query, f), [hits, query, f]);
  const shown = groups.map((g) => ({ ...g, visible: g.hits.slice(0, f.source ? LIST_MAX : PREVIEW[g.key]) }));
  const flat = shown.flatMap((g) => g.visible);
  const total = groups.reduce((n, g) => n + g.hits.length, 0);
  const at = Math.max(0, flat.findIndex((h) => h.key === picked));
  const current = flat[at] as SearchHit | undefined;
  const loading = capsules.loading || feishu.loading || store.loading || docs.loading || query.trim() !== term;
  const feishuCmd = !f.source && FEISHU_CMD.test(query);
  const pluginCmds = useSource<ContributedCommandView>(
    () => (api.pluginsListCommands?.(f.project || null) ?? Promise.resolve([])).then((r) => (Array.isArray(r) ? r : []), () => []),
    [f.project],
  );
  const matchedPluginCmds = useMemo(() => {
    if (f.source) return [];
    const q = query.trim().replace(/^>\s*/, "").toLowerCase();
    if (!q && !query.trim().startsWith(">")) return [];
    return pluginCmds.list.filter(
      (c) => !q || `${c.title} ${c.plugin_name} ${c.command_id} ${c.plugin_slug}`.toLowerCase().includes(q),
    );
  }, [pluginCmds.list, query, f.source]);
  const runPluginCmd = async (c: ContributedCommandView) => {
    onClose();
    try {
      const r = await api.pluginsExecuteCommand(c.plugin_slug, c.command_id, f.project || null);
      const msg = typeof r?.message === "string" ? r.message : `已执行 ${c.plugin_name}`;
      toast(c.title, msg, "success");
    } catch (e) {
      toastError(e, `执行插件命令「${c.title}」失败`);
    }
  };
  // 在任务页唤起时，可直接导出当前会话
  const here = useStore((s) => (s.view.kind === "task" ? s.view.id : null));
  const exportCmd = !!here && !f.source && EXPORT_CMD.test(query);
  const runExport = () => { onClose(); void exportTaskFlow(here!); };
  const openFeishuSetup = () => { onClose(); actions.go({ kind: "settings", pane: "feishu", at: Date.now() }); };
  const failed = ([["协作胶囊", capsules.error], ["飞书待处理", feishu.error], ["知识库", docs.error], ["共享中心", store.error]] as const).filter(([, e]) => e);

  // 与侧栏同一口径：零提交分支没有标记，工作区有改动时为 dirty，都不算已合并
  const isMerged = (h: SearchHit) => h.ref.source === "task" && gitMarks[h.ref.task.id]?.state === "merged";

  useEffect(() => { list.current?.querySelector("[aria-selected=true]")?.scrollIntoView?.({ block: "nearest" }); }, [current?.key]);

  const open = (h: SearchHit) => {
    const r = h.ref;
    onClose();
    if (r.source === "task") actions.go({ kind: "task", id: r.task.id });
    else if (r.source === "capsule") actions.go({ kind: "capsules", hubId: r.hub?.id, localId: LOCAL_SNAPSHOTS_ENABLED ? r.local?.id : undefined, at: Date.now() });
    else if (r.source === "feishu") actions.go({ kind: "feishu", projectId: r.item.project_id, mentions: true, itemId: r.item.id, at: Date.now() });
    else if (r.source === "doc") actions.go({ kind: "docs", projectId: r.projectId, path: r.hit.path });
    else actions.go({ kind: "team", storeItem: r.item.id, at: Date.now() });
  };
  const fork = async (id: string) => {
    setBusy(true);
    try {
      const d = await api.taskFork(id);
      await actions.loadDetail(d.task.id);
      onClose();
      actions.go({ kind: "task", id: d.task.id });
      toast("已分叉会话", "原会话未提交的改动不会带过来。", "success");
    } catch (e) {
      toastError(e, "分叉会话失败");
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    input.current?.focus();
    return () => { if (!document.activeElement || document.activeElement === document.body) prev?.focus?.({ preventScroll: true }); };
  }, []);
  // 挂在窗口上：焦点落在筛选器或按钮上时方向键与 Esc 仍然可用（下拉菜单打开时由菜单先处理）
  const [filtersOpen, setFiltersOpen] = useState<boolean | null>(null);
  const onKey = (e: KeyboardEvent) => {
    if (e.isComposing) return;
    if (e.key === "Escape") { e.preventDefault(); onClose(); return; }
    const step = { ArrowDown: 1, ArrowUp: -1, PageDown: 8, PageUp: -8 }[e.key];
    if (step && flat.length) {
      e.preventDefault();
      const next = Math.abs(step) === 1 ? (at + step + flat.length) % flat.length : Math.max(0, Math.min(flat.length - 1, at + step));
      setPicked(flat[next].key);
    } else if (e.key === "Enter" && feishuCmd && !picked && !(e.target instanceof HTMLButtonElement)) {
      e.preventDefault();
      openFeishuSetup();
    } else if (e.key === "Enter" && exportCmd && !picked && !(e.target instanceof HTMLButtonElement)) {
      e.preventDefault();
      runExport();
    } else if (e.key === "Enter" && current && !(e.target instanceof HTMLButtonElement)) {
      e.preventDefault();
      open(current);
    }
  };
  const key = useRef(onKey);
  key.current = onKey;
  useEffect(() => {
    const h = (e: KeyboardEvent) => key.current(e);
    window.addEventListener("keydown", h);
    return () => window.removeEventListener("keydown", h);
  }, []);

  const row = (h: SearchHit) => {
    const r = h.ref;
    const signal = r.source === "task" ? taskSignal(r.task, briefs[r.task.id]) : null;
    const gitMark = r.source === "task" ? gitMarks[r.task.id] : undefined;
    const gitBadge = r.source === "task"
      ? sidebarGitMark(signal, false, gitMark)
      : null;
    const dotCls = signal === "执行失败" ? "fail"
      : h.status === "running" ? "run"
      : (h.mine && h.status === "todo") ? "wait"
      : r.source === "task" && h.archived ? "arch"
      : null;
    const chip = r.source === "capsule" ? (r.hub ? CAPSULE_LABEL[r.hub.status] ?? r.hub.status : null)
      : r.source === "doc" ? DOC_LABEL[r.hit.category!] : r.source === "store" ? KIND[r.item.kind] : null;
    const side = r.source === "task" ? deviceName(h.device) : r.source === "capsule" ? categoryLabel(h.category) : r.source === "feishu" ? r.item.table_name : r.source === "doc" ? r.hit.path : r.item.author_name;
    return (
      <div key={h.key} id={"sp-" + h.key} role="option" aria-selected={h.key === current?.key} className="sp-row"
        onClick={() => { setPicked(h.key); input.current?.focus(); }} onDoubleClick={() => open(h)}>
        <span className="sp-ic">
          {h.engine ? (
            <AgentMark engine={h.engine} />
          ) : r.source === "feishu" ? (
            <FeishuLogo size={16} title="飞书" />
          ) : r.source === "capsule" && r.hub && resolveCapsuleSourceDisplay(r.hub).isFeishu ? (
            <FeishuLogo size={16} title={resolveCapsuleSourceDisplay(r.hub).label} />
          ) : r.source === "doc" && isFeishuSourceKind((r.hit as { source_kind?: string }).source_kind) ? (
            <FeishuLogo size={16} title="飞书沉淀" />
          ) : (
            <Icon name={ICON[r.source]} size={16} />
          )}
          {dotCls && <i className={"sp-dot " + dotCls} />}
        </span>
        <span className="sp-main">
          <span className="sp-t"><b>{h.title}</b>{signal === "运行中" && <em className="sp-run">运行中</em>}{signal && signal !== "运行中" && <em className="sp-todo">{signal}</em>}{chip && <em>{chip}</em>}{h.archived && <em>已归档</em>}</span>
          <span className="sp-s">{[h.project, side].filter(Boolean).join(" · ")}</span>
        </span>
        <span className="sp-r">
          {gitBadge === "merged" && (
            <span className="gmark merged" role="img" aria-label="分支已合并" title={gitMark?.target_ref ? `已合并至 ${gitMark.target_ref}` : "已合并"}>
              <Icon name="merge" size={14} />
            </span>
          )}
          {gitBadge === "pushed" && (
            <span className="gmark pushed" role="img" aria-label="已推送" title="已提交并推送">
              <Icon name="gitPushed" size={14} />
            </span>
          )}
          {h.at !== null && <time>{timeAgo(h.at)}</time>}
        </span>
      </div>
    );
  };

  const mac = detectIsMac(document.documentElement.dataset.os === "mac" ? "macos" : document.documentElement.dataset.os);
  const dirty = JSON.stringify({ ...f, source: "" }) !== JSON.stringify(NO_FILTERS);
  const showFilters = filtersOpen ?? dirty;   // 带着筛选条件打开时直接展开
  const engines = [...new Set(hits.map((h) => h.engine).filter((x): x is string => !!x))];
  const machines = [...new Set(hits.map((h) => h.device).filter((x): x is string => !!x))];

  return createPortal(
    <div className="scrim sp-scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="sp glass" role="dialog" aria-modal="true" aria-label="全局搜索">
        <div className="sp-q">
          <Icon name="search" size={17} />
          <input ref={input} value={query} onChange={(e) => { setQuery(e.target.value); setPicked(null); }} placeholder="搜索任务、项目、分支、Agent、胶囊或文档" aria-label="全局搜索"
            role="combobox" aria-expanded="true" aria-controls="sp-list" aria-activedescendant={current ? "sp-" + current.key : undefined} spellCheck={false} />
          <button className={"btn icon ghost sp-more-f" + (showFilters ? " on" : "")} title="筛选" aria-label="筛选" aria-expanded={showFilters} onClick={() => setFiltersOpen(!showFilters)}><Icon name="sliders" />{dirty && <i className="dot nl-unread" />}</button>
          {query && <button className="btn icon ghost" aria-label="清空" onClick={() => { setQuery(""); input.current?.focus(); }}><Icon name="x" size={14} /></button>}
        </div>
        <div className="sp-tabs" role="group" aria-label="来源">
          {[{ key: "" as const, label: "全部" }, ...SOURCES].map((s) => <button key={s.key} className={f.source === s.key ? "on" : ""} aria-pressed={f.source === s.key} onClick={() => { setPicked(null); patch({ source: s.key }); }}>{s.label}</button>)}
        </div>
        {showFilters && <div className="sp-f">
          <Select label="项目" icon="folder" value={f.project} onChange={(project) => patch({ project })} options={[{ value: "", label: "全部项目" }, ...projectOptions(projects)]} />
          <Select label="Agent" value={f.agent} onChange={(agent) => patch({ agent })} options={[{ value: "", label: "全部 Agent" }, ...engines.map((e) => ({ value: e, label: agentDisplayName(e, agents) }))]} />
          <Select label="环境" icon="device" value={f.device} onChange={(device) => patch({ device })} options={[{ value: "", label: "全部环境" }, ...machines.map((d) => ({ value: d, label: deviceName(d) }))]} />
          <Select label="状态" value={f.status} onChange={(v) => patch({ status: v as SearchFilters["status"] })} options={STATUSES} />
          <Select label="时间" value={f.period} onChange={(period) => patch({ period })} options={PERIODS} />
          <Select label="胶囊类别" value={f.category} onChange={(category) => patch({ category })} options={[{ value: "", label: "全部类别" }, ...CAPSULE_CATEGORIES.map((c) => ({ value: c.key, label: c.label }))]} />
          <label title="等你处理的任务、你收发的胶囊、@你或指派给你的飞书事项、你上架的条目"><input type="checkbox" checked={f.mine} onChange={(e) => patch({ mine: e.target.checked })} />只看与我相关</label>
          <label><input type="checkbox" checked={f.archived} onChange={(e) => patch({ archived: e.target.checked })} />包含已归档</label>
          {dirty && <button className="link small" onClick={() => patch({ ...NO_FILTERS, source: f.source })}>清除筛选</button>}
        </div>}
        <div className="sp-b">
          <div ref={list} id="sp-list" className="sp-list" role="listbox" aria-label="搜索结果">
            {exportCmd && (
              <button type="button" className="sp-row sp-cmd" onClick={runExport}>
                <span className="sp-ic"><Icon name="file" size={16} /></span>
                <span className="sp-main"><span className="sp-t"><b>导出当前会话为 Markdown…</b></span><span className="sp-s">选择内容并预览后复制或保存</span></span>
                {!picked && <kbd>Enter</kbd>}
              </button>
            )}
            {feishuCmd && (
              <button type="button" className="sp-row sp-cmd" onClick={openFeishuSetup}>
                <span className="sp-ic"><FeishuLogo size={16} title="飞书" /></span>
                <span className="sp-main"><span className="sp-t"><b>飞书绑定与诊断</b></span><span className="sp-s">设置 → 飞书</span></span>
                {!picked && <kbd>Enter</kbd>}
              </button>
            )}
            {matchedPluginCmds.map((c) => (
              <button key={`${c.plugin_slug}:${c.command_id}`} type="button" className="sp-row sp-cmd" onClick={() => void runPluginCmd(c)}>
                <span className="sp-ic"><Icon name="cpu" size={16} /></span>
                <span className="sp-main"><span className="sp-t"><b>{c.title}</b><em>插件命令</em></span><span className="sp-s">{c.plugin_name} · {c.command_id}</span></span>
              </button>
            ))}
            {shown.map((g) => (
              <div key={g.key} role="group" aria-label={g.label}>
                <div className="sp-h"><span>{g.label}</span><span>{g.hits.length}</span></div>
                {g.visible.map(row)}
                {g.hits.length > g.visible.length && (f.source
                  ? <div className="sp-more">只显示前 {LIST_MAX} 项，请缩小范围</div>
                  : <button className="sp-more" onClick={() => patch({ source: g.key })}>查看全部 {g.hits.length} 项</button>)}
              </div>
            ))}
            {!flat.length && <div className="sp-none">{loading ? "搜索中…" : f.source === "doc" && !query.trim() ? "输入关键词检索知识库" : f.source === "feishu" && !query.trim() && !dirty ? "没有待处理的飞书事项" : "没有匹配的结果"}</div>}
          </div>
          <div className="sp-p">{current && <Preview hit={current} merged={isMerged(current)} deviceName={deviceName} busy={busy} onOpen={() => open(current)} onFork={fork} />}</div>
        </div>
        <div className="sp-k">
          <span><kbd>↑</kbd><kbd>↓</kbd>选择</span><span><kbd>Enter</kbd>打开</span><span><kbd>Esc</kbd>关闭</span><span><kbd>{mac ? "⌘K" : "Ctrl+K"}</kbd>开关面板</span>
          <span className="spacer" />
          {failed.length > 0 && <span className="sp-warn" title={failed.map(([n, e]) => `${n}：${e}`).join("\n")}>{failed.map(([n]) => n).join("、")}暂时读不到</span>}
          {!f.project && projects.length > DOC_PROJECTS && !!query.trim() && (!f.source || f.source === "doc") && <span title="选定项目后可检索该项目的全部文档">知识库只检索最近活跃的 {DOC_PROJECTS} 个项目</span>}
          <span role="status">{loading ? "搜索中 · " : ""}{total} 项结果</span>
        </div>
      </div>
    </div>,
    document.body,
  );
}

function Preview({ hit, merged, deviceName, busy, onOpen, onFork }: {
  hit: SearchHit; merged: boolean; deviceName: (id?: string) => string; busy: boolean; onOpen: () => void; onFork: (id: string) => void;
}) {
  const r = hit.ref;
  const taskId = r.source === "task" ? r.task.id : null;
  const brief = useStore((s) => (taskId ? s.briefs[taskId] : undefined));
  const deviceId = useStore((s) => s.deviceId);
  const local = !!brief && brief.exec_device === deviceId;
  const [glance, setGlance] = useState<{ id: string; value: TaskGlance | null } | null>(null);
  useEffect(() => {
    if (!taskId || !local) return;
    let live = true;
    // 快速翻动列表时不为每一项都读一次工作区
    const t = setTimeout(() => api.taskGlance(taskId).then((value) => { if (live) setGlance({ id: taskId, value }); }, () => {}), 120);
    return () => { live = false; clearTimeout(t); };
  }, [taskId, local]);
  const g = glance?.id === taskId ? glance.value : null;
  const branch = g?.branch ?? brief?.branch;

  let status = "", tone = "", body: string | null = null, label = "打开";
  let facts: [string, ReactNode][] = [["项目", hit.project]];
  if (r.source === "task") {
    status = r.task.archived_at ? "已归档" : acceptanceStatus(brief?.acceptance, r.task.status)?.label ?? taskSignal(r.task, brief) ?? STATUS_TEXT[r.task.status];
    tone = hit.archived ? "" : hit.status ?? "";
    body = brief?.turn_status === "failed" ? brief.failure_message : null;
    facts.push(["环境", deviceName(hit.device)], ["活跃", `${timeAgo(r.task.last_activity_at)}${brief ? ` · ${brief.turns} 轮` : ""}`]);
    label = "打开任务";
  } else if (r.source === "capsule") {
    const c = r.hub;
    status = c ? CAPSULE_LABEL[c.status] ?? c.status : "本机快照";
    tone = hit.status ?? "";
    body = c?.body ?? r.local?.body ?? null;
    facts.push(["类别", categoryLabel(hit.category) ?? "未分类"]);
    if (c) facts.push(["发起人", c.from_name], ["接收人", c.to_name ?? "待认领"]);
    facts.push(["更新", timeAgo(hit.at!)]);
    label = c ? "打开胶囊" : "打开快照";
  } else if (r.source === "feishu") {
    const reason = r.item.raw_meta?.mention_reason;
    status = "待处理"; tone = "todo"; body = r.item.content;
    facts.push(["来源", r.item.table_name ?? "飞书文档"], ["原因", typeof reason === "string" ? reason : "@我 / 指派给我"], ["更新", timeAgo(hit.at!)]);
    label = "打开飞书条目";
  } else if (r.source === "doc") {
    status = DOC_LABEL[r.hit.category!] ?? "文档"; body = r.hit.snippet;
    facts.push(["路径", r.hit.path]);
    if (r.hit.line) facts.push(["命中", `第 ${r.hit.line} 行`]);
    label = "打开文档";
  } else {
    status = KIND[r.item.kind]; body = r.item.summary;
    facts = [["范围", hit.project], ["作者", r.item.author_name], ["版本", `v${r.item.latest_version}`], ["更新", timeAgo(hit.at!)]];
    label = "查看详情";
  }
  const text = body ? (r.source === "task" ? body : plainText(body)).slice(0, 600) : "";
  return (
    <>
      <div className="sp-pt">{hit.title}</div>
      <span className={"sp-st" + (tone === "todo" ? " wait" : tone === "running" ? " run" : "")}>{status}</span>
      {r.source === "task" && branch && (
        <div className="sp-br">
          <div><Icon name={merged ? "merge" : "branch"} size={14} /><b>{merged ? "分支已合并" : "工作分支"}</b>
            {g && (g.additions > 0 || g.deletions > 0) && <span><i className="add">+{g.additions}</i> <i className="del">−{g.deletions}</i></span>}</div>
          <code title={branch}>{branch}</code>
        </div>
      )}
      <dl>{facts.map(([k, v]) => <div key={k}><dt>{k}</dt><dd title={typeof v === "string" ? v : undefined}>{v}</dd></div>)}</dl>
      {text && <p className="sp-text">{text}</p>}
      <div className="sp-acts">
        <button className="btn primary" onClick={onOpen}>{label}</button>
        {r.source === "task" && local && !!brief && brief.turns > 0 && brief.turn_status !== "queued" && !(brief.turns === 1 && brief.turn_status === "running")
          && <button className="btn" disabled={busy} title="从这个会话的上下文开出一个新会话" onClick={() => onFork(r.task.id)}>{busy ? "分叉中…" : "分叉会话"}</button>}
      </div>
    </>
  );
}
