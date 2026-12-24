import { AgentMark } from "./AgentMark";
import { sourceOf } from "../taskSource";
import { ProjectDot, SourceMark } from "./SessionInfo";
import { useEffect, useMemo, useRef, useState } from "react";
import { agentOf } from "../agent";
import { api, timeAgo, type Task } from "../api";
import { actions, activeSpaceOf, activeTeamOf, localSpaceOf, scopedProjectsOf, scopedTasksOf, toast, toastError, useStore, type View } from "../store";
import { layout, sideHidden, SIDE, useLayout } from "../layout";
import { groupTasksByProject, groupByActivity, recency, needsConfirmation, taskSignal, NO_PROJECT, taskGroupPrefs, useTaskGroupPrefs } from "../taskGroups";
import { clock, useNow } from "../time";
import { Icon, type IconName } from "./Icon";
import { Menu, MenuItem } from "./Menu";
import { confirmDialog, promptDialog } from "./Modals";
import { openFeedbackDialog } from "./FeedbackDialog";
import { HOVER_CARD_ID, TaskHoverCard, useHoverCard } from "./TaskHoverCard";
import { Splitter } from "./Splitter";
import { SideToggle } from "./Toolbar";

type Bucket = "pinned" | "attention" | "active" | "stopped" | "done" | "archived";
const BUCKET_LABEL: Record<Bucket, string> = { pinned: "置顶", attention: "待处理", active: "进行中", stopped: "已停止", done: "已完成", archived: "已归档" };
const ORDER: Bucket[] = ["pinned", "attention", "active", "stopped", "done", "archived"];
const DONE_LIMIT = 8;

function bucketOf(t: Task): Bucket {
  if (t.archived_at) return "archived";
  if (t.pinned) return "pinned";
  return t.status;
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
  const projects = useStore(scopedProjectsOf);
  const allProjects = useStore((s) => s.projects);
  const activeSpace = useStore(activeSpaceOf);
  const activeTeam = useStore(activeTeamOf);
  const localSpace = useStore(localSpaceOf);
  const hubSpaces = useStore((s) => s.hubSpaces);
  const [spaceMenuOpen, setSpaceMenuOpen] = useState(false);
  const spaceBtnRef = useRef<HTMLButtonElement>(null);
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
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const deviceId = useStore((s) => s.deviceId);
  const feishuMentions = useStore((s) => s.feishuMentions);
  const hasUpdate = useStore((s) => Boolean(s.updateCheck?.has_update));
  const now = useNow(tasks.some((t) => t.status === "active" && !t.archived_at));
  const hidden = useLayout(sideHidden);
  const peek = useLayout((l) => l.peek);
  const hover = useHoverCard();
  const gone = hidden && !peek;
  useEffect(() => { if (gone) hover.hide(); }, [gone, hover.hide]);
  useEffect(() => {
    const onFocusSearch = () => {
      if (hidden && !peek) layout.toggleSide();
      setSearching(true);
    };
    window.addEventListener("dp-focus-task-search", onFocusSearch);
    return () => window.removeEventListener("dp-focus-task-search", onFocusSearch);
  }, [hidden, peek]);
  // 条目换组或删除后原节点已移除，卡片随之消失
  const hovered = hover.target?.el.isConnected ? tasks.find((t) => t.id === hover.target!.id) : undefined;

  const query = filter.trim().toLowerCase();
  const matched = useMemo(() => (query ? tasks.filter((t) => t.title.toLowerCase().includes(query)) : tasks), [tasks, query]);
  const groups = useMemo(() => {
    const g: Record<Bucket, Task[]> = { pinned: [], attention: [], active: [], stopped: [], done: [], archived: [] };
    for (const t of matched) g[bucketOf(t)].push(t);
    // 进行中按创建时间（防心跳抖动），其余按最近活跃
    for (const list of Object.values(g)) list.sort((a, b) => (newest ? -1 : 1) * (recency(a) - recency(b)));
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
  const nav = (v: View, label: string, icon: IconName, dot?: boolean) => (
    <button className={"nav" + (isSel(v) ? " sel" : "")} aria-current={isSel(v) ? "page" : undefined} onClick={() => actions.go(v)}>
      <Icon name={icon} />
      <span className="nav-l">{label}</span>
      {dot && <span className="dot dot-w" />}
    </button>
  );
  const inTeam = activeSpace?.kind === "team";
  const projectName = (id: string | null) => id && (projects.find((p) => p.id === id || p.merged_ids?.includes(id)) ??
    allProjects.find((p) => p.id === id || p.merged_ids?.includes(id)))?.name;

  const placeOf = (t: Task) => (t.scratch ? "临时会话" : projectName(t.project_id) ?? "独立任务");
  /** 处理 agent + 项目名；在其他设备上执行时附设备名。已按项目分组时不重复项目名 */
  const whereOf = (t: Task, withPlace: boolean) => {
    const d = briefs[t.id]?.exec_device;
    return [by !== "agent" && agentOf(briefs[t.id], agents)?.name, withPlace ? placeOf(t) : null, d && d !== deviceId ? devices[d] ?? "其他设备" : null].filter(Boolean).join(" · ") || "暂无会话";
  };

  const row = (t: Task, { tag, place = true, pin }: { tag?: string | false; place?: boolean; pin?: boolean }) => {
    const signal = taskSignal(t, briefs[t.id]) ?? (!t.archived_at && unread[t.id] ? "未读" : null);
    return (
      <div
        key={t.id}
        className={"row" + (view.kind === "task" && view.id === t.id ? " sel" : "")}
        role="button"
        tabIndex={0}
        aria-describedby={hovered?.id === t.id ? HOVER_CARD_ID : undefined}
        onClick={() => { hover.hide(); actions.go({ kind: "task", id: t.id }); }}
        onPointerEnter={(e) => { if (e.pointerType !== "touch" && !menu) hover.show(t.id, e.currentTarget); }}
        onPointerLeave={hover.leave}
        onKeyUp={(e) => { if (e.key === "Tab") hover.show(t.id, e.currentTarget, true); }}
        onBlur={hover.leave}
        onKeyDown={(e) => { if (e.key === "Enter") actions.go({ kind: "task", id: t.id }); }}
        onContextMenu={(e) => {
          e.preventDefault();
          hover.hide();
          setMenu({ task: t, x: e.clientX, y: e.clientY });
        }}
      >
        <div className="row-main">
          <div className="row-t">
            {pin && <Icon name="pin" size={12} className="row-pin" role="img" aria-hidden={undefined} aria-label="已置顶" />}
            {t.title}
          </div>
          {metadata && <div className="row-s">
            <SourceMark source={sourceOf(t, briefs[t.id]?.source)} /><AgentMark engine={briefs[t.id]?.engine} />
            <ProjectDot id={t.project_id} />{whereOf(t, place)}
          </div>}
        </div>
        <div className="row-ind">
          {signal ? <span className="dot task-light" role="img" aria-label={signal} title={signal} />
            : tag ? <span className="row-stop-tag" data-state={t.archived_at ? "已归档" : t.status === "done" ? "已完成" : "已停止"}>{tag}</span>
            : (t.archived_at || t.status === "done") ? <Icon name={t.archived_at ? "archive" : "check"} className={t.archived_at ? "muted" : "ok"} size={13} aria-label={t.archived_at ? "已归档" : "已完成"} /> : null}
          {metadata && <time>{signal === "运行中" && briefs[t.id]?.started_at ? clock(now - briefs[t.id].started_at!) : timeAgo(t.last_activity_at)}</time>}
        </div>
      </div>
    );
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

  return (
    <aside className={"side" + (hidden ? (peek ? " peek glass" : " gone") : "")} inert={gone}>
      <div className="side-drag" data-tauri-drag-region>
        <span className="side-brand">DevPulse</span>
        <SideToggle />
        <button className={"btn icon ghost side-search" + (searching ? " on" : "")} title="筛选任务" aria-label="筛选任务" aria-expanded={searching} onClick={() => { setFilter(""); setSearching(!searching); }}><Icon name="search" /></button>
      </div>
      <div className="side-top">
        <button
          ref={spaceBtnRef}
          type="button"
          className={"space-sw" + (inTeam ? " is-team" : "")}
          aria-haspopup="menu"
          aria-expanded={spaceMenuOpen}
          title={inTeam ? `当前团队：${activeSpace?.name}（点击切换个人或团队空间）` : "当前为个人空间（点击切换或加入团队）"}
          onClick={() => setSpaceMenuOpen((v) => !v)}
        >
          <span className="space-sw-ic"><Icon name={inTeam ? "team" : "device"} size={14} /></span>
          <span className="space-sw-t">
            <span className="space-sw-name">{activeSpace?.name ?? "个人空间"}</span>
            <span className="space-sw-sub">
              {inTeam ? (activeTeam?.connected ? "团队 · 已连接" : "团队 · 未连接") : "本地个人空间"}
            </span>
          </span>
          {inTeam && <span className={"dot " + (activeTeam?.connected ? "dot-ok" : "dot-w")} />}
          <Icon name="chevUD" size={13} className="space-sw-chev" />
        </button>
        <div className="nav-list">
          <button className={"nav" + (view.kind === "new" ? " sel" : "")} onClick={() => actions.go({ kind: "new" })}>
            <Icon name="plus" />
            <span className="nav-l">新任务</span>
          </button>
          {nav({ kind: "overview" }, "概览", "overview", tasks.some(t => needsConfirmation(t, briefs[t.id])))}
          {nav({ kind: "git" }, "代码与分支", "branch")}
          {nav({ kind: "docs" }, "项目知识库", "book")}
          {nav({ kind: "feishu" }, "飞书文档", "link", feishuMentions > 0)}
          {!inTeam && nav({ kind: "capsules" }, "本机快照", "relay")}
          {inTeam && (
            <>
              <div className="side-label side-label-team">团队协同</div>
              {nav({ kind: "capsules" }, "协作胶囊", "relay")}
              {nav({ kind: "team" }, "团队管理", "team")}
            </>
          )}
        </div>
        <div className="side-tasks">
          {!searching ? <div className="side-label">任务</div> : <label className="side-filter">
            <Icon name="search" size={14} />
            <input autoFocus placeholder="筛选任务" aria-label="筛选任务" value={filter} onKeyDown={(e) => { if (e.key === "Escape") { setFilter(""); setSearching(false); } }} onChange={(e) => setFilter(e.target.value)} />
            {filter && <button aria-label="清空筛选" onClick={() => setFilter("")}><Icon name="x" size={12} /></button>}
          </label>}
          <button ref={groupBtnRef} className="btn icon ghost side-by" title="分组与排序" aria-label="任务分组与排序" aria-haspopup="menu" aria-expanded={groupMenuOpen} onClick={() => setGroupMenuOpen(true)}>
            <Icon name={by === "project" ? "folder" : "list"} size={14} />
          </button>
        </div>
      </div>
      <div className="side-scroll" onScroll={hover.hide}>
        {by !== "status" && sections.length === 0 && <div className="sec-empty">{query ? "没有匹配的任务" : "暂无任务"}</div>}
        {sections.map((g) => {
          // 筛选时展开全部命中的组，不改动记住的折叠状态
          const open = !!query || !collapsed.has(g.key);
          return (
            <div key={g.key} className="sec sec-proj">
              <button className="sec-h clickable" aria-expanded={open} disabled={!!query} title={[g.name, ...g.badges].join(" · ")} onClick={() => { hover.hide(); taskGroupPrefs.toggle(g.key); }}>
                <Icon name="chevron" size={12} className="sec-chev" />
                <span className="sec-name">{g.name}</span>
                {g.badges.map((x) => <span key={x} className="opt-badge">{x}</span>)}
                <span className="sec-stat">
                  {!open && g.attention > 0 && <span className="dot dot-w" role="img" aria-label={`${g.attention} 个待处理`} title={`${g.attention} 个待处理`} />}
                  {g.running > 0 && <span className="sec-run" role="img" aria-label={`${g.running} 个运行中`} title={`${g.running} 个运行中`}><span className="run-dots"><i /><i /><i /></span>{g.running}</span>}
                  <span className="sec-n" title={`共 ${g.tasks.length} 个任务`}>{g.tasks.length}</span>
                </span>
              </button>
              {open && capDone(g.tasks, doneExpanded.has(g.key)).map((t) => row(t, { tag: t.archived_at ? "已归档" : t.status === "stopped" && "已停止", place: by !== "project" || g.key === NO_PROJECT, pin: t.pinned && !t.archived_at }))}
              {open && moreDone(g.key, g.tasks)}
            </div>
          );
        })}
        {by === "status" && ORDER.map((b) => {
          const list = groups[b];
          if (b === "archived" && !showArchived) return null;
          if (list.length === 0 && b !== "active") return null;
          const key = "status:" + b;
          const open = !!query || !collapsed.has(key);
          const shown = b === "done" ? capDone(list, doneExpanded.has(b)) : list;
          return (
            <div key={b} className="sec">
              <button className="sec-h clickable" aria-expanded={open} disabled={!!query} aria-label={BUCKET_LABEL[b]}
                onClick={() => { hover.hide(); taskGroupPrefs.toggle(key); }}>
                <Icon name="chevron" size={12} className="sec-chev" />{BUCKET_LABEL[b]}
                <span className="sec-n">{list.length || ""}</span>
              </button>
              {open && list.length === 0 && <div className="sec-empty">暂无运行中的任务</div>}
              {open && shown.map((t) => row(t, { tag: b === "pinned" && t.status === "stopped" && "已停止" }))}
              {open && b === "done" && moreDone(b, list)}
            </div>
          );
        })}
        <button className="side-more" onClick={() => setShowArchived(!showArchived)}>
          {showArchived ? "隐藏已归档" : `显示已归档${groups.archived.length ? `（${groups.archived.length}）` : ""}`}
        </button>
      </div>
      <div className="side-foot">
        <button type="button" className="nav" onClick={() => openFeedbackDialog()}>
          <Icon name="info" />
          <span className="nav-l">反馈与诊断</span>
        </button>
        {nav({ kind: "settings" }, "设置", "gear", hasUpdate)}
      </div>
      {hovered && <TaskHoverCard task={hovered} el={hover.target!.el} project={placeOf(hovered)} now={now} />}
      {menu && <TaskMenu {...menu} onClose={() => setMenu(null)} />}
      {groupMenuOpen && groupBtnRef.current && (
        <Menu anchor={{ el: groupBtnRef.current, align: "right" }} onClose={() => setGroupMenuOpen(false)}>
          <div className="menu-caption">分组</div>
          {([["status", "按状态分组"], ["project", "按项目分组"], ["agent", "按 Agent 分组"], ["date", "按日期分组"]] as const).map(([k, label]) => (
            <MenuItem key={k} icon={by === k ? "check" : k === "project" ? "folder" : k === "agent" ? "spark" : k === "date" ? "clock" : "list"} onClick={() => { setGroupMenuOpen(false); hover.hide(); taskGroupPrefs.setBy(k); }}>{label}</MenuItem>
          ))}
          <hr />
          <div className="menu-caption">排序</div>
          {[true, false].map((value) => (
            <MenuItem key={String(value)} icon={newest === value ? "check" : value ? "arrowDown" : "arrowUp"}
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
      {spaceMenuOpen && spaceBtnRef.current && (
        <Menu anchor={{ el: spaceBtnRef.current }} onClose={() => setSpaceMenuOpen(false)}>
          {localSpace && (
            <MenuItem
              icon={activeSpace?.id === localSpace.id ? "check" : "device"}
              onClick={() => {
                setSpaceMenuOpen(false);
                actions.selectSpace(localSpace.id);
              }}
            >
              个人空间
            </MenuItem>
          )}
          {hubSpaces.length > 0 && <hr />}
          {hubSpaces.map((hs) => (
            <MenuItem
              key={hs.space_id}
              icon={activeSpace?.id === hs.space_id ? "check" : "team"}
              onClick={() => {
                setSpaceMenuOpen(false);
                actions.selectSpace(hs.space_id);
              }}
            >
              <span className="space-menu-item">
                <span>{hs.name}</span>
                <span className={"dot " + (hs.connected ? "dot-ok" : "dot-w")} />
              </span>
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
        </Menu>
      )}
    </aside>
  );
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
        <MenuItem icon="pin" onClick={run(() => api.updateTask(task.id, { op: "pin", pinned: !task.pinned }))}>{task.pinned ? "取消置顶" : "置顶"}</MenuItem>
        <MenuItem
          icon="pencil"
          onClick={run(async () => {
            const title = await promptDialog("重命名任务", task.title);
            if (title) await api.updateTask(task.id, { op: "rename", title });
          })}
        >
          重命名
        </MenuItem>
        {task.status !== "done" && <MenuItem icon="checkCircle" onClick={run(() => api.updateTask(task.id, { op: "status", status: "done" }))}>标记完成</MenuItem>}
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
          {task.scratch ? "关闭并清理" : "删除"}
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
