import { useEffect, useMemo, useRef, useState } from "react";
import { memberWorkNotice } from "../memberWork";
import { notifyProjectBindResult } from "../workspaceMode";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  timeAgo,
  type FeishuDocKind,
  type FeishuGroupSemantic,
  type FeishuMissingOptionPolicy,
  type HubFeishuBinding,
  type HubFeishuBindingFieldsResp,
  type HubFeishuGroupDetection,
  type HubFeishuIntakeConfig,
  type HubProbeResult,
  type HubProject,
  type HubProjectEnv,
  type HubProjectEnvsResponse,
  type HubProjectMember,
  type HubSpaceState,
  type HubStreamStatus,
  type TeamActivityItem,
} from "../api";
import { actions, activeTeamOf, localSpaceOf, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { ChangeHubUrlDialog } from "../components/ChangeHubUrlDialog";
import { Dialog } from "../components/Dialog";
import { TeamRestore } from "./TeamRestore";
import { HubMigrationWizard } from "../components/HubMigrationWizard";
import { HumanErrorCard } from "../components/PilotChecklist";
import { Icon } from "../components/Icon";
import { Menu, MenuItem } from "../components/Menu";
import { confirmDialog, promptDialog } from "../components/Modals";
import { RequirementSplitPanel } from "../components/RequirementSplitPanel";
import { Select } from "../components/Select";
import { Loading, Avatar, EmptyState } from "../components/Status";
import { Tag } from "../components/Tag";
import {
  AuditDialog,
  ChangePasswordDialog,
  OwnerTransferBanner,
  ResetPasswordResultDialog,
  TransferDialog,
  type ResetPasswordResult,
} from "../components/TeamOwner";
import { Overflow, Toolbar } from "../components/Toolbar";
import { TeamStoragePanel } from "../components/TeamStoragePanel";
import { humanizePilotError } from "../pilot";
import { startCapsuleToUser } from "./CapsulesPage";
import { TeamBackup } from "./TeamBackup";
import { StoreSection } from "./StoreSection";
import { TeamActivityFeed, type ActivityStatus } from "../components/TeamActivityFeed";
import { PopButton } from "../overview/shared";
import type { ActivityScope } from "../activityFeed";
import { FeishuDocProbeField, type ProbeState } from "../components/FeishuDocProbeField";

export { startCapsuleFromTask } from "./CapsulesPage";

interface HubMember {
  id: string;
  username: string;
  display_name: string;
  role: "admin" | "member" | string;
  /** 旧 Hub 不返回 */
  is_owner?: boolean;
  disabled: boolean;
  last_seen: number | null;
  online: boolean;
  feishu_bound?: boolean;
  feishu_name?: string | null;
  feishu_open_id_tail?: string | null;
  feishu_name_mismatch?: boolean;
  feishu_name_collision_with?: string | null;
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

export function hubInstallCommand(raw: string) {
  const domain = raw.trim().toLowerCase();
  if (domain.length > 253 || !/^([a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(domain)) return "";
  return `curl -fsSL https://raw.githubusercontent.com/Timonx-xx/miaomo/main/scripts/install-hub.sh -o install-hub.sh && bash install-hub.sh ${domain}`;
}

const CMD_DOCKER = "docker compose up -d --build";
const CMD_BINARY = "miaomo-hub --listen 0.0.0.0:7878 --data ./hub-data";
const CMD_CARGO = "cargo miaomo-hub --listen 0.0.0.0:7878 --data ./hub-data";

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
    "邀请你加入 Miaomo 团队中心：",
    `中心地址：${addr}`,
    `邀请码：${inv.code}（${roleName}，最多可用 ${inv.max_uses} 次，有效至 ${formatDateTime(inv.expires_at)}）`,
    "加入方法：打开 Miaomo 左下角空间切换器 → 点「加入或部署团队」→ 选择「用邀请码加入」，粘贴地址和邀请码即可注册。",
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
      return <div className="banner warn">HTTP 会明文传输配对码和令牌，建议使用 HTTPS。</div>;
    }
  } catch { /* 地址尚未填完 */ }
  return null;
}

export function TeamPage({ connectMode = false, storeItem, initialTab }: { connectMode?: boolean; storeItem?: string; initialTab?: "activity" }) {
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
      storeItem={storeItem}
      initialTab={initialTab}
      onLogout={async (expired, completed, removeSpace = false) => {
        if (!expired) {
          await api.hubLogout(activeTeam.space_id, removeSpace).catch((e) => toastError(e));
        } else if (completed) {
          toast(completed, "本机项目与对话已保留", "success");
        } else {
          toast("Hub 授权已失效", "请重新配对", "info");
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

export type SetupTokenFieldMode = "hidden" | "required" | "legacy_optional";

/** 判断输入是否为结构完整、可用于探测的 http(s) Hub 地址。 */
export function isProbableHubUrl(raw: string): boolean {
  const clean = raw.trim().replace(/\/+$/, "");
  if (!(clean.startsWith("http://") || clean.startsWith("https://"))) return false;
  try {
    const parsed = new URL(clean);
    return parsed.hostname.length > 0;
  } catch {
    return false;
  }
}

/**
 * 决定创建团队表单中「初始化口令」字段的展示与校验模式：
 * - 新版 Hub 明确返回 `setup_token_required === true` → 展示必填字段；
 * - 新版 Hub 明确返回 `setup_token_required === false` / 尚未探测 / 已初始化或已关闭 → 完全隐藏不占位；
 * - 旧版 Hub 未返回该标记（`null`/`undefined`）→ 兼容旧行为，展示选填字段并注明。
 */
export function resolveSetupTokenMode(probe: HubProbeResult | null | undefined): SetupTokenFieldMode {
  if (!probe) return "hidden";
  if (probe.initialized || probe.closed) return "hidden";
  if (probe.setup_token_required === true) return "required";
  if (probe.setup_token_required === false) return "hidden";
  return "legacy_optional";
}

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
  const [code, setCode] = useState("");
  const [personal, setPersonal] = useState(false);
  const [guide, setGuide] = useState<GuideMode>("join");
  const [joinTab, setJoinTab] = useState<"pair" | "register">("pair");
  const [cmdKind, setCmdKind] = useState<"auto" | "docker" | "binary" | "cargo">("auto");
  const [domain, setDomain] = useState("");
  const [copiedCmd, setCopiedCmd] = useState(false);

  const [url, setUrl] = useState(initialUrl ?? "http://");
  const [f, setF] = useState({ username: reconnectSpace?.user?.username ?? "", display_name: "", invite_code: "", setup_token: "", team_name: "" });
  const [busy, setBusy] = useState(false);
  const [connectErr, setConnectErr] = useState<string | null>(null);
  const [probing, setProbing] = useState(false);
  const [probe, setProbe] = useState<HubProbeResult | null>(null);
  const [setupProbeState, setSetupProbeState] = useState<{ url: string; result: HubProbeResult } | null>(null);
  const [setupProbing, setSetupProbing] = useState(false);
  const [setupTokenErr, setSetupTokenErr] = useState<string | null>(null);
  const setupProbeSeq = useRef(0);
  const setupTokenInputRef = useRef<HTMLInputElement | null>(null);

  const cleanUrlNow = url.trim().replace(/\/+$/, "");
  const activeSetupProbe = setupProbeState && setupProbeState.url === cleanUrlNow ? setupProbeState.result : null;
  const setupTokenMode = resolveSetupTokenMode(activeSetupProbe);

  const probeSetupUrl = async (targetUrl: string, silent = false): Promise<HubProbeResult | null> => {
    const clean = targetUrl.trim().replace(/\/+$/, "");
    if (!isProbableHubUrl(clean)) {
      setSetupProbeState(null);
      setSetupTokenErr(null);
      if (!silent) toast("地址格式不对", "请填写完整的 http:// 或 https:// 团队中心地址", "warn");
      return null;
    }
    const seq = ++setupProbeSeq.current;
    setSetupProbing(true);
    if (!silent) setConnectErr(null);
    try {
      const res = await api.hubProbe(clean, null);
      if (setupProbeSeq.current !== seq) return null;
      setSetupProbeState({ url: clean, result: res });
      if (res.setup_token_required === false) {
        setSetupTokenErr(null);
        setF((cur) => (cur.setup_token ? { ...cur, setup_token: "" } : cur));
      }
      if (!silent) {
        if (res.closed) {
          toast("该团队中心已关闭", clean, "warn");
        } else if (res.initialized) {
          toast("该团队中心已初始化", "如需加入请切回「连接已有 Hub」", "info");
        } else if (res.setup_token_required === true) {
          toast("已检测到初始化口令保护", "请填写服务器配置的初始化口令", "info");
        } else if (res.setup_token_required === false) {
          toast("中心已就绪", "服务器未设置初始化口令，可直接创建首位管理员", "success");
        } else {
          toast("中心已就绪（旧版 Hub）", "未声明初始化口令状态，若服务器已配置可按需填写", "info");
        }
      }
      return res;
    } catch (e) {
      if (setupProbeSeq.current !== seq) return null;
      setSetupProbeState(null);
      if (!silent) {
        const raw = errText(e);
        setConnectErr(raw);
      }
      return null;
    } finally {
      if (setupProbeSeq.current === seq) {
        setSetupProbing(false);
      }
    }
  };

  useEffect(() => {
    if (guide !== "deploy") return;
    if (!isProbableHubUrl(cleanUrlNow)) {
      setupProbeSeq.current += 1;
      setSetupProbeState(null);
      setSetupProbing(false);
      setSetupTokenErr(null);
      return;
    }
    if (setupProbeState?.url === cleanUrlNow) return;
    const timer = setTimeout(() => {
      void probeSetupUrl(cleanUrlNow, true);
    }, 280);
    return () => clearTimeout(timer);
  }, [guide, cleanUrlNow, setupProbeState?.url]);

  const probeReconnectUrl = async () => {
    const cleanUrl = url.trim().replace(/\/+$/, "");
    if (!cleanUrl || !(cleanUrl.startsWith("http://") || cleanUrl.startsWith("https://"))) {
      toast("地址格式不对", "请以 http:// 或 https:// 开头", "warn");
      return;
    }
    setProbing(true);
    setConnectErr(null);
    try {
      const res = await api.hubProbe(cleanUrl, reconnectSpace?.team_id ?? null);
      setProbe(res);
      if (res.team_id_status === "mismatch") {
        setConnectErr(`目标中心 team_id（${res.team_id}）与当前团队（${reconnectSpace?.team_id}）不一致，已拦截防连错团队`);
      } else if (res.migrated_to && res.migration_status === "migrated") {
        toast("检测到该旧中心已迁至新地址", `已自动填入新地址：${res.migrated_to}`, "info");
        setUrl(res.migrated_to);
      } else {
        toast("连接测试通过", `${res.team_name ?? cleanUrl}（${res.latency_ms} ms）`, "success");
      }
    } catch (e) {
      setProbe(null);
      setConnectErr(errText(e));
    } finally {
      setProbing(false);
    }
  };

  const validateAndSubmit = async (authKind: "pair" | "register" | "setup") => {
    setConnectErr(null);
    setSetupTokenErr(null);
    const cleanUrl = url.trim().replace(/\/+$/, "");
    if (!cleanUrl || cleanUrl === "http://" || cleanUrl === "https://") {
      toast("请填写团队中心地址", "例如 http://192.168.1.10:7878 或公司内网域名", "warn");
      return;
    }
    if (!isProbableHubUrl(cleanUrl)) {
      toast("地址格式不对", "请以 http:// 或 https:// 开头并包含有效主机名", "warn");
      return;
    }
    const username = f.username.trim();
    if (authKind !== "pair" && username.length < 2) {
      toast("请填写用户名", "用户名需 2-32 位字母、数字或 . _ -", "warn");
      return;
    }
    if (authKind === "register" && !f.invite_code.trim()) {
      toast("请填写邀请码", "向团队管理员索取邀请码后再提交", "warn");
      return;
    }
    if (authKind === "setup" && setupTokenMode === "required" && !f.setup_token.trim()) {
      const msg = "服务器已设置初始化口令，请填写初始化口令后再试";
      setSetupTokenErr("请填写初始化口令");
      setConnectErr(msg);
      toast("请填写初始化口令", "该团队中心已开启初始化口令保护，请向服务器管理员获取后填写", "warn");
      setTimeout(() => setupTokenInputRef.current?.focus(), 0);
      return;
    }

    setBusy(true);
    try {
      if (authKind === "pair") {
        const cleanCode = code.trim().replaceAll("-", "");
        if (!/^[a-f0-9]{16}$/i.test(cleanCode)) {
          setConnectErr("请填写完整的 16 位设备配对码");
          return;
        }
        const target = await api.hubProbe(cleanUrl, reconnectSpace?.team_id ?? null);
        if (!target.features.includes("pairing_v1")) throw new Error("请先升级 Hub 以使用设备配对");
        if (reconnectSpace?.team_id && target.team_id !== reconnectSpace.team_id) {
          throw new Error("Hub 标识不一致，请从空间切换器添加新的 Hub");
        }
        const space = await api.hubAuth(cleanUrl, "pair", { code: cleanCode });
        setCode("");
        await onDone(space);
        toast("设备已配对", space.name, "success");
        return;
      }
      let effectiveSetupMode: SetupTokenFieldMode = setupTokenMode;
      if (authKind === "setup") {
        let latestProbe = setupProbeState?.url === cleanUrl ? setupProbeState.result : null;
        if (!latestProbe) {
          const seq = ++setupProbeSeq.current;
          latestProbe = await api.hubProbe(cleanUrl, null);
          if (setupProbeSeq.current === seq) {
            setSetupProbeState({ url: cleanUrl, result: latestProbe });
          }
        }
        if (!latestProbe.features.includes("pairing_v1")) throw new Error("请升级 Hub 后再免密初始化");
        if (latestProbe.closed) {
          const msg = "该团队中心已关闭，无法创建团队";
          setConnectErr(msg);
          toast("初始化失败", humanizePilotError(msg, "team").title, "error");
          return;
        }
        if (latestProbe.initialized) {
          const msg = "团队中心已初始化，请登录或使用邀请码加入";
          setConnectErr(msg);
          toast("该中心已初始化", humanizePilotError(msg, "team").title, "warn");
          return;
        }
        effectiveSetupMode = resolveSetupTokenMode(latestProbe);
        if (effectiveSetupMode === "required" && !f.setup_token.trim()) {
          const msg = "服务器已设置初始化口令，请填写初始化口令后再试";
          setSetupTokenErr("请填写初始化口令");
          setConnectErr(msg);
          toast("请填写初始化口令", "该团队中心已开启初始化口令保护，请向服务器管理员获取后填写", "warn");
          setTimeout(() => setupTokenInputRef.current?.focus(), 0);
          return;
        }
      }

      const payload = {
        username,
        display_name: f.display_name.trim(),
        ...(authKind === "register" ? { invite_code: f.invite_code.trim() } : {
          personal,
          setup_token: effectiveSetupMode !== "hidden" ? f.setup_token : undefined,
          team_name: f.team_name.trim() || (personal ? "个人 Hub" : ""),
        }),
      };
      const space = await api.hubAuth(cleanUrl, authKind, payload);
      await onDone(space);
      const okMsg =
        authKind === "setup"
          ? "管理员已创建并连接成功"
          : "注册成功，已加入团队";
      toast(okMsg, `${space.name}（${cleanUrl}）`, "success");
    } catch (e) {
      const raw = errText(e);
      setConnectErr(raw);
      if (authKind === "setup" && /初始化口令|setup_token/i.test(raw)) {
        setSetupTokenErr(/请填写|必填|缺少|不能为空/.test(raw) ? "请填写初始化口令" : "初始化口令不正确，请核对后重试");
        setTimeout(() => setupTokenInputRef.current?.focus(), 0);
      }
      const hint = humanizePilotError(raw, "team");
      toast(authKind === "setup" ? "初始化失败" : authKind === "register" ? "加入失败" : "配对失败", hint.title, "error");
    } finally {
      setBusy(false);
    }
  };

  const cmdText = cmdKind === "auto" ? hubInstallCommand(domain) : cmdKind === "docker" ? CMD_DOCKER : cmdKind === "binary" ? CMD_BINARY : CMD_CARGO;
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
                <p>仅移除本机入口，保留团队数据和本机对话。</p>,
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
        <div className="team-wrap join">
          <header className="team-hero">
            <h2>{reconnectSpace ? `重新连接「${reconnectSpace.name}」` : "连接个人或团队 Hub"}</h2>
            <p className="muted">
              可加入多个团队，也可连接个人 Hub。各 Hub 相互独立，单机使用无需连接。
            </p>
            <div className="team-safe-note">
              <Icon name="shield" size={14} />
              <span>仅同步授权范围内的协作资料，个人任务、代码、对话和本机路径不会上传。</span>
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
              <p>在本机运行任务，数据仅保存在本机。</p>
            </button>

            <button
              type="button"
              className={"team-mode" + (guide === "join" ? " on" : "")}
              aria-pressed={guide === "join"}
              onClick={() => setGuide("join")}
            >
              <div className="team-mode-top">
                <span className="team-mode-ic"><Icon name="team" size={16} /></span>
                <b>连接已有 Hub</b>
                <span className="pill">无需本地仓库</span>
              </div>
              <p>用配对码添加自己的设备，新成员凭邀请码加入团队。</p>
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
              <p>一键部署自托管 Hub。Miaomo 不提供官方 Hub。</p>
            </button>
          </section>

          {guide === "solo" && (
            <section className="card team-panel">
              <div className="team-panel-h">
                <div>
                  <h3>个人空间与团队空间彼此独立</h3>
                  <p className="muted small">
                    无需注册，个人项目和任务不会同步到团队。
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
                  <h3>连接已有 Hub</h3>
                  <p className="muted small">
                    {joinTab === "pair"
                      ? "在已连接设备的「设备授权」生成配对码，或在服务器运行 devpulse-hub pair 用户名。"
                      : "请向管理员索取团队地址和邀请码。"}
                  </p>
                </div>
                <div className="seg">
                  <button type="button" className={joinTab === "pair" ? "on" : ""}
                    onClick={() => { setConnectErr(null); setJoinTab("pair"); }}>设备配对</button>
                  <button
                    type="button"
                    className={joinTab === "register" ? "on" : ""}
                    onClick={() => { setConnectErr(null); setJoinTab("register"); }}
                  >
                    用邀请码加入
                  </button>
                </div>
              </div>

              <div className="team-form">
                <label className="field">
                  <span>团队中心地址</span>
                  <div className="mig-inline">
                    <input
                      className="input"
                      value={url}
                      onChange={(e) => {
                        setUrl(e.target.value);
                        setProbe(null);
                      }}
                      placeholder="例如 http://192.168.1.10:7878"
                    />
                    {reconnectSpace && (
                      <button
                        type="button"
                        className="btn small"
                        disabled={probing || busy}
                        onClick={probeReconnectUrl}
                      >
                        {probing ? "探测中…" : "测试连接并校验团队"}
                      </button>
                    )}
                  </div>
                  <small className="team-field-hint">
                    {reconnectSpace
                      ? "若团队已迁至新服务器，可直接改为新地址并点击「测试连接并校验团队」，系统会校验 team_id 一致性并保留本机目录绑定。"
                      : "请输入以 http:// 或 https:// 开头的团队地址。"}
                  </small>
                </label>
                {reconnectSpace && probe && (
                  <div className={"mig-probe-card " + (probe.team_id_status === "mismatch" ? "is-danger" : "is-ok")}>
                    <div className="mig-probe-head">
                      <b>
                        {probe.team_id_status === "mismatch"
                          ? "团队标识不一致（禁止连错团队）"
                          : probe.team_id_status === "match"
                            ? "team_id 一致，可安全登录切换"
                            : "连接正常"}
                      </b>
                      <span className="muted small">{probe.latency_ms} ms · {probe.team_name ?? ""}</span>
                    </div>
                  </div>
                )}

                {reconnectSpace && <TeamRestore spaceId={reconnectSpace.space_id} onDone={() => onDone(reconnectSpace)} />}

                <HttpWarning url={url} />
                {joinTab === "pair" ? (
                  <label className="field">
                    <span>设备配对码</span>
                    <input className="input team-mono-input" autoComplete="off" spellCheck={false}
                      value={code} placeholder="xxxx-xxxx-xxxx-xxxx" onChange={e => setCode(e.target.value)}
                      onKeyDown={e => e.key === "Enter" && !busy && validateAndSubmit("pair")} />
                  </label>
                ) : (<>
                  <label className="field">
                    <span>邀请码</span>
                    <input
                      className="input team-mono-input"
                      value={f.invite_code}
                      onChange={(e) => setF({ ...f, invite_code: e.target.value })}
                      placeholder="粘贴管理员提供的邀请码"
                    />
                  </label>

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
                    <label className="field">
                      <span>你的称呼（选填）</span>
                      <input
                        className="input"
                        value={f.display_name}
                        onChange={(e) => setF({ ...f, display_name: e.target.value })}
                        placeholder="同事看到的名字，例如 张三"
                      />
                    </label>
                </div>
                </>)}

                {connectErr && (
                  <HumanErrorCard
                    hint={humanizePilotError(connectErr, "team")}
                    stage="team"
                    compact
                    onDismiss={() => setConnectErr(null)}
                  />
                )}

                <div className="team-panel-acts">
                  <button
                    type="button"
                    className="btn primary"
                    disabled={busy}
                    onClick={() => validateAndSubmit(joinTab)}
                  >
                    {busy ? "正在连接…" : joinTab === "pair" ? "配对并连接" : "注册并加入团队"}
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
                      {cmdKind === "auto" ? "准备 Linux 服务器和 Docker Compose v2，域名解析到服务器，开放 80 和 443。自动配置 HTTPS。" : "手动部署请自行配置 HTTPS 和首次创建保护。"}
                    </p>
                  </div>
                  <div className="seg">
                    <button type="button" className={cmdKind === "auto" ? "on" : ""} onClick={() => setCmdKind("auto")}>一键部署</button>
                    <button type="button" className={cmdKind === "docker" ? "on" : ""} onClick={() => setCmdKind("docker")}>源码 Docker</button>
                    <button type="button" className={cmdKind === "binary" ? "on" : ""} onClick={() => setCmdKind("binary")}>直接运行</button>
                    <button type="button" className={cmdKind === "cargo" ? "on" : ""} onClick={() => setCmdKind("cargo")}>源码运行</button>
                  </div>
                </div>
                {cmdKind === "auto" && (
                  <label className="field">
                    <span>Hub 域名</span>
                    <input className="input" placeholder="hub.example.com" value={domain}
                      onChange={(e) => {
                        const next = e.target.value.trim().toLowerCase();
                        setDomain(next);
                        setCopiedCmd(false);
                        setUrl(hubInstallCommand(next) ? `https://${next}` : "");
                        setF((cur) => ({ ...cur, setup_token: "" }));
                        setSetupTokenErr(null);
                      }} />
                  </label>
                )}
                <div className="team-cmd">
                  <code>{cmdText || "请输入完整域名，不带协议、端口或路径"}</code>
                  <button type="button" className="btn small" disabled={!cmdText} onClick={copyDeployCmd}>
                    <Icon name={copiedCmd ? "check" : "copy"} size={13} />
                    {copiedCmd ? "已复制" : "复制命令"}
                  </button>
                </div>
              </div>

              <div className="card team-step">
                <div className="team-step-h">
                  <span className="team-step-no">2</span>
                  <div className="team-step-t">
                    <h3>创建个人或团队 Hub</h3>
                    <p className="muted small">在服务器执行命令后，点击「检查状态」，按提示填写终端显示的口令。</p>
                  </div>
                </div>
                <div className="team-form">
                  <div className="team-form-grid">
                    <label className="field">
                      <span>团队中心地址</span>
                      <div className="mig-inline">
                        <input
                          className="input"
                          value={url}
                          onChange={(e) => {
                            setUrl(e.target.value);
                            setSetupTokenErr(null);
                          }}
                          placeholder="例如 http://192.168.1.10:7878"
                        />
                        <button
                          type="button"
                          className="btn small"
                          disabled={setupProbing || busy || !isProbableHubUrl(cleanUrlNow)}
                          onClick={() => void probeSetupUrl(cleanUrlNow, false)}
                        >
                          {setupProbing ? "检测中…" : "检查状态"}
                        </button>
                      </div>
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
                  <label className="check"><input type="checkbox" checked={personal} onChange={e => setPersonal(e.target.checked)} /> 个人 Hub（仅本人设备，禁止邀请成员）</label>
                  <HttpWarning url={url} />
                  {activeSetupProbe?.initialized && (
                    <div className="banner warn">
                      <Icon name="alert" />
                      <span className="banner-t">此 Hub 已初始化，请使用设备配对码或团队邀请码连接。</span>
                      <button type="button" className="btn small" onClick={() => setGuide("join")}>切到连接已有 Hub</button>
                    </div>
                  )}
                  {activeSetupProbe?.closed && (
                    <div className="banner warn">
                      <Icon name="alert" />
                      <span className="banner-t">这台团队中心已关闭，无法继续创建团队。</span>
                    </div>
                  )}
                  {setupTokenMode === "required" && (
                    <label className="field">
                      <span>
                        初始化口令<em className="team-req" aria-hidden="true">*</em>
                        <span className="muted small">（服务器已开启口令保护，必填）</span>
                      </span>
                      <input
                        ref={setupTokenInputRef}
                        className={"input" + (setupTokenErr ? " is-error" : "")}
                        aria-label="初始化口令"
                        aria-required="true"
                        aria-invalid={!!setupTokenErr}
                        required
                        type="password"
                        autoComplete="off"
                        value={f.setup_token}
                        onChange={(e) => {
                          setF({ ...f, setup_token: e.target.value });
                          if (setupTokenErr) {
                            setSetupTokenErr(null);
                            setConnectErr(null);
                          }
                        }}
                        placeholder="请输入服务器配置的初始化口令"
                      />
                      {setupTokenErr ? (
                        <small className="team-field-err" role="alert">{setupTokenErr}</small>
                      ) : (
                        <small className="team-field-hint">
                          请向部署此服务器的运维/管理员获取 <code>MIAOMO_HUB_SETUP_TOKEN</code>（兼容旧 <code>DEVPULSE_HUB_SETUP_TOKEN</code>）；它与团队备份恢复口令不同。
                        </small>
                      )}
                    </label>
                  )}
                  {setupTokenMode === "legacy_optional" && (
                    <label className="field">
                      <span>初始化口令（旧版中心兼容 · 选填）</span>
                      <input
                        ref={setupTokenInputRef}
                        className={"input" + (setupTokenErr ? " is-error" : "")}
                        aria-label="初始化口令"
                        aria-invalid={!!setupTokenErr}
                        type="password"
                        autoComplete="off"
                        value={f.setup_token}
                        onChange={(e) => {
                          setF({ ...f, setup_token: e.target.value });
                          if (setupTokenErr) {
                            setSetupTokenErr(null);
                            setConnectErr(null);
                          }
                        }}
                        placeholder="若服务器设置了初始化口令请填写，未设置可留空"
                      />
                      {setupTokenErr ? (
                        <small className="team-field-err" role="alert">{setupTokenErr}</small>
                      ) : (
                        <small className="team-field-hint">
                          当前团队中心为旧版，未声明是否设置了初始化口令，已按旧版兼容方式保留选填框；未设置时留空即可，建议同步升级 Hub。
                        </small>
                      )}
                    </label>
                  )}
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
                  <p className="muted small">无需设置登录密码。请记住用户名，所有设备都断开时可在服务器生成配对码。</p>
                  {connectErr && (
                  <HumanErrorCard
                    hint={humanizePilotError(connectErr, "team")}
                    stage="team"
                    compact
                    onDismiss={() => setConnectErr(null)}
                  />
                )}

                <div className="team-panel-acts">
                    <button type="button" className="btn primary" disabled={busy} onClick={() => validateAndSubmit("setup")}>
                      {busy ? "正在初始化…" : personal ? "创建个人 Hub 并连接" : "创建团队并连接"}
                    </button>
                  </div>
                </div>
              </div>
              <div className="card team-step">
                <div className="team-step-h">
                  <span className="team-step-no">3</span>
                  <div className="team-step-t">
                    <h3>连接其他设备与同步唤醒配置</h3>
                    <p className="muted small">其他电脑选择「连接已有 Hub」，用同一地址和设备配对码连接。在「设置 → Bot」为同一个 Hub v2 Bot 逐台授权，打开「唤醒配置」填写 Hub 能访问的 Webhook，保存后发送测试唤醒。所有设备共用，直连 Bot 仅本机生效。</p>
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

type TeamTab = "devices" | "projects" | "contacts" | "store" | "backup" | "invites" | "activity";

const STREAM_CONNECTING = { dot: "dot-off", label: "连接中", hint: "正在建立实时推送连接…" };
const STREAM_VIEW: Record<string, typeof STREAM_CONNECTING | undefined> = {
  sse: { dot: "dot-ok", label: "实时同步", hint: "已连接，自动同步团队动态" },
  polling: { dot: "dot-w", label: "定期同步", hint: "实时连接中断，已改为定期同步" },
};

/** 团队顶栏右上角溢出菜单：低频与危险操作统一收在这里，危险项均二次确认。 */
function TeamMenu({
  who,
  host,
  isAdmin,
  canClose,
  onAudit,
  onRename,
  onChangeUrl,
  onMigrate,
  onDisconnect,
  onLeave,
  onClose,
}: {
  who: string;
  host: string;
  isAdmin: boolean;
  canClose: boolean;
  onAudit?: () => void;
  onRename: () => void;
  onChangeUrl: () => void;
  onMigrate?: () => void;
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
      <button ref={btn} className="btn" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(true)}>
        团队菜单<Icon name="chevronDown" size={12} />
      </button>
      {open && (
        <Menu anchor={{ el: btn.current!, align: "right", minWidth: 216 }} onClose={() => setOpen(false)}>
          <div className="team-menu-h"><b>{who}</b><small>{host}</small></div>
          <hr />
          {isAdmin && <MenuItem icon="pencil" onClick={act(onRename)}>重命名团队…</MenuItem>}
          <MenuItem icon="link" onClick={act(onChangeUrl)}>更换中心地址…</MenuItem>
          {onMigrate && <MenuItem icon="relay" onClick={act(onMigrate)}>迁移到新服务器…</MenuItem>}
          {onAudit && <MenuItem icon="list" onClick={act(onAudit)}>审计日志…</MenuItem>}
          <MenuItem icon="plus" onClick={act(() => actions.enterNewTeamConnect())}>连接其他团队…</MenuItem>
          <hr />
          <MenuItem icon="link" danger onClick={act(onDisconnect)}>断开连接…</MenuItem>
          <MenuItem icon="external" danger onClick={act(onLeave)}>退出团队…</MenuItem>
          {canClose && <MenuItem icon="stop" danger onClick={act(onClose)}>关闭团队…</MenuItem>}
        </Menu>
      )}
    </>
  );
}

function TeamHome({
  team,
  storeItem,
  initialTab,
  onLogout,
}: {
  team: HubSpaceState;
  storeItem?: string;
  initialTab?: "activity";
  onLogout: (expired?: boolean, completed?: string, removeSpace?: boolean) => void;
}) {
  const spaceId = team.space_id;
  const spaceProjects = useStore(scopedProjectsOf);
  const isAdmin = team.user?.role === "admin";
  const [tab, setTab] = useState<TeamTab>(storeItem ? "store" : initialTab ?? "projects");
  const [hubProjects, setHubProjects] = useState<HubProject[]>([]);
  const [contacts, setContacts] = useState<HubMember[]>([]);
  const myRole = contacts.find((c) => c.id === team.user?.id);
  // 旧 Hub 没有超级管理员，沿用管理员全权
  const legacyRoles = contacts.length > 0 && contacts.every((c) => c.is_owner === undefined);
  const isOwner = !!myRole?.is_owner || (legacyRoles && isAdmin);
  const [transferTo, setTransferTo] = useState<HubMember | null>(null);
  const [resetPwdResult, setResetPwdResult] = useState<ResetPasswordResult | null>(null);
  const [changePwdOpen, setChangePwdOpen] = useState(false);
  const [showAudit, setShowAudit] = useState(false);
  const [switchUrlModal, setSwitchUrlModal] = useState<{ open: boolean; initialUrl?: string }>({ open: false });
  const [showMigrationWizard, setShowMigrationWizard] = useState(false);
  const [migrationBanner, setMigrationBanner] = useState<{ status: string; target: string | null } | null>(null);
  const [activity, setActivity] = useState<TeamActivityItem[]>([]);
  const [activityStatus, setActivityStatus] = useState<ActivityStatus>("loading");
  const activitySeq = useRef(0);
  const [activityMenu, setActivityMenu] = useState<HTMLElement | null>(null);
  const [activityProjectFilter, setActivityProjectFilter] = useState<string>("");
  const [activityScope, setActivityScope] = useState<ActivityScope>("mine");
  const [personalHub, setPersonalHub] = useState(false);
  const [invites, setInvites] = useState<HubInvite[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [streamMode, setStreamMode] = useState<HubStreamStatus["mode"]>("reconnecting");

  // 项目新建、成员、环境分支与飞书源弹窗
  const [showNewProj, setShowNewProj] = useState(false);
  const [membersModalProj, setMembersModalProj] = useState<HubProject | null>(null);
  const [envsModalProj, setEnvsModalProj] = useState<{ hub: HubProject; localId: string | null; hasLocal: boolean } | null>(null);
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

  const load = async (manual = false, nextActivityProject = activityProjectFilter, nextScope = activityScope) => {
    if (manual) setRefreshing(true);
    const seq = ++activitySeq.current;
    try {
      const qs = new URLSearchParams({ limit: "100", scope: nextScope, view: "tree" });
      if (nextActivityProject) qs.set("project_id", nextActivityProject);
      const actUrl = `/api/activity?${qs.toString()}`;
      const projUrl = isAdmin ? "/api/projects?all=true" : "/api/projects";
      const [p, u, a] = await Promise.all([
        api.hub("GET", projUrl, undefined, spaceId),
        api.hub("GET", "/api/contacts", undefined, spaceId),
        api.hub("GET", actUrl, undefined, spaceId).catch(() => null),
      ]);
      setHubProjects(p.projects ?? []);
      setContacts(u.users ?? []);
      // 连续切换范围或项目时只采用最后一次请求；失败保留已有内容并提示重试
      if (seq === activitySeq.current) {
        if (a) setActivity(a.activity ?? []);
        setActivityStatus(a ? "ready" : "error");
      }
      if (isAdmin) {
        const inv = await api.hub("GET", "/api/invites", undefined, spaceId);
        setPersonalHub(inv.personal === true);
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
      if (seq === activitySeq.current) setActivityStatus("error");
    } finally {
      if (manual) setRefreshing(false);
    }
  };

  const checkMigrationBanner = () => {
    api
      .hubProbe(team.url, team.team_id ?? null)
      .then((p) => {
        if (p && typeof p === "object" && "migration_status" in p) {
          if (p.migration_status === "frozen" || p.migration_status === "migrated") {
            setMigrationBanner({ status: p.migration_status, target: p.migrated_to ?? null });
          } else {
            setMigrationBanner(null);
          }
        }
      })
      .catch(() => {});
  };

  useEffect(() => {
    load(false, activityProjectFilter, activityScope);
    checkMigrationBanner();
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
        load(false, activityProjectFilter, activityScope);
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
        ["capsules.updated", "kb.updated", "projects.updated", "contacts.updated", "team.updated"].includes(ev.topic)
      ) {
        scheduleRefresh();
        if (ev.topic === "team.updated") checkMigrationBanner();
      } else if (ev.kind === "event") {
        scheduleRefresh();
      }
    });

    const onFeishuUpdated = () => scheduleRefresh();
    window.addEventListener("dp-hub-feishu-updated", onFeishuUpdated);

    // SSE 正常工作时不再高频轮询；仅保留 60 秒低频兜底防止极端代理丢包
    const fallbackTimer = setInterval(() => load(false, activityProjectFilter, activityScope), 60_000);
    return () => {
      clearTimeout(debounceTimer);
      clearInterval(fallbackTimer);
      window.removeEventListener("dp-hub-feishu-updated", onFeishuUpdated);
      un.then((f) => f());
    };
  }, [spaceId, activityProjectFilter, activityScope]);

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
    const dir = await open({ directory: true, multiple: false, title: `为「${hp.name}」选择本地目录` });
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
      const bound = await api.bindProjectPath(local.id, dir);
      await actions.refreshProjects();
      notifyProjectBindResult(bound, { action: "bind" });
    } catch (e) {
      toastError(e, "绑定目录失败");
    }
  };

  const unbindLocalFolder = async (hp: HubProject) => {
    const local = spaceProjects.find((p) => p.hub_project_id === hp.id);
    if (!local?.local_path) return;
    const ok = await confirmDialog(
      `解绑「${hp.name}」的本地代码目录`,
      <p>解绑后仍可使用团队项目，本地文件和历史任务都会保留。</p>,
      { okText: "解绑本地目录" },
    );
    if (!ok) return;
    try {
      await api.unbindProjectPath(local.id);
      await actions.refreshProjects();
      toast("已解绑", `已解除 ${hp.name} 的本地目录绑定`, "info");
    } catch (e) {
      toastError(e, "解绑目录失败");
    }
  };

  const renameTeam = async () => {
    const next = await promptDialog("重命名团队", team.name);
    if (!next?.trim() || next.trim() === team.name) return;
    if ([...next.trim()].length > 64) return toast("名称过长", "团队名称最多 64 个字符", "warn");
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
          ? "团队项目提交时必须生成变更记录，成员无法关闭"
          : "成员可自行选择是否记录变更",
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
    const impact = change.disabled ? await memberWorkNotice(u.id, spaceId) : "";
    const ok = await confirmDialog(
      `${label}（${u.display_name}）`,
      <><p>{desc}</p>{impact && <p><b>{impact}</b></p>}</>,
      { okText: label, danger },
    );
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

  const resetMemberPassword = async (u: HubMember) => {
    const ok = await confirmDialog(
      `重置密码（${u.display_name}）`,
      <>
        <p>确认为 <b>{u.display_name}</b>（@{u.username}）生成新的一次性临时密码？</p>
        <p className="muted small">重置后会立刻踢下线该成员所有设备并解除登录锁定；临时密码仅展示一次，需私聊发给对方并提醒登录后及时修改。</p>
      </>,
      { okText: "确认重置", danger: true },
    );
    if (!ok) return;
    setBusyId(u.id);
    try {
      const r = await api.hub("POST", `/api/members/${u.id}/reset-password`, {}, spaceId);
      const tempPw = String(r?.temporary_password ?? "");
      if (!tempPw) throw new Error("团队中心未返回临时密码，请确认 Hub 已升级");
      setResetPwdResult({
        username: String(r?.username ?? u.username),
        display_name: String(r?.display_name ?? u.display_name),
        temporary_password: tempPw,
      });
      await load();
    } catch (e) {
      const msg = errText(e);
      if (msg.includes("404")) {
        toast("当前团队中心不支持重置密码", "请先升级 Hub 到最新版本后再试", "warn");
      } else {
        toastError(e, "重置密码失败");
      }
    } finally {
      setBusyId(null);
    }
  };

  const unbindMemberFeishu = async (u: HubMember) => {
    const label = u.feishu_name
      ? `「${u.feishu_name}」${u.feishu_open_id_tail ? `（尾号 …${u.feishu_open_id_tail}）` : ""}`
      : u.feishu_open_id_tail
        ? `尾号 …${u.feishu_open_id_tail}`
        : "当前飞书账号";
    const ok = await confirmDialog(
      `解除「${u.display_name}」的飞书绑定`,
      <p>
        确认解除成员 <b>{u.display_name}</b>（@{u.username}）当前绑定的飞书账号 {label}？
        解绑后对方可在「团队 → 飞书」用绑定口令重新绑定本人的飞书账号。
      </p>,
      { okText: "确认解绑", danger: true },
    );
    if (!ok) return;
    setBusyId(u.id);
    try {
      await api.hub("DELETE", `/api/members/${u.id}/feishu-binding`, undefined, spaceId);
      toast("已解除成员飞书绑定", `${u.display_name} 现可重新绑定本人飞书账号`, "success");
      await load();
    } catch (e) {
      toastError(e, "解除飞书绑定失败");
    } finally {
      setBusyId(null);
    }
  };

  const deleteMember = async (u: HubMember) => {
    const impact = await memberWorkNotice(u.id, spaceId);
    const ok = await confirmDialog(
      `注销账号（${u.display_name}）`,
      <>
        <p>确认永久注销 <b>{u.display_name}</b>（@{u.username}）？</p>
        <p className="muted small">注销后会删除该账号、立刻让所有设备掉线、清空其项目成员关系与任务同步记录。未完成的认领事项回到项目池，定向胶囊退回发起人。</p>
        {impact && <p><b>{impact}</b></p>}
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
      <p>作废后无法再使用该邀请码，已加入的成员不受影响。</p>,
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
      <p>仅退出当前 Hub，本机数据和其他 Hub 不受影响。若没有其他已连接设备，需在服务器生成配对码才能重新连接。</p>,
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
    ["devices", "设备授权"],
    ["contacts", "通讯录", memberStats.total],
    ["store", "共享中心"],
    ["backup", isAdmin ? "备份与存储" : "备份"],
    ...(isAdmin && !personalHub ? ([["invites", "邀请码", inviteView.active]] as [TeamTab, string, number?][]) : []),
    ["activity", "动态"],
  ];
  const stream = STREAM_VIEW[streamMode] ?? STREAM_CONNECTING;

  const ttlLabel = TTL_PRESETS.find((x) => x.hours === ttlHours)?.label ?? `${ttlHours} 小时`;

  return (
    <div className="page">
      <Toolbar title={<span className="team-title" title={`${stream.hint}\n${team.url}${team.team_id ? `\n团队 ID ${team.team_id}` : ""}`}><span className={"dot " + stream.dot} /><b className="team-name-v">{team.name}</b></span>}>
        <span className="team-conn" role="status" title={`${stream.hint}\n${team.url}`}>
          {memberStats.total > 0 && `${memberStats.total} 名成员 · `}{hubProjects.length} 个项目 · {stream.label}
        </span>
        <div className="spacer" data-tauri-drag-region />
        <TeamMenu
          who={`${team.user?.display_name ?? ""}${myRole?.is_owner ? "（超级管理员）" : isAdmin ? "（管理员）" : ""}`}
          host={team.url.replace(/^https?:\/\//, "")}
          isAdmin={isAdmin}
          canClose={isOwner}
          onAudit={legacyRoles ? undefined : () => setShowAudit(true)}
          onRename={renameTeam}
          onChangeUrl={() => setSwitchUrlModal({ open: true, initialUrl: migrationBanner?.target ?? undefined })}
          onMigrate={isOwner ? () => setShowMigrationWizard(true) : undefined}
          onDisconnect={disconnect}
          onLeave={() => endMembership("leave")}
          onClose={() => endMembership("close")}
        />
      </Toolbar>

      <HttpWarning url={team.url} />
      {migrationBanner && (
        <div className="banner warn" role="status">
          <Icon name="relay" />
          <span className="banner-t">
            {migrationBanner.status === "migrated"
              ? `团队中心已迁移至新服务器${migrationBanner.target ? `（${migrationBanner.target}）` : ""}，当前旧中心已只读封存。`
              : `团队中心正处于迁移只读冻结期（暂不可写入）${migrationBanner.target ? `，目标新地址：${migrationBanner.target}` : ""}。`}
          </span>
          <button
            type="button"
            className="btn small primary"
            onClick={() => setSwitchUrlModal({ open: true, initialUrl: migrationBanner.target ?? undefined })}
          >
            {migrationBanner.target ? "立即切换到新地址" : "更换中心地址…"}
          </button>
          {isOwner && (
            <button type="button" className="btn small" onClick={() => setShowMigrationWizard(true)}>
              迁移向导 / 回滚
            </button>
          )}
        </div>
      )}
      <OwnerTransferBanner spaceId={spaceId} me={team.user?.id} onRelogin={() => onLogout(false)} />
      {error && (
        <div className="banner warn">
          <Icon name="alert" />
          <span className="banner-t">{error}</span>
          <button className="btn small" onClick={() => load(true)}>重试</button>
        </div>
      )}

      <div className="page-body team-body">
        <div className="team-wrap">
          <div className="utabs" role="group" aria-label="团队管理分区">
            {tabs.map(([k, label, count]) => (
              <button key={k} className={tab === k ? "on" : ""} aria-pressed={tab === k} onClick={() => setTab(k)}>{label}{!!count && <span>{count}</span>}</button>
            ))}
          </div>
          {tab === "devices" && <HubDevices team={team} />}
          {tab === "projects" && (
            <>
              <div className="team-bar">
                <span className="muted small">
                  共 {hubProjects.length} 个团队项目。提单、认领和查阅知识库无需本地仓库，修改代码时再绑定目录。
                  <span tabIndex={0} title="仅项目成员可访问私有项目的胶囊和知识库。" aria-label="仅项目成员可访问私有项目的胶囊和知识库。"><Icon name="shield" size={12} /></span>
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
                <EmptyState
                  icon="folder"
                  title="暂无可访问的项目"
                  description={isAdmin ? "新建项目后即可邀请成员并同步知识库。" : "请联系管理员将你加入项目。"}
                />
              ) : (
                <div className="list team-proj-list">
                  {hubProjects.map((hp) => {
                    const local = spaceProjects.find((p) => p.hub_project_id === hp.id);
                    const canManage = isAdmin || hp.my_role === "maintainer";
                    const canUse = hp.is_member || hp.visibility === "team";
                    return (
                      <div key={hp.id} className="team-proj-item team-proj-stack">
                        <div className="team-proj-row">
                          <div className="team-proj-main">
                            <div className="team-proj-head">
                              <b>{hp.name}</b>
                              <code className="team-proj-slug">#{hp.slug}</code>
                              <Tag tone={hp.visibility === "team" ? "success" : "neutral"}>
                                {hp.visibility === "team" ? "全团队可见" : "私有隔离"}
                              </Tag>
                              {hp.drift_policy === "block" && (
                                <Tag tone="danger" title="改动偏离需求时，团队禁止提交或合并">
                                  偏离阻断
                                </Tag>
                              )}
                              {hp.allow_unpushed_patch && (
                                <Tag title="允许定向胶囊附带经确认的限时未推送 Patch（≤64 KiB / 24h）">
                                  限时 Patch
                                </Tag>
                              )}
                              {hp.my_role === "maintainer" && <Tag tone="accent">维护者</Tag>}
                              {!canUse && <Tag>未加入</Tag>}
                              <span className="muted small">{hp.member_count} 位成员</span>
                            </div>
                            <div className="team-proj-dir">
                              {canUse ? (
                                local?.local_path ? (
                                  <>
                                    <span className="team-proj-path" title={local.local_path}>
                                      <Icon name="folder" size={12} />
                                      <code>{local.local_path}</code>
                                    </span>
                                    <button type="button" className="link small" onClick={() => bindLocalFolder(hp)}>更换</button>
                                    <button type="button" className="link small" onClick={() => unbindLocalFolder(hp)}>解绑</button>
                                  </>
                                ) : (
                                  <>
                                    <span className="muted">未绑定本地目录（免仓可用）</span>
                                    <button type="button" className="link small" onClick={() => bindLocalFolder(hp)}>绑定目录…</button>
                                  </>
                                )
                              ) : null}
                              {hp.sanitized_remote && (
                                <span className="team-proj-remote muted" title={hp.sanitized_remote}>
                                  <Icon name="branch" size={12} />
                                  <code>{hp.sanitized_remote}</code>
                                </span>
                              )}
                            </div>
                          </div>
                          <div className="team-proj-acts">
                            {canUse && local && (
                              <button
                                type="button"
                                className="btn small"
                                onClick={() => actions.go({ kind: "new", projectId: local.id })}
                              >
                                <Icon name="plus" size={13} />{local.local_path ? "新建任务" : "新建任务或提单"}
                              </button>
                            )}
                            <Overflow
                              items={[
                                canUse && local && {
                                  icon: "spark",
                                  label: "需求拆解",
                                  onClick: () => setReqModalProj({ hub: hp, localId: local.id }),
                                },
                                canUse && local && {
                                  icon: "book",
                                  label: "项目知识库",
                                  onClick: () => actions.go({ kind: "docs", projectId: local.id }),
                                },
                                canUse && {
                                  icon: "branch",
                                  label: `环境分支${(hp.active_env_count ?? 0) > 0 ? ` (${hp.active_env_count})` : ""}`,
                                  onClick: () =>
                                    setEnvsModalProj({
                                      hub: hp,
                                      localId: local?.id ?? null,
                                      hasLocal: !!local?.local_path,
                                    }),
                                },
                                (canUse || isAdmin) && {
                                  icon: "file",
                                  label: "飞书源",
                                  onClick: () => setFeishuModalProj(hp),
                                },
                                (canUse || isAdmin) && {
                                  icon: "team",
                                  label: canManage ? "成员权限" : "查看成员",
                                  onClick: () => setMembersModalProj(hp),
                                },
                                isAdmin && {
                                  icon: "shield",
                                  label: hp.drift_policy === "block" ? "偏离策略：改为提示确认" : "偏离策略：禁止偏离时提交",
                                  onClick: async () => {
                                    const nextPolicy = hp.drift_policy === "block" ? "warn_confirm" : "block";
                                    try {
                                      await api.hub("PUT", `/api/projects/${hp.id}`, { drift_policy: nextPolicy }, spaceId);
                                      toast(
                                        nextPolicy === "block" ? "已启用偏离强制阻断" : "已切回偏离提示确认",
                                        hp.name,
                                        nextPolicy === "block" ? "warn" : "success",
                                      );
                                      await load(true);
                                    } catch (e) {
                                      toastError(e, "更新偏离策略失败");
                                    }
                                  },
                                },
                                isAdmin && typeof hp.multi_assignee_enabled === "boolean" && {
                                  icon: "team",
                                  label: hp.multi_assignee_enabled ? "关闭多人协作单" : "开启多人协作单",
                                  onClick: async () => {
                                    const next = !hp.multi_assignee_enabled;
                                    try {
                                      await api.hub("PUT", `/api/projects/${hp.id}`, { multi_assignee_enabled: next }, spaceId);
                                      toast(
                                        next ? "已开启多人协作单" : "已关闭多人协作单",
                                        next ? "群里 @多位成员会拆成每人一个子任务" : "群里 @多位成员时只指派给第一位，已有协作单不受影响",
                                        "success",
                                      );
                                      await load();
                                    } catch (e) {
                                      toastError(e, "更新多人协作单设置失败");
                                    }
                                  },
                                },
                                isAdmin && {
                                  icon: "diff",
                                  label: hp.allow_unpushed_patch ? "关闭限时 Patch" : "允许限时 Patch",
                                  onClick: async () => {
                                    const nextAllow = !hp.allow_unpushed_patch;
                                    try {
                                      await api.hub("PUT", `/api/projects/${hp.id}`, { allow_unpushed_patch: nextAllow }, spaceId);
                                      toast(
                                        nextAllow ? "已允许项目未推送 Patch 附件" : "已关闭项目未推送 Patch 附件",
                                        hp.name,
                                        "success",
                                      );
                                      await load();
                                    } catch (e) {
                                      toastError(e, "更新 Patch 附件策略失败");
                                    }
                                  },
                                },
                                isAdmin && {
                                  icon: "trash",
                                  label: "归档项目",
                                  danger: true,
                                  onClick: async () => {
                                    const ok = await confirmDialog(
                                      `归档项目「${hp.name}」`,
                                      <p>归档后项目将从活跃列表隐藏，成员无法再同步任务或发送新胶囊。</p>,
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
                                  },
                                },
                              ]}
                            />
                          </div>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
              {(isAdmin || team.require_commit_hook) && (
              <div className="team-overview-card">
                {isAdmin ? (
                  <div className="team-overview-row">
                    <div className="team-policy-t">
                      <div className="hook-title-row">
                        <Icon name="shield" size={14} />
                        <b>提交时强制记录变更</b>
                        {team.require_commit_hook && <Tag tone="accent">强制生效中</Tag>}
                      </div>
                      <small className="muted">团队项目的每次提交都需附上变更记录，成员无法关闭。</small>
                    </div>
                    <input
                      type="checkbox"
                      className="switch"
                      aria-label="提交时强制记录变更"
                      checked={!!team.require_commit_hook}
                      disabled={savingHookPolicy}
                      onChange={(e) => toggleTeamCommitHookPolicy(e.target.checked)}
                    />
                  </div>
                ) : team.require_commit_hook ? (
                  <div className="team-overview-row">
                    <div className="team-policy-t">
                      <div className="hook-title-row">
                        <Icon name="shield" size={14} />
                        <b>团队要求提交时记录变更</b>
                      </div>
                    </div>
                    <button
                      className="btn small"
                      onClick={() => actions.go({ kind: "settings", pane: "prompt" })}
                    >
                      管理提交钩子
                    </button>
                  </div>
                ) : null}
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
                {isAdmin && !personalHub && (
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
                          {u.role === "admin" && <span className="pill team-pill-admin">{u.is_owner ? "超级管理员" : "管理员"}</span>}
                          {u.disabled && <span className="pill team-pill-danger">已停用</span>}
                          {u.feishu_bound && (
                            <span
                              className={"pill" + (u.feishu_name_mismatch ? " team-st-warn" : "")}
                              title={
                                u.feishu_name_collision_with
                                  ? `绑定的飞书账号实名为「${u.feishu_name}」${u.feishu_open_id_tail ? `（尾号 …${u.feishu_open_id_tail}）` : ""}，与团队成员「${u.feishu_name_collision_with}」同名，疑似绑错账号`
                                  : u.feishu_name
                                    ? `飞书账号：${u.feishu_name}${u.feishu_open_id_tail ? `（尾号 …${u.feishu_open_id_tail}）` : ""}`
                                    : `已绑定飞书${u.feishu_open_id_tail ? `（尾号 …${u.feishu_open_id_tail}）` : ""}`
                              }
                            >
                              {u.feishu_name_collision_with
                                ? `飞书疑绑错：${u.feishu_name}`
                                : u.feishu_name_mismatch && u.feishu_name
                                  ? `飞书：${u.feishu_name}`
                                  : u.feishu_name
                                    ? `飞书 · ${u.feishu_name}`
                                    : u.feishu_open_id_tail
                                      ? `飞书 …${u.feishu_open_id_tail}`
                                      : "飞书"}
                            </span>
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
                        {isSelf && (
                          <>
                            <button
                              type="button"
                              className="link small"
                              onClick={() => setChangePwdOpen(true)}
                            >
                              改密码
                            </button>
                            <button
                              type="button"
                              className={u.feishu_bound ? "link small" : "btn small"}
                              onClick={() => actions.go({ kind: "settings", pane: "feishu", spaceId, at: Date.now() })}
                            >
                              {u.feishu_bound ? "管理飞书绑定" : "绑定本人飞书"}
                            </button>
                          </>
                        )}
                        {!u.disabled && !isSelf && (
                          <button className="btn small" disabled={rowBusy} onClick={() => startCapsuleToUser(u.id)}>
                            <Icon name="relay" size={13} />发胶囊
                          </button>
                        )}
                        {isAdmin && !isSelf && !u.is_owner && (isOwner || u.role !== "admin") && (
                          <Overflow
                            items={[
                              !u.disabled && myRole?.is_owner && {
                                icon: "shield",
                                label: "移交超级管理员",
                                disabled: rowBusy,
                                onClick: () => setTransferTo(u),
                              },
                              !u.disabled && isOwner && {
                                icon: "team",
                                label: u.role === "admin" ? "改为成员" : "设为管理员",
                                disabled: rowBusy,
                                onClick: () =>
                                  manage(
                                    u,
                                    u.role === "admin" ? "改为普通成员" : "设为管理员",
                                    u.role === "admin"
                                      ? "改为普通成员后，对方需重新登录，且无法再管理成员和邀请码。"
                                      : "对方重新登录后可管理项目、普通成员和邀请码。",
                                    { role: u.role === "admin" ? "member" : "admin" },
                                  ),
                              },
                              !u.disabled && {
                                icon: "refresh",
                                label: "重置密码",
                                disabled: rowBusy,
                                onClick: () => resetMemberPassword(u),
                              },
                              !u.disabled && {
                                icon: "stop",
                                label: "强制下线",
                                disabled: rowBusy,
                                onClick: () =>
                                  manage(u, "强制下线", "清除该成员所有设备登录状态，需重新登录。", { revoke: true }),
                              },
                              !u.disabled && u.feishu_bound && {
                                icon: "link",
                                label: "解绑飞书",
                                danger: !!u.feishu_name_mismatch,
                                disabled: rowBusy,
                                onClick: () => unbindMemberFeishu(u),
                              },
                              {
                                icon: u.disabled ? "checkCircle" : "alert",
                                label: u.disabled ? "启用" : "停用",
                                danger: !u.disabled,
                                disabled: rowBusy,
                                onClick: () =>
                                  manage(
                                    u,
                                    u.disabled ? "启用账号" : "停用账号",
                                    u.disabled ? "重新启用后，该成员可以再次登录团队中心。" : "停用后该成员会立刻掉线且无法再登录。",
                                    { disabled: !u.disabled },
                                    !u.disabled,
                                  ),
                              },
                              {
                                icon: "trash",
                                label: "注销",
                                danger: true,
                                disabled: rowBusy,
                                onClick: () => deleteMember(u),
                              },
                            ]}
                          />
                        )}
                      </div>
                    </div>
                  );
                })}
              </div>
            </>
          )}

          {tab === "invites" && isAdmin && !personalHub && (
            <>
              <section className="card team-inv-create">
                <div className="team-panel-h">
                  <div>
                    <h3>生成新邀请码</h3>
                    <p className="muted small">使用邀请码注册后，成员可直接访问勾选的项目。</p>
                  </div>
                </div>

                <div className="team-inv-form">
                  <div className="team-inv-row">
                    <span className="team-inv-lbl">加入角色</span>
                    <div className="team-inv-ctrl">
                      <div className="seg">
                        <button type="button" className={inviteRole === "member" ? "on" : ""} onClick={() => setInviteRole("member")}>普通成员</button>
                        {isOwner && <button type="button" className={inviteRole === "admin" ? "on" : ""} onClick={() => setInviteRole("admin")}>管理员</button>}
                      </div>
                    </div>
                  </div>

                  {hubProjects.length > 0 && (
                    <div className="team-inv-row">
                      <span className="team-inv-lbl">预授权项目</span>
                      <div className="team-inv-ctrl">
                        <div className="team-chips" role="group" aria-label="预授权项目">
                          {hubProjects.map((p) => {
                            const on = inviteProjectIds.includes(p.id);
                            return (
                              <button
                                key={p.id}
                                type="button"
                                className={"team-chip" + (on ? " on" : "")}
                                aria-pressed={on}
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
                      <div className="team-chips" role="group" aria-label="最多可用次数">
                        {MAX_USES_PRESETS.map((n) => (
                          <button key={n} type="button" className={"team-chip" + (parsedMaxUses === n ? " on" : "")} aria-pressed={parsedMaxUses === n} onClick={() => setMaxUsesText(String(n))}>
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
                      <div className="team-chips" role="group" aria-label="有效期">
                        {TTL_PRESETS.map((p) => (
                          <button key={p.hours} type="button" className={"team-chip" + (ttlHours === p.hours ? " on" : "")} aria-pressed={ttlHours === p.hours} onClick={() => setTtlHours(p.hours)}>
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
                        onClick={() => copyText(buildInviteShareText(team.url, freshInvite), "已复制邀请信息", "包含中心地址、邀请码和加入步骤")}
                      >
                        <Icon name="relay" size={13} />复制邀请信息
                      </button>
                      <button type="button" className="btn icon mini ghost" title="收起" onClick={() => setFreshInvite(null)}>
                        <Icon name="x" size={13} />
                      </button>
                    </div>
                  </div>
                )}
              </section>

              <div className="team-bar">
                <div className="team-chips" role="group" aria-label="按邀请码状态筛选">
                  <button type="button" className={"team-chip" + (inviteFilter === "all" ? " on" : "")} aria-pressed={inviteFilter === "all"} onClick={() => setInviteFilter("all")}>
                    全部 <em>{inviteView.items.length}</em>
                  </button>
                  <button type="button" className={"team-chip" + (inviteFilter === "active" ? " on" : "")} aria-pressed={inviteFilter === "active"} onClick={() => setInviteFilter("active")}>
                    有效中 <em>{inviteView.active}</em>
                  </button>
                  <button type="button" className={"team-chip" + (inviteFilter === "inactive" ? " on" : "")} aria-pressed={inviteFilter === "inactive"} onClick={() => setInviteFilter("inactive")}>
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
                                onClick={() => copyText(buildInviteShareText(team.url, inv), "已复制邀请信息")}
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

          {tab === "backup" && (
            <div className="team-backup-storage-stack" style={{ display: "flex", flexDirection: "column", gap: 16 }}>
              <TeamBackup
                key={spaceId}
                spaceId={spaceId}
                isOwner={isOwner}
                onOpenMigration={isOwner ? () => setShowMigrationWizard(true) : undefined}
              />
              {isAdmin && <TeamStoragePanel key={`storage-${spaceId}`} spaceId={spaceId} />}
            </div>
          )}
          {tab === "store" && <StoreSection spaceId={spaceId} isAdmin={isAdmin} projects={hubProjects} initialItem={storeItem} />}

          {tab === "activity" && (
            <TeamActivityFeed
              items={activity}
              status={activityStatus}
              onRetry={() => load(true)}
              me={team.user}
              scope={activityScope}
              onScopeChange={setActivityScope}
              defaultLimit={10}
              lead={
                <PopButton label="按项目筛选协作动态" on={!!activityProjectFilter} onClick={setActivityMenu}>
                  {hubProjects.find((p) => p.id === activityProjectFilter)?.name ?? "全部项目"}
                </PopButton>
              }
              aside={
                <button className="btn icon mini ghost" title="刷新动态" aria-label="刷新动态" disabled={refreshing} onClick={() => load(true)}>
                  <Icon name="refresh" size={14} />
                </button>
              }
            />
          )}
        </div>
      </div>

      {activityMenu && (
        <Menu anchor={{ el: activityMenu }} onClose={() => setActivityMenu(null)}>
          {[{ id: "", name: "全部项目" }, ...hubProjects.filter((p) => p.is_member || p.visibility === "team")].map((p) => (
            <MenuItem key={p.id} checked={activityProjectFilter === p.id} onClick={() => { setActivityMenu(null); setActivityProjectFilter(p.id); }}>{p.name}</MenuItem>
          ))}
        </Menu>
      )}
      {transferTo && <TransferDialog spaceId={spaceId} user={transferTo} onClose={() => setTransferTo(null)} />}
      {resetPwdResult && <ResetPasswordResultDialog result={resetPwdResult} onClose={() => setResetPwdResult(null)} />}
      {changePwdOpen && <ChangePasswordDialog spaceId={spaceId} onClose={() => setChangePwdOpen(false)} />}
      {showAudit && <AuditDialog spaceId={spaceId} isAdmin={isAdmin} onClose={() => setShowAudit(false)} />}
      {switchUrlModal.open && (
        <ChangeHubUrlDialog
          team={team}
          initialNewUrl={switchUrlModal.initialUrl}
          onClose={() => setSwitchUrlModal({ open: false })}
          onSwitched={async (res) => {
            localStorage.removeItem(`dp.hubCursor.${team.space_id}`);
            await actions.refreshSpaces();
            await actions.refreshProjects().catch(() => {});
            if (res.reauthenticated) {
              checkMigrationBanner();
              await load(true);
            }
          }}
        />
      )}
      {showMigrationWizard && (
        <HubMigrationWizard
          team={team}
          onClose={() => setShowMigrationWizard(false)}
          onStatusChanged={() => checkMigrationBanner()}
          onOpenSwitchUrl={(target) => {
            setShowMigrationWizard(false);
            setSwitchUrlModal({ open: true, initialUrl: target });
          }}
        />
      )}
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

      {envsModalProj && (
        <ProjectEnvsDialog
          spaceId={spaceId}
          project={envsModalProj.hub}
          localProjectId={envsModalProj.localId}
          hasLocalRepo={envsModalProj.hasLocal}
          onClose={() => {
            setEnvsModalProj(null);
            load(true);
          }}
        />
      )}

      {feishuModalProj && (
        <ProjectFeishuBindingsDialog
          spaceId={spaceId}
          project={feishuModalProj}
          canManage={isAdmin || feishuModalProj.my_role === "maintainer"}
          isAdmin={isAdmin}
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
        项目标识（选填，用于飞书 #项目名）
        <input className="input" value={slug} onChange={(e) => setSlug(e.target.value)} placeholder="留空自动生成，如 order-service" />
      </label>
      <label className="field">
        Git 远端地址（选填，用于匹配本机仓库）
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
    const impact = await memberWorkNotice(m.user_id, spaceId, project.id);
    if (impact && !(await confirmDialog(`移出项目（${m.display_name}）`, <p>{impact}</p>, { okText: "确认移出", danger: true }))) return;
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

interface IntakeMappingDraft {
  defaultGroup: string;
  onMissingOption: FeishuMissingOptionPolicy;
  groupSemantic: FeishuGroupSemantic;
  statusInitial: string;
  statusInProgress: string;
  statusDone: string;
  statusCancelled: string;
  versionField: string;
  priorityField: string;
  assigneeField: string;
}

function emptyIntakeDraft(): IntakeMappingDraft {
  return {
    defaultGroup: "",
    onMissingOption: "fallback_empty",
    groupSemantic: "auto",
    statusInitial: "",
    statusInProgress: "",
    statusDone: "",
    statusCancelled: "",
    versionField: "",
    priorityField: "",
    assigneeField: "",
  };
}

function draftFromIntakeConfig(cfg?: HubFeishuIntakeConfig | null): IntakeMappingDraft {
  const gs = cfg?.group_semantic;
  const groupSemantic: FeishuGroupSemantic =
    gs === "version" || gs === "status" || gs === "custom" ? gs : "auto";
  return {
    defaultGroup: cfg?.default_group ?? "",
    onMissingOption: cfg?.on_missing_option === "create" ? "create" : "fallback_empty",
    groupSemantic,
    statusInitial: cfg?.status_mapping?.initial ?? cfg?.detected_group?.suggested_status_mapping?.initial ?? "",
    statusInProgress:
      cfg?.status_mapping?.in_progress ?? cfg?.detected_group?.suggested_status_mapping?.in_progress ?? "",
    statusDone: cfg?.status_mapping?.done ?? cfg?.detected_group?.suggested_status_mapping?.done ?? "",
    statusCancelled:
      cfg?.status_mapping?.cancelled ?? cfg?.detected_group?.suggested_status_mapping?.cancelled ?? "",
    versionField: cfg?.field_mapping?.version ?? "",
    priorityField: cfg?.field_mapping?.priority ?? "",
    assigneeField: cfg?.field_mapping?.assignee ?? "",
  };
}

function buildIntakeConfigPayload(
  draft: IntakeMappingDraft,
  detectedGroup?: HubFeishuGroupDetection | null,
): HubFeishuIntakeConfig {
  return {
    default_group: draft.defaultGroup.trim() || null,
    on_missing_option: draft.onMissingOption,
    group_semantic: draft.groupSemantic,
    status_mapping: {
      initial: draft.statusInitial.trim() || null,
      in_progress: draft.statusInProgress.trim() || null,
      done: draft.statusDone.trim() || null,
      cancelled: draft.statusCancelled.trim() || null,
    },
    field_mapping: {
      version: draft.versionField.trim() || null,
      priority: draft.priorityField.trim() || null,
      assignee: draft.assigneeField.trim() || null,
    },
    ...(detectedGroup !== undefined ? { detected_group: detectedGroup } : {}),
  };
}

function detectedSemanticLabel(det?: HubFeishuGroupDetection | null): string {
  if (!det) return "";
  if (det.semantic === "version") return "自动识别：版本类";
  if (det.semantic === "status") return "自动识别：状态类";
  return "识别不确定（未猜测，空分组兜底）";
}

export function ProjectFeishuBindingsDialog({
  spaceId,
  project,
  canManage,
  isAdmin = false,
  onClose,
}: {
  spaceId: string;
  project: HubProject;
  canManage: boolean;
  /** 团队管理员才看得到飞书后台入口。 */
  isAdmin?: boolean;
  onClose: () => void;
}) {
  const [bindings, setBindings] = useState<HubFeishuBinding[]>([]);
  const [docUrl, setDocUrl] = useState("");
  const [kind, setKind] = useState<FeishuDocKind>("buglist");
  const [title, setTitle] = useState("");
  const [intakeFormUrl, setIntakeFormUrl] = useState("");
  const [writeback, setWriteback] = useState(true);
  const [createDraft, setCreateDraft] = useState<IntakeMappingDraft>(emptyIntakeDraft);
  const [showCreateMapping, setShowCreateMapping] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [editDraft, setEditDraft] = useState<IntakeMappingDraft>(emptyIntakeDraft);
  const [inspectedById, setInspectedById] = useState<Record<string, HubFeishuBindingFieldsResp>>({});
  const [inspectingId, setInspectingId] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [botName, setBotName] = useState<string | null>(null);
  const [scopesJson, setScopesJson] = useState<unknown>(null);
  const [probe, setProbe] = useState<ProbeState>("idle");

  useEffect(() => {
    if (!canManage) return;
    api.hub("GET", "/api/feishu/bot/status", undefined, spaceId)
      .then((r) => { setBotName(r?.status?.bot_name ?? null); setScopesJson(r?.manual_guide?.scopes_import_json ?? null); })
      .catch(() => {});
  }, [spaceId, canManage]);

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
      const intakeConfig = buildIntakeConfigPayload(createDraft);
      const created = (await api.hub(
        "POST",
        `/api/projects/${project.id}/feishu-bindings`,
        {
          doc_url: docUrl.trim(),
          kind,
          title: title.trim() || null,
          intake_form_url: intakeFormUrl.trim() || null,
          writeback_enabled: writeback,
          poll_enabled: true,
          intake_config: intakeConfig,
        },
        spaceId,
      )) as { binding?: HubFeishuBinding };
      setDocUrl("");
      setTitle("");
      setIntakeFormUrl("");
      setCreateDraft(emptyIntakeDraft());
      setShowCreateMapping(false);
      const saved = created?.binding;
      const det = saved?.intake_config?.detected_group;
      if (det?.semantic === "status") {
        toast("已绑定并识别为状态类分组", det.reason, "success");
      } else if (det?.semantic === "version") {
        toast("已绑定并识别为版本类分组", det.reason, "success");
      } else if (det?.semantic === "uncertain" && saved) {
        toast("已绑定，分组语义待确认", "未自动猜测；可在下方手动选择，不选将空分组兜底且不阻塞提单", "info");
        setEditingId(saved.id);
        setEditDraft(draftFromIntakeConfig(saved.intake_config));
      } else {
        toast("已绑定项目飞书源", "点击「立即同步」导入未指派事项", "success");
      }
      await loadBindings();
    } catch (e) {
      toastError(e, "绑定飞书源失败");
    } finally {
      setBusy(false);
    }
  };

  const openEditMapping = (b: HubFeishuBinding) => {
    if (editingId === b.id) {
      setEditingId(null);
      return;
    }
    setEditingId(b.id);
    setEditDraft(draftFromIntakeConfig(b.intake_config));
  };

  const inspectBindingFields = async (b: HubFeishuBinding, targetField?: string) => {
    if (inspectingId) return;
    setInspectingId(b.id);
    try {
      const qs = targetField?.trim() ? `?field=${encodeURIComponent(targetField.trim())}` : "";
      const resp = (await api.hub(
        "GET",
        `/api/projects/${project.id}/feishu-bindings/${b.id}/fields${qs}`,
        undefined,
        spaceId,
      )) as HubFeishuBindingFieldsResp;
      setInspectedById((prev) => ({ ...prev, [b.id]: resp }));
      const det = resp.detection;
      if (det?.suggested_status_mapping) {
        setEditDraft((d) => ({
          ...d,
          statusInitial: d.statusInitial || det.suggested_status_mapping?.initial || "",
          statusInProgress: d.statusInProgress || det.suggested_status_mapping?.in_progress || "",
          statusDone: d.statusDone || det.suggested_status_mapping?.done || "",
          statusCancelled: d.statusCancelled || det.suggested_status_mapping?.cancelled || "",
        }));
      }
      toast(
        `已读取字段 · ${resp.table_name || b.title}`,
        det ? `${detectedSemanticLabel(det)}：${det.reason}` : `共 ${resp.fields?.length ?? 0} 列`,
        "success",
      );
    } catch (e) {
      toastError(e, "读取多维表字段失败");
    } finally {
      setInspectingId(null);
    }
  };

  const saveEditMapping = async (b: HubFeishuBinding) => {
    if (busy) return;
    setBusy(true);
    try {
      const latestDetection = inspectedById[b.id]?.detection ?? b.intake_config?.detected_group;
      await api.hub(
        "PUT",
        `/api/projects/${project.id}/feishu-bindings/${b.id}`,
        { intake_config: buildIntakeConfigPayload(editDraft, latestDetection) },
        spaceId,
      );
      toast("已保存分组与字段映射", b.title, "success");
      setEditingId(null);
      await loadBindings();
    } catch (e) {
      toastError(e, "保存分组与字段映射失败");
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
        `已同步 ${s.fetched_items ?? 0} 条，其中 ${s.created_pool ?? 0} 条新增至待认领池`,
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
    const ok = await confirmDialog(`解绑飞书源「${b.title}」`, <p>解绑后停止同步新事项，已有胶囊会保留。</p>, {
      okText: "解绑",
      danger: true,
    });
    if (!ok) return;
    setBusy(true);
    try {
      await api.hub("DELETE", `/api/projects/${project.id}/feishu-bindings/${b.id}`, undefined, spaceId);
      toast("已解绑飞书源", b.title, "info");
      if (editingId === b.id) setEditingId(null);
      await loadBindings();
    } catch (e) {
      toastError(e, "解绑失败");
    } finally {
      setBusy(false);
    }
  };

  const intakeGuide = [
    `【${project.name} 非开发提单指引（无需 Miaomo 账号）】`,
    `1. 飞书群内直接发送：@机器人 #${project.slug} 提单 <问题描述>（支持带版本标记如 v1.1 自动写入分组/版本列；同时 @某研发 可直接指派，未 @ 则进入项目待认领池）`,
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
      <div className="inline-advice">
        <Icon name="file" />
        <span className="banner-t">
          绑定多维表时会自动同步该表下全部子表（如需求表与 Bug 子表，已单独绑定的子表不重复同步）；按飞书负责人指派，未填负责人或无法匹配成员时自动进入待认领池。群里提单含版本标记（如 <code>v1.1</code>）将自动匹配写入表格分组/版本列，解析不确定时绝不乱填。
        </span>
      </div>

      {canManage && (
        <div className="card" style={{ padding: 12, marginBottom: 12 }}>
          <FeishuDocProbeField
            value={docUrl}
            onChange={setDocUrl}
            botName={botName}
            fallback="团队机器人"
            probe={async (url) => (await api.hub("POST", "/api/feishu/probe-doc", { url, project_id: project.id }, spaceId))?.probe ?? null}
            onState={(st, p) => {
              setProbe(st);
              if (p?.ok && ["docx", "doc"].includes(p.doc_type)) setKind("doc");
            }}
            canOpenConsole={isAdmin}
            scopesJson={scopesJson}
          />
          <div className="team-form-grid">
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
              <span>飞书收集表链接（选填，无法写入时使用）</span>
              <input
                className="input"
                value={intakeFormUrl}
                onChange={(e) => setIntakeFormUrl(e.target.value)}
                placeholder="https://xxx.feishu.cn/share/base/form/..."
              />
            </label>
          </div>
          {kind !== "doc" && (
            <>
              <div className="team-form-grid" style={{ marginTop: 8 }}>
                <label className="field">
                  <span>默认分组 / 版本（选填）</span>
                  <input
                    className="input"
                    value={createDraft.defaultGroup}
                    onChange={(e) => setCreateDraft((d) => ({ ...d, defaultGroup: e.target.value }))}
                    placeholder="如：v1.1 或 待排期（无版本标记时使用）"
                  />
                </label>
                <label className="field">
                  <span>分组选项不存在时</span>
                  <Select
                    block
                    label="分组选项不存在时"
                    value={createDraft.onMissingOption}
                    onChange={(v) =>
                      setCreateDraft((d) => ({ ...d, onMissingOption: v as FeishuMissingOptionPolicy }))
                    }
                    options={[
                      { value: "fallback_empty", label: "回退留空并在卡片注明（默认）" },
                      { value: "create", label: "自动在多维表创建新选项" },
                    ]}
                  />
                </label>
              </div>
              <div style={{ marginTop: 8 }}>
                <button
                  type="button"
                  className="link small"
                  onClick={() => setShowCreateMapping((v) => !v)}
                >
                  {showCreateMapping ? "收起字段映射" : "展开字段映射（选填，留空自动探测）"}
                </button>
                {showCreateMapping && (
                  <div className="team-form-grid" style={{ marginTop: 8 }}>
                    <label className="field">
                      <span>分组 / 版本字段名</span>
                      <input
                        className="input"
                        value={createDraft.versionField}
                        onChange={(e) => setCreateDraft((d) => ({ ...d, versionField: e.target.value }))}
                        placeholder="留空自动探测（如：版本 / 分组 / 归属迭代）"
                      />
                    </label>
                    <label className="field">
                      <span>优先级字段名（可扩展）</span>
                      <input
                        className="input"
                        value={createDraft.priorityField}
                        onChange={(e) => setCreateDraft((d) => ({ ...d, priorityField: e.target.value }))}
                        placeholder="留空自动探测（如：优先级）"
                      />
                    </label>
                    <label className="field">
                      <span>负责人字段名（可扩展）</span>
                      <input
                        className="input"
                        value={createDraft.assigneeField}
                        onChange={(e) => setCreateDraft((d) => ({ ...d, assigneeField: e.target.value }))}
                        placeholder="留空自动探测（如：负责人）"
                      />
                    </label>
                  </div>
                )}
              </div>
            </>
          )}
          <div className="row-flex" style={{ marginTop: 8 }}>
            <label className="small">
              <input type="checkbox" checked={writeback} onChange={(e) => setWriteback(e.target.checked)} />{" "}
              将认领和完成状态同步到飞书（需多维表格写权限）
            </label>
            <div className="spacer" />
            <button className="btn primary small" disabled={busy || !docUrl.trim() || probe === "checking"} onClick={addBinding}>
              <Icon name="plus" size={13} />{probe === "ok" ? "确认关联" : probe === "blocked" ? "仍然关联" : "绑定飞书源"}
            </button>
          </div>
        </div>
      )}

      {bindings.length === 0 ? (
        <p className="muted small">此项目还未绑定飞书文档。</p>
      ) : (
        <div className="list">
          {bindings.map((b) => {
            const ic = b.intake_config;
            const isBitable = b.doc_type === "bitable" || b.doc_type === "wiki";
            const isEditing = editingId === b.id;
            const inspected = inspectedById[b.id];
            const detection = inspected?.detection ?? ic?.detected_group ?? null;
            const effectiveSemantic: FeishuGroupSemantic =
              editDraft.groupSemantic !== "auto"
                ? editDraft.groupSemantic
                : detection?.semantic === "status"
                  ? "status"
                  : detection?.semantic === "version"
                    ? "version"
                    : "auto";
            const activeVersionCol =
              editDraft.versionField.trim() || detection?.field_name || inspected?.detected?.version || "";
            const versionOptions =
              inspected?.fields?.find((f) => f.field_name === activeVersionCol)?.options.map((o) => o.name) ??
              detection?.options ??
              [];
            const savedSemantic = ic?.group_semantic ?? "auto";
            const needsConfirm =
              savedSemantic === "auto" && detection?.semantic === "uncertain";

            return (
              <div key={b.id} className="team-proj-item" style={{ flexDirection: "column", alignItems: "stretch", gap: 8 }}>
                <div className="row-flex" style={{ gap: 8, alignItems: "center" }}>
                  <div className="team-proj-main">
                    <div className="team-proj-head">
                      <Icon name="file" size={14} />
                      <b>{b.title}</b>
                      <span className="pill">{b.doc_type}</span>
                      <span className="pill">{b.kind}</span>
                      {b.writeback_enabled && <span className="pill team-st-ok">已开回写</span>}
                      {savedSemantic === "status" && (
                        <span className="pill team-st-ok">
                          分组：状态类{ic?.status_mapping?.initial ? `（初始 ${ic.status_mapping.initial}）` : ""}
                        </span>
                      )}
                      {savedSemantic === "version" && <span className="pill team-st-ok">分组：版本类</span>}
                      {savedSemantic === "custom" && <span className="pill">分组：自定义</span>}
                      {needsConfirm && (
                        <span className="pill team-st-warn">
                          分组语义待确认（空分组兜底）
                        </span>
                      )}
                      {ic?.default_group && savedSemantic !== "status" && (
                        <span className="pill">默认分组：{ic.default_group}</span>
                      )}
                      {ic?.on_missing_option === "create" && <span className="pill">缺失选项自动创建</span>}
                      {ic?.field_mapping?.version && <span className="pill">分组列：{ic.field_mapping.version}</span>}
                    </div>
                    <div className="team-proj-meta muted small">
                      <span>{b.last_synced_at ? `上次同步：${timeAgo(b.last_synced_at)}` : "尚未同步"}</span>
                      {detection && (
                        <span>
                          {detectedSemanticLabel(detection)}
                          {detection.field_name ? ` · 列「${detection.field_name}」` : ""}
                        </span>
                      )}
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
                    {canManage && isBitable && (
                      <button className="btn small" disabled={busy} onClick={() => openEditMapping(b)}>
                        {isEditing ? "收起映射" : "配置映射"}
                      </button>
                    )}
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

                {isEditing && canManage && (
                  <div className="card" style={{ padding: 8 }}>
                    <div className="row-flex" style={{ marginBottom: 8 }}>
                      <b className="small">提单分组语义与字段映射（绑定自动识别，可随时修改）</b>
                      <div className="spacer" />
                      <button
                        type="button"
                        className="btn small"
                        disabled={inspectingId === b.id}
                        onClick={() => inspectBindingFields(b, editDraft.versionField)}
                      >
                        <Icon name="refresh" size={12} />
                        {inspectingId === b.id ? "读取中…" : "读取表格字段"}
                      </button>
                    </div>
                    {detection && (
                      <div
                        className="inline-advice"
                        style={{ marginBottom: 8, padding: "6px 8px" }}
                      >
                        <span className="banner-t small">
                          <b>{detectedSemanticLabel(detection)}</b>
                          {detection.field_name ? `（字段：${detection.field_name}）` : ""}：{detection.reason}
                          {detection.semantic === "uncertain" && editDraft.groupSemantic === "auto"
                            ? " 未手动选择时将以空分组兜底，绝不阻塞提单。"
                            : ""}
                        </span>
                      </div>
                    )}
                    {inspected && (
                      <div className="muted small" style={{ marginBottom: 8 }}>
                        已读取子表「{inspected.table_name}」共 {inspected.fields.length} 列（点击列名填入分组字段）：
                        <div className="row-flex" style={{ flexWrap: "wrap", gap: 4, marginTop: 4 }}>
                          {inspected.fields.map((f) => (
                            <button
                              key={f.field_id || f.field_name}
                              type="button"
                              className="pill"
                              title="点击设为分组/版本字段并识别选项语义"
                              onClick={() => {
                                setEditDraft((d) => ({ ...d, versionField: f.field_name }));
                                inspectBindingFields(b, f.field_name);
                              }}
                            >
                              {f.field_name}
                            </button>
                          ))}
                        </div>
                      </div>
                    )}
                    <div className="team-form-grid">
                      <label className="field">
                        <span>分组选项语义</span>
                        <Select
                          block
                          label="分组选项语义"
                          value={editDraft.groupSemantic}
                          onChange={(v) => setEditDraft((d) => ({ ...d, groupSemantic: v as FeishuGroupSemantic }))}
                          options={[
                            { value: "auto", label: "自动识别（不确定时留空兜底，不猜测）" },
                            { value: "version", label: "版本类（解析提单文本版本标记如 v1.1）" },
                            { value: "status", label: "状态类（提单写初始状态，流转同步更新）" },
                            { value: "custom", label: "自定义分组（按默认分组或显式「分组:」标签）" },
                          ]}
                        />
                      </label>
                      <label className="field">
                        <span>分组 / 版本字段名（留空自动探测）</span>
                        <input
                          className="input"
                          value={editDraft.versionField}
                          onChange={(e) => setEditDraft((d) => ({ ...d, versionField: e.target.value }))}
                          placeholder="如：分组 / 版本 / 归属迭代"
                        />
                      </label>
                    </div>

                    {effectiveSemantic === "status" ? (
                      <div style={{ marginTop: 8 }}>
                        <div className="muted small" style={{ marginBottom: 4 }}>
                          状态类分组流转映射（提单写初始状态；认领、释放、完成、取消时自动同步更新，留空阶段不改动）：
                        </div>
                        {versionOptions.length > 0 && (
                          <div className="muted small" style={{ marginBottom: 6 }}>
                            表格已有选项：{versionOptions.join(" / ")}
                          </div>
                        )}
                        <div className="team-form-grid">
                          <label className="field">
                            <span>提单初始 / 释放回池</span>
                            <input
                              className="input"
                              value={editDraft.statusInitial}
                              onChange={(e) => setEditDraft((d) => ({ ...d, statusInitial: e.target.value }))}
                              placeholder="如：待实现 / 待处理"
                            />
                          </label>
                          <label className="field">
                            <span>认领 / 处理中（无此选项可留空）</span>
                            <input
                              className="input"
                              value={editDraft.statusInProgress}
                              onChange={(e) => setEditDraft((d) => ({ ...d, statusInProgress: e.target.value }))}
                              placeholder="如：进行中 / 开发中"
                            />
                          </label>
                          <label className="field">
                            <span>完成 / 待验收</span>
                            <input
                              className="input"
                              value={editDraft.statusDone}
                              onChange={(e) => setEditDraft((d) => ({ ...d, statusDone: e.target.value }))}
                              placeholder="如：已实现 / 待验收"
                            />
                          </label>
                          <label className="field">
                            <span>取消 / 作废（无此选项可留空）</span>
                            <input
                              className="input"
                              value={editDraft.statusCancelled}
                              onChange={(e) => setEditDraft((d) => ({ ...d, statusCancelled: e.target.value }))}
                              placeholder="如：已取消 / 作废"
                            />
                          </label>
                        </div>
                      </div>
                    ) : (
                      <div className="team-form-grid" style={{ marginTop: 8 }}>
                        <label className="field">
                          <span>默认分组 / 版本（选填）</span>
                          <input
                            className="input"
                            value={editDraft.defaultGroup}
                            onChange={(e) => setEditDraft((d) => ({ ...d, defaultGroup: e.target.value }))}
                            placeholder="如：v1.1 或 待排期（无版本标记时使用）"
                          />
                          {versionOptions.length > 0 && (
                            <div className="row-flex" style={{ flexWrap: "wrap", gap: 4, marginTop: 4 }}>
                              {versionOptions.slice(0, 12).map((opt) => (
                                <button
                                  key={opt}
                                  type="button"
                                  className="pill"
                                  title="点击设为默认分组"
                                  onClick={() => setEditDraft((d) => ({ ...d, defaultGroup: opt }))}
                                >
                                  {opt}
                                </button>
                              ))}
                            </div>
                          )}
                        </label>
                        <label className="field">
                          <span>选项不存在时处理</span>
                          <Select
                            block
                            label="选项不存在时处理"
                            value={editDraft.onMissingOption}
                            onChange={(v) =>
                              setEditDraft((d) => ({ ...d, onMissingOption: v as FeishuMissingOptionPolicy }))
                            }
                            options={[
                              { value: "fallback_empty", label: "回退留空并在卡片注明（默认）" },
                              { value: "create", label: "自动在多维表创建新选项" },
                            ]}
                          />
                        </label>
                      </div>
                    )}

                    <div className="team-form-grid" style={{ marginTop: 8 }}>
                      <label className="field">
                        <span>优先级字段名（选填，可扩展）</span>
                        <input
                          className="input"
                          value={editDraft.priorityField}
                          onChange={(e) => setEditDraft((d) => ({ ...d, priorityField: e.target.value }))}
                          placeholder="留空自动探测（如：优先级）"
                        />
                      </label>
                      <label className="field">
                        <span>负责人字段名（选填，可扩展）</span>
                        <input
                          className="input"
                          value={editDraft.assigneeField}
                          onChange={(e) => setEditDraft((d) => ({ ...d, assigneeField: e.target.value }))}
                          placeholder="留空自动探测（如：负责人）"
                        />
                      </label>
                    </div>
                    <div className="row-flex" style={{ marginTop: 8 }}>
                      <span className="muted small">识别不确定或版本冲突时绝不乱填，以空分组兜底且不阻塞提单。</span>
                      <div className="spacer" />
                      <button type="button" className="btn small" onClick={() => setEditingId(null)}>取消</button>
                      <button type="button" className="btn primary small" disabled={busy} onClick={() => saveEditMapping(b)}>
                        保存映射
                      </button>
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </div>
      )}
    </Dialog>
  );
}

interface EnvDraftRow {
  env_key: string;
  label: string;
  branch_name: string;
  is_default: boolean;
  head_commit?: string | null;
  doc_count?: number;
}

function ProjectEnvsDialog({
  spaceId,
  project,
  localProjectId,
  hasLocalRepo,
  onClose,
}: {
  spaceId: string;
  project: HubProject;
  localProjectId: string | null;
  hasLocalRepo: boolean;
  onClose: () => void;
}) {
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [guessing, setGuessing] = useState(false);
  const [resettingKey, setResettingKey] = useState<string | null>(null);
  const [canManage, setCanManage] = useState(false);
  const [candidates, setCandidates] = useState<HubProjectEnv[]>([]);
  const [rows, setRows] = useState<EnvDraftRow[]>([]);
  const [branches, setBranches] = useState<string[]>([]);

  const loadEnvs = async () => {
    setLoading(true);
    try {
      const res = await api.hub<HubProjectEnvsResponse>("GET", `/api/projects/${project.id}/envs`, undefined, spaceId);
      setCanManage(!!res.can_manage);
      setCandidates(res.candidate_envs ?? []);
      setRows(
        (res.active_envs ?? []).map((e) => ({
          env_key: e.env_key,
          label: e.label,
          branch_name: e.branch_name,
          is_default: e.is_default,
          head_commit: e.head_commit,
          doc_count: e.doc_count,
        })),
      );
      if (localProjectId && hasLocalRepo) {
        api.hubProjectLocalBranches(localProjectId).then(setBranches).catch(() => {});
      }
    } catch (e) {
      toastError(e, "读取环境分支配置失败");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadEnvs();
  }, [project.id, spaceId]);

  const runGuess = async () => {
    if (!localProjectId || !hasLocalRepo || guessing) return;
    setGuessing(true);
    try {
      const res = await api.hubProjectEnvsGuess(localProjectId);
      setCandidates(res.candidate_envs ?? []);
      if ((res.candidate_envs ?? []).length === 0) {
        toast("未发现新的候选环境分支", "当前分支名未匹配常见 prod/staging/test 约定，可手动添加行", "info");
      } else {
        toast("已生成待确认环境候选", `发现 ${res.candidate_envs.length} 条建议，请核对后点击「确认并启用」`, "success");
      }
    } catch (e) {
      toastError(e, "自动猜测分支失败");
    } finally {
      setGuessing(false);
    }
  };

  const adoptCandidates = () => {
    if (candidates.length === 0) return;
    setRows((prev) => {
      const next = prev.slice();
      const usedKeys = new Set(next.map((r) => r.env_key.trim().toLowerCase()));
      const usedBranches = new Set(next.map((r) => r.branch_name.trim()));
      for (const c of candidates) {
        if (usedKeys.has(c.env_key.toLowerCase()) || usedBranches.has(c.branch_name)) continue;
        usedKeys.add(c.env_key.toLowerCase());
        usedBranches.add(c.branch_name);
        next.push({
          env_key: c.env_key,
          label: c.label,
          branch_name: c.branch_name,
          is_default: false,
        });
      }
      if (next.length > 0 && !next.some((r) => r.is_default)) {
        const prodIdx = next.findIndex((r) => r.env_key === "prod");
        next[prodIdx >= 0 ? prodIdx : 0].is_default = true;
      }
      return next;
    });
  };

  const addRow = () => {
    setRows((prev) => [
      ...prev,
      {
        env_key: prev.length === 0 ? "prod" : prev.length === 1 ? "test" : "",
        label: prev.length === 0 ? "生产" : prev.length === 1 ? "测试" : "",
        branch_name: "",
        is_default: prev.length === 0,
      },
    ]);
  };

  const setDefaultIdx = (idx: number) => {
    setRows((prev) => prev.map((r, i) => ({ ...r, is_default: i === idx })));
  };

  const removeRow = (idx: number) => {
    setRows((prev) => {
      const next = prev.filter((_, i) => i !== idx);
      if (next.length > 0 && !next.some((r) => r.is_default)) {
        next[0].is_default = true;
      }
      return next;
    });
  };

  const save = async () => {
    if (!canManage || saving) return;
    setSaving(true);
    try {
      const payload = rows.map((r, i) => ({
        env_key: r.env_key.trim().toLowerCase(),
        label: r.label.trim(),
        branch_name: r.branch_name.trim(),
        is_default: r.is_default,
        sort_order: i,
      }));
      await api.hub(
        "PUT",
        `/api/projects/${project.id}/envs`,
        { envs: payload, clear_candidates: true },
        spaceId,
      );
      toast(
        payload.length > 0 ? "已启用环境分支映射" : "已切回单快照模式",
        payload.length >= 2
          ? `共 ${payload.length} 个环境，成员可在知识库页切换查看`
          : "单分支/未映射项目将自动隐藏环境切换器",
        "success",
      );
      onClose();
    } catch (e) {
      toastError(e, "保存环境分支映射失败");
    } finally {
      setSaving(false);
    }
  };

  const forceResetSync = async (envKey: string) => {
    if (!localProjectId || !hasLocalRepo || resettingKey) return;
    const ok = await confirmDialog(
      `强制重置环境「${envKey}」快照？`,
      <p>将以本机远端分支当前提交强行覆盖中心该环境快照，用于远端分支发生强推改写后的管理员恢复。</p>,
      { okText: "强制重置并同步", danger: true },
    );
    if (!ok) return;
    setResettingKey(envKey);
    try {
      await api.hubKbPush(localProjectId, envKey, true);
      toast("已强制重置并同步环境快照", envKey, "success");
      await loadEnvs();
    } catch (e) {
      toastError(e, "强制重置同步失败");
    } finally {
      setResettingKey(null);
    }
  };

  return (
    <Dialog
      title={`环境分支知识快照 · ${project.name}`}
      wide
      onClose={onClose}
      actions={
        <>
          <button className="btn" onClick={onClose}>关闭</button>
          {canManage && (
            <button className="btn primary" disabled={saving || loading} onClick={save}>
              {saving ? "保存中…" : rows.length > 0 ? "确认并启用环境映射" : "保存为单快照模式"}
            </button>
          )}
        </>
      }
    >
      <p className="muted small" style={{ marginBottom: 8 }}>
        每环境对应一个独立分支；多环境共用同一分支发布时保留单行即可。仅激活 2 个及以上环境时，知识库页才显示环境切换器。
      </p>

      {loading ? (
        <p><Loading>正在读取环境配置</Loading></p>
      ) : (
        <>
          {canManage && (
            <div className="row-flex" style={{ gap: 8, marginBottom: 12, flexWrap: "wrap" }}>
              {localProjectId && hasLocalRepo && (
                <button className="btn small" disabled={guessing} onClick={runGuess}>
                  <Icon name="spark" size={13} />{guessing ? "扫描中…" : "扫描本机分支自动猜测"}
                </button>
              )}
              <button className="btn small" onClick={addRow}>
                <Icon name="plus" size={13} />添加环境行
              </button>
            </div>
          )}

          {canManage && candidates.length > 0 && (
            <div className="banner info small">
              <Icon name="spark" size={14} />
              <span className="banner-t">
                <b>待确认自动猜测候选（未生效）</b>：
                {candidates.map((c) => `${c.label}(${c.env_key} → ${c.branch_name})`).join("、")}
              </span>
              <button className="btn small primary" onClick={adoptCandidates}>
                采纳候选
              </button>
            </div>
          )}

          {rows.length === 0 ? (
            <div className="empty" style={{ padding: "16px 12px" }}>
              <span>当前为单快照模式（未启用多环境隔离）</span>
              <span className="muted small">
                {canManage
                  ? "单分支项目保持现状即可；如需区分测试/预发/生产分支文档，可点击上方自动猜测或手动添加。"
                  : "管理员尚未为该项目启用多环境快照。"}
              </span>
            </div>
          ) : (
            <div className="list" style={{ gap: 8 }}>
              <datalist id={`dp-branches-${project.id}`}>
                {branches.map((b) => (
                  <option key={b} value={b} />
                ))}
              </datalist>
              {rows.map((r, idx) => (
                <div
                  key={`${idx}-${r.env_key}`}
                  className="team-proj-item"
                  style={{ display: "grid", gridTemplateColumns: "110px 110px 1fr auto auto", gap: 8, alignItems: "center" }}
                >
                  <input
                    placeholder="标识如 prod"
                    aria-label="环境标识"
                    disabled={!canManage}
                    value={r.env_key}
                    onChange={(e) =>
                      setRows((prev) => prev.map((x, i) => (i === idx ? { ...x, env_key: e.target.value } : x)))
                    }
                  />
                  <input
                    placeholder="名称如 生产"
                    aria-label="环境名称"
                    disabled={!canManage}
                    value={r.label}
                    onChange={(e) =>
                      setRows((prev) => prev.map((x, i) => (i === idx ? { ...x, label: e.target.value } : x)))
                    }
                  />
                  <input
                    placeholder="精确单分支名如 main"
                    aria-label="绑定分支"
                    list={`dp-branches-${project.id}`}
                    disabled={!canManage}
                    value={r.branch_name}
                    onChange={(e) =>
                      setRows((prev) => prev.map((x, i) => (i === idx ? { ...x, branch_name: e.target.value } : x)))
                    }
                  />
                  <label className="small" style={{ display: "inline-flex", alignItems: "center", gap: 4, whiteSpace: "nowrap" }}>
                    <input
                      type="radio"
                      name={`def-env-${project.id}`}
                      disabled={!canManage}
                      checked={r.is_default}
                      onChange={() => setDefaultIdx(idx)}
                    />
                    默认基准
                  </label>
                  <div className="row-flex" style={{ gap: 6 }}>
                    {r.head_commit && (
                      <code className="muted small" title={`当前快照 ${r.head_commit}（${r.doc_count ?? 0} 篇）`}>
                        {r.head_commit.slice(0, 7)}
                      </code>
                    )}
                    {canManage && localProjectId && hasLocalRepo && r.head_commit && (
                      <button
                        className="btn small"
                        disabled={resettingKey === r.env_key}
                        title="远端分支强推改写时由管理员执行强制重置覆盖"
                        onClick={() => forceResetSync(r.env_key)}
                      >
                        {resettingKey === r.env_key ? "重置中…" : "强制重置"}
                      </button>
                    )}
                    {canManage && (
                      <button className="link small danger" onClick={() => removeRow(idx)}>
                        移除
                      </button>
                    )}
                  </div>
                </div>
              ))}
            </div>
          )}
        </>
      )}
    </Dialog>
  );
}

interface DeviceSession {
  id: string;
  device: string | null;
  current: boolean;
  created_at: number;
  last_seen: number;
}

function HubDevices({ team }: { team: HubSpaceState }) {
  const [devices, setDevices] = useState<DeviceSession[]>([]);
  const [issued, setIssued] = useState<{ code: string; expires_at: number } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [personal, setPersonal] = useState(false);
  const sid = team.space_id;
  const refresh = async () => {
    const data = await api.hub("GET", "/api/auth/sessions", undefined, sid);
    setDevices(data.devices ?? []);
    setPersonal(data.personal === true);
  };
  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError("");
    try { await action(); }
    catch (e) { setError(errText(e)); }
    finally { setBusy(false); }
  };
  useEffect(() => { void run(refresh); }, [sid]);
  useEffect(() => {
    if (!issued) return;
    const timer = setTimeout(() => setIssued(null), Math.max(0, issued.expires_at - Date.now()));
    return () => clearTimeout(timer);
  }, [issued]);

  return <section className="card team-panel">
    <div className="team-panel-h">
      <div>
        <h3>{personal ? "个人 Hub" : team.name} · @{team.user?.username}</h3>
        <p className="muted small">{team.url}</p>
      </div>
      <button className="btn small" disabled={busy} onClick={() => run(refresh)}>刷新设备</button>
    </div>
    <p>在自己的另一台电脑选择「设备配对」，输入上方地址和配对码。配对后可使用你的全部账号权限，请勿发给他人。</p>
    <div className="team-panel-acts">
      <button className="btn primary" disabled={busy} onClick={() => run(async () => {
        setIssued(await api.hub("POST", "/api/pairing", undefined, sid));
      })}>{issued ? "重新生成" : "生成配对码"}</button>
      {issued && <>
        <strong><code>{issued.code}</code></strong>
        <button className="btn small" onClick={() => copyText(issued.code, "已复制配对码")}>复制</button>
        <span className="muted small">仅限一次 · {new Date(issued.expires_at).toLocaleTimeString()} 到期</span>
      </>}
      <button className="btn small" disabled={busy} onClick={() => run(async () => {
        await api.hub("DELETE", "/api/pairing", undefined, sid);
        setIssued(null);
        toast("已作废未用配对码", team.name, "success");
      })}>作废未用配对码</button>
    </div>
    {error && <div className="banner warn" role="alert">{error} · 请确认 Hub 支持设备配对。</div>}
    <p className="muted small">配对码 5 分钟内有效，生成新码会作废旧码。授权会话自连接起有效 30 天。</p>
    {devices.map(d => <div key={d.id} className="team-panel-h">
      <div>
        <b>{d.current && "本机 · "}{d.device || "未命名设备"}</b>
        <p className="muted small">授权于 {formatDateTime(d.created_at)} · 最近使用 {timeAgo(d.last_seen)}</p>
      </div>
      {!d.current && <button className="btn small danger" disabled={busy} onClick={async () => {
        if (!await confirmDialog("撤销设备授权", <p>断开 {d.device || "此设备"} 与当前 Hub 的会话？</p>, { danger: true, okText: "撤销" })) return;
        await run(async () => {
          await api.hub("DELETE", "/api/auth/sessions/" + d.id, undefined, sid);
          await refresh();
        });
      }}>撤销</button>}
    </div>)}
  </section>;
}
