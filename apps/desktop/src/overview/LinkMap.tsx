import { AgentMark } from "../components/AgentMark";
import { timeAgo, type HubState, type ProjectView, type SyncStatus, type Task, type TaskBrief, type TaskSource } from "../api";
import { actions } from "../store";
import { useExpertFlag } from "../expertMode";
import { Icon } from "../components/Icon";
import { ProjectDot, SourceMark } from "../components/SessionInfo";
import { sourceCaption, sourceOf } from "../taskSource";
import { needsConfirmation } from "../taskGroups";
import { agentDisplayName } from "../agent";
import { formatDeviceName } from "../deviceName";

export type Pick = { kind: "device" | "project"; id: string } | null;
type Props = {
  tasks: Task[]; briefs: Record<string, TaskBrief>; projects: ProjectView[]; me: string;
  devices: Record<string, string>; localId: string | null; hub: HubState | null; sync: SyncStatus | null;
  engines: string[]; model: string; pick: Pick; onPick: (p: Pick) => void; onAddProject: () => void;
  memberByDevice?: Record<string, string>;
};

export function linkCounts(tasks: Task[], briefs: Props["briefs"]) {
  const running = tasks.filter(t => !t.archived_at && t.status === "active").length;
  const waiting = tasks.filter(t => needsConfirmation(t, briefs[t.id])).length;
  return { running, waiting, label: [running && running + " 运行中", waiting && waiting + " 待确认"].filter(Boolean).join(" · ") || "空闲" };
}

function Agents({ list, briefs }: { list: Task[]; briefs: Props["briefs"] }) {
  const engines = [...new Set(list.map(t => briefs[t.id]?.engine).filter((e): e is string => !!e))].slice(0,3);
  return engines.length ? <span className="route-agents">{engines.map(e => <AgentMark key={e} engine={e} />)}</span> : null;
}

export function LinkMap({
  tasks, briefs, projects, me, devices, localId, hub, sync, engines, model, pick, onPick, onAddProject, memberByDevice,
}: Props) {
  const showMultiDeviceSync = useExpertFlag("multiDeviceSync");
  const isTeam = !!hub;
  const activePick = !isTeam && pick?.kind === "device" ? null : pick;
  const toggle = (kind: "device" | "project", id: string) =>
    onPick(activePick?.kind === kind && activePick.id === id ? null : { kind, id });
  const selected = tasks.filter(t => !activePick || (activePick.kind === "device" ? briefs[t.id]?.exec_device : t.project_id) === activePick.id);
  const selection = new Set(selected);
  const stats = linkCounts(selected, briefs);
  // 左侧每个节点是「谁发起的」：标题为人名，副标题为来源；同事在自己电脑上发起的任务不并到自己名下。
  const origins = new Map<string, { source: TaskSource; name: string; caption: string; tasks: Task[] }>();
  origins.set("me", { source: { kind: "desktop", name: me }, name: me, caption: isTeam ? "我在桌面端发起" : "在桌面端发起", tasks: [] });
  for (const t of selected) {
    const source = sourceOf(t, briefs[t.id]?.source);
    if (!source) continue;
    const device = briefs[t.id]?.exec_device;
    const person = source.name?.trim();
    const mine = source.kind === "desktop" && (!isTeam || !device || device === localId || person === me);
    const named = person && person !== "我" ? person : "";
    const key = mine ? "me" : JSON.stringify([source.kind, source.group, named || (source.kind === "desktop" ? device : "")]);
    if (!origins.has(key)) origins.set(key, {
      source, tasks: [],
      name: named || (source.kind === "feishu" ? "飞书成员" : source.kind === "desktop" ? formatDeviceName(devices[device!], { id: device, fallback: "团队成员" }) : person || "未记录发起人"),
      caption: source.kind === "desktop" ? "在自己电脑上发起" : sourceCaption(source),
    });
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
  const localTasks = localId ? (byDevice.get(localId) ?? []) : [];
  const localAgents = [...new Set([...localTasks.map(t => briefs[t.id]?.engine), ...engines].filter((e): e is string => !!e))];
  const Machine = isTeam && localId ? "button" : "div";
  const localMachineName = formatDeviceName(localId ? (devices[localId] ?? sync?.device_name) : sync?.device_name, {
    id: localId,
    isLocal: true,
  });

  // 成员设备单独成组（仅团队空间，不含本机）：本机的机器名与 Agent 已在中间节点里，右侧只放项目。
  const machines = isTeam
    ? ids.filter(id => id !== localId).map(id => {
        const list = byDevice.get(id) ?? [];
        const agents = [...new Set(list.map(t => briefs[t.id]?.engine).filter((e): e is string => !!e))];
        const last = sync?.devices?.[id]?.last_push_at;
        const memberName = memberByDevice?.[id] ||
          list.map(t => sourceOf(t, briefs[t.id]?.source)).find(s => s?.kind === "desktop" && s.name && s.name.trim() !== "我")?.name;
        const name = formatDeviceName(devices[id] ?? sync?.devices?.[id]?.name, { id, memberName });
        return { id, agents, list, last, name, state: score(list) ? linkCounts(list, briefs).label : last ? timeAgo(last) + "同步" : "还没有同步过" };
      }).sort((a,b) => score(b.list) - score(a.list) || (b.last ?? 0) - (a.last ?? 0))
    : [];
  const shownMachines = machines.slice(0,6);

  const repos = projects.map(p => ({ ...p, list: byProject.get(p.id) ?? [] }))
    .sort((a,b) => score(b.list) - score(a.list) || (b.list[0]?.last_activity_at ?? 0) - (a.list[0]?.last_activity_at ?? 0)).slice(0,4);
  const count = Math.max(1, repos.length);
  const height = Math.min(148, Math.max(showMultiDeviceSync ? 140 : 122, 42 * Math.max(count, sources.length)));
  const pos = (i: number, n: number) => 50 + (i - (n - 1) / 2) * Math.min(100 / n, (44 * 100) / height);
  const edge = (i: number, n: number, left: boolean, list: Task[]) => {
    const y = pos(i,n);
    const { running, waiting } = linkCounts(list.filter(t => selection.has(t)), briefs);
    const d = left ? `M27 ${y} C32 ${y} 31 50 36 50` : `M64 50 C69 50 68 ${y} 73 ${y}`;
    return <path key={String(left)+i} d={d} pathLength="100" className={running ? "flow" : waiting ? "waiting" : ""} />;
  };
  const truncated = origins.size > sources.length || machines.length > shownMachines.length || projects.length > repos.length;

  return <section className="route-map" aria-label="任务链路">
    <header>
      <b>任务链路</b>
      {activePick
        ? <button className="link" onClick={() => onPick(null)}>显示全部</button>
        : <span>{isTeam ? "发起方 · 团队中心 · 项目" : "发起方 · 本机工作台 · 项目"}</span>}
    </header>
    <div className="routes" style={{ height }}>
      <svg viewBox="0 0 100 100" preserveAspectRatio="none" aria-hidden="true">
        {sources.map((s,i) => edge(i,sources.length,true,s.tasks))}
        {repos.map((p,i) => edge(i,count,false,p.list))}
        {!repos.length && edge(0,count,false,[])}
      </svg>
      {sources.map(({ source, name, caption, tasks: list },i) => {
        const state = score(list) ? linkCounts(list,briefs).label : "";
        return <div key={i} className="route-node origin" style={{top:pos(i,sources.length)+"%"}} title={[name, caption, state].filter(Boolean).join(" · ")}>
          <SourceMark source={source} /><span><b>{name}</b><small>{caption}</small></span>
          {state && <i className={"route-live" + (linkCounts(list,briefs).running ? "" : " wait")} role="img" aria-label={state} />}
        </div>;
      })}
      <div className="route-hub">
        <Icon name={isTeam ? "team" : "device"} size={16} />
        <b>{hub?.name || (isTeam ? "团队中心" : "本机工作台")}</b>
        <small className={hub && !hub.connected ? "off" : undefined}>{hub ? (hub.connected ? "团队中心已连接" : "团队中心离线") : model}</small>
        <Machine className="route-hub-machine" title={[localMachineName, "本机在线", ...localAgents.map(id => agentDisplayName(id))].join(" · ")}
          {...(isTeam && localId ? { "aria-pressed": activePick?.kind === "device" && activePick.id === localId, onClick: () => toggle("device", localId) } : {})}>
          <span><i className="presence online" aria-hidden="true" /><span className="route-hub-machine-name">{localMachineName}</span><span className="route-hub-status">在线</span></span>
          {localAgents.length > 0 && <span className="route-hub-agents" aria-label="可用 Agent">
            {localAgents.slice(0,5).map(engine => <AgentMark key={engine} engine={engine} />)}
            {localAgents.length > 5 && <span className="route-hub-more">+{localAgents.length - 5}</span>}
          </span>}
        </Machine>
        <strong>{stats.label}</strong>
        {showMultiDeviceSync && (
          <button className="link" onClick={() => actions.go({kind:"settings",pane:"sync"})}>{sync?.enabled ? "查看同步" : "同步设置"}</button>
        )}
      </div>
      {repos.map((p,i) => <button key={p.id} className="route-node project" style={{top:pos(i,count)+"%"}}
        aria-pressed={activePick?.kind==="project" && activePick.id===p.id} onClick={() => toggle("project",p.id)} title={p.name}>
        <ProjectDot id={p.id} /><span><b>{p.name}</b><small>{linkCounts(p.list,briefs).label}</small></span>
        <Agents list={p.list.filter(t => !t.archived_at && (t.status === "active" || needsConfirmation(t, briefs[t.id])))} briefs={briefs} />
      </button>)}
      {!repos.length && <button className="route-node" style={{top:pos(0,count)+"%"}} onClick={onAddProject}><Icon name="plus"/>添加项目</button>}
    </div>
    {shownMachines.length > 0 && <div className="route-devices" role="group" aria-label="成员设备">
      <h3>成员设备<span>{machines.length}</span></h3>
      <div>{shownMachines.map(m => <button key={m.id} className="route-device" aria-pressed={activePick?.kind === "device" && activePick.id === m.id}
        onClick={() => toggle("device", m.id)} title={[m.name, m.state, ...m.agents.map(id => agentDisplayName(id))].join(" · ")}>
        <Icon name="device" size={15} /><span><b>{m.name}</b><small>{m.state}</small></span><Agents list={m.list} briefs={briefs} />
      </button>)}</div>
    </div>}
    {truncated &&
      <footer className="muted small">
        {`优先显示活跃的部分 · 共 ${[`${origins.size} 个发起方`, machines.length && `${machines.length} 台成员设备`, `${projects.length} 个项目`].filter(Boolean).join("、")}`}
      </footer>}
  </section>;
}
