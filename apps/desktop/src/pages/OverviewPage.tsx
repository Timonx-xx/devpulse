import { useEffect, useState, type ReactNode } from "react";
import { api, timeAgo, type CodexProbe, type HubState, type SyncStatus, type Task, type TaskBrief } from "../api";
import { actions, toastError, useStore, type Live } from "../store";
import { Icon } from "../components/Icon";
import { Avatar, STATUS_TEXT } from "../components/Status";
import { Toolbar } from "../components/Toolbar";
import { clock, useNow } from "../time";
import { LinkMap, type Pick } from "../overview/LinkMap";
import { Usage } from "../overview/Usage";
import { addProjectFlow } from "./NewTaskPage";

const VIEWS = [["live", "实时"], ["usage", "用量"], ["limits", "额度"]] as const;

export function OverviewPage() {
  const [view, setView] = useState<(typeof VIEWS)[number][0]>("live");
  const projects = useStore((s) => s.projects);
  const today = (() => { const d = new Date(); return `${d.getMonth() + 1}月${d.getDate()}日 周${"日一二三四五六"[d.getDay()]}`; })();
  return (
    <div className="page">
      <Toolbar />
      <div className="page-body">
        <div className="ov">
          <header className="ov-h">
            <div><h1>概览</h1><span>{today}</span></div>
            <div className="seg" role="tablist" aria-label="概览视图">
              {VIEWS.map(([k, label]) => <button key={k} role="tab" aria-selected={view === k} className={view === k ? "on" : ""} onClick={() => setView(k)}>{label}</button>)}
            </div>
          </header>
          {view === "live" ? <LiveView /> : view === "usage" ? <Usage projects={projects} /> : <Limits />}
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
  const allTasks = useStore((s) => s.tasks);
  const projects = useStore((s) => s.projects);
  const briefs = useStore((s) => s.briefs);
  const devices = useStore((s) => s.devices);
  const localId = useStore((s) => s.deviceId);
  const live = useStore((s) => s.live);
  const [hub, setHub] = useState<HubState | null>(null);
  const [sync, setSync] = useState<SyncStatus | null>(null);
  const [team, setTeam] = useState<any[]>([]);
  const [pick, setPick] = useState<Pick>(null);
  useEffect(() => {
    api.syncStatus().then(setSync).catch(() => {});
    api.hubState().then((h) => {
      setHub(h);
      if (h.connected) api.hub("GET", "/api/tasks").then((r) => setTeam(r.tasks ?? [])).catch(() => {});
    }).catch(() => {});
  }, []);

  const tasks = allTasks.filter((t) => !t.archived_at);
  const shown = tasks.filter((t) => !pick || (pick.kind === "project" ? t.project_id === pick.id : briefs[t.id]?.exec_device === pick.id));
  const attention = tasks.filter((t) => t.status === "attention");
  const working = shown.filter((t) => t.status === "active");
  const done = shown.filter((t) => t.status === "done").slice(0, 5);
  const now = useNow(working.length > 0);
  const place = (t: Task) => {
    const b = briefs[t.id];
    return [t.scratch ? "临时会话" : projects.find((p) => p.id === t.project_id)?.name ?? "独立任务", b && devices[b.exec_device], b?.branch].filter(Boolean).join(" · ");
  };
  const open = (t: Task) => actions.go({ kind: "task", id: t.id });

  const mates = new Map<string, { id: string; name: string; n: number }>();
  for (const t of team) {
    if (t.user_id === hub?.user?.id) continue;
    const m = mates.get(t.user_id) ?? { id: t.user_id, name: t.display_name ?? "?", n: 0 };
    mates.set(t.user_id, { ...m, n: m.n + (t.status === "active" ? 1 : 0) });
  }
  const mine = tasks.filter((t) => t.status === "active").length;
  const say = (n: number) => (n ? `${n} 个进行中` : "空闲");
  const people = [
    { id: "me", name: (hub?.connected && hub.user?.display_name) || "我", sub: say(mine), active: mine > 0 },
    ...[...mates.values()].sort((a, b) => b.n - a.n).map((m) => ({ id: m.id, name: m.name, sub: say(m.n), active: m.n > 0 })),
  ];

  return (
    <>
      {attention.length > 0 && (
        <Section title="待处理" count={attention.length}>
          {attention.map((t) => <AttentionRow key={t.id} t={t} b={briefs[t.id]} place={place(t)} />)}
        </Section>
      )}
      <LinkMap tasks={tasks} briefs={briefs} projects={projects} people={people} devices={devices} localId={localId}
        hubNote={hub?.connected ? "团队中心已连接" : sync?.enabled ? "多设备同步已开启" : "数据只在本机"} pick={pick} onPick={setPick} onAddProject={addProjectFlow} />
      <Section title="进行中" count={working.length} aside={<button className="link" onClick={() => actions.go({ kind: "new" })}>新任务…</button>}>
        {working.length === 0 && <p className="ov-none">{pick ? "这条链路上没有进行中的任务" : "没有进行中的任务"}</p>}
        {working.map((t) => {
          const start = briefs[t.id]?.started_at;
          const step = stepOf(live[t.id]);
          return (
            <button key={t.id} className="lrow" onClick={() => open(t)}>
              <span className="tile"><Icon name="terminal" /></span>
              <span className="lrow-t"><b>{t.title}</b><small>{place(t)}{step && ` · ${step}`}</small></span>
              <time>{start ? clock(now - start) : ""}</time>
            </button>
          );
        })}
      </Section>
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
        <Section title="团队动态" count={Math.min(team.length, 12)}>
          {team.length === 0 ? <p className="ov-none">团队成员暂无同步的任务</p> : team.slice(0, 12).map((t) => <TeamTaskRow key={t.user_id + t.id} t={t} />)}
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
    if (failed) return;
    let off = false;
    api.taskDetail(t.id).then((d) => {
      if (!off) setAsk([...d.items].reverse().find((i) => i.kind === "approval_request" && pending.has(i.payload?.approvalId))?.payload ?? null);
    }).catch(() => {});
    return () => { off = true; };
  }, [t.id, t.updated_at, pending, failed]);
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
        <small>{failed ? `失败：${b?.failure_message ?? "未提供原因"}` : cmd ? <>请求执行 <code>{cmd}</code></> : ask ? (ask.method?.includes("fileChange") ? "请求修改文件" : "请求额外权限") : `${place} · 等你处理`}</small>
      </span>
      {ask && <><button className="btn" disabled={busy} onClick={() => answer("decline")}>拒绝</button><button className="btn primary" disabled={busy} onClick={() => answer("accept")}>允许一次</button></>}
      <button className="btn" onClick={() => actions.go({ kind: "task", id: t.id })}>打开</button>
    </div>
  );
}

function Limits() {
  const [p, setP] = useState<CodexProbe | null>(null);
  useEffect(() => { api.codexProbe().then(setP).catch(() => {}); }, []);
  return (
    <section className="ov-card us-token">
      <div>
        <span className="us-ttl">codex{p?.plan_type ? ` · ${p.account_type === "chatgpt" ? "ChatGPT " : ""}${p.plan_type}` : ""}</span>
        <div className="us-big"><b className="none">—</b></div>
      </div>
      <p>DevPulse 还没有接入额度查询，剩余额度请以 codex 官方显示为准。</p>
    </section>
  );
}

export function TeamTaskRow({ t }: { t: any }) {
  return (
    <div className="lrow static">
      <Avatar name={t.display_name ?? "?"} />
      <span className="lrow-t"><b>{t.title}</b><small>{t.display_name} · {t.project_name ?? "—"}</small></span>
      <span className={"pill s-" + t.status}>{STATUS_TEXT[t.status as Task["status"]] ?? STATUS_TEXT.done}</span>
      <time>{timeAgo(t.last_activity_at)}</time>
    </div>
  );
}
