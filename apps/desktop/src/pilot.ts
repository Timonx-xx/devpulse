import type {
  AgentDiscovery,
  AgentProbe,
  AppInfo,
  CodexProbe,
  HubSpaceState,
  PilotEnvCheck,
  ProbeState,
  ProjectView,
  Task,
  TaskBrief,
} from "./api";
import { agentState, codexState } from "./agentProbe";
import { sanitizeDiagnosticText as sanitizeDiagnosticTextCore } from "./diagnostics";

export const DEFAULT_FEEDBACK_REPO = "Timonx-xx/miaomo";
export const MAX_GITHUB_ISSUE_URL_LEN = 3800;

export type PilotStage = "git" | "agent" | "project" | "dispatch" | "team" | "update";

export type PilotErrorCategory =
  | "git_missing"
  | "git_clt_missing"
  | "git_longpaths_disabled"
  | "git_not_repo"
  | "git_empty_repo"
  | "git_worktree"
  | "codex_config_corrupt"
  | "agent_missing"
  | "agent_not_logged_in"
  | "agent_timeout"
  | "quota_or_rate_limit"
  | "network"
  | "permission"
  | "invite_invalid"
  | "setup_token_required"
  | "setup_token_invalid"
  | "team_already_initialized"
  | "team_unreachable"
  | "auth_failed"
  | "unknown";

export type PilotActionKind =
  | "recheck"
  | "enable_git_longpaths"
  | "open_agents"
  | "enable_agents"
  | "add_project"
  | "use_scratch"
  | "use_in_place"
  | "open_team"
  | "open_feedback"
  | "repair_codex_config"
  | "open_codex_config";

export interface HumanErrorHint {
  category: PilotErrorCategory;
  title: string;
  summary: string;
  steps: string[];
  command?: string;
  action?: PilotActionKind;
  raw?: string;
}

export type FunnelStepId = "git" | "agent" | "workspace" | "first_dispatch";
export type FunnelStepStatus = "done" | "pending" | "checking" | "error";

export interface PilotFunnelStep {
  id: FunnelStepId;
  title: string;
  status: FunnelStepStatus;
  detail: string;
  hint?: HumanErrorHint;
  primaryAction?: { label: string; kind: PilotActionKind };
  secondaryAction?: { label: string; kind: PilotActionKind };
}

export interface PilotFunnelState {
  steps: PilotFunnelStep[];
  completedCount: number;
  totalCount: number;
  allReadyToDispatch: boolean;
  firstTaskSucceeded: boolean;
  hasBlocker: boolean;
  firstBlocker: PilotFunnelStep | null;
}

export interface PilotFunnelInput {
  env: PilotEnvCheck | null;
  envChecking: boolean;
  envError: string | null;
  discoveredAgents: AgentDiscovery[];
  agentsScanning: boolean;
  selectedAgentId: string;
  codexProbe: CodexProbe | null;
  agentProbe: AgentProbe | null;
  agentProbing: boolean;
  projects: ProjectView[];
  selectedProjectId: string;
  inTeam: boolean;
  scratch: boolean;
  tasks: Task[];
  briefs: Record<string, TaskBrief>;
  lastFailure: { stage: PilotStage; raw: string } | null;
}

export interface FeedbackContext {
  stage?: PilotStage;
  category?: "onboarding" | "dispatch" | "bug" | "collab" | "suggestion";
  title?: string;
  errorRaw?: string;
  hintSummary?: string;
  phenomenon?: string;
  expected?: string;
  reproSteps?: string;
  taskId?: string;
  sessionId?: string;
  turnId?: string;
  agentId?: string;
  model?: string | null;
  effort?: string | null;
}

export interface DiagnosticReportInput {
  appInfo: AppInfo | null;
  env: PilotEnvCheck | null;
  discoveredAgents: AgentDiscovery[];
  selectedAgentId?: string | null;
  codexProbe?: CodexProbe | null;
  agentProbe?: AgentProbe | null;
  hubSpaces: HubSpaceState[];
  projectCount: number;
  localProjectCount: number;
  taskCount: number;
  funnel?: PilotFunnelState | null;
  issueSummary?: string;
  issueCategory?: FeedbackContext["category"];
  lastErrorRaw?: string | null;
  lastErrorStage?: PilotStage | null;
}

export interface DiagnosticReport {
  versionLabel: string;
  osArchLabel: string;
  markdown: string;
  compactBody: string;
}

/** 严格脱敏诊断与错误文本：清除密钥、Token、JWT、URL 内联凭据、查询串密钥、本机用户名路径、UNC 及内网地址。 */
export function sanitizeDiagnosticText(raw: string | null | undefined): string {
  return sanitizeDiagnosticTextCore(raw);
}

export function osLabel(os?: string | null, arch?: string | null): string {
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

/** 将首装与派活各步骤中的底层报错翻译为人话原因 + 可执行下一步。 */
export function humanizePilotError(
  rawInput: unknown,
  stage: PilotStage = "dispatch",
  opts?: { os?: string | null; agentName?: string; installHint?: string; loginHint?: string },
): HumanErrorHint {
  const rawStr = typeof rawInput === "string"
    ? rawInput
    : rawInput instanceof Error
      ? rawInput.message
      : rawInput == null
        ? ""
        : String(rawInput);
  const cleanRaw = sanitizeDiagnosticText(rawStr);
  const low = cleanRaw.toLowerCase();
  const isWin = (opts?.os ?? "").toLowerCase().includes("win");
  const isMac = (opts?.os ?? "").toLowerCase().includes("mac") || (opts?.os ?? "").toLowerCase().includes("darwin");
  const agentName = opts?.agentName || "当前 Agent";
  const isCodexLike = !opts?.agentName || opts.agentName.toLowerCase() === "codex";
  const installHint = opts?.installHint || (isCodexLike ? "npm i -g @openai/codex" : undefined);
  const loginHint = opts?.loginHint || (isCodexLike ? "codex login" : undefined);

  // 0. Codex config.toml 类型错误（常见：features / mcp_servers.*.enabled 被写成表而非布尔）
  if (
    (low.includes("config.toml") &&
      (low.includes("invalid type") ||
        low.includes("expected a boolean") ||
        low.includes("expected boolean") ||
        low.includes("invalid configuration") ||
        low.includes("toml") ||
        low.includes("bootstrap configuration"))) ||
    (low.includes("failed to load bootstrap configuration") &&
      (low.includes("expected a boolean") || low.includes("expected boolean") || low.includes("invalid type")))
  ) {
    const lineMatch = cleanRaw.match(/config\.toml[:：]\s*(\d+)/i);
    const lineHint = lineMatch ? `（定位到第 ${lineMatch[1]} 行）` : "";
    return {
      category: "codex_config_corrupt",
      title: `Codex 配置文件类型错误${lineHint}`,
      summary: "本机 Codex 的 config.toml 中存在开关项类型错误（例如把布尔开关写成了表/map），导致启动或连通失败。下方已直接定位报错行与具体开关。",
      steps: [
        "核对下方展示的报错行原文、上下文与具体开关名，直接点击「设为 true」或「设为 false」",
        "Miaomo 会先自动生成 .bak 备份、改写并通过校验（失败自动回滚），随后自动重跑 AI 连通测试",
      ],
      action: "repair_codex_config",
      raw: cleanRaw,
    };
  }

  // 1. macOS Xcode CLT 弹窗未完成
  if (low.includes("xcode-select") || low.includes("command line developer tools") || low.includes("命令行开发者工具")) {
    return {
      category: "git_clt_missing",
      title: "需要先完成 macOS 命令行工具安装",
      summary: "系统里的 git 只是占位入口，需要先安装 Apple 命令行工具。",
      steps: [
        "在终端运行 xcode-select --install 并点「安装」",
        "安装完成后回到 Miaomo 点「重新检测」",
      ],
      command: "xcode-select --install",
      action: "recheck",
      raw: cleanRaw,
    };
  }

  // 2. Git 未安装或不在 PATH
  if (
    stage === "git" ||
    low.includes("未找到 git") ||
    low.includes("未检测到 git") ||
    low.includes("git not found") ||
    (low.includes("git") && (low.includes("enoent") || low.includes("program not found") || low.includes("无法启动 git")))
  ) {
    return {
      category: "git_missing",
      title: "本机还没有安装 Git（或未加入 PATH）",
      summary: "Miaomo 需要用本机 Git 来读取分支和创建隔离工作区，避免直接弄乱你的代码目录。",
      steps: isWin
        ? [
            "从 git-scm.com 下载并安装 Git for Windows（安装过程保持默认勾选加入 PATH）",
            "装完后重新打开一个终端验证 git --version，再点「重新检测」或重启 Miaomo",
          ]
        : isMac
          ? [
              "在终端运行 xcode-select --install（或 brew install git）安装 Git",
              "装完后运行 git --version 确认有版本号，再回这里点「重新检测」",
            ]
          : [
              "安装 Git 并确认新开的终端能直接运行 git --version",
              "安装完成后回到 Miaomo 点「重新检测」",
            ],
      command: isMac ? "xcode-select --install" : "git --version",
      action: "recheck",
      raw: cleanRaw,
    };
  }

  // 2.5 Windows Git 长路径未开启（Filename too long / core.longpaths）
  if (
    low.includes("filename too long") ||
    low.includes("core.longpaths") ||
    low.includes("longpaths") ||
    low.includes("path too long") ||
    low.includes("文件名太长") ||
    low.includes("路径过长")
  ) {
    return {
      category: "git_longpaths_disabled",
      title: "Windows Git 尚未开启长路径支持（core.longpaths）",
      summary: "仓库内部分文件路径超过 Windows 默认 260 字符限制，导致 Git 或 Agent 在检出/工作区操作时失败。",
      steps: [
        "点击下方「一键开启 core.longpaths」（等同于执行 git config --global core.longpaths true）",
        "开启完成后重新检测或重试刚才的操作",
      ],
      command: "git config --global core.longpaths true",
      action: "enable_git_longpaths",
      raw: cleanRaw,
    };
  }

  // 3. 空 Git 仓库（没有任何提交导致 worktree 失败）
  if (
    low.includes("invalid reference: head") ||
    low.includes("not a valid object name: 'head'") ||
    low.includes("ambiguous argument 'head'") ||
    low.includes("unborn branch") ||
    (low.includes("worktree") && low.includes("head"))
  ) {
    return {
      category: "git_empty_repo",
      title: "这个 Git 仓库还没有任何提交，无法创建隔离工作区",
      summary: "刚 git init 的空仓库没有初始提交（HEAD），隔离工作区需要基于一个已有提交切出分支。",
      steps: [
        "方式一：在输入框下方把「隔离工作区」改为「直接改项目目录」后重新发送",
        "方式二：先在仓库目录提交一次初始提交（git commit --allow-empty -m \"chore: init\"）",
      ],
      command: 'git commit --allow-empty -m "chore: init"',
      action: "use_in_place",
      raw: cleanRaw,
    };
  }

  // 4. 非 Git 目录 / 项目目录不存在
  if (
    low.includes("not a git repository") ||
    low.includes("项目目录不存在") ||
    low.includes("目录不存在")
  ) {
    return {
      category: "git_not_repo",
      title: low.includes("不存在") ? "项目本地目录不存在或已被移动" : "选中的文件夹还不是 Git 仓库",
      summary: low.includes("不存在")
        ? "原绑定的文件夹找不到了，需要重新选择目录。"
        : "普通文件夹也可以先用「临时会话」聊，但改项目代码建议选择包含 .git 的代码仓库根目录。",
      steps: [
        "重新选择一个有效的本机 Git 仓库目录",
        "如果只想先试用对话，勾选下方「临时会话」即可直接发任务",
      ],
      action: "add_project",
      raw: cleanRaw,
    };
  }

  // 5. Git worktree 其他错误（分支占用/权限等）
  if (low.includes("worktree") || low.includes("already checked out") || low.includes("工作区")) {
    const firstLine = cleanRaw
      .split(/\r?\n/)
      .map((l) => l.trim())
      .find((l) => l.length > 0);
    const detailSuffix = firstLine ? `原始报错：${firstLine.slice(0, 140)}` : "";
    return {
      category: "git_worktree",
      title: "创建隔离工作区失败",
      summary: detailSuffix
        ? `Git 无法在当前仓库建立独立工作目录（${detailSuffix}）。`
        : "Git 无法在当前仓库建立独立工作目录（可能是仓库锁文件残留、路径权限不足或磁盘空间不足）。",
      steps: [
        "系统通常会自动降级为「直接改原项目目录」并保留分支保护提示；若当前未降级，可点下方按钮切换后继续",
        "如需恢复独立工作区，请检查仓库锁文件（如 .git/index.lock）、目录权限与磁盘余量后重新检测",
      ],
      action: "use_in_place",
      raw: cleanRaw,
    };
  }

  // 6. 团队连接 / 初始化口令 / 邀请码相关错误
  if (
    stage === "team" ||
    low.includes("初始化口令") ||
    low.includes("setup_token") ||
    low.includes("devpulse_hub_setup_token") ||
    low.includes("已初始化") ||
    low.includes("邀请码") ||
    low.includes("invite") ||
    low.includes("team hub") ||
    low.includes("团队中心")
  ) {
    if (
      low.includes("初始化口令") ||
      low.includes("setup_token") ||
      low.includes("devpulse_hub_setup_token")
    ) {
      const missing =
        low.includes("请填写") ||
        low.includes("必填") ||
        low.includes("缺少") ||
        low.includes("不能为空") ||
        low.includes("未填写");
      if (missing) {
        return {
          category: "setup_token_required",
          title: "该团队中心要求填写初始化口令",
          summary: "这台服务器启动时开启了初始化口令保护，必须填入正确口令才能创建首位管理员。",
          steps: [
            "向部署这台团队中心的运维或管理员索取初始化口令（环境变量 DEVPULSE_HUB_SETUP_TOKEN 的值）",
            "在上方「初始化口令」输入框粘贴后，重新点击「创建团队并连接」",
            "如果是你自己部署且不需要口令保护，可在服务器移除该环境变量并重启团队中心",
          ],
          action: "open_team",
          raw: cleanRaw,
        };
      }
      return {
        category: "setup_token_invalid",
        title: "初始化口令不正确",
        summary: "团队中心拒绝了本次初始化请求，输入的口令与服务器配置的不一致。",
        steps: [
          "检查是否多复制了空格，或误填成了邀请码 / 团队备份恢复口令",
          "向部署服务器的运维核对环境变量 DEVPULSE_HUB_SETUP_TOKEN 的最新值后重试",
          "注意：只有首次搭建中心才需要初始化口令；加入已有团队请切回「加入已有团队」",
        ],
        action: "open_team",
        raw: cleanRaw,
      };
    }
    if (low.includes("已初始化") || low.includes("already initialized")) {
      return {
        category: "team_already_initialized",
        title: "这台团队中心已经初始化过了",
        summary: "首位管理员账号已经创建，不能重复初始化。",
        steps: [
          "请切到「加入已有团队」，使用已有账号登录或向管理员索取邀请码注册",
          "若确定要清空重搭，需在服务器清空数据目录后重启团队中心",
        ],
        action: "open_team",
        raw: cleanRaw,
      };
    }
    if (low.includes("已关闭") && (stage === "team" || low.includes("团队") || low.includes("中心"))) {
      return {
        category: "permission",
        title: "该团队中心已关闭",
        summary: "管理员已关闭这台团队中心，当前无法初始化、注册或登录。",
        steps: [
          "请联系团队管理员确认是否已迁往新的团队中心地址",
        ],
        action: "open_team",
        raw: cleanRaw,
      };
    }
    if (low.includes("邀请码") || low.includes("invite")) {
      return {
        category: "invite_invalid",
        title: "邀请码无效、已用完或已过期",
        summary: "这个邀请码不能再用于注册新账号。",
        steps: [
          "向团队管理员要一枚新的邀请码",
          "如果你之前已经注册过，直接切到「已有账号登录」标签页",
        ],
        action: "open_team",
        raw: cleanRaw,
      };
    }
    if (low.includes("401") || low.includes("密码") || low.includes("用户名") || low.includes("unauthorized") || low.includes("invalid credentials")) {
      return {
        category: "auth_failed",
        title: "用户名或密码不正确",
        summary: "团队中心拒绝了本次登录凭据。",
        steps: [
          "核对用户名大小写和密码是否输入正确",
          "若忘记密码，请联系团队管理员在「团队 → 通讯录」重置（管理员账号由超级管理员重置；若全部管理员忘记密码，可由运维在服务器执行 devpulse-hub password reset <用户名>）",
        ],
        action: "open_team",
        raw: cleanRaw,
      };
    }
    if (
      low.includes("connection refused") ||
      low.includes("dns") ||
      low.includes("timed out") ||
      low.includes("timeout") ||
      low.includes("error sending request") ||
      low.includes("failed to connect") ||
      low.includes("无法连接") ||
      low.includes("缺少 /api/health")
    ) {
      return {
        category: "team_unreachable",
        title: "连不上团队中心地址",
        summary: "请确认团队中心地址、端口号和当前网络（如公司内网/VPN）都可达。",
        steps: [
          "检查地址是否以 http:// 或 https:// 开头、端口是否写对",
          "如果在公司外访问内网地址，请先连接公司 VPN",
          "个人使用无需连团队中心，可切回「个人空间」直接派活",
        ],
        action: "open_team",
        raw: cleanRaw,
      };
    }
    if (stage === "team") {
      return {
        category: "unknown",
        title: "连接团队中心失败",
        summary: cleanRaw || "团队中心返回了未预期的错误。",
        steps: [
          "核对团队中心地址、账号信息与服务状态后重试",
          "如问题持续，可展开下方技术细节并联系部署服务器的管理员排查",
        ],
        action: "open_team",
        raw: cleanRaw,
      };
    }
  }

  // 7. Agent 未安装 / 找不到 CLI
  if (
    low.includes("未找到") ||
    low.includes("未在 path") ||
    low.includes("not found") ||
    low.includes("enoent") ||
    low.includes("未安装") ||
    low.includes("找不到")
  ) {
    return {
      category: "agent_missing",
      title: `本机未找到 ${agentName} 命令行工具`,
      summary: "Miaomo 会直接调用你本机已装好的 CLI，当前在系统 PATH 和常见安装目录里还没找到它。",
      steps: [
        ...(installHint ? [`先在终端安装：${installHint}`] : [`到「设置 → Agent」查看 ${agentName} 的安装命令或手动指定可执行路径`]),
        ...(loginHint ? [`装完后执行登录：${loginHint}`] : []),
        isWin
          ? "若终端刚装完仍扫不到，请重启 Miaomo 让新版用户 PATH 生效，或到「设置 → Agent」手动指定路径"
          : "装完后点「重新检测」，或到「设置 → Agent」换一个本机已装好的 Agent（支持 Codex / Claude / Gemini / Grok / OpenCode 等）",
      ],
      command: installHint,
      action: "open_agents",
      raw: cleanRaw,
    };
  }

  // 8. 并发上限 / 额度 / 限流（优先于鉴权判断，避免限流误报未授权或登录过期）
  if (
    low.includes("并发任务已达上限") ||
    low.includes("并发任务总数已达上限") ||
    low.includes("并发上限") ||
    (low.includes("限流") && low.includes("bot"))
  ) {
    return {
      category: "quota_or_rate_limit",
      title: `${agentName} 并发任务已达上限（已触发限流）`,
      summary: "当前 Bot 或本机同时进行中/待处理的任务数已达上限，并非未授权或鉴权失效。",
      steps: [
        "等待现有进行中或待处理的 Bot 任务完成、停止或归档后再派发新任务",
        "也可在输入框左下角切换其他本机已就绪的 Agent 继续执行",
      ],
      raw: cleanRaw,
    };
  }

  if (
    low.includes("rate limit") ||
    low.includes("rate_limit") ||
    low.includes("429") ||
    low.includes("quota") ||
    low.includes("usage limit") ||
    low.includes("usage_limit") ||
    low.includes("too many requests") ||
    low.includes("insufficient_quota") ||
    low.includes("resource_exhausted") ||
    low.includes("额度") ||
    low.includes("限流")
  ) {
    return {
      category: "quota_or_rate_limit",
      title: `${agentName} 当前额度不足或触发了限流`,
      summary: "上游模型服务暂时拒绝了本次请求，并非账号未授权或鉴权失效。",
      steps: [
        "稍等片刻后重试，或在输入框左下角切换其他模型 / 其他已登录的 Agent",
        "可在「概览」页查看各 Agent 当前剩余额度与重置时间",
      ],
      action: "open_agents",
      raw: cleanRaw,
    };
  }

  // 9. Bot 未授权 / 鉴权失效（避免误导用户跑 CLI login）
  if (
    low.includes("bot") &&
    (low.includes("未授权") ||
      low.includes("鉴权失效") ||
      low.includes("授权已到期") ||
      low.includes("授权已失效") ||
      low.includes("401") ||
      low.includes("403") ||
      low.includes("unauthorized"))
  ) {
    return {
      category: "agent_not_logged_in",
      title: `${agentName} 未授权或鉴权已失效`,
      summary: "该 Bot 未获当前项目授权、已被停用或授权已到期，并非并发限流。",
      steps: [
        "前往「设置 → Bot」核对项目白名单、远程权限与授权有效期，必要时续期或重新配对",
      ],
      raw: cleanRaw,
    };
  }

  // 10. Agent 未登录 / 鉴权失败
  if (
    low.includes("未登录") ||
    low.includes("not logged in") ||
    low.includes("login") ||
    low.includes("unauthorized") ||
    low.includes("401") ||
    low.includes("403") ||
    low.includes("authentication") ||
    low.includes("api key") ||
    low.includes("auth") ||
    low.includes("鉴权失效") ||
    low.includes("未授权")
  ) {
    return {
      category: "agent_not_logged_in",
      title: `${agentName} 还没有完成登录（或登录态已过期）`,
      summary: "Miaomo 不保存模型密钥，完全复用本机 CLI 的官方登录状态。",
      steps: [
        loginHint
          ? `打开系统终端，运行 ${loginHint} 按提示完成浏览器/账号登录`
          : `打开系统终端启动 ${agentName}，按提示完成账号登录`,
        "确认在终端里单独能跑通一次提问后，回到 Miaomo 点「重新检测」",
      ],
      command: loginHint,
      action: "open_agents",
      raw: cleanRaw,
    };
  }

  // 10. 超时
  if (low.includes("超时") || low.includes("timeout") || low.includes("timed out")) {
    const isSessionNew = low.includes("session/new");
    const isAcp = low.includes("acp") || isSessionNew;
    return {
      category: "agent_timeout",
      title: isSessionNew
        ? `${agentName} 会话初始化（session/new）响应超时`
        : `${agentName} 启动或响应超时`,
      summary: isAcp
        ? "ACP 进程初始化后端、检查登录态或连接模型服务时超时（Windows 常见原因：未继承系统代理环境变量、首次欢迎确认/浏览器登录阻塞，或冷启动较慢）。"
        : "本机 CLI 初始化过慢，或访问模型接口时网络/代理卡住了。",
      steps: isAcp
        ? [
            "点击下方「重新检测」查看分阶段进度（进程启动 → ACP 握手 → session/new）与登录态/代理诊断",
            "系统已按冷启动与历史耗时自动放宽等待；如反复超时，请检查代理与登录态，或在「设置 → Agent」恢复默认并开启专家模式查看探活日志",
          ]
        : [
            "先在系统终端直接运行该 Agent，确认它不会卡在首次欢迎确认或浏览器登录页",
            "检查网络与代理设置是否能正常访问对应模型服务，然后点击「重新检测」",
          ],
      action: "recheck",
      raw: cleanRaw,
    };
  }

  // 11. 网络 / TLS / 代理异常
  if (
    low.includes("econnrefused") ||
    low.includes("econnreset") ||
    low.includes("enotfound") ||
    low.includes("connection refused") ||
    low.includes("connection reset") ||
    low.includes("network") ||
    low.includes("proxy") ||
    low.includes("certificate") ||
    low.includes("tls") ||
    low.includes("ssl") ||
    low.includes("dns") ||
    low.includes("fetch failed")
  ) {
    return {
      category: "network",
      title: "网络连接或代理异常",
      summary: "请求未能正常到达目标服务，常见原因包括代理未开、公司证书拦截或网络波动。",
      steps: [
        "检查代理软件与 VPN 状态，确认终端里可以直接访问对应服务",
        "若持续出现，可点击「反馈与诊断」复制脱敏诊断信息发给维护同学",
      ],
      action: "open_feedback",
      raw: cleanRaw,
    };
  }

  // 12. 权限问题
  if (low.includes("permission denied") || low.includes("access is denied") || low.includes("eacces") || low.includes("拒绝访问")) {
    return {
      category: "permission",
      title: "系统权限不足，无法读取或写入文件",
      summary: "当前目录或命令行程序被系统安全策略拦截。",
      steps: isWin
        ? [
            "确认杀毒软件/Windows Defender 未拦截 Miaomo 或 Agent CLI",
            "检查目标项目目录和数据目录是否具有当前用户读写权限",
          ]
        : [
            "检查 macOS「系统设置 → 隐私与安全性」是否允许访问该文件夹",
            "确认 CLI 文件有可执行权限，或将项目放到当前用户有权限的目录",
          ],
      action: "open_feedback",
      raw: cleanRaw,
    };
  }

  // 兜底
  return {
    category: "unknown",
    title:
      stage === "agent"
        ? `${agentName} 检测未通过`
        : stage === "project"
          ? "添加或准备项目失败"
          : "本次操作未完成",
    summary: cleanRaw || "发生了未归类的异常，建议先重试或复制诊断信息排查。",
    steps: [
      "先点击重试或检查下方原始提示中的关键报错",
      "如果问题反复出现，点「反馈与诊断」一键复制脱敏信息或提 GitHub Issue",
    ],
    action: "open_feedback",
    raw: cleanRaw,
  };
}

/** 按探测结论给提示：只有 CLI 明确回答未登录才让用户去登录，没探测成时如实说明。 */
export function probeHint(state: ProbeState, error: string | null, ctx: { os?: string | null; agentName: string; installHint: string; loginHint: string }): HumanErrorHint {
  if (state === "not_found") return humanizePilotError(`未找到 ${ctx.agentName}`, "agent", ctx);
  if (state === "not_logged_in") return humanizePilotError(`${ctx.agentName} 未登录`, "agent", ctx);
  const raw = error ?? `${ctx.agentName} 没有应答`;
  const hint = humanizePilotError(raw, "agent", ctx);
  if (!["agent_not_logged_in", "agent_missing", "unknown"].includes(hint.category)) return hint;
  return {
    category: "agent_timeout",
    title: `暂时没能确认 ${ctx.agentName} 的状态`,
    summary: `${ctx.agentName} 没有正常应答，不代表没有登录，稍后会自动复检。`,
    steps: ["可以先直接派活，或点「重新检测」", "持续出现时，在系统终端运行一次该 Agent，确认它能正常启动"],
    action: "recheck",
    raw: hint.raw,
  };
}

/** 根据实时环境、Agent、项目与任务状态构建「首装 → 首次成功派活」4 步漏斗。 */
export function buildPilotFunnel(input: PilotFunnelInput): PilotFunnelState {
  const os = input.env?.os ?? null;
  const activeDisc = input.discoveredAgents.find((a) => a.id === input.selectedAgentId) ?? null;
  const installedAgents = input.discoveredAgents.filter((a) => a.found);
  const enabledInstalledAgents = installedAgents.filter((a) => a.enabled);

  // Step 1: Git 环境
  const isWin = (os ?? "").toLowerCase().includes("win");
  let gitStep: PilotFunnelStep;
  if (input.envChecking && !input.env) {
    gitStep = {
      id: "git",
      title: "Git 环境",
      status: "checking",
      detail: "正在检查本机 Git 版本…",
    };
  } else if (input.env?.git.ok && isWin && input.env.git.longpaths_enabled === false) {
    const ver = input.env.git.version ?? "已安装";
    const explicitlyOff = input.env.git.longpaths_state === "disabled";
    const hint: HumanErrorHint = {
      category: "git_longpaths_disabled",
      title: "Windows Git 尚未开启长路径支持（core.longpaths）",
      summary: explicitlyOff
        ? "检测到你的全局 Git 配置显式设置了 core.longpaths=false，Miaomo 尊重原有配置未自动改写；建议开启以避免深层仓库路径或隔离工作区触发 260 字符限制。"
        : "Miaomo 启动时未能自动写入全局 Git 长路径配置（可能是 .gitconfig 权限受限），建议一键开启或在终端手动启用。",
      steps: [
        "点击下方「一键开启 core.longpaths」（执行 git config --global core.longpaths true）",
        "若权限受限，请复制下方命令在终端执行后点击「重新检测」",
      ],
      command: "git config --global core.longpaths true",
      action: "enable_git_longpaths",
    };
    gitStep = {
      id: "git",
      title: "Git 环境",
      status: "pending",
      detail: `Git ${ver} 可用，建议开启长路径（core.longpaths）`,
      hint,
      primaryAction: { label: "一键开启长路径", kind: "enable_git_longpaths" },
      secondaryAction: { label: "重新检测", kind: "recheck" },
    };
  } else if (input.env?.git.ok) {
    const lpTag =
      isWin && input.env.git.longpaths_enabled === true
        ? input.env.git.longpaths_state === "auto_enabled"
          ? " · 已自动开启长路径"
          : " · 已开启长路径"
        : "";
    gitStep = {
      id: "git",
      title: "Git 环境",
      status: "done",
      detail: `已就绪（Git ${input.env.git.version ?? "已安装"}${lpTag}）`,
    };
  } else if (input.env && !input.env.git.ok) {
    const hint = humanizePilotError(input.env.git.error ?? "未检测到 Git", "git", { os });
    gitStep = {
      id: "git",
      title: "Git 环境",
      status: "error",
      detail: hint.title,
      hint,
      primaryAction: { label: "重新检测", kind: "recheck" },
    };
  } else if (input.envError) {
    const hint = humanizePilotError(input.envError, "git", { os });
    gitStep = {
      id: "git",
      title: "Git 环境",
      status: "error",
      detail: "环境检查未能完成",
      hint,
      primaryAction: { label: "重新检测", kind: "recheck" },
    };
  } else {
    gitStep = {
      id: "git",
      title: "Git 环境",
      status: "pending",
      detail: "等待检查本机 Git 环境",
      primaryAction: { label: "立即检测", kind: "recheck" },
    };
  }

  // Step 2: 执行 Agent 安装与登录
  let agentStep: PilotFunnelStep;
  const hasSelected = Boolean(input.selectedAgentId?.trim());
  const agentName = activeDisc?.name ?? (hasSelected ? (input.selectedAgentId === "codex" ? "Codex" : input.selectedAgentId) : "执行 Agent");
  const installHint = activeDisc?.install_hint ?? "";
  const loginHint = activeDisc?.login_hint ?? "";

  if ((input.agentsScanning && input.discoveredAgents.length === 0) || input.agentProbing) {
    agentStep = {
      id: "agent",
      title: "执行 Agent",
      status: "checking",
      detail: input.agentProbing ? `正在检测 ${agentName} 连通与登录状态…` : "正在扫描本机已安装的 Agent…",
    };
  } else if (installedAgents.length === 0 && input.discoveredAgents.length > 0) {
    const hint: HumanErrorHint = {
      category: "agent_missing",
      title: "本机还没有检测到任何已安装的 AI Agent",
      summary: "Codex（ChatGPT）、Claude Code、Gemini、Grok、OpenCode 装哪一个都可以，不必强求某一种。",
      steps: [
        "在终端安装任意一个常用 CLI（例如 Codex：npm i -g @openai/codex 后执行 codex login；或 Claude / Gemini / OpenCode）",
        "在终端登录成功后，回到这里点「重新检测」或前往「设置 → Agent」扫描",
      ],
      command: "npm i -g @openai/codex && codex login",
      action: "open_agents",
    };
    agentStep = {
      id: "agent",
      title: "执行 Agent",
      status: "error",
      detail: "未检测到已安装的 Agent CLI",
      hint,
      primaryAction: { label: "管理 Agent", kind: "open_agents" },
      secondaryAction: { label: "重新检测", kind: "recheck" },
    };
  } else if (installedAgents.length > 0 && enabledInstalledAgents.length === 0) {
    const names = installedAgents.slice(0, 3).map((a) => a.name).join("、");
    const hint: HumanErrorHint = {
      category: "agent_missing",
      title: `本机已找到 ${installedAgents.length} 个 Agent，但尚未启用`,
      summary: `已检测到 ${names}${installedAgents.length > 3 ? " 等" : ""}，启用后即可直接在输入框选用。`,
      steps: ["点击「一键启用已安装 Agent」，或在「设置 → Agent」里按需开启"],
      action: "enable_agents",
    };
    agentStep = {
      id: "agent",
      title: "执行 Agent",
      status: "error",
      detail: `已找到 ${installedAgents.length} 个，需启用后派活`,
      hint,
      primaryAction: { label: `一键启用 (${installedAgents.length})`, kind: "enable_agents" },
      secondaryAction: { label: "管理 Agent", kind: "open_agents" },
    };
  } else if (!hasSelected && enabledInstalledAgents.length > 0) {
    const names = enabledInstalledAgents.slice(0, 3).map((a) => a.name).join("、");
    agentStep = {
      id: "agent",
      title: "执行 Agent",
      status: "pending",
      detail: `请先在下方选择执行 Agent（已启用 ${names}${enabledInstalledAgents.length > 3 ? " 等" : ""}）`,
      primaryAction: { label: "管理 Agent", kind: "open_agents" },
    };
  } else if (input.selectedAgentId === "codex" && input.codexProbe) {
    const p = input.codexProbe;
    const st = codexState(p);
    if (st === "ready") {
      const acct = p.account_type === "chatgpt" ? `ChatGPT${p.plan_type ? ` ${p.plan_type}` : ""}` : p.account_type || "本机账号";
      agentStep = {
        id: "agent",
        title: "执行 Agent",
        status: "done",
        detail: `Codex 已就绪（${acct}）`,
      };
    } else {
      const hint = probeHint(st, p.error, {
        os,
        agentName: "Codex",
        installHint: "npm i -g @openai/codex",
        loginHint: "codex login",
      });
      agentStep = {
        id: "agent",
        title: "执行 Agent",
        status: "error",
        detail: hint.title,
        hint,
        primaryAction: { label: "重新检测", kind: "recheck" },
        secondaryAction: { label: "管理 Agent", kind: "open_agents" },
      };
    }
  } else if (input.selectedAgentId !== "codex" && input.agentProbe && input.agentProbe.id === input.selectedAgentId) {
    const p = input.agentProbe;
    if (p.ok) {
      agentStep = {
        id: "agent",
        title: "执行 Agent",
        status: "done",
        detail: `${p.name} 已就绪${p.account_summary ? `（${p.account_summary}）` : ""}`,
      };
    } else {
      const hint = probeHint(agentState(p), p.error, {
        os,
        agentName: p.name,
        installHint,
        loginHint,
      });
      agentStep = {
        id: "agent",
        title: "执行 Agent",
        status: "error",
        detail: hint.title,
        hint,
        primaryAction: { label: "重新检测", kind: "recheck" },
        secondaryAction: { label: "管理 Agent", kind: "open_agents" },
      };
    }
  } else if (activeDisc && !activeDisc.found) {
    const hint = humanizePilotError(`未找到 ${activeDisc.name}`, "agent", {
      os,
      agentName: activeDisc.name,
      installHint,
      loginHint,
    });
    agentStep = {
      id: "agent",
      title: "执行 Agent",
      status: "error",
      detail: `当前所选 ${activeDisc.name} 未安装`,
      hint,
      primaryAction: { label: "管理 Agent", kind: "open_agents" },
      secondaryAction: { label: "重新检测", kind: "recheck" },
    };
  } else if (enabledInstalledAgents.length > 0) {
    agentStep = {
      id: "agent",
      title: "执行 Agent",
      status: "done",
      detail: `${agentName} 已就绪（本机共启用 ${enabledInstalledAgents.length} 个）`,
    };
  } else {
    agentStep = {
      id: "agent",
      title: "执行 Agent",
      status: "pending",
      detail: "等待检测可用 Agent",
      primaryAction: { label: "重新检测", kind: "recheck" },
    };
  }

  // Step 3: 项目或临时会话
  let workspaceStep: PilotFunnelStep;
  const selectedProj = input.projects.find((p) => p.id === input.selectedProjectId) ?? null;
  if (input.scratch) {
    workspaceStep = {
      id: "workspace",
      title: "项目 / 工作区",
      status: "done",
      detail: "已选择临时会话（无需添加仓库）",
    };
  } else if (selectedProj) {
    workspaceStep = {
      id: "workspace",
      title: "项目 / 工作区",
      status: "done",
      detail: selectedProj.local_path
        ? `已选定项目「${selectedProj.name}」`
        : `已选定团队项目「${selectedProj.name}」（免仓库只读分析）`,
    };
  } else if (input.projects.length > 0) {
    workspaceStep = {
      id: "workspace",
      title: "项目 / 工作区",
      status: "done",
      detail: `已有 ${input.projects.length} 个可用项目`,
    };
  } else if (input.inTeam) {
    workspaceStep = {
      id: "workspace",
      title: "项目 / 工作区",
      status: "pending",
      detail: "当前团队暂无授权项目",
      hint: {
        category: "unknown",
        title: "当前团队还没有分配给你的项目",
        summary: "请联系管理员把你加入对应项目，或者先用「临时会话」测试派活。",
        steps: [
          "到「团队管理」确认是否已加入目标项目",
          "或点「开始临时会话」先验证 Agent 能否正常响应",
        ],
        action: "use_scratch",
      },
      primaryAction: { label: "前往团队", kind: "open_team" },
      secondaryAction: { label: "用临时会话", kind: "use_scratch" },
    };
  } else {
    workspaceStep = {
      id: "workspace",
      title: "项目 / 工作区",
      status: "pending",
      detail: "选择一个本地 Git 仓库，或改用临时会话",
      hint: {
        category: "unknown",
        title: "还没有添加项目目录",
        summary: "选一个本机 Git 仓库即可开始改代码；只想先试用问答也可以切到「临时会话」。",
        steps: [
          "点击「添加项目」选择本机代码仓库文件夹",
          "如果手头暂时没有仓库，点「改用临时会话」也能马上发出第一条任务",
        ],
        action: "add_project",
      },
      primaryAction: { label: "添加项目…", kind: "add_project" },
      secondaryAction: { label: "改用临时会话", kind: "use_scratch" },
    };
  }

  // Step 4: 首次派活成功
  const hasSuccessfulTask = input.tasks.some((t) => {
    const b = input.briefs[t.id];
    return t.status === "done" || b?.turn_status === "completed";
  });
  const hasRunningTask = input.tasks.some((t) => {
    const b = input.briefs[t.id];
    return t.status === "active" || b?.turn_status === "running" || b?.turn_status === "queued";
  });
  const latestFailedTask = input.tasks.find((t) => input.briefs[t.id]?.turn_status === "failed");

  let dispatchStep: PilotFunnelStep;
  if (hasSuccessfulTask) {
    dispatchStep = {
      id: "first_dispatch",
      title: "首次成功派活",
      status: "done",
      detail: "已完成首次任务派活",
    };
  } else if (input.lastFailure && (input.lastFailure.stage === "dispatch" || input.lastFailure.stage === "project")) {
    const hint = humanizePilotError(input.lastFailure.raw, input.lastFailure.stage, {
      os,
      agentName,
      installHint,
      loginHint,
    });
    dispatchStep = {
      id: "first_dispatch",
      title: "首次成功派活",
      status: "error",
      detail: hint.title,
      hint,
      primaryAction: { label: "反馈与诊断", kind: "open_feedback" },
    };
  } else if (latestFailedTask && input.briefs[latestFailedTask.id]?.failure_message) {
    const hint = humanizePilotError(input.briefs[latestFailedTask.id].failure_message!, "dispatch", {
      os,
      agentName,
      installHint,
      loginHint,
    });
    dispatchStep = {
      id: "first_dispatch",
      title: "首次成功派活",
      status: "error",
      detail: "上次任务执行失败",
      hint,
      primaryAction: { label: "反馈与诊断", kind: "open_feedback" },
    };
  } else if (hasRunningTask) {
    dispatchStep = {
      id: "first_dispatch",
      title: "首次成功派活",
      status: "checking",
      detail: "首个任务正在执行中…",
    };
  } else {
    dispatchStep = {
      id: "first_dispatch",
      title: "首次成功派活",
      status: "pending",
      detail:
        gitStep.status === "done" && agentStep.status === "done" && workspaceStep.status === "done"
          ? "一切就绪！在下方输入第一句话（如「概览一下项目结构」）发送即可"
          : "完成前面步骤后，在下方输入框发送第一条任务",
    };
  }

  const steps = [gitStep, agentStep, workspaceStep, dispatchStep];
  const completedCount = steps.filter((s) => s.status === "done").length;
  const firstBlocker = steps.find((s) => s.status === "error") ?? null;

  return {
    steps,
    completedCount,
    totalCount: steps.length,
    allReadyToDispatch: gitStep.status === "done" && agentStep.status === "done" && workspaceStep.status === "done",
    firstTaskSucceeded: hasSuccessfulTask,
    hasBlocker: firstBlocker !== null,
    firstBlocker,
  };
}

/** 生成严格脱敏的诊断信息 Markdown（用于一键复制或 GitHub Issue 预填）。 */
export function buildDiagnosticReport(input: DiagnosticReportInput): DiagnosticReport {
  const version = input.env?.app_version ?? input.appInfo?.version ?? "unknown";
  const tag = input.env?.build_tag ?? input.appInfo?.build_tag ?? null;
  const commit = input.env?.build_commit ?? input.appInfo?.build_commit ?? null;
  const versionLabel = tag
    ? `${tag}${commit && !tag.includes(commit) ? ` (${commit})` : ""}`
    : `${version}${commit ? ` (${commit})` : ""}`;
  const osArchLabel = osLabel(input.env?.os ?? input.appInfo?.os, input.env?.arch ?? input.appInfo?.arch);

  const gitLongpathsNote =
    input.env?.git.longpaths_enabled === true
      ? " · core.longpaths=true"
      : input.env?.git.longpaths_enabled === false
        ? " · core.longpaths=未开启"
        : "";
  const gitLine = !input.env
    ? "未检测"
    : input.env.git.ok
      ? `正常（Git ${input.env.git.version ?? "已安装"}${gitLongpathsNote}）`
      : `异常（${sanitizeDiagnosticText(input.env.git.error ?? "未检测到 Git")}）`;

  const dataDirSourceLabel = !input.env
    ? "未知"
    : input.env.data_dir_source === "env"
      ? "环境变量覆盖"
      : input.env.data_dir_source === "custom"
        ? "自定义目录"
        : "默认目录";
  const dataDirLine = input.env
    ? `${dataDirSourceLabel}${input.env.data_dir_on_c_drive ? "（位于 C 盘）" : ""}`
    : "未知";

  const installedAgents = input.discoveredAgents.filter((a) => a.found);
  const enabledAgents = input.discoveredAgents.filter((a) => a.enabled);
  const agentLines = installedAgents.length > 0
    ? installedAgents.map((a) => {
        const flags = [
          a.enabled ? "已启用" : "未启用",
          a.id === input.selectedAgentId ? "当前选中" : null,
          a.driver,
          a.version ? `v${a.version.replace(/^v/i, "")}` : null,
        ].filter(Boolean);
        return `- ${a.name} (\`${a.id}\`): ${flags.join(" · ")}`;
      })
    : ["- （未检测到已安装的 Agent CLI）"];

  let probeLine = "未执行探活";
  if (input.selectedAgentId === "codex" && input.codexProbe) {
    const p = input.codexProbe;
    probeLine = codexState(p) === "ready"
      ? `Codex 探活通过（${p.account_type ?? "已登录"}${p.plan_type ? ` / ${p.plan_type}` : ""}，${p.elapsed_ms}ms）`
      : `Codex 探活异常（state=${codexState(p)}, found=${p.found}, app_server_ok=${p.app_server_ok}, logged_in=${p.logged_in}${p.error ? `, error=${sanitizeDiagnosticText(p.error)}` : ""}）`;
  } else if (input.agentProbe) {
    const p = input.agentProbe;
    probeLine = p.ok
      ? `${p.name} 探活通过（${p.protocol_info ?? p.driver}，${p.elapsed_ms}ms）`
      : `${p.name} 探活异常（state=${agentState(p)}, found=${p.found}${p.error ? `, error=${sanitizeDiagnosticText(p.error)}` : ""}）`;
  }

  const connectedTeams = input.hubSpaces.filter((h) => h.connected).length;
  const teamLine = input.hubSpaces.length === 0
    ? "个人空间（未加入团队）"
    : `已配置 ${input.hubSpaces.length} 个团队空间，当前已连接 ${connectedTeams} 个`;

  const funnelLine = input.funnel
    ? `${input.funnel.completedCount}/${input.funnel.totalCount} 步就绪` +
      `（${input.funnel.steps.map((s) => `${s.title}:${s.status}`).join(" / ")}）`
    : "未采集";

  const cleanErr = sanitizeDiagnosticText(input.lastErrorRaw);
  const cleanSummary = sanitizeDiagnosticText(input.issueSummary);
  const categoryLabel: Record<NonNullable<FeedbackContext["category"]>, string> = {
    onboarding: "首装引导卡住",
    dispatch: "派活 / 执行失败",
    bug: "界面或功能异常",
    collab: "Hub / 飞书协作异常",
    suggestion: "使用建议",
  };

  const sections: string[] = [
    "### 环境与诊断信息（已自动脱敏）",
    `- **Miaomo 版本**：\`${versionLabel}\``,
    `- **操作系统**：${osArchLabel}`,
    `- **Git 环境**：${gitLine}`,
    `- **数据目录**：${dataDirLine}`,
    `- **首装漏斗**：${funnelLine}`,
    `- **团队连接**：${teamLine}`,
    `- **项目与任务**：共 ${input.projectCount} 个项目（本地目录 ${input.localProjectCount} 个），历史任务 ${input.taskCount} 个`,
    `- **当前 Agent 探活**：${probeLine}`,
    `- **已安装 Agent**（已安装 ${installedAgents.length} / 已启用 ${enabledAgents.length}）：`,
    ...agentLines,
  ];

  if (cleanErr) {
    const stagePart = input.lastErrorStage ? `（阶段：${input.lastErrorStage}）` : "";
    sections.push("", `### 最近一次报错摘要${stagePart}`, "```text", cleanErr.slice(0, 800), "```");
  }

  const fullBodyParts: string[] = [];
  if (input.issueCategory) {
    fullBodyParts.push(`**反馈类型**：${categoryLabel[input.issueCategory]}`);
  }
  fullBodyParts.push(
    "### 问题描述",
    cleanSummary || "（请补充你遇到的现象、预期结果与操作步骤）",
    "",
    ...sections,
  );
  const markdown = fullBodyParts.join("\n");

  const compactParts = [
    input.issueCategory ? `**反馈类型**：${categoryLabel[input.issueCategory]}` : null,
    "### 问题描述",
    cleanSummary || "（请补充现象与操作步骤）",
    "",
    "### 环境信息（自动预填，已脱敏）",
    `- Miaomo: \`${versionLabel}\``,
    `- OS: ${osArchLabel}`,
    `- Git: ${gitLine}`,
    `- 首装漏斗: ${funnelLine}`,
    `- 团队: ${teamLine}`,
    `- 已安装 Agent: ${installedAgents.map((a) => `${a.id}${a.enabled ? "(on)" : ""}`).join(", ") || "none"}`,
    `- 探活: ${probeLine}`,
    cleanErr ? `\n### 最近报错（已脱敏）\n\`\`\`text\n${cleanErr.slice(0, 400)}\n\`\`\`` : null,
  ].filter((x): x is string => Boolean(x));

  return {
    versionLabel,
    osArchLabel,
    markdown,
    compactBody: compactParts.join("\n"),
  };
}

/** 构造预填了版本、环境与脱敏诊断信息的 GitHub New Issue 链接。 */
export function buildGitHubIssueUrl(
  report: DiagnosticReport,
  opts?: {
    repo?: string;
    title?: string;
    category?: FeedbackContext["category"];
  },
): { url: string; truncated: boolean } {
  const repo = (opts?.repo || DEFAULT_FEEDBACK_REPO).trim();
  const base = `https://github.com/${repo}/issues/new`;
  const defaultTitle =
    opts?.category === "onboarding"
      ? `[首装反馈] ${report.osArchLabel} - `
      : opts?.category === "dispatch"
        ? `[派活异常] ${report.osArchLabel} - `
        : opts?.category === "collab"
          ? `[Hub/飞书异常] ${report.osArchLabel} - `
          : opts?.category === "suggestion"
            ? `[建议] `
            : `[反馈] ${report.versionLabel} (${report.osArchLabel}) - `;
  const title = sanitizeDiagnosticText(opts?.title) || defaultTitle;
  const labels = opts?.category === "suggestion" ? "enhancement" : "bug";

  const makeUrl = (body: string) => {
    const params = new URLSearchParams({
      title,
      labels,
      body,
    });
    return `${base}?${params.toString()}`;
  };

  let url = makeUrl(report.markdown);
  if (url.length <= MAX_GITHUB_ISSUE_URL_LEN) {
    return { url, truncated: false };
  }
  url = makeUrl(report.compactBody);
  if (url.length <= MAX_GITHUB_ISSUE_URL_LEN) {
    return { url, truncated: true };
  }
  const clipped = `${report.compactBody.slice(0, 600)}\n\n（诊断信息过长已自动截断，请粘贴已复制的完整诊断信息）`;
  return { url: makeUrl(clipped), truncated: true };
}
