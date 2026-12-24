import { useEffect, useMemo, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  timeAgo,
  type FeishuDocKind,
  type HubFeishuBinding,
  type HubProject,
  type HubProjectMember,
  type HubSpaceState,
  type HubState,
  type HubStreamStatus,
  type TeamActivityItem,
} from "../api";
import { actions, activeTeamOf, localSpaceOf, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { CopyLine } from "../components/CopyLine";
import { Dialog } from "../components/Dialog";
import { Icon } from "../components/Icon";
import { Menu, MenuItem } from "../components/Menu";
import { confirmDialog, promptDialog } from "../components/Modals";
import { RequirementSplitPanel } from "../components/RequirementSplitPanel";
import { Select } from "../components/Select";
import { Avatar } from "../components/Status";
import { Toolbar } from "../components/Toolbar";
import { startCapsuleToUser } from "./CapsulesPage";
import { TeamActivityRow } from "./OverviewPage";
import { TeamFeishuSection } from "./TeamFeishuSection";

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
  project_ids?: string[];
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

const CMD_DOCKER = "docker compose up -d --build";
const CMD_BINARY = "devpulse-hub --listen 0.0.0.0:7878 --data ./hub-data";
const CMD_CARGO = "cargo run -p devpulse-hub -- --listen 0.0.0.0:7878 --data ./hub-data";

function resolveInviteStatus(inv: HubInvite, now: number): InviteStatus {
  if (inv.status === "revoked" || inv.revoked_at) return "revoked";
  if (inv.status === "used_up" || inv.used >= inv.max_uses) return "used_up";
  if (inv.status === "expired" || inv.expires_at <= now) return "expired";
  return "active";
}

function formatDateTime(ms: number): string {
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}/${pad(d.getMonth() + 1)}/${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

function formatRemaining(expiresAt: number, now: number): string {
  const diff = expiresAt - now;
  if (diff <= 0) return "已到期";
  const mins = Math.ceil(diff / 60_000);
  if (mins < 60) return `还剩约 ${mins} 分钟`;
  const hours = Math.floor(diff / 3_600_000);
  if (hours < 48) return `还剩约 ${hours} 小时`;
  const days = Math.floor(hours / 24);
  const remHours = hours % 24;
  return remHours > 0 ? `还剩 ${days} 天 ${remHours} 小时` : `还剩 ${days} 天`;
}

function buildInviteShareText(url: string | null, inv: HubInvite): string {
  const addr = url || "（请填写团队中心地址）";
  const roleName = inv.role === "admin" ? "管理员" : "普通成员";
  return [
    "邀请你加入 DevPulse 团队中心：",
    `中心地址：${addr}`,
    `邀请码：${inv.code}（${roleName}，最多可用 ${inv.max_uses} 次，有效至 ${formatDateTime(inv.expires_at)}）`,
    "加入方法：打开 DevPulse 左上角空间切换器 → 点「加入或部署团队」→ 选择「用邀请码加入」，粘贴地址和邀请码即可注册。",
  ].join("\n");
}

async function copyText(text: string, okTitle: string, okBody?: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    toast(okTitle, okBody, "success");
    return true;
  } catch {
    toast("复制失败", "请手动选中文本复制", "warn");
    return false;
  }
}

function HttpWarning({ url }: { url: string }) {
  try {
    const { protocol, hostname } = new URL(url);
    if (protocol === "http:" && !["localhost", "[::1]"].includes(hostname) && !/^127[.]\d+[.]\d+[.]\d+$/.test(hostname)) {
      return <div className="banner warn">HTTP 会明文传输密码和令牌，建议使用 HTTPS。</div>;
    }
  } catch { /* 地址尚未填完 */ }
  return null;
}

export function TeamPage({ connectMode = false }: { connectMode?: boolean }) {
  const activeTeam = useStore(activeTeamOf);
  const localSpace = useStore(localSpaceOf);

  if (connectMode || !activeTeam || !activeTeam.connected) {
    return (
      <Connect
        initialUrl={!connectMode ? activeTeam?.url ?? null : null}
        reconnectSpace={!connectMode ? activeTeam : null}
        onDone={async (created) => {
          localStorage.removeItem(`dp.hubCursor.${created.space_id}`);
          await actions.refreshSpaces();
          actions.selectSpace(created.space_id, { kind: "team" });
        }}
        onBack={() => {
          if (activeTeam?.connected) actions.go({ kind: "team" });
          else if (localSpace) actions.selectSpace(localSpace.id, { kind: "overview" });
          else actions.go({ kind: "overview" });
        }}
      />
    );
  }

  return (
    <TeamHome
      key={activeTeam.space_id}
      team={activeTeam}
      onLogout={async (expired, completed, removeSpace = false) => {
        if (!expired) {
          await api.hubLogout(activeTeam.space_id, removeSpace).catch((e) => toastError(e));
        } else if (completed) {
          toast(completed, "本机项目与对话已保留", "success");
        } else {
          toast("团队登录已失效", "请重新登录", "info");
        }
        localStorage.removeItem(`dp.hubCursor.${activeTeam.space_id}`);
        await actions.refreshSpaces();
        if (removeSpace || completed) {
          if (localSpace) actions.selectSpace(localSpace.id, { kind: "overview" });
          else actions.go({ kind: "overview" });
        }
      }}
    />
  );
}

type GuideMode = "solo" | "join" | "deploy";

function Connect({
  initialUrl,
  reconnectSpace,
  onDone,
  onBack,
}: {
  initialUrl: string | null;
  reconnectSpace: HubSpaceState | null;
  onDone: (h: HubSpaceState) => Promise<void> | void;
  onBack: () => void;
}) {
  const hasSavedUrl = !!(initialUrl && initialUrl.trim() && initialUrl.trim() !== "http://");
  const [guide, setGuide] = useState<GuideMode>("join");
  const [joinTab, setJoinTab] = useState<"login" | "register">(hasSavedUrl ? "login" : "register");
  const [cmdKind, setCmdKind] = useState<"docker" | "binary" | "cargo">("docker");
  const [copiedCmd, setCopiedCmd] = useState(false);

  const [url, setUrl] = useState(initialUrl ?? "http://");
  const [f, setF] = useState({ username: "", password: "", display_name: "", invite_code: "", setup_token: "", team_name: "" });
  const [busy, setBusy] = useState(false);

  const validateAndSubmit = async (authKind: "login" | "register" | "setup") => {
    const cleanUrl = url.trim().replace(/\/+$/, "");
    if (!cleanUrl || cleanUrl === "http://" || cleanUrl === "https://") {
      toast("请填写团队中心地址", "例如 http://192.168.1.10:7878 或公司内网域名", "warn");
      return;
    }
    if (!(cleanUrl.startsWith("http://") || cleanUrl.startsWith("https://"))) {
      toast("地址格式不对", "请以 http:// 或 https:// 开头", "warn");
      return;
    }
    const username = f.username.trim();
    if (username.length < 2) {
      toast("请填写用户名", "用户名需 2-32 位字母、数字或 . _ -", "warn");
      return;
    }
    if (authKind === "register" && !f.invite_code.trim()) {
      toast("请填写邀请码", "向团队管理员索取邀请码后再提交", "warn");
      return;
    }
    if (f.password.length < 6) {
      toast("密码太短", "密码至少 6 位", "warn");
      return;
    }

    setBusy(true);
    try {
      const payload = {
        username,
        password: f.password,
        display_name: f.display_name.trim(),
        invite_code: f.invite_code.trim(),
        setup_token: authKind === "setup" ? f.setup_token : undefined,
        team_name: authKind === "setup" ? f.team_name.trim() : undefined,
      };
      const space = await api.hubAuth(cleanUrl, authKind, payload);
      await onDone(space);
      const okMsg =
        authKind === "setup"
          ? "管理员已创建并连接成功"
          : authKind === "register"
            ? "注册成功，已加入团队"
            : "已连接团队中心";
      toast(okMsg, `${space.name}（${cleanUrl}）`, "success");
    } catch (e) {
      toastError(e, authKind === "setup" ? "初始化失败" : authKind === "register" ? "加入失败" : "登录失败");
    } finally {
      setBusy(false);
    }
  };

  const cmdText = cmdKind === "docker" ? CMD_DOCKER : cmdKind === "binary" ? CMD_BINARY : CMD_CARGO;
  const copyDeployCmd = async () => {
    const ok = await copyText(cmdText, "已复制启动命令", "粘贴到服务器终端运行即可");
    if (ok) {
      setCopiedCmd(true);
      setTimeout(() => setCopiedCmd(false), 1800);
    }
  };

  return (
    <div className="page">
      <Toolbar title={reconnectSpace ? `重新连接 · ${reconnectSpace.name}` : "加入或部署团队"}>
        <div className="spacer" data-tauri-drag-region />
        {reconnectSpace && (
          <button
            className="btn small danger"
            onClick={async () => {
              const ok = await confirmDialog(
                `移除离线团队「${reconnectSpace.name}」`,
                <p>仅从本机空间列表移除该团队入口，不会影响服务端数据，本机历史对话保留。</p>,
                { okText: "移除", danger: true },
              );
              if (!ok) return;
              await api.hubLogout(reconnectSpace.space_id, true).catch(() => {});
              await actions.refreshSpaces();
              onBack();
            }}
          >
            移除该团队入口
          </button>
        )}
        <button className="btn small" onClick={onBack}>返回</button>
      </Toolbar>
      <div className="page-body team-body">
        <div className="team-wrap">
          <header className="team-hero">
            <h2>{reconnectSpace ? `重新登录「${reconnectSpace.name}」` : "连接团队中心（支持一人多团队）"}</h2>
            <p className="muted">
              个人空间完全零中心离线使用；你可以按需加入一个或多个团队中心，各团队的项目、任务动态与协作胶囊彼此完全隔离。
            </p>
            <div className="team-safe-note">
              <Icon name="shield" size={14} />
              <span>只同步授权项目内的通讯录、协作胶囊、待认领池与共享知识库，绝不上报个人任务状态、代码、对话记录和本机目录。</span>
            </div>
          </header>

          <section className="team-modes" aria-label="三种使用方式">
            <button
              type="button"
              className={"team-mode" + (guide === "solo" ? " on" : "")}
              aria-pressed={guide === "solo"}
              onClick={() => setGuide("solo")}
            >
              <div className="team-mode-top">
                <span className="team-mode-ic"><Icon name="device" size={16} /></span>
                <b>个人空间（零中心）</b>
                <span className="pill s-done">无需服务器</span>
              </div>
              <p>自己写代码直接在个人空间派活，数据全存本机 SQLite，完全隔离不向任何团队上报。</p>
            </button>

            <button
              type="button"
              className={"team-mode" + (guide === "join" ? " on" : "")}
              aria-pressed={guide === "join"}
              onClick={() => setGuide("join")}
            >
              <div className="team-mode-top">
                <span className="team-mode-ic"><Icon name="team" size={16} /></span>
                <b>加入已有团队</b>
                <span className="pill">免仓库可用</span>
              </div>
              <p>填「中心地址」和「邀请码」即可加入；非开发同事无需本地 Git 仓库，直接选中心项目即可提单、看认领池与查共享知识库。</p>
            </button>

            <button
              type="button"
              className={"team-mode" + (guide === "deploy" ? " on" : "")}
              aria-pressed={guide === "deploy"}
              onClick={() => setGuide("deploy")}
            >
              <div className="team-mode-top">
                <span className="team-mode-ic"><Icon name="terminal" size={16} /></span>
                <b>自己部署中心</b>
                <span className="pill">首次搭建</span>
              </div>
              <p>在公司内网或云服务器上跑一个单文件程序，按下面 3 步就能给全组搭好。</p>
            </button>
          </section>

          {guide === "solo" && (
            <section className="card team-panel">
              <div className="team-panel-h">
                <div>
                  <h3>个人空间与团队空间彼此独立</h3>
                  <p className="muted small">
                    不需要注册账号，也不依赖任何外部服务器；即使连接了多个团队，个人空间的项目与任务也绝不会上报到任何团队中心。
                  </p>
                </div>
              </div>
              <div className="team-panel-acts">
                <button className="btn primary" onClick={onBack}>
                  <Icon name="device" size={14} />回到工作台
                </button>
              </div>
            </section>
          )}

          {guide === "join" && (
            <section className="card team-panel">
              <div className="team-panel-h">
                <div>
                  <h3>加入已有团队</h3>
                  <p className="muted small">
                    {joinTab === "register"
                      ? "第一次加入请先向管理员拿「团队中心地址」和「邀请码」，填完即自动注册并加入对应项目组。"
                      : "已经有这个团队中心的账号？直接输入地址、用户名和密码即可连接。"}
                  </p>
                </div>
                <div className="seg">
                  <button
                    type="button"
                    className={joinTab === "register" ? "on" : ""}
                    onClick={() => setJoinTab("register")}
                  >
                    用邀请码加入
                  </button>
                  <button
                    type="button"
                    className={joinTab === "login" ? "on" : ""}
                    onClick={() => setJoinTab("login")}
                  >
                    已有账号登录
                  </button>
                </div>
              </div>

              <div className="team-form">
                <label className="field">
                  <span>团队中心地址</span>
                  <input
                    className="input"
                    value={url}
                    onChange={(e) => setUrl(e.target.value)}
                    placeholder="例如 http://192.168.1.10:7878"
                  />
                  <small className="team-field-hint">向搭好中心的同事或管理员索取，需以 http:// 或 https:// 开头。</small>
                </label>

                <HttpWarning url={url} />
                {joinTab === "register" && (
                  <label className="field">
                    <span>邀请码</span>
                    <input
                      className="input team-mono-input"
                      value={f.invite_code}
                      onChange={(e) => setF({ ...f, invite_code: e.target.value })}
                      placeholder="粘贴管理员发给你的邀请码，例如 A1B2C3D4E5"
                    />
                  </label>
                )}

                <div className="team-form-grid">
                  <label className="field">
                    <span>用户名</span>
                    <input
                      className="input"
                      value={f.username}
                      onChange={(e) => setF({ ...f, username: e.target.value })}
                      placeholder="2-32 位字母、数字或 . _ -"
                    />
                  </label>
                  {joinTab === "register" && (
                    <label className="field">
                      <span>你的称呼（选填）</span>
                      <input
                        className="input"
                        value={f.display_name}
                        onChange={(e) => setF({ ...f, display_name: e.target.value })}
                        placeholder="同事看到的名字，例如 张三"
                      />
                    </label>
                  )}
                </div>

                <label className="field">
                  <span>密码</span>
                  <input
                    className="input"
                    type="password"
                    value={f.password}
                    onChange={(e) => setF({ ...f, password: e.target.value })}
                    onKeyDown={(e) => e.key === "Enter" && !busy && validateAndSubmit(joinTab)}
                    placeholder="至少 6 位"
                  />
                </label>

                <div className="team-panel-acts">
                  <button
                    type="button"
                    className="btn primary"
                    disabled={busy}
                    onClick={() => validateAndSubmit(joinTab)}
                  >
                    {busy ? "正在连接…" : joinTab === "register" ? "注册并加入团队" : "登录并连接"}
                  </button>
                  <div className="spacer" />
                  <span className="muted small">团队还没搭中心？</span>
                  <button type="button" className="link small" onClick={() => setGuide("deploy")}>
                    看 3 步部署指引
                  </button>
                </div>
              </div>
            </section>
          )}

          {guide === "deploy" && (
            <section className="team-steps">
              <div className="card team-step">
                <div className="team-step-h">
                  <span className="team-step-no">1</span>
                  <div className="team-step-t">
                    <h3>在服务器上启动团队中心</h3>
                    <p className="muted small">
                      单文件 Rust 二进制 + SQLite WAL，无需额外数据库中间件。
                    </p>
                  </div>
                  <div className="seg">
                    <button type="button" className={cmdKind === "docker" ? "on" : ""} onClick={() => setCmdKind("docker")}>Docker（推荐）</button>
                    <button type="button" className={cmdKind === "binary" ? "on" : ""} onClick={() => setCmdKind("binary")}>直接运行</button>
                    <button type="button" className={cmdKind === "cargo" ? "on" : ""} onClick={() => setCmdKind("cargo")}>源码运行</button>
                  </div>
                </div>
                <div className="team-cmd">
                  <code>{cmdText}</code>
                  <button type="button" className="btn small" onClick={copyDeployCmd}>
                    <Icon name={copiedCmd ? "check" : "copy"} size={13} />
                    {copiedCmd ? "已复制" : "复制命令"}
                  </button>
                </div>
              </div>

              <div className="card team-step">
                <div className="team-step-h">
                  <span className="team-step-no">2</span>
                  <div className="team-step-t">
                    <h3>初始化团队名称与首位管理员账号</h3>
                    <p className="muted small">建好首个管理员账号后进入团队空间，可在「项目」页按需创建团队项目。</p>
                  </div>
                </div>
                <div className="team-form">
                  <div className="team-form-grid">
                    <label className="field">
                      <span>团队中心地址</span>
                      <input
                        className="input"
                        value={url}
                        onChange={(e) => setUrl(e.target.value)}
                        placeholder="例如 http://192.168.1.10:7878"
                      />
                    </label>
                    <label className="field">
                      <span>团队名称（选填）</span>
                      <input
                        className="input"
                        value={f.team_name}
                        onChange={(e) => setF({ ...f, team_name: e.target.value })}
                        placeholder="例如 核心研发组"
                      />
                    </label>
                  </div>
                  <HttpWarning url={url} />
                  <label className="field">
                    <span>初始化口令（服务器设置后必填）</span>
                    <input className="input" type="password" value={f.setup_token} onChange={(e) => setF({ ...f, setup_token: e.target.value })} />
                  </label>
                  <div className="team-form-grid">
                    <label className="field">
                      <span>管理员用户名</span>
                      <input className="input" value={f.username} onChange={(e) => setF({ ...f, username: e.target.value })} placeholder="2-32 位字母、数字或 . _ -" />
                    </label>
                    <label className="field">
                      <span>你的称呼（选填）</span>
                      <input className="input" value={f.display_name} onChange={(e) => setF({ ...f, display_name: e.target.value })} placeholder="同事看到的名字，例如 李四" />
                    </label>
                  </div>
                  <label className="field">
                    <span>管理员密码</span>
                    <input
                      className="input"
                      type="password"
                      value={f.password}
                      onChange={(e) => setF({ ...f, password: e.target.value })}
                      onKeyDown={(e) => e.key === "Enter" && !busy && validateAndSubmit("setup")}
                      placeholder="至少 6 位，请妥善记住"
                    />
                  </label>
                  <div className="team-panel-acts">
                    <button type="button" className="btn primary" disabled={busy} onClick={() => validateAndSubmit("setup")}>
                      {busy ? "正在初始化…" : "创建团队并连接"}
                    </button>
                  </div>
                </div>
              </div>
            </section>
          )}
        </div>
      </div>
    </div>
  );
}

type TeamTab = "projects" | "contacts" | "invites" | "feishu" | "activity";

const STREAM_CONNECTING = { dot: "dot-off", label: "连接中", hint: "正在建立实时推送连接…" };
const STREAM_VIEW: Record<string, typeof STREAM_CONNECTING | undefined> = {
  sse: { dot: "dot-ok", label: "实时同步", hint: "实时推送已连接，新事件与状态变更秒级同步" },
  polling: { dot: "dot-w", label: "轮询同步", hint: "实时推送不可用，已自动降级为轮询同步" },
};

/** 团队顶栏右上角溢出菜单：低频与危险操作统一收在这里，危险项均二次确认。 */
function TeamMenu({
  who,
  host,
  isAdmin,
  onRename,
  onDisconnect,
  onLeave,
  onClose,
}: {
  who: string;
  host: string;
  isAdmin: boolean;
  onRename: () => void;
  onDisconnect: () => void;
  onLeave: () => void;
  onClose: () => void;
}) {
  const btn = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const act = (f: () => void) => () => {
    setOpen(false);
    f();
  };
  return (
    <>
      <button ref={btn} className="btn icon ghost" aria-label="团队更多操作" title="更多操作" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(true)}>
        <Icon name="more" />
      </button>
      {open && (
        <Menu anchor={{ el: btn.current!, align: "right", minWidth: 208 }} onClose={() => setOpen(false)}>
          <div className="team-menu-h"><b>{who}</b><small>{host}</small></div>
          <hr />
          {isAdmin && <MenuItem icon="pencil" onClick={act(onRename)}>重命名团队…</MenuItem>}
          <MenuItem icon="plus" onClick={act(() => actions.enterNewTeamConnect())}>连接其他团队…</MenuItem>
          <hr />
          <MenuItem icon="link" danger onClick={act(onDisconnect)}>断开连接…</MenuItem>
          <MenuItem icon="external" danger onClick={act(onLeave)}>退出团队…</MenuItem>
          {isAdmin && <MenuItem icon="stop" danger onClick={act(onClose)}>关闭团队…</MenuItem>}
        </Menu>
      )}
    </>
  );
}

function TeamHome({
  team,
  onLogout,
}: {
  team: HubSpaceState;
  onLogout: (expired?: boolean, completed?: string, removeSpace?: boolean) => void;
}) {
  const spaceId = team.space_id;
  const hub: HubState = {
    space_id: team.space_id,
    team_id: team.team_id,
    name: team.name,
    url: team.url,
    connected: team.connected,
    user: team.user,
  };
  const spaceProjects = useStore(scopedProjectsOf);
  const isAdmin = team.user?.role === "admin";
  const [tab, setTab] = useState<TeamTab>("projects");
  const [hubProjects, setHubProjects] = useState<HubProject[]>([]);
  const [contacts, setContacts] = useState<HubMember[]>([]);
  const [activity, setActivity] = useState<TeamActivityItem[]>([]);
  const [activityProjectFilter, setActivityProjectFilter] = useState<string>("");
  const [invites, setInvites] = useState<HubInvite[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [streamMode, setStreamMode] = useState<HubStreamStatus["mode"]>("reconnecting");

  // 项目新建、成员与飞书源弹窗
  const [showNewProj, setShowNewProj] = useState(false);
  const [membersModalProj, setMembersModalProj] = useState<HubProject | null>(null);
  const [feishuModalProj, setFeishuModalProj] = useState<HubProject | null>(null);
  const [reqModalProj, setReqModalProj] = useState<{ hub: HubProject; localId: string } | null>(null);

  // 邀请码生成表单状态（含预授权项目）
  const [inviteRole, setInviteRole] = useState<"member" | "admin">("member");
  const [inviteProjectIds, setInviteProjectIds] = useState<string[]>([]);
  const [maxUsesText, setMaxUsesText] = useState<string>("5");
  const [ttlHours, setTtlHours] = useState<number>(72);
  const [creatingInvite, setCreatingInvite] = useState(false);
  const [freshInvite, setFreshInvite] = useState<HubInvite | null>(null);
  const [inviteFilter, setInviteFilter] = useState<"all" | "active" | "inactive">("all");
  const [revokingCode, setRevokingCode] = useState<string | null>(null);
  const parsedMaxUses = Number.parseInt(maxUsesText.trim(), 10);
  const validMaxUses = Number.isFinite(parsedMaxUses) && parsedMaxUses >= 1 && parsedMaxUses <= 100;

  const load = async (manual = false, nextActivityProject = activityProjectFilter) => {
    if (manual) setRefreshing(true);
    try {
      const actUrl = nextActivityProject
        ? `/api/activity?project_id=${encodeURIComponent(nextActivityProject)}`
        : "/api/activity";
      const projUrl = isAdmin ? "/api/projects?all=true" : "/api/projects";
      const [p, u, a] = await Promise.all([
        api.hub("GET", projUrl, undefined, spaceId),
        api.hub("GET", "/api/contacts", undefined, spaceId),
        api.hub("GET", actUrl, undefined, spaceId).catch(() => ({ activity: [] })),
      ]);
      setHubProjects(p.projects ?? []);
      setContacts(u.users ?? []);
      setActivity(a.activity ?? []);
      if (isAdmin) {
        const inv = await api.hub("GET", "/api/invites", undefined, spaceId);
        setInvites(inv.invites ?? []);
      }
      if (manual) {
        await api.hubSyncProjects(spaceId).catch(() => {});
        await api.hubKbPull(spaceId).catch(() => {});
        await actions.refreshProjects().catch(() => {});
      }
      setError(null);
    } catch (e) {
      if (!(await api.hubState(spaceId)).connected) return onLogout(true);
      setError(errText(e));
    } finally {
      if (manual) setRefreshing(false);
    }
  };

  useEffect(() => {
    load(false, activityProjectFilter);
    api.hubStreamStatus()
      .then((list) => {
        const hit = list.find((s) => s.space_id === spaceId);
        if (hit) setStreamMode(hit.mode);
      })
      .catch(() => {});

    let debounceTimer: ReturnType<typeof setTimeout> | undefined;
    const scheduleRefresh = () => {
      clearTimeout(debounceTimer);
      debounceTimer = setTimeout(() => {
        load(false, activityProjectFilter);
      }, 150);
    };

    const un = onHubEvent((ev) => {
      if (ev.space_id !== spaceId) return;
      if (ev.kind === "stream_status") {
        setStreamMode(ev.mode);
        if (ev.mode === "expired") {
          onLogout(true);
        } else if (ev.mode === "sse") {
          scheduleRefresh();
        }
        return;
      }
      if (
        ev.kind === "signal" &&
        ["capsules.updated", "kb.updated", "projects.updated", "contacts.updated"].includes(ev.topic)
      ) {
        scheduleRefresh();
      } else if (ev.kind === "event") {
        scheduleRefresh();
      }
    });

    const onFeishuUpdated = () => scheduleRefresh();
    window.addEventListener("dp-hub-feishu-updated", onFeishuUpdated);

    // SSE 正常工作时不再高频轮询；仅保留 60 秒低频兜底防止极端代理丢包
    const fallbackTimer = setInterval(() => load(false, activityProjectFilter), 60_000);
    return () => {
      clearTimeout(debounceTimer);
      clearInterval(fallbackTimer);
      window.removeEventListener("dp-hub-feishu-updated", onFeishuUpdated);
      un.then((f) => f());
    };
  }, [spaceId, activityProjectFilter]);

  const now = Date.now();
  const memberStats = useMemo(() => {
    let online = 0;
    let disabled = 0;
    for (const u of contacts) {
      if (u.disabled) disabled++;
      else if (u.online) online++;
    }
    return { total: contacts.length, online, disabled };
  }, [contacts]);

  const projectNameMap = useMemo(() => {
    const m = new Map<string, string>();
    for (const p of hubProjects) m.set(p.id, p.name);
    return m;
  }, [hubProjects]);

  const inviteView = useMemo(() => {
    const items = invites.map((inv) => ({ inv, status: resolveInviteStatus(inv, now) }));
    const active = items.filter((x) => x.status === "active").length;
    const inactive = items.length - active;
    const visible =
      inviteFilter === "active"
        ? items.filter((x) => x.status === "active")
        : inviteFilter === "inactive"
          ? items.filter((x) => x.status !== "active")
          : items;
    return { items, visible, active, inactive };
  }, [invites, inviteFilter, now]);

  const toggleInviteProject = (pid: string) => {
    setInviteProjectIds((cur) => (cur.includes(pid) ? cur.filter((x) => x !== pid) : [...cur, pid]));
  };

  const bindLocalFolder = async (hp: HubProject) => {
    const dir = await open({ directory: true, multiple: false, title: `为项目「${hp.name}」绑定本地代码目录（开发可选）` });
    if (!dir || Array.isArray(dir)) return;
    try {
      let local = spaceProjects.find((p) => p.hub_project_id === hp.id);
      if (!local) {
        const synced = await api.hubSyncProjects(spaceId);
        local = synced.find((p) => p.hub_project_id === hp.id);
      }
      if (!local) {
        toast("你不在该项目成员列表中", "加入项目后再绑定本地代码目录", "warn");
        return;
      }
      await api.bindProjectPath(local.id, dir);
      await actions.refreshProjects();
      toast("已绑定本地代码目录", `${hp.name} → ${dir}`, "success");
    } catch (e) {
      toastError(e, "绑定目录失败");
    }
  };

  const unbindLocalFolder = async (hp: HubProject) => {
    const local = spaceProjects.find((p) => p.hub_project_id === hp.id);
    if (!local?.local_path) return;
    const ok = await confirmDialog(
      `解绑「${hp.name}」的本地代码目录`,
      <p>仅解除本机目录映射，不会删除本地文件、团队项目或历史任务；解绑后自动切回免仓库协作模式。</p>,
      { okText: "解绑本地目录" },
    );
    if (!ok) return;
    try {
      await api.unbindProjectPath(local.id);
      await actions.refreshProjects();
      toast("已切回免仓库模式", `已解除 ${hp.name} 的本地目录绑定`, "info");
    } catch (e) {
      toastError(e, "解绑目录失败");
    }
  };

  const renameTeam = async () => {
    const next = await promptDialog("重命名团队", team.name);
    if (!next || next.trim() === team.name) return;
    try {
      await api.hub("PUT", "/api/team", { name: next.trim() }, spaceId);
      await actions.refreshSpaces();
      toast("已更新团队名称", next.trim(), "success");
    } catch (e) {
      toastError(e, "更新团队名称失败");
    }
  };

  const [savingHookPolicy, setSavingHookPolicy] = useState(false);
  const toggleTeamCommitHookPolicy = async (nextRequired: boolean) => {
    if (!isAdmin || savingHookPolicy) return;
    setSavingHookPolicy(true);
    try {
      await api.hub("PUT", "/api/team", { require_commit_hook: nextRequired }, spaceId);
      await actions.refreshSpaces();
      toast(
        nextRequired ? "已开启团队强制提交钩子" : "已取消强制要求",
        nextRequired
          ? "成员不可关闭本团队项目的变更记录钩子，一键提交也将强制生成变更记录"
          : "成员可在设置页自行决定是否启用提交钩子",
        "success",
      );
    } catch (e) {
      toastError(e, "更新团队提交钩子策略失败");
    } finally {
      setSavingHookPolicy(false);
    }
  };

  const manage = async (
    u: HubMember,
    label: string,
    desc: string,
    change: { role?: string; disabled?: boolean; revoke?: boolean },
    danger = false,
  ) => {
    const ok = await confirmDialog(`${label}（${u.display_name}）`, <p>{desc}</p>, { okText: label, danger });
    if (!ok) return;
    setBusyId(u.id);
    try {
      await api.hub("POST", `/api/members/${u.id}`, change, spaceId);
      toast(`已${label}`, `${u.display_name}（@${u.username}）`, "success");
      await load();
    } catch (e) {
      toastError(e);
    } finally {
      setBusyId(null);
    }
  };

  const deleteMember = async (u: HubMember) => {
    const ok = await confirmDialog(
      `注销账号（${u.display_name}）`,
      <>
        <p>确认永久注销 <b>{u.display_name}</b>（@{u.username}）？</p>
        <p className="muted small">注销后会删除该账号、立刻让所有设备掉线、清空其项目成员关系与任务同步记录。</p>
      </>,
      { okText: "确认注销", danger: true },
    );
    if (!ok) return;
    setBusyId(u.id);
    try {
      await api.hub("DELETE", `/api/members/${u.id}`, undefined, spaceId);
      toast("已注销账号", `${u.display_name}（@${u.username}）`, "success");
      await load();
    } catch (e) {
      toastError(e, "注销失败");
    } finally {
      setBusyId(null);
    }
  };

  const createInvite = async () => {
    if (!validMaxUses) {
      toast("可用次数需在 1 到 100 之间", undefined, "warn");
      return;
    }
    setCreatingInvite(true);
    try {
      const r = await api.hub(
        "POST",
        "/api/invites",
        {
          role: inviteRole,
          max_uses: parsedMaxUses,
          ttl_hours: ttlHours,
          project_ids: inviteProjectIds,
        },
        spaceId,
      );
      const created: HubInvite = r.invite;
      setFreshInvite(created);
      await navigator.clipboard.writeText(created.code).catch(() => {});
      toast("新邀请码已生成并复制", `邀请码：${created.code}`, "success");
      await load();
    } catch (e) {
      toastError(e, "生成邀请码失败");
    } finally {
      setCreatingInvite(false);
    }
  };

  const revokeInvite = async (inv: HubInvite) => {
    const ok = await confirmDialog(
      `作废邀请码 ${inv.code}`,
      <p>作废后这个邀请码立刻失效，还没用它注册的同事将无法使用；已经加入团队的同事不受影响。</p>,
      { okText: "确认作废", danger: true },
    );
    if (!ok) return;
    setRevokingCode(inv.code);
    try {
      await api.hub("DELETE", `/api/invites/${encodeURIComponent(inv.code)}`, undefined, spaceId);
      if (freshInvite?.code === inv.code) setFreshInvite(null);
      toast("邀请码已作废", inv.code, "success");
      await load();
    } catch (e) {
      toastError(e, "作废失败");
    } finally {
      setRevokingCode(null);
    }
  };

  const disconnect = async () => {
    const ok = await confirmDialog(
      `断开「${team.name}」`,
      <p>断开后仅退出当前团队登录，不影响其他已连接团队，也不影响本机项目与对话记录。</p>,
      { okText: "断开", danger: true },
    );
    if (ok) onLogout(false, undefined, false);
  };

  const endMembership = async (action: "leave" | "close") => {
    const close = action === "close";
    const title = close ? "关闭团队" : "退出团队";
    const ok = await confirmDialog(
      `${title}（${team.name}）`,
      <p>
        {close
          ? "所有成员将无法再登录此中心，邀请码全部失效。历史数据保留，无法通过客户端恢复。"
          : "将注销你在此团队的账号并清除共享任务、飞书绑定和你发出的有效邀请。"}
        本机项目、对话和其他团队不受影响。
      </p>,
      { danger: true, okText: title },
    );
    if (!ok) return;
    try {
      await api.hub("POST", "/api/team/" + action, undefined, spaceId);
      onLogout(true, close ? "团队已关闭" : "已退出团队", true);
    } catch (e) {
      toastError(e);
    }
  };

  const tabs: [TeamTab, string, number?][] = [
    ["projects", "项目", hubProjects.length],
    ["contacts", "通讯录"],
    ...(isAdmin ? ([["invites", "邀请码", inviteView.active]] as [TeamTab, string, number?][]) : []),
    ["feishu", "飞书"],
    ["activity", "动态"],
  ];
  const stream = STREAM_VIEW[streamMode] ?? STREAM_CONNECTING;

  const ttlLabel = TTL_PRESETS.find((x) => x.hours === ttlHours)?.label ?? `${ttlHours} 小时`;

  return (
    <div className="page">
      <Toolbar title={team.name}>
        <div className="seg" role="group" aria-label="团队管理分区">
          {tabs.map(([key, label, count]) => (
            <button key={key} className={tab === key ? "on" : ""} aria-pressed={tab === key} onClick={() => setTab(key)}>
              {label}{count ? <span className="team-tab-n">{count}</span> : null}
            </button>
          ))}
        </div>
        <div className="spacer" data-tauri-drag-region />
        <span className="team-conn" role="status" title={`${stream.hint}\n${team.url}`}>
          <span className={"dot " + stream.dot} />{stream.label}
        </span>
        <TeamMenu
          who={`${team.user?.display_name ?? ""}${isAdmin ? "（管理员）" : ""}`}
          host={team.url.replace(/^https?:\/\//, "")}
          isAdmin={isAdmin}
          onRename={renameTeam}
          onDisconnect={disconnect}
          onLeave={() => endMembership("leave")}
          onClose={() => endMembership("close")}
        />
      </Toolbar>

      <HttpWarning url={team.url} />
      {error && (
        <div className="banner warn">
          <Icon name="alert" />
          <span className="banner-t">{error}</span>
          <button className="btn small" onClick={() => load(true)}>重试</button>
        </div>
      )}

      <div className="page-body team-body">
        <div className="team-wrap">
          {tab === "projects" && (
            <>
              <div className="banner info" style={{ marginBottom: 12 }}>
                <Icon name="book" />
                <span className="banner-t">
                  <b>团队项目与本地仓库已拆开</b>：加入团队并获得项目授权后，产品/测试/运营等非开发成员<b>无需本地 Git 仓库</b>，直接选中心项目即可提单、看待认领池、查共享知识库与派活分析（附件存本机空工作区）；开发人员可在各项目下方展开「高级：本地代码目录」按需绑定。
                </span>
              </div>
              {isAdmin ? (
                <div className="team-policy-card">
                  <div className="team-policy-t">
                    <div className="hook-title-row">
                      <Icon name="shield" size={14} />
                      <b>强制团队成员开启 Git 提交变更记录钩子（pre-commit）</b>
                      {team.require_commit_hook && <span className="kb-badge guard">强制生效中</span>}
                    </div>
                    <small className="muted">
                      开启后策略同步至团队中心（Hub）：本团队项目成员不可关闭双轨 pre-commit 钩子，且一键提交强制生成按端变更记录随同一次提交入库。
                    </small>
                  </div>
                  <input
                    type="checkbox"
                    className="switch"
                    aria-label="强制团队成员开启 Git 提交变更记录钩子"
                    checked={!!team.require_commit_hook}
                    disabled={savingHookPolicy}
                    onChange={(e) => toggleTeamCommitHookPolicy(e.target.checked)}
                  />
                </div>
              ) : team.require_commit_hook ? (
                <div className="banner warn small" style={{ marginBottom: 12 }}>
                  <Icon name="shield" size={14} />
                  <span className="banner-t">
                    <b>团队管理员已开启强制提交变更记录策略</b>：本团队项目的双轨 pre-commit 钩子不可关闭。
                  </span>
                  <button
                    className="btn small"
                    onClick={() => actions.go({ kind: "settings", pane: "prompt" })}
                  >
                    检查/一键安装钩子
                  </button>
                </div>
              ) : null}
              <div className="team-bar">
                <span className="muted small">
                  共 {hubProjects.length} 个团队项目 · 资产按项目硬隔离，非项目成员无法读写私有项目胶囊与知识库
                </span>
                <div className="spacer" />
                {isAdmin && (
                  <button className="btn small primary" onClick={() => setShowNewProj(true)}>
                    <Icon name="plus" size={14} />新建项目
                  </button>
                )}
                <button className="btn icon mini ghost" title="同步团队项目" disabled={refreshing} onClick={() => load(true)}>
                  <Icon name="refresh" size={14} />
                </button>
              </div>

              {hubProjects.length === 0 ? (
                <div className="empty">
                  <Icon name="folder" size={26} className="empty-i" />
                  <span>暂无有权限的团队项目</span>
                  <span className="muted small">
                    {isAdmin ? "点击上方「新建项目」创建团队项目并分配成员。" : "请联系团队管理员将你加入对应项目组（无需本地 Git 仓库）。"}
                  </span>
                </div>
              ) : (
                <div className="list team-proj-list">
                  {hubProjects.map((hp) => {
                    const local = spaceProjects.find((p) => p.hub_project_id === hp.id);
                    const canManage = isAdmin || hp.my_role === "maintainer";
                    const canUse = hp.is_member || hp.visibility === "team";
                    return (
                      <div key={hp.id} className="team-proj-item team-proj-stack">
                        <div className="team-proj-top">
                          <div className="team-proj-main">
                            <div className="team-proj-head">
                              <Icon name="folder" size={15} />
                              <b>{hp.name}</b>
                              <code className="team-proj-slug">#{hp.slug}</code>
                              <span className={"pill " + (hp.visibility === "team" ? "team-st-ok" : "")}>
                                {hp.visibility === "team" ? "全团队可见" : "私有隔离"}
                              </span>
                              {hp.drift_policy === "block" && (
                                <span className="pill team-st-danger" title="团队管理员已开启偏离检测强制阻断：存在需求偏离时禁止提交/合并">
                                  偏离强制阻断
                                </span>
                              )}
                              {hp.my_role === "maintainer" && <span className="pill team-pill-admin">维护者</span>}
                              {!canUse && <span className="pill team-st-muted">未加入</span>}
                              {canUse && (
                                <span className={"pill " + (local?.local_path ? "team-st-ok" : "")}>
                                  {local?.local_path ? "已绑本地代码" : "免仓库模式"}
                                </span>
                              )}
                            </div>
                            <div className="team-proj-meta muted small">
                              <span>{hp.member_count} 位成员</span>
                              {canUse && !local?.local_path && (
                                <span>免本地仓库：可直接提单、看待认领池、查共享知识库与派活粗定位</span>
                              )}
                            </div>
                            {(local?.local_path || hp.sanitized_remote) && (
                              <div className="team-proj-info">
                                {local?.local_path && <CopyLine icon="folder" label="本地代码目录" value={local.local_path} />}
                                {hp.sanitized_remote && <CopyLine icon="branch" label="仓库地址" value={hp.sanitized_remote} />}
                              </div>
                            )}
                          </div>
                          <div className="team-proj-acts">
                            {canUse && local && (
                              <button
                                className="btn small primary"
                                onClick={() => actions.go({ kind: "new", projectId: local.id })}
                              >
                                <Icon name="plus" size={13} />{local.local_path ? "派活" : "派活 / 提单"}
                              </button>
                            )}
                            {canUse && local && (
                              <button
                                className="btn small"
                                onClick={() => setReqModalProj({ hub: hp, localId: local.id })}
                              >
                                <Icon name="spark" size={13} />需求拆解
                              </button>
                            )}
                            {canUse && local && (
                              <button
                                className="btn small"
                                onClick={() => actions.go({ kind: "docs", projectId: local.id })}
                              >
                                <Icon name="book" size={13} />共享知识库
                              </button>
                            )}
                            {(canUse || isAdmin) && (
                              <button className="btn small" onClick={() => setFeishuModalProj(hp)}>
                                <Icon name="file" size={13} />飞书源
                              </button>
                            )}
                            {(canUse || isAdmin) && (
                              <button className="btn small" onClick={() => setMembersModalProj(hp)}>
                                <Icon name="team" size={13} />{canManage ? "成员权限" : "查看成员"}
                              </button>
                            )}
                            {isAdmin && <div className="spacer" />}
                            {isAdmin && (
                              <button
                                className={"btn small" + (hp.drift_policy === "block" ? " danger" : "")}
                                title="默认偏离时仅提示确认不硬阻断；管理员可按项目切换为强制阻断"
                                onClick={async () => {
                                  const nextPolicy = hp.drift_policy === "block" ? "warn_confirm" : "block";
                                  try {
                                    await api.hub(
                                      "PUT",
                                      `/api/projects/${hp.id}`,
                                      { drift_policy: nextPolicy },
                                      spaceId,
                                    );
                                    toast(
                                      nextPolicy === "block" ? "已启用偏离强制阻断" : "已切回偏离提示确认",
                                      hp.name,
                                      nextPolicy === "block" ? "warn" : "success",
                                    );
                                    await load(true);
                                  } catch (e) {
                                    toastError(e, "更新偏离策略失败");
                                  }
                                }}
                              >
                                <Icon name="shield" size={13} />
                                {hp.drift_policy === "block" ? "解除强制阻断" : "偏离强制阻断"}
                              </button>
                            )}
                            {isAdmin && (
                              <button
                                className="link small danger"
                                onClick={async () => {
                                  const ok = await confirmDialog(
                                    `归档项目「${hp.name}」`,
                                    <p>归档后该项目将从活跃项目列表隐藏，成员无法再向其同步任务或发起新胶囊。</p>,
                                    { okText: "归档", danger: true },
                                  );
                                  if (!ok) return;
                                  try {
                                    await api.hub("DELETE", `/api/projects/${hp.id}`, undefined, spaceId);
                                    toast("已归档项目", hp.name, "info");
                                    await load(true);
                                  } catch (e) {
                                    toastError(e, "归档失败");
                                  }
                                }}
                              >
                                归档
                              </button>
                            )}
                          </div>
                        </div>
                        {canUse && (
                          <details className="team-proj-adv">
                            <summary>
                              <span>高级：本地代码目录绑定（开发人员可选）</span>
                              <span className="muted small">
                                {local?.local_path ? "已绑定 · 可改绑或解绑" : "非开发成员无需设置"}
                              </span>
                            </summary>
                            <div className="team-proj-adv-body">
                              <span className="muted small">
                                {local?.local_path
                                  ? "已绑定的目录用于隔离 worktree 改代码、Git 分支与 Diff 审阅。"
                                  : "仅开发人员需要改代码、跑测试或审阅 Diff 时绑定本机 Git 仓库目录；不绑定时默认使用本机空工作区 + 共享知识库 / 飞书 / Apifox 粗定位。"}
                              </span>
                              <div className="row-flex">
                                <button className="btn small" onClick={() => bindLocalFolder(hp)}>
                                  <Icon name="folder" size={13} />{local?.local_path ? "更换本地目录…" : "绑定本地代码目录…"}
                                </button>
                                {local?.local_path && (
                                  <button className="btn small ghost" onClick={() => unbindLocalFolder(hp)}>
                                    解绑并切回免仓库
                                  </button>
                                )}
                              </div>
                            </div>
                          </details>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </>
          )}

          {tab === "contacts" && (
            <>
              <div className="team-bar">
                <span className="muted small">
                  共 {memberStats.total} 位成员 · {memberStats.online} 位在线
                  {memberStats.disabled > 0 ? ` · ${memberStats.disabled} 位已停用` : ""}
                </span>
                <div className="spacer" />
                {isAdmin && (
                  <button className="btn small" onClick={() => setTab("invites")}>
                    <Icon name="plus" size={14} />邀请新同事
                  </button>
                )}
                <button className="btn icon mini ghost" title="刷新通讯录" disabled={refreshing} onClick={() => load(true)}>
                  <Icon name="refresh" size={14} />
                </button>
              </div>

              <div className="list">
                {contacts.map((u) => {
                  const isSelf = u.id === team.user?.id;
                  const rowBusy = busyId === u.id;
                  return (
                    <div key={u.id} className={"contact" + (u.disabled ? " is-disabled" : "")}>
                      <Avatar name={u.display_name} online={!!u.online && !u.disabled} />
                      <div className="contact-t">
                        <div className="contact-name">
                          <b>{u.display_name}</b>
                          {isSelf && <span className="pill">我</span>}
                          {u.role === "admin" && <span className="pill team-pill-admin">管理员</span>}
                          {u.disabled && <span className="pill team-pill-danger">已停用</span>}
                          {u.feishu_bound && <span className="pill" title={u.feishu_name ?? "已绑定飞书"}>飞书</span>}
                        </div>
                        <span className="muted small">
                          @{u.username} ·{" "}
                          {u.disabled
                            ? "账号已停用"
                            : u.online
                              ? "在线"
                              : u.last_seen
                                ? `${timeAgo(u.last_seen)}活跃`
                                : "还没上线过"}
                        </span>
                      </div>
                      <div className="spacer" />
                      <div className="contact-acts">
                        {isSelf && (
                          <button
                            type="button"
                            className={u.feishu_bound ? "link small" : "btn small"}
                            onClick={() => setTab("feishu")}
                          >
                            {u.feishu_bound ? "管理飞书绑定" : "绑定本人飞书"}
                          </button>
                        )}
                        {isAdmin && !isSelf && (
                          <>
                            {!u.disabled && (
                              <>
                                <button
                                  className="link small"
                                  disabled={rowBusy}
                                  onClick={() =>
                                    manage(
                                      u,
                                      u.role === "admin" ? "改为普通成员" : "设为管理员",
                                      u.role === "admin"
                                        ? "降级为普通成员后，对方将不能再管理成员和邀请码，并需要重新登录。"
                                        : "设为管理员后，对方可以管理项目、成员和邀请码；角色变更后需要重新登录生效。",
                                      { role: u.role === "admin" ? "member" : "admin" },
                                    )
                                  }
                                >
                                  {u.role === "admin" ? "改为成员" : "设为管理员"}
                                </button>
                                <button
                                  className="link small"
                                  disabled={rowBusy}
                                  onClick={() =>
                                    manage(u, "强制下线", "清除该成员所有设备登录状态，需重新登录。", { revoke: true })
                                  }
                                >
                                  强制下线
                                </button>
                              </>
                            )}
                            <button
                              className={"link small" + (!u.disabled ? " danger" : "")}
                              disabled={rowBusy}
                              onClick={() =>
                                manage(
                                  u,
                                  u.disabled ? "启用账号" : "停用账号",
                                  u.disabled ? "重新启用后，该成员可以再次登录团队中心。" : "停用后该成员会立刻掉线且无法再登录。",
                                  { disabled: !u.disabled },
                                  !u.disabled,
                                )
                              }
                            >
                              {u.disabled ? "启用" : "停用"}
                            </button>
                            <button className="link small danger" disabled={rowBusy} onClick={() => deleteMember(u)}>
                              注销
                            </button>
                          </>
                        )}
                        {!u.disabled && !isSelf && (
                          <button className="btn small" disabled={rowBusy} onClick={() => startCapsuleToUser(u.id)}>
                            <Icon name="relay" size={13} />发胶囊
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
              <section className="card team-inv-create">
                <div className="team-panel-h">
                  <div>
                    <h3>生成新邀请码</h3>
                    <p className="muted small">支持预授权指定项目组：同事用该邀请码注册后自动获得勾选项目的访问权限。</p>
                  </div>
                </div>

                <div className="team-inv-form">
                  <div className="team-inv-row">
                    <span className="team-inv-lbl">加入角色</span>
                    <div className="team-inv-ctrl">
                      <div className="seg">
                        <button type="button" className={inviteRole === "member" ? "on" : ""} onClick={() => setInviteRole("member")}>普通成员</button>
                        <button type="button" className={inviteRole === "admin" ? "on" : ""} onClick={() => setInviteRole("admin")}>管理员</button>
                      </div>
                    </div>
                  </div>

                  {hubProjects.length > 0 && (
                    <div className="team-inv-row">
                      <span className="team-inv-lbl">预授权项目</span>
                      <div className="team-inv-ctrl">
                        <div className="team-chips">
                          {hubProjects.map((p) => {
                            const on = inviteProjectIds.includes(p.id);
                            return (
                              <button
                                key={p.id}
                                type="button"
                                className={"team-chip" + (on ? " on" : "")}
                                onClick={() => toggleInviteProject(p.id)}
                              >
                                {on ? "✓ " : ""}{p.name}
                              </button>
                            );
                          })}
                        </div>
                      </div>
                    </div>
                  )}

                  <div className="team-inv-row">
                    <span className="team-inv-lbl">最多可用次数</span>
                    <div className="team-inv-ctrl">
                      <div className="team-chips">
                        {MAX_USES_PRESETS.map((n) => (
                          <button key={n} type="button" className={"team-chip" + (parsedMaxUses === n ? " on" : "")} onClick={() => setMaxUsesText(String(n))}>
                            {n === 1 ? "1 次（单人）" : `${n} 次`}
                          </button>
                        ))}
                      </div>
                      <label className="team-custom-num">
                        <span className="muted small">自定义</span>
                        <input
                          className="input"
                          type="number"
                          min={1}
                          max={100}
                          value={maxUsesText}
                          onChange={(e) => setMaxUsesText(e.target.value)}
                          onBlur={() => {
                            if (!validMaxUses) setMaxUsesText("5");
                            else setMaxUsesText(String(parsedMaxUses));
                          }}
                        />
                        <span className="muted small">次</span>
                      </label>
                    </div>
                  </div>

                  <div className="team-inv-row">
                    <span className="team-inv-lbl">有效期</span>
                    <div className="team-inv-ctrl">
                      <div className="team-chips">
                        {TTL_PRESETS.map((p) => (
                          <button key={p.hours} type="button" className={"team-chip" + (ttlHours === p.hours ? " on" : "")} onClick={() => setTtlHours(p.hours)}>
                            {p.label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>
                </div>

                <div className="team-inv-foot">
                  <span className="muted small">
                    将生成「{inviteRole === "admin" ? "管理员" : "普通成员"}」邀请码，预授权 <b>{inviteProjectIds.length}</b> 个项目，最多 <b>{validMaxUses ? parsedMaxUses : "—"}</b> 人次，<b>{ttlLabel}</b>内有效。
                  </span>
                  <div className="spacer" />
                  <button type="button" className="btn primary" disabled={creatingInvite} onClick={createInvite}>
                    <Icon name="plus" size={14} />
                    {creatingInvite ? "生成中…" : "生成邀请码"}
                  </button>
                </div>

                {freshInvite && (
                  <div className="team-fresh">
                    <div className="team-fresh-top">
                      <Icon name="checkCircle" size={16} className="ok" />
                      <b>邀请码已生成并自动复制</b>
                      <code className="team-fresh-code">{freshInvite.code}</code>
                      <div className="spacer" />
                      <button type="button" className="btn small" onClick={() => copyText(freshInvite.code, "已复制邀请码", freshInvite.code)}>
                        <Icon name="copy" size={13} />复制邀请码
                      </button>
                      <button
                        type="button"
                        className="btn small primary"
                        onClick={() => copyText(buildInviteShareText(team.url, freshInvite), "已复制给同事的邀请文案", "包含中心地址、邀请码和加入步骤")}
                      >
                        <Icon name="relay" size={13} />复制给同事的邀请文案
                      </button>
                      <button type="button" className="btn icon mini ghost" title="收起" onClick={() => setFreshInvite(null)}>
                        <Icon name="x" size={13} />
                      </button>
                    </div>
                  </div>
                )}
              </section>

              <div className="team-bar">
                <div className="team-chips">
                  <button type="button" className={"team-chip" + (inviteFilter === "all" ? " on" : "")} onClick={() => setInviteFilter("all")}>
                    全部 <em>{inviteView.items.length}</em>
                  </button>
                  <button type="button" className={"team-chip" + (inviteFilter === "active" ? " on" : "")} onClick={() => setInviteFilter("active")}>
                    有效中 <em>{inviteView.active}</em>
                  </button>
                  <button type="button" className={"team-chip" + (inviteFilter === "inactive" ? " on" : "")} onClick={() => setInviteFilter("inactive")}>
                    已失效 <em>{inviteView.inactive}</em>
                  </button>
                </div>
                <div className="spacer" />
                <button className="btn icon mini ghost" title="刷新邀请码列表" disabled={refreshing} onClick={() => load(true)}>
                  <Icon name="refresh" size={14} />
                </button>
              </div>

              {inviteView.visible.length === 0 ? (
                <div className="card team-empty-card muted small">
                  {inviteView.items.length === 0 ? "还没有生成过邀请码。" : "当前筛选下没有邀请码。"}
                </div>
              ) : (
                <div className="list team-inv-list">
                  {inviteView.visible.map(({ inv, status }) => {
                    const active = status === "active";
                    const remaining = Math.max(0, inv.max_uses - inv.used);
                    const statusClass =
                      status === "active" ? "team-st-ok" : status === "revoked" ? "team-st-danger" : status === "expired" ? "team-st-warn" : "team-st-muted";
                    return (
                      <div key={inv.code} className={"team-inv-item" + (active ? "" : " is-inactive")}>
                        <div className="team-inv-main">
                          <div className="team-inv-head">
                            <code className="team-inv-code">{inv.code}</code>
                            <span className={"pill " + statusClass}>{INVITE_STATUS_LABEL[status]}</span>
                            <span className={"pill" + (inv.role === "admin" ? " team-pill-admin" : "")}>
                              {inv.role === "admin" ? "管理员" : "普通成员"}
                            </span>
                            {(inv.project_ids ?? []).map((pid) => (
                              <span key={pid} className="pill">{projectNameMap.get(pid) ?? pid.slice(0, 8)}</span>
                            ))}
                          </div>
                          <div className="team-inv-meta muted small">
                            <span>已用 {inv.used}/{inv.max_uses} 次{active ? `（还剩 ${remaining} 次）` : ""}</span>
                            <span>
                              {status === "active"
                                ? `${formatRemaining(inv.expires_at, now)} · ${formatDateTime(inv.expires_at)} 过期`
                                : status === "revoked"
                                  ? inv.revoked_at ? `已于 ${formatDateTime(inv.revoked_at)} 作废` : "已手动作废"
                                  : status === "expired"
                                    ? `已于 ${formatDateTime(inv.expires_at)} 过期`
                                    : `名额已用完`}
                            </span>
                          </div>
                        </div>
                        <div className="team-inv-acts">
                          {active ? (
                            <>
                              <button type="button" className="link small" onClick={() => copyText(inv.code, "已复制邀请码", inv.code)}>复制码</button>
                              <button
                                type="button"
                                className="link small"
                                onClick={() => copyText(buildInviteShareText(team.url, inv), "已复制给同事的邀请文案")}
                              >
                                复制文案
                              </button>
                              <button
                                type="button"
                                className="link small danger"
                                disabled={revokingCode === inv.code}
                                onClick={() => revokeInvite(inv)}
                              >
                                {revokingCode === inv.code ? "作废中…" : "作废"}
                              </button>
                            </>
                          ) : (
                            <span className="muted small">{INVITE_STATUS_LABEL[status]}</span>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </>
          )}

          {tab === "feishu" && (
            <div className="team-feishu-wrap">
              <TeamFeishuSection hub={hub} spaceId={spaceId} onAuthExpired={() => onLogout(true)} />
            </div>
          )}

          {tab === "activity" && (
            <>
              <div className="team-bar">
                <div className="team-chips">
                  <button
                    type="button"
                    className={"team-chip" + (activityProjectFilter === "" ? " on" : "")}
                    onClick={() => setActivityProjectFilter("")}
                  >
                    全部授权项目
                  </button>
                  {hubProjects
                    .filter((p) => p.is_member || p.visibility === "team")
                    .map((p) => (
                      <button
                        key={p.id}
                        type="button"
                        className={"team-chip" + (activityProjectFilter === p.id ? " on" : "")}
                        onClick={() => setActivityProjectFilter(p.id)}
                      >
                        {p.name}
                      </button>
                    ))}
                </div>
                <div className="spacer" />
                <button className="btn icon mini ghost" title="刷新动态" disabled={refreshing} onClick={() => load(true)}>
                  <Icon name="refresh" size={14} />
                </button>
              </div>

              {activity.length === 0 ? (
                <div className="empty">
                  <Icon name="relay" size={26} className="empty-i" />
                  <span>当前项目范围下暂无团队协作动态</span>
                  <span className="muted small">仅展示胶囊接力、待认领池认领、飞书提单与共享知识库沉淀事件，不监控个人本机任务。</span>
                </div>
              ) : (
                <div className="list">
                  {activity.map((item) => (
                    <TeamActivityRow key={item.id} item={item} />
                  ))}
                </div>
              )}
            </>
          )}
        </div>
      </div>

      {showNewProj && (
        <NewProjectDialog
          spaceId={spaceId}
          onClose={() => setShowNewProj(false)}
          onCreated={async () => {
            setShowNewProj(false);
            await load(true);
          }}
        />
      )}

      {membersModalProj && (
        <ProjectMembersDialog
          spaceId={spaceId}
          project={membersModalProj}
          contacts={contacts.filter((c) => !c.disabled)}
          canManage={isAdmin || membersModalProj.my_role === "maintainer"}
          onClose={() => {
            setMembersModalProj(null);
            load(true);
          }}
        />
      )}

      {feishuModalProj && (
        <ProjectFeishuBindingsDialog
          spaceId={spaceId}
          project={feishuModalProj}
          canManage={isAdmin || feishuModalProj.my_role === "maintainer"}
          onClose={() => setFeishuModalProj(null)}
        />
      )}

      {reqModalProj && (
        <Dialog
          title={`需求拆解分发 · ${reqModalProj.hub.name}`}
          wide
          onClose={() => setReqModalProj(null)}
          actions={<button className="btn" onClick={() => setReqModalProj(null)}>关闭</button>}
        >
          <div className="req-modal-body">
            <RequirementSplitPanel
              projectId={reqModalProj.localId}
              projectName={reqModalProj.hub.name}
              hubProjectId={reqModalProj.hub.id}
              spaceId={spaceId}
              onClose={() => setReqModalProj(null)}
            />
          </div>
        </Dialog>
      )}
    </div>
  );
}

function NewProjectDialog({
  spaceId,
  onClose,
  onCreated,
}: {
  spaceId: string;
  onClose: () => void;
  onCreated: () => Promise<void>;
}) {
  const [name, setName] = useState("");
  const [slug, setSlug] = useState("");
  const [remoteUrl, setRemoteUrl] = useState("");
  const [visibility, setVisibility] = useState<"private" | "team">("private");
  const [busy, setBusy] = useState(false);

  const submit = async () => {
    if (!name.trim() || busy) return;
    setBusy(true);
    try {
      await api.hub(
        "POST",
        "/api/projects",
        {
          name: name.trim(),
          slug: slug.trim() || null,
          remote_url: remoteUrl.trim() || null,
          visibility,
        },
        spaceId,
      );
      toast("项目已创建", name.trim(), "success");
      await onCreated();
    } catch (e) {
      toastError(e, "创建项目失败");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      title="新建团队项目"
      onClose={onClose}
      actions={
        <>
          <button className="btn" onClick={onClose}>取消</button>
          <button className="btn primary" disabled={!name.trim() || busy} onClick={submit}>
            {busy ? "创建中…" : "创建项目"}
          </button>
        </>
      }
    >
      <label className="field">
        项目名称
        <input className="input" value={name} onChange={(e) => setName(e.target.value)} placeholder="例如 核心订单服务" />
      </label>
      <label className="field">
        项目标识 slug（选填，用于飞书 #项目名 路由）
        <input className="input" value={slug} onChange={(e) => setSlug(e.target.value)} placeholder="留空自动生成，如 order-service" />
      </label>
      <label className="field">
        Git 远端地址（选填；非开发成员免仓库，仅用于开发人员自动匹配本机代码目录）
        <input className="input" value={remoteUrl} onChange={(e) => setRemoteUrl(e.target.value)} placeholder="https://git.company.com/org/repo.git" />
      </label>
      <div className="field">
        可见性与资产隔离
        <div className="seg">
          <button type="button" className={visibility === "private" ? "on" : ""} onClick={() => setVisibility("private")}>
            私有隔离（仅授权成员）
          </button>
          <button type="button" className={visibility === "team" ? "on" : ""} onClick={() => setVisibility("team")}>
            全团队可见
          </button>
        </div>
      </div>
    </Dialog>
  );
}

function ProjectMembersDialog({
  spaceId,
  project,
  contacts,
  canManage,
  onClose,
}: {
  spaceId: string;
  project: HubProject;
  contacts: HubMember[];
  canManage: boolean;
  onClose: () => void;
}) {
  const [members, setMembers] = useState<HubProjectMember[]>([]);
  const [addUserId, setAddUserId] = useState("");
  const [addRole, setAddRole] = useState<"developer" | "maintainer">("developer");
  const [busy, setBusy] = useState(false);

  const loadMembers = async () => {
    try {
      const r = await api.hub("GET", `/api/projects/${project.id}/members`, undefined, spaceId);
      setMembers(r.members ?? []);
    } catch (e) {
      toastError(e, "读取项目成员失败");
    }
  };

  useEffect(() => {
    loadMembers();
  }, [project.id]);

  const candidates = useMemo(
    () => contacts.filter((c) => !members.some((m) => m.user_id === c.id)),
    [contacts, members],
  );

  useEffect(() => {
    if (candidates.length > 0 && !candidates.some((c) => c.id === addUserId)) {
      setAddUserId(candidates[0].id);
    }
  }, [candidates, addUserId]);

  const addMember = async () => {
    if (!addUserId || busy) return;
    setBusy(true);
    try {
      await api.hub(
        "POST",
        `/api/projects/${project.id}/members`,
        { user_id: addUserId, project_role: addRole },
        spaceId,
      );
      toast("已添加项目成员", undefined, "success");
      await loadMembers();
    } catch (e) {
      toastError(e, "添加失败");
    } finally {
      setBusy(false);
    }
  };

  const toggleRole = async (m: HubProjectMember) => {
    const nextRole = m.project_role === "maintainer" ? "developer" : "maintainer";
    setBusy(true);
    try {
      await api.hub(
        "POST",
        `/api/projects/${project.id}/members`,
        { user_id: m.user_id, project_role: nextRole },
        spaceId,
      );
      await loadMembers();
    } catch (e) {
      toastError(e, "修改角色失败");
    } finally {
      setBusy(false);
    }
  };

  const removeMember = async (m: HubProjectMember) => {
    setBusy(true);
    try {
      await api.hub("DELETE", `/api/projects/${project.id}/members/${m.user_id}`, undefined, spaceId);
      toast("已移出项目", m.display_name, "info");
      await loadMembers();
    } catch (e) {
      toastError(e, "移除失败");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog title={`项目成员 · ${project.name}`} wide onClose={onClose} actions={<button className="btn" onClick={onClose}>完成</button>}>
      {canManage && candidates.length > 0 && (
        <div className="row-flex" style={{ marginBottom: 12 }}>
          <Select
            label="选择团队成员"
            value={addUserId}
            onChange={setAddUserId}
            options={candidates.map((c) => ({ value: c.id, label: `${c.display_name}（@${c.username}）` }))}
          />
          <Select
            label="项目角色"
            value={addRole}
            onChange={(v) => setAddRole(v as "developer" | "maintainer")}
            options={[
              { value: "developer", label: "成员 (developer)" },
              { value: "maintainer", label: "维护者 (maintainer)" },
            ]}
          />
          <button className="btn primary small" disabled={busy || !addUserId} onClick={addMember}>
            <Icon name="plus" size={13} />加入项目
          </button>
        </div>
      )}

      {members.length === 0 ? (
        <p className="muted small">暂无项目成员。</p>
      ) : (
        <div className="list">
          {members.map((m) => (
            <div key={m.user_id} className="contact">
              <Avatar name={m.display_name} />
              <div className="contact-t">
                <div className="contact-name">
                  <b>{m.display_name}</b>
                  <span className={"pill" + (m.project_role === "maintainer" ? " team-pill-admin" : "")}>
                    {m.project_role === "maintainer" ? "维护者" : "成员"}
                  </span>
                </div>
                <span className="muted small">@{m.username}</span>
              </div>
              <div className="spacer" />
              {canManage && (
                <div className="contact-acts">
                  <button className="link small" disabled={busy} onClick={() => toggleRole(m)}>
                    {m.project_role === "maintainer" ? "改为成员" : "设为维护者"}
                  </button>
                  <button className="link small danger" disabled={busy} onClick={() => removeMember(m)}>
                    移出
                  </button>
                </div>
              )}
            </div>
          ))}
        </div>
      )}
    </Dialog>
  );
}

function ProjectFeishuBindingsDialog({
  spaceId,
  project,
  canManage,
  onClose,
}: {
  spaceId: string;
  project: HubProject;
  canManage: boolean;
  onClose: () => void;
}) {
  const [bindings, setBindings] = useState<HubFeishuBinding[]>([]);
  const [docUrl, setDocUrl] = useState("");
  const [kind, setKind] = useState<FeishuDocKind>("buglist");
  const [title, setTitle] = useState("");
  const [intakeFormUrl, setIntakeFormUrl] = useState("");
  const [writeback, setWriteback] = useState(false);
  const [busy, setBusy] = useState(false);
  const [syncingId, setSyncingId] = useState<string | null>(null);

  const loadBindings = async () => {
    try {
      const r = await api.hub("GET", `/api/projects/${project.id}/feishu-bindings`, undefined, spaceId);
      setBindings(r.bindings ?? []);
    } catch (e) {
      toastError(e, "读取项目飞书源失败");
    }
  };

  useEffect(() => {
    loadBindings();
  }, [project.id]);

  const addBinding = async () => {
    if (!docUrl.trim() || busy) return;
    setBusy(true);
    try {
      await api.hub(
        "POST",
        `/api/projects/${project.id}/feishu-bindings`,
        {
          doc_url: docUrl.trim(),
          kind,
          title: title.trim() || null,
          intake_form_url: intakeFormUrl.trim() || null,
          writeback_enabled: writeback,
          poll_enabled: true,
        },
        spaceId,
      );
      setDocUrl("");
      setTitle("");
      setIntakeFormUrl("");
      toast("已绑定项目飞书源", "点击「立即同步」即可将未指派事项拉入项目待认领池", "success");
      await loadBindings();
    } catch (e) {
      toastError(e, "绑定飞书源失败");
    } finally {
      setBusy(false);
    }
  };

  const syncNow = async (b: HubFeishuBinding) => {
    if (syncingId) return;
    setSyncingId(b.id);
    try {
      const r = await api.hub("POST", `/api/projects/${project.id}/feishu-bindings/${b.id}/sync`, {}, spaceId);
      const s = r.summary ?? {};
      toast(
        `同步完成 · ${b.title}`,
        `拉取 ${s.fetched_items ?? 0} 条：定向 +${s.created_directed ?? 0}，入待认领池 +${s.created_pool ?? 0}，改派 ${s.reassigned ?? 0}，关闭收敛 ${s.closed ?? 0}`,
        "success",
      );
      await loadBindings();
    } catch (e) {
      toastError(e, "同步飞书源失败");
      await loadBindings();
    } finally {
      setSyncingId(null);
    }
  };

  const toggleWriteback = async (b: HubFeishuBinding) => {
    setBusy(true);
    try {
      await api.hub(
        "PUT",
        `/api/projects/${project.id}/feishu-bindings/${b.id}`,
        { writeback_enabled: !b.writeback_enabled },
        spaceId,
      );
      toast(b.writeback_enabled ? "已关闭状态回写" : "已开启认领/完成回写飞书", b.title, "info");
      await loadBindings();
    } catch (e) {
      toastError(e, "更新回写开关失败");
    } finally {
      setBusy(false);
    }
  };

  const removeBinding = async (b: HubFeishuBinding) => {
    const ok = await confirmDialog(`解绑飞书源「${b.title}」`, <p>解绑后不再同步该文档新增事项，已生成的历史胶囊保留。</p>, {
      okText: "解绑",
      danger: true,
    });
    if (!ok) return;
    setBusy(true);
    try {
      await api.hub("DELETE", `/api/projects/${project.id}/feishu-bindings/${b.id}`, undefined, spaceId);
      toast("已解绑飞书源", b.title, "info");
      await loadBindings();
    } catch (e) {
      toastError(e, "解绑失败");
    } finally {
      setBusy(false);
    }
  };

  const intakeGuide = [
    `【${project.name} 非开发提单指引（无需 DevPulse 账号）】`,
    `1. 飞书群内直接发送：@机器人 #${project.slug} 提单 <问题描述>（同时 @某研发 可直接指派，未 @ 则进入项目待认领池）`,
    ...bindings
      .filter((b) => b.intake_form_url)
      .map((b) => `2. 飞书收集表直填（${b.title}）：${b.intake_form_url}`),
  ].join("\n");

  return (
    <Dialog
      title={`项目飞书源与提单流 · ${project.name}`}
      wide
      onClose={onClose}
      actions={
        <>
          <button
            className="btn small"
            onClick={() => copyText(intakeGuide, "已复制非开发提单指引", "可直接发给产品 / 测试 / 运营群")}
          >
            <Icon name="copy" size={13} />复制非开发提单指引
          </button>
          <div className="spacer" />
          <button className="btn" onClick={onClose}>完成</button>
        </>
      }
    >
      <div className="banner info" style={{ marginBottom: 12 }}>
        <Icon name="file" />
        <span className="banner-t">
          飞书多维表/文档是业务指派唯一真相源：已填负责人直发 <b>#H 胶囊</b>，未填或未绑定负责人自动进入项目 <b>待认领池</b>；非开发同事无需 DevPulse 账号，在群里发 <code>@机器人 #{project.slug} 提单 &lt;描述&gt;</code> 即可先写飞书多维表再同步入池。
        </span>
      </div>

      {canManage && (
        <div className="card" style={{ padding: 12, marginBottom: 12 }}>
          <div className="team-form-grid">
            <label className="field">
              <span>飞书文档 / 多维表链接</span>
              <input
                className="input"
                value={docUrl}
                onChange={(e) => setDocUrl(e.target.value)}
                placeholder="https://xxx.feishu.cn/base/... 或 /docx/... 或 /wiki/..."
              />
            </label>
            <label className="field">
              <span>类型</span>
              <Select
                block
                label="类型"
                value={kind}
                onChange={(v) => setKind(v as FeishuDocKind)}
                options={[
                  { value: "buglist", label: "缺陷单 (buglist)" },
                  { value: "requirement", label: "需求池 (requirement)" },
                  { value: "doc", label: "云文档评论 (doc)" },
                ]}
              />
            </label>
          </div>
          <div className="team-form-grid" style={{ marginTop: 8 }}>
            <label className="field">
              <span>自定义名称（选填）</span>
              <input className="input" value={title} onChange={(e) => setTitle(e.target.value)} placeholder="如：支付网关缺陷单" />
            </label>
            <label className="field">
              <span>飞书收集表链接（选填，只读权限降级指引）</span>
              <input
                className="input"
                value={intakeFormUrl}
                onChange={(e) => setIntakeFormUrl(e.target.value)}
                placeholder="https://xxx.feishu.cn/share/base/form/..."
              />
            </label>
          </div>
          <div className="row-flex" style={{ marginTop: 10 }}>
            <label className="small">
              <input type="checkbox" checked={writeback} onChange={(e) => setWriteback(e.target.checked)} />{" "}
              开启认领/完成状态回写飞书多维表（需应用具备多维表写权限）
            </label>
            <div className="spacer" />
            <button className="btn primary small" disabled={busy || !docUrl.trim()} onClick={addBinding}>
              <Icon name="plus" size={13} />绑定飞书源
            </button>
          </div>
        </div>
      )}

      {bindings.length === 0 ? (
        <p className="muted small">该项目尚未绑定飞书多维表或云文档。</p>
      ) : (
        <div className="list">
          {bindings.map((b) => (
            <div key={b.id} className="team-proj-item">
              <div className="team-proj-main">
                <div className="team-proj-head">
                  <Icon name="file" size={14} />
                  <b>{b.title}</b>
                  <span className="pill">{b.doc_type}</span>
                  <span className="pill">{b.kind}</span>
                  {b.writeback_enabled && <span className="pill team-st-ok">已开回写</span>}
                </div>
                <div className="team-proj-meta muted small">
                  <span>{b.last_synced_at ? `上次同步：${timeAgo(b.last_synced_at)}` : "尚未同步"}</span>
                  {b.last_error && <span className="err">{b.last_error}</span>}
                </div>
              </div>
              <div className="team-proj-acts">
                <button className="link small" onClick={() => openUrl(b.doc_url).catch(toastError)}>原文</button>
                {b.intake_form_url && (
                  <button className="link small" onClick={() => openUrl(b.intake_form_url!).catch(toastError)}>收集表</button>
                )}
                <button className="btn small" disabled={syncingId === b.id} onClick={() => syncNow(b)}>
                  <Icon name="refresh" size={12} />{syncingId === b.id ? "同步中…" : "立即同步"}
                </button>
                {canManage && (
                  <>
                    <button className="btn small" disabled={busy} onClick={() => toggleWriteback(b)}>
                      {b.writeback_enabled ? "关回写" : "开回写"}
                    </button>
                    <button className="link small danger" disabled={busy} onClick={() => removeBinding(b)}>
                      解绑
                    </button>
                  </>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
    </Dialog>
  );
}
