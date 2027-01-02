import { acceptanceOpen } from "../acceptance";
import { useBotTimes } from "./PrivateBots";
import { liveRace, openRace, raceOpen } from "../race";
import { sourceCaption, sourceOf, sourceShortLabel } from "../taskSource";
import { SourceMark } from "./SessionInfo";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { agentOf } from "../agent";
import { api, timeAgo, type Task } from "../api";
import { actions, activeSpaceOf, activeTeamOf, feishuEntryVisible, getState, localSpaceOf, onPulse, scopedProjectsOf, scopedTasksOf, toast, toastError, useStore, type View } from "../store";
import { LOCAL_SNAPSHOTS_ENABLED } from "../localSnapshots";
import { MULTI_DEVICE_SYNC_ENABLED } from "../multiDeviceSync";
import { layout, sideHidden, SIDE, useLayout } from "../layout";
import { groupTasksByProject, groupByActivity, recency, needsConfirmation, taskSignal, sidebarGitMark, collapsedGroupMark, NO_PROJECT, taskGroupPrefs, useTaskGroupPrefs } from "../taskGroups";
import { clock, useNow } from "../time";
import { AgentMark } from "./AgentMark";
import { Icon, type IconName } from "./Icon";
import { Menu, MenuItem } from "./Menu";
import { confirmDialog, promptDialog } from "./Modals";
import { openFeedbackDialog } from "./FeedbackDialog";
import { HOVER_CARD_ID, TaskHoverCard, useHoverCard } from "./TaskHoverCard";
import { Splitter } from "./Splitter";
import { NavLight, type NavTone } from "./Status";
import { SideToggle } from "./Toolbar";
import { NotificationBell } from "./NotificationCenter";
import { openSearch } from "../search";
import { linkCounts } from "../overview/linkModel";
import { reopenOnboardingWizard } from "../onboarding";
import { mentionLabel, mentionSourcesOf } from "../mentions";
import { detectIsMac, formatShortcutKeys } from "../shortcuts";
import { setSideSlot } from "../sideSlot";
import { beginTaskDrag } from "../splitDrag";
import { focusedSlot, orderedSlots } from "../splitLayout";

interface RowOpts { place?: boolean; pin?: boolean; /** 赛马里的第几路：标题只写「#1 Codex」，副行写改动量 */ lane?: number }
type Bucket = "pinned" | "active" | "done" | "archived";
const BUCKET_LABEL: Record<Bucket, string> = { pinned: "置顶", active: "进行中", done: "已结束", archived: "已归档" };
const ORDER: Bucket[] = ["pinned", "active", "done", "archived"];
const DONE_LIMIT = 8;
const MARK_DOT = { waiting: "dot-w", failed: "dot-r", unread: "dot-u" } as const;
const WORKSPACE_FOLD = "nav:workspace";

/** 快捷键提示：macOS 连写 ⌘1，其余平台写 Ctrl+1。 */
const hint = (key: string) => {
  const mac = detectIsMac(document.documentElement.dataset.os === "mac" ? "macos" : document.documentElement.dataset.os);
  return formatShortcutKeys(["Mod", key], mac).join(mac ? "" : "+");
};

const linkText = (connected: boolean) => (connected ? "团队中心已连接" : "团队中心未连接，需要重新连接");

/** 复刻 Hermesh `RowMark` 状态灯：等待=橙点，失败=红点，运行中=品牌蓝三点波浪，未读=品牌蓝点。 */
export function TaskLight({ signal }: { signal: string }) {
  const tip = signal === "未读" ? "刚完成，未查看" : signal;
  return <span className="task-light" role="img" aria-label={signal} title={tip}>{signal === "运行中" && <><i /><i /><i /></>}</span>;
}

/** 要人动手的状态写出文字；失败、运行中与未读只用状态灯，含义在悬停提示里。 */
const STATE_TEXT: Record<string, string> = { 待唤醒:"待唤醒", 等待回答:"等待回答", 连接中断:"连接中断", 等待审批: "待处理", 待处理: "待处理", 终止中: "终止中" };

function bucketOf(t: Task): Bucket {
  if (t.archived_at) return "archived";
  if (t.pinned) return "pinned";
  return t.status === "attention" || t.status === "active" ? "active" : "done";
}

/** 已完成条目默认只显示前几条，其余状态始终可见。 */
function capDone(list: Task[], expanded: boolean): Task[] {
  let done = 0;
  return expanded ? list : list.filter((t) => t.status !== "done" || !!t.archived_at || ++done <= DONE_LIMIT);
}

export function Sidebar() {
  const tasks = useStore(scopedTasksOf);
  const view = useStore((s) => s.view);
  const unread = useStore((s) => s.unread);
  const split = useStore((s) => s.split);
  /** 已在分屏中打开的任务 → 窗格序号 */
  const paneNo = useMemo(() => new Map(orderedSlots(split).flatMap((s, i) => (s.content.kind === "task" ? [[s.content.id, i + 1] as const] : []))), [split]);
  /** 焦点格还没选会话 */
  const picking = !!split && focusedSlot(split).content.kind === "picker";
  const projects = useStore(scopedProjectsOf);
  const allProjects = useStore((s) => s.projects);
  const activeSpace = useStore(activeSpaceOf);
  const activeTeam = useStore(activeTeamOf);
  const localSpace = useStore(localSpaceOf);
  const hubSpaces = useStore((s) => s.hubSpaces);
  const [spaceMenuOpen, setSpaceMenuOpen] = useState(false);
  const spaceBtnRef = useRef<HTMLButtonElement>(null);
  const [moreOpen, setMoreOpen] = useState(false);
  const moreBtnRef = useRef<HTMLButtonElement>(null);
  const [showArchived, setShowArchived] = useState(false);
  /** 已展开全部「已完成」的分组：状态视图为 "done"，项目视图为项目键 */
  const [doneExpanded, setDoneExpanded] = useState<ReadonlySet<string>>(new Set());
  const { by, collapsed, newest, metadata } = useTaskGroupPrefs();
  const [groupMenuOpen, setGroupMenuOpen] = useState(false);
  const groupBtnRef = useRef<HTMLButtonElement>(null);
  const [menu, setMenu] = useState<{ task: Task; x: number; y: number } | null>(null);
  const [filter, setFilter] = useState("");
  const [searching, setSearching] = useState(false);
  const briefs = useStore((s) => s.briefs);
  const timings = useBotTimes(Object.values(briefs).some(b=>b.engine?.startsWith("bot:")));
  const races = useStore((s) => s.races);
  const [raceFolded, setRaceFolded] = useState<ReadonlySet<string>>(new Set());
  const gitMarks = useStore((s) => s.gitMarks);
  const liveMap = useStore((s) => s.live);
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const deviceId = useStore((s) => s.deviceId);
  const allMentions = useStore((s) => s.feishuMentions);
  const visibleProjects = useStore(scopedProjectsOf);
  const mentions = useMemo(() => mentionSourcesOf(allMentions, visibleProjects), [allMentions, visibleProjects]);
  const mentionCount = mentions.reduce((n, m) => n + m.count, 0);
  /** 有待处理时直达所在项目的 @我 列表；当前项目就有则不切换 */
  const openFeishu = () => {
    if (!mentions.length) return actions.go({ kind: "feishu" });
    const last = localStorage.getItem("dp.feishuProject");
    const projectId = (mentions.find((m) => m.project_id === last) ?? mentions[0]).project_id;
    actions.go({ kind: "feishu", projectId, mentions: true, at: Date.now() });
  };
  const now = useNow(tasks.some((t) => t.status === "active" && !t.archived_at && liveMap[t.id]?.progress?.stage !== "stopping"));
  const diffTotals = useStore((s) => s.diffTotals);
  // 只为未读的已完成任务和赛马各路取增删行数，看过的普通任务不再占位
  const freshIds = tasks.filter((t) => !t.archived_at && briefs[t.id]?.exec_device === deviceId && ((t.status === "done" && unread[t.id]) || !!liveRace(races?.[t.id])))
    .map((t) => `${t.id}@${t.last_activity_at}`).join(",");
  useEffect(() => {
    if (freshIds) void actions.fetchDiffTotals(freshIds.split(",").map((x) => x.slice(0, x.lastIndexOf("@"))));
  }, [freshIds]);
  // 多设备同步入口暂隐藏；重新启用后仅在出错或有冲突时于底部提示
  const [syncIssue, setSyncIssue] = useState<string | null>(null);
  useEffect(() => {
    if (!MULTI_DEVICE_SYNC_ENABLED) return;
    let on = true;
    const check = () => api.syncStatus().then((st) => {
      if (on) setSyncIssue(!st?.enabled ? null : st.conflicts?.length ? `${st.conflicts.length} 项同步冲突` : st.last_error ? "多设备同步失败" : null);
    }).catch(() => {});
    void check();
    const off = onPulse((p) => { if (p.kind === "sync") void check(); });
    return () => { on = false; off(); };
  }, []);
  const hidden = useLayout(sideHidden);
  const peek = useLayout((l) => l.peek);
  const hover = useHoverCard();
  const gone = hidden && !peek;
  useEffect(() => { if (gone) hover.hide(); }, [gone, hover.hide]);
  // 窗口回到前台时刷新本机 Git 交付状态，及时反映终端里的 push / merge
  useEffect(() => {
    const onFocus = () => actions.refreshGitMarks();
    window.addEventListener("focus", onFocus);
    return () => window.removeEventListener("focus", onFocus);
  }, []);
  // 条目换组或删除后原节点已移除，卡片随之消失
  const hovered = hover.target?.el.isConnected ? tasks.find((t) => t.id === hover.target!.id) : undefined;

  const query = filter.trim().toLowerCase();
  const matched = useMemo(() => (query ? tasks.filter((t) => t.title.toLowerCase().includes(query)) : tasks), [tasks, query]);
  const groups = useMemo(() => {
    const g: Record<Bucket, Task[]> = { pinned: [], active: [], done: [], archived: [] };
    for (const t of matched) g[bucketOf(t)].push(t);
    // 进行中按创建时间（防心跳抖动），其余按最近活跃；等人处理的始终排在进行中最前
    const waits = (t: Task) => Number(t.status === "attention");
    for (const [b, list] of Object.entries(g)) list.sort((a, c) =>
      (b === "active" ? waits(c) - waits(a) : 0) || (newest ? -1 : 1) * (recency(a) - recency(c)));
    return g;
  }, [matched, newest]);
  const spaceId = activeSpace?.id;
  const sections = useMemo(() => {
    if (by === "status") return [];
    const visible = showArchived ? matched : matched.filter((t) => !t.archived_at);
    if (by === "project") return groupTasksByProject(visible, allProjects, spaceId, newest);
    return groupByActivity(visible, newest, by === "agent"
      ? (t) => agentOf(briefs[t.id], agents)?.name ?? "暂无会话" : undefined);
  }, [by, matched, showArchived, allProjects, spaceId, newest, briefs, agents]);

  const isSel = (v: View) => v.kind === view.kind && !(v.kind === "team" && view.kind === "team" && view.connect);
  const nav = (v: View, label: string, icon: IconName, key?: string, light?: { tone: NavTone; label: string } | null) => (
    <button className={"nav" + (isSel(v) ? " sel" : "")} aria-current={isSel(v) ? "page" : undefined} onClick={() => actions.go(v)}>
      <Icon name={icon} />
      <span className="nav-l">{label}</span>
      {light && <NavLight {...light} />}
      {key && <span className="nav-k" aria-hidden="true">{hint(key)}</span>}
    </button>
  );
  const inTeam = activeSpace?.kind === "team";
  const mentionTodo = mentionCount > 0 && (
    <button className="nav-todo" title={`${mentionLabel(mentions)}\n点击在搜索面板中逐条处理`} aria-label={mentionLabel(mentions)} onClick={() => openSearch("feishu")}>
      <span className="dot nl-attention" aria-hidden="true" />{mentionCount > 99 ? "99+" : mentionCount}
    </button>
  );
  const showFeishu = useStore(feishuEntryVisible) || mentionCount > 0 || view.kind === "feishu";
  const feishuRow = showFeishu && (
    <div className="nav-row">
      <button className={"nav" + (view.kind === "feishu" ? " sel" : "")} aria-current={view.kind === "feishu" ? "page" : undefined}
        title={mentionCount ? `${mentionLabel(mentions)}\n点击查看待处理列表` : undefined} onClick={openFeishu}>
        <Icon name="link" />
        <span className="nav-l">飞书文档</span>
        {!mentionCount && <span className="nav-k" aria-hidden="true">{hint("4")}</span>}
      </button>
      {mentionTodo}
    </div>
  );
  /** 个人空间：低频入口收进「更多」 */
  const moreRow = (
    <button ref={moreBtnRef} type="button" className={"nav" + (view.kind === "capsules" ? " sel" : "")} aria-haspopup="menu" aria-expanded={moreOpen} onClick={() => setMoreOpen(true)}>
      <Icon name="more" />
      <span className="nav-l">更多</span>
    </button>
  );
  /** 「工作区」分组：收起后仍保留当前页面与有待处理的入口 */
  const wsOpen = !collapsed.has(WORKSPACE_FOLD);
  const wsShown = (v: View) => wsOpen || isSel(v);
  // 设置分类接管侧栏，工作台内容只隐藏不卸载，返回时滚动位置还在
  const inSettings = view.kind === "settings";
  const lastView = useRef<View>({ kind: "new" });
  useEffect(() => { if (view.kind !== "settings") lastView.current = view; }, [view]);
  const live = tasks.filter((t) => !t.archived_at);
  /** 一个未归档任务都没有时，分组标题、筛选与排序都不显示，只留一句引导 */
  const noTasks = live.length === 0 && !query;
  const confirming = live.filter((t) => needsConfirmation(t, briefs[t.id])).length;
  const unreadCount = live.filter((t) => unread[t.id]).length;
  const runningCount = live.filter((t) => t.status === "active").length;
  /** 概览只亮一盏灯，按紧急程度取：需注意 > 未读 > 运行 */
  const overviewLight = confirming ? { tone: "attention" as const, label: `${confirming} 个任务等待你确认` }
    : unreadCount ? { tone: "unread" as const, label: `${unreadCount} 个任务有未读结果` }
    : runningCount ? { tone: "running" as const, label: `${runningCount} 个任务运行中` } : null;
  // 其他空间的任务不在下方列表里，在切换器上提示：待确认 > 运行中
  const allTasks = useStore((s) => s.tasks);
  const spaceCounts = useMemo(() => {
    const by = new Map<string, Task[]>();
    for (const t of allTasks) by.set(t.space_id, [...(by.get(t.space_id) ?? []), t]);
    return new Map([...by].map(([id, list]) => [id, linkCounts(list, briefs)]));
  }, [allTasks, briefs]);
  const elsewhere = [localSpace?.id, ...hubSpaces.map((h) => h.space_id)].filter((id) => id && id !== activeSpace?.id).map((id) => spaceCounts.get(id!));
  const elseWaiting = elsewhere.reduce((n, c) => n + (c?.waiting ?? 0), 0);
  const elseRunning = elsewhere.reduce((n, c) => n + (c?.running ?? 0), 0);
  const elseLabel = [elseWaiting && `${elseWaiting} 个任务等待你确认`, elseRunning && `${elseRunning} 个任务运行中`].filter(Boolean).join("，");
  const spaceItem = (id: string, name: string, dot?: ReactNode) => {
    const c = spaceCounts.get(id);
    return <span className="space-menu-item"><span>{name}</span>{c && (c.waiting > 0 || c.running > 0) && <span className="space-menu-n">{c.label}</span>}{dot}</span>;
  };
  const projectName = (id: string | null) => id && (projects.find((p) => p.id === id || p.merged_ids?.includes(id)) ??
    allProjects.find((p) => p.id === id || p.merged_ids?.includes(id)))?.name;

  const placeOf = (t: Task) => (t.scratch ? "临时会话" : projectName(t.project_id) ?? "独立任务");
  /** 项目 · 执行设备。已按项目分组时不重复项目名；Agent 在悬浮卡里展示 */
  const whereOf = (t: Task, withPlace: boolean) => {
    const d = briefs[t.id]?.exec_device;
    return [withPlace ? placeOf(t) : null, d && (d === deviceId ? "本机" : devices[d] ?? "其他设备")].filter(Boolean).join(" · ") || "暂无会话";
  };
  const archive = async (t: Task) => {
    hover.hide();
    try {
      const res = await (t.archived_at ? api.taskUnarchive(t.id) : api.taskArchive(t.id));
      toast(t.archived_at ? "已恢复会话" : "已归档", res.note ?? t.title, t.archived_at ? "success" : "info");
    } catch (e) {
      toastError(e);
    }
  };

  const row = (t: Task, { place = true, pin, lane }: RowOpts) => {
    const taskLive = liveMap[t.id];
    const brief = briefs[t.id];
    const timing = timings[t.id];
    const signal = timing?.frozen ? "终止中" : timing?.lease && timing.lease < now ? "连接中断" : taskSignal(t, brief, taskLive) ?? (!t.archived_at && unread[t.id] ? "未读" : null);
    const gitMark = gitMarks[t.id];
    const gitBadge = sidebarGitMark(signal, !t.archived_at && !!unread[t.id], gitMark);
    const isRemote = !!brief?.exec_device && !!deviceId && brief.exec_device !== deviceId;
    const origin = sourceOf(t, brief?.source);
    const frozenAt = timing?.frozen ?? (signal === "连接中断" && timing?.lease ? timing.lease-180000 : signal === "终止中" ? (taskLive?.progress?.frozenAt ?? now) : now);
    const diff = lane || (signal === "未读" && t.status === "done") ? diffTotals[t.id] : undefined;
    const changes = diff && diff.additions + diff.deletions > 0
      ? <span className="row-diff" title={lane ? "改动行数" : "未查看的改动"}><b className="add">+{diff.additions.toLocaleString()}</b> <b className="del">−{diff.deletions.toLocaleString()}</b></span> : null;
    const elapsedStart = brief?.started_at ?? (signal === "终止中" ? (taskLive?.progress?.startedAt ?? t.created_at) : null);
    return (
      <div
        key={t.id}
        className={"row" + (view.kind === "task" && view.id === t.id ? " sel" : "") + (signal === "运行中" ? " running" : "") + (t.archived_at ? " arch" : "") + (metadata ? "" : " slim") + (menu?.task.id === t.id ? " menu-open" : "")}
        role="button"
        tabIndex={0}
        aria-describedby={hovered?.id === t.id ? HOVER_CARD_ID : undefined}
        onClick={(e) => { hover.hide(); if (e.altKey) openBeside(t.id); else actions.go({ kind: "task", id: t.id }); }}
        onMouseDown={(e) => { if (e.button === 1) e.preventDefault(); }}
        onAuxClick={(e) => { if (e.button === 1) { hover.hide(); openBeside(t.id); } }}
        onPointerDown={(e) => beginTaskDrag(e, t, hover.hide)}
        onPointerEnter={(e) => { if (e.pointerType !== "touch" && !menu) hover.show(t.id, e.currentTarget); }}
        onPointerLeave={hover.leave}
        onKeyUp={(e) => { if (e.key === "Tab") hover.show(t.id, e.currentTarget, true); }}
        onBlur={hover.leave}
        onKeyDown={(e) => { if (e.key === "Enter" && e.target === e.currentTarget) actions.go({ kind: "task", id: t.id }); }}
        onContextMenu={(e) => {
          e.preventDefault();
          hover.hide();
          setMenu({ task: t, x: e.clientX, y: e.clientY });
        }}
      >
        <div className="row-top">
          {brief?.engine && <span className="row-agent" title={agentOf(brief, agents)?.name}><AgentMark engine={brief.engine} name={agentOf(brief, agents)?.name} /></span>}
          <div className="row-t">
            {pin && <Icon name="pin" size={12} className="row-pin" role="img" aria-hidden={undefined} aria-label="已置顶" />}
            <span className="row-tx">{lane ? `#${lane} ${agentOf(brief, agents)?.name ?? "未知 Agent"}` : t.title}</span>
          </div>
          <div className="row-ind">
            {paneNo.has(t.id) && <span className={"row-pane" + (view.kind === "task" && view.id === t.id ? " on" : "")} role="img" aria-label={`已在第 ${paneNo.get(t.id)} 格打开`} title={`已在第 ${paneNo.get(t.id)} 格打开`}>{paneNo.get(t.id)}</span>}
            {signal ? <>{STATE_TEXT[signal] && <span className={"row-st" + (signal === "终止中" ? " idle" : "")} aria-hidden="true">{STATE_TEXT[signal]}</span>}<TaskLight signal={signal} /></>
              : gitBadge === "merged" ? (
                <span className="gmark merged" role="img" aria-label="已合并" title={gitMark?.target_ref ? `已合并至 ${gitMark.target_ref}` : "已合并"}>
                  <Icon name="merge" size={14} />
                </span>
              )
              : gitBadge === "pushed" ? (
                <span className="gmark pushed" role="img" aria-label="已推送" title="已提交并推送">
                  <Icon name="gitPushed" size={14} />
                </span>
              )
              : !t.archived_at && t.status === "stopped" ? <><span className="row-st idle" aria-hidden="true">已停止</span><span className="task-ring" role="img" aria-label="已停止" title="已停止" /></>
              : t.archived_at ? <Icon name="archive" size={13} className="row-done" role="img" aria-hidden={undefined} aria-label="已归档" /> : null}
          </div>
        </div>
        {metadata && <div className={"row-bot" + (brief?.engine ? " in" : "")}>
          <div className="row-s">
            {lane && changes ? changes : (
              <>
                <span className="row-place">{whereOf(t, place)}</span>
                {origin && origin.kind !== "desktop" && (
                  <>
                    <span className="row-origin-sep" aria-hidden="true">·</span>
                    <span
                      className="row-origin"
                      title={origin.kind === "private_bot" && origin.name?.trim() ? `来自 ${origin.name.trim()}` : sourceCaption(origin)}
                    >
                      <SourceMark source={origin} />
                      <span className="row-origin-name">{sourceShortLabel(origin)}</span>
                    </span>
                  </>
                )}
              </>
            )}
          </div>
          {isRemote && (
            <span className="row-remote" role="img" aria-label="在其他设备执行" title="在其他设备执行">
              <Icon name="cloud" size={13} />
            </span>
          )}
          {!lane && changes}
          <time>
            {signal === "终止中" || signal === "连接中断"
              ? (elapsedStart ? clock(Math.max(0, frozenAt - elapsedStart)) : timeAgo(t.last_activity_at))
              : signal === "运行中" && brief?.started_at
                ? clock(Math.max(0, now - brief.started_at))
                : timeAgo(t.last_activity_at)}
          </time>
        </div>}
        <div className="row-acts">
          {signal !== "运行中" && signal !== "终止中" && <button type="button" className="btn icon ghost" tabIndex={-1} title={t.archived_at ? "恢复会话" : "归档"} aria-label={t.archived_at ? "恢复会话" : "归档"}
            onClick={(e) => { e.stopPropagation(); archive(t); }}><Icon name="archive" size={15} /></button>}
          <button type="button" className="btn icon ghost" tabIndex={-1} title="更多操作" aria-label="更多操作" aria-haspopup="menu"
            onClick={(e) => { e.stopPropagation(); hover.hide(); const r = e.currentTarget.getBoundingClientRect(); setMenu({ task: t, x: r.left, y: r.bottom + 4 }); }}><Icon name="more" size={15} /></button>
        </div>
      </div>
    );
  };
  /** 同场赛马的任务收在一个组头下，点组头并排打开整场。 */
  const rows = (list: Task[], opts: (t: Task) => RowOpts) => {
    const seen = new Set<string>();
    return list.map((t) => {
      const lane = liveRace(races?.[t.id]);
      const mates = lane ? list.filter((x) => races[x.id]?.race_id === lane.race_id) : [];
      if (!lane || mates.length < 2) return row(t, opts(t));
      if (seen.has(lane.race_id)) return null;
      seen.add(lane.race_id);
      const folded = !query && raceFolded.has(lane.race_id);
      const running = mates.filter((x) => x.status === "active").length;
      return (
        <div key={"race:" + lane.race_id} className="race-group" role="group" aria-label={`赛马：${lane.title}`}>
          <div className="race-group-h">
            <button type="button" className="race-group-fold" aria-expanded={!folded} aria-label={folded ? "展开参赛方案" : "收起参赛方案"} onClick={() => setRaceFolded((s) => { const n = new Set(s); if (!n.delete(lane.race_id)) n.add(lane.race_id); return n; })}><Icon name="chevron" size={12} className="sec-chev" /></button>
            <button type="button" className="race-group-t" title="并排查看全部方案" onClick={() => { hover.hide(); void openRace(lane.race_id); }}>
              <Icon name="flag" size={12} /><span>赛马：{lane.title}</span>
              <small>{running > 0 ? `${mates.length - running}/${mates.length}` : lane.status === "all_failed" ? <span className="race-failed">全部失败</span> : raceOpen(lane.status) ? "待选优" : lane.status === "merged" ? "已选定" : `${mates.length} 路`}</small>
            </button>
          </div>
          {!folded && <div className="race-group-b">{[...mates].sort((a, b) => races[a.id].ordinal - races[b.id].ordinal).map((x) => row(x, { ...opts(x), lane: races[x.id].ordinal }))}</div>}
        </div>
      );
    });
  };
  const moreDone = (key: string, list: Task[]) => {
    const extra = list.length - capDone(list, false).length;
    const open = doneExpanded.has(key);
    return extra > 0 && (
      <button className="side-more" onClick={() => setDoneExpanded((s) => { const n = new Set(s); if (!n.delete(key)) n.add(key); return n; })}>
        {open ? "收起" : `显示更多（${extra}）`}
      </button>
    );
  };

  const spaceIcon = <span className="space-sw-ic"><Icon name={inTeam ? "team" : "device"} size={13} />
    {inTeam && <span className={"dot " + (activeTeam?.connected ? "dot-ok" : "dot-w")} role="img" aria-label={linkText(!!activeTeam?.connected)} title={linkText(!!activeTeam?.connected)} />}</span>;

  return (
    <aside className={"side" + (hidden ? (peek ? " peek glass" : " gone") : "") + (inSettings ? " in-settings" : "")} inert={gone}>
      {inSettings && !gone && (
        <div className="side-settings">
          <button type="button" className="nav side-back" onClick={() => actions.go(lastView.current)}>
            <Icon name="chevron" size={14} /><span className="nav-l">返回工作台</span>
          </button>
          <div ref={setSideSlot} />
        </div>
      )}
      <div className="side-drag" data-tauri-drag-region>
        <SideToggle />
        <span className="side-brand">Miaomo</span>
        <div className="side-head-acts">
          <NotificationBell />
          <button className="btn icon ghost side-search" title={`搜索（${hint("K")}）`} aria-label="搜索" onClick={() => openSearch()}><Icon name="search" /></button>
        </div>
      </div>
      <div className="side-top" inert={inSettings}>
        <div className="nav-list">
          <button className={"nav" + (view.kind === "new" && !picking ? " sel" : "")} onClick={() => actions.go({ kind: "new" })}>
            <Icon name="plus" />
            <span className="nav-l">新任务</span>
            <span className="nav-k" aria-hidden="true">{hint("N")}</span>
          </button>
          {nav({ kind: "overview" }, "概览", "overview", "1", overviewLight)}
          {nav({ kind: "rooms" }, "群聊", "chat")}
          <div className="side-group" role="group" aria-label="工作区">
            <button type="button" className="sec-h clickable" aria-expanded={wsOpen} onClick={() => taskGroupPrefs.toggle(WORKSPACE_FOLD)}>
              <Icon name="chevron" size={12} className="sec-chev" />工作区
            </button>
            {wsShown({ kind: "git" }) && nav({ kind: "git" }, "代码与分支", "branch", "2")}
            {wsShown({ kind: "docs" }) && nav({ kind: "docs" }, "项目知识库", "book", "3")}
            {(wsShown({ kind: "feishu" }) || mentionCount > 0) && feishuRow}
            {wsShown({ kind: "capsules" }) && (inTeam ? nav({ kind: "capsules" }, "协作胶囊", "relay", "5") : (LOCAL_SNAPSHOTS_ENABLED ? moreRow : null))}
            {inTeam && wsShown({ kind: "team" }) && nav({ kind: "team" }, "团队管理", "team")}
          </div>
        </div>
        <div className="side-tasks">
          {!searching ? <div className="side-label">任务</div> : <label className="side-filter">
            <Icon name="search" size={14} />
            <input autoFocus placeholder="筛选任务" aria-label="筛选任务" value={filter} onKeyDown={(e) => { if (e.key === "Escape") { setFilter(""); setSearching(false); } }} onChange={(e) => setFilter(e.target.value)} />
            {filter && <button aria-label="清空筛选" onClick={() => setFilter("")}><Icon name="x" size={12} /></button>}
          </label>}
          {!noTasks && <>
          <button className={"btn icon ghost side-filter-btn" + (searching ? " on" : "")} title="筛选任务" aria-label="筛选任务" aria-expanded={searching} onClick={() => { setFilter(""); setSearching(!searching); }}><Icon name="filter" /></button>
          <button ref={groupBtnRef} className="btn icon ghost side-by" title="分组与排序" aria-label="任务分组与排序" aria-haspopup="menu" aria-expanded={groupMenuOpen} onClick={() => setGroupMenuOpen(true)}>
            <Icon name="chevUD" />
          </button>
          </>}
        </div>
      </div>
      <div className="side-scroll" inert={inSettings} onScroll={hover.hide}>
        {noTasks && <div className="side-empty"><b>还没有任务</b><span>按 {hint("N")} 新建，进度和结果都会列在这里。</span></div>}
        {by !== "status" && sections.length === 0 && !noTasks && <div className="sec-empty">{query ? "没有匹配的任务" : "暂无任务"}</div>}
        {sections.map((g) => {
          // 筛选时展开全部命中的组，不改动记住的折叠状态
          const open = !!query || !collapsed.has(g.key);
          const groupMark = !open ? collapsedGroupMark(g.tasks, briefs, unread, liveMap) : null;
          return (
            <div key={g.key} className="sec sec-proj">
              <button className="sec-h clickable" aria-expanded={open} disabled={!!query} title={[g.name, ...g.badges].join(" · ")} onClick={() => { hover.hide(); taskGroupPrefs.toggle(g.key); }}>
                <Icon name="chevron" size={12} className="sec-chev" />
                <span className="sec-name">{g.name}</span><span className="sec-n" title={`共 ${g.tasks.length} 个任务`}>{g.tasks.length}</span>
                {g.badges.map((x) => <span key={x} className="opt-badge">{x}</span>)}
                <span className="sec-stat">
                  {groupMark && (
                    <span
                      className={"dot " + MARK_DOT[groupMark.kind]}
                      role="img"
                      aria-label={groupMark.label}
                      title={groupMark.label}
                    />
                  )}
                  {g.running > 0 && <span className="sec-run" role="img" aria-label={`${g.running} 个运行中`} title={`${g.running} 个运行中`}><span className="run-dots"><i /><i /><i /></span>{g.running}</span>}
                </span>
              </button>
              {open && rows(capDone(g.tasks, doneExpanded.has(g.key)), (t) => ({ place: by !== "project" || g.key === NO_PROJECT, pin: t.pinned && !t.archived_at }))}
              {open && moreDone(g.key, g.tasks)}
            </div>
          );
        })}
        {by === "status" && ORDER.map((b) => {
          const list = groups[b];
          if (b === "archived" && !showArchived) return null;
          if (list.length === 0) return null;
          const key = "status:" + b;
          const open = !!query || !collapsed.has(key);
          const mark = open ? null : collapsedGroupMark(list, briefs, unread, liveMap);
          const shown = b === "done" ? capDone(list, doneExpanded.has(b)) : list;
          return (
            <div key={b} className="sec">
              <button className="sec-h clickable" aria-expanded={open} disabled={!!query} aria-label={BUCKET_LABEL[b]}
                onClick={() => { hover.hide(); taskGroupPrefs.toggle(key); }}>
                <Icon name="chevron" size={12} className="sec-chev" /><span className="sec-name">{BUCKET_LABEL[b]}</span><span className="sec-n">{list.length}</span>
                <span className="sec-stat">
                  {mark && <span className={"dot " + MARK_DOT[mark.kind]} role="img" aria-label={mark.label} title={mark.label} />}
                </span>
              </button>
              {open && rows(shown, () => ({}))}
              {open && b === "done" && moreDone(b, list)}
            </div>
          );
        })}
        {(showArchived || groups.archived.length > 0) && <button className="side-more archived" onClick={() => setShowArchived(!showArchived)}>
          {showArchived ? "隐藏已归档" : `显示已归档${groups.archived.length ? `（${groups.archived.length}）` : ""}`}
        </button>}
      </div>
      <div className="side-foot" inert={inSettings}>
        {MULTI_DEVICE_SYNC_ENABLED && syncIssue && <button type="button" className="nav side-sync" onClick={() => actions.go({ kind: "settings", pane: "sync" })}>
          <Icon name="alert" /><span className="nav-l">{syncIssue}</span><span className="nav-k">查看</span>
        </button>}
        <button
          ref={spaceBtnRef}
          type="button"
          className="space-sw"
          aria-haspopup="menu"
          aria-expanded={spaceMenuOpen}
          title={inTeam ? `当前团队：${activeSpace?.name}，点击切换空间或打开设置` : "个人空间，点击切换空间或打开设置"}
          onClick={() => { hover.hide(); setSpaceMenuOpen((v) => !v); }}
        >
          {spaceIcon}
          <span className="space-sw-name">{activeSpace?.name ?? "个人空间"}</span>
          {elseLabel && <span className={"dot " + (elseWaiting ? "dot-w" : "dot-u")} role="img" aria-label={`其他空间：${elseLabel}`} title={`其他空间：${elseLabel}`} />}
          <Icon name="chevronDown" size={13} className="space-sw-chev" />
        </button>
      </div>
      {hovered && <TaskHoverCard task={hovered} el={hover.target!.el} project={placeOf(hovered)} now={now} onEnter={hover.keep} onLeave={hover.leave} />}
      {menu && <TaskMenu {...menu} onClose={() => setMenu(null)} />}
      {groupMenuOpen && groupBtnRef.current && (
        <Menu anchor={{ el: groupBtnRef.current, align: "right" }} onClose={() => setGroupMenuOpen(false)}>
          <div className="menu-caption">分组</div>
          {([["status", "按状态分组"], ["project", "按项目分组"], ["agent", "按 Agent 分组"], ["date", "按日期分组"]] as const).map(([k, label]) => (
            <MenuItem key={k} checked={by === k} icon={k === "project" ? "folder" : k === "agent" ? "spark" : k === "date" ? "clock" : "list"} onClick={() => { setGroupMenuOpen(false); hover.hide(); taskGroupPrefs.setBy(k); }}>{label}</MenuItem>
          ))}
          <hr />
          <div className="menu-caption">排序</div>
          {[true, false].map((value) => (
            <MenuItem key={String(value)} checked={newest === value} icon={value ? "arrowDown" : "arrowUp"}
              onClick={() => { taskGroupPrefs.setNewest(value); setGroupMenuOpen(false); }}>
              {value ? "最新在前" : "最早在前"}
            </MenuItem>
          ))}
          <hr />
          <button role="menuitemcheckbox" aria-checked={metadata} onClick={() => taskGroupPrefs.setMetadata(!metadata)}>
            <Icon name="list" />显示元数据<span className="meta-toggle" />
          </button>
        </Menu>
      )}
      {LOCAL_SNAPSHOTS_ENABLED && moreOpen && moreBtnRef.current && (
        <Menu anchor={{ el: moreBtnRef.current, minWidth: moreBtnRef.current.offsetWidth }} onClose={() => setMoreOpen(false)}>
          <MenuItem icon="relay" kbd={hint("5")} onClick={() => { setMoreOpen(false); actions.go({ kind: "capsules" }); }}>本机快照</MenuItem>
        </Menu>
      )}
      {spaceMenuOpen && spaceBtnRef.current && (
        <Menu anchor={{ el: spaceBtnRef.current, minWidth: spaceBtnRef.current.offsetWidth }} onClose={() => setSpaceMenuOpen(false)}>
          <div className="space-card">
            {spaceIcon}
            <span><b>{activeSpace?.name ?? "个人空间"}</b>
              <small>{inTeam ? (activeTeam?.connected ? "团队空间 · 已连接" : "团队空间 · 未连接") : "只在本机，不依赖服务器"}</small></span>
          </div>
          <hr />
          {localSpace && (
            <MenuItem
              icon="device" checked={activeSpace?.id === localSpace.id}
              onClick={() => {
                setSpaceMenuOpen(false);
                actions.selectSpace(localSpace.id);
              }}
            >
              {spaceItem(localSpace.id, "个人空间")}
            </MenuItem>
          )}
          {hubSpaces.length > 0 && <hr />}
          {hubSpaces.map((hs) => (
            <MenuItem
              key={hs.space_id}
              icon="team" checked={activeSpace?.id === hs.space_id}
              onClick={() => {
                setSpaceMenuOpen(false);
                actions.selectSpace(hs.space_id);
              }}
            >
              {spaceItem(hs.space_id, hs.name, <span className={"dot " + (hs.connected ? "dot-ok" : "dot-w")} role="img" aria-label={linkText(hs.connected)} title={linkText(hs.connected)} />)}
            </MenuItem>
          ))}
          <hr />
          <MenuItem
            icon="plus"
            onClick={() => {
              setSpaceMenuOpen(false);
              actions.enterNewTeamConnect();
            }}
          >
            加入或部署团队…
          </MenuItem>
          <hr />
          <MenuItem
            icon="shield"
            onClick={() => {
              setSpaceMenuOpen(false);
              actions.go({ kind: "settings", pane: "env_check" });
            }}
          >
            环境自检中心…
          </MenuItem>
          <MenuItem
            icon="spark"
            onClick={() => {
              setSpaceMenuOpen(false);
              reopenOnboardingWizard();
            }}
          >
            首次使用向导…
          </MenuItem>
          <MenuItem
            icon="info"
            onClick={() => {
              setSpaceMenuOpen(false);
              const curTaskId = view.kind === "task" ? view.id : undefined;
              openFeedbackDialog(curTaskId ? { taskId: curTaskId } : undefined);
            }}
          >
            反馈与诊断…
          </MenuItem>
          <MenuItem icon="gear" kbd={hint(",")} onClick={() => { setSpaceMenuOpen(false); actions.go({ kind: "settings" }); }}>设置…</MenuItem>
        </Menu>
      )}
    </aside>
  );
}

/** 在当前窗格右侧并排打开任务。 */
function openBeside(id: string, dir: "right" | "down" = "right") {
  if (actions.splitOpen({ kind: "task", id }, dir)) void actions.loadDetail(id);
}

function TaskMenu({ task, x, y, onClose }: { task: Task; x: number; y: number; onClose: () => void }) {
  const run = (f: () => Promise<unknown>) => async () => {
    onClose();
    try {
      await f();
    } catch (e) {
      toastError(e);
    }
  };
  return (
    <Menu anchor={{ x, y }} onClose={onClose}>
        <MenuItem icon="columns" onClick={() => { onClose(); openBeside(task.id); }}>在右侧分屏打开</MenuItem>
        <MenuItem icon="columns" onClick={() => { onClose(); openBeside(task.id, "down"); }}>在下方分屏打开</MenuItem>
        <hr />
        <MenuItem icon="pin" onClick={run(() => api.updateTask(task.id, { op: "pin", pinned: !task.pinned }))}>{task.pinned ? "取消置顶" : "置顶"}</MenuItem>
        <MenuItem
          icon="pencil"
          onClick={run(async () => {
            const title = await promptDialog("重命名任务", task.title);
            if (title) await api.updateTask(task.id, { op: "rename", title });
          })}
        >
          重命名…
        </MenuItem>
        {task.status !== "done" && <MenuItem icon="checkCircle" onClick={run(async () => {
          if (acceptanceOpen(getState().briefs?.[task.id]?.acceptance)) { toast("还有未通过核验项", "请在任务页处理未通过项，或选择「先收下，保留未完成项」", "warn"); return; }
          await api.updateTask(task.id, { op: "status", status: "done" });
        })}>标记完成</MenuItem>}
        <MenuItem
          icon="archive"
          onClick={run(async () => {
            if (!task.archived_at) {
              const res = await api.taskArchive(task.id);
              toast("已归档", res.note ?? task.title, "info");
            } else {
              const res = await api.taskUnarchive(task.id);
              toast("已恢复会话", res.note ?? task.title, "success");
            }
          })}
        >
          {task.archived_at ? "恢复会话" : "归档"}
        </MenuItem>
        <hr />
        <MenuItem
          icon="trash"
          danger
          onClick={run(async () => {
            const msg = task.scratch ? "关闭临时会话将删除其临时目录与全部记录，确定？" : "删除任务？隔离工作区若无未提交改动会一并释放（分支保留）。";
            if (!(await confirmDialog(task.scratch ? "关闭临时会话" : "删除任务", msg, { danger: true, okText: task.scratch ? "关闭并清理" : "删除" }))) return;
            const kept = await api.deleteTask(task.id);
            if (kept) toast("已删除任务", kept, "warn");
          })}
        >
          {task.scratch ? "关闭并清理…" : "删除…"}
        </MenuItem>
    </Menu>
  );
}

/** 左栏拖拽手柄。 */
export function SideResizer() {
  const width = useLayout((l) => l.width);
  const hidden = useLayout(sideHidden);
  if (hidden) return null;
  return <Splitter label="调整侧栏宽度" cssVar="--side-w" size={SIDE} width={width} onCommit={layout.setWidth} />;
}
