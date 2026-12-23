import { useEffect, useState, type ReactNode } from "react";
import { api, timeAgo, type HubState, type Task } from "../api";
import { actions, useStore } from "../store";
import { Avatar, STATUS_TEXT, StatusIcon } from "../components/Status";
import { Toolbar } from "../components/Toolbar";

function Section({ title, count, empty, children }: { title: string; count: number; empty: string; children: ReactNode }) {
  return (
    <section className="group">
      <h3>{title}{count > 0 && <span className="sec-n">{count}</span>}</h3>
      <div className="list">{count === 0 ? <p className="list-empty">{empty}</p> : children}</div>
    </section>
  );
}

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
  const allDone = live.filter((t) => t.status === "done");
  const done = allDone.slice(0, 5);
  const pname = (id: string | null) => projects.find((p) => p.id === id)?.name ?? "独立任务";
  const row = (t: Task) => (
    <button key={t.id} className="list-row" onClick={() => actions.go({ kind: "task", id: t.id })}>
      <StatusIcon status={t.status} />
      <span className="list-t">{t.title}</span>
      <span className="list-m">{t.scratch ? "临时会话" : pname(t.project_id)}</span>
      <span className="list-time">{timeAgo(t.last_activity_at)}</span>
    </button>
  );
  const stat = (n: number, label: string, cls = "") => (
    <div className={"stat " + cls}><span>{label}</span><b>{n}</b></div>
  );
  return (
    <div className="page">
      <Toolbar title="概览" />
      <div className="page-body narrow">
        <div className="stats">
          {stat(attention.length, "待处理", attention.length ? "warn" : "")}
          {stat(working.length, "进行中")}
          {stat(allDone.length, "已完成")}
          {stat(projects.length, "项目")}
        </div>
        <Section title="待处理" count={attention.length} empty="没有等你处理的事项">{attention.map(row)}</Section>
        <Section title="进行中" count={working.length} empty="没有运行中的任务">{working.map(row)}</Section>
        <Section title="最近完成" count={done.length} empty="还没有完成的任务">{done.map(row)}</Section>
        {hub?.connected && (
          <Section title="团队动态" count={Math.min(team.length, 12)} empty="团队成员暂无同步的任务">
            {team.slice(0, 12).map((t: any) => <TeamTaskRow key={t.user_id + t.id} t={t} />)}
          </Section>
        )}
      </div>
    </div>
  );
}

export function TeamTaskRow({ t }: { t: any }) {
  return (
    <div className="list-row static">
      <Avatar name={t.display_name ?? "?"} />
      <span className="list-t">{t.title}</span>
      <span className="list-m">{t.display_name} · {t.project_name ?? "—"}</span>
      <span className={"pill s-" + t.status}>{STATUS_TEXT[t.status as Task["status"]] ?? STATUS_TEXT.done}</span>
      <span className="list-time">{timeAgo(t.last_activity_at)}</span>
    </div>
  );
}
