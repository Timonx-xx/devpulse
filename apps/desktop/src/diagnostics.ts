import {
  api,
  type AgentDiscovery,
  type AgentProbe,
  type AppInfo,
  type CodexProbe,
  type DiagnosticLogEntry,
  type DiagnosticSnapshot,
  type HubSpaceState,
  type PilotEnvCheck,
  type StatusTransition,
} from "./api";
import { agentState, codexState } from "./agentProbe";
import type { FeedbackContext, PilotFunnelState } from "./pilot";

export interface DiagnosticFeedbackDraft {
  category: NonNullable<FeedbackContext["category"]>;
  title: string;
  phenomenon: string;
  expected: string;
  reproSteps: string;
}

export interface DiagnosticRenderOptions {
  includeRawErrors?: boolean;
  includeTransitions?: boolean;
  includeLogTail?: boolean;
}

export interface FullDiagnosticInput {
  snapshot: DiagnosticSnapshot | null;
  appInfo: AppInfo | null;
  env: PilotEnvCheck | null;
  discoveredAgents: AgentDiscovery[];
  hubSpaces: HubSpaceState[];
  projectCount: number;
  localProjectCount: number;
  taskCount: number;
  selectedAgentId?: string | null;
  selectedModel?: string | null;
  selectedEffort?: string | null;
  codexProbe?: CodexProbe | null;
  agentProbe?: AgentProbe | null;
  funnel?: PilotFunnelState | null;
  context?: FeedbackContext;
  feedback: DiagnosticFeedbackDraft;
  options?: DiagnosticRenderOptions;
}

export interface FullDiagnosticReport {
  versionLabel: string;
  commitLabel: string;
  osArchLabel: string;
  markdown: string;
  compactBody: string;
}

const APP_META_KEY = "dp.diag.appMeta";
const MAX_CLIENT_EVENTS = 40;
const clientEvents: DiagnosticLogEntry[] = [];

/** 严格脱敏诊断与错误文本：清除私钥、密钥、Token、JWT、URL 凭据、查询串密钥、本机路径用户名、UNC 及内网地址。 */
export function sanitizeDiagnosticText(raw: string | null | undefined): string {
  if (!raw) return "";
  let s = String(raw);
  // PEM 私钥块
  s = s.replace(/-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z0-9 ]*PRIVATE KEY-----/g, "[REDACTED_KEY]");
  s = s.replace(/-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----/g, "[REDACTED_KEY]");
  // URL 内联账号密码 scheme://user:pass@host
  s = s.replace(/([a-z][a-z0-9+.-]*:\/\/)([^/\s@]+)@/gi, "$1[REDACTED]@");
  // Bearer / Basic 授权头
  s = s.replace(/\b(Bearer|Basic)\s+[A-Za-z0-9._~+/=-]{6,}/gi, "$1 [REDACTED]");
  // JWT
  s = s.replace(/\beyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\b/g, "[REDACTED_JWT]");
  // 常见 API Key / Token / 飞书 AppID/Token 前缀
  s = s.replace(
    /\b(sk-(?:proj-|ant-)?[A-Za-z0-9_-]{10,}|gh[pousr]_[A-Za-z0-9_]{12,}|github_pat_[A-Za-z0-9_]{10,}|glpat-[A-Za-z0-9_-]{10,}|dph_[A-Za-z0-9_-]{8,}|dp_runner_[A-Za-z0-9_-]{8,}|AKIA[0-9A-Z]{16}|cli_[0-9a-fA-F]{10,}|xox[baprs]-[A-Za-z0-9-]{10,}|t-g[A-Za-z0-9]{12,})\b/g,
    "[REDACTED_TOKEN]",
  );
  // KV / 查询串形式敏感字段
  s = s.replace(
    /\b(verification_token|refresh_token|access_token|authorization|encrypt_key|setup_token|app_secret|set-cookie|x-api-key|signature|password|api[_-]?key|apikey|passwd|secret|cookie|ticket|token|auth|pwd|sig)(["']?\s*[:=]\s*)(["']?)([^\s,;"'&)\]}>]+)\3/gi,
    (full, key: string, sep: string, quote: string, val: string) => {
      if (val.startsWith("[REDACTED")) return full;
      const low = val.toLowerCase();
      if (["true", "false", "null", "none", "required", "invalid"].includes(low)) return full;
      if (key.toLowerCase() === "token" && /^\d{1,5}$/.test(val)) return full;
      return `${key}${sep}${quote}[REDACTED]${quote}`;
    },
  );
  // 本机用户主目录（macOS / Linux / Windows）与 UNC 共享路径
  s = s.replace(/\/Users\/[^/\s"'`<>),;]+/g, "~");
  s = s.replace(/\/home\/[^/\s"'`<>),;]+/g, "~");
  s = s.replace(/[A-Za-z]:\\Users\\[^\\\s"'`<>),;]+/gi, "%USERPROFILE%");
  s = s.replace(/[A-Za-z]:\/Users\/[^/\s"'`<>),;]+/gi, "%USERPROFILE%");
  s = s.replace(/(^|[^\\])\\\\[^\\\s"'`<>]+(\\[A-Za-z0-9._$-]+)/g, "$1\\\\<private-host>$2");
  // URL 中内网主机名（*.local/*.internal/*.lan/*.corp/*.intranet/*.home.arpa 或单标签内网名，排除 localhost）
  s = s.replace(
    /\b(https?|wss?):\/\/((?:[A-Za-z0-9-]+\.)+(?:local|internal|lan|corp|intranet|home\.arpa)|(?!(?:localhost)\b)[A-Za-z][A-Za-z0-9-]{1,62})(?::\d{1,5})?(?=[/?#\s"'`<>),]|$)/gi,
    "$1://<private-host>",
  );
  // 私网 IPv6（fe80:: / fc00:: / fd00::）
  s = s.replace(/\[(?:fe80|fc[0-9a-f]{2}|fd[0-9a-f]{2}):[0-9a-f:.%]+\](?::\d{1,5})?/gi, "<private-ipv6>");
  // 私网 IPv4（10.x / 172.16-31.x / 192.168.x / 100.64-127.x / 169.254.x）
  s = s.replace(
    /\b(?:10\.\d{1,3}\.\d{1,3}\.\d{1,3}|192\.168\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[0-1])\.\d{1,3}\.\d{1,3}|100\.(?:6[4-9]|[7-9]\d|1[01]\d|12[0-7])\.\d{1,3}\.\d{1,3}|169\.254\.\d{1,3}\.\d{1,3})(?::\d{1,5})?\b/g,
    "<private-ip>",
  );
  // 裸内网域名
  s = s.replace(/\b(?:[A-Za-z0-9-]+\.)+(?:local|internal|lan|corp|intranet|home\.arpa)(?::\d{1,5})?\b/gi, "<private-host>");
  return s.trim();
}

/** 检测文本中是否含需要自动脱敏的敏感片段（用于编辑器实时提醒）。 */
export function hasSensitiveDiagnosticContent(text: string): boolean {
  if (!text.trim()) return false;
  return sanitizeDiagnosticText(text) !== text.trim();
}

export function osDisplayLabel(os?: string | null, arch?: string | null): string {
  const norm = (os ?? "").toLowerCase();
  const base =
    norm === "macos" || norm === "darwin"
      ? "macOS"
      : norm === "windows" || norm === "win32"
        ? "Windows"
        : norm === "linux"
          ? "Linux"
          : os || "未知系统";
  return arch ? `${base} (${arch})` : base;
}

export interface CachedBootMeta {
  version: string;
  build_tag?: string | null;
  build_commit?: string | null;
  os: string;
  arch?: string;
}

export function cacheBootAppMeta(info: AppInfo) {
  try {
    const meta: CachedBootMeta = {
      version: info.version,
      build_tag: info.build_tag ?? null,
      build_commit: info.build_commit ?? null,
      os: info.os,
      arch: info.arch,
    };
    localStorage.setItem(APP_META_KEY, JSON.stringify(meta));
  } catch {
    /* 忽略受限存储 */
  }
}

export function readCachedBootAppMeta(): CachedBootMeta | null {
  try {
    const raw = localStorage.getItem(APP_META_KEY);
    if (!raw) return null;
    return JSON.parse(raw) as CachedBootMeta;
  } catch {
    return null;
  }
}

/** 记录前端关键错误/状态事件至内存环缓冲，并同步至桌面端滚动日志文件。 */
export function recordClientDiagnosticEvent(
  level: "info" | "warn" | "error",
  source: string,
  message: string,
) {
  const clean = sanitizeDiagnosticText(message).slice(0, 600);
  if (!clean) return;
  clientEvents.push({
    ts_ms: Date.now(),
    level,
    source: source.slice(0, 32),
    message: clean,
  });
  if (clientEvents.length > MAX_CLIENT_EVENTS) {
    clientEvents.splice(0, clientEvents.length - MAX_CLIENT_EVENTS);
  }
  try {
    api.diagnosticsRecordClientEvent?.(level, source, clean).catch(() => {});
  } catch {
    /* 忽略离线或测试环境未注入命令 */
  }
}

export function clearClientDiagnosticEventsForTest() {
  clientEvents.length = 0;
}

/** 带原生 Tauri 剪贴板命令与 execCommand 多级兜底的剪贴板写入，规避 Windows WebView2 异步采集后失焦/激活态过期报错。 */
export async function copyTextToClipboard(text: string): Promise<boolean> {
  const inTauriRuntime =
    typeof window !== "undefined" &&
    "__TAURI_INTERNALS__" in window &&
    typeof api.copyToClipboard === "function";
  if (inTauriRuntime) {
    try {
      await api.copyToClipboard(text);
      return true;
    } catch {
      /* 继续回退 Web API */
    }
  }
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* 回退到原生命令或 textarea 选区复制 */
  }
  if (!inTauriRuntime && typeof api.copyToClipboard === "function") {
    try {
      await api.copyToClipboard(text);
      return true;
    } catch {
      /* 继续回退 execCommand */
    }
  }
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.top = "-9999px";
    ta.style.left = "-9999px";
    ta.style.opacity = "0";
    document.body.appendChild(ta);
    ta.focus();
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}

function fmtIsoShort(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms) || ms <= 0) return "--:--:--";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

function fmtClock(ms: number | null | undefined): string {
  if (!ms || !Number.isFinite(ms) || ms <= 0) return "--:--:--";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

const CATEGORY_LABELS: Record<NonNullable<FeedbackContext["category"]>, string> = {
  dispatch: "派活 / 执行失败",
  bug: "界面或功能异常",
  onboarding: "首装引导卡住",
  collab: "Hub / 飞书协作异常",
  suggestion: "使用建议",
};

const FEISHU_STATE_LABEL: Record<string, string> = {
  connected: "已连接",
  connecting: "连接中",
  reconnecting: "重连中",
  failed: "连接失败",
  disabled: "未启动",
  unconfigured: "未配置",
  unreachable: "探测不可达",
  timeout: "探测超时",
  not_logged_in: "未登录团队中心",
};

const CODEX_CFG_STATUS_LABEL: Record<string, string> = {
  ok: "正常",
  missing: "未生成（首次使用正常）",
  wrong_bool: "存在布尔开关类型错误",
  parse_error: "TOML 语法解析失败",
  other_error: "校验异常",
  timeout: "校验超时",
};

function shortId(id: string | null | undefined): string {
  if (!id) return "—";
  return id;
}

/** 构建面向飞书 / 私聊 / GitHub Issue 的全量脱敏结构化 Markdown 诊断报告。 */
export function buildFullDiagnosticReport(input: FullDiagnosticInput): FullDiagnosticReport {
  const snap = input.snapshot;
  const opts = {
    includeRawErrors: input.options?.includeRawErrors ?? true,
    includeTransitions: input.options?.includeTransitions ?? true,
    includeLogTail: input.options?.includeLogTail ?? true,
  };

  const version = snap?.app.version ?? input.env?.app_version ?? input.appInfo?.version ?? "unknown";
  const tag = snap?.app.build_tag ?? input.env?.build_tag ?? input.appInfo?.build_tag ?? null;
  const commit = snap?.app.build_commit ?? input.env?.build_commit ?? input.appInfo?.build_commit ?? null;
  const versionLabel = tag || version;
  const commitLabel = commit || "unknown";
  const osArchLabel = osDisplayLabel(
    snap?.app.os ?? input.env?.os ?? input.appInfo?.os,
    snap?.app.arch ?? input.env?.arch ?? input.appInfo?.arch,
  );
  const collectedAt = fmtIsoShort(snap?.collected_at_ms ?? Date.now());

  const cleanTitle = sanitizeDiagnosticText(input.feedback.title);
  const cleanPhenomenon = sanitizeDiagnosticText(input.feedback.phenomenon);
  const cleanExpected = sanitizeDiagnosticText(input.feedback.expected);
  const cleanRepro = sanitizeDiagnosticText(input.feedback.reproSteps);

  const lines: string[] = [
    "## DevPulse 诊断反馈（已自动脱敏）",
    "",
    `- **问题类型**：${CATEGORY_LABELS[input.feedback.category] ?? input.feedback.category}`,
    ...(cleanTitle ? [`- **问题标题**：${cleanTitle}`] : []),
    `- **采集时间**：${collectedAt}`,
    "",
    "### 1. 用户反馈",
    `- **现象**：${cleanPhenomenon || "（未填写）"}`,
    `- **期望结果**：${cleanExpected || "（未填写）"}`,
    `- **复现步骤**：${cleanRepro ? `\n${cleanRepro.split("\n").map((l) => `  ${l}`).join("\n")}` : "（未填写）"}`,
    "",
    "### 2. App 版本与运行环境",
    `- **App 版本 / 提交号**：\`${versionLabel}\` / \`${commitLabel}\``,
    `- **操作系统**：${osArchLabel}`,
    ...(snap
      ? [`- **数据 Schema / Hub 协议**：SQLite v${snap.app.schema_version} · Protocol v${snap.app.protocol_version}`]
      : []),
    `- **本地规模**：${input.projectCount} 个项目（本地目录 ${input.localProjectCount} 个），${input.taskCount} 个任务`,
  ];

  // 3. Agent 与模型 + 任务/会话 ID
  const ctx = snap?.active_context ?? null;
  const effectiveAgent = input.context?.agentId ?? ctx?.engine ?? input.selectedAgentId ?? snap?.agents.default_agent ?? "未知";
  const effectiveModel = input.context?.model ?? ctx?.model ?? input.selectedModel ?? snap?.agents.default_model ?? "默认";
  const effectiveEffort = input.context?.effort ?? ctx?.effort ?? input.selectedEffort ?? snap?.agents.default_effort ?? null;
  const taskId = input.context?.taskId ?? ctx?.task_id ?? null;
  const sessionId = input.context?.sessionId ?? ctx?.session_id ?? null;
  const turnId = input.context?.turnId ?? ctx?.turn_id ?? null;

  const installedAgents = snap
    ? snap.agents.items.filter((a) => a.found)
    : input.discoveredAgents.filter((a) => a.found);
  const enabledCount = snap
    ? snap.agents.enabled_count
    : input.discoveredAgents.filter((a) => a.enabled).length;

  let probeLine = "未执行探活";
  if (effectiveAgent === "codex" && input.codexProbe) {
    const p = input.codexProbe;
    probeLine = codexState(p) === "ready"
      ? `Codex 就绪（${p.account_type ?? "已登录"}${p.plan_type ? ` / ${p.plan_type}` : ""}，${p.elapsed_ms}ms）`
      : `Codex 异常（state=${codexState(p)}, found=${p.found}, app_server=${p.app_server_ok}, logged_in=${p.logged_in}${p.error ? `, err=${sanitizeDiagnosticText(p.error)}` : ""}）`;
  } else if (input.agentProbe) {
    const p = input.agentProbe;
    probeLine = p.ok
      ? `${p.name} 就绪（${p.protocol_info ?? p.driver}，${p.elapsed_ms}ms）`
      : `${p.name} 异常（state=${agentState(p)}, found=${p.found}${p.error ? `, err=${sanitizeDiagnosticText(p.error)}` : ""}）`;
  }

  lines.push(
    "",
    "### 3. Agent、模型与任务 / 会话上下文",
    `- **当前 Agent 与模型**：\`${effectiveAgent}\` · 模型 \`${effectiveModel}\`${effectiveEffort ? ` · 推理强度 \`${effectiveEffort}\`` : ""}${snap ? ` · 权限模式 \`${snap.agents.runtime_mode}\`` : ""}`,
    `- **任务 / 会话 / 回合 ID**：task=\`${shortId(taskId)}\` · session=\`${shortId(sessionId)}\`${turnId ? ` · turn=\`${turnId}\`` : ""}${ctx?.turn_ordinal ? ` (#${ctx.turn_ordinal})` : ""}`,
  );
  if (ctx) {
    lines.push(
      `- **任务与会话状态**：task=\`${ctx.task_status}\`${ctx.task_scratch ? " (临时会话)" : ""} · session=\`${ctx.session_status ?? "—"}\` · turn=\`${ctx.turn_status ?? "—"}\` · 工作区=\`${ctx.workspace_mode ?? "—"}\`${ctx.engine_thread_id ? ` · 引擎线程=\`${ctx.engine_thread_id}\`` : ""}`,
    );
  }
  lines.push(`- **Agent 探活**：${probeLine}`);
  lines.push(
    `- **本机 Agent**（已装 ${installedAgents.length} / 已启 ${enabledCount}）：${
      installedAgents.length > 0
        ? installedAgents
            .map((a) => `${a.name}(\`${a.id}\`${a.version ? ` v${a.version.replace(/^v/i, "")}` : ""}${a.enabled ? "·启" : "·停"})`)
            .join("、")
        : "未检测到已安装 CLI"
    }`,
  );

  // 4. 配置自检结果
  const cfg = snap?.config_check ?? null;
  const gitLp = cfg ? cfg.git_longpaths_enabled : input.env?.git.longpaths_enabled;
  const gitLpSuffix = gitLp === true ? " · core.longpaths=true" : gitLp === false ? " · core.longpaths=未开启" : "";
  const gitText = cfg
    ? cfg.git_ok
      ? `正常（Git ${cfg.git_version ?? "已安装"}${gitLpSuffix}）`
      : `异常（${cfg.git_error ?? "未检测到 Git"}）`
    : input.env
      ? input.env.git.ok
        ? `正常（Git ${input.env.git.version ?? "已安装"}${gitLpSuffix}）`
        : `异常（${sanitizeDiagnosticText(input.env.git.error ?? "未检测到 Git")}）`
      : "未检测";
  const codexCfgText = cfg
    ? `${CODEX_CFG_STATUS_LABEL[cfg.codex_config_status] ?? cfg.codex_config_status}${cfg.codex_config_issue_keys.length > 0 ? `（问题键：${cfg.codex_config_issue_keys.join(", ")}）` : ""}${cfg.codex_config_summary && cfg.codex_config_status !== "ok" ? ` — ${cfg.codex_config_summary}` : ""}`
    : "未检测";
  const dirSource = cfg?.data_dir_source ?? input.env?.data_dir_source ?? "unknown";
  const dirSourceZh = dirSource === "env" ? "环境变量" : dirSource === "custom" ? "自定义目录" : dirSource === "default" ? "默认目录" : "未知";
  const onCDrive = cfg?.data_dir_on_c_drive ?? input.env?.data_dir_on_c_drive ?? false;
  const storageText = `${dirSourceZh}${onCDrive ? "（位于 C 盘）" : ""}${cfg ? (cfg.exec_dir_separate ? " · 执行区独立目录" : " · 执行区跟随数据目录") : ""}`;

  lines.push(
    "",
    "### 4. 配置自检结果",
    `- **Git 环境**：${gitText}`,
    `- **Codex config.toml**：${codexCfgText}`,
    `- **数据与执行目录**：${storageText}`,
    `- **凭据库迁移**：${cfg ? (cfg.hub_migration_pending ? "异常（待重试迁移）" : "正常") : "未检测"}`,
  );
  if (input.funnel) {
    lines.push(
      `- **首装漏斗**：${input.funnel.completedCount}/${input.funnel.totalCount} 步就绪（${input.funnel.steps.map((s) => `${s.title}:${s.status}`).join(" / ")}）`,
    );
  }

  // 5. Hub 健康与版本
  lines.push("", "### 5. Hub 健康与版本");
  if (snap && snap.hubs.length > 0) {
    for (const h of snap.hubs) {
      const healthPart = h.reachable
        ? `在线（${h.latency_ms ?? 0}ms） · v${h.version ?? "?"} (\`${h.commit ?? "unknown"}\`) · Schema v${h.schema ?? "?"}${h.protocol_ok === false ? ` · 协议不兼容(${h.protocol_error ?? ""})` : ""}${h.closed ? " · 已关闭" : ""}${h.migration_status && h.migration_status !== "active" ? ` · 迁移态=${h.migration_status}` : ""}`
        : `不可达（${h.health_error ?? "连接失败"}）`;
      const streamPart = h.stream_mode
        ? `SSE流=${h.stream_mode}${h.stream_connected ? "(connected)" : "(offline)"} seq=${h.stream_last_seq ?? 0}${h.stream_error ? ` err=${h.stream_error}` : ""}`
        : "SSE流=未建立";
      lines.push(`- **${sanitizeDiagnosticText(h.team_name)}**（\`${h.url_masked}\`，登录=${h.connected ? "已登录" : "未登录"}）：${healthPart}；${streamPart}`);
    }
  } else if (input.hubSpaces.length > 0) {
    const connected = input.hubSpaces.filter((h) => h.connected).length;
    lines.push(`- 已配置 ${input.hubSpaces.length} 个团队空间（已登录 ${connected} 个，尚未完成实时健康探测）`);
  } else {
    lines.push("- 个人空间模式（未配置团队 Hub）");
  }

  // 6. 飞书连接状态
  lines.push("", "### 6. 飞书连接状态");
  if (snap) {
    if (snap.feishu.hub_bots.length > 0) {
      for (const hb of snap.feishu.hub_bots) {
        const stLabel = FEISHU_STATE_LABEL[hb.state] ?? hb.state;
        const extras = [
          hb.brand ? `品牌=${hb.brand}` : null,
          hb.stage ? `阶段=${hb.stage}` : null,
          hb.last_error_code ? `错误码=${hb.last_error_code}` : null,
          hb.reconnects != null ? `重连=${hb.reconnects}` : null,
          hb.events_received != null ? `收事件=${hb.events_received}` : null,
          hb.last_error ? `原因=${hb.last_error}` : null,
          hb.probe_error ? `探测异常=${hb.probe_error}` : null,
        ].filter(Boolean);
        lines.push(`- **团队 Hub 飞书机器人（${sanitizeDiagnosticText(hb.team_name)}）**：${stLabel}（configured=${hb.configured}, enabled=${hb.enabled}${extras.length ? `；${extras.join(" · ")}` : ""}）`);
      }
    }
    const pb = snap.feishu.personal_bot;
    const pbLabel = FEISHU_STATE_LABEL[pb.state] ?? pb.state;
    const pbExtras = [
      `品牌=${pb.brand}`,
      pb.stage ? `阶段=${pb.stage}` : null,
      pb.last_error_code ? `错误码=${pb.last_error_code}` : null,
      `重连=${pb.reconnects}`,
      `收事件=${pb.events_received}`,
      pb.last_error ? `原因=${pb.last_error}` : null,
    ].filter(Boolean);
    lines.push(`- **本机个人飞书机器人**：${pbLabel}（configured=${pb.configured}, enabled=${pb.enabled}；${pbExtras.join(" · ")}）`);
    const pd = snap.feishu.personal_docs;
    lines.push(
      `- **本机飞书文档同步**：${pd.configured ? "已配置应用" : "未配置"} · OAuth ${pd.oauth_bound ? "已绑定" : "未绑定"} · 绑定源 ${pd.binding_count} 个 · 轮询 ${pd.poll_enabled ? `开启(${pd.poll_interval_secs}s)` : "关闭"}`,
    );
  } else {
    lines.push("- 未采集（等待后端快照）");
  }

  // 7. 错误原始报错
  const mergedErrors: { source: string; message: string }[] = [];
  const pushErr = (source: string, raw: string | null | undefined) => {
    const clean = sanitizeDiagnosticText(raw);
    if (!clean) return;
    if (mergedErrors.some((e) => e.message === clean)) return;
    mergedErrors.push({ source, message: clean.slice(0, 1200) });
  };
  pushErr(input.context?.stage ?? "context", input.context?.errorRaw);
  for (const e of snap?.raw_errors ?? []) {
    pushErr(e.source, e.message);
  }
  if (opts.includeRawErrors) {
    lines.push("", "### 7. 错误原始报错（已脱敏）");
    if (mergedErrors.length > 0) {
      lines.push("```text");
      for (const e of mergedErrors.slice(0, 8)) {
        lines.push(`[${e.source}] ${e.message}`);
      }
      lines.push("```");
    } else {
      lines.push("- 无最近报错记录");
    }
  }

  // 8. 最近状态流转
  const transitions: StatusTransition[] = snap?.recent_transitions ?? [];
  if (opts.includeTransitions) {
    lines.push("", "### 8. 最近状态流转");
    if (transitions.length > 0) {
      for (const tr of transitions.slice(-20)) {
        const arrow = tr.from_status ? `${tr.from_status} → ${tr.to_status}` : tr.to_status;
        const idShort = tr.entity_id.length > 14 ? `${tr.entity_id.slice(0, 14)}…` : tr.entity_id;
        lines.push(
          `- \`${fmtClock(tr.ts_ms)}\` [${tr.entity}] \`${idShort}\` ${arrow}${tr.detail ? ` — ${sanitizeDiagnosticText(tr.detail)}` : ""}`,
        );
      }
    } else {
      lines.push("- 暂无状态流转记录");
    }
  }

  // 9. 关键日志尾部
  const logEntries: DiagnosticLogEntry[] = [...(snap?.log_tail ?? [])];
  for (const ce of clientEvents) {
    if (!logEntries.some((x) => x.source === ce.source && x.message === ce.message && Math.abs(x.ts_ms - ce.ts_ms) < 2000)) {
      logEntries.push(ce);
    }
  }
  logEntries.sort((a, b) => a.ts_ms - b.ts_ms);
  const tailLogs = logEntries.slice(-30);
  if (opts.includeLogTail) {
    lines.push("", "### 9. 关键日志尾部（已脱敏）");
    if (tailLogs.length > 0) {
      lines.push("```text");
      for (const l of tailLogs) {
        lines.push(`${fmtClock(l.ts_ms)} [${l.level.toUpperCase()}] [${l.source}] ${sanitizeDiagnosticText(l.message)}`);
      }
      lines.push("```");
    } else {
      lines.push("- 暂无关键日志记录");
    }
  }

  const markdown = lines.join("\n");

  const compactParts = [
    `**问题类型**：${CATEGORY_LABELS[input.feedback.category] ?? input.feedback.category}`,
    "### 用户反馈",
    `- 现象：${cleanPhenomenon || "（未填写）"}`,
    cleanExpected ? `- 期望：${cleanExpected}` : null,
    cleanRepro ? `- 复现步骤：${cleanRepro.slice(0, 300)}` : null,
    "",
    "### 核心环境（已脱敏）",
    `- App: \`${versionLabel}\` (\`${commitLabel}\`) · ${osArchLabel}`,
    `- Agent/Model: \`${effectiveAgent}\` / \`${effectiveModel}\``,
    taskId ? `- Task/Session: \`${taskId}\` / \`${shortId(sessionId)}\`` : null,
    `- Git: ${gitText} · Codex配置: ${codexCfgText}`,
    snap && snap.hubs.length > 0
      ? `- Hub: ${snap.hubs.map((h) => `${sanitizeDiagnosticText(h.team_name)}(${h.reachable ? `v${h.version ?? "?"}@${h.commit ?? "?"}` : "不可达"}, stream=${h.stream_mode ?? "-"})`).join("；")}`
      : "- Hub: 个人空间",
    snap
      ? `- 飞书: 个人机器人=${FEISHU_STATE_LABEL[snap.feishu.personal_bot.state] ?? snap.feishu.personal_bot.state}${snap.feishu.hub_bots.length ? `；Hub=${snap.feishu.hub_bots.map((b) => `${sanitizeDiagnosticText(b.team_name)}:${FEISHU_STATE_LABEL[b.state] ?? b.state}`).join(",")}` : ""}`
      : null,
    mergedErrors.length > 0 ? `\n### 脱敏报错\n\`\`\`text\n${mergedErrors[0].message.slice(0, 450)}\n\`\`\`` : null,
  ].filter((x): x is string => Boolean(x));

  return {
    versionLabel,
    commitLabel,
    osArchLabel,
    markdown,
    compactBody: compactParts.join("\n"),
  };
}
