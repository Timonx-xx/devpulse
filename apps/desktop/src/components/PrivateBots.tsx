import { useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type TaskDetail } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import {
  BOT_BRANDS,
  INSTALL_SCRIPT_PS,
  INSTALL_SCRIPT_SH,
  TTL_OPTIONS,
  buildBotPrompt,
  grantText,
  pairCommand,
  parseWakePaste,
  ttlOf,
  type BotBrand,
} from "../botConnect";
import { AgentMark } from "./AgentMark";
import { Dialog } from "./Dialog";
import { Group, Row } from "./Form";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";
import { RemoteAccess } from "./RemoteAccess";
import { botTeamOf, defaultBotProjects } from "../botAdmin";
import { Select } from "./Select";

export type WakeHistoryItem = {
  id: string;
  as_role?: string | null;
  intent: string;
  status_code?: number | null;
  latency_ms?: number | null;
  ok: number;
  error?: string | null;
  created_at: number;
};

export type WakeSummary = {
  url: string;
  allow_private?: boolean;
  has_auth_header?: boolean;
  as_role?: string;
  last_status?: number | null;
  last_error?: string | null;
  last_ring_at?: number | null;
  source?: "hub" | "local" | string;
};

export type WakeTicketResult = {
  bot_id: string;
  ticket: string;
  url: string;
  cli_command: string;
  expires_at: number;
  ttl_sec?: number;
  channel?: "hub" | "local" | "lan" | "local_fallback" | string;
  note?: string;
};

function wakeSettingsKey(summary?: WakeSummary | null) {
  return JSON.stringify([summary?.url, summary?.as_role || "", !!summary?.allow_private, !!summary?.has_auth_header]);
}

export type WakeStatusResult = {
  wake_configured: boolean;
  wake_summary?: WakeSummary | null;
  wake_history?: WakeHistoryItem[];
  ticket_active?: boolean;
  ticket_expires_at?: number | null;
};

export type BindingState =
  | "pending_claim"
  | "pending_confirm"
  | "awaiting_handshake"
  | "connected"
  | "broken"
  | "grant_expired"
  | "expired";

export type Binding = {
  id: string;
  space?: string | null;
  mode?: string;
  enabled: number;
  endpoint: string;
  peer?: string | null;
  peer_claimed?: boolean;
  sas?: string;
  seen?: number | null;
  expires?: number;
  expires_in_ms?: number;
  fingerprint?: string;
  device_slug?: string;
  all_projects?: number;
  remote_default?: number;
  allowed_agents?: string[] | null;
  max_runtime_mode?: "auto" | "supervised" | string;
  binding_state?: BindingState;
  binding_reason?: string | null;
  gateway_listening?: boolean;
  hub_verified?: boolean | null;
  active_project_count?: number;
  wake_configured?: boolean;
  wake_summary?: WakeSummary | null;
  pending_wake_summary?: WakeSummary | null;
  wake_history?: WakeHistoryItem[];
  wake_ticket_expires_at?: number | null;
  /** 密钥由团队 Hub 托管的远程 MCP 连接器 */
  hosted?: boolean;
  grant_ttl_ms?: number | null;
  grant_expires?: number | null;
  grant_expired?: boolean;
  profile: { name?: string; sub_roles?: string[] };
  projects: { id: string; remote: number }[];
};

export type AccountBotDevice = {
  device_id: string;
  device_slug: string;
  os?: string;
  online?: boolean;
  last_seen_at?: number;
  grant_version?: number;
};

export type AccountBot = {
  id: string;
  space: string;
  bot_pub_key?: string | null;
  fingerprint?: string | null;
  bot_name?: string;
  confirmed: boolean;
  authorized_locally: boolean;
  bot_last_seen_at?: number | null;
  hosted?: boolean;
  devices: AccountBotDevice[];
};

type InviteResult =
  | string
  | {
      id: string;
      command: string;
      mode: string;
      endpoint?: string;
      device_slug?: string;
      expires_at?: number;
    };

type VerifyResult = {
  ok: boolean;
  binding_state: BindingState;
  binding_reason?: string | null;
  gateway_listening?: boolean;
  hub_verified?: boolean | null;
  seen?: number | null;
};

type ConfirmResult = {
  ok?: boolean;
  id?: string;
  binding_state?: BindingState;
  wake_auto_configured?: boolean;
  wake_summary?: WakeSummary | null;
};

function isLikelyPrivateWakeUrl(raw: string): boolean {
  return /^https?:\/\/(127\.|localhost\b|\[::1\]|10\.|192\.168\.|100\.|172\.(1[6-9]|2\d|3[01])\.)/i.test(
    raw.trim(),
  );
}

type Timing = { task: string; frozen?: number; lease?: number };
type ChannelMode = "local" | "lan" | `relay:${string}`;
type RuntimeCap = "auto" | "supervised";
type WizardStep = "scope" | "command" | "confirm" | "verify";

const request = <T,>(action: string, data: object = {}) => invoke<T>("private_bot", { action, data });

function genWakeSecret(): string {
  const bytes = new Uint8Array(24);
  if (typeof crypto !== "undefined" && crypto.getRandomValues) {
    crypto.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i++) bytes[i] = Math.floor(Math.random() * 256);
  }
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

export function resolveBindingState(b: Binding): BindingState {
  if (b.binding_state) return b.binding_state;
  if (!b.enabled) {
    if (b.peer_claimed || b.peer || b.sas) return "pending_confirm";
    return "pending_claim";
  }
  return b.seen ? "connected" : "awaiting_handshake";
}

function formatCountdown(ms?: number): string {
  if (!ms || ms <= 0) return "即将过期";
  const totalSec = Math.ceil(ms / 1000);
  const min = Math.floor(totalSec / 60);
  const sec = totalSec % 60;
  return `${min}:${String(sec).padStart(2, "0")}`;
}

async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text);
    return true;
  } catch (e) {
    toastError(e);
    return false;
  }
}

export function useBotAccess(open: boolean) {
  const [bots, setBots] = useState<Binding[]>([]);
  useEffect(() => {
    if (open) {
      void request<Binding[]>("list")
        .then((list) => setBots((list ?? []).filter((b) => b.enabled === 1)))
        .catch(() => setBots([]));
    }
  }, [open]);
  return bots;
}

export function useBotTimes(active: boolean) {
  const [times, setTimes] = useState<Record<string, Timing>>({});
  useEffect(() => {
    if (!active) return;
    const refresh = () =>
      void request<Timing[]>("times")
        .then((list) => setTimes(Object.fromEntries(list.map((t) => [t.task, t]))))
        .catch(() => {});
    refresh();
    const timer = setInterval(refresh, 1000);
    return () => clearInterval(timer);
  }, [active]);
  return times;
}

function channelBadge(b: Binding, spaces: { id: string; name: string }[]): string | null {
  if (b.space) {
    const name = spaces.find((s) => s.id === b.space)?.name;
    const suffix = b.mode === "hub_v2" ? "双向加密邮局 v2" : "加密中继";
    return name ? `${name} · ${suffix}` : suffix;
  }
  if (b.endpoint && b.endpoint !== "127.0.0.1") {
    return `局域网 · ${b.endpoint}`;
  }
  return null;
}

function statusMeta(state: BindingState): { label: string; cls: string } {
  switch (state) {
    case "connected":
      return { label: "已连通", cls: "team-st-ok" };
    case "awaiting_handshake":
      return { label: "待首次连通", cls: "team-st-warn" };
    case "grant_expired":
      return { label: "授权已到期", cls: "team-st-danger" };
    case "broken":
      return { label: "连接异常", cls: "team-st-danger" };
    case "pending_confirm":
      return { label: "待输入确认码", cls: "team-st-warn" };
    case "pending_claim":
      return { label: "等待 Bot 连接", cls: "team-st-muted" };
    case "expired":
      return { label: "已过期", cls: "team-st-muted" };
  }
}

/** 是否允许开任务：「所有项目」看默认开关，指定项目看各自登记。 */
const canOpenTasks = (b: Binding) => (b.all_projects ? b.remote_default === 1 : b.projects.some((p) => !!p.remote));

type ScopeEditorProps = {
  projects: { id: string; name: string; local_path?: string | null }[];
  builtinAgents: { id: string; name: string }[];
  selected: string[];
  onSelectedChange: (ids: string[]) => void;
  all: boolean;
  onAllChange: (v: boolean) => void;
  remote: boolean;
  onRemoteChange: (v: boolean) => void;
  restrictAgents: boolean;
  onRestrictAgentsChange: (v: boolean) => void;
  allowedAgents: string[];
  onAllowedAgentsChange: (ids: string[]) => void;
  maxRuntimeMode: RuntimeCap;
  onMaxRuntimeModeChange: (v: RuntimeCap) => void;
};

function PermissionScopeEditor({
  projects,
  builtinAgents,
  selected,
  onSelectedChange,
  all,
  onAllChange,
  remote,
  onRemoteChange,
  restrictAgents,
  onRestrictAgentsChange,
  allowedAgents,
  onAllowedAgentsChange,
  maxRuntimeMode,
  onMaxRuntimeModeChange,
}: ScopeEditorProps) {
  const [filter, setFilter] = useState("");
  const allProjectIds = projects.map((p) => p.id);
  const allSelected = projects.length > 0 && selected.length === projects.length;
  const visibleProjects = useMemo(() => {
    const q = filter.trim().toLowerCase();
    if (!q) return projects;
    return projects.filter(
      (p) => p.name.toLowerCase().includes(q) || (p.local_path ?? "").toLowerCase().includes(q),
    );
  }, [projects, filter]);

  const toggleProject = (projectId: string, checked: boolean) => {
    onSelectedChange(
      checked ? (selected.includes(projectId) ? selected : [...selected, projectId]) : selected.filter((id) => id !== projectId),
    );
  };

  const toggleAgent = (agentId: string) => {
    onAllowedAgentsChange(
      allowedAgents.includes(agentId) ? allowedAgents.filter((id) => id !== agentId) : [...allowedAgents, agentId],
    );
  };

  return (
    <div className="bot-scope-editor">
      <div className="bot-proj-section">
        <div className="bot-proj-head">
          <div className="bot-proj-title">
            <span>可见项目白名单</span>
            <small>{all ? "Bot 可访问这台电脑登记的全部项目。" : "只勾选需要交给 Bot 的项目，未勾选的项目对 Bot 完全不可见。"}</small>
          </div>
          {!all && projects.length > 0 && (
            <div className="bot-proj-head-acts">
              <span className="bot-proj-count">
                已选 {selected.length} / {projects.length}
              </span>
              {projects.length > 1 && (
                <button
                  type="button"
                  className="btn ghost small"
                  onClick={() => onSelectedChange(allSelected ? [] : allProjectIds)}
                >
                  {allSelected ? "清空" : "全选"}
                </button>
              )}
            </div>
          )}
        </div>

        <Row label="授权所有项目" desc="不用逐个勾选，以后新增的项目也会自动包含">
          <input
            type="checkbox"
            className="switch"
            aria-label="授权所有项目"
            checked={all}
            onChange={(e) => onAllChange(e.target.checked)}
          />
        </Row>

        {!all && projects.length > 6 && (
          <input
            className="input"
            aria-label="筛选白名单项目"
            placeholder="按项目名或路径筛选…"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
          />
        )}

        {all ? null : projects.length === 0 ? (
          <div className="bot-proj-empty">还没有登记项目，请先到「设置 → 项目」添加本机代码仓库。</div>
        ) : (
          <div className="bot-proj-list" role="group" aria-label="允许访问的项目白名单">
            {visibleProjects.map((p) => {
              const checked = selected.includes(p.id);
              return (
                <label key={p.id} className={"bot-proj-item" + (checked ? " is-checked" : "")}>
                  <input
                    type="checkbox"
                    checked={checked}
                    onChange={(e) => toggleProject(p.id, e.target.checked)}
                  />
                  <span className="bot-proj-main">
                    <span className="bot-proj-name">{p.name}</span>
                    <span className="bot-proj-path" title={p.local_path ?? undefined}>
                      {p.local_path || "未绑定本机目录（仅可由你派活给 Bot）"}
                    </span>
                  </span>
                  {!p.local_path && remote && checked && <span className="pill team-st-muted">无本地目录</span>}
                </label>
              );
            })}
          </div>
        )}
      </div>

      <Row
        label="允许 Bot 在本机开任务"
        desc="打开后，Bot 可以在上面授权的项目里调用本机 Agent 干活。任务强制在独立副本运行，常规审批可由 Bot 代审（人不用盯），危险操作仍需桌面确认。"
      >
        <input
          className="switch"
          type="checkbox"
          aria-label="允许 Bot 在本机开任务"
          checked={remote}
          onChange={(e) => onRemoteChange(e.target.checked)}
        />
      </Row>

      {remote && (
        <div className="bot-iso-panel" data-testid="bot-iso-panel">
          <Row
            label="审批策略"
            desc="Bot 发起的本机任务绝不继承全局「全部允许」模式；常规操作可由 Bot 自动代审，危险操作始终锁定在桌面人工确认。"
          >
            <Select
              label="审批策略"
              value={maxRuntimeMode}
              onChange={(v) => onMaxRuntimeModeChange(v === "supervised" ? "supervised" : "auto")}
              options={[
                { value: "auto", label: "常规可代审，危险操作桌面确认（推荐）" },
                { value: "supervised", label: "每步触发审批，危险操作仅桌面确认（严格）" },
              ]}
            />
          </Row>

          {builtinAgents.length > 0 && (
            <div className="bot-iso-agents">
              <div className="bot-iso-agents-head">
                <div className="bot-proj-title">
                  <span>允许调用的本机 Agent</span>
                  <small>默认可使用本机已启用的内置编码 Agent，也可收窄为指定白名单。</small>
                </div>
                <div className="team-chips" role="radiogroup" aria-label="本机 Agent 范围">
                  <button
                    type="button"
                    className={"team-chip" + (!restrictAgents ? " on" : "")}
                    onClick={() => onRestrictAgentsChange(false)}
                  >
                    全部已启用
                  </button>
                  <button
                    type="button"
                    className={"team-chip" + (restrictAgents ? " on" : "")}
                    onClick={() => {
                      onRestrictAgentsChange(true);
                      if (allowedAgents.length === 0) {
                        onAllowedAgentsChange(builtinAgents.slice(0, 1).map((a) => a.id));
                      }
                    }}
                  >
                    仅指定 Agent
                  </button>
                </div>
              </div>
              {restrictAgents && (
                <div className="team-chips" role="group" aria-label="允许的本机 Agent 白名单">
                  {builtinAgents.map((a) => {
                    const active = allowedAgents.includes(a.id);
                    return (
                      <button
                        key={a.id}
                        type="button"
                        className={"team-chip" + (active ? " on" : "")}
                        aria-pressed={active}
                        onClick={() => toggleAgent(a.id)}
                      >
                        {a.name}
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}

function TtlField({ value, onChange }: { value: string; onChange: (v: string) => void }) {
  return (
    <div className="bot-ttl">
      <div className="bot-proj-title">
        <span>授权有效期</span>
        <small>到期后自动停止访问，可随时续期。</small>
      </div>
      <Select label="授权有效期" value={value} options={TTL_OPTIONS} onChange={onChange} />
    </div>
  );
}

function ConfirmationCodeInput({
  value,
  onChange,
  onSubmit,
  disabled,
}: {
  value: string;
  onChange: (digits: string) => void;
  onSubmit: () => void;
  disabled?: boolean;
}) {
  const refs = useRef<(HTMLInputElement | null)[]>([]);
  const digits = Array.from({ length: 6 }, (_, i) => value[i] ?? "");

  const setAt = (index: number, raw: string) => {
    const clean = raw.replace(/\D/g, "");
    if (!clean) {
      const next = digits.slice();
      next[index] = "";
      onChange(next.join(""));
      return;
    }
    if (clean.length > 1) {
      const pasted = clean.slice(0, 6);
      onChange(pasted);
      const focusIdx = Math.min(pasted.length, 5);
      refs.current[focusIdx]?.focus();
      return;
    }
    const next = digits.slice();
    next[index] = clean[0];
    const joined = next.join("").slice(0, 6);
    onChange(joined);
    if (index < 5) refs.current[index + 1]?.focus();
  };

  return (
    <div className="bot-code-grid" data-testid="bot-code-input">
      {digits.map((d, i) => (
        <input
          key={i}
          ref={(el) => {
            refs.current[i] = el;
          }}
          className="bot-code-cell"
          type="text"
          inputMode="numeric"
          autoComplete="one-time-code"
          maxLength={6}
          disabled={disabled}
          aria-label={`确认码第 ${i + 1} 位`}
          value={d}
          onChange={(e) => setAt(i, e.target.value)}
          onPaste={(e) => {
            const pasted = e.clipboardData.getData("text").replace(/\D/g, "").slice(0, 6);
            if (pasted) {
              e.preventDefault();
              onChange(pasted);
              refs.current[Math.min(pasted.length, 5)]?.focus();
            }
          }}
          onKeyDown={(e) => {
            if (e.key === "Backspace" && !digits[i] && i > 0) {
              refs.current[i - 1]?.focus();
            } else if (e.key === "ArrowLeft" && i > 0) {
              refs.current[i - 1]?.focus();
            } else if (e.key === "ArrowRight" && i < 5) {
              refs.current[i + 1]?.focus();
            } else if (e.key === "Enter" && value.length === 6) {
              onSubmit();
            }
          }}
        />
      ))}
    </div>
  );
}

type BotCliStatus = {
  installed: boolean;
  in_path?: boolean;
  path?: string | null;
  default_path?: string | null;
  version?: string | null;
  os?: string;
};

function detectWindowsHost(osHint?: string | null): boolean {
  const ds = typeof document !== "undefined" ? document.documentElement.dataset.os : "";
  const probe = osHint || ds;
  if (probe) return probe.toLowerCase().includes("win");
  if (typeof navigator === "undefined") return false;
  return /win/i.test(navigator.platform || navigator.userAgent || "");
}

export function PrivateBots() {
  const projects = useStore((s) => s.projects) ?? [];
  const spaces = useStore((s) => s.spaces) ?? [];
  const agents = useStore((s) => s.agents) ?? [];
  const isWinHost = detectWindowsHost();
  const teamSpaces = spaces.filter((s) => s.kind === "team");
  const botTeam = useStore(botTeamOf);
  const defaultChannel: ChannelMode = botTeam ? `relay:${botTeam}` : "local";
  const builtinAgents = useMemo(
    () =>
      agents
        .filter((a) => a.enabled && a.builtin && !a.id.startsWith("bot:"))
        .map((a) => ({ id: a.id, name: a.name || a.id })),
    [agents],
  );

  const [bindings, setBindings] = useState<Binding[]>([]);
  const [accountBots, setAccountBots] = useState<AccountBot[]>([]);
  const [deviceSlug, setDeviceSlug] = useState<string>("");
  const [cliStatus, setCliStatus] = useState<BotCliStatus | null>(null);
  const [cliInstalling, setCliInstalling] = useState(false);
  const [busy, setBusy] = useState(false);
  const [verifyingId, setVerifyingId] = useState<string | null>(null);
  const [expandedAdv, setExpandedAdv] = useState<Record<string, boolean>>({});
  const [wakeDialogBotId, setWakeDialogBotId] = useState<string | null>(null);
  const [renameBot, setRenameBot] = useState<Binding | null>(null);
  const [renameText, setRenameText] = useState("");
  const wakeDraftDirty = useRef(false);
  const wakeBaseline = useRef("");
  const [wakeConflict, setWakeConflict] = useState(false);
  const [wakeUrl, setWakeUrl] = useState("");
  const [wakeSecret, setWakeSecret] = useState("");
  const [wakeSecretVisible, setWakeSecretVisible] = useState(false);
  const [wakeAuth, setWakeAuth] = useState("");
  const [wakeAuthDirty, setWakeAuthDirty] = useState(false);
  const [wakeAuthVisible, setWakeAuthVisible] = useState(false);
  const [wakeRole, setWakeRole] = useState("");
  const [wakeAllowPrivate, setWakeAllowPrivate] = useState(false);
  const [wakeShowAdv, setWakeShowAdv] = useState(false);
  const [wakeShowLink, setWakeShowLink] = useState(false);
  const [wakeShowHist, setWakeShowHist] = useState(false);
  const [wakeTicket, setWakeTicket] = useState<WakeTicketResult | null>(null);
  const [wakeTicketDone, setWakeTicketDone] = useState(false);
  const [wakeTicketExpiresAt, setWakeTicketExpiresAt] = useState<number | null>(null);
  const [wakeShowCli, setWakeShowCli] = useState(false);
  const [wakeCopied, setWakeCopied] = useState<"url" | "cli" | "ticket" | "secret" | null>(null);
  const [wakeLiveSummary, setWakeLiveSummary] = useState<WakeSummary | null>(null);
  const [wakeLiveConfigured, setWakeLiveConfigured] = useState(false);
  const [wakeLiveHistory, setWakeLiveHistory] = useState<WakeHistoryItem[]>([]);

  // 「连接 Bot」三步向导弹窗状态
  const [wizardOpen, setWizardOpen] = useState(false);
  const [wizardStep, setWizardStep] = useState<WizardStep>("scope");
  const [wizSelected, setWizSelected] = useState<string[]>([]);
  const [wizAll, setWizAll] = useState(false);
  const [wizRemote, setWizRemote] = useState(false);
  const [wizRestrictAgents, setWizRestrictAgents] = useState(false);
  const [wizAllowedAgents, setWizAllowedAgents] = useState<string[]>([]);
  const [wizMaxMode, setWizMaxMode] = useState<RuntimeCap>("auto");
  const [wizTtl, setWizTtl] = useState("30");
  const [wizBrand, setWizBrand] = useState<BotBrand>("claude");
  const [wizChannel, setWizChannel] = useState<ChannelMode>("local");
  const [wizLanHost, setWizLanHost] = useState("");
  const [wizShowConn, setWizShowConn] = useState(false);
  const [wizBotId, setWizBotId] = useState<string | null>(null);
  const [wizCommand, setWizCommand] = useState("");
  const [wizExpiresAt, setWizExpiresAt] = useState<number>(0);
  const [wizCopyMode, setWizCopyMode] = useState<"prompt" | "cli">("prompt");
  const [wizShell, setWizShell] = useState<"unix" | "win">(() => (detectWindowsHost() ? "win" : "unix"));
  const [wizCopied, setWizCopied] = useState<"prompt" | "cli" | "verify" | null>(null);
  const [wizCode, setWizCode] = useState("");
  const [wizCodeError, setWizCodeError] = useState("");
  const [wizApplyPendingWake, setWizApplyPendingWake] = useState(true);
  const [wizWakeAutoConfigured, setWizWakeAutoConfigured] = useState(false);
  const [wizWakeSummary, setWizWakeSummary] = useState<WakeSummary | null>(null);
  const [wizVerifyState, setWizVerifyState] = useState<BindingState>("awaiting_handshake");
  const [wizVerifyReason, setWizVerifyReason] = useState<string | null>(null);
  const [nowTick, setNowTick] = useState(() => Date.now());

  // 独立「权限隔离」弹窗 & 第 2 台设备「配置权限并接入本机」弹窗
  const [permBot, setPermBot] = useState<Binding | null>(null);
  const [authBot, setAuthBot] = useState<AccountBot | null>(null);
  const [editSelected, setEditSelected] = useState<string[]>([]);
  const [editAll, setEditAll] = useState(false);
  const [editRemote, setEditRemote] = useState(false);
  const [editRestrictAgents, setEditRestrictAgents] = useState(false);
  const [editAllowedAgents, setEditAllowedAgents] = useState<string[]>([]);
  const [editMaxMode, setEditMaxMode] = useState<RuntimeCap>("auto");
  const [editTtl, setEditTtl] = useState("30");

  const refresh = async () => {
    const list = await request<Binding[]>("list");
    // 旧版为未命名 Bot 存的默认名，统一显示为 Bot
    const safeList = (list ?? []).map((b) =>
      b.profile?.name === "私人 Bot" ? { ...b, profile: { ...b.profile, name: "Bot" } } : b,
    );
    setBindings(safeList);
    const info = await request<{ device_slug?: string }>("device_info").catch(() => null);
    if (info?.device_slug) setDeviceSlug(info.device_slug);
    if (teamSpaces.length > 0) {
      const results = await Promise.all(
        teamSpaces.map((sp) =>
          request<AccountBot[]>("account_bots", { space: sp.id }).catch(() => [] as AccountBot[]),
        ),
      );
      setAccountBots(results.flat().filter((b) => b && b.confirmed && b.bot_pub_key));
    }
    return safeList;
  };

  const refreshCliStatus = async () => {
    const res = await request<BotCliStatus>("cli-status").catch(() => null);
    if (res && typeof res === "object" && typeof res.installed === "boolean") {
      setCliStatus(res);
    }
  };

  useEffect(() => {
    void refreshCliStatus();
  }, []);

  useEffect(() => {
    if (cliStatus?.os) setWizShell(detectWindowsHost(cliStatus.os) ? "win" : "unix");
  }, [cliStatus?.os]);

  const installBotCli = async () => {
    if (cliInstalling) return;
    setCliInstalling(true);
    try {
      const res = await request<{ version?: string | null; path?: string; path_updated?: boolean }>("cli-install");
      await refreshCliStatus();
      const ver = res?.version ? ` v${res.version.replace(/^v/, "")}` : "";
      const note =
        res?.path_updated || isWinHost
          ? "已写入用户 PATH，新开终端窗口即可直接运行 miaomo-bot"
          : res?.path || undefined;
      toast(`miaomo-bot${ver} 已安装`, note, "success");
    } catch (e) {
      toastError(e, "安装 miaomo-bot 失败");
    } finally {
      setCliInstalling(false);
    }
  };

  useEffect(() => {
    void refresh().catch(() => {});
    const intervalMs = wizardOpen && (wizardStep === "command" || wizardStep === "verify") ? 1500 : 3000;
    const timer = setInterval(() => {
      setNowTick(Date.now());
      void refresh().catch(() => {});
    }, intervalMs);
    return () => clearInterval(timer);
  }, [teamSpaces.length, wizardOpen, wizardStep]);

  // 当向导处于等待命令阶段，检测到目标 Bot 已完成 pair/claim 时自动跳转至确认码步骤
  const activeWizBinding = useMemo(
    () => (wizBotId ? bindings.find((b) => b.id === wizBotId) ?? null : null),
    [bindings, wizBotId],
  );

  useEffect(() => {
    if (!wizardOpen || !activeWizBinding) return;
    const st = resolveBindingState(activeWizBinding);
    if (wizardStep === "command" && st === "pending_confirm") {
      setWizardStep("confirm");
      setWizCode("");
      setWizCodeError("");
    } else if (wizardStep === "verify") {
      setWizVerifyState(st);
      setWizVerifyReason(activeWizBinding.binding_reason ?? null);
    }
  }, [wizardOpen, wizardStep, activeWizBinding]);

  // 确认成功后，在 Step 4 自动触发一次真实校验（并随轮询刷新）
  useEffect(() => {
    if (!wizardOpen || wizardStep !== "verify" || !wizBotId) return;
    let cancelled = false;
    const probe = async () => {
      try {
        const res = await request<VerifyResult>("verify", { id: wizBotId });
        if (!cancelled && res) {
          setWizVerifyState(res.binding_state);
          setWizVerifyReason(res.binding_reason ?? null);
          if (res.binding_state === "connected") {
            void refresh().catch(() => {});
          }
        }
      } catch {
        // 静默重试
      }
    };
    void probe();
    const timer = setInterval(() => void probe(), 2500);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [wizardOpen, wizardStep, wizBotId]);

  const boundBots = useMemo(() => bindings.filter((b) => b.enabled === 1), [bindings]);
  const pendingInvites = useMemo(
    () =>
      bindings.filter((b) => {
        if (b.enabled === 1) return false;
        const st = resolveBindingState(b);
        return st === "pending_claim" || st === "pending_confirm";
      }),
    [bindings],
  );
  const pendingAccountBots = useMemo(
    () => accountBots.filter((ab) => !ab.authorized_locally),
    [accountBots],
  );

  const markCopied = (kind: "prompt" | "cli" | "verify") => {
    setWizCopied(kind);
    setTimeout(() => setWizCopied((cur) => (cur === kind ? null : cur)), 2000);
  };

  async function defaultSelection(space: string | null) {
    if (!space) return [];
    try {
      const visible = await api.hub<{ projects: {id: string}[] }>("GET", "/api/projects", undefined, space);
      return defaultBotProjects(projects, space, visible.projects);
    } catch {
      toast("无法获取项目权限", "未默认选择任何项目，请核对授权范围", "warn");
      return [];
    }
  }

  const openConnectWizard = async () => {
    setWizSelected(await defaultSelection(botTeam));
    setWizAll(false);
    setWizRemote(false);
    setWizRestrictAgents(false);
    setWizAllowedAgents([]);
    setWizMaxMode("auto");
    setWizTtl("30");
    setWizChannel(defaultChannel);
    setWizLanHost("");
    setWizShowConn(false);
    setWizBotId(null);
    setWizCommand("");
    setWizExpiresAt(0);
    setWizCopyMode("prompt");
    setWizCopied(null);
    setWizCode("");
    setWizCodeError("");
    setWizApplyPendingWake(true);
    setWizWakeAutoConfigured(false);
    setWizWakeSummary(null);
    setWizVerifyState("awaiting_handshake");
    setWizVerifyReason(null);
    setWizardStep("scope");
    setWizardOpen(true);
  };

  const resumePendingConfirm = (b: Binding) => {
    setWizBotId(b.id);
    setWizSelected(b.projects.map((p) => p.id));
    setWizAll(!!b.all_projects);
    setWizRemote(canOpenTasks(b));
    setWizMaxMode(b.max_runtime_mode === "supervised" ? "supervised" : "auto");
    setWizAllowedAgents(b.allowed_agents ?? []);
    setWizRestrictAgents(Boolean(b.allowed_agents && b.allowed_agents.length > 0));
    setWizCode("");
    setWizCodeError("");
    setWizApplyPendingWake(true);
    setWizWakeAutoConfigured(false);
    setWizWakeSummary(null);
    setWizardStep(resolveBindingState(b) === "pending_confirm" ? "confirm" : "command");
    setWizardOpen(true);
  };

  async function generateInvite(replaceOldId?: string) {
    if (!wizAll && wizSelected.length === 0) {
      toast("请先勾选项目白名单", "至少选择一个允许 Bot 接触的项目", "warn");
      return;
    }
    if (wizRestrictAgents && wizAllowedAgents.length === 0) {
      toast("请至少选择一个本机 Agent", "或者切换为「全部已启用」", "warn");
      return;
    }
    const isRelay = wizChannel.startsWith("relay:");
    const space = isRelay ? wizChannel.slice("relay:".length) : null;
    const host = wizChannel === "lan" ? wizLanHost.trim() : "127.0.0.1";
    if (wizChannel === "lan" && !host) {
      toast("请填写局域网地址", "输入这台电脑的局域网或 Tailscale IPv4 地址", "warn");
      return;
    }
    setBusy(true);
    try {
      if (replaceOldId) {
        await request("cancel_invite", { id: replaceOldId }).catch(() => {});
      }
      const res = await request<InviteResult>("invite", {
        projects: wizAll ? [] : wizSelected,
        all_projects: wizAll,
        remote: wizRemote,
        allowed_agents: wizRemote && wizRestrictAgents ? wizAllowedAgents : null,
        max_runtime_mode: wizRemote ? wizMaxMode : "auto",
        ttl_days: Number(wizTtl),
        host,
        space,
      });
      if (typeof res === "string") {
        setWizCommand(res);
        setWizExpiresAt(Date.now() + 900_000);
        const refreshed = await refresh();
        const latestPending = refreshed.find((x) => x.enabled === 0);
        if (latestPending) setWizBotId(latestPending.id);
      } else {
        setWizBotId(res.id);
        setWizCommand(res.command);
        setWizExpiresAt(res.expires_at ?? Date.now() + 900_000);
        await refresh();
      }
      setWizardStep("command");
      setWizCopied(null);
    } catch (e) {
      // Hub 连不上或版本过旧时，展开连接方式方便改用直连
      setWizShowConn(true);
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function cancelInvite(id: string, closeModal = false) {
    setBusy(true);
    try {
      await request("cancel_invite", { id });
      if (closeModal) {
        setWizardOpen(false);
        setWizBotId(null);
        setWizCommand("");
      }
      toast("已取消配对邀请", "未完成记录已清理", "info");
      await refresh();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function submitConfirmCode() {
    if (!wizBotId) return;
    const digits = wizCode.replace(/\D/g, "");
    if (digits.length !== 6) {
      setWizCodeError("请输入完整的 6 位数字确认码");
      return;
    }
    setBusy(true);
    setWizCodeError("");
    try {
      const res = await request<ConfirmResult>("confirm", {
        id: wizBotId,
        code: digits,
        sas: digits,
        apply_pending_wake: wizApplyPendingWake,
      });
      const wakeAuto = Boolean(res?.wake_auto_configured);
      setWizWakeAutoConfigured(wakeAuto);
      setWizWakeSummary(res?.wake_summary ?? activeWizBinding?.pending_wake_summary ?? null);
      toast(
        "确认码验证通过",
        wakeAuto ? "通知唤醒已随配对自动启用，正在等待 Bot 首次连通校验" : "正在等待 Bot 完成首次真实连通校验",
        "success",
      );
      setWizVerifyState("awaiting_handshake");
      setWizVerifyReason(null);
      setWizardStep("verify");
      await refresh();
      await actions.refreshAgents();
    } catch (e) {
      setWizCodeError(String(e instanceof Error ? e.message : e).replace(/^Error:\s*/, ""));
    } finally {
      setBusy(false);
    }
  }

  async function verifyBinding(b: Binding) {
    setVerifyingId(b.id);
    try {
      const res = await request<VerifyResult>("verify", { id: b.id });
      await refresh();
      if (res.binding_state === "connected") {
        toast("真实连通校验通过", `「${b.profile.name || "Bot"}」通道正常且已验证认证活跃`, "success");
      } else if (res.binding_state === "awaiting_handshake") {
        toast(
          "尚未收到 Bot 首次握手",
          "请先在 Bot 端运行 miaomo-bot auth status，再点击「验证连接」",
          "warn",
        );
      } else {
        toast("检测到连接异常", res.binding_reason || "请检查网关、Hub 状态或清理无效绑定", "warn");
      }
    } catch (e) {
      toastError(e);
    } finally {
      setVerifyingId(null);
    }
  }

  const openPermDialog = (b: Binding) => {
    setPermBot(b);
    setEditSelected(b.projects.map((p) => p.id));
    setEditAll(!!b.all_projects);
    setEditRemote(canOpenTasks(b));
    const hasRestricted = Boolean(b.allowed_agents && b.allowed_agents.length > 0);
    setEditRestrictAgents(hasRestricted);
    setEditAllowedAgents(b.allowed_agents ?? []);
    setEditMaxMode(b.max_runtime_mode === "supervised" ? "supervised" : "auto");
    setEditTtl(ttlOf(b.grant_ttl_ms));
  };

  const openAuthorizeDialog = async (ab: AccountBot) => {
    const defaults = await defaultSelection(ab.space);
    setAuthBot(ab);
    setEditSelected(defaults);
    setEditAll(false);
    setEditRemote(ab.hosted === true);
    setEditRestrictAgents(false);
    setEditAllowedAgents([]);
    setEditMaxMode(ab.hosted ? "supervised" : "auto");
    setEditTtl("30");
  };

  async function savePermissions() {
    if (!permBot) return;
    if (!editAll && editSelected.length === 0) {
      toast("请至少保留一个白名单项目", "如需彻底收回访问，请点「吊销」或「停用本机」", "warn");
      return;
    }
    if (editRemote && editRestrictAgents && editAllowedAgents.length === 0) {
      toast("请至少选择一个允许调用的本机 Agent", "", "warn");
      return;
    }
    setBusy(true);
    try {
      await request("permissions", {
        id: permBot.id,
        projects: editAll ? [] : editSelected,
        all_projects: editAll,
        remote: editRemote,
        allowed_agents: editRemote && editRestrictAgents ? editAllowedAgents : null,
        max_runtime_mode: editRemote ? editMaxMode : "auto",
      });
      // 只有改了有效期才重新计时，避免顺手保存变成续期
      if (editTtl !== ttlOf(permBot.grant_ttl_ms)) await request("set_ttl", { id: permBot.id, ttl_days: Number(editTtl) });
      toast("权限隔离已更新", "新白名单与审批策略已立即生效，越界任务已自动收敛", "success");
      setPermBot(null);
      await refresh();
      await actions.refreshAgents();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function renewGrant(b: Binding) {
    setBusy(true);
    try {
      await request("set_ttl", { id: b.id, ttl_days: Number(ttlOf(b.grant_ttl_ms)) });
      toast("已续期", `「${b.profile.name || "Bot"}」从现在起重新计时 ${ttlOf(b.grant_ttl_ms)} 天`, "success");
      await refresh();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function confirmAuthorizeExisting() {
    if (!authBot) return;
    if (!editAll && editSelected.length === 0) {
      toast("请先勾选项目白名单", "最小权限原则：请明确选择允许该 Bot 访问的本机项目", "warn");
      return;
    }
    if (editRemote && editRestrictAgents && editAllowedAgents.length === 0) {
      toast("请至少选择一个允许调用的本机 Agent", "", "warn");
      return;
    }
    setBusy(true);
    try {
      await request("authorize_local", {
        id: authBot.id,
        space: authBot.space,
        bot_pub_key: authBot.bot_pub_key,
        bot_name: authBot.bot_name || "Bot",
        bot_last_seen_at: authBot.bot_last_seen_at ?? null,
        projects: editAll ? [] : editSelected,
        all_projects: editAll,
        remote: editRemote,
        allowed_agents: editRemote && editRestrictAgents ? editAllowedAgents : null,
        max_runtime_mode: editRemote ? editMaxMode : "auto",
        ttl_days: Number(editTtl),
        hosted: authBot.hosted === true,
      });
      toast("已授权控制本机", `「${authBot.bot_name || "Bot"}」已按授权范围接入本机`, "success");
      setAuthBot(null);
      await refresh();
      await actions.refreshAgents();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  const wakeDialogBot = useMemo(
    () => (wakeDialogBotId ? bindings.find((b) => b.id === wakeDialogBotId) ?? null : null),
    [bindings, wakeDialogBotId],
  );

  // 唤醒配置弹窗打开时定时轮询状态，自动感知浏览器提交一次性链接后的即时生效
  useEffect(() => {
    if (!wakeDialogBotId || busy) return;
    let cancelled = false;
    let polling = false;
    const pollWake = async () => {
      if (polling) return;
      polling = true;
      try {
        const res = await request<WakeStatusResult>("wake_status", { id: wakeDialogBotId });
        if (cancelled || !res || typeof res !== "object") return;
        if (wakeDialogBot?.mode === "hub_v2" && res.wake_summary !== undefined) {
          const key = wakeSettingsKey(res.wake_summary);
          const changed = key !== wakeBaseline.current;
          setWakeConflict(changed && wakeDraftDirty.current);
          if (changed && !wakeDraftDirty.current) {
            wakeBaseline.current = key;
            setWakeUrl(res.wake_summary?.url ?? "");
            setWakeRole(res.wake_summary?.as_role ?? "");
            setWakeAllowPrivate(!!res.wake_summary?.allow_private);
            setWakeSecret(res.wake_summary ? "" : genWakeSecret());
            setWakeAuth("");
            setWakeAuthDirty(false);
          }
        }
        if (typeof res.wake_configured === "boolean") setWakeLiveConfigured(res.wake_configured);
        if (res.wake_summary !== undefined) setWakeLiveSummary(res.wake_summary ?? null);
        if (Array.isArray(res.wake_history)) setWakeLiveHistory(res.wake_history);
        if (res.ticket_expires_at !== undefined) setWakeTicketExpiresAt(res.ticket_expires_at ?? null);
        if (
          wakeTicket &&
          !wakeTicketDone &&
          wakeTicket.bot_id === wakeDialogBotId &&
          wakeTicket.expires_at > Date.now() && // 自然过期不算已填写
          !res.ticket_active &&
          res.wake_configured
        ) {
          setWakeTicketDone(true);
          wakeDraftDirty.current = false;
          wakeBaseline.current = wakeSettingsKey(res.wake_summary);
          setWakeConflict(false);
          // 同步网页填写的结果，避免再次保存时用旧地址覆盖
          setWakeUrl(res.wake_summary?.url ?? "");
          setWakeRole(res.wake_summary?.as_role ?? "");
          setWakeAllowPrivate(Boolean(res.wake_summary?.allow_private));
          setWakeSecret("");
          setWakeAuth("");
          setWakeAuthDirty(false);
          void refresh().catch(() => {});
        }
      } catch {
        // 静默重试
      } finally {
        polling = false;
      }
    };
    void pollWake();
    const timer = setInterval(() => {
      setNowTick(Date.now());
      void pollWake();
    }, 2000);
    return () => {
      cancelled = true;
      clearInterval(timer);
    };
  }, [wakeDialogBotId, wakeDialogBot?.mode, wakeTicket, wakeTicketDone, busy]);

  const markWakeCopied = (kind: "url" | "cli" | "ticket" | "secret") => {
    setWakeCopied(kind);
    setTimeout(() => setWakeCopied((cur) => (cur === kind ? null : cur)), 2000);
  };

  async function saveRename() {
    const name = renameText.trim();
    if (!renameBot || !name) return;
    setBusy(true);
    try {
      await request("rename", { id: renameBot.id, name });
      toast("已改名", renameBot.mode === "hub_v2" ? "你的其他设备会自动同步" : "", "success");
      setRenameBot(null);
      await refresh();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  const openWakeDialog = (b: Binding, expandLink = false) => {
    wakeDraftDirty.current = false;
    wakeBaseline.current = wakeSettingsKey(b.wake_summary);
    setWakeConflict(false);
    setWakeDialogBotId(b.id);
    setWakeUrl(b.wake_summary?.url ?? "");
    // 已配置时默认留空（保存时自动沿用旧密钥）；未配置时预生成 48 位密钥供展开高级项时随时复制
    setWakeSecret(b.wake_configured ? "" : genWakeSecret());
    setWakeSecretVisible(false);
    setWakeAuthVisible(false);
    setWakeAuth("");
    setWakeAuthDirty(false);
    setWakeRole(b.wake_summary?.as_role ?? "");
    setWakeAllowPrivate(Boolean(b.wake_summary?.allow_private));
    setWakeShowAdv(false);
    setWakeShowLink(expandLink);
    setWakeShowHist(false);
    setWakeLiveConfigured(Boolean(b.wake_configured));
    setWakeLiveSummary(b.wake_summary ?? null);
    setWakeLiveHistory(b.wake_history ?? []);
    setWakeTicketExpiresAt(b.wake_ticket_expires_at ?? null);
    setWakeShowCli(false);
    if (wakeTicket?.bot_id !== b.id) {
      setWakeTicket(null);
      setWakeTicketDone(false);
    }
  };

  async function generateWakeTicket(b: Binding) {
    setBusy(true);
    try {
      const res = await request<WakeTicketResult>("wake_ticket", { id: b.id });
      setWakeTicket(res);
      setWakeTicketDone(false);
      setWakeTicketExpiresAt(res.expires_at ?? Date.now() + 1_800_000);
      setWakeShowLink(true);
      setNowTick(Date.now());
      toast("已生成一次性唤醒链接", "30 分钟内有效，提交 Webhook 后立即失效", "success");
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function revokeWakeTicket(b: Binding) {
    setBusy(true);
    try {
      await request("wake_ticket_revoke", { id: b.id });
      setWakeTicket(null);
      setWakeTicketDone(false);
      setWakeTicketExpiresAt(null);
      toast("已作废一次性链接", "旧链接已立即失效", "success");
      await refresh();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function saveWakeConfig(b: Binding) {
    const trimmedUrl = wakeUrl.trim();
    if (!trimmedUrl) {
      toast("请填写唤醒地址", "输入 Webhook URL（支持本机/Tailscale 或公网 HTTPS）", "warn");
      return;
    }
    const trimmedSecret = wakeSecret.trim();
    if (trimmedSecret.length > 0 && trimmedSecret.length < 16) {
      toast("签名密钥过短", "自定义签名密钥至少需要 16 位字符，或留空由系统自动管理", "warn");
      return;
    }
    const keepExistingAuth = Boolean(wakeLiveSummary?.has_auth_header && !wakeAuthDirty);
    const effectiveAllowPrivate = wakeAllowPrivate || isLikelyPrivateWakeUrl(trimmedUrl);
    setBusy(true);
    try {
      await request("wake_config", {
        id: b.id,
        url: trimmedUrl,
        secret: trimmedSecret || null,
        auth_header: keepExistingAuth ? null : wakeAuth.trim() || null,
        keep_existing_auth: keepExistingAuth,
        as_role: wakeRole.trim(),
        allow_private: effectiveAllowPrivate,
      });
      wakeDraftDirty.current = false;
      wakeBaseline.current = "";
      setWakeAllowPrivate(effectiveAllowPrivate);
      setWakeLiveConfigured(true);
      setWakeLiveSummary({
        url: trimmedUrl,
        allow_private: effectiveAllowPrivate,
        has_auth_header: keepExistingAuth ? true : Boolean(wakeAuth.trim()),
        as_role: wakeRole.trim(),
      });
      setWakeSecret("");
      setWakeAuth("");
      setWakeAuthVisible(false);
      setWakeAuthDirty(false);
      try {
        const ms = await request<number>("test", { id: b.id });
        toast("唤醒配置已保存", `测试已送达，耗时 ${String(ms)} ms`, "success");
      } catch (e) {
        toast("已保存，但测试未送达", String(e), "warn");
      }
      await refresh();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function deleteWakeConfig(b: Binding) {
    const ok = await confirmDialog(
      "清除唤醒配置？",
      (b.mode === "hub_v2" ? "这会同时清除所有设备共用的配置。" : "") +
      "会移除当前 Bot 的 Webhook 唤醒地址与签名密钥；之后收到新消息时不再主动推送唤醒，可随时重新配置。",
      { danger: true, okText: "确认清除" },
    );
    if (!ok) return;
    setBusy(true);
    try {
      await request("wake_delete", { id: b.id });
      wakeDraftDirty.current = false;
      wakeBaseline.current = "";
      setWakeConflict(false);
      setWakeLiveConfigured(false);
      setWakeLiveSummary(null);
      setWakeUrl("");
      setWakeAuth("");
      setWakeRole("");
      toast("已清除唤醒配置", "", "success");
      await refresh();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  async function runCardAction(action: "revoke" | "ungrant_local" | "test" | "reset", b: Binding) {
    if (action === "revoke") {
      const ok = await confirmDialog(
        b.mode === "hub_v2" ? "全局吊销这个 Bot？" : "吊销这个 Bot？",
        b.mode === "hub_v2"
          ? "会从你的账号彻底删除这个 Bot，并通知名下所有在线设备立即断开连接、终止未完成任务。"
          : "会立即断开连接、停止该 Bot 尚未完成的任务（包含它在本机发起的任务）并删除授权，之后如需使用要重新配对。",
        { danger: true, okText: b.mode === "hub_v2" ? "全局吊销" : "确认吊销" },
      );
      if (!ok) return;
    }
    if (action === "ungrant_local") {
      const ok = await confirmDialog(
        "仅停用本机访问？",
        "只会收回这个 Bot 对当前电脑的授权并停止本机未完任务，不影响它继续控制你名下的其他电脑。",
      );
      if (!ok) return;
    }
    if (action === "reset") {
      if (
        !b.space ||
        !(await confirmDialog(
          "重置加密通道",
          "会清空旧的中继信箱和未读消息，终止未完成任务，并打开新配对向导生成新的配对命令。",
        ))
      ) {
        return;
      }
    }
    setBusy(true);
    try {
      if (action === "reset") {
        await request("revoke", { id: b.id });
        setWizSelected(b.projects.map((p) => p.id));
        setWizAll(!!b.all_projects);
    setWizRemote(canOpenTasks(b));
        setWizMaxMode(b.max_runtime_mode === "supervised" ? "supervised" : "auto");
        setWizAllowedAgents(b.allowed_agents ?? []);
        setWizRestrictAgents(Boolean(b.allowed_agents && b.allowed_agents.length > 0));
        setWizChannel(b.space ? `relay:${b.space}` : "local");
        setWizardStep("scope");
        setWizardOpen(true);
        await refresh();
        await actions.refreshAgents();
        return;
      }
      const res = await request<string>(action, { id: b.id });
      if (action === "test") {
        toast("唤醒测试已送达", `${String(res)} ms`, "success");
      } else if (action === "ungrant_local") {
        toast("已停用本机访问", "其他设备的授权保持不变", "success");
      } else if (action === "revoke") {
        toast("已吊销 Bot", "连接已断开，权限已收回", "success");
      }
      await refresh();
      await actions.refreshAgents();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  const hubChannel = wizChannel.startsWith("relay:") ? wizChannel : defaultChannel;
  const connOptions = [
    ...(hubChannel.startsWith("relay:") ? [{ value: hubChannel, label: "团队 Hub" }] : []),
    { value: "local", label: "本机直连" },
    { value: "lan", label: "局域网或 Tailscale" },
  ];

  const wizardPromptText = wizCommand ? buildBotPrompt(wizCommand, wizBrand, deviceSlug || undefined) : "";
  const wizardCliText = wizCommand ? pairCommand(wizCommand, wizBrand, wizShell === "win") : "";
  const wizardRemainingMs = wizExpiresAt > 0 ? Math.max(0, wizExpiresAt - nowTick) : activeWizBinding?.expires_in_ms;
  const stepIndex = wizardStep === "scope" ? 1 : wizardStep === "command" ? 2 : 3;
  const cliIsWindows = cliStatus?.os ? cliStatus.os.toLowerCase().includes("win") : isWinHost;
  const manualInstallCmd = cliIsWindows ? INSTALL_SCRIPT_PS : INSTALL_SCRIPT_SH;

  return (
    <div className="bot-page">
      <div className="bot-hero-bar">
        <div className="bot-hero-meta">
          <span className="bot-hero-title">绑定 Bot</span>
          <span className="bot-hero-sub">
            {deviceSlug ? (
              <>
                本机寻址标识 <code className="bot-dev-slug">{deviceSlug}</code> · 多设备路由{" "}
                <code>{deviceSlug}/&lt;项目名&gt;</code>
              </>
            ) : (
              "仅你本人可用 · 端到端加密 · 严格项目白名单、支持代审批与独立工作区"
            )}
          </span>
        </div>
        <button type="button" className="btn primary small" disabled={busy} onClick={openConnectWizard}>
          <Icon name="plus" size={14} />
          <span>连接 Bot</span>
        </button>
      </div>

      {cliStatus && !cliStatus.installed && (
        <div className="banner warn" data-testid="bot-cli-missing-banner" role="status">
          <Icon name="alert" size={14} />
          <span className="banner-t">
            本机尚未安装 <code>miaomo-bot</code> CLI。
            {cliIsWindows
              ? "安装后会自动放到 %LOCALAPPDATA%\\miaomo-bot 并加入用户 PATH，便于本机 Bot 与群聊收发。"
              : "安装后放到 ~/.local/bin，便于本机 Bot 配对、收信与群聊。"}
          </span>
          <button type="button" className="btn small primary" disabled={cliInstalling} onClick={() => void installBotCli()}>
            {cliInstalling ? (
              <>
                <span className="spin" />
                安装中…
              </>
            ) : (
              "一键安装 miaomo-bot"
            )}
          </button>
          <button
            type="button"
            className="btn small"
            onClick={() =>
              void copyText(manualInstallCmd).then((ok) => {
                if (ok) {
                  toast(
                    "已复制安装命令",
                    cliIsWindows ? "在 PowerShell 中粘贴运行即可安装" : "在终端粘贴运行即可安装",
                    "success",
                  );
                }
              })
            }
          >
            复制安装命令
          </button>
        </div>
      )}

      {pendingInvites.length > 0 && (
        <Group
          title="待完成的配对请求"
          note="尚未完成 6 位确认码核验的配对会停留在下方，不会进入「已绑定的 Bot」列表；15 分钟后自动过期清理。"
        >
          {pendingInvites.map((p) => {
            const st = resolveBindingState(p);
            const isConfirm = st === "pending_confirm";
            const badge = statusMeta(st);
            return (
              <div key={p.id} className="bot-card bot-pending-card" data-testid={`bot-pending-${p.id}`}>
                <div className="bot-card-head">
                  <div className="bot-card-title">
                    <AgentMark engine="bot:pending" name={isConfirm ? p.profile.name : ""} />
                    <span className="bot-card-name">
                      {isConfirm ? p.profile.name || "外部 Bot" : "等待 Bot 执行配对命令"}
                    </span>
                    <span className={"pill " + badge.cls}>{badge.label}</span>
                    {p.fingerprint && <span className="pill">指纹 {p.fingerprint}</span>}
                    {typeof p.expires_in_ms === "number" && (
                      <span className="pill team-st-muted">剩余 {formatCountdown(p.expires_in_ms)}</span>
                    )}
                  </div>
                  <div className="bot-card-acts">
                    <button
                      type="button"
                      className={"btn small" + (isConfirm ? " primary" : "")}
                      disabled={busy}
                      onClick={() => resumePendingConfirm(p)}
                    >
                      {isConfirm ? "输入 6 位确认码" : "查看配对状态"}
                    </button>
                    <button
                      type="button"
                      className="btn ghost small"
                      disabled={busy}
                      onClick={() => void cancelInvite(p.id)}
                    >
                      取消配对
                    </button>
                  </div>
                </div>
                <div className="bot-perm-meta">
                  <span>
                    {isConfirm
                      ? "Bot 已建立加密身份，请输入 Bot 端显示的 6 位确认码完成绑定。"
                      : "Bot 尚未运行配对命令。如果已丢失命令，可取消后重新点「连接 Bot」。"}
                  </span>
                </div>
              </div>
            );
          })}
        </Group>
      )}

      {pendingAccountBots.length > 0 && (
        <Group
          title="同账号其他设备已绑定的 Bot"
          note="首台设备完成配对后，其余电脑无需再在 Bot 端运行配对命令；核对指纹后点「配置权限并接入本机」，明确勾选本机项目白名单即可接入。"
        >
          {pendingAccountBots.map((ab) => (
            <div key={`${ab.space}:${ab.id}`} className="bot-card" data-testid={`account-bot-${ab.id}`}>
              <div className="bot-card-head">
                <div className="bot-card-title">
                  <AgentMark engine={`bot:${ab.id}`} name={ab.bot_name} />
                  <span className="bot-card-name">{ab.bot_name || "Bot"}</span>
                  {ab.fingerprint && <span className="pill">指纹 {ab.fingerprint}</span>}
                  {ab.devices.map((d) => (
                    <span key={d.device_id} className={"pill " + (d.online ? "team-st-ok" : "team-st-muted")}>
                      {d.device_slug} · {d.online ? "在线" : "离线"}
                    </span>
                  ))}
                </div>
                <div className="bot-card-acts">
                  <button
                    type="button"
                    className="btn primary small"
                    disabled={busy}
                    onClick={() => openAuthorizeDialog(ab)}
                  >
                    配置权限并接入本机
                  </button>
                </div>
              </div>
              <div className="bot-perm-meta">
                <span>已在 {ab.devices.length} 台设备授权 · 0 次 CLI 操作 · 按本机白名单独立隔离</span>
              </div>
            </div>
          ))}
        </Group>
      )}

      <Group
        title="已绑定的 Bot"
        note="仅展示已通过 6 位确认码授权的 Bot，并真实校验通道与握手状态；绝不将未握手或失效记录误报为「已连通」。"
      >
        {boundBots.length === 0 ? (
          <div className="bot-empty-card" data-testid="bot-empty-state">
            <div className="bot-empty-title">还没有绑定 Bot</div>
            <p className="bot-empty-desc">点右上角「连接 Bot」开始接入。</p>
          </div>
        ) : (
          boundBots.map((b) => {
            const st = resolveBindingState(b);
            const badge = statusMeta(st);
            const canOpenLocal = canOpenTasks(b);
            const projNames = b.projects
              .map((p) => projects.find((x) => x.id === p.id)?.name)
              .filter((n): n is string => Boolean(n));
            const extraChannel = channelBadge(b, teamSpaces);
            const advOpen = !!expandedAdv[b.id];
            const isHubV2 = b.mode === "hub_v2";
            const matchedAccount = accountBots.find((ab) => ab.id === b.id);
            const isVerifying = verifyingId === b.id;
            const agentScopeText =
              b.allowed_agents && b.allowed_agents.length > 0
                ? `仅限 ${b.allowed_agents.join("、")}`
                : "全部已启用内置 Agent";
            const approvalText =
              b.max_runtime_mode === "supervised" ? "每步审批 · 危险仅桌面确认" : "常规可代审 · 危险桌面确认";

            return (
              <div key={b.id} className="bot-card" data-testid={`bot-card-${b.id}`}>
                <div className="bot-card-head">
                  <div className="bot-card-title">
                    <AgentMark engine={`bot:${b.id}`} name={b.profile.name} />
                    <span className="bot-card-name">{b.profile.name || "Bot"}</span>
                    <button
                      type="button"
                      className="btn ghost small"
                      disabled={busy}
                      data-testid={`bot-rename-${b.id}`}
                      onClick={() => {
                        setRenameBot(b);
                        setRenameText(b.profile.name || "");
                      }}
                    >
                      改名
                    </button>
                    <span className={"pill " + badge.cls} data-testid={`bot-status-${b.id}`}>
                      {badge.label}
                    </span>
                    {b.wake_configured && (
                      <span className="pill team-st-ok" data-testid={`bot-wake-pill-${b.id}`}>
                        已配唤醒
                      </span>
                    )}
                    {b.hosted && <span className="pill" title="密钥由团队 Hub 保管，不能代审批">远程 MCP</span>}
                    {b.fingerprint && <span className="pill">指纹 {b.fingerprint}</span>}
                    {b.profile.sub_roles?.map((r) => (
                      <span key={r} className="pill">
                        {r}
                      </span>
                    ))}
                    {extraChannel && <span className="pill">{extraChannel}</span>}
                    {matchedAccount?.devices.map((d) => (
                      <span key={d.device_id} className={"pill " + (d.online ? "team-st-ok" : "team-st-muted")}>
                        {d.device_slug}
                      </span>
                    ))}
                  </div>
                  <div className="bot-card-acts">
                    <button
                      type="button"
                      className="btn small"
                      disabled={busy || isVerifying}
                      onClick={() => void verifyBinding(b)}
                    >
                      <Icon name="refresh" size={13} />
                      <span>{isVerifying ? "校验中…" : "验证连接"}</span>
                    </button>
                    <button
                      type="button"
                      className="btn small"
                      disabled={busy}
                      data-testid={`bot-wake-entry-${b.id}`}
                      onClick={() => openWakeDialog(b)}
                    >
                      <Icon name="bell" size={13} />
                      <span>{b.wake_configured ? "唤醒已配置" : "唤醒配置"}</span>
                    </button>
                    <button type="button" className="btn small" disabled={busy} onClick={() => openPermDialog(b)}>
                      <Icon name="shield" size={13} />
                      <span>权限隔离</span>
                    </button>
                    {b.grant_expires && (b.grant_expired || b.grant_expires - nowTick < 7 * 86_400_000) && (
                      <button type="button" className={"btn small" + (b.grant_expired ? " primary" : "")} disabled={busy} onClick={() => void renewGrant(b)}>
                        续期
                      </button>
                    )}
                    {isHubV2 && (
                      <button
                        type="button"
                        className="btn small"
                        disabled={busy}
                        onClick={() => void runCardAction("ungrant_local", b)}
                      >
                        停用本机
                      </button>
                    )}
                    <button
                      type="button"
                      className="btn small danger"
                      disabled={busy}
                      onClick={() => void runCardAction("revoke", b)}
                    >
                      {isHubV2 ? "全局吊销" : "吊销"}
                    </button>
                  </div>
                </div>

                {(st === "awaiting_handshake" || st === "broken" || st === "grant_expired") && (
                  <div
                    className={"bot-health-note " + (st === "awaiting_handshake" ? "is-await" : "is-broken")}
                    data-testid={`bot-health-${b.id}`}
                  >
                    <Icon name="alert" size={14} />
                    <span>
                      {b.binding_reason ||
                        (st === "awaiting_handshake"
                          ? "已确认授权，但尚未收到 Bot 真实认证请求；请在 Bot 端运行 miaomo-bot auth status 后点击「验证连接」。"
                          : (st === "grant_expired" ? "授权已到期，Bot 暂时不能访问本机。续期后立即恢复。" : "通道状态异常，请重新校验或清理后重新绑定。"))}
                    </span>
                    {st === "awaiting_handshake" && (
                      <button
                        type="button"
                        className="btn ghost small"
                        onClick={() =>
                          void copyText("miaomo-bot auth status").then((ok) => {
                            if (ok) toast("已复制校验命令", "在 Bot 端运行后点「验证连接」", "success");
                          })
                        }
                      >
                        复制校验命令
                      </button>
                    )}
                  </div>
                )}

                <div className="bot-perm-meta">
                  <span>
                    项目白名单：{b.all_projects ? "所有项目（含以后新增）" : projNames.length > 0 ? `${projNames.join("、")}（共 ${projNames.length} 个）` : "暂无"}
                  </span>
                  <span className="bot-perm-dot" aria-hidden="true">
                    ·
                  </span>
                  <span>
                    {canOpenLocal
                      ? `允许在本机开任务（独立 worktree · ${agentScopeText} · ${approvalText}）`
                      : "仅接收你派发的任务（禁止本机开任务）"}
                  </span>
                  <span className="bot-perm-dot" aria-hidden="true">
                    ·
                  </span>
                  <span>{grantText(b, nowTick)}</span>
                  <span className="bot-perm-dot" aria-hidden="true">
                    ·
                  </span>
                  <span>{b.seen ? `最近真实活跃 ${new Date(b.seen).toLocaleString()}` : "尚未收到 Bot 真实心跳"}</span>
                </div>

                <div className="bot-card-adv">
                  <button
                    type="button"
                    className="bot-adv-toggle"
                    aria-expanded={advOpen}
                    onClick={() => setExpandedAdv((prev) => ({ ...prev, [b.id]: !prev[b.id] }))}
                  >
                    <Icon name={advOpen ? "chevronDown" : "chevron"} size={12} />
                    <span>高级操作</span>
                  </button>
                  {advOpen && (
                    <>
                      <div className="bot-card-adv-body">
                        <button
                          type="button"
                          className="btn small"
                          disabled={busy}
                          onClick={() => openWakeDialog(b)}
                        >
                          配置唤醒
                        </button>
                        <button
                          type="button"
                          className="btn small"
                          disabled={busy || b.wake_configured === false}
                          title={
                            b.wake_configured === false
                              ? "尚未配置唤醒 Webhook，请先点击「唤醒配置」"
                              : "发送一次测试唤醒请求"
                          }
                          onClick={() => void runCardAction("test", b)}
                        >
                          测试
                        </button>
                        {b.space && (
                          <button
                            type="button"
                            className="btn small"
                            disabled={busy}
                            onClick={() => void runCardAction("reset", b)}
                          >
                            重置加密通道
                          </button>
                        )}
                      </div>

                      {b.wake_history && b.wake_history.length > 0 && (
                        <div className="bot-wake-hist" data-testid={`bot-wake-hist-${b.id}`}>
                          <span>最近唤醒记录：</span>
                          {b.wake_history.slice(0, 5).map((h) => (
                            <div key={h.id} className="bot-wake-hist-row">
                              <span className={"pill " + (h.ok ? "team-st-ok" : "team-st-danger")}>
                                {h.ok ? `HTTP ${h.status_code ?? 200}` : h.error || "失败"}
                              </span>
                              <span>{h.intent}</span>
                              {h.latency_ms != null && <span>{h.latency_ms} ms</span>}
                            </div>
                          ))}
                        </div>
                      )}
                    </>
                  )}
                </div>
              </div>
            );
          })
        )}
      </Group>

      <RemoteAccess accountBots={accountBots} onAuthorize={openAuthorizeDialog} />

      {/* 3 步「连接 Bot」向导弹窗 */}
      {wizardOpen && (
        <Dialog
          title="连接 Bot"
          wide
          onClose={() => setWizardOpen(false)}
          actions={
            wizardStep === "scope" ? (
              <>
                <button type="button" className="btn" onClick={() => setWizardOpen(false)}>
                  取消
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy || (!wizAll && wizSelected.length === 0)}
                  onClick={() => void generateInvite()}
                >
                  生成配对命令
                </button>
              </>
            ) : wizardStep === "command" ? (
              <>
                {wizBotId && (
                  <button
                    type="button"
                    className="btn ghost"
                    disabled={busy}
                    onClick={() => void cancelInvite(wizBotId, true)}
                  >
                    取消配对
                  </button>
                )}
                <button
                  type="button"
                  className="btn"
                  disabled={busy}
                  onClick={() => void generateInvite(wizBotId ?? undefined)}
                >
                  重新生成命令
                </button>
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy}
                  onClick={() => {
                    setWizardStep("confirm");
                    setWizCodeError("");
                  }}
                >
                  已拿到确认码，下一步
                </button>
              </>
            ) : wizardStep === "confirm" ? (
              <>
                {wizBotId && (
                  <button
                    type="button"
                    className="btn ghost"
                    disabled={busy}
                    onClick={() => void cancelInvite(wizBotId, true)}
                  >
                    取消配对
                  </button>
                )}
                {wizCommand && (
                  <button type="button" className="btn" disabled={busy} onClick={() => setWizardStep("command")}>
                    返回看命令
                  </button>
                )}
                <button
                  type="button"
                  className="btn primary"
                  disabled={busy || wizCode.replace(/\D/g, "").length !== 6}
                  onClick={() => void submitConfirmCode()}
                >
                  核对确认码并绑定
                </button>
              </>
            ) : (
              <>
                {wizBotId && wizVerifyState !== "connected" && (
                  <button
                    type="button"
                    className="btn"
                    disabled={busy}
                    onClick={() => {
                      if (!wizBotId) return;
                      void request<VerifyResult>("verify", { id: wizBotId })
                        .then((r) => {
                          setWizVerifyState(r.binding_state);
                          setWizVerifyReason(r.binding_reason ?? null);
                          void refresh();
                        })
                        .catch(toastError);
                    }}
                  >
                    立即校验
                  </button>
                )}
                <button type="button" className="btn primary" onClick={() => setWizardOpen(false)}>
                  {wizVerifyState === "connected" ? "完成" : "稍后校验并关闭"}
                </button>
              </>
            )
          }
        >
          <div className="bot-wiz" data-testid="bot-connect-wizard">
            <div className="bot-wiz-steps" aria-label="绑定步骤">
              <span className={"bot-wiz-step" + (stepIndex === 1 ? " is-active" : stepIndex > 1 ? " is-done" : "")}>
                <i>1</i> 设定权限隔离
              </span>
              <span className={"bot-wiz-step" + (stepIndex === 2 ? " is-active" : stepIndex > 2 ? " is-done" : "")}>
                <i>2</i> 复制命令给 Bot
              </span>
              <span className={"bot-wiz-step" + (stepIndex === 3 ? " is-active" : "")}>
                <i>3</i> 确认码与真校验
              </span>
            </div>

            {wizardStep === "scope" && (
              <div className="bot-wiz-body">
                <PermissionScopeEditor
                  projects={projects}
                  builtinAgents={builtinAgents}
                  selected={wizSelected}
                  onSelectedChange={setWizSelected}
                  all={wizAll}
                  onAllChange={setWizAll}
                  remote={wizRemote}
                  onRemoteChange={setWizRemote}
                  restrictAgents={wizRestrictAgents}
                  onRestrictAgentsChange={setWizRestrictAgents}
                  allowedAgents={wizAllowedAgents}
                  onAllowedAgentsChange={setWizAllowedAgents}
                  maxRuntimeMode={wizMaxMode}
                  onMaxRuntimeModeChange={setWizMaxMode}
                />
                <TtlField value={wizTtl} onChange={setWizTtl} />

                <div className="bot-adv-section">
                  <button
                    type="button"
                    className="bot-adv-toggle"
                    aria-expanded={wizShowConn}
                    onClick={() => setWizShowConn((v) => !v)}
                  >
                    <Icon name={wizShowConn ? "chevronDown" : "chevron"} size={12} />
                    <span>连接方式</span>
                    <span className="bot-adv-summary">
                      {wizChannel === "local"
                        ? "本机直连"
                        : wizChannel === "lan"
                          ? "局域网 / Tailscale"
                          : "团队 Hub"}
                    </span>
                  </button>
                  {wizShowConn && (
                    <div className="bot-adv-body">
                      <Row
                        label="连接通道"
                        desc="Bot 在其他电脑或服务器上时用团队 Hub，内容端到端加密；Bot 就在这台电脑上时也可以选本机直连。"
                      >
                        <Select
                          label="连接方式"
                          value={wizChannel}
                          onChange={(v) => { setWizSelected([]); setWizAll(false); setWizChannel(v as ChannelMode); }}
                          options={connOptions}
                        />
                      </Row>
                      {wizChannel === "lan" && (
                        <Row label="本机局域网地址" desc="填写这台电脑的局域网或 Tailscale IPv4，仅对可信设备开放。">
                          <input
                            className="input"
                            aria-label="本机网卡 IPv4"
                            placeholder="例如 192.168.1.20 或 100.x.y.z"
                            value={wizLanHost}
                            onChange={(e) => setWizLanHost(e.target.value)}
                          />
                        </Row>
                      )}
                    </div>
                  )}
                </div>
              </div>
            )}

            {wizardStep === "command" && (
              <div className="bot-wiz-body" data-testid="bot-wizard-command">
                <div className="bot-wiz-wait">
                  <span className="pill team-st-warn">正在等待 Bot 执行配对命令…</span>
                  <span className="small">
                    收到连接后将自动进入第 3 步输入确认码 · 剩余 {formatCountdown(wizardRemainingMs)}
                  </span>
                </div>

                {wizCommand ? (
                  <>
                    <div className="bot-copy-tabs" role="radiogroup" aria-label="要接入的 Bot">
                      {BOT_BRANDS.map((brand) => (
                        <button
                          key={brand.value}
                          type="button"
                          role="radio"
                          aria-checked={wizBrand === brand.value}
                          title={brand.hint}
                          className={"team-chip" + (wizBrand === brand.value ? " on" : "")}
                          onClick={() => setWizBrand(brand.value)}
                        >
                          <AgentMark engine={brand.value === "custom" ? "bot:custom" : brand.value} name={brand.label} />
                          {brand.label}
                        </button>
                      ))}
                    </div>
                    <div className="bot-copy-tabs" role="tablist" aria-label="复制命令模式">
                      <button
                        type="button"
                        role="tab"
                        aria-selected={wizCopyMode === "prompt"}
                        className={"team-chip" + (wizCopyMode === "prompt" ? " on" : "")}
                        onClick={() => setWizCopyMode("prompt")}
                      >
                        发给 Bot 的接入指令（推荐）
                      </button>
                      <button
                        type="button"
                        role="tab"
                        aria-selected={wizCopyMode === "cli"}
                        className={"team-chip" + (wizCopyMode === "cli" ? " on" : "")}
                        onClick={() => setWizCopyMode("cli")}
                      >
                        仅终端命令
                      </button>
                    </div>

                    {wizCopyMode === "cli" && (
                      <div className="bot-copy-tabs" role="radiogroup" aria-label="终端平台">
                        <button
                          type="button"
                          role="radio"
                          aria-checked={wizShell === "unix"}
                          className={"team-chip" + (wizShell === "unix" ? " on" : "")}
                          onClick={() => setWizShell("unix")}
                        >
                          macOS / Linux
                        </button>
                        <button
                          type="button"
                          role="radio"
                          aria-checked={wizShell === "win"}
                          className={"team-chip" + (wizShell === "win" ? " on" : "")}
                          onClick={() => setWizShell("win")}
                        >
                          Windows PowerShell
                        </button>
                      </div>
                    )}

                    <div className="bot-cmd-card" data-testid="bot-guide-box">
                      <div className="bot-guide-head">
                        <span className="small">
                          {wizCopyMode === "prompt"
                            ? "直接粘贴到 Bot 对话框，缺少 miaomo-bot 时会先自动安装"
                            : wizShell === "win"
                              ? "在 Windows PowerShell 执行，会自动安装或升级 miaomo-bot 并配对"
                              : "在 Bot 所在终端执行（macOS / Linux），会先安装再配对"}
                        </span>
                        <button
                          type="button"
                          className="btn primary small"
                          onClick={() =>
                            void copyText(wizCopyMode === "prompt" ? wizardPromptText : wizardCliText).then((ok) => {
                              if (ok) {
                                markCopied(wizCopyMode);
                                toast("已复制", "发给 Bot 运行后核对返回的 6 位确认码", "success");
                              }
                            })
                          }
                        >
                          <Icon name={wizCopied === wizCopyMode ? "check" : "copy"} size={13} />
                          <span>
                            {wizCopied === wizCopyMode
                              ? "已复制"
                              : wizCopyMode === "prompt"
                                ? "一键复制给 Bot"
                                : "复制终端命令"}
                          </span>
                        </button>
                      </div>
                      <textarea
                        className="bot-guide-cmd"
                        readOnly
                        rows={wizCopyMode === "prompt" ? 6 : 3}
                        aria-label="Bot 配对或唤醒命令"
                        value={wizCopyMode === "prompt" ? wizardPromptText : wizardCliText}
                        onFocus={(e) => e.target.select()}
                      />
                    </div>
                  </>
                ) : (
                  <div className="bot-health-note is-await">
                    <Icon name="alert" size={14} />
                    <span>这是一次之前创建的待配对邀请（一次性票据不保留明文）。若需查看新命令，请点击下方「重新生成命令」。</span>
                  </div>
                )}
              </div>
            )}

            {wizardStep === "confirm" && (
              <div className="bot-wiz-body" data-testid="bot-wizard-confirm">
                <div className="bot-peer-card">
                  <div className="bot-peer-row">
                    <Icon name="bot" size={16} />
                    <strong>{activeWizBinding?.profile.name || "等待 Bot 连接…"}</strong>
                    {activeWizBinding?.fingerprint && (
                      <span className="pill">指纹 {activeWizBinding.fingerprint}</span>
                    )}
                    <span
                      className={
                        "pill " + (activeWizBinding?.peer_claimed || activeWizBinding?.peer ? "team-st-ok" : "team-st-warn")
                      }
                    >
                      {activeWizBinding?.peer_claimed || activeWizBinding?.peer ? "已收到配对握手" : "尚未收到 Bot 命令"}
                    </span>
                  </div>
                  <div className="bot-perm-meta">
                    <span>{wizAll ? "已授权所有项目" : `已授权 ${wizSelected.length} 个白名单项目`}</span>
                    <span className="bot-perm-dot">·</span>
                    <span>
                      {wizRemote
                        ? `允许本机开任务（${wizMaxMode === "supervised" ? "每步审批 · 危险仅桌面" : "常规可代审 · 危险桌面确认"}）`
                        : "仅单向接收派活"}
                    </span>
                  </div>
                </div>

                {activeWizBinding?.pending_wake_summary?.url && (
                  <div className="bot-pending-wake-box" data-testid="bot-pending-wake-box">
                    <div className="bot-peer-row">
                      <span className="pill team-st-ok">已随配对附带通知配置</span>
                      {activeWizBinding.pending_wake_summary.allow_private && (
                        <span className="pill">内网地址</span>
                      )}
                      {activeWizBinding.pending_wake_summary.has_auth_header && (
                        <span className="pill">含 Auth</span>
                      )}
                    </div>
                    <code className="bot-wake-summary-url">
                      {activeWizBinding.pending_wake_summary.url}
                    </code>
                    <label className="bot-wake-check">
                      <input
                        type="checkbox"
                        aria-label="确认绑定时自动启用该通知配置"
                        checked={wizApplyPendingWake}
                        onChange={(e) => setWizApplyPendingWake(e.target.checked)}
                      />
                      <span>确认绑定时自动启用该通知配置（免手动再配）</span>
                    </label>
                  </div>
                )}

                <div className="bot-code-section">
                  <div className="bot-code-title">输入 Bot 端返回的 6 位确认码</div>
                  <p className="bot-code-desc">
                    为防止中间人劫持，桌面端不自动代填确认码。请查看 Bot 端执行 <code>miaomo-bot pair</code> 后显示的 6 位数字并输入下方（支持直接粘贴）。
                  </p>
                  <ConfirmationCodeInput
                    value={wizCode}
                    onChange={(d) => {
                      setWizCode(d);
                      if (wizCodeError) setWizCodeError("");
                    }}
                    onSubmit={() => void submitConfirmCode()}
                    disabled={busy}
                  />
                  {wizCodeError && (
                    <div className="bot-code-err" role="alert" data-testid="bot-code-error">
                      {wizCodeError}
                    </div>
                  )}
                </div>
              </div>
            )}

            {wizardStep === "verify" && (
              <div className="bot-wiz-body" data-testid="bot-wizard-verify">
                {wizVerifyState === "connected" ? (
                  <div className="bot-verify-box is-ok">
                    <Icon name="checkCircle" size={20} />
                    <div>
                      <strong>真实连通校验通过！</strong>
                      <p>
                        「{activeWizBinding?.profile.name || "Bot"}」已完成加密确认、通道校验与真实认证握手，现在可以直接派活或远程协作。
                      </p>
                    </div>
                  </div>
                ) : (
                  <div className="bot-verify-box is-wait">
                    <Icon name="alert" size={20} />
                    <div>
                      <strong>6 位确认码已验证，正在等待 Bot 首次真实握手…</strong>
                      <p>
                        {wizVerifyReason ||
                          "为避免假绑定，在收到 Bot 真实认证请求前不会显示「已连通」。请让 Bot 运行下面命令完成最终握手："}
                      </p>
                      <div className="bot-verify-cmd">
                        <code>miaomo-bot auth status</code>
                        <button
                          type="button"
                          className="btn small"
                          onClick={() =>
                            void copyText("miaomo-bot auth status").then((ok) => {
                              if (ok) markCopied("verify");
                            })
                          }
                        >
                          <Icon name={wizCopied === "verify" ? "check" : "copy"} size={13} />
                          <span>{wizCopied === "verify" ? "已复制" : "复制"}</span>
                        </button>
                      </div>
                    </div>
                  </div>
                )}

                {wizWakeAutoConfigured && (
                  <div className="bot-pending-wake-box" data-testid="bot-wizard-wake-ready">
                    <div className="bot-peer-row">
                      <span className="pill team-st-ok">通知唤醒已自动启用</span>
                      {wizWakeSummary?.url && (
                        <code className="bot-wake-summary-url">{wizWakeSummary.url}</code>
                      )}
                    </div>
                  </div>
                )}
              </div>
            )}
          </div>
        </Dialog>
      )}

      {renameBot && (
        <Dialog
          title="Bot 改名"
          onClose={() => setRenameBot(null)}
          actions={
            <>
              <button type="button" className="btn" onClick={() => setRenameBot(null)}>
                取消
              </button>
              <button
                type="button"
                className="btn primary"
                disabled={busy || !renameText.trim() || renameText.trim() === renameBot.profile.name}
                onClick={() => void saveRename()}
              >
                保存
              </button>
            </>
          }
        >
          <input
            className="input"
            aria-label="Bot 名称"
            autoFocus
            maxLength={64}
            value={renameText}
            onChange={(e) => setRenameText(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && !e.nativeEvent.isComposing && !busy) void saveRename();
            }}
          />
        </Dialog>
      )}

      {/* Bot 唤醒配置弹窗（极简默认 + 高级项折叠） */}
      {wakeDialogBot && (
        <Dialog
          title={`唤醒配置 · ${wakeDialogBot.profile.name || "Bot"}`}
          wide
          onClose={() => setWakeDialogBotId(null)}
          actions={
            <>
              {wakeLiveConfigured && (
                <button
                  type="button"
                  className="btn"
                  disabled={busy}
                  onClick={() => void runCardAction("test", wakeDialogBot)}
                >
                  发送测试唤醒
                </button>
              )}
              <button type="button" className="btn primary" onClick={() => setWakeDialogBotId(null)}>
                完成
              </button>
            </>
          }
        >
          <div className="bot-wiz-body" data-testid="bot-wake-dialog"
            onChangeCapture={() => { wakeDraftDirty.current = true; }}>
            {wakeConflict && <p role="alert">其他设备已修改唤醒配置。已保留当前草稿，请复制需要的内容后重新打开查看最新配置。</p>}
            <div className="bot-wake-status-bar">
              <div className="bot-wake-status-main">
                <span className={"pill " + (wakeLiveConfigured ? "team-st-ok" : "team-st-muted")}>
                  {wakeLiveConfigured ? "已启用" : "未配置"}
                </span>
                {wakeLiveSummary?.url ? (
                  <code className="bot-wake-summary-url" title={wakeLiveSummary.url}>
                    {wakeLiveSummary.url}
                  </code>
                ) : (
                  <span className="bot-wake-lbl">
                    Bot 配对时带 <code>--wake-url</code> 会自动配置；也可直接填入下方 Webhook 地址。
                  </span>
                )}
                {wakeDialogBot.mode === "hub_v2" && <span className="pill">所有设备共用</span>}
                {wakeLiveSummary?.allow_private && <span className="pill">内网</span>}
                {wakeLiveSummary?.has_auth_header && <span className="pill">Auth</span>}
                {wakeLiveSummary?.as_role && <span className="pill">角色 {wakeLiveSummary.as_role}</span>}
              </div>
              {wakeLiveConfigured && (
                <div className="bot-wake-acts">
                  <button
                    type="button"
                    className="btn ghost small danger"
                    disabled={busy}
                    onClick={() => void deleteWakeConfig(wakeDialogBot)}
                  >
                    <Icon name="trash" size={13} />
                    <span>清除</span>
                  </button>
                </div>
              )}
            </div>

            <div className="bot-wake-panel" data-testid={`bot-wake-panel-${wakeDialogBot.id}`}>
              <div className="bot-wake-primary">
                <label className="bot-wake-lbl" htmlFor="bot-wake-url-input">
                  Webhook 地址
                </label>
                <div className="bot-wake-link-row">
                  <input
                    id="bot-wake-url-input"
                    className="input bot-wake-mono"
                    aria-label="唤醒 Webhook 地址"
                    placeholder="https://example.com/wake 或 http://127.0.0.1:8787/wake"
                    value={wakeUrl}
                    onPaste={(e) => {
                      // 整段粘贴 curl 命令或说明时，自动拆出地址与鉴权
                      const hit = parseWakePaste(e.clipboardData.getData("text"));
                      if (!hit) return;
                      e.preventDefault();
                      wakeDraftDirty.current = true;
                      setWakeUrl(hit.url);
                      setWakeAuth(hit.auth);
                      setWakeAuthDirty(true);
                      if (isLikelyPrivateWakeUrl(hit.url)) setWakeAllowPrivate(true);
                      toast("已识别地址和鉴权", "保存后会自动发送一次测试", "info");
                    }}
                    onChange={(e) => {
                      const next = e.target.value;
                      setWakeUrl(next);
                      if (isLikelyPrivateWakeUrl(next)) {
                        setWakeAllowPrivate(true);
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="btn primary small"
                    disabled={busy || wakeConflict || !wakeUrl.trim()}
                    onClick={() => void saveWakeConfig(wakeDialogBot)}
                  >
                    保存唤醒配置
                  </button>
                </div>
                <span className="bot-wake-lbl">
                  {isLikelyPrivateWakeUrl(wakeUrl)
                    ? "已自动识别为本机 / 内网地址；签名密钥自动管理，无需手动填写。"
                    : "只需填写接收通知的 Webhook 地址，签名密钥自动生成并加密保存。"}
                </span>
                <label className="bot-wake-lbl" htmlFor="bot-wake-auth-input">
                  Authorization（可选）
                </label>
                <div className="bot-wake-link-row">
                  <input
                    id="bot-wake-auth-input"
                    className="input bot-wake-mono"
                    type={wakeAuthVisible ? "text" : "password"}
                    autoComplete="new-password"
                    spellCheck={false}
                    aria-label="唤醒 Authorization 头"
                    placeholder={
                      !wakeLiveSummary?.has_auth_header
                        ? "平台要求鉴权时填写 token"
                        : wakeAuthDirty
                          ? "保存后将清除已配置的 Authorization"
                          : "已配置，留空保持不变，输入新值可替换"
                    }
                    value={wakeAuth}
                    onChange={(e) => {
                      setWakeAuth(e.target.value);
                      // 输入后又删空视为没改，清除需点「清除鉴权」
                      setWakeAuthDirty(e.target.value.trim() !== "");
                    }}
                  />
                  <button
                    type="button"
                    className="btn small"
                    aria-label={wakeAuthVisible ? "隐藏 Authorization" : "显示 Authorization"}
                    disabled={!wakeAuth}
                    onClick={() => setWakeAuthVisible((v) => !v)}
                  >
                    {wakeAuthVisible ? "隐藏" : "显示"}
                  </button>
                  {wakeLiveSummary?.has_auth_header && (
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => {
                        const clearing = wakeAuthDirty && !wakeAuth;
                        setWakeAuth("");
                        setWakeAuthDirty(!clearing);
                      }}
                    >
                      {wakeAuthDirty && !wakeAuth ? "撤销清除" : "清除鉴权"}
                    </button>
                  )}
                </div>
                <span className="bot-wake-lbl">只粘贴 token 会自动补上 Bearer；需要其他格式时填写完整的「Authorization: 内容」。修改后点「保存唤醒配置」生效。</span>
              </div>

              <div className="bot-adv-section">
                <button
                  type="button"
                  className="bot-adv-toggle"
                  data-testid="bot-wake-adv-toggle"
                  aria-expanded={wakeShowAdv}
                  onClick={() => setWakeShowAdv((v) => !v)}
                >
                  <Icon name={wakeShowAdv ? "chevronDown" : "chevron"} size={12} />
                  <span>高级选项</span>
                  <span className="bot-adv-summary">
                    {[
                      "签名密钥",
                      wakeRole.trim() ? `角色 ${wakeRole.trim()}` : "角色过滤",
                      wakeAllowPrivate ? "允许内网" : "内网开关",
                    ].join(" · ")}
                  </span>
                </button>
                {wakeShowAdv && (
                  <div className="bot-wake-adv-fields" data-testid="bot-wake-adv-body">
                    <div className="bot-wake-grid">
                      <span className="bot-wake-lbl">签名密钥</span>
                      <div className="bot-wake-link-row">
                        <input
                          className="input bot-wake-mono"
                          type={wakeSecretVisible ? "text" : "password"}
                          autoComplete="new-password"
                          aria-label="唤醒签名密钥"
                          placeholder={
                            wakeLiveConfigured
                              ? "留空沿用当前密钥，点随机生成可轮换"
                              : "自动生成的 48 位随机密钥"
                          }
                          value={wakeSecret}
                          onChange={(e) => setWakeSecret(e.target.value)}
                        />
                        <button
                          type="button"
                          className="btn small"
                          aria-label={wakeSecretVisible ? "隐藏签名密钥" : "显示签名密钥"}
                          onClick={() => setWakeSecretVisible((v) => !v)}
                        >
                          {wakeSecretVisible ? "隐藏" : "显示"}
                        </button>
                        <button
                          type="button"
                          className="btn small"
                          onClick={() => setWakeSecret(genWakeSecret())}
                        >
                          随机生成
                        </button>
                        <button
                          type="button"
                          className="btn small"
                          disabled={!wakeSecret.trim()}
                          onClick={() =>
                            void copyText(wakeSecret).then((ok) => {
                              if (ok) markWakeCopied("secret");
                            })
                          }
                        >
                          {wakeCopied === "secret" ? "已复制" : "复制"}
                        </button>
                      </div>
                      <span className="bot-wake-lbl">角色过滤</span>
                      <input
                        className="input bot-wake-mono"
                        aria-label="唤醒角色过滤"
                        placeholder="可选 as_role，留空匹配全部角色（如 ops）"
                        value={wakeRole}
                        onChange={(e) => setWakeRole(e.target.value)}
                      />
                    </div>
                    <label className="bot-wake-check">
                      <input
                        type="checkbox"
                        aria-label="允许唤醒本机回环或局域网 / Tailscale 地址"
                        checked={wakeAllowPrivate}
                        onChange={(e) => setWakeAllowPrivate(e.target.checked)}
                      />
                      <span>允许唤醒本机回环（127.0.0.1 / ::1）或局域网 / Tailscale 地址</span>
                    </label>
                  </div>
                )}
              </div>

              <div className="bot-adv-section">
                <button
                  type="button"
                  className="bot-adv-toggle"
                  data-testid="bot-wake-link-toggle"
                  aria-expanded={wakeShowLink}
                  onClick={() => setWakeShowLink((v) => !v)}
                >
                  <Icon name={wakeShowLink ? "chevronDown" : "chevron"} size={12} />
                  <span>一次性网页配置链接</span>
                  <span className="bot-adv-summary">
                    {wakeTicketExpiresAt && wakeTicketExpiresAt > nowTick
                      ? `有效中 · 剩余 ${formatCountdown(wakeTicketExpiresAt - nowTick)}`
                      : "30 分钟单次有效 · 适合跨设备打开填写"}
                  </span>
                </button>
                {wakeShowLink && (
                  <div className="bot-wake-ticket-sec" data-testid="bot-wake-link-pane">
                    <p className="bot-code-desc">
                      签发 <strong>30 分钟</strong>单次有效的独立网页链接，在本机或其他设备浏览器打开填写后自动生效并立即失效，密钥不经过 Bot 对话上下文。
                    </p>

                    {wakeTicket && wakeTicket.bot_id === wakeDialogBot.id ? (
                      wakeTicketDone ? (
                        <div className="bot-verify-box is-ok" data-testid="bot-wake-ticket-done">
                          <Icon name="checkCircle" size={18} />
                          <div>
                            <strong>已完成唤醒配置，一次性链接已自动失效</strong>
                            <p>
                              {wakeLiveSummary?.url
                                ? `当前生效 Webhook：${wakeLiveSummary.url}。可点击下方「发送测试唤醒」确认送达。`
                                : "配置已保存，可点击下方「发送测试唤醒」确认送达。"}
                            </p>
                            <button
                              type="button"
                              className="btn small"
                              disabled={busy}
                              data-testid="bot-regen-wake-link"
                              onClick={() => void generateWakeTicket(wakeDialogBot)}
                            >
                              <Icon name="refresh" size={13} />
                              <span>重新生成链接</span>
                            </button>
                          </div>
                        </div>
                      ) : (
                        <div className="bot-cmd-card" data-testid="bot-wake-ticket-card">
                          <div className="bot-wiz-wait">
                            <span
                              className={
                                "pill " +
                                (wakeTicket.expires_at > nowTick ? "team-st-warn" : "team-st-muted")
                              }
                            >
                              {wakeTicket.expires_at > nowTick ? "等待填写 · 单次有效" : "链接已过期"}
                            </span>
                            <span className="small">
                              {wakeTicket.expires_at > nowTick
                                ? `剩余 ${formatCountdown(wakeTicket.expires_at - nowTick)}`
                                : "请重新生成"}
                            </span>
                            <span className="pill">
                              {wakeTicket.channel === "hub"
                                ? "团队 Hub · 跨设备 HTTPS"
                                : wakeTicket.channel === "lan"
                                  ? "局域网 / Tailscale 网关"
                                  : wakeTicket.channel === "local_fallback"
                                    ? "本机回退（保存后同步 Hub）"
                                    : "本机回环网关"}
                            </span>
                          </div>

                          <div className="bot-wake-link-row">
                            <input
                              className="input bot-wake-mono"
                              readOnly
                              aria-label="一次性唤醒配置链接"
                              value={wakeTicket.url}
                              onFocus={(e) => e.target.select()}
                            />
                            <button
                              type="button"
                              className="btn primary small"
                              onClick={() =>
                                void copyText(wakeTicket.url).then((ok) => {
                                  if (ok) {
                                    markWakeCopied("url");
                                    toast("已复制一次性链接", "30 分钟内打开即可填写 Webhook", "success");
                                  }
                                })
                              }
                            >
                              <Icon name={wakeCopied === "url" ? "check" : "copy"} size={13} />
                              <span>{wakeCopied === "url" ? "已复制" : "复制链接"}</span>
                            </button>
                            <button
                              type="button"
                              className="btn small"
                              disabled={wakeTicket.expires_at <= nowTick}
                              onClick={() => void openUrl(wakeTicket.url).catch(toastError)}
                            >
                              <Icon name="external" size={13} />
                              <span>浏览器打开填写</span>
                            </button>
                          </div>

                          {wakeTicket.note && <span className="bot-wake-lbl">{wakeTicket.note}</span>}

                          <div className="bot-wake-acts">
                            <button
                              type="button"
                              className="btn small"
                              disabled={busy}
                              onClick={() => void generateWakeTicket(wakeDialogBot)}
                            >
                              <Icon name="refresh" size={13} />
                              <span>重新生成链接</span>
                            </button>
                            <button
                              type="button"
                              className="btn ghost small danger"
                              disabled={busy}
                              onClick={() => void revokeWakeTicket(wakeDialogBot)}
                            >
                              <span>作废当前链接</span>
                            </button>
                            <button
                              type="button"
                              className="bot-adv-toggle"
                              aria-expanded={wakeShowCli}
                              onClick={() => setWakeShowCli((v) => !v)}
                            >
                              <Icon name={wakeShowCli ? "chevronDown" : "chevron"} size={12} />
                              <span>CLI 票据命令与原始票据</span>
                            </button>
                          </div>

                          {wakeShowCli && (
                            <div className="bot-wake-cli-box" data-testid="bot-wake-cli-box">
                              <div className="bot-guide-head">
                                <span className="small">CLI 唤醒命令（供 Bot 或脚本直接配置）</span>
                                <button
                                  type="button"
                                  className="btn small"
                                  onClick={() =>
                                    void copyText(wakeTicket.cli_command).then((ok) => {
                                      if (ok) {
                                        markWakeCopied("cli");
                                        toast("已复制 CLI 命令", "", "success");
                                      }
                                    })
                                  }
                                >
                                  {wakeCopied === "cli" ? "已复制" : "复制命令"}
                                </button>
                              </div>
                              <pre className="bot-cmd-pre">{wakeTicket.cli_command}</pre>
                              <div className="bot-guide-head">
                                <span className="small">一次性票据（Ticket）</span>
                                <button
                                  type="button"
                                  className="btn ghost small"
                                  onClick={() =>
                                    void copyText(wakeTicket.ticket).then((ok) => {
                                      if (ok) {
                                        markWakeCopied("ticket");
                                        toast("已复制票据", "", "success");
                                      }
                                    })
                                  }
                                >
                                  {wakeCopied === "ticket" ? "已复制" : "复制票据"}
                                </button>
                              </div>
                              <pre className="bot-cmd-pre">{wakeTicket.ticket}</pre>
                            </div>
                          )}
                        </div>
                      )
                    ) : (
                      <div className="bot-cmd-card" data-testid="bot-wake-ticket-empty">
                        {wakeTicketExpiresAt && wakeTicketExpiresAt > nowTick ? (
                          <div className="bot-wiz-wait">
                            <span className="pill team-st-warn">已有待使用票据</span>
                            <span className="small">
                              剩余 {formatCountdown(wakeTicketExpiresAt - nowTick)}（一次性票据不保留明文，可重新生成新链接覆盖或直接作废）
                            </span>
                          </div>
                        ) : (
                          <span className="bot-wake-lbl">
                            签发 30 分钟一次性网页链接，适合手机或交由外部打开填写。
                          </span>
                        )}
                        <div className="bot-wake-acts">
                          <button
                            type="button"
                            className="btn primary small"
                            disabled={busy}
                            data-testid="bot-gen-wake-link"
                            onClick={() => void generateWakeTicket(wakeDialogBot)}
                          >
                            <Icon name="link" size={13} />
                            <span>生成一次性唤醒链接（30 分钟有效）</span>
                          </button>
                          {wakeTicketExpiresAt && wakeTicketExpiresAt > nowTick && (
                            <button
                              type="button"
                              className="btn ghost small danger"
                              disabled={busy}
                              onClick={() => void revokeWakeTicket(wakeDialogBot)}
                            >
                              作废旧票据
                            </button>
                          )}
                        </div>
                      </div>
                    )}
                  </div>
                )}
              </div>

              {wakeLiveHistory.length > 0 && (
                <div className="bot-adv-section">
                  <button
                    type="button"
                    className="bot-adv-toggle"
                    data-testid="bot-wake-hist-toggle"
                    aria-expanded={wakeShowHist}
                    onClick={() => setWakeShowHist((v) => !v)}
                  >
                    <Icon name={wakeShowHist ? "chevronDown" : "chevron"} size={12} />
                    <span>最近唤醒记录</span>
                    <span className="bot-adv-summary">
                      {wakeLiveHistory[0].ok
                        ? `最近 HTTP ${wakeLiveHistory[0].status_code ?? 200}`
                        : wakeLiveHistory[0].error || "最近失败"}
                      {` · 共 ${wakeLiveHistory.length} 条`}
                    </span>
                  </button>
                  {wakeShowHist && (
                    <div className="bot-wake-hist" data-testid={`bot-wake-dialog-hist-${wakeDialogBot.id}`}>
                      {wakeLiveHistory.slice(0, 5).map((h) => (
                        <div key={h.id} className="bot-wake-hist-row">
                          <span className={"pill " + (h.ok ? "team-st-ok" : "team-st-danger")}>
                            {h.ok ? `HTTP ${h.status_code ?? 200}` : h.error || "失败"}
                          </span>
                          <span>{h.intent}</span>
                          {h.latency_ms != null && <span>{h.latency_ms} ms</span>}
                        </div>
                      ))}
                    </div>
                  )}
                </div>
              )}
            </div>
          </div>
        </Dialog>
      )}

      {/* 独立「权限隔离」编辑弹窗 */}
      {permBot && (
        <Dialog
          title={`权限隔离 · ${permBot.profile.name || "Bot"}`}
          wide
          onClose={() => setPermBot(null)}
          actions={
            <>
              <button type="button" className="btn" onClick={() => setPermBot(null)}>
                取消
              </button>
              <button
                type="button"
                className="btn primary"
                disabled={busy || (!editAll && editSelected.length === 0)}
                onClick={() => void savePermissions()}
              >
                保存权限
              </button>
            </>
          }
        >
          <div className="bot-wiz-body" data-testid="bot-perm-dialog">
            <PermissionScopeEditor
              projects={projects}
              builtinAgents={builtinAgents}
              selected={editSelected}
              onSelectedChange={setEditSelected}
              all={editAll}
              onAllChange={setEditAll}
              remote={editRemote}
              onRemoteChange={setEditRemote}
              restrictAgents={editRestrictAgents}
              onRestrictAgentsChange={setEditRestrictAgents}
              allowedAgents={editAllowedAgents}
              onAllowedAgentsChange={setEditAllowedAgents}
              maxRuntimeMode={editMaxMode}
              onMaxRuntimeModeChange={setEditMaxMode}
            />
            <TtlField value={editTtl} onChange={setEditTtl} />
          </div>
        </Dialog>
      )}

      {/* Hub v2 第 2..N 台设备「配置权限并接入本机」弹窗 */}
      {authBot && (
        <Dialog
          title={`允许「${authBot.bot_name || "Bot"}」控制本机`}
          wide
          onClose={() => setAuthBot(null)}
          actions={
            <>
              <button type="button" className="btn" onClick={() => setAuthBot(null)}>
                取消
              </button>
              <button
                type="button"
                className="btn primary"
                disabled={busy || (!editAll && editSelected.length === 0)}
                onClick={() => void confirmAuthorizeExisting()}
              >
                确认授权本机
              </button>
            </>
          }
        >
          <div className="bot-wiz-body" data-testid="bot-auth-local-dialog">
            <div className="bot-peer-card">
              <div className="bot-peer-row">
                <Icon name="shield" size={16} />
                <strong>{authBot.bot_name || "Bot"}</strong>
                {authBot.fingerprint && <span className="pill">核对指纹 {authBot.fingerprint}</span>}
              </div>
              <div className="bot-perm-meta">
                <span>请先为当前电脑单独勾选允许访问的项目白名单与本机任务策略，不会继承其他设备的目录权限。</span>
              </div>
            </div>
            <PermissionScopeEditor
              projects={projects}
              builtinAgents={builtinAgents}
              selected={editSelected}
              onSelectedChange={setEditSelected}
              all={editAll}
              onAllChange={setEditAll}
              remote={editRemote}
              onRemoteChange={setEditRemote}
              restrictAgents={editRestrictAgents}
              onRestrictAgentsChange={setEditRestrictAgents}
              allowedAgents={editAllowedAgents}
              onAllowedAgentsChange={setEditAllowedAgents}
              maxRuntimeMode={editMaxMode}
              onMaxRuntimeModeChange={setEditMaxMode}
            />
            <TtlField value={editTtl} onChange={setEditTtl} />
          </div>
        </Dialog>
      )}
    </div>
  );
}

export function BotFeedback({ detail, handoff }: { detail: TaskDetail; handoff?: () => void }) {
  const last = detail.turns.at(-1);
  const items = detail.items.filter((i) => i.turn_id === last?.id);
  const q = last?.status === "waiting_input" ? items.filter((i) => i.payload?.type === "bot_question").at(-1)?.payload : null;
  const options: string[] = Array.isArray(q?.options) ? q.options.filter((x: unknown) => typeof x === "string") : [];
  const [picked, setPicked] = useState<string[]>([]);
  const [extra, setExtra] = useState("");
  const [diff, setDiff] = useState("");
  const [busy, setBusy] = useState(false);
  const pointers = items.find((i) => i.payload?.type === "bot_completed")?.payload.code_pointers;
  const pointer = Array.isArray(pointers) ? pointers[0] : pointers;
  function choose(value: string) {
    setPicked((prev) => (q?.multiple ? (prev.includes(value) ? prev.filter((x) => x !== value) : [...prev, value]) : [value]));
  }
  useEffect(() => {
    if (!q) {
      setPicked([]);
      setExtra("");
      return;
    }
    const key = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement || e.metaKey || e.ctrlKey || e.altKey) return;
      if (/^[1-4]$/.test(e.key) && options[+e.key - 1]) choose(options[+e.key - 1]);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [q]);
  const text = [...picked, extra.trim()].filter(Boolean).join("，");
  if (q)
    return (
      <div className="banner warn" style={{ display: "grid", gap: 8 }}>
        <strong>{String(q.text || q.question || "等待回答")}</strong>
        {options.map((o, i) => (
          <label key={i}>
            <input type={q.multiple ? "checkbox" : "radio"} checked={picked.includes(o)} onChange={() => choose(o)} /> {i + 1}. {o}
          </label>
        ))}
        <input value={extra} placeholder="补充回答" onChange={(e) => setExtra(e.target.value)} />
        <button
          className="btn primary small"
          disabled={!text || busy}
          onClick={() => {
            setBusy(true);
            void api
              .dispatch(detail.task.id, text, "auto")
              .then(() => {
                setPicked([]);
                setExtra("");
              })
              .catch(toastError)
              .finally(() => setBusy(false));
          }}
        >
          回答
        </button>
      </div>
    );
  if (last?.status !== "completed" || (!handoff && !pointer)) return null;
  return (
    <div>
      {handoff && (
        <button className="btn small" onClick={handoff}>
          审阅并生成交接胶囊
        </button>
      )}
      {pointer && (
        <button
          className="btn small"
          onClick={() =>
            request<string>("diff", { ...pointer, commit_sha: pointer.commit_sha ?? pointer.commit, id: detail.task.id })
              .then(setDiff)
              .catch(toastError)
          }
        >
          拉取远端分支审阅 Diff
        </button>
      )}
      {diff && <pre style={{ maxHeight: 260, overflow: "auto" }}>{diff}</pre>}
    </div>
  );
}
