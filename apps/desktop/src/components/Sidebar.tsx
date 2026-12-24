import { useEffect, useMemo, useRef, useState } from "react";
import { agentOf } from "../agent";
import { api, timeAgo, type Task } from "../api";
import { actions, activeSpaceOf, activeTeamOf, localSpaceOf, scopedProjectsOf, scopedTasksOf, toast, toastError, useStore, type View } from "../store";
import { clampSide, layout, sideHidden, SIDE, useLayout } from "../layout";
import { clock, useNow } from "../time";
import { Icon, type IconName } from "./Icon";
import { Menu, MenuItem } from "./Menu";
import { confirmDialog, promptDialog } from "./Modals";
import { HOVER_CARD_ID, TaskHoverCard, useHoverCard } from "./TaskHoverCard";
import { SideToggle } from "./Toolbar";

type Bucket = "pinned" | "attention" | "active" | "done" | "archived";
const BUCKET_LABEL: Record<Bucket, string> = { pinned: "置顶", attention: "待处理", active: "进行中", done: "已结束", archived: "已归档" };
const ORDER: Bucket[] = ["pinned", "attention", "active", "done", "archived"];
const DONE_LIMIT = 8;

function bucketOf(t: Task): Bucket {
  if (t.archived_at) return "archived";
  if (t.pinned) return "pinned";
  return t.status;
}

export function Sidebar() {
  const tasks = useStore(scopedTasksOf);
  const view = useStore((s) => s.view);
  const unread = useStore((s) => s.unread);
  const projects = useStore(scopedProjectsOf);
  const activeSpace = useStore(activeSpaceOf);
  const activeTeam = useStore(activeTeamOf);
  const localSpace = useStore(localSpaceOf);
  const hubSpaces = useStore((s) => s.hubSpaces);
  const [spaceMenuOpen, setSpaceMenuOpen] = useState(false);
  const spaceBtnRef = useRef<HTMLButtonElement>(null);
  const [showArchived, setShowArchived] = useState(false);
  const [doneExpanded, setDoneExpanded] = useState(false);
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
  // 条目换组或删除后原节点已移除，卡片随之消失
  const hovered = hover.target?.el.isConnected ? tasks.find((t) => t.id === hover.target!.id) : undefined;

  const groups = useMemo(() => {
    const g: Record<Bucket, Task[]> = { pinned: [], attention: [], active: [], done: [], archived: [] };
    const f = filter.trim().toLowerCase();
    for (const t of tasks) {
      if (f && !t.title.toLowerCase().includes(f)) continue;
      g[bucketOf(t)].push(t);
    }
    // 进行中按创建时间（防心跳抖动），其余按最近活跃
    g.active.sort((a, b) => b.created_at - a.created_at);
    return g;
  }, [tasks, filter]);

  const isSel = (v: View) => v.kind === view.kind && !(v.kind === "team" && view.kind === "team" && view.connect);
  const nav = (v: View, label: string, icon: IconName, dot?: boolean) => (
    <button className={"nav" + (isSel(v) ? " sel" : "")} aria-current={isSel(v) ? "page" : undefined} onClick={() => actions.go(v)}>
      <Icon name={icon} />
      <span className="nav-l">{label}</span>
      {dot && <span className="dot dot-w" />}
    </button>
  );
  const inTeam = activeSpace?.kind === "team";
  const projectName = (id: string | null) => projects.find((p) => p.id === id)?.name;

  const placeOf = (t: Task) => (t.scratch ? "临时会话" : projectName(t.project_id) ?? "独立任务");
  /** 处理 agent + 项目名；在其他设备上执行时附设备名 */
  const whereOf = (t: Task) => {
    const d = briefs[t.id]?.exec_device;
    return [agentOf(briefs[t.id], agents)?.name, placeOf(t), d && d !== deviceId ? devices[d] ?? "其他设备" : null].filter(Boolean).join(" · ");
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
          {nav({ kind: "overview" }, "概览", "overview", groups.attention.length > 0)}
          {nav({ kind: "git" }, "代码与分支", "branch")}
          {nav({ kind: "docs" }, "项目知识库", "book")}
          {nav({ kind: "feishu" }, "飞书文档", "link", feishuMentions > 0)}
          {inTeam && (
            <>
              <div className="side-label side-label-team">团队协同</div>
              {nav({ kind: "capsules" }, "协作胶囊", "relay")}
              {nav({ kind: "team" }, "团队管理", "team")}
            </>
          )}
        </div>
        {!searching ? <div className="side-label">任务</div> : <label className="side-filter">
          <Icon name="search" size={14} />
          <input autoFocus placeholder="筛选任务" aria-label="筛选任务" value={filter} onKeyDown={(e) => { if (e.key === "Escape") { setFilter(""); setSearching(false); } }} onChange={(e) => setFilter(e.target.value)} />
          {filter && <button aria-label="清空筛选" onClick={() => setFilter("")}><Icon name="x" size={12} /></button>}
        </label>}
      </div>
      <div className="side-scroll" onScroll={hover.hide}>
        {ORDER.map((b) => {
          const list = groups[b];
          if (b === "archived" && !showArchived) return null;
          if (list.length === 0 && b !== "active") return null;
          const shown = b === "done" && !doneExpanded ? list.slice(0, DONE_LIMIT) : list;
          return (
            <div key={b} className="sec">
              <div className="sec-h">
                {BUCKET_LABEL[b]}
                <span className="sec-n">{list.length || ""}</span>
              </div>
              {list.length === 0 && <div className="sec-empty">暂无运行中的任务</div>}
              {shown.map((t) => (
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
                      {t.title}
                    </div>
                    <div className="row-s">{whereOf(t)}</div>
                  </div>
                  <div className="row-ind">
                    {t.status === "active" && !t.archived_at && <span className="run-dots"><i /><i /><i /></span>}
                    {t.status === "attention" && <span className="dot dot-w" />}
                    {t.status !== "attention" && unread[t.id] && <span className="dot dot-u" />}
                    <time>{t.status === "active" && briefs[t.id]?.started_at ? clock(now - briefs[t.id].started_at!) : timeAgo(t.last_activity_at)}</time>
                  </div>
                </div>
              ))}
              {b === "done" && list.length > DONE_LIMIT && (
                <button className="side-more" onClick={() => setDoneExpanded(!doneExpanded)}>
                  {doneExpanded ? "收起" : `显示更多（${list.length - DONE_LIMIT}）`}
                </button>
              )}
            </div>
          );
        })}
        <button className="side-more" onClick={() => setShowArchived(!showArchived)}>
          {showArchived ? "隐藏已归档" : `显示已归档${groups.archived.length ? `（${groups.archived.length}）` : ""}`}
        </button>
      </div>
      <div className="side-foot">
        {nav({ kind: "settings" }, "设置", "gear", hasUpdate)}
      </div>
      {hovered && <TaskHoverCard task={hovered} el={hover.target!.el} project={placeOf(hovered)} now={now} />}
      {menu && <TaskMenu {...menu} onClose={() => setMenu(null)} />}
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

/** 左栏拖拽手柄：拖动时只改 CSS 变量，松手才提交；双击还原，方向键微调。 */
export function SideResizer() {
  const width = useLayout((l) => l.width);
  const hidden = useLayout(sideHidden);
  if (hidden) return null;
  return (
    <div
      className="side-resizer" role="separator" aria-orientation="vertical" aria-label="调整侧栏宽度" tabIndex={0}
      aria-valuenow={width} aria-valuemin={SIDE.min} aria-valuemax={SIDE.max}
      onDoubleClick={() => layout.setWidth(SIDE.def)}
      onKeyDown={(e) => {
        const step = e.shiftKey ? 32 : 16;
        if (e.key === "ArrowLeft") layout.setWidth(width - step);
        else if (e.key === "ArrowRight") layout.setWidth(width + step);
        else if (e.key === "Home") layout.setWidth(SIDE.min);
        else if (e.key === "End") layout.setWidth(SIDE.max);
      }}
      onPointerDown={(e) => {
        const el = e.currentTarget;
        const root = el.parentElement!;
        const x0 = e.clientX;
        let next = width;
        el.setPointerCapture(e.pointerId);
        root.classList.add("resizing");
        const move = (ev: PointerEvent) => {
          next = clampSide(width + ev.clientX - x0);
          root.style.setProperty("--side-w", `${next}px`);
        };
        const end = () => {
          el.removeEventListener("pointermove", move);
          root.classList.remove("resizing");
          if (next !== width) layout.setWidth(next);
        };
        el.addEventListener("pointermove", move);
        el.addEventListener("lostpointercapture", end, { once: true });
      }}
    />
  );
}
