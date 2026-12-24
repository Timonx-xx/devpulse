import { AgentMark } from "../components/AgentMark";
import type { HubState, ProjectView, SyncStatus, Task, TaskBrief, TaskSource } from "../api";
import { actions } from "../store";
import { Icon } from "../components/Icon";
import { ProjectDot, SourceMark } from "../components/SessionInfo";
import { sourceLabels, sourceOf } from "../taskSource";
import { needsConfirmation } from "../taskGroups";
import { agentDisplayName } from "../agent";

export type Pick = { kind: "device" | "project"; id: string } | null;
type Props = {
  tasks: Task[]; briefs: Record<string, TaskBrief>; projects: ProjectView[]; me: string;
  devices: Record<string, string>; localId: string | null; hub: HubState | null; sync: SyncStatus | null;
  engines: string[]; model: string; pick: Pick; onPick: (p: Pick) => void; onAddProject: () => void;
};

export function linkCounts(tasks: Task[], briefs: Props["briefs"]) {
  const running = tasks.filter(t => !t.archived_at && t.status === "active").length;
  const waiting = tasks.filter(t => needsConfirmation(t, briefs[t.id])).length;
  return { running, waiting, label: [running && running + " 运行中", waiting && waiting + " 待确认"].filter(Boolean).join(" · ") || "空闲" };
}

export function LinkMap({ tasks, briefs, projects, me, devices, localId, hub, sync, engines, model, pick, onPick, onAddProject }: Props) {
  const toggle = (kind: "device" | "project", id: string) => onPick(pick?.kind === kind && pick.id === id ? null : { kind, id });
  const selected = tasks.filter(t => !pick || (pick.kind === "device" ? briefs[t.id]?.exec_device : t.project_id) === pick.id);
  const selection = new Set(selected);
  const stats = linkCounts(selected, briefs);
  const origins = new Map<string, { source: TaskSource; tasks: Task[] }>();
  origins.set("me", { source: { kind: "desktop", name: me }, tasks: [] });
  for (const t of selected) {
    const source = sourceOf(t, briefs[t.id]?.source);
    if (!source) continue;
    const key = source.kind === "desktop" ? "me" : JSON.stringify([source.kind, source.group, source.name]);
    if (!origins.has(key)) origins.set(key, { source, tasks: [] });
    origins.get(key)!.tasks.push(t);
  }
  const score = (list: Task[]) => list.some(t => t.status === "active" || needsConfirmation(t, briefs[t.id])) ? 1 : 0;
  const [self, ...others] = origins.values();
  const sources = [self, ...others.sort((a,b) => score(b.tasks) - score(a.tasks)).slice(0,4)];
  const ids = [...new Set([localId, ...Object.keys(devices), ...tasks.map(t => briefs[t.id]?.exec_device)].filter((id): id is string => !!id))];
  const byDevice = new Map<string, Task[]>();
  const byProject = new Map<string, Task[]>();
  for (const t of tasks) {
    const device = briefs[t.id]?.exec_device;
    if (device) {
      if (!byDevice.has(device)) byDevice.set(device, []);
      byDevice.get(device)!.push(t);
    }
    if (t.project_id) {
      if (!byProject.has(t.project_id)) byProject.set(t.project_id, []);
      byProject.get(t.project_id)!.push(t);
    }
  }
  const machines = ids.map(id => {
    const local = id === localId;
    const list = byDevice.get(id) ?? [];
    const agents = [...new Set([...list.map(t => briefs[t.id].engine), ...(local ? engines : [])].filter(Boolean))];
    const last = sync?.devices?.[id]?.last_push_at;
    return { id, local, agents, list, last, name: devices[id] || (local ? "本机" : "其他设备") };
  }).sort((a,b) => Number(b.local) - Number(a.local) || score(b.list) - score(a.list)).slice(0,3);
  const repos = projects.map(p => ({ ...p, list: byProject.get(p.id) ?? [] }))
    .sort((a,b) => score(b.list) - score(a.list) || (b.list[0]?.last_activity_at ?? 0) - (a.list[0]?.last_activity_at ?? 0)).slice(0,4);
  const count = machines.length + Math.max(1, repos.length);
  const height = Math.max(248, 65 * Math.max(count, sources.length));
  const pos = (i: number, n: number) => 50 + (i - (n - 1) / 2) * Math.min(100/n, 80*100/height);
  const edge = (i: number, n: number, left: boolean, list: Task[], offline = false) => {
    const y = pos(i,n);
    const { running, waiting } = linkCounts(list.filter(t => selection.has(t)), briefs);
    const d = left ? `M27 ${y} C33 ${y} 32 50 38 50` : `M62 50 C68 50 67 ${y} 73 ${y}`;
    return <path key={String(left)+i} d={d} pathLength="100" className={offline ? "offline" : running ? "flow" : waiting ? "waiting" : ""} />;
  };
  return <section className="route-map" aria-label="任务链路">
    <header><b>任务链路</b>{pick ? <button className="link" onClick={() => onPick(null)}>显示全部</button> : <span>发起方 · 执行设备 · 项目</span>}</header>
    <div className="routes" style={{ height }}>
      <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
        {sources.map((s,i) => edge(i,sources.length,true,s.tasks))}
        {machines.map((m,i) => edge(i,count,false,m.list,!m.local))}
        {repos.map((p,i) => edge(machines.length+i,count,false,p.list))}
        {!repos.length && edge(machines.length,count,false,[])}
      </svg>
      {sources.map(({ source, tasks: list },i) => {
        const name = source.name || sourceLabels[source.kind];
        const caption = [source.group || (source.name ? sourceLabels[source.kind] : ""), score(list) ? linkCounts(list,briefs).label : ""].filter(Boolean).join(" · ");
        return <div key={i} className="route-node origin" style={{top:pos(i,sources.length)+"%"}} title={name+" · "+caption}>
          <SourceMark source={source} /><span><b>{name}</b><small>{caption}</small></span>
        </div>;
      })}
      <div className="route-hub">
        <Icon name={hub ? "team" : "device"} size={23} />
        <b>{hub?.name || (hub ? "团队中心" : "本机工作台")}</b>
        <strong>{stats.label}</strong>
        <small title={model}>{hub ? hub.connected ? "团队中心已连接" : "团队中心离线" : model}</small>
        <button className="link" onClick={() => actions.go({kind:"settings",pane:"sync"})}>{sync?.enabled ? "查看同步" : "同步设置"}</button>
      </div>
      {machines.map((m,i) => <button key={m.id} className="route-node" style={{top:pos(i,count)+"%"}} aria-pressed={pick?.kind==="device" && pick.id===m.id}
        onClick={() => toggle("device",m.id)} title={[m.name, m.local ? "本机在线" : m.last ? "上次同步 " + new Date(m.last).toLocaleString() : "在线状态未知", ...m.agents.map(id => agentDisplayName(id))].join(" · ")}>
        <i className={"presence" + (m.local ? " online" : "")} /><span><b>{m.name}</b><small>{m.agents.slice(0,4).map(engine => <AgentMark key={engine} engine={engine} />)}{m.local ? "在线" : "仅同步"}</small></span>
      </button>)}
      {repos.map((p,i) => <button key={p.id} className="route-node" style={{top:pos(machines.length+i,count)+"%"}}
        aria-pressed={pick?.kind==="project" && pick.id===p.id} onClick={() => toggle("project",p.id)} title={p.name}>
        <ProjectDot id={p.id} /><span><b>{p.name}</b><small>{linkCounts(p.list,briefs).label}</small></span>
      </button>)}
      {!repos.length && <button className="route-node" style={{top:pos(machines.length,count)+"%"}} onClick={onAddProject}><Icon name="plus"/>添加项目</button>}
    </div>
    {(origins.size > sources.length || ids.length > machines.length || projects.length > repos.length) &&
      <footer className="muted small">优先显示活跃节点 · 共 {origins.size} 个来源、{ids.length} 台设备、{projects.length} 个项目</footer>}
  </section>;
}
