import { useMemo, useState } from "react";
import { api, type Task } from "../api";
import { actions, toast, toastError, useStore, type View } from "../store";
import { confirmDialog, promptDialog } from "./Modals";

type Bucket = "pinned" | "attention" | "active" | "done" | "archived";
const BUCKET_LABEL: Record<Bucket, string> = { pinned: "置顶", attention: "待处理", active: "进行中", done: "已完成", archived: "已归档" };
const ORDER: Bucket[] = ["pinned", "attention", "active", "done", "archived"];
const DONE_LIMIT = 8;

function bucketOf(t: Task): Bucket {
  if (t.archived_at) return "archived";
  if (t.pinned) return "pinned";
  return t.status;
}

export function Sidebar() {
  const tasks = useStore((s) => s.tasks);
  const view = useStore((s) => s.view);
  const unread = useStore((s) => s.unread);
  const projects = useStore((s) => s.projects);
  const [showArchived, setShowArchived] = useState(false);
  const [doneExpanded, setDoneExpanded] = useState(false);
  const [menu, setMenu] = useState<{ task: Task; x: number; y: number } | null>(null);
  const [filter, setFilter] = useState("");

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

  const isSel = (v: View) => JSON.stringify(v) === JSON.stringify(view);
  const nav = (v: View, label: string, icon: string, dot?: boolean) => (
    <button className={"nav" + (isSel(v) ? " sel" : "")} onClick={() => actions.go(v)}>
      <span className="nav-i">{icon}</span>
      {label}
      {dot && <span className="dot dot-w" />}
    </button>
  );
  const projectName = (id: string | null) => projects.find((p) => p.id === id)?.name;

  return (
    <aside className="side">
      <div className="side-drag" data-tauri-drag-region />
      <div className="side-top">
        <button className="btn primary block" onClick={() => actions.go({ kind: "new" })}>
          ＋ 新任务
        </button>
        <div className="nav-list">
          {nav({ kind: "overview" }, "概览", "◎", groups.attention.length > 0)}
          {nav({ kind: "git" }, "代码与分支", "⑂")}
          {nav({ kind: "docs" }, "项目百科", "▤")}
          {nav({ kind: "team" }, "团队", "☷")}
        </div>
        <input className="side-filter" placeholder="筛选任务…" value={filter} onChange={(e) => setFilter(e.target.value)} />
      </div>
      <div className="side-scroll">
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
                  onClick={() => actions.go({ kind: "task", id: t.id })}
                  onContextMenu={(e) => {
                    e.preventDefault();
                    setMenu({ task: t, x: e.clientX, y: e.clientY });
                  }}
                  title={t.title}
                >
                  <div className="row-main">
                    <div className="row-t">
                      {t.scratch && <span className="tag">临时</span>}
                      {t.title}
                    </div>
                    <div className="row-s">{t.scratch ? "临时会话" : projectName(t.project_id) ?? "独立任务"}</div>
                  </div>
                  <div className="row-ind">
                    {t.status === "active" && !t.archived_at && <span className="run-dots"><i /><i /><i /></span>}
                    {t.status === "attention" && <span className="dot dot-w" />}
                    {t.status !== "attention" && unread[t.id] && <span className="dot dot-u" />}
                  </div>
                </div>
              ))}
              {b === "done" && list.length > DONE_LIMIT && (
                <button className="link small" onClick={() => setDoneExpanded(!doneExpanded)}>
                  {doneExpanded ? "收起" : `显示更多（${list.length - DONE_LIMIT}）`}
                </button>
              )}
            </div>
          );
        })}
        <button className="link small pad" onClick={() => setShowArchived(!showArchived)}>
          {showArchived ? "隐藏已归档" : "显示已归档"}
        </button>
      </div>
      <div className="side-foot">
        {nav({ kind: "settings" }, "设置", "⚙")}
      </div>
      {menu && <TaskMenu {...menu} onClose={() => setMenu(null)} />}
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
    <div className="menu-scrim" onMouseDown={onClose}>
      <div className="menu" style={{ left: x, top: y }} onMouseDown={(e) => e.stopPropagation()}>
        <button onClick={run(() => api.updateTask(task.id, { op: "pin", pinned: !task.pinned }))}>{task.pinned ? "取消置顶" : "置顶"}</button>
        <button
          onClick={run(async () => {
            const title = await promptDialog("重命名任务", task.title);
            if (title) await api.updateTask(task.id, { op: "rename", title });
          })}
        >
          重命名
        </button>
        {task.status !== "done" && <button onClick={run(() => api.updateTask(task.id, { op: "status", status: "done" }))}>标记完成</button>}
        <button
          onClick={run(async () => {
            await api.updateTask(task.id, { op: "archive", archived: !task.archived_at });
            if (!task.archived_at) {
              toast("已归档", task.title, "info");
            }
          })}
        >
          {task.archived_at ? "取消归档" : "归档"}
        </button>
        <hr />
        <button
          className="danger"
          onClick={run(async () => {
            const msg = task.scratch ? "关闭临时会话将删除其临时目录与全部记录，确定？" : "删除任务？隔离工作区若无未提交改动会一并释放（分支保留）。";
            if (!(await confirmDialog(task.scratch ? "关闭临时会话" : "删除任务", msg, { danger: true, okText: task.scratch ? "关闭并清理" : "删除" }))) return;
            const kept = await api.deleteTask(task.id);
            if (kept) toast("已删除任务", kept, "warn");
          })}
        >
          {task.scratch ? "关闭并清理" : "删除"}
        </button>
      </div>
    </div>
  );
}
