import { AgentMark } from "../components/AgentMark";
import { needsConfirmation } from "../taskGroups";
import { useEffect, useState, type ReactNode } from "react";
import { ProjectDot } from "../components/SessionInfo";
import { api, onHubEvent, timeAgo, type HubState, type SyncStatus, type Task, type TaskBrief, type TeamActivityItem } from "../api";
import { actions, activeSpaceOf, activeTeamOf, onPulse, scopedProjectsOf, scopedTasksOf, toastError, useStore, type Live } from "../store";
import { Icon } from "../components/Icon";
import { TeamActivityFeed, TeamActivityRow } from "../components/TeamActivityFeed";
import type { ActivityScope } from "../activityFeed";
import { Toolbar } from "../components/Toolbar";
import { clock, useNow } from "../time";
import { LinkMap, type Pick } from "../overview/LinkMap";
import { cleanDeviceName } from "../deviceName";
import { Limits } from "../overview/Limits";
import { effortLabel, modelName, useAgentModel } from "../components/ModelPicker";
import { Usage, USAGE_INITIAL_STATE, type UsageViewState } from "../overview/Usage";
import { Commits, COMMITS_INITIAL_STATE, type CommitsViewState } from "../overview/Commits";
import { addProjectFlow } from "./NewTaskPage";

const VIEWS = [["live", "实时"], ["usage", "用量"], ["commits", "提交"], ["limits", "额度"]] as const;

export function OverviewPage() {
  const [view, setView] = useState<(typeof VIEWS)[number][0]>("live");
  const [usageState, setUsageState] = useState<UsageViewState>(USAGE_INITIAL_STATE);
  const [commitsState, setCommitsState] = useState<CommitsViewState>(COMMITS_INITIAL_STATE);
  const activeSpace = useStore(activeSpaceOf);
  const projects = useStore(scopedProjectsOf);
  const agents = useStore((s) => s.agents);
  const devices = useStore((s) => s.devices);
  const localId = useStore((s) => s.deviceId);
  const today = (() => { const d = new Date(); return `${d.getMonth() + 1}月${d.getDate()}日 周${"日一二三四五六"[d.getDay()]}`; })();
  return (
    <div className="page">
      <Toolbar title="概览">
        <span className="ctool-date">{today}</span>
        <div className="spacer" />
        <div className="seg" role="tablist" aria-label="概览视图">
          {VIEWS.map(([k, label]) => <button key={k} role="tab" aria-selected={view === k} className={view === k ? "on" : ""} onClick={() => setView(k)}>{label}</button>)}
        </div>
      </Toolbar>
      <div className="page-body">
        <div className="ov">
          {view === "live" ? (
            <LiveView />
          ) : view === "usage" ? (
            <Usage projects={projects} agents={agents} devices={devices} localId={localId} state={usageState} onChange={setUsageState} />
          ) : view === "commits" ? (
            <Commits projects={projects} spaceId={activeSpace?.id ?? null} state={commitsState} onChange={setCommitsState} />
          ) : (
            <Limits />
          )}
        </div>
      </div>
    </div>
  );
}

function Section({ title, count, aside, children }: { title: string; count?: number; aside?: ReactNode; children: ReactNode }) {
  return (
    <section>
      <h2 className="ov-sec">{title}{!!count && <span>{count}</span>}{aside}</h2>
      <div className="ov-card list">{children}</div>
    </section>
  );
}

/** 当前步骤的一句话描述（来自实时事件，没有则不显示）。 */
function stepOf(l: Live | undefined): string | null {
  const it: any = l && Object.values(l.running)[0];
  if (!it) return null;
  if (it.type === "commandExecution") return `运行 ${String(it.command ?? "").replace(/^\S*sh\s+-\w*c\s+/, "").slice(0, 48)}`;
  return it.type === "fileChange" ? "修改文件" : it.type === "webSearch" ? "搜索网页" : null;
}

function LiveView() {
  const allTasks = useStore(scopedTasksOf);
  const projects = useStore(scopedProjectsOf);
  const activeTeam = useStore(activeTeamOf);
  const briefs = useStore((s) => s.briefs);
  const devices = useStore((s) => s.devices);
  const localId = useStore((s) => s.deviceId);
  const live = useStore((s) => s.live);
  const agents = useStore((s) => s.agents);
  const enabledAgents = agents.filter((a) => a.enabled);
  const lastPickedAgent = localStorage.getItem("dp.lastAgent")?.trim() ?? "";
  const activeAgentId =
    (lastPickedAgent && enabledAgents.some((a) => a.id === lastPickedAgent) ? lastPickedAgent : null) ??
    enabledAgents[0]?.id ??
    "";
  const { choice: activeModel, models } = useAgentModel(activeAgentId);
  const [sync, setSync] = useState<SyncStatus | null>(null);
  const [activity, setActivity] = useState<TeamActivityItem[]>([]);
  const [activityScope, setActivityScope] = useState<ActivityScope>("mine");
  const [pick, setPick] = useState<Pick>(null);
  const hub: HubState | null = activeTeam
    ? {
        space_id: activeTeam.space_id,
        team_id: activeTeam.team_id,
        name: activeTeam.name,
        url: activeTeam.url,
        connected: activeTeam.connected,
        user: activeTeam.user,
      }
    : null;
  useEffect(() => onPulse((p) => { if (p.kind === "sync") api.syncStatus().then(setSync).catch(() => {}); }), []);
  useEffect(() => {
    api.syncStatus().then(setSync).catch(() => {});
  }, []);
  useEffect(() => {
    setPick(null);
    if (!activeTeam?.connected) {
      setActivity([]);
      return;
    }
    const sid = activeTeam.space_id;
    const fetchActivity = () => {
      api
        .hub("GET", `/api/activity?limit=60&scope=${activityScope}`, undefined, sid)
        .then((r) => setActivity(r.activity ?? []))
        .catch(() => {});
    };
    fetchActivity();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const un = onHubEvent((ev) => {
      if (
        ev.space_id === sid &&
        (ev.kind === "event" ||
          (ev.kind === "signal" && ["capsules.updated", "kb.updated", "projects.updated"].includes(ev.topic)) ||
          (ev.kind === "stream_status" && ev.mode === "sse"))
      ) {
        clearTimeout(timer);
        timer = setTimeout(fetchActivity, 150);
      }
    });
    return () => {
      clearTimeout(timer);
      un.then((f) => f());
    };
  }, [activeTeam?.space_id, activeTeam?.connected, activityScope]);

  const tasks = allTasks.filter((t) => !t.archived_at);
  const shown = tasks.filter((t) => !pick || (!hub && pick.kind === "device") || (pick.kind === "project" ? t.project_id === pick.id : briefs[t.id]?.exec_device === pick.id));
  const attention = shown.filter(t => needsConfirmation(t, briefs[t.id]));
  const other = shown.filter(t => t.status === "attention" && !needsConfirmation(t, briefs[t.id]));
  const working = shown.filter((t) => t.status === "active");
  const stopped = shown.filter((t) => t.status === "stopped").slice(0, 5);
  const done = shown.filter((t) => t.status === "done").slice(0, 5);
  const now = useNow(tasks.some((t) => t.status === "active" && live[t.id]?.progress?.stage !== "stopping"));
  const place = (t: Task) => {
    const b = briefs[t.id];
    const devName = b ? cleanDeviceName(devices[b.exec_device], b.exec_device) ?? (b.exec_device === localId ? "本机" : null) : null;
    return [t.scratch ? "临时会话" : projects.find((p) => p.id === t.project_id)?.name ?? "独立任务", devName, b?.branch].filter(Boolean).join(" · ");
  };
  const open = (t: Task) => actions.go({ kind: "task", id: t.id });

  return (
    <>
      {((hub && !hub.connected) || sync?.last_error) && <div className="route-banner"><Icon name="alert" />
        {hub && !hub.connected ? "团队中心离线，本机任务可继续。" : "同步失败，其他设备状态可能已过期。"}
      </div>}
      {attention.length > 0 && (
        <Section title="待处理" count={attention.length}>
          {attention.map((t) => <AttentionRow key={t.id} t={t} b={briefs[t.id]} place={place(t)} />)}
        </Section>
      )}
      <Section title="进行中" count={working.length} aside={<button className="link" onClick={() => actions.go({ kind: "new" })}>新建任务</button>}>
        {working.length === 0 && <p className="ov-none">{pick ? "当前筛选下没有进行中的任务" : "没有进行中的任务"}</p>}
        {working.map((t) => {
          const b = briefs[t.id];
          const start = b?.started_at;
          const progress = live[t.id];
          const isStopping = progress?.progress?.stage === "stopping";
          const clockEnd = isStopping ? (progress?.progress?.frozenAt ?? now) : now;
          const step = isStopping
            ? "终止中（正在回收子进程…）"
            : stepOf(progress) || progress?.plan?.plan?.find((x: any) => x.status === "inProgress")?.step ||
              Object.values(progress?.deltas ?? {}).findLast(d => d.kind === "agent")?.text.slice(-70) || "执行中";
          const projName = t.scratch ? "临时会话" : projects.find((p) => p.id === t.project_id)?.name ?? "独立任务";
          const devName = b ? cleanDeviceName(devices[b.exec_device], b.exec_device) ?? (b.exec_device === localId ? "本机" : null) : null;
          const rest = [projName, devName, b?.branch].filter(Boolean).join(" · ");
          return (
            <button key={t.id} className="lrow" onClick={() => open(t)}>
              <AgentMark engine={b?.engine} />
              <span className="lrow-t">
                <b>{t.title}</b>
                <small className="lrow-sub">
                  <span className="run-dots" aria-hidden="true"><i /><i /><i /></span>
                  <span className="lrow-step">{step}</span>
                  <span aria-hidden="true">·</span>
                  <ProjectDot id={t.project_id} />
                  <span className="lrow-place">{rest}</span>
                </small>
              </span>
              <time>{start ? clock(Math.max(0, clockEnd - start)) : ""}</time>
            </button>
          );
        })}
      </Section>
      <LinkMap tasks={tasks} briefs={briefs} projects={projects} me={(hub?.connected && hub.user?.display_name) || "我"}
        devices={devices} localId={localId} hub={hub} sync={sync} engines={enabledAgents.map(a => a.id)} model={activeModel.model ? `${modelName(models, activeModel.model)}${activeModel.effort ? ` · ${effortLabel(activeModel.effort)}` : ""}` : "默认模型"} pick={pick} onPick={setPick} onAddProject={addProjectFlow} />
      {other.length > 0 && <Section title="异常与中断" count={other.length}>
        {other.map(t => <AttentionRow key={t.id} t={t} b={briefs[t.id]} place={place(t)} />)}
      </Section>}
      {stopped.length > 0 && (
        <Section title="已停止" count={stopped.length}>
          {stopped.map((t) => (
            <button key={t.id} className="lrow" onClick={() => open(t)}>
              <Icon name="stop" size={14} className="s-stopped" />
              <span className="lrow-t"><b>{t.title}</b><small>{place(t)} · 手动停止</small></span>
              <time>{timeAgo(t.last_activity_at)}</time>
            </button>
          ))}
        </Section>
      )}
      <Section title="最近完成">
        {done.length === 0 && <p className="ov-none">还没有完成的任务</p>}
        {done.map((t) => {
          const b = briefs[t.id];
          return (
            <button key={t.id} className="lrow" onClick={() => open(t)}>
              <Icon name="check" size={18} className="ok" />
              <span className="lrow-t"><b>{t.title}</b><small>{place(t)}{b?.started_at && b.ended_at ? ` · 用时 ${clock(b.ended_at - b.started_at)}` : ""}</small></span>
              <time>{timeAgo(t.last_activity_at)}</time>
            </button>
          );
        })}
      </Section>
      {hub?.connected && (
        <Section
          title="团队协作动态"
          aside={<button className="link" onClick={() => actions.go({ kind: "capsules" })}>协作胶囊…</button>}
        >
          <TeamActivityFeed
            items={activity}
            me={hub.user}
            scope={activityScope}
            onScopeChange={setActivityScope}
            defaultLimit={5}
            compact
          />
        </Section>
      )}
    </>
  );
}

/** 待处理：需要审批的可直接在此答复；失败的给出原因。 */
function AttentionRow({ t, b, place }: { t: Task; b?: TaskBrief; place: string }) {
  const pending = useStore((s) => s.pendingApprovals);
  const [ask, setAsk] = useState<any>(null);
  const [busy, setBusy] = useState(false);
  const failed = b?.turn_status === "failed";
  useEffect(() => {
    setAsk(null);
    if (!needsConfirmation(t, b)) return;
    let off = false;
    api.taskDetail(t.id).then((d) => {
      if (!off) setAsk([...d.items].reverse().find((i) => i.kind === "approval_request" && pending.has(i.payload?.approvalId))?.payload ?? null);
    }).catch(() => {});
    return () => { off = true; };
  }, [t.id, t.updated_at, pending, b]);
  const answer = async (d: string) => {
    setBusy(true);
    try { await api.respondApproval(ask.approvalId, d); } catch (e) { toastError(e); } finally { setBusy(false); }
  };
  const cmd = ask?.params?.command;
  return (
    <div className="lrow static">
      <span className={"tile " + (failed ? "bad" : "warn")}><Icon name={failed ? "x" : "shield"} /></span>
      <span className="lrow-t">
        <b>{t.title}</b>
        <small>{failed ? `失败：${b?.failure_message ?? "未提供原因"}` : cmd ? <>请求执行 <code>{cmd}</code></> : ask ? (ask.method?.includes("fileChange") ? "请求修改文件" : "请求额外权限") : needsConfirmation(t, b) ? `${place} · 等待确认` : place}</small>
      </span>
      {ask && <><button className="btn" disabled={busy} onClick={() => answer("decline")}>拒绝</button><button className="btn primary" disabled={busy} onClick={() => answer("accept")}>允许一次</button></>}
      <button className="btn" onClick={() => actions.go({ kind: "task", id: t.id })}>打开任务</button>
    </div>
  );
}

export { TeamActivityRow };
