import { DiffCount } from "../components/DeliveryCard";
import { RunBoard, RunCard } from "../overview/RunCard";
import { approvalSummaryText, resolvePendingApprovals } from "../approvalDock";
import { needsConfirmation } from "../taskGroups";
import { useEffect, useState, type ReactNode } from "react";
import { api, timeAgo, type SyncStatus, type Task, type TaskBrief } from "../api";
import { actions, activeSpaceOf, activeTeamOf, onPulse, scopedProjectsOf, toastError, useStore } from "../store";
import { Icon } from "../components/Icon";
import { TeamActivityFeed, TeamActivityRow } from "../components/TeamActivityFeed";
import { useTeamActivity } from "../overview/useTeamActivity";
import type { ActivityScope } from "../activityFeed";
import { Toolbar } from "../components/Toolbar";
import { clock, useNow } from "../time";
import { LinkMap, type Pick } from "../overview/LinkMap";
import { bucketName, bucketOf, indexProjects, matchesPick, orderedSpaces } from "../overview/linkModel";
import { SkeletonList } from "../components/Status";
import { Tag } from "../components/Tag";
import { cleanDeviceName } from "../deviceName";
import { Limits } from "../overview/Limits";
import { Usage, USAGE_INITIAL_STATE, type UsageViewState } from "../overview/Usage";
import { UsageShare, type UsageShareState } from "../overview/UsageShare";
import { Commits, COMMITS_INITIAL_STATE, type CommitsViewState } from "../overview/Commits";
import { addProjectFlow } from "./NewTaskPage";

const VIEWS = [["live", "实时"], ["usage", "用量"], ["commits", "提交"], ["limits", "额度"]] as const;

export function OverviewPage() {
  const [view, setView] = useState<(typeof VIEWS)[number][0]>("live");
  const [usageState, setUsageState] = useState<UsageViewState>(USAGE_INITIAL_STATE);
  const [share, setShare] = useState<UsageShareState | null>(null);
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
          {VIEWS.map(([k, label]) => <button key={k} role="tab" aria-selected={view === k} className={view === k ? "on" : ""} onClick={() => { setShare(null); setView(k); }}>{label}</button>)}
        </div>
      </Toolbar>
      <div className="page-body">
        <div className="ov">
          {view === "live" ? (
            <LiveView />
          ) : view === "usage" ? (
            share
              ? <UsageShare agents={agents} state={share} onChange={setShare} onBack={() => setShare(null)} />
              : <Usage projects={projects} agents={agents} devices={devices} localId={localId} state={usageState} onChange={setUsageState} onShare={setShare} />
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

/** 历史分组默认只列最近几条，标题写真实总数，可就地展开。 */
const RECENT = 5;

function Group({ title, tasks, limit = Infinity, children }: { title: string; tasks: Task[]; limit?: number; children: (t: Task) => ReactNode }) {
  const [all, setAll] = useState(false);
  if (!tasks.length) return null;
  return (
    <div className="ov-group" role="group" aria-label={title}>
      <h3>{title} · {tasks.length}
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
  const details = useStore((s) => s.details);
  const pending = useStore((s) => s.pendingApprovals);
  const devices = useStore((s) => s.devices);
  const localId = useStore((s) => s.deviceId);
  const live = useStore((s) => s.live);
  const agents = useStore((s) => s.agents);
  const [sync, setSync] = useState<SyncStatus | null>(null);
  const [activityScope, setActivityScope] = useState<ActivityScope>("mine");
  const [picked, setPick] = useState<Pick>(null);
  const [scope, setScope] = useState<string | null>(null);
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
  const matches = (t: Task) => matchesPick(t, pick, index);
  const onDevice = (t: Task) => !scope || (briefs[t.id]?.exec_device || localId) === scope;

  const tasks = allTasks.filter((t) => !t.archived_at && (spaceName.has(t.space_id) || t.space_id === activeId)).sort((a, b) => rank(a) - rank(b));
  const own = tasks.filter((t) => t.space_id === activeId && matches(t));
  const hasLivePending = (t: Task) => !t.archived_at && t.status === "attention" && resolvePendingApprovals(details?.[t.id], pending).items.length > 0;
  const attention = tasks.filter((t) => needsConfirmation(t, briefs[t.id]) || hasLivePending(t));
  const attentionIds = new Set(attention.map((t) => t.id));
  const working = tasks.filter((t) => t.status === "active" && matches(t) && onDevice(t));
  // 停下的接力留在原位，能看到停在哪一棒；待处理里同时有入口
  const heldRelays = attention.filter((t) => briefs[t.id]?.relay && briefs[t.id].relay!.status !== "done" && matches(t) && onDevice(t));
  const other = own.filter((t) => t.status === "attention" && !attentionIds.has(t.id));
  const done = own.filter((t) => t.status === "done");
  const stopped = own.filter((t) => t.status === "stopped");
  const diffTotals = useStore((s) => s.diffTotals);
  // 最近完成只补前几条的增删行数
  const recentIds = done.slice(0, RECENT).filter((t) => briefs[t.id]?.exec_device === localId).map((t) => t.id).join(",");
  useEffect(() => { if (recentIds) void actions.fetchDiffTotals(recentIds.split(",")); }, [recentIds]);
  const now = useNow(working.some((t) => live[t.id]?.progress?.stage !== "stopping"));

  const place = (t: Task) => {
    const b = briefs[t.id];
    // 任务都在本机执行，只有由其他设备执行时才写设备名。
    const device = b && b.exec_device !== localId ? cleanDeviceName(devices[b.exec_device], b.exec_device) : null;
    return [bucketName(bucketOf(t, index), index), device, b?.branch].filter(Boolean).join(" · ");
  };
  /** 运行卡写明「空间 · 设备」；项目在卡头，分支单独一行。 */
  const where = (t: Task) => {
    const d = briefs[t.id]?.exec_device;
    return [spaceName.get(t.space_id), d && (cleanDeviceName(devices[d], d) ?? (d === localId ? "本机" : "其他设备"))].filter(Boolean).join(" · ");
  };
  const filterName = pick && (pick.id === null ? spaceName.get(pick.spaceId) ?? "当前空间" : bucketName(pick.id, index));
  const tag = (t: Task) => t.space_id !== activeId && order.length > 1 && <Tag title={`所属空间：${spaceName.get(t.space_id)}`}>{spaceName.get(t.space_id)}</Tag>;
  /** 打开其他空间的任务时先切换过去，避免侧栏与正文属于不同空间。 */
  const open = (t: Task) => {
    if (t.space_id !== activeId) actions.selectSpace(t.space_id);
    actions.go({ kind: "task", id: t.id });
  };
  const onPick = (p: Pick) => {
    setPick(p);
    if (p) setScope((d) => (d && !tasks.some((t) => matchesPick(t, p, index) && (briefs[t.id]?.exec_device || localId) === d) ? null : d));
    if (p && p.spaceId !== activeId) actions.selectSpace(p.spaceId);
  };

  const history = other.length + done.length + stopped.length > 0;
  const empty = () => {
    if (!tasksLoaded) return <SkeletonList rows={2} label="正在加载任务" />;
    const line = (text: string, action: string, onClick: () => void) =>
      <div className="ov-line"><span>{text}</span><button type="button" className="link" onClick={onClick}>{action}</button></div>;
    if (pick) return line(own.length ? `「${filterName}」的任务都在待处理中` : `「${filterName}」还没有任务`, "显示全部", () => setPick(null));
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
        <section className="ov-panel" aria-label="待处理">
          <div className="ov-group">
            <h3>待处理 · {attention.length}<span className="ov-badge">等待确认</span></h3>
            {attention.map((t) => <AttentionRow key={t.id} t={t} b={briefs[t.id]} project={bucketName(bucketOf(t, index), index)} place={place(t)} tag={tag(t)} onOpen={() => open(t)} />)}
          </div>
        </section>
      )}
      <LinkMap tasks={tasks} briefs={briefs} projects={projects} spaces={spaces} hubSpaces={hubSpaces} activeSpaceId={activeId}
        devices={devices} syncDevices={sync?.enabled ? sync.devices : undefined} localId={localId} engines={agents.filter((a) => a.enabled).map((a) => a.id)}
        pick={pick} onPick={onPick} scope={scope} onScope={(id) => { setScope(id); setPick(null); }} onAddProject={addProjectFlow}>
        <RunBoard key={`${pick?.spaceId}|${pick?.id}|${scope}`} tasks={[...working, ...heldRelays]} held={heldRelays.length} filter={filterName} onClear={() => setPick(null)}
          empty={history ? <div className="ov-line"><span>没有运行中的任务</span><button type="button" className="link" onClick={() => actions.go({ kind: "new" })}>新建任务</button></div> : empty()}>
          {(t, list) => <RunCard key={t.id} t={t} b={briefs[t.id]} project={bucketName(bucketOf(t, index), index)} place={where(t)} list={list} now={now} onOpen={() => open(t)} />}
        </RunBoard>
      </LinkMap>
      {history && <section className="ov-panel" aria-label="任务记录">
          <Group key={`other|${activeId}|${pick?.id}`} title="异常与中断" tasks={other}>
            {(t) => <AttentionRow key={t.id} t={t} b={briefs[t.id]} project={bucketName(bucketOf(t, index), index)} place={place(t)} onOpen={() => open(t)} />}
          </Group>
          <Group key={`done|${activeId}|${pick?.id}`} title="最近完成" tasks={done} limit={RECENT}>
            {(t) => {
              const b = briefs[t.id], d = diffTotals[t.id];
              return (
                <button key={t.id} type="button" className="lrow" onClick={() => open(t)}>
                  <span className="tile ok"><Icon name="check" /></span>
                  <span className="lrow-t"><b>{t.title}</b><small>{place(t)}{b?.started_at && b.ended_at ? ` · 用时 ${clock(b.ended_at - b.started_at)}` : ""}</small></span>
                  {!!d && d.additions + d.deletions > 0 && <DiffCount add={d.additions} del={d.deletions} />}
                  <time>{timeAgo(t.last_activity_at)}</time>
                </button>
              );
            }}
          </Group>
          <Group key={`stopped|${activeId}|${pick?.id}`} title="已停止" tasks={stopped} limit={RECENT}>
            {(t) => (
              <button key={t.id} type="button" className="lrow" onClick={() => open(t)}>
                <span className="tile"><Icon name="stop" /></span>
                <span className="lrow-t"><b>{t.title}</b><small>{place(t)} · 手动停止</small></span>
                <time>{timeAgo(t.last_activity_at)}</time>
              </button>
            )}
          </Group>
      </section>}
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
function AttentionRow({ t, b, project, place, tag, onOpen }: { t: Task; b?: TaskBrief; project: string; place: string; tag?: ReactNode; onOpen: () => void }) {
  const pending = useStore((s) => s.pendingApprovals);
  const cachedDetail = useStore((s) => s.details?.[t.id]);
  const cachedView = resolvePendingApprovals(cachedDetail, pending);
  const cachedAsk = cachedView.items.at(-1)?.payload ?? null;
  const [fetchedAsk, setFetchedAsk] = useState<{ payload: any; count: number } | null>(null);
  const [busy, setBusy] = useState(false);
  const failed = b?.turn_status === "failed";
  const waiting = needsConfirmation(t, b) || (!t.archived_at && t.status === "attention" && !failed);
  useEffect(() => {
    setFetchedAsk(null);
    if (!waiting) return;
    let off = false;
    api.taskDetail(t.id).then((d) => {
      if (off || !d) return;
      const view = resolvePendingApprovals(d, pending);
      const latest = view.items.at(-1)?.payload ?? null;
      setFetchedAsk(latest ? { payload: latest, count: view.items.length } : null);
    }).catch(() => {});
    return () => { off = true; };
  }, [t.id, t.updated_at, t.last_activity_at, pending, b, waiting]);
  const ask = fetchedAsk?.payload ?? cachedAsk;
  const pendingCount = fetchedAsk?.count ?? cachedView.items.length;
  const answer = async (d: string) => {
    if (!ask?.approvalId) return;
    setBusy(true);
    try { await api.respondApproval(ask.approvalId, d); } catch (e) { toastError(e); } finally { setBusy(false); }
  };
  const cmd = ask?.params?.command;
  const why = failed
    ? `失败：${b?.failure_message ?? "未提供原因"}`
    : cmd
      ? <code>{cmd}</code>
      : ask
        ? approvalSummaryText(ask)
        : null;
  return (
    <div className="lrow">
      <button type="button" className="lrow-hit" aria-label={`打开任务：${t.title}`} onClick={onOpen} />
      <span className={"tile " + (waiting ? "warn" : "bad")}><Icon name={waiting ? "shield" : "alert"} /></span>
      <span className="lrow-t"><b>{t.title}</b><small>{why ? <>{project} · {why}{pendingCount > 1 ? `（共 ${pendingCount} 条待审批）` : ""}</> : waiting ? `${place} · 等待确认` : place}</small></span>
      {tag}
      {ask ? <><button type="button" className="btn primary" disabled={busy} onClick={() => void answer("accept")}>允许一次</button><button type="button" className="btn" disabled={busy} onClick={() => void answer("decline")}>拒绝</button></>
        : <button type="button" className="btn" onClick={onOpen}>打开任务</button>}
    </div>
  );
}

export { TeamActivityRow };
