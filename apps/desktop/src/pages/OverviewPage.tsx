import { AgentMark } from "../components/AgentMark";
import { needsConfirmation } from "../taskGroups";
import { useEffect, useState, type ReactNode } from "react";
import { ProjectDot } from "../components/SessionInfo";
import { api, timeAgo, type SyncStatus, type Task, type TaskBrief } from "../api";
import { actions, activeSpaceOf, activeTeamOf, onPulse, scopedProjectsOf, toastError, useStore, type Live } from "../store";
import { Icon } from "../components/Icon";
import { TeamActivityFeed, TeamActivityRow } from "../components/TeamActivityFeed";
import { useTeamActivity } from "../overview/useTeamActivity";
import type { ActivityScope } from "../activityFeed";
import { Toolbar } from "../components/Toolbar";
import { clock, useNow } from "../time";
import { LinkMap, type Pick } from "../overview/LinkMap";
import { bucketName, bucketOf, indexProjects, orderedSpaces } from "../overview/linkModel";
import { SkeletonList } from "../components/Status";
import { Tag } from "../components/Tag";
import { cleanDeviceName } from "../deviceName";
import { Limits } from "../overview/Limits";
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

/** 当前步骤的一句话描述（来自实时事件，没有则不显示）。 */
function stepOf(l: Live | undefined): string | null {
  const it: any = l && Object.values(l.running)[0];
  if (!it) return null;
  if (it.type === "commandExecution") return `运行 ${String(it.command ?? "").replace(/^\S*sh\s+-\w*c\s+/, "").slice(0, 48)}`;
  return it.type === "fileChange" ? "修改文件" : it.type === "webSearch" ? "搜索网页" : null;
}

/** 历史分组默认只列最近几条，标题写真实总数，可就地展开。 */
const RECENT = 5;

function Group({ title, tasks, limit = Infinity, children }: { title: string; tasks: Task[]; limit?: number; children: (t: Task) => ReactNode }) {
  const [all, setAll] = useState(false);
  if (!tasks.length) return null;
  return (
    <div className="ov-group" role="group" aria-label={title}>
      <h3>{title}<span>{tasks.length}</span>
        {tasks.length > limit && <button type="button" className="link" aria-expanded={all} onClick={() => setAll(!all)}>{all ? "收起" : "显示全部"}</button>}
      </h3>
      {(all ? tasks : tasks.slice(0, limit)).map(children)}
    </div>
  );
}

function LiveView() {
  // 所有空间的任务都在本机状态里：待处理与进行中跨空间汇总，其余只看当前空间。
  const allTasks = useStore((s) => s.tasks);
  const tasksLoaded = useStore((s) => s.tasksLoaded);
  const projects = useStore((s) => s.projects);
  const spaces = useStore((s) => s.spaces);
  const hubSpaces = useStore((s) => s.hubSpaces);
  const activeId = useStore((s) => activeSpaceOf(s)?.id ?? null);
  const hub = useStore(activeTeamOf);
  const briefs = useStore((s) => s.briefs);
  const devices = useStore((s) => s.devices);
  const localId = useStore((s) => s.deviceId);
  const live = useStore((s) => s.live);
  const agents = useStore((s) => s.agents);
  const [sync, setSync] = useState<SyncStatus | null>(null);
  const [activityScope, setActivityScope] = useState<ActivityScope>("mine");
  const [picked, setPick] = useState<Pick>(null);
  useEffect(() => onPulse((p) => { if (p.kind === "sync") api.syncStatus().then(setSync).catch(() => {}); }), []);
  useEffect(() => {
    api.syncStatus().then(setSync).catch(() => {});
  }, []);
  // 从别处切换空间后清掉旧筛选；点其他空间的项目时，筛选与空间一起切换，不会被清掉。
  useEffect(() => setPick((p) => (p?.spaceId === activeId ? p : null)), [activeId]);
  const pick = picked?.spaceId === activeId ? picked : null;
  const activity = useTeamActivity(hub?.space_id ?? null, !!hub?.connected, activityScope);

  const order = orderedSpaces(spaces, hubSpaces);
  const spaceName = new Map(order.map((s) => [s.id, s.name]));
  const rank = (t: Task) => (t.space_id === activeId ? -1 : order.findIndex((s) => s.id === t.space_id));
  const index = indexProjects(projects);
  const matches = (t: Task) => !pick || (t.space_id === pick.spaceId && bucketOf(t, index) === pick.id);

  const tasks = allTasks.filter((t) => !t.archived_at && (spaceName.has(t.space_id) || t.space_id === activeId)).sort((a, b) => rank(a) - rank(b));
  const own = tasks.filter((t) => t.space_id === activeId && matches(t));
  const attention = tasks.filter((t) => needsConfirmation(t, briefs[t.id]));
  const working = tasks.filter((t) => t.status === "active" && matches(t));
  const other = own.filter((t) => t.status === "attention" && !needsConfirmation(t, briefs[t.id]));
  const done = own.filter((t) => t.status === "done");
  const stopped = own.filter((t) => t.status === "stopped");
  const now = useNow(working.some((t) => live[t.id]?.progress?.stage !== "stopping"));

  const place = (t: Task) => {
    const b = briefs[t.id];
    // 任务都在本机执行，只有由其他设备执行时才写设备名。
    const device = b && b.exec_device !== localId ? cleanDeviceName(devices[b.exec_device], b.exec_device) : null;
    return [bucketName(bucketOf(t, index), index), device, b?.branch].filter(Boolean).join(" · ");
  };
  const tag = (t: Task) => t.space_id !== activeId && order.length > 1 && <Tag title={`所属空间：${spaceName.get(t.space_id)}`}>{spaceName.get(t.space_id)}</Tag>;
  /** 打开其他空间的任务时先切换过去，避免侧栏与正文属于不同空间。 */
  const open = (t: Task) => {
    if (t.space_id !== activeId) actions.selectSpace(t.space_id);
    actions.go({ kind: "task", id: t.id });
  };
  const onPick = (p: Pick) => {
    setPick(p);
    if (p && p.spaceId !== activeId) actions.selectSpace(p.spaceId);
  };

  const empty = () => {
    if (!tasksLoaded) return <SkeletonList rows={2} label="正在加载任务" />;
    const line = (text: string, action: string, onClick: () => void) =>
      <div className="ov-line"><span>{text}</span><button type="button" className="link" onClick={onClick}>{action}</button></div>;
    if (pick) return line(own.length ? `「${bucketName(pick.id, index)}」的任务都在待处理中` : `「${bucketName(pick.id, index)}」还没有任务`, "显示全部", () => setPick(null));
    if (own.length) return line("任务都在待处理中，处理后会继续执行。", "新建任务", () => actions.go({ kind: "new" }));
    if (!projects.some((p) => p.space_id === activeId)) return line("添加一个本地仓库后，就能在这里派活。", "添加项目", addProjectFlow);
    return line("还没有任务。选一个项目，把要做的事交给 Agent。", "新建任务", () => actions.go({ kind: "new" }));
  };

  return (
    <>
      {((hub && !hub.connected) || sync?.last_error) && <div className="route-banner"><Icon name="alert" />
        {hub && !hub.connected ? "团队中心离线，本机任务可继续。" : "同步失败，其他设备状态可能已过期。"}
      </div>}
      {attention.length > 0 && (
        <section aria-label="待处理">
          <h2 className="ov-sec">待处理<span>{attention.length}</span></h2>
          <div className="ov-panel"><div className="ov-group">
            {attention.map((t) => <AttentionRow key={t.id} t={t} b={briefs[t.id]} place={place(t)} tag={tag(t)} onOpen={() => open(t)} />)}
          </div></div>
        </section>
      )}
      <LinkMap tasks={tasks} briefs={briefs} projects={projects} spaces={spaces} hubSpaces={hubSpaces} activeSpaceId={activeId}
        devices={devices} localId={localId} engines={agents.filter((a) => a.enabled).map((a) => a.id)}
        pick={pick} onPick={onPick} onOpenSpace={(id) => actions.selectSpace(id)} onAddProject={addProjectFlow} />
      <section aria-label="任务">
        <h2 className="ov-sec">任务<button type="button" className="link" onClick={() => actions.go({ kind: "new" })}>新建任务</button></h2>
        <div className="ov-panel">
          {!(working.length || other.length || done.length || stopped.length) && empty()}
          <Group title="进行中" tasks={working}>
            {(t) => {
              const b = briefs[t.id];
              const progress = live[t.id];
              const isStopping = progress?.progress?.stage === "stopping";
              const clockEnd = isStopping ? (progress?.progress?.frozenAt ?? now) : now;
              const step = isStopping
                ? "终止中（正在回收子进程…）"
                : stepOf(progress) || progress?.plan?.plan?.find((x: any) => x.status === "inProgress")?.step ||
                  Object.values(progress?.deltas ?? {}).findLast(d => d.kind === "agent")?.text.slice(-70) || "执行中";
              return (
                <button key={t.id} type="button" className="lrow" onClick={() => open(t)}>
                  <AgentMark engine={b?.engine} />
                  <span className="lrow-t">
                    <b>{t.title}</b>
                    <small className="lrow-sub">
                      <span className="run-dots" aria-hidden="true"><i /><i /><i /></span>
                      <span className="lrow-step">{step}</span>
                      <span aria-hidden="true">·</span>
                      <ProjectDot id={t.project_id} />
                      <span className="lrow-place">{place(t)}</span>
                    </small>
                  </span>
                  {tag(t)}
                  <time>{b?.started_at ? clock(Math.max(0, clockEnd - b.started_at)) : ""}</time>
                </button>
              );
            }}
          </Group>
          <Group key={`other|${activeId}|${pick?.id}`} title="异常与中断" tasks={other}>
            {(t) => <AttentionRow key={t.id} t={t} b={briefs[t.id]} place={place(t)} onOpen={() => open(t)} />}
          </Group>
          <Group key={`done|${activeId}|${pick?.id}`} title="最近完成" tasks={done} limit={RECENT}>
            {(t) => {
              const b = briefs[t.id];
              return (
                <button key={t.id} type="button" className="lrow" onClick={() => open(t)}>
                  <Icon name="check" size={18} className="ok" />
                  <span className="lrow-t"><b>{t.title}</b><small>{place(t)}{b?.started_at && b.ended_at ? ` · 用时 ${clock(b.ended_at - b.started_at)}` : ""}</small></span>
                  <time>{timeAgo(t.last_activity_at)}</time>
                </button>
              );
            }}
          </Group>
          <Group key={`stopped|${activeId}|${pick?.id}`} title="已停止" tasks={stopped} limit={RECENT}>
            {(t) => (
              <button key={t.id} type="button" className="lrow" onClick={() => open(t)}>
                <Icon name="stop" size={14} className="s-stopped" />
                <span className="lrow-t"><b>{t.title}</b><small>{place(t)} · 手动停止</small></span>
                <time>{timeAgo(t.last_activity_at)}</time>
              </button>
            )}
          </Group>
        </div>
      </section>
      {hub && (
        <TeamActivityFeed
          items={activity.items}
          status={activity.status}
          onRetry={activity.retry}
          me={hub.user}
          scope={activityScope}
          onScopeChange={setActivityScope}
          defaultLimit={5}
          compact
          lead={<h2 className="ov-sec">团队协作动态</h2>}
          aside={<button type="button" className="link" onClick={() => actions.go({ kind: "team", tab: "activity", at: Date.now() })}>在团队页查看</button>}
        />
      )}
    </>
  );
}

/** 待处理：需要审批的可直接在此答复；失败的给出原因。 */
function AttentionRow({ t, b, place, tag, onOpen }: { t: Task; b?: TaskBrief; place: string; tag?: ReactNode; onOpen: () => void }) {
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
      {tag}
      {ask && <><button className="btn" disabled={busy} onClick={() => answer("decline")}>拒绝</button><button className="btn primary" disabled={busy} onClick={() => answer("accept")}>允许一次</button></>}
      <button className="btn" onClick={onOpen}>打开任务</button>
    </div>
  );
}

export { TeamActivityRow };
