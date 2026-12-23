import { useEffect, useMemo, useState } from "react";
import { api, errText, sameRemoteUrl, timeAgo, type CapsuleContext, type CapsuleItem, type HubState, type TaskDetail } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { CapsuleContextCard, CapsuleMetaPills } from "../components/CapsuleCard";
import { Dialog } from "../components/Dialog";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { Avatar } from "../components/Status";
import { Toolbar } from "../components/Toolbar";
import { addProjectFlow } from "./NewTaskPage";
import { TeamTaskRow } from "./OverviewPage";

export interface CapsuleDraft {
  title: string;
  body: string;
  project_remote: string | null;
  task_title: string | null;
  source_target?: string | null;
  to?: string;
}

let pendingDraft: CapsuleDraft | null = null;

/** 从任务发起接力胶囊：自动关联该任务工作区以采集完整结构化现场。 */
export function startCapsuleFromTask(detail: TaskDetail, projectRemote: string | null) {
  pendingDraft = {
    title: `接力：${detail.task.title}`,
    body: "",
    project_remote: projectRemote,
    task_title: detail.task.title,
    source_target: `task:${detail.task.id}`,
  };
  actions.go({ kind: "team" });
}

const STATUS_LABEL: Record<string, string> = { open: "待接收", accepted: "处理中", done: "已完成", declined: "已退回" };

export function TeamPage() {
  const [hub, setHub] = useState<HubState | null>(null);
  useEffect(() => {
    api.hubState().then(setHub);
  }, []);
  if (!hub) return <div className="page"><Toolbar title="团队" /><div className="center muted">加载中…</div></div>;
  return hub.connected ? <TeamHome hub={hub} onLogout={async (expired) => {
    if (!expired) await api.hubLogout().catch((e) => toastError(e));
    else toast("团队登录已失效", "请重新登录", "info");
    localStorage.removeItem("dp.hubCursor");
    setHub(await api.hubState());
  }} /> : <Connect initialUrl={hub.url} onDone={setHub} />;
}

function Connect({ initialUrl, onDone }: { initialUrl: string | null; onDone: (h: HubState) => void }) {
  const [mode, setMode] = useState<"login" | "register" | "setup">("login");
  const [url, setUrl] = useState(initialUrl ?? "http://");
  const [f, setF] = useState({ username: "", password: "", display_name: "", invite_code: "" });
  const [busy, setBusy] = useState(false);
  const submit = async () => {
    setBusy(true);
    try {
      const state = await api.hubAuth(url, mode, f);
      localStorage.removeItem("dp.hubCursor");
      onDone(state);
      toast("已连接团队中心", url, "success");
    } catch (e) {
      toastError(e, "连接失败");
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="page">
      <Toolbar title="团队" />
      <div className="page-body narrow connect">
        <h2>连接团队中心</h2>
        <p className="muted">单人使用无需任何中心。需要团队协作（通讯录、邀请、#H 胶囊接力、团队任务动态）时，连接自托管的 DevPulse Hub。</p>
        <div className="card">
          <div className="seg">
            {(["login", "register", "setup"] as const).map((m) => (
              <button key={m} className={mode === m ? "on" : ""} onClick={() => setMode(m)}>
                {m === "login" ? "登录" : m === "register" ? "邀请码加入" : "初始化中心"}
              </button>
            ))}
          </div>
          <label className="field">团队中心地址<input className="input" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="http://192.168.1.10:7878" /></label>
          {mode === "register" && <label className="field">邀请码<input className="input" value={f.invite_code} onChange={(e) => setF({ ...f, invite_code: e.target.value })} /></label>}
          <label className="field">用户名<input className="input" value={f.username} onChange={(e) => setF({ ...f, username: e.target.value })} /></label>
          {mode !== "login" && <label className="field">显示名<input className="input" value={f.display_name} onChange={(e) => setF({ ...f, display_name: e.target.value })} /></label>}
          <label className="field">密码<input className="input" type="password" value={f.password} onChange={(e) => setF({ ...f, password: e.target.value })} onKeyDown={(e) => e.key === "Enter" && submit()} /></label>
          {mode === "setup" && <p className="muted small">仅当中心还没有任何账号时可用：创建首个管理员。</p>}
          <button className="btn primary" disabled={busy} onClick={submit}>{busy ? "连接中…" : "连接"}</button>
        </div>
        <p className="muted small">部署中心：在服务器运行 <code>devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data</code>（单二进制 + SQLite）。</p>
      </div>
    </div>
  );
}

function TeamHome({ hub, onLogout }: { hub: HubState; onLogout: (expired?: boolean) => void }) {
  const [tab, setTab] = useState<"capsules" | "contacts" | "tasks">("capsules");
  const [box, setBox] = useState<"inbox" | "outbox">("inbox");
  const [capsules, setCapsules] = useState<CapsuleItem[]>([]);
  const [contacts, setContacts] = useState<any[]>([]);
  const [tasks, setTasks] = useState<any[]>([]);
  const [invites, setInvites] = useState<any[]>([]);
  const [draft, setDraft] = useState<CapsuleDraft | null>(pendingDraft);
  const [openId, setOpenId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const isAdmin = hub.user?.role === "admin";

  const manage = async (u: any, label: string, change: { role?: string; disabled?: boolean; revoke?: boolean }) => {
    if (!await confirmDialog(label, <p>确认对 @{u.username} 执行「{label}」？变更角色、停用或吊销后，该成员需要重新登录。</p>)) return;
    try {
      await api.hub("POST", `/api/members/${u.id}`, change);
      await load();
    } catch (e) { toastError(e); }
  };

  const load = async () => {
    try {
      const [c, u, t] = await Promise.all([api.hub("GET", `/api/capsules?box=${box}`), api.hub("GET", "/api/contacts"), api.hub("GET", "/api/tasks")]);
      setCapsules(c.capsules ?? []);
      setContacts(u.users ?? []);
      setTasks(t.tasks ?? []);
      if (isAdmin) setInvites((await api.hub("GET", "/api/invites")).invites ?? []);
      setError(null);
    } catch (e) {
      if (!(await api.hubState()).connected) return onLogout(true);
      setError(errText(e));
    }
  };
  useEffect(() => {
    pendingDraft = null;
    load();
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
  }, [box]);

  return (
    <div className="page">
      <Toolbar title="团队">
        <div className="seg">
          <button className={tab === "capsules" ? "on" : ""} onClick={() => setTab("capsules")}>胶囊箱</button>
          <button className={tab === "contacts" ? "on" : ""} onClick={() => setTab("contacts")}>通讯录</button>
          <button className={tab === "tasks" ? "on" : ""} onClick={() => setTab("tasks")}>团队任务</button>
        </div>
        <div className="spacer" data-tauri-drag-region />
        <span className="crumb" title={hub.url ?? ""}>{hub.user?.display_name}<i />{hub.url?.replace(/^https?:\/\//, "")}</span>
        <button className="btn small" onClick={async () => { if (await confirmDialog("断开团队中心", <p>断开后本机数据不受影响。</p>)) onLogout(); }}>断开</button>
      </Toolbar>
      {error && <div className="banner warn"><Icon name="alert" />{error}</div>}
      <div className="page-body narrow">
        {tab === "capsules" && (
          <>
            <div className="row-flex">
              <div className="seg">
                <button className={box === "inbox" ? "on" : ""} onClick={() => setBox("inbox")}>收到的</button>
                <button className={box === "outbox" ? "on" : ""} onClick={() => setBox("outbox")}>发出的</button>
              </div>
              <div className="spacer" />
              <button className="btn primary small" onClick={() => setDraft({ title: "", body: "", project_remote: null, task_title: null })}><Icon name="plus" size={14} />发起胶囊</button>
            </div>
            {capsules.length === 0 && <div className="empty"><Icon name="relay" size={26} className="empty-i" />暂无胶囊。胶囊可自动打包项目、分支、最近提交、改动 Diff 与任务上下文，接收方一键恢复现场继续派活。</div>}
            {capsules.map((c) => {
              const previewText = (c.body || c.context?.task?.last_summary || c.context?.task?.goal || "").replace(/\s+/g, " ").trim();
              return (
                <button key={c.id} className="capsule-card" onClick={() => setOpenId(c.id)}>
                  <div className="cap-card-top">
                    <span className="cap-no">#H-{c.no}</span>
                    <span className="cap-t">{c.title}</span>
                    <span className={"cap-st " + c.status}>{STATUS_LABEL[c.status] ?? c.status}</span>
                  </div>
                  <CapsuleMetaPills context={c.context} projectRemote={c.project_remote} />
                  {previewText && <div className="cap-preview">{previewText}</div>}
                  <div className="cap-card-foot">
                    <span className="muted small">
                      {box === "inbox" ? `来自 ${c.from_name}` : `给 ${c.to_name}`} · {timeAgo(c.updated_at)}
                      {c.comments ? ` · ${c.comments} 条回复` : ""}
                    </span>
                    {box === "inbox" && ["open", "accepted"].includes(c.status) && c.context && (
                      <span className="cap-ready-hint"><Icon name="spark" size={11} />含结构化现场 · 可一键恢复</span>
                    )}
                  </div>
                </button>
              );
            })}
          </>
        )}
        {tab === "contacts" && (
          <>
            <div className="list">{contacts.map((u) => (
              <div key={u.id} className="contact">
                <Avatar name={u.display_name} online={!!u.online && !u.disabled} />
                <div className="contact-t"><b>{u.display_name}</b><span className="muted small">@{u.username}{u.role === "admin" ? " · 管理员" : ""} · {u.disabled ? "已停用" : u.online ? "在线" : u.last_seen ? `${timeAgo(u.last_seen)}活跃` : "未上线"}</span></div>
                <div className="spacer" />
                {isAdmin && u.id !== hub.user?.id && <>
                  {!u.disabled && <>
                    <button className="link small" onClick={() => manage(u, u.role === "admin" ? "改为成员" : "设为管理员", { role: u.role === "admin" ? "member" : "admin" })}>{u.role === "admin" ? "改为成员" : "设为管理员"}</button>
                    <button className="link small" onClick={() => manage(u, "吊销全部令牌", { revoke: true })}>吊销令牌</button>
                  </>}
                  <button className="link small" onClick={() => manage(u, u.disabled ? "启用" : "停用", { disabled: !u.disabled })}>{u.disabled ? "启用" : "停用"}</button>
                </>}
                {!u.disabled && u.id !== hub.user?.id && <button className="link small" onClick={() => { setDraft({ title: "", body: "", project_remote: null, task_title: null, to: u.id }); setTab("capsules"); }}>发胶囊</button>}
              </div>
            ))}</div>
            {isAdmin && (
              <div className="card">
                <div className="row-flex"><b>邀请成员</b><div className="spacer" />
                  <button className="btn small" onClick={async () => {
                    try {
                      const r = await api.hub("POST", "/api/invites", { role: "member", max_uses: 5, ttl_hours: 72 });
                      await navigator.clipboard.writeText(r.invite.code).catch(() => {});
                      toast("已生成邀请码（已复制）", r.invite.code, "success");
                      load();
                    } catch (e) { toastError(e); }
                  }}>生成邀请码</button>
                </div>
                {invites.map((i) => (
                  <div key={i.code} className="invite"><code>{i.code}</code> · 已用 {i.used}/{i.max_uses} · {i.expires_at < Date.now() ? "已过期" : `有效至 ${new Date(i.expires_at).toLocaleString()}`}</div>
                ))}
              </div>
            )}
          </>
        )}
        {tab === "tasks" && (
          <>
            {tasks.length === 0 && <div className="empty"><Icon name="team" size={26} className="empty-i" />团队成员还没有同步任务（成员连接中心后，任务状态每 20 秒同步一次）。</div>}
            {tasks.length > 0 && <div className="list">{tasks.map((t) => <TeamTaskRow key={t.user_id + t.id} t={t} />)}</div>}
          </>
        )}
      </div>
      {draft && <NewCapsule draft={draft} contacts={contacts.filter((u) => !u.disabled && u.id !== hub.user?.id)} onClose={() => setDraft(null)} onSent={() => { setDraft(null); setBox("outbox"); load(); }} />}
      {openId && <CapsuleView id={openId} me={hub.user} onClose={() => { setOpenId(null); load(); }} />}
    </div>
  );
}

function NewCapsule({ draft, contacts, onClose, onSent }: { draft: CapsuleDraft; contacts: any[]; onClose: () => void; onSent: () => void }) {
  const localTasks = useStore((s) => s.tasks);
  const localProjects = useStore((s) => s.projects);
  const deviceId = useStore((s) => s.deviceId);

  const [to, setTo] = useState(draft.to ?? contacts[0]?.id ?? "");
  useEffect(() => {
    if (!contacts.some((u) => u.id === to)) setTo(contacts[0]?.id ?? "");
  }, [contacts, to]);

  const defaultSource = useMemo(() => {
    if (draft.source_target !== undefined) return draft.source_target ?? "";
    const recentTask = localTasks.find((t) => !t.scratch && !t.archived_at && (!deviceId || !t.origin_device || t.origin_device === deviceId));
    if (recentTask) return `task:${recentTask.id}`;
    const firstProj = localProjects.find((p) => p.local_path);
    return firstProj ? `project:${firstProj.id}` : "";
  }, [draft.source_target, localTasks, localProjects, deviceId]);

  const [source, setSource] = useState<string>(defaultSource);
  const [title, setTitle] = useState(draft.title);
  const [titleTouched, setTitleTouched] = useState(!!draft.title.trim());
  const [body, setBody] = useState(draft.body);
  const [includeDiff, setIncludeDiff] = useState(true);
  const [context, setContext] = useState<CapsuleContext | null>(null);
  const [collecting, setCollecting] = useState(false);
  const [collectErr, setCollectErr] = useState<string | null>(null);
  const [sending, setSending] = useState(false);

  const sourceOptions = useMemo(() => {
    const opts: { value: string; label: string; hint?: string }[] = [
      { value: "", label: "不附带现场（仅纯文本）" },
    ];
    for (const t of localTasks) {
      if (t.scratch || t.archived_at) continue;
      if (deviceId && t.origin_device && t.origin_device !== deviceId) continue;
      const proj = localProjects.find((p) => p.id === t.project_id);
      opts.push({
        value: `task:${t.id}`,
        label: `任务：${t.title}`,
        hint: proj ? `${proj.name} · 采集任务上下文 + 分支/提交/Diff` : "采集任务上下文",
      });
    }
    for (const p of localProjects) {
      if (!p.local_path) continue;
      opts.push({
        value: `project:${p.id}`,
        label: `项目：${p.name}`,
        hint: "采集主检出分支、最近提交与未提交改动",
      });
    }
    return opts;
  }, [localTasks, localProjects, deviceId]);

  const collect = async (target: string) => {
    if (!target) {
      setContext(null);
      setCollectErr(null);
      return;
    }
    setCollecting(true);
    setCollectErr(null);
    try {
      const ctx = await api.capsuleCollectContext(target);
      setContext(ctx);
      if (!titleTouched) {
        if (ctx.task?.title) setTitle(`接力：${ctx.task.title}`);
        else if (ctx.project?.name) setTitle(`接力：${ctx.project.name}${ctx.git?.branch ? ` (${ctx.git.branch})` : ""}`);
      }
    } catch (e) {
      setContext(null);
      setCollectErr(errText(e));
    } finally {
      setCollecting(false);
    }
  };

  useEffect(() => {
    collect(source);
  }, [source]);

  const effectiveContext = useMemo<CapsuleContext | null>(() => {
    if (!context) return null;
    if (includeDiff || !context.diff) return context;
    return { ...context, diff: { ...context.diff, summary: "", has_summary: false } };
  }, [context, includeDiff]);

  const send = async () => {
    if (sending) return;
    setSending(true);
    try {
      const remote = effectiveContext?.project?.remote_url ?? draft.project_remote ?? null;
      const taskTitle = effectiveContext?.task?.title ?? draft.task_title ?? null;
      await api.hub("POST", "/api/capsules", {
        to_user: to,
        title,
        body,
        project_remote: remote,
        task_title: taskTitle,
        context: effectiveContext,
      });
      toast("胶囊已发出", effectiveContext ? `${title}（已附带结构化现场）` : title, "success");
      onSent();
    } catch (e) {
      toastError(e, "发送失败");
    } finally {
      setSending(false);
    }
  };

  return (
    <Dialog
      title="发起协作胶囊"
      wide
      onClose={onClose}
      actions={
        <>
          <button className="btn" onClick={onClose}>取消</button>
          <button className="btn primary" disabled={!to || !title.trim() || collecting || sending} onClick={send}>
            {sending ? "发送中…" : effectiveContext ? "打包现场并发出" : "发出"}
          </button>
        </>
      }
    >
      <div className="cap-form-row">
        <div className="field">
          接收人
          <Select block label="接收人" value={to} onChange={setTo} placeholder="通讯录里还没有其他成员" options={contacts.map((u) => ({ value: u.id, label: `${u.display_name}（@${u.username}）` }))} />
        </div>
        <div className="field">
          自动附带现场
          <div className="row-flex">
            <Select block label="自动附带现场" value={source} onChange={setSource} options={sourceOptions} />
            {source && (
              <button type="button" className="btn icon ghost" title="重新采集现场" disabled={collecting} onClick={() => collect(source)}>
                <Icon name="refresh" />
              </button>
            )}
          </div>
        </div>
      </div>

      <label className="field">标题<input className="input" value={title} onChange={(e) => { setTitle(e.target.value); setTitleTouched(true); }} placeholder="简明说明交接目标，如：接力修复登录鉴权超时" /></label>
      <label className="field">
        交接说明（需要对方继续做什么、验收点或注意事项）
        <textarea className="input" rows={4} value={body} onChange={(e) => setBody(e.target.value)} placeholder="补充接力诉求；项目、分支、提交、改动文件与任务进展会自动打包在下方现场卡片中" />
      </label>

      {collecting && <div className="cap-loading"><span className="spin" />正在采集项目、分支、最近提交、改动 Diff 与任务上下文…</div>}
      {collectErr && <div className="banner warn"><Icon name="alert" />现场采集失败：{collectErr}</div>}

      {effectiveContext && (
        <div className="cap-preview-box">
          <div className="row-flex">
            <span className="small muted">将自动附带以下结构化现场（敏感文件如 .env / 密钥内容已自动跳过）：</span>
            <div className="spacer" />
            {context?.diff?.has_summary && (
              <label className="chip small">
                <input type="checkbox" className="switch" checked={includeDiff} onChange={(e) => setIncludeDiff(e.target.checked)} /> 含 Diff 摘要
              </label>
            )}
          </div>
          <CapsuleContextCard context={effectiveContext} compact />
        </div>
      )}
    </Dialog>
  );
}

function CapsuleView({ id, me, onClose }: { id: string; me: any; onClose: () => void }) {
  const [data, setData] = useState<{ capsule: CapsuleItem; events: any[] } | null>(null);
  const [reply, setReply] = useState("");
  const [manualProjectId, setManualProjectId] = useState<string>("");
  const [fetchBeforeRestore, setFetchBeforeRestore] = useState(true);
  const [restoring, setRestoring] = useState<"direct" | "edit" | null>(null);
  const projects = useStore((s) => s.projects);

  const load = () => api.hub("GET", `/api/capsules/${id}`).then(setData).catch((e) => toastError(e));
  useEffect(() => {
    load();
  }, [id]);

  const c = data?.capsule ?? null;
  const remote = c?.context?.project?.remote_url ?? c?.project_remote ?? null;
  const matchedProject = useMemo(() => {
    if (!c) return null;
    if (remote) {
      const byRemote = projects.find((p) => p.local_path && sameRemoteUrl(p.remote_url, remote));
      if (byRemote) return byRemote;
    }
    const name = c.context?.project?.name?.trim().toLowerCase();
    if (name) {
      const byName = projects.find((p) => p.local_path && p.name.trim().toLowerCase() === name);
      if (byName) return byName;
    }
    return null;
  }, [projects, c, remote]);

  const targetProject = useMemo(() => {
    if (manualProjectId) return projects.find((p) => p.id === manualProjectId) ?? matchedProject;
    return matchedProject;
  }, [manualProjectId, projects, matchedProject]);

  if (!data || !c) return null;
  const isReceiver = c.to_user === me?.id;
  const canRestore = isReceiver && ["open", "accepted"].includes(c.status);

  const setStatus = async (status: string) => {
    try { await api.hub("POST", `/api/capsules/${id}/status`, { status }); load(); } catch (e) { toastError(e); }
  };

  const bindLocalProject = async () => {
    const pid = await addProjectFlow();
    if (pid) setManualProjectId(pid);
  };

  const restoreAndContinue = async (mode: "direct" | "edit") => {
    if (!targetProject || restoring) return;
    setRestoring(mode);
    try {
      const preview = await api.capsulePrepareRestore({
        project_id: targetProject.id,
        capsule_no: c.no,
        title: c.title,
        body: c.body,
        from_name: c.from_name,
        context: c.context ?? null,
        fetch: fetchBeforeRestore && !!c.context?.git?.branch,
      });

      if (c.status === "open") {
        await api.hub("POST", `/api/capsules/${id}/status`, { status: "accepted" }).catch(() => {});
      }

      if (mode === "direct") {
        const d = await api.createTask(
          {
            title: `#H-${c.no} ${c.title}`,
            project_id: targetProject.id,
            scratch: false,
            in_place: false,
            base_ref: preview.plan.matched_ref,
          },
          preview.prompt,
        );
        await actions.refresh();
        toast(`已恢复 #H-${c.no} 现场并派活`, preview.plan.note, "success", d.task.id);
        onClose();
        actions.go({ kind: "task", id: d.task.id });
      } else {
        toast(`已准备 #H-${c.no} 恢复现场`, preview.plan.note, "info");
        onClose();
        actions.go({
          kind: "new",
          projectId: targetProject.id,
          prompt: preview.prompt,
          baseRef: preview.plan.matched_ref ?? undefined,
          fromCapsule: { no: c.no, title: c.title, note: preview.plan.note },
        });
      }
    } catch (e) {
      toastError(e, "恢复现场失败");
    } finally {
      setRestoring(null);
    }
  };

  const localProjectOptions = projects.filter((p) => p.local_path).map((p) => ({ value: p.id, label: p.name }));

  return (
    <Dialog title={`#H-${c.no} ${c.title}`} onClose={onClose} wide>
      <div className="cap-detail-meta">
        <span><b>{c.from_name}</b> → <b>{c.to_name}</b></span>
        <span className={"cap-st " + c.status}>{STATUS_LABEL[c.status] ?? c.status}</span>
        <span className="muted small">{new Date(c.created_at).toLocaleString()}</span>
      </div>

      {c.body.trim() && (
        <div className="cap-note-box">
          <div className="cap-block-l">交接说明</div>
          <pre className="capsule-body">{c.body}</pre>
        </div>
      )}

      <CapsuleContextCard
        context={c.context}
        projectRemote={c.project_remote}
        localProject={targetProject}
        onBindProject={canRestore ? bindLocalProject : undefined}
      />

      {canRestore && (
        <div className="cap-restore-box">
          <div className="cap-restore-h">
            <Icon name="spark" size={15} />
            <b>一键恢复现场继续派活</b>
            <div className="spacer" />
            {c.context?.git?.branch && targetProject && (
              <label className="chip small">
                <input type="checkbox" className="switch" checked={fetchBeforeRestore} onChange={(e) => setFetchBeforeRestore(e.target.checked)} /> 先 fetch 远端分支
              </label>
            )}
          </div>
          {targetProject ? (
            <>
              <p className="muted small cap-restore-desc">
                将在本机项目 <b>{targetProject.name}</b> 创建隔离工作区
                {c.context?.git?.branch ? <>（优先定位 <code>{c.context.git.branch}</code>，不改动当前主检出）</> : "（基于当前 HEAD）"}
                ，自动载入结构化现场上下文并接续派活。
              </p>
              <div className="row-flex">
                <button className="btn primary small" disabled={restoring !== null} onClick={() => restoreAndContinue("direct")}>
                  {restoring === "direct" ? <span className="spin" /> : <Icon name="relay" size={14} />}
                  一键恢复并立即派活
                </button>
                <button className="btn small" disabled={restoring !== null} onClick={() => restoreAndContinue("edit")}>
                  {restoring === "edit" ? <span className="spin" /> : <Icon name="compose" size={14} />}
                  带入派活页微调…
                </button>
                {localProjectOptions.length > 1 && (
                  <div className="cap-proj-pick">
                    <Select label="切换目标项目" value={targetProject.id} onChange={setManualProjectId} options={localProjectOptions} />
                  </div>
                )}
              </div>
            </>
          ) : (
            <div className="row-flex">
              <span className="muted small">本机尚未匹配到该项目仓库：</span>
              {localProjectOptions.length > 0 && (
                <Select label="选择本机项目" value={manualProjectId} onChange={setManualProjectId} placeholder="选择已有项目…" options={localProjectOptions} />
              )}
              <button className="btn primary small" onClick={bindLocalProject}><Icon name="folder" size={14} />绑定本机项目目录…</button>
            </div>
          )}
        </div>
      )}

      <div className="row-flex cap-status-bar">
        {isReceiver && c.status === "open" && (
          <>
            <button className="btn small" onClick={() => setStatus("accepted")}>仅标记接收</button>
            <button className="btn small" onClick={() => setStatus("declined")}>退回</button>
          </>
        )}
        {isReceiver && c.status === "accepted" && <button className="btn primary small" onClick={() => setStatus("done")}>标记完成</button>}
        {c.from_user === me?.id && ["done", "declined"].includes(c.status) && <button className="btn small" onClick={() => setStatus("open")}>重新打开</button>}
      </div>

      <div className="cap-events">
        {(data.events ?? []).map((e: any) => (
          <div key={e.id} className="cap-ev">
            <b>{e.user_name}</b> <span className="muted small">{timeAgo(e.created_at)}</span>
            <div>{e.kind === "status" ? `将状态改为「${STATUS_LABEL[e.body] ?? e.body}」` : e.body}</div>
          </div>
        ))}
      </div>
      <div className="row-flex">
        <input className="input block" placeholder="回复，Enter 发送" value={reply} onChange={(e) => setReply(e.target.value)} onKeyDown={async (e) => {
          if (e.key === "Enter" && reply.trim()) {
            try { await api.hub("POST", `/api/capsules/${id}/comments`, { body: reply }); setReply(""); load(); } catch (err) { toastError(err); }
          }
        }} />
      </div>
    </Dialog>
  );
}
