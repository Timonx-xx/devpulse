import { useEffect, useState } from "react";
import { api, timeAgo, type HubState, type TaskDetail, errText } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { Dialog } from "../components/Dialog";
import { confirmDialog } from "../components/Modals";
import { Icon } from "../components/Icon";
import { Select } from "../components/Select";
import { Avatar } from "../components/Status";
import { Toolbar } from "../components/Toolbar";
import { TeamTaskRow } from "./OverviewPage";

export interface CapsuleDraft { title: string; body: string; project_remote: string | null; task_title: string | null }
let pendingDraft: CapsuleDraft | null = null;

/** 从任务发起接力胶囊：带上标题、项目远端与最后一条回复摘要。 */
export function startCapsuleFromTask(detail: TaskDetail, projectRemote: string | null) {
  const lastReply = [...detail.items].reverse().find((i) => i.kind === "agent_message")?.payload?.text ?? "";
  const branch = detail.sessions[detail.sessions.length - 1]?.branch;
  pendingDraft = {
    title: `接力：${detail.task.title}`,
    body: `${branch ? `分支：${branch}\n` : ""}最近进展：\n${lastReply.slice(0, 1500)}\n\n需要你：`,
    project_remote: projectRemote,
    task_title: detail.task.title,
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
  const [capsules, setCapsules] = useState<any[]>([]);
  const [contacts, setContacts] = useState<any[]>([]);
  const [tasks, setTasks] = useState<any[]>([]);
  const [invites, setInvites] = useState<any[]>([]);
  const [draft, setDraft] = useState<CapsuleDraft | null>(pendingDraft);
  const [openId, setOpenId] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const isAdmin = hub.user?.role === "admin";

  const manage = async (u: any, label: string, change: {role?: string; disabled?: boolean; revoke?: boolean}) => {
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
            {capsules.length === 0 && <div className="empty"><Icon name="relay" size={26} className="empty-i" />暂无胶囊。胶囊用于把一项工作（上下文、进展、诉求）接力给同事。</div>}
            {capsules.map((c) => (
              <button key={c.id} className="capsule" onClick={() => setOpenId(c.id)}>
                <span className="cap-no">#H-{c.no}</span>
                <span className="cap-t">{c.title}</span>
                <span className={"cap-st " + c.status}>{STATUS_LABEL[c.status] ?? c.status}</span>
                <span className="muted small">{box === "inbox" ? `来自 ${c.from_name}` : `给 ${c.to_name}`} · {timeAgo(c.updated_at)}{c.comments ? ` · ${c.comments} 条回复` : ""}</span>
              </button>
            ))}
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
                {!u.disabled && u.id !== hub.user?.id && <button className="link small" onClick={() => { setDraft({ title: "", body: "", project_remote: null, task_title: null, to: u.id } as any); setTab("capsules"); }}>发胶囊</button>}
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

function NewCapsule({ draft, contacts, onClose, onSent }: { draft: CapsuleDraft & { to?: string }; contacts: any[]; onClose: () => void; onSent: () => void }) {
  const [to, setTo] = useState(draft.to ?? contacts[0]?.id ?? "");
  useEffect(() => {
    if (!contacts.some((u) => u.id === to)) setTo(contacts[0]?.id ?? "");
  }, [contacts, to]);
  const [title, setTitle] = useState(draft.title);
  const [body, setBody] = useState(draft.body);
  const send = async () => {
    try {
      await api.hub("POST", "/api/capsules", { to_user: to, title, body, project_remote: draft.project_remote, task_title: draft.task_title });
      toast("胶囊已发出", title, "success");
      onSent();
    } catch (e) {
      toastError(e, "发送失败");
    }
  };
  return (
    <Dialog title="发起协作胶囊" onClose={onClose} actions={<><button className="btn" onClick={onClose}>取消</button><button className="btn primary" disabled={!to || !title.trim()} onClick={send}>发出</button></>}>
      <div className="field">接收人
        <Select block label="接收人" value={to} onChange={setTo} placeholder="通讯录里还没有其他成员" options={contacts.map((u) => ({ value: u.id, label: `${u.display_name}（@${u.username}）` }))} />
      </div>
      <label className="field">标题<input className="input" value={title} onChange={(e) => setTitle(e.target.value)} /></label>
      <label className="field">内容（上下文 / 进展 / 需要对方做什么）<textarea className="input" rows={8} value={body} onChange={(e) => setBody(e.target.value)} /></label>
      {draft.project_remote && <p className="muted small">关联仓库：{draft.project_remote}</p>}
    </Dialog>
  );
}

function CapsuleView({ id, me, onClose }: { id: string; me: any; onClose: () => void }) {
  const [data, setData] = useState<any>(null);
  const [reply, setReply] = useState("");
  const projects = useStore((s) => s.projects);
  const load = () => api.hub("GET", `/api/capsules/${id}`).then(setData).catch((e) => toastError(e));
  useEffect(() => {
    load();
  }, [id]);
  if (!data) return null;
  const c = data.capsule;
  const isReceiver = c.to_user === me?.id;
  const setStatus = async (status: string) => {
    try { await api.hub("POST", `/api/capsules/${id}/status`, { status }); load(); } catch (e) { toastError(e); }
  };
  const localProject = projects.find((p) => p.remote_url && p.remote_url === c.project_remote);
  return (
    <Dialog title={`#H-${c.no} ${c.title}`} onClose={onClose} wide>
      <p className="muted small">{c.from_name} → {c.to_name} · {STATUS_LABEL[c.status]} · {new Date(c.created_at).toLocaleString()}</p>
      <pre className="capsule-body">{c.body}</pre>
      {c.project_remote && <p className="muted small">仓库：{c.project_remote}{localProject ? `（本机项目：${localProject.name}）` : "（本机未绑定该仓库）"}</p>}
      <div className="row-flex">
        {isReceiver && c.status === "open" && <><button className="btn primary small" onClick={() => setStatus("accepted")}>接收</button><button className="btn small" onClick={() => setStatus("declined")}>退回</button></>}
        {isReceiver && c.status === "accepted" && <button className="btn primary small" onClick={() => setStatus("done")}>标记完成</button>}
        {c.from_user === me?.id && ["done", "declined"].includes(c.status) && <button className="btn small" onClick={() => setStatus("open")}>重新打开</button>}
        {isReceiver && ["open", "accepted"].includes(c.status) && localProject && (
          <button className="btn small" onClick={() => { onClose(); actions.go({ kind: "new", projectId: localProject.id }); navigator.clipboard.writeText(`${c.title}\n\n${c.body}`).catch(() => {}); toast("已复制胶囊内容", "粘贴到任务描述即可开工", "info"); }}>
            在本机开工…
          </button>
        )}
      </div>
      <div className="cap-events">
        {(data.events ?? []).map((e: any) => (
          <div key={e.id} className="cap-ev"><b>{e.user_name}</b> <span className="muted small">{timeAgo(e.created_at)}</span><div>{e.kind === "status" ? `将状态改为「${STATUS_LABEL[e.body] ?? e.body}」` : e.body}</div></div>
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
