import { useEffect, useMemo, useState } from "react";
import { openPath } from "@tauri-apps/plugin-opener";
import { agentDisplayName } from "../agent";
import { agentState, codexState } from "../agentProbe";
import {
  api,
  errText,
  type AgentConnectivityResult,
  type AgentProbe,
  type CodexProbe,
  type EnvSelfCheckReport,
} from "../api";
import { AgentSetup } from "../components/AgentSetup";
import { CodexConfigFixer } from "../components/CodexConfigFixer";
import { Group } from "../components/Form";
import { humanizeFeishuText } from "../feishuText";
import { Icon } from "../components/Icon";
import { isMacUi } from "../macos";
import { reopenOnboardingWizard } from "../onboarding";
import { actions, activeTeamOf, toast, toastError, useStore, type View } from "../store";

type CheckLevel = "ok" | "warn" | "error" | "idle";

const LEVEL_META: Record<CheckLevel, { label: string; dot: string; pill: string }> = {
  ok: { label: "正常", dot: "dot-ok", pill: "pill team-st-ok" },
  warn: { label: "需注意", dot: "dot-w", pill: "pill team-st-warn" },
  error: { label: "异常", dot: "dot-bad", pill: "pill ec-pill-bad" },
  idle: { label: "未配置", dot: "dot-n", pill: "pill" },
};

function formatClock(ms?: number | null): string {
  if (!ms) return "";
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

/** macOS 与其他设置页一致，分组名不带序号。 */
const secTitle = (t: string) => (isMacUi() ? t.replace(/^\d+\. /, "") : t);

/**
 * 环境自检中心：
 * 一页看清 Agent 登录 / 模型配置（含 5 秒 AI 连通实测回执）/ Hub 团队中心 / 飞书配置 / 目录与权限五大维度，
 * 每项异常均提供精准中文原因与一键修复指引。
 */
export function EnvCheckPage({ onNavigatePane, onGo = actions.go, inOnboarding }: {
  onNavigatePane?: (pane: string) => void;
  onGo?: (view: View) => void;
  /** 在全屏引导里打开：不再提供「重新打开首次向导」 */
  inOnboarding?: boolean;
}) {
  const agents = useStore((s) => s.agents);
  const discovered = useStore((s) => s.discoveredAgents);
  const activeTeam = useStore(activeTeamOf);

  const [report, setReport] = useState<EnvSelfCheckReport | null>(null);
  const [codexProbe, setCodexProbe] = useState<CodexProbe | null>(null);
  const [otherProbe, setOtherProbe] = useState<AgentProbe | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const [codexRepairedNote, setCodexRepairedNote] = useState<string | null>(null);

  const [pingBusy, setPingBusy] = useState(false);
  const [pingBudget, setPingBudget] = useState(5000);
  const [pingElapsed, setPingElapsed] = useState(0);
  const [pingResult, setPingResult] = useState<AgentConnectivityResult | null>(null);
  const [longpathsBusy, setLongpathsBusy] = useState(false);

  const [teamFeishuStatus, setTeamFeishuStatus] = useState<{
    configured: boolean;
    botState: string;
    botName?: string | null;
    memberBound: boolean;
    error?: string | null;
  } | null>(null);

  const runAll = async () => {
    setLoading(true);
    setLoadErr(null);
    try {
      const [rep] = await Promise.all([
        api.envSelfCheck(),
        actions.scanAgents().catch(() => []),
      ]);
      setReport(rep);
      const targetAgent = rep.default_agent || "";
      setPingResult((prev) => (prev && prev.agent_id !== targetAgent ? null : prev));

      if (!targetAgent) {
        setCodexProbe(null);
        setOtherProbe(null);
      } else if (targetAgent === "codex") {
        const p = await api.codexProbe().catch(() => null);
        setCodexProbe(p);
        setOtherProbe(null);
      } else {
        const p = await api.agentProbe(targetAgent).catch(() => null);
        setOtherProbe(p);
        setCodexProbe(null);
      }

      if (activeTeam?.connected) {
        try {
          const [capRes, stRes, bindRes] = await Promise.all([
            api.hub<{ feishu?: { mode?: string } }>("GET", "/api/feishu/capabilities", undefined, activeTeam.space_id),
            api.hub<{ status?: { state?: string; bot_name?: string | null; reason?: string | null } }>(
              "GET",
              "/api/feishu/bot/status",
              undefined,
              activeTeam.space_id,
            ).catch(() => ({ status: undefined })),
            api.hub<{ binding?: { open_id?: string } | null }>(
              "GET",
              "/api/feishu/oauth/binding",
              undefined,
              activeTeam.space_id,
            ).catch(() => ({ binding: null })),
          ]);
          setTeamFeishuStatus({
            configured: capRes?.feishu?.mode === "configured",
            botState: stRes?.status?.state ?? "disconnected",
            botName: stRes?.status?.bot_name ?? null,
            memberBound: Boolean(bindRes?.binding?.open_id),
            error: stRes?.status?.reason ?? null,
          });
        } catch (e) {
          setTeamFeishuStatus({
            configured: false,
            botState: "disconnected",
            memberBound: false,
            error: errText(e),
          });
        }
      } else {
        setTeamFeishuStatus(null);
      }
    } catch (e) {
      setLoadErr(errText(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void runAll();
  }, [activeTeam?.space_id, activeTeam?.connected]);

  const runConnectivityPing = async (timeoutMs = 5000): Promise<AgentConnectivityResult | null> => {
    if (pingBusy) return null;
    const agentId = report?.default_agent || "";
    if (!agentId) {
      toast("请先绑定并启用 Agent", "前往「设置 → Agent」启用并登录任意 CLI 后再运行连通实测", "warn");
      return null;
    }
    setPingBusy(true);
    setPingBudget(timeoutMs);
    setPingElapsed(0);
    const started = Date.now();
    const timer = window.setInterval(() => {
      setPingElapsed(Math.min(timeoutMs, Date.now() - started));
    }, 150);
    try {
      const res = await api.agentConnectivityTest({
        agentId,
        model: report?.default_model ?? null,
        effort: report?.default_effort ?? null,
        timeoutMs,
      });
      setPingResult(res);
      if (res.ok) {
        toast(
          res.mode === "live_turn" ? "AI 连通实测通过" : "本地协议握手通过（未发模型请求）",
          res.summary,
          res.mode === "live_turn" ? "success" : "info",
        );
      } else {
        toast("AI 连通实测未通过", res.error ?? res.summary, "warn");
      }
      return res;
    } catch (e) {
      const msg = errText(e);
      const fallback: AgentConnectivityResult = {
        ok: false,
        agent_id: agentId,
        agent_name: agentDisplayName(agentId, agents),
        model: report?.default_model ?? null,
        elapsed_ms: Date.now() - started,
        timed_out: false,
        reply_preview: null,
        mode: "live_turn",
        summary: "连通测试调用失败",
        error: msg,
        fix_hint: "请检查 Agent 是否已安装并登录，或重新检测环境。",
        fix_action: "open_agents",
        checked_at: Date.now(),
      };
      setPingResult(fallback);
      return fallback;
    } finally {
      window.clearInterval(timer);
      setPingBusy(false);
    }
  };

  const enableGitLongpaths = async () => {
    if (longpathsBusy) return;
    setLongpathsBusy(true);
    try {
      const git = await api.gitEnableLongpaths();
      if (git.longpaths_enabled) {
        toast("已开启 Windows Git 长路径支持", "git config --global core.longpaths true 已生效", "success");
      } else {
        toast("长路径配置尚未生效", "请检查全局 .gitconfig 权限或在终端执行 git config --global core.longpaths true", "warn");
      }
      await runAll();
    } catch (e) {
      toastError(e, "开启 Git 长路径失败");
    } finally {
      setLongpathsBusy(false);
    }
  };

  const goPane = (pane: string) => {
    if (onNavigatePane) onNavigatePane(pane);
    else onGo({ kind: "settings", pane });
  };

  const defaultAgentId = report?.default_agent || "";
  const defaultAgentName = defaultAgentId ? agentDisplayName(defaultAgentId, agents) : "未绑定";
  const discAgent = defaultAgentId ? discovered.find((d) => d.id === defaultAgentId) : undefined;
  const installedCount = discovered.filter((d) => d.found).length;

  // 1. Agent 登录状态判定
  const agentCheck = useMemo((): { level: CheckLevel; summary: string; detail: string; actionKind?: "install" | "login" } => {
    if (!report) return { level: "idle", summary: "等待检测…", detail: "" };
    if (!defaultAgentId) {
      return {
        level: "warn",
        summary: "尚未绑定并启用任何 Agent",
        detail:
          installedCount > 0
            ? `本机已扫描到 ${installedCount} 个已安装 CLI，请前往「设置 → Agent」启用并确认登录`
            : "请前往「设置 → Agent」安装并登录任意 AI Agent（如 Codex、Claude Code、Gemini CLI、OpenCode 等）",
      };
    }
    if (defaultAgentId === "codex") {
      if (!codexProbe) return { level: "warn", summary: "未能读取 Codex 状态", detail: "请点右上角重新检测" };
      const st = codexState(codexProbe);
      if (st === "ready") {
        return {
          level: "ok",
          summary: `Codex 已登录就绪${codexProbe.version ? `（${codexProbe.version}）` : ""}`,
          detail: codexProbe.account_type ? `账号类型：${codexProbe.account_type}${codexProbe.plan_type ? ` · ${codexProbe.plan_type}` : ""}` : "本机登录有效",
        };
      }
      if (st === "not_found") {
        return { level: "error", summary: "未检测到 Codex CLI", detail: codexProbe.error || "请先安装 @openai/codex", actionKind: "install" };
      }
      if (st === "not_logged_in") {
        return { level: "error", summary: "Codex 尚未登录", detail: codexProbe.error || "请在终端执行 codex login 后复检", actionKind: "login" };
      }
      return { level: "warn", summary: "Codex 状态暂未确认", detail: codexProbe.error || "探活超时，可尝试下方 5 秒连通实测" };
    }
    if (!otherProbe) {
      if (discAgent && !discAgent.found) {
        return { level: "error", summary: `未检测到 ${defaultAgentName}`, detail: discAgent.install_hint || "请先安装 CLI", actionKind: "install" };
      }
      return { level: "warn", summary: `${defaultAgentName} 状态待确认`, detail: "点击重新检测获取最新状态" };
    }
    const st = agentState(otherProbe);
    if (st === "ready") {
      return {
        level: "ok",
        summary: `${defaultAgentName} 已就绪${otherProbe.version ? `（${otherProbe.version}）` : ""}`,
        detail: otherProbe.account_summary || otherProbe.protocol_info || "本机 CLI 可用",
      };
    }
    if (st === "not_found") {
      return { level: "error", summary: `未检测到 ${defaultAgentName}`, detail: otherProbe.error || "请先安装 CLI", actionKind: "install" };
    }
    if (st === "not_logged_in") {
      return { level: "error", summary: `${defaultAgentName} 尚未登录`, detail: otherProbe.error || "请先在终端登录", actionKind: "login" };
    }
    return { level: "warn", summary: `${defaultAgentName} 状态未确认`, detail: otherProbe.error || "可点重新检测或运行 5 秒连通实测" };
  }, [report, defaultAgentId, defaultAgentName, codexProbe, otherProbe, discAgent]);

  // 2. 模型与 5 秒连通配置状态判定
  const modelCheck = useMemo((): { level: CheckLevel; summary: string; detail: string } => {
    if (!report) return { level: "idle", summary: "等待检测…", detail: "" };
    const codexBroken =
      defaultAgentId === "codex" &&
      report.codex_config &&
      report.codex_config.status !== "ok" &&
      report.codex_config.status !== "missing";
    if (codexBroken) {
      return {
        level: "error",
        summary: "Codex config.toml 配置异常",
        detail: report.codex_config!.summary,
      };
    }
    if (pingResult && !pingResult.ok) {
      return {
        level: "error",
        summary: pingResult.summary,
        detail: pingResult.error || pingResult.fix_hint || "请检查模型和网络配置",
      };
    }
    const modelLabel = report.default_model ? report.default_model : "跟随 Agent 默认模型";
    const effortLabel = report.default_effort ? ` · 推理强度 ${report.default_effort}` : "";
    if (pingResult?.ok) {
      if (pingResult.mode === "rpc_handshake") {
        return {
          level: "warn",
          summary: `仅通过本地协议握手（${(pingResult.elapsed_ms / 1000).toFixed(1)}s · 未发云端模型请求）`,
          detail: `当前 Agent 未支持无头模型探针 · 握手信息：${pingResult.reply_preview || "OK"}`,
        };
      }
      return {
        level: "ok",
        summary: `已通过 ${pingBudget / 1000} 秒实测（${(pingResult.elapsed_ms / 1000).toFixed(1)}s）`,
        detail: `模型：${modelLabel}${effortLabel} · 真实模型回执：${pingResult.reply_preview || "OK"}`,
      };
    }
    return {
      level: "ok",
      summary: `当前模型：${modelLabel}${effortLabel}`,
      detail: "建议点击「5 秒 AI 连通实测」获取真实响应回执",
    };
  }, [report, defaultAgentId, pingResult, pingBudget]);

  // 3. Hub 团队中心状态判定
  const hubCheck = useMemo((): { level: CheckLevel; summary: string; detail: string } => {
    if (!report) return { level: "idle", summary: "等待检测…", detail: "" };
    if (report.hub_spaces.length === 0) {
      return {
        level: "ok",
        summary: "单人本机模式（无需 Hub）",
        detail: "所有任务与配置保存在本机 SQLite；需要多人协作时可随时加入团队中心。",
      };
    }
    const connected = report.hub_spaces.filter((h) => h.connected);
    const broken = report.hub_spaces.filter((h) => !h.connected);
    if (broken.length === 0) {
      return {
        level: "ok",
        summary: `已连接 ${connected.length} 个团队中心`,
        detail: connected.map((h) => `${h.name}（${h.stream_mode}）`).join(" · "),
      };
    }
    return {
      level: "error",
      summary: `${broken.length} / ${report.hub_spaces.length} 个团队中心连接异常`,
      detail: broken.map((h) => `${h.name}：${h.error || "未连接或登录已过期"}`).join("；"),
    };
  }, [report]);

  // 4. 飞书配置状态判定
  const feishuCheck = useMemo((): { level: CheckLevel; summary: string; detail: string } => {
    if (!report) return { level: "idle", summary: "等待检测…", detail: "" };
    if (activeTeam?.connected && teamFeishuStatus) {
      if (!teamFeishuStatus.configured) {
        return { level: "idle", summary: `团队「${activeTeam.name}」还没有飞书机器人`, detail: "需要时由管理员在「设置 → 飞书」扫码创建（可选功能）" };
      }
      if (teamFeishuStatus.botState === "connected" && teamFeishuStatus.memberBound) {
        return {
          level: "ok",
          summary: `团队飞书已连接（${teamFeishuStatus.botName || "团队机器人"}）`,
          detail: "连接正常，你的飞书已绑定，可前往「设置 → 飞书」发一张测试卡片",
        };
      }
      if (teamFeishuStatus.botState === "connected" && !teamFeishuStatus.memberBound) {
        return {
          level: "warn",
          summary: "团队机器人在线，但你还没绑定自己的飞书",
          detail: "前往「设置 → 飞书」获取绑定口令，私聊发给机器人即可",
        };
      }
      return {
        level: "error",
        summary: `团队飞书机器人没有接通`,
        detail: humanizeFeishuText(teamFeishuStatus.error) || "请前往「设置 → 飞书」查看原因并按提示处理",
      };
    }
    const f = report.feishu_local;
    if (!f.bot_configured && !f.doc_configured) {
      return { level: "idle", summary: "个人飞书尚未配置（可选）", detail: "如需在飞书里派活或同步多维表，可在「设置 → 飞书」扫码创建机器人" };
    }
    if (f.bot_configured && f.bot_state === "connected") {
      return {
        level: "ok",
        summary: `个人飞书机器人已连接${f.bot_name ? `（${f.bot_name}）` : ""}`,
        detail: f.bot_owner_name ? `已绑定账号：${f.bot_owner_name}` : "已接通飞书，建议发一张测试卡片确认收发正常",
      };
    }
    if (f.bot_configured && !f.bot_enabled) {
      return { level: "warn", summary: "个人飞书已配置但未启用", detail: "前往「设置 → 飞书」打开「接收飞书消息派活」即可使用" };
    }
    return {
      level: "error",
      summary: `个人飞书机器人没有接通`,
      detail: humanizeFeishuText(f.bot_reason) || "请前往「设置 → 飞书」查看原因并按提示处理",
    };
  }, [report, activeTeam, teamFeishuStatus]);

  // 5. 目录与权限状态判定
  const dirCheck = useMemo((): { level: CheckLevel; summary: string; detail: string } => {
    if (!report) return { level: "idle", summary: "等待检测…", detail: "" };
    const badDirs = report.directories.filter((d) => !d.ok);
    const warnDirs = report.directories.filter((d) => d.ok && d.warning);
    const winLongpathsMissing = report.os === "windows" && report.git.ok && report.git.longpaths_enabled === false;
    const winLongpathsTag =
      report.os === "windows" && report.git.longpaths_enabled === true
        ? report.git.longpaths_state === "auto_enabled"
          ? "（已自动开启 core.longpaths）"
          : "（已开启 core.longpaths）"
        : "";
    if (!report.git.ok) {
      return {
        level: "error",
        summary: "本机未检测到可用 Git",
        detail: report.git.error || "请先安装 Git（macOS 可运行 xcode-select --install，Windows 安装 Git for Windows）",
      };
    }
    if (badDirs.length > 0) {
      return {
        level: "error",
        summary: `${badDirs.length} 个目录不可读写`,
        detail: badDirs.map((d) => `${d.label}（${d.warning || "权限不足"}）`).join("；"),
      };
    }
    if (winLongpathsMissing) {
      return {
        level: "warn",
        summary: `Git ${report.git.version || ""} 可用，但未开启 Windows 长路径（core.longpaths）`,
        detail:
          report.git.longpaths_state === "disabled"
            ? "当前全局 Git 配置显式关闭了 core.longpaths=false，深层仓库或隔离工作区可能触发 260 字符限制"
            : "深层仓库或隔离工作区可能触发 260 字符限制，建议一键开启全局 core.longpaths=true",
      };
    }
    if (warnDirs.length > 0 || report.data_dir_on_c_drive) {
      return {
        level: "warn",
        summary: `Git ${report.git.version || ""}${winLongpathsTag} 正常，数据目录有位置提醒`,
        detail: warnDirs[0]?.warning || "当前数据目录位于系统盘，建议迁移至其他磁盘",
      };
    }
    return {
      level: "ok",
      summary: `Git ${report.git.version || ""}${winLongpathsTag} 与 ${report.directories.length} 个目录读写权限全部正常`,
      detail: `数据目录：${report.data_dir}`,
    };
  }, [report]);

  const levels = [agentCheck.level, modelCheck.level, hubCheck.level, feishuCheck.level, dirCheck.level];
  const okCount = levels.filter((l) => l === "ok").length;
  const warnCount = levels.filter((l) => l === "warn").length;
  const errCount = levels.filter((l) => l === "error").length;

  return (
    <div className="ec-page" data-testid="env-check-page">
      <div className="ec-hero">
        <div>
          <div className="ec-hero-title">
            <span className={"dot " + (errCount > 0 ? "dot-bad" : warnCount > 0 ? "dot-w" : "dot-ok")} />
            <b>环境自检中心</b>
            {errCount > 0 ? (
              <span className="pill team-st-warn">
                {okCount} / 5 项正常 · {errCount} 项待修复
              </span>
            ) : warnCount > 0 ? (
              <span className="pill team-st-warn">
                {okCount} / 5 项正常 · {warnCount} 项需注意
              </span>
            ) : (
              <span className="muted small">{okCount} / 5 项正常</span>
            )}
          </div>
          <p className="muted small">
            一页核对 Agent 登录、模型与 5 秒 AI 连通、Hub 团队中心、飞书配置与目录权限，定位问题并直达修复。
            {report?.checked_at ? ` 最近检测：${formatClock(report.checked_at)}` : ""}
          </p>
        </div>
        <div className="ec-hero-acts">
          <button type="button" className={"btn small" + (isMacUi() ? "" : " primary")} disabled={loading} onClick={runAll}>
            {loading ? <><span className="spin" />检测中…</> : <><Icon name="refresh" size={13} />重新全面检测</>}
          </button>
          {!inOnboarding && (
            <button type="button" className="btn small" onClick={reopenOnboardingWizard}>
              <Icon name="spark" size={13} />重新打开首次向导
            </button>
          )}
        </div>
      </div>

      {loadErr && (
        <div className="banner warn" role="alert">
          <Icon name="alert" />
          <span className="banner-t">读取环境自检信息失败：{loadErr}</span>
          <button type="button" className="btn small" onClick={runAll}>重试</button>
        </div>
      )}

      {/* 1. Agent 登录状态 */}
      <Group title={secTitle("1. Agent 登录状态")} note={defaultAgentId ? `当前检测 Agent：${defaultAgentName} · 本机共扫描到 ${installedCount} 个已安装 CLI` : `尚未启用任何 Agent · 本机共扫描到 ${installedCount} 个已安装 CLI`}>
        <div className="ec-card" data-testid="ec-card-agent">
          <div className="ec-card-h">
            <span className={"dot " + LEVEL_META[agentCheck.level].dot} />
            <b>{agentCheck.summary}</b>
            {agentCheck.level !== "ok" && <span className={LEVEL_META[agentCheck.level].pill}>{LEVEL_META[agentCheck.level].label}</span>}
            <div className="spacer" />
            <button type="button" className="btn small" onClick={() => goPane("engine")}>
              管理 Agent
            </button>
          </div>
          {agentCheck.detail && <div className="muted small">{agentCheck.detail}</div>}
          {agentCheck.actionKind && (
            <div className="ec-fix-box">
              <div className="small"><b>修复指引：</b>完成下方安装或终端登录后，点击「重新全面检测」即可刷新。</div>
              <AgentSetup
                agentId={defaultAgentId}
                action={agentCheck.actionKind}
                hint={(agentCheck.actionKind === "install" ? discAgent?.install_hint : discAgent?.login_hint) ?? `${defaultAgentId} ${agentCheck.actionKind === "login" ? "login" : ""}`.trim()}
                onRefresh={runAll}
              />
            </div>
          )}
        </div>
      </Group>

      {/* 2. 模型配置与 5 秒 AI 连通回执 */}
      <Group title={secTitle("2. 模型配置与 5 秒 AI 连通实测")} note="发送最小只读探针（不创建任务、不修改文件），5 秒内返回真实模型响应耗时与回执。">
        <div className="ec-card" data-testid="ec-card-model">
          <div className="ec-card-h">
            <span className={"dot " + LEVEL_META[modelCheck.level].dot} />
            <b>{modelCheck.summary}</b>
            {modelCheck.level !== "ok" && <span className={LEVEL_META[modelCheck.level].pill}>{LEVEL_META[modelCheck.level].label}</span>}
            <div className="spacer" />
            <button
              type="button"
              className="btn small"
              data-testid="ec-ping-btn"
              disabled={pingBusy || loading}
              onClick={() => void runConnectivityPing()}
            >
              {pingBusy ? (
                <><span className="spin" />实测中（{(pingElapsed / 1000).toFixed(1)}s / {(pingBudget / 1000).toFixed(1)}s）…</>
              ) : (
                <><Icon name="spark" size={13} />5 秒 AI 连通实测</>
              )}
            </button>
          </div>
          <div className="muted small">{modelCheck.detail}</div>

          {pingResult && (
            <div
              className={"ec-ping-receipt " + (pingResult.ok ? "ok" : "bad")}
              data-testid="ec-ping-receipt"
              role="status"
            >
              <div className="ec-card-h">
                <Icon name={pingResult.ok ? "checkCircle" : "alert"} size={14} />
                <b>{pingResult.ok ? `回执已确认 · ${pingResult.summary}` : pingResult.summary}</b>
                <span className="pill">{(pingResult.elapsed_ms / 1000).toFixed(2)}s</span>
                <span className="small muted">{formatClock(pingResult.checked_at)}</span>
              </div>
              {pingResult.ok && pingResult.reply_preview && (
                <div className="small">
                  {pingResult.mode === "live_turn" ? "真实模型回复预览：" : "本地协议握手摘要："}
                  <code>{pingResult.reply_preview}</code>
                </div>
              )}
              {!pingResult.ok && (
                <div className="ec-fix-box">
                  {pingResult.error && <div className="small bad">原因：{pingResult.error}</div>}
                  {pingResult.fix_hint && <div className="small"><b>修复指引：</b>{pingResult.fix_hint}</div>}
                  <div className="ec-fix-acts">
                    {(pingResult.fix_action === "install" || pingResult.fix_action === "login") && (
                      <AgentSetup
                        agentId={pingResult.agent_id}
                        action={pingResult.fix_action}
                        hint={
                          (pingResult.fix_action === "install" ? discAgent?.install_hint : discAgent?.login_hint) ??
                          `${pingResult.agent_id} ${pingResult.fix_action === "login" ? "login" : ""}`.trim()
                        }
                        onRefresh={runAll}
                      />
                    )}
                    <button type="button" className="btn small" disabled={pingBusy} onClick={() => void runConnectivityPing(pingResult.timed_out ? 60000 : 5000)}>{pingResult.timed_out ? "延长至 60 秒复测" : "重试 5 秒实测"}</button>
                    <button type="button" className="btn small" onClick={() => goPane("engine")}>检查 Agent 与模型设置</button>
                  </div>
                </div>
              )}
            </div>
          )}

          {codexRepairedNote && (
            <div className="small ok" data-testid="ec-codex-repaired-note">
              <Icon name="checkCircle" size={12} /> {codexRepairedNote}
            </div>
          )}

          {((defaultAgentId === "codex" &&
            report?.codex_config &&
            report.codex_config.status !== "ok" &&
            report.codex_config.status !== "missing") ||
            (pingResult && !pingResult.ok && pingResult.fix_action === "repair_codex_config")) && (
            <CodexConfigFixer
              initialDiagnosis={report?.codex_config ?? null}
              errorHint={pingResult && !pingResult.ok ? pingResult.error : null}
              onRunConnectivityTest={runConnectivityPing}
              onRepaired={async (res) => {
                setCodexRepairedNote(res.message);
                await runAll();
              }}
            />
          )}
        </div>
      </Group>

      {/* 3. Hub 团队中心状态 */}
      <Group title={secTitle("3. Hub 团队中心配置")} note="单人使用无需任何服务器；团队模式下检查中心可达性与实时事件通道。">
        <div className="ec-card" data-testid="ec-card-hub">
          <div className="ec-card-h">
            <span className={"dot " + LEVEL_META[hubCheck.level].dot} />
            <b>{hubCheck.summary}</b>
            {hubCheck.level !== "ok" && <span className={LEVEL_META[hubCheck.level].pill}>{LEVEL_META[hubCheck.level].label}</span>}
            <div className="spacer" />
            {report && report.hub_spaces.length > 0 ? (
              <button type="button" className="btn small" onClick={() => onGo({ kind: "team" })}>
                前往团队管理
              </button>
            ) : (
              <button type="button" className="btn small" onClick={() => actions.enterNewTeamConnect()}>
                加入或部署团队…
              </button>
            )}
          </div>
          <div className="muted small">{hubCheck.detail}</div>
          {report && report.hub_spaces.length > 0 && (
            <div className="ec-sublist">
              {report.hub_spaces.map((h) => (
                <div key={h.space_id} className="ec-subrow">
                  <span className={"dot " + (h.connected ? "dot-ok" : "dot-bad")} />
                  <b>{h.name}</b>
                  <code className="small muted">{h.url || "未填地址"}</code>
                  <span className="pill">{h.connected ? `实时通道：${h.stream_mode}` : "离线"}</span>
                  {!h.connected && (
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => {
                        actions.selectSpace(h.space_id);
                        onGo({ kind: "team" });
                      }}
                    >
                      去重连/更换地址
                    </button>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </Group>

      {/* 4. 飞书配置状态 */}
      <Group title={secTitle("4. 飞书接入配置")} note="覆盖个人版与团队版机器人实时通道、文档凭证与成员账号绑定状态。">
        <div className="ec-card" data-testid="ec-card-feishu">
          <div className="ec-card-h">
            <span className={"dot " + LEVEL_META[feishuCheck.level].dot} />
            <b>{feishuCheck.summary}</b>
            {feishuCheck.level !== "ok" && <span className={LEVEL_META[feishuCheck.level].pill}>{LEVEL_META[feishuCheck.level].label}</span>}
            <div className="spacer" />
            <button type="button" className="btn small" onClick={() => goPane("feishu")}>
              前往飞书设置
            </button>
          </div>
          <div className="muted small">{feishuCheck.detail}</div>
          {feishuCheck.level === "error" && (
            <div className="ec-fix-box">
              <div className="small">
                <b>修复指引：</b>前往「设置 → 飞书」，页面会自动检查并给出处理办法和直达按钮。
              </div>
            </div>
          )}
        </div>
      </Group>

      {/* 5. 目录与权限状态 */}
      <Group title={secTitle("5. 目录权限与 Git 环境")} note="实时验证本机 Git、数据目录、执行区与项目目录的可读可写权限。">
        <div className="ec-card" data-testid="ec-card-dirs">
          <div className="ec-card-h">
            <span className={"dot " + LEVEL_META[dirCheck.level].dot} />
            <b>{dirCheck.summary}</b>
            {dirCheck.level !== "ok" && <span className={LEVEL_META[dirCheck.level].pill}>{LEVEL_META[dirCheck.level].label}</span>}
            <div className="spacer" />
            <button type="button" className="btn small" onClick={() => goPane("storage")}>
              数据目录设置
            </button>
          </div>
          <div className="muted small">{dirCheck.detail}</div>

          {report && !report.git.ok && (
            <div className="ec-fix-box">
              <div className="small bad">Git 缺失或不可执行：{report.git.error || "未在 PATH 找到 git"}</div>
              <div className="small">
                <b>修复指引：</b>
                {report.os === "macos"
                  ? "在终端运行 xcode-select --install 安装命令行工具后点击重新检测。"
                  : "请安装 Git for Windows 并勾选「Add Git to PATH」，重启 DevPulse 后复检。"}
              </div>
            </div>
          )}

          {report && report.git.ok && report.os === "windows" && report.git.longpaths_enabled === false && (
            <div className="ec-fix-box" data-testid="ec-longpaths-box">
              <div className="small">
                <b>Windows Git 长路径（core.longpaths）未开启：</b>
                {report.git.longpaths_state === "disabled"
                  ? "检测到全局配置中显式设置了 core.longpaths=false，DevPulse 保留了原配置；深层代码目录或隔离工作区可能因 260 字符上限报错。"
                  : "未能自动写入全局 Git 长路径配置（可能因 .gitconfig 权限受限），建议立即一键开启或在终端执行下方命令。"}
              </div>
              <div className="ec-fix-acts">
                <button
                  type="button"
                  className="btn small"
                  data-testid="ec-enable-longpaths-btn"
                  disabled={longpathsBusy}
                  onClick={() => void enableGitLongpaths()}
                >
                  {longpathsBusy ? <><span className="spin" />开启中…</> : "一键开启 core.longpaths"}
                </button>
                <code className="small muted">git config --global core.longpaths true</code>
              </div>
            </div>
          )}

          {report && report.directories.length > 0 && (
            <div className="ec-sublist">
              {report.directories.map((d) => (
                <div key={d.id} className="ec-subrow">
                  <span className={"dot " + (!d.ok ? "dot-bad" : d.warning ? "dot-w" : "dot-ok")} />
                  <b>{d.label}</b>
                  <code className="small muted ec-path" title={d.path}>{d.path}</code>
                  {!d.ok || d.warning ? (
                    <span className={"pill " + (!d.ok ? "ec-pill-bad" : "team-st-warn")}>
                      {!d.exists ? "不存在" : d.readable && d.writable ? "可读写" : d.readable ? "只读" : "无权限"}
                    </span>
                  ) : (
                    <span className="muted small">可读写</span>
                  )}
                  {d.exists && (
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => openPath(d.path).catch((e) => toastError(e, "打开目录失败"))}
                    >
                      打开目录
                    </button>
                  )}
                  {(!d.ok || d.warning) && d.fix_hint && (
                    <div className="ec-subrow-hint small">{d.warning ? `${d.warning} · ` : ""}{d.fix_hint}</div>
                  )}
                </div>
              ))}
            </div>
          )}
        </div>
      </Group>
    </div>
  );
}
