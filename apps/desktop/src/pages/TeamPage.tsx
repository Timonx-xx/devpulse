import { useEffect, useState } from "react";
import { api, errText, timeAgo, type HubState } from "../api";
import { actions, toast, toastError } from "../store";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Avatar } from "../components/Status";
import { Toolbar } from "../components/Toolbar";
import { startCapsuleToUser } from "./CapsulesPage";
import { TeamTaskRow } from "./OverviewPage";

export { startCapsuleFromTask } from "./CapsulesPage";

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
      <Toolbar title="团队">
        <div className="spacer" data-tauri-drag-region />
        <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}><Icon name="relay" size={14} />协作胶囊</button>
      </Toolbar>
      <div className="page-body narrow connect">
        <div className="banner info">
          <Icon name="relay" />
          <span className="banner-t">单人模式无需连接团队中心，可直接从左栏「协作胶囊」打包结构化现场并一键恢复派活。</span>
          <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}>打开协作胶囊</button>
        </div>
        <h2>连接团队中心</h2>
        <p className="muted">需要团队协作（通讯录、邀请、#H 胶囊点对点接力、团队任务动态）时，连接自托管的 DevPulse Hub。</p>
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
  const [tab, setTab] = useState<"contacts" | "tasks">("contacts");
  const [contacts, setContacts] = useState<any[]>([]);
  const [tasks, setTasks] = useState<any[]>([]);
  const [invites, setInvites] = useState<any[]>([]);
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
      const [u, t] = await Promise.all([api.hub("GET", "/api/contacts"), api.hub("GET", "/api/tasks")]);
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
    load();
    const t = setInterval(load, 5000);
    return () => clearInterval(t);
  }, []);

  return (
    <div className="page">
      <Toolbar title="团队">
        <div className="seg">
          <button className={tab === "contacts" ? "on" : ""} onClick={() => setTab("contacts")}>通讯录</button>
          <button className={tab === "tasks" ? "on" : ""} onClick={() => setTab("tasks")}>团队任务</button>
        </div>
        <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}><Icon name="relay" size={14} />打开协作胶囊</button>
        <div className="spacer" data-tauri-drag-region />
        <span className="crumb" title={hub.url ?? ""}>{hub.user?.display_name}<i />{hub.url?.replace(/^https?:\/\//, "")}</span>
        <button className="btn small" onClick={async () => { if (await confirmDialog("断开团队中心", <p>断开后本机数据不受影响。</p>)) onLogout(); }}>断开</button>
      </Toolbar>
      {error && <div className="banner warn"><Icon name="alert" />{error}</div>}
      <div className="page-body narrow">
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
                {!u.disabled && u.id !== hub.user?.id && <button className="link small" onClick={() => startCapsuleToUser(u.id)}>发胶囊</button>}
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
    </div>
  );
}
