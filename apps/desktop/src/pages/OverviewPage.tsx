import { useEffect, useState } from "react";
import { api, timeAgo, type HubState } from "../api";
import { actions, useStore } from "../store";

export function OverviewPage() {
  const tasks = useStore((s) => s.tasks);
  const projects = useStore((s) => s.projects);
  const [hub, setHub] = useState<HubState | null>(null);
  const [team, setTeam] = useState<any[]>([]);
  useEffect(() => {
    api.hubState().then((h) => {
      setHub(h);
      if (h.connected) api.hub("GET", "/api/tasks").then((r) => setTeam(r.tasks ?? [])).catch(() => {});
    });
  }, []);
  const live = tasks.filter((t) => !t.archived_at);
  const attention = live.filter((t) => t.status === "attention");
  const working = live.filter((t) => t.status === "active");
  const done = live.filter((t) => t.status === "done").slice(0, 5);
  const pname = (id: string | null) => projects.find((p) => p.id === id)?.name ?? "独立任务";
  const Row = ({ t }: { t: (typeof tasks)[number] }) => (
    <button className="ov-row" onClick={() => actions.go({ kind: "task", id: t.id })}>
      <span className="ov-t">{t.title}</span>
      <span className="muted small">{t.scratch ? "临时会话" : pname(t.project_id)} · {timeAgo(t.last_activity_at)}</span>
    </button>
  );
  return (
    <div className="page">
      <div className="ctool" data-tauri-drag-region><div className="ctool-title">概览</div></div>
      <div className="page-body narrow">
        <div className="stats">
          <div className="stat"><b>{working.length}</b><span>进行中</span></div>
          <div className="stat warn"><b>{attention.length}</b><span>待处理</span></div>
          <div className="stat"><b>{live.filter((t) => t.status === "done").length}</b><span>已完成</span></div>
          <div className="stat"><b>{projects.length}</b><span>项目</span></div>
        </div>
        <h3>待处理</h3>
        {attention.length === 0 ? <p className="muted">没有等你处理的事项</p> : attention.map((t) => <Row key={t.id} t={t} />)}
        <h3>进行中</h3>
        {working.length === 0 ? <p className="muted">没有运行中的任务</p> : working.map((t) => <Row key={t.id} t={t} />)}
        <h3>最近完成</h3>
        {done.length === 0 ? <p className="muted">—</p> : done.map((t) => <Row key={t.id} t={t} />)}
        {hub?.connected && (
          <>
            <h3>团队动态</h3>
            {team.length === 0 ? <p className="muted">团队成员暂无同步的任务</p> : team.slice(0, 12).map((t: any) => (
              <div key={t.user_id + t.id} className="ov-row static">
                <span className="ov-t">{t.title}</span>
                <span className="muted small">{t.display_name} · {t.project_name ?? ""} · {t.status === "active" ? "进行中" : t.status === "attention" ? "待处理" : "已完成"} · {timeAgo(t.last_activity_at)}</span>
              </div>
            ))}
          </>
        )}
      </div>
    </div>
  );
}
