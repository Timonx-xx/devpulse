import { useEffect, useMemo, useState } from "react";
import { api, errText, timeAgo, type HubState } from "../api";
import { actions, toast, toastError } from "../store";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Avatar } from "../components/Status";
import { Toolbar } from "../components/Toolbar";
import { startCapsuleToUser } from "./CapsulesPage";
import { TeamTaskRow } from "./OverviewPage";

export { startCapsuleFromTask } from "./CapsulesPage";

interface HubMember {
  id: string;
  username: string;
  display_name: string;
  role: "admin" | "member" | string;
  disabled: boolean;
  last_seen: number | null;
  online: boolean;
  feishu_bound?: boolean;
  feishu_name?: string | null;
}

type InviteStatus = "active" | "used_up" | "expired" | "revoked";

interface HubInvite {
  code: string;
  role: "admin" | "member" | string;
  max_uses: number;
  used: number;
  expires_at: number;
  created_at?: number;
  created_by?: string;
  created_by_name?: string;
  revoked_at?: number | null;
  status?: InviteStatus;
}

const INVITE_STATUS_LABEL: Record<InviteStatus, string> = {
  active: "有效",
  used_up: "已用完",
  expired: "已过期",
  revoked: "已作废",
};

const MAX_USES_PRESETS = [1, 5, 10];
const TTL_PRESETS: { hours: number; label: string }[] = [
  { hours: 1, label: "1 小时" },
  { hours: 24, label: "24 小时" },
  { hours: 72, label: "3 天" },
  { hours: 168, label: "7 天" },
  { hours: 720, label: "30 天" },
];

function resolveInviteStatus(inv: HubInvite, now: number): InviteStatus {
  if (inv.status === "revoked" || inv.revoked_at) return "revoked";
  if (inv.status === "used_up" || inv.used >= inv.max_uses) return "used_up";
  if (inv.status === "expired" || inv.expires_at <= now) return "expired";
  return "active";
}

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
        <p className="muted small">部署中心：执行 <code>docker compose up -d</code>（详见 <code>docs/hub-deploy.md</code>）或直接运行 <code>devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data</code>。</p>
      </div>
    </div>
  );
}

function TeamHome({ hub, onLogout }: { hub: HubState; onLogout: (expired?: boolean) => void }) {
  const [tab, setTab] = useState<"contacts" | "invites" | "tasks">("contacts");
  const [contacts, setContacts] = useState<HubMember[]>([]);
  const [tasks, setTasks] = useState<any[]>([]);
  const [invites, setInvites] = useState<HubInvite[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [inviteRole, setInviteRole] = useState<"member" | "admin">("member");
  const [inviteMaxUses, setInviteMaxUses] = useState<string>("5");
  const [inviteTtlHours, setInviteTtlHours] = useState<string>("72");
  const [inviteFilter, setInviteFilter] = useState<"all" | "active" | "inactive">("all");
  const [creatingInvite, setCreatingInvite] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const isAdmin = hub.user?.role === "admin";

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

  const manage = async (u: HubMember, label: string, change: { role?: string; disabled?: boolean; revoke?: boolean }, danger = false) => {
    const desc = change.disabled === false
      ? `确认重新启用 @${u.username}？启用后该成员可正常登录团队中心。`
      : `确认对 @${u.username} 执行「${label}」？变更角色、停用或吊销后，该成员所有设备需要重新登录。`;
    if (!await confirmDialog(label, <p>{desc}</p>, { okText: label, danger })) return;
    setBusyId(u.id);
    try {
      await api.hub("POST", `/api/members/${u.id}`, change);
      toast(`已${label}`, `${u.display_name} (@${u.username})`, "success");
      await load();
    } catch (e) {
      toastError(e);
    } finally {
      setBusyId(null);
    }
  };

  const deleteMember = async (u: HubMember) => {
    const ok = await confirmDialog(
      "注销成员账号",
      <>
        <p>确认永久注销 <b>{u.display_name}</b>（@{u.username}）？</p>
        <p className="muted small">注销将删除该成员账号、吊销所有登录令牌、清除其同步的团队任务与飞书绑定，并作废其签发的有效邀请码。此操作不可恢复；历史协作胶囊会保留并显示为「已注销成员」。</p>
      </>,
      { okText: "确认注销", danger: true },
    );
    if (!ok) return;
    setBusyId(u.id);
    try {
      await api.hub("DELETE", `/api/members/${u.id}`);
      toast("已注销成员", `${u.display_name} (@${u.username})`, "success");
      await load();
    } catch (e) {
      toastError(e);
    } finally {
      setBusyId(null);
    }
  };

  const createInvite = async () => {
    const maxUses = Number.parseInt(inviteMaxUses, 10);
    const ttlHours = Number.parseInt(inviteTtlHours, 10);
    if (!Number.isInteger(maxUses) || maxUses < 1 || maxUses > 100) {
      toast("参数无效", "可用次数需为 1 至 100 的整数", "warn");
      return;
    }
    if (!Number.isInteger(ttlHours) || ttlHours < 1 || ttlHours > 720) {
      toast("参数无效", "有效期需为 1 至 720 小时（30 天）的整数", "warn");
      return;
    }
    setCreatingInvite(true);
    try {
      const r = await api.hub("POST", "/api/invites", { role: inviteRole, max_uses: maxUses, ttl_hours: ttlHours });
      const code = r.invite?.code ?? "";
      if (code) await navigator.clipboard.writeText(code).catch(() => {});
      toast("已生成邀请码（已复制）", `${code} · ${inviteRole === "admin" ? "管理员" : "成员"} · ${maxUses} 次 · ${ttlHours} 小时`, "success");
      await load();
    } catch (e) {
      toastError(e, "生成邀请码失败");
    } finally {
      setCreatingInvite(false);
    }
  };

  const revokeInvite = async (inv: HubInvite) => {
    const ok = await confirmDialog(
      "作废邀请码",
      <p>确认立即作废邀请码 <code>{inv.code}</code>？作废后将无法再用于新成员注册。</p>,
      { okText: "确认作废", danger: true },
    );
    if (!ok) return;
    setBusyId(`inv:${inv.code}`);
    try {
      await api.hub("DELETE", `/api/invites/${encodeURIComponent(inv.code)}`);
      toast("已作废邀请码", inv.code, "success");
      await load();
    } catch (e) {
      toastError(e, "作废失败");
    } finally {
      setBusyId(null);
    }
  };

  const copyCode = async (code: string) => {
    await navigator.clipboard.writeText(code).catch(() => {});
    toast("已复制邀请码", code, "success");
  };

  const now = Date.now();
  const memberStats = useMemo(() => {
    const total = contacts.length;
    const disabled = contacts.filter((u) => u.disabled).length;
    const online = contacts.filter((u) => u.online && !u.disabled).length;
    return { total, online, disabled };
  }, [contacts]);

  const inviteItems = useMemo(() => invites.map((inv) => ({ inv, status: resolveInviteStatus(inv, now) })), [invites, now]);
  const activeInviteCount = useMemo(() => inviteItems.filter((x) => x.status === "active").length, [inviteItems]);
  const filteredInvites = useMemo(() => {
    if (inviteFilter === "active") return inviteItems.filter((x) => x.status === "active");
    if (inviteFilter === "inactive") return inviteItems.filter((x) => x.status !== "active");
    return inviteItems;
  }, [inviteItems, inviteFilter]);

  return (
    <div className="page">
      <Toolbar title="团队">
        <div className="seg">
          <button className={tab === "contacts" ? "on" : ""} onClick={() => setTab("contacts")}>通讯录</button>
          {isAdmin && (
            <button className={tab === "invites" ? "on" : ""} onClick={() => setTab("invites")}>
              邀请码{activeInviteCount > 0 ? ` (${activeInviteCount})` : ""}
            </button>
          )}
          <button className={tab === "tasks" ? "on" : ""} onClick={() => setTab("tasks")}>团队任务</button>
        </div>
        <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}><Icon name="relay" size={14} />打开协作胶囊</button>
        <div className="spacer" data-tauri-drag-region />
        <span className="crumb" title={hub.url ?? ""}>{hub.user?.display_name}{isAdmin ? "（管理员）" : ""}<i />{hub.url?.replace(/^https?:\/\//, "")}</span>
        <button className="btn small" onClick={async () => { if (await confirmDialog("断开团队中心", <p>断开后本机数据不受影响。</p>)) onLogout(); }}>断开</button>
      </Toolbar>
      {error && <div className="banner warn"><Icon name="alert" />{error}</div>}
      <div className="page-body narrow">
        {tab === "contacts" && (
          <>
            <div className="team-head">
              <span className="muted small">
                共 {memberStats.total} 位成员 · {memberStats.online} 位在线{memberStats.disabled > 0 ? ` · ${memberStats.disabled} 位已停用` : ""}
              </span>
              <div className="spacer" />
              {isAdmin && (
                <button className="btn small" onClick={() => setTab("invites")}>
                  <Icon name="plus" size={14} />管理邀请码
                </button>
              )}
            </div>
            <div className="list">
              {contacts.map((u) => {
                const isSelf = u.id === hub.user?.id;
                const rowBusy = busyId === u.id;
                return (
                  <div key={u.id} className={"contact" + (u.disabled ? " is-disabled" : "")}>
                    <Avatar name={u.display_name} online={!!u.online && !u.disabled} />
                    <div className="contact-t">
                      <div className="contact-name">
                        <b>{u.display_name}</b>
                        {isSelf && <span className="pill">我</span>}
                        {u.role === "admin" && <span className="pill role-admin">管理员</span>}
                        {u.disabled && <span className="pill st-danger">已停用</span>}
                        {u.feishu_bound && <span className="pill" title={u.feishu_name ?? "已绑定飞书"}>飞书</span>}
                      </div>
                      <span className="muted small">
                        @{u.username} · {u.disabled ? "账号已停用" : u.online ? "在线" : u.last_seen ? `${timeAgo(u.last_seen)}活跃` : "未上线"}
                      </span>
                    </div>
                    <div className="contact-acts">
                      {isAdmin && !isSelf && (
                        <>
                          {!u.disabled && (
                            <>
                              <button className="link small" disabled={rowBusy} onClick={() => manage(u, u.role === "admin" ? "改为成员" : "设为管理员", { role: u.role === "admin" ? "member" : "admin" })}>
                                {u.role === "admin" ? "改为成员" : "设为管理员"}
                              </button>
                              <button className="link small" disabled={rowBusy} onClick={() => manage(u, "吊销全部令牌", { revoke: true })}>
                                吊销令牌
                              </button>
                            </>
                          )}
                          <button className="link small" disabled={rowBusy} onClick={() => manage(u, u.disabled ? "启用账号" : "停用账号", { disabled: !u.disabled }, !u.disabled)}>
                            {u.disabled ? "启用" : "停用"}
                          </button>
                          <button className="link small danger" disabled={rowBusy} onClick={() => deleteMember(u)}>
                            注销
                          </button>
                        </>
                      )}
                      {!u.disabled && !isSelf && (
                        <button className="link small" disabled={rowBusy} onClick={() => startCapsuleToUser(u.id)}>
                          发胶囊
                        </button>
                      )}
                    </div>
                  </div>
                );
              })}
            </div>
          </>
        )}

        {tab === "invites" && isAdmin && (
          <>
            <div className="card invite-create">
              <div className="row-flex">
                <b>生成新邀请码</b>
                <div className="spacer" />
                <span className="muted small">成员可在「团队 → 邀请码加入」凭码注册</span>
              </div>
              <div className="invite-form">
                <div className="invite-field">
                  <span className="invite-label">成员角色</span>
                  <div className="seg">
                    <button type="button" className={inviteRole === "member" ? "on" : ""} onClick={() => setInviteRole("member")}>普通成员</button>
                    <button type="button" className={inviteRole === "admin" ? "on" : ""} onClick={() => setInviteRole("admin")}>管理员</button>
                  </div>
                </div>
                <div className="invite-field">
                  <span className="invite-label">可用次数（1–100）</span>
                  <div className="invite-input-row">
                    <input
                      className="input invite-num"
                      type="number"
                      min={1}
                      max={100}
                      value={inviteMaxUses}
                      onChange={(e) => setInviteMaxUses(e.target.value)}
                    />
                    <div className="invite-presets">
                      {MAX_USES_PRESETS.map((n) => (
                        <button
                          key={n}
                          type="button"
                          className={"pill-btn" + (inviteMaxUses === String(n) ? " on" : "")}
                          onClick={() => setInviteMaxUses(String(n))}
                        >
                          {n} 次
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
                <div className="invite-field">
                  <span className="invite-label">有效期（小时，1–720）</span>
                  <div className="invite-input-row">
                    <input
                      className="input invite-num"
                      type="number"
                      min={1}
                      max={720}
                      value={inviteTtlHours}
                      onChange={(e) => setInviteTtlHours(e.target.value)}
                    />
                    <div className="invite-presets">
                      {TTL_PRESETS.map((p) => (
                        <button
                          key={p.hours}
                          type="button"
                          className={"pill-btn" + (inviteTtlHours === String(p.hours) ? " on" : "")}
                          onClick={() => setInviteTtlHours(String(p.hours))}
                        >
                          {p.label}
                        </button>
                      ))}
                    </div>
                  </div>
                </div>
              </div>
              <div className="row-flex invite-submit">
                <span className="muted small">生成后自动复制到剪贴板，可随时在下方列表作废。</span>
                <div className="spacer" />
                <button className="btn primary" disabled={creatingInvite} onClick={createInvite}>
                  {creatingInvite ? "生成中…" : "生成邀请码"}
                </button>
              </div>
            </div>

            <div className="card">
              <div className="row-flex">
                <b>邀请码列表</b>
                <span className="muted small">有效 {activeInviteCount} / 共 {inviteItems.length}</span>
                <div className="spacer" />
                <div className="seg">
                  <button className={inviteFilter === "all" ? "on" : ""} onClick={() => setInviteFilter("all")}>全部</button>
                  <button className={inviteFilter === "active" ? "on" : ""} onClick={() => setInviteFilter("active")}>有效</button>
                  <button className={inviteFilter === "inactive" ? "on" : ""} onClick={() => setInviteFilter("inactive")}>已失效</button>
                </div>
              </div>
              {filteredInvites.length === 0 ? (
                <p className="muted small">暂无符合条件的邀请码。</p>
              ) : (
                filteredInvites.map(({ inv, status }) => {
                  const active = status === "active";
                  const invBusy = busyId === `inv:${inv.code}`;
                  return (
                    <div key={inv.code} className={"invite-row" + (active ? "" : " is-inactive")}>
                      <div className="invite-main">
                        <div className="invite-top">
                          <code className="invite-code">{inv.code}</code>
                          <span className={"pill" + (inv.role === "admin" ? " role-admin" : "")}>{inv.role === "admin" ? "管理员" : "成员"}</span>
                          <span className={"pill" + (status === "active" ? " s-done" : status === "revoked" ? " st-danger" : "")}>
                            {INVITE_STATUS_LABEL[status]}
                          </span>
                        </div>
                        <div className="muted small">
                          已用 {inv.used}/{inv.max_uses} 次
                          {inv.created_by_name ? ` · 创建人 ${inv.created_by_name}` : ""}
                          {" · "}
                          {status === "revoked" && inv.revoked_at
                            ? `作废于 ${new Date(inv.revoked_at).toLocaleString()}`
                            : status === "expired"
                              ? `已过期（${new Date(inv.expires_at).toLocaleString()}）`
                              : `有效至 ${new Date(inv.expires_at).toLocaleString()}`}
                        </div>
                      </div>
                      <div className="invite-acts">
                        {active && (
                          <>
                            <button className="link small" disabled={invBusy} onClick={() => copyCode(inv.code)}>
                              <Icon name="copy" size={13} /> 复制
                            </button>
                            <button className="link small danger" disabled={invBusy} onClick={() => revokeInvite(inv)}>
                              作废
                            </button>
                          </>
                        )}
                      </div>
                    </div>
                  );
                })
              )}
            </div>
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
