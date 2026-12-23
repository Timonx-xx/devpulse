import { useEffect, useMemo, useState } from "react";
import { api, errText, timeAgo, type HubState } from "../api";
import { actions, toast, toastError } from "../store";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Avatar } from "../components/Status";
import { Toolbar } from "../components/Toolbar";
import { startCapsuleToUser } from "./CapsulesPage";
import { TeamTaskRow } from "./OverviewPage";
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
    "加入方法：打开 DevPulse 左侧「团队」→ 点「加入已有团队」→ 选择「用邀请码加入」，粘贴地址和邀请码即可注册。",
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

export function TeamPage() {
  const [hub, setHub] = useState<HubState | null>(null);
  useEffect(() => {
    api.hubState().then(setHub);
  }, []);
  if (!hub) {
    return (
      <div className="page">
        <Toolbar title="团队" />
        <div className="center muted">加载中…</div>
      </div>
    );
  }
  return hub.connected ? (
    <TeamHome
      hub={hub}
      onLogout={async (expired, completed) => {
        if (!expired) await api.hubLogout().catch((e) => toastError(e));
        else if (completed) toast(completed, "本机项目与对话已保留", "success");
        else toast("团队登录已失效", "请重新登录", "info");
        localStorage.removeItem("dp.hubCursor");
        setHub(await api.hubState());
      }}
    />
  ) : (
    <Connect initialUrl={hub.url} onDone={setHub} />
  );
}

type GuideMode = "solo" | "join" | "deploy";

function Connect({ initialUrl, onDone }: { initialUrl: string | null; onDone: (h: HubState) => void }) {
  const hasSavedUrl = !!(initialUrl && initialUrl.trim() && initialUrl.trim() !== "http://");
  const [guide, setGuide] = useState<GuideMode>("join");
  const [joinTab, setJoinTab] = useState<"login" | "register">(hasSavedUrl ? "login" : "register");
  const [cmdKind, setCmdKind] = useState<"docker" | "binary" | "cargo">("docker");
  const [copiedCmd, setCopiedCmd] = useState(false);

  const [url, setUrl] = useState(initialUrl ?? "http://");
  const [f, setF] = useState({ username: "", password: "", display_name: "", invite_code: "", setup_token: "" });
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
      };
      const state = await api.hubAuth(cleanUrl, authKind, payload);
      localStorage.removeItem("dp.hubCursor");
      onDone(state);
      const okMsg =
        authKind === "setup"
          ? "管理员已创建并连接成功"
          : authKind === "register"
            ? "注册成功，已加入团队"
            : "已连接团队中心";
      toast(okMsg, cleanUrl, "success");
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
      <Toolbar title="团队">
        <div className="spacer" data-tauri-drag-region />
        <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}>
          <Icon name="relay" size={14} />协作胶囊
        </button>
      </Toolbar>
      <div className="page-body team-body">
        <div className="team-wrap">
          <header className="team-hero">
            <h2>团队协作</h2>
            <p className="muted">
              自己一个人用完全不需要连服务器；只有想和同事看彼此进度、传「协作胶囊」接力时，才需要连团队中心。
            </p>
            <div className="team-safe-note">
              <Icon name="shield" size={14} />
              <span>只同步通讯录、任务标题与状态，绝不上传你的代码、对话记录和本机目录。</span>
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
                <b>单人使用（不用连）</b>
                <span className="pill s-done">当前模式</span>
              </div>
              <p>自己写代码直接去派活就行，数据全存在自己电脑里，这里什么都不用配。</p>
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
                <span className="pill">同事已搭好</span>
              </div>
              <p>找管理员要「中心地址」和「邀请码」，填进来就能加入团队、和同事传胶囊。</p>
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
                  <h3>你现在就是单人模式，可以直接开始干活</h3>
                  <p className="muted small">
                    不需要注册账号，也不依赖任何外部服务器。本机已经具备全部研发能力：
                  </p>
                </div>
              </div>
              <ul className="team-solo-list">
                <li>
                  <Icon name="checkCircle" size={15} className="ok" />
                  <span><b>派活与改代码</b>：复用本机已登录的 codex，任务、Diff、分支记录全存本机 SQLite。</span>
                </li>
                <li>
                  <Icon name="checkCircle" size={15} className="ok" />
                  <span><b>本机协作胶囊</b>：哪怕不连团队，也能随时打包当前分支和改动现场，留给自己以后一键恢复。</span>
                </li>
                <li>
                  <Icon name="checkCircle" size={15} className="ok" />
                  <span><b>随时再连团队</b>：以后想拉同事一起用时，随时回来选「加入已有团队」或「自己部署中心」即可，本机数据不会丢。</span>
                </li>
              </ul>
              <div className="team-panel-acts">
                <button className="btn primary" onClick={() => actions.go({ kind: "new" })}>
                  <Icon name="compose" size={14} />去新建任务
                </button>
                <button className="btn" onClick={() => actions.go({ kind: "capsules" })}>
                  <Icon name="relay" size={14} />打开协作胶囊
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
                      ? "第一次加入请先向管理员拿「团队中心地址」和「邀请码」，填完即自动注册并登录。"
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
                    <small className="team-field-hint">管理员在「团队 → 邀请码」里生成，注意是否在有效期内。</small>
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
                      找一台同事都能访问的机器（公司内网电脑、NAS 或云服务器），运行下面命令。程序只有一个文件，数据自动存在指定目录的 SQLite 里，不用装 MySQL。
                    </p>
                  </div>
                  <div className="seg">
                    <button
                      type="button"
                      className={cmdKind === "docker" ? "on" : ""}
                      onClick={() => setCmdKind("docker")}
                    >
                      Docker（推荐）
                    </button>
                    <button
                      type="button"
                      className={cmdKind === "binary" ? "on" : ""}
                      onClick={() => setCmdKind("binary")}
                    >
                      直接运行
                    </button>
                    <button
                      type="button"
                      className={cmdKind === "cargo" ? "on" : ""}
                      onClick={() => setCmdKind("cargo")}
                    >
                      源码运行
                    </button>
                  </div>
                </div>

                <div className="team-cmd">
                  <code>{cmdText}</code>
                  <button type="button" className="btn small" onClick={copyDeployCmd}>
                    <Icon name={copiedCmd ? "check" : "copy"} size={13} />
                    {copiedCmd ? "已复制" : "复制命令"}
                  </button>
                </div>

                <ul className="team-tips">
                  {cmdKind === "docker" ? (
                    <>
                      <li>在仓库根目录运行 <code>docker compose up -d --build</code>，会自动拉起 7878 端口并把 SQLite 数据持久化到 <code>/data</code> 卷，完整教程见 <code>docs/hub-deploy.md</code>。</li>
                      <li>确保服务器防火墙放行 7878 端口（如改端口可在 <code>docker-compose.yml</code> 调整）。</li>
                    </>
                  ) : (
                    <>
                      <li><code>--listen 0.0.0.0:7878</code>：监听 7878 端口，记得在服务器防火墙放行该端口。</li>
                      <li><code>--data ./hub-data</code>：数据保存目录，以后升级或重启保留这个目录就不会丢数据。</li>
                    </>
                  )}
                  <li>启动后把 <code>0.0.0.0</code> 换成服务器的局域网 IP 或域名，就是团队中心地址（例如 <code>http://192.168.1.10:7878</code>）。</li>
                </ul>
              </div>

              <div className="card team-step">
                <div className="team-step-h">
                  <span className="team-step-no">2</span>
                  <div className="team-step-t">
                    <h3>初始化首位管理员账号</h3>
                    <p className="muted small">
                      刚启动的中心里还没有任何账号。把第 1 步得到的地址填进来，建好第一个管理员账号后会自动连上。
                    </p>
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
                  </label>

                  <HttpWarning url={url} />
                  <label className="field">
                    <span>初始化口令（服务器设置后必填）</span>
                    <input className="input" type="password" value={f.setup_token}
                      onChange={(e) => setF({ ...f, setup_token: e.target.value })} />
                  </label>
                  <div className="team-form-grid">
                    <label className="field">
                      <span>管理员用户名</span>
                      <input
                        className="input"
                        value={f.username}
                        onChange={(e) => setF({ ...f, username: e.target.value })}
                        placeholder="2-32 位字母、数字或 . _ -"
                      />
                    </label>
                    <label className="field">
                      <span>你的称呼（选填）</span>
                      <input
                        className="input"
                        value={f.display_name}
                        onChange={(e) => setF({ ...f, display_name: e.target.value })}
                        placeholder="同事看到的名字，例如 李四"
                      />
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
                    <button
                      type="button"
                      className="btn primary"
                      disabled={busy}
                      onClick={() => validateAndSubmit("setup")}
                    >
                      {busy ? "正在初始化…" : "创建管理员并连接"}
                    </button>
                    <div className="spacer" />
                    <span className="muted small">已经初始化过了？</span>
                    <button
                      type="button"
                      className="link small"
                      onClick={() => {
                        setJoinTab("login");
                        setGuide("join");
                      }}
                    >
                      去直接登录
                    </button>
                  </div>
                </div>
              </div>

              <div className="card team-step team-step-last">
                <div className="team-step-h">
                  <span className="team-step-no">3</span>
                  <div className="team-step-t">
                    <h3>生成邀请码发给同事</h3>
                    <p className="muted small">
                      第 2 步连上以后，进入页面顶部的「邀请码」管理区，设置可用次数和有效期就能生成邀请码。点一下「复制邀请文案」发到工作群，同事在「加入已有团队」里粘贴就能注册上线。
                    </p>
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

function TeamHome({ hub, onLogout }: { hub: HubState; onLogout: (expired?: boolean, completed?: string) => void }) {
  const [shareTasks, setShareTasks] = useState(hub.share_tasks);
  const isAdmin = hub.user?.role === "admin";
  const [tab, setTab] = useState<"contacts" | "invites" | "feishu" | "tasks">("contacts");
  const [contacts, setContacts] = useState<HubMember[]>([]);
  const [tasks, setTasks] = useState<any[]>([]);
  const [invites, setInvites] = useState<HubInvite[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);

  // 邀请码生成表单状态
  const [inviteRole, setInviteRole] = useState<"member" | "admin">("member");
  const [maxUsesText, setMaxUsesText] = useState<string>("5");
  const [ttlHours, setTtlHours] = useState<number>(72);
  const [creatingInvite, setCreatingInvite] = useState(false);
  const [freshInvite, setFreshInvite] = useState<HubInvite | null>(null);
  const [inviteFilter, setInviteFilter] = useState<"all" | "active" | "inactive">("all");
  const [revokingCode, setRevokingCode] = useState<string | null>(null);
  const parsedMaxUses = Number.parseInt(maxUsesText.trim(), 10);
  const validMaxUses = Number.isFinite(parsedMaxUses) && parsedMaxUses >= 1 && parsedMaxUses <= 100;

  const load = async (manual = false) => {
    if (manual) setRefreshing(true);
    try {
      const [u, t] = await Promise.all([api.hub("GET", "/api/contacts"), api.hub("GET", "/api/tasks")]);
      setContacts(u.users ?? []);
      setTasks(t.tasks ?? []);
      if (isAdmin) {
        const inv = await api.hub("GET", "/api/invites");
        setInvites(inv.invites ?? []);
      }
      setError(null);
    } catch (e) {
      if (!(await api.hubState()).connected) return onLogout(true);
      setError(errText(e));
    } finally {
      if (manual) setRefreshing(false);
    }
  };

  useEffect(() => {
    load();
    const timer = setInterval(() => load(), 5000);
    return () => clearInterval(timer);
  }, []);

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

  const manage = async (
    u: HubMember,
    label: string,
    desc: string,
    change: { role?: string; disabled?: boolean; revoke?: boolean },
    danger = false,
  ) => {
    const ok = await confirmDialog(
      `${label}（${u.display_name}）`,
      <p>{desc}</p>,
      { okText: label, danger },
    );
    if (!ok) return;
    setBusyId(u.id);
    try {
      await api.hub("POST", `/api/members/${u.id}`, change);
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
        <p className="muted small">
          注销后会删除该账号、立刻让所有设备掉线、清空其同步的团队任务与飞书绑定，并作废对方发出的有效邀请码。此操作不可恢复；历史协作胶囊仍会保留并显示为「已注销成员」。
        </p>
      </>,
      { okText: "确认注销", danger: true },
    );
    if (!ok) return;
    setBusyId(u.id);
    try {
      await api.hub("DELETE", `/api/members/${u.id}`);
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
      const r = await api.hub("POST", "/api/invites", {
        role: inviteRole,
        max_uses: parsedMaxUses,
        ttl_hours: ttlHours,
      });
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
      <p>
        作废后这个邀请码立刻失效，还没用它注册的同事将无法使用；已经加入团队的同事不受影响。
      </p>,
      { okText: "确认作废", danger: true },
    );
    if (!ok) return;
    setRevokingCode(inv.code);
    try {
      await api.hub("DELETE", `/api/invites/${encodeURIComponent(inv.code)}`);
      if (freshInvite?.code === inv.code) setFreshInvite(null);
      toast("邀请码已作废", inv.code, "success");
      await load();
    } catch (e) {
      const msg = errText(e);
      if (msg.includes("404")) {
        toast("团队中心版本较旧", "请重启升级团队中心（devpulse-hub）以支持作废邀请码", "warn");
      } else {
        toastError(e, "作废失败");
      }
    } finally {
      setRevokingCode(null);
    }
  };

  const ttlLabel = TTL_PRESETS.find((x) => x.hours === ttlHours)?.label ?? `${ttlHours} 小时`;

  return (
    <div className="page">
      <Toolbar title="团队">
        <div className="seg">
          <button className={tab === "contacts" ? "on" : ""} onClick={() => setTab("contacts")}>
            通讯录
          </button>
          {isAdmin && (
            <button className={tab === "invites" ? "on" : ""} onClick={() => setTab("invites")}>
              邀请码{inviteView.active > 0 ? ` (${inviteView.active})` : ""}
            </button>
          )}
          {isAdmin && (
            <button className={tab === "feishu" ? "on" : ""} onClick={() => setTab("feishu")}>
              飞书配置
            </button>
          )}
          <button className={tab === "tasks" ? "on" : ""} onClick={() => setTab("tasks")}>
            团队任务
          </button>
        </div>
        <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}>
          <Icon name="relay" size={14} />协作胶囊
        </button>
        <div className="spacer" data-tauri-drag-region />
        <span className="crumb" title={hub.url ?? ""}>
          {hub.user?.display_name}{isAdmin ? "（管理员）" : ""}
          <i />
          {hub.url?.replace(/^https?:\/\//, "")}
        </span>
        <button
          className="btn small"
          onClick={async () => {
            const ok = await confirmDialog(
              "断开团队中心",
              <p>断开后只退出团队中心登录，你电脑上的项目、任务和对话记录都不会受影响。</p>,
              { okText: "断开" },
            );
            if (ok) onLogout();
          }}
        >
          断开
        </button>
        {(["leave", "close"] as const).map((action) => {
          const close = action === "close";
          if (close && !isAdmin) return null;
          const title = close ? "关闭团队" : "退出团队";
          return <button key={action} className="btn small danger" onClick={async () => {
            if (!await confirmDialog(title, <p>{close
              ? "所有成员将无法再登录此中心，邀请码全部失效。历史数据保留，无法通过客户端恢复。"
              : "将注销你的团队账号并清除共享任务、飞书绑定和你发出的有效邀请。历史胶囊保留，重新加入需要邀请码。"}本机项目和对话不受影响。</p>, { danger: true, okText: title })) return;
            try {
              await api.hub("POST", "/api/team/" + action);
              onLogout(true, close ? "团队已关闭" : "已退出团队");
            } catch (e) { toastError(e); }
          }}>{title}</button>;
        })}
      </Toolbar>

      <HttpWarning url={hub.url ?? ""} />
      <label className="small">
        <input type="checkbox" checked={shareTasks} onChange={async (event) => {
          const enabled = event.target.checked;
          try { await api.hubShareTasks(enabled); setShareTasks(enabled); } catch (e) { toastError(e); }
        }} /> 向团队动态同步本机任务标题和状态（关闭后保留已同步记录）
      </label>
      {error && (
        <div className="banner warn">
          <Icon name="alert" />
          <span className="banner-t">{error}</span>
          <button className="btn small" onClick={() => load(true)}>重试</button>
        </div>
      )}

      <div className="page-body team-body">
        <div className="team-wrap">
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
                <button
                  className="btn icon mini ghost"
                  title="刷新通讯录"
                  disabled={refreshing}
                  onClick={() => load(true)}
                >
                  <Icon name="refresh" size={14} />
                </button>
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
                          {u.role === "admin" && <span className="pill team-pill-admin">管理员</span>}
                          {u.disabled && <span className="pill team-pill-danger">已停用</span>}
                          {u.feishu_bound && (
                            <span className="pill" title={u.feishu_name ?? "已绑定飞书"}>飞书</span>
                          )}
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
                                        ? "降级为普通成员后，对方将不能再管理成员和邀请码，其此前发出的未用邀请码也会失效，并需要重新登录。"
                                        : "设为管理员后，对方可以管理成员和邀请码；角色变更后需要重新登录生效。",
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
                                    manage(
                                      u,
                                      "强制下线",
                                      "会清除该成员所有设备上的登录状态，对方需要重新输入密码登录。",
                                      { revoke: true },
                                    )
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
                                  u.disabled
                                    ? "重新启用后，该成员可以再次登录团队中心。"
                                    : "停用后该成员会立刻掉线且无法再登录，对方曾发出的有效邀请码也会一并失效。",
                                  { disabled: !u.disabled },
                                  !u.disabled,
                                )
                              }
                            >
                              {u.disabled ? "启用" : "停用"}
                            </button>
                            <button
                              className="link small danger"
                              disabled={rowBusy}
                              onClick={() => deleteMember(u)}
                            >
                              注销
                            </button>
                          </>
                        )}
                        {!u.disabled && !isSelf && (
                          <button
                            className="btn small"
                            disabled={rowBusy}
                            onClick={() => startCapsuleToUser(u.id)}
                          >
                            <Icon name="relay" size={13} />发胶囊
                          </button>
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>

              <div className="team-foot-note muted small">
                {isAdmin ? (
                  <>
                    有新同事要加入？去「邀请码」生成后，把中心地址（<code>{hub.url}</code>）和邀请码一起发给对方即可。
                    <button className="link small" onClick={() => setTab("invites")}>去管理邀请码</button>
                  </>
                ) : (
                  <>
                    新同事想加入团队？请向管理员索取中心地址（<code>{hub.url}</code>）和邀请码。
                  </>
                )}
              </div>
            </>
          )}

          {tab === "invites" && isAdmin && (
            <>
              <section className="card team-inv-create">
                <div className="team-panel-h">
                  <div>
                    <h3>生成新邀请码</h3>
                    <p className="muted small">
                      把中心地址和邀请码发给同事，对方在「团队 → 加入已有团队」填进去就能注册。
                    </p>
                  </div>
                </div>

                <div className="team-inv-form">
                  <div className="team-inv-row">
                    <span className="team-inv-lbl">加入角色</span>
                    <div className="team-inv-ctrl">
                      <div className="seg">
                        <button
                          type="button"
                          className={inviteRole === "member" ? "on" : ""}
                          onClick={() => setInviteRole("member")}
                        >
                          普通成员
                        </button>
                        <button
                          type="button"
                          className={inviteRole === "admin" ? "on" : ""}
                          onClick={() => setInviteRole("admin")}
                        >
                          管理员
                        </button>
                      </div>
                      <span className="muted small">
                        {inviteRole === "admin" ? "可管理成员与邀请码，请按需授予" : "可看通讯录、收发协作胶囊、同步任务进度"}
                      </span>
                    </div>
                  </div>

                  <div className="team-inv-row">
                    <span className="team-inv-lbl">最多可用次数</span>
                    <div className="team-inv-ctrl">
                      <div className="team-chips">
                        {MAX_USES_PRESETS.map((n) => (
                          <button
                            key={n}
                            type="button"
                            className={"team-chip" + (parsedMaxUses === n ? " on" : "")}
                            onClick={() => setMaxUsesText(String(n))}
                          >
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
                          <button
                            key={p.hours}
                            type="button"
                            className={"team-chip" + (ttlHours === p.hours ? " on" : "")}
                            onClick={() => setTtlHours(p.hours)}
                          >
                            {p.label}
                          </button>
                        ))}
                      </div>
                    </div>
                  </div>
                </div>

                <div className="team-inv-foot">
                  <span className="muted small">
                    将生成「{inviteRole === "admin" ? "管理员" : "普通成员"}」邀请码，最多可用 <b>{validMaxUses ? parsedMaxUses : "—"}</b> 人次，<b>{ttlLabel}</b>内有效。
                  </span>
                  <div className="spacer" />
                  <button
                    type="button"
                    className="btn primary"
                    disabled={creatingInvite}
                    onClick={createInvite}
                  >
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
                      <button
                        type="button"
                        className="btn small"
                        onClick={() => copyText(freshInvite.code, "已复制邀请码", freshInvite.code)}
                      >
                        <Icon name="copy" size={13} />复制邀请码
                      </button>
                      <button
                        type="button"
                        className="btn small primary"
                        onClick={() =>
                          copyText(
                            buildInviteShareText(hub.url, freshInvite),
                            "已复制给同事的邀请文案",
                            "包含中心地址、邀请码和加入步骤，可直接发群里",
                          )
                        }
                      >
                        <Icon name="relay" size={13} />复制给同事的邀请文案
                      </button>
                      <button
                        type="button"
                        className="btn icon mini ghost"
                        title="收起"
                        onClick={() => setFreshInvite(null)}
                      >
                        <Icon name="x" size={13} />
                      </button>
                    </div>
                    <p className="muted small">
                      把中心地址 <code>{hub.url}</code> 和邀请码发给同事即可，点「复制给同事的邀请文案」会一次性打包好说明。
                    </p>
                  </div>
                )}
              </section>

              <div className="team-bar">
                <div className="team-chips">
                  <button
                    type="button"
                    className={"team-chip" + (inviteFilter === "all" ? " on" : "")}
                    onClick={() => setInviteFilter("all")}
                  >
                    全部 <em>{inviteView.items.length}</em>
                  </button>
                  <button
                    type="button"
                    className={"team-chip" + (inviteFilter === "active" ? " on" : "")}
                    onClick={() => setInviteFilter("active")}
                  >
                    有效中 <em>{inviteView.active}</em>
                  </button>
                  <button
                    type="button"
                    className={"team-chip" + (inviteFilter === "inactive" ? " on" : "")}
                    onClick={() => setInviteFilter("inactive")}
                  >
                    已失效 <em>{inviteView.inactive}</em>
                  </button>
                </div>
                <div className="spacer" />
                <button
                  className="btn icon mini ghost"
                  title="刷新邀请码列表"
                  disabled={refreshing}
                  onClick={() => load(true)}
                >
                  <Icon name="refresh" size={14} />
                </button>
              </div>

              {inviteView.visible.length === 0 ? (
                <div className="card team-empty-card muted small">
                  {inviteView.items.length === 0
                    ? "还没有生成过邀请码。点上面的「生成邀请码」，就能邀请同事加入团队。"
                    : "当前筛选下没有邀请码。"}
                </div>
              ) : (
                <div className="list team-inv-list">
                  {inviteView.visible.map(({ inv, status }) => {
                    const active = status === "active";
                    const remaining = Math.max(0, inv.max_uses - inv.used);
                    const statusClass =
                      status === "active"
                        ? "team-st-ok"
                        : status === "revoked"
                          ? "team-st-danger"
                          : status === "expired"
                            ? "team-st-warn"
                            : "team-st-muted";
                    return (
                      <div key={inv.code} className={"team-inv-item" + (active ? "" : " is-inactive")}>
                        <div className="team-inv-main">
                          <div className="team-inv-head">
                            <code className="team-inv-code">{inv.code}</code>
                            <span className={"pill " + statusClass}>{INVITE_STATUS_LABEL[status]}</span>
                            <span className={"pill" + (inv.role === "admin" ? " team-pill-admin" : "")}>
                              {inv.role === "admin" ? "管理员" : "普通成员"}
                            </span>
                          </div>
                          <div className="team-inv-meta muted small">
                            <span>
                              已用 {inv.used}/{inv.max_uses} 次{active ? `（还剩 ${remaining} 次）` : ""}
                            </span>
                            <span>
                              {status === "active"
                                ? `${formatRemaining(inv.expires_at, now)} · ${formatDateTime(inv.expires_at)} 过期`
                                : status === "revoked"
                                  ? inv.revoked_at
                                    ? `已于 ${formatDateTime(inv.revoked_at)} 作废`
                                    : "已手动作废"
                                  : status === "expired"
                                    ? `已于 ${formatDateTime(inv.expires_at)} 过期`
                                    : `名额已用完（原有效至 ${formatDateTime(inv.expires_at)}）`}
                            </span>
                            {inv.created_by_name && <span>创建人：{inv.created_by_name}</span>}
                          </div>
                        </div>

                        <div className="team-inv-acts">
                          {active ? (
                            <>
                              <button
                                type="button"
                                className="link small"
                                onClick={() => copyText(inv.code, "已复制邀请码", inv.code)}
                              >
                                复制码
                              </button>
                              <button
                                type="button"
                                className="link small"
                                onClick={() =>
                                  copyText(
                                    buildInviteShareText(hub.url, inv),
                                    "已复制给同事的邀请文案",
                                    "包含中心地址、邀请码和加入方法",
                                  )
                                }
                              >
                                复制邀请文案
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

          {tab === "feishu" && isAdmin && (
            <div className="team-feishu-wrap">
              <TeamFeishuSection hub={hub} onAuthExpired={() => onLogout(true)} />
            </div>
          )}

          {tab === "tasks" && (
            <>
              <div className="team-bar">
                <span className="muted small">
                  共 {tasks.length} 条团队任务 · 成员连上中心后每 20 秒同步一次（只同步标题和状态，不含代码和对话）
                </span>
                <div className="spacer" />
                <button
                  className="btn icon mini ghost"
                  title="刷新团队任务"
                  disabled={refreshing}
                  onClick={() => load(true)}
                >
                  <Icon name="refresh" size={14} />
                </button>
              </div>

              {tasks.length === 0 ? (
                <div className="empty">
                  <Icon name="team" size={26} className="empty-i" />
                  <span>团队成员还没有同步任务</span>
                  <span className="muted small">成员连上团队中心后，非临时任务的标题与进度会自动出现在这里。</span>
                </div>
              ) : (
                <div className="list">
                  {tasks.map((t) => (
                    <TeamTaskRow key={t.user_id + t.id} t={t} />
                  ))}
                </div>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
