import { useState } from "react";
import { api, type AgentDiscovery, type AgentProbe, type AgentReadinessReport, type ProbeState } from "../api";
import { actions, getState, toast, toastError } from "../store";
import { agentDisplayName } from "../agent";
import { agentState } from "../agentProbe";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";

/**
 * 统一本地 Agent 就绪校验：优先调用后端 `agents_readiness_check`（复用现有发现缓存与登录检测），
 * 在测试或后端尚未就绪时安全回退到本地 store 状态，绝不静默默认 codex。
 */
export async function checkLocalAgentReadiness(
  selectedAgentId?: string | null,
  opts?: { refresh?: boolean; localProbe?: AgentProbe | null },
): Promise<AgentReadinessReport> {
  const selected = selectedAgentId?.trim() || null;
  if (typeof api.agentsReadinessCheck === "function") {
    try {
      const report = await api.agentsReadinessCheck(selected, Boolean(opts?.refresh));
      if (report && Array.isArray(report.ready_agents)) {
        return report;
      }
    } catch {
      /* 回退到 store 快照推导 */
    }
  }
  return buildFallbackReadinessReport(selected, opts?.localProbe ?? null);
}

export function buildFallbackReadinessReport(
  selected: string | null,
  localProbe?: AgentProbe | null,
): AgentReadinessReport {
  const st = typeof getState === "function" ? getState() : ({} as ReturnType<typeof getState>);
  const discovered: AgentDiscovery[] = st?.discoveredAgents ?? [];
  const probes: Record<string, AgentProbe> = { ...(st?.agentProbes ?? {}) };
  if (localProbe && localProbe.id) probes[localProbe.id] = localProbe;

  const ready_agents = discovered
    .filter((d) => {
      if (!d.enabled || !d.found) return false;
      const p = probes[d.id];
      return p ? agentState(p) === "ready" : false;
    })
    .map((d) => ({
      id: d.id,
      name: d.name,
      vendor: d.vendor,
      version: probes[d.id]?.version ?? d.version,
      account_summary: probes[d.id]?.account_summary ?? null,
    }));

  const installed_unready = discovered
    .filter((d) => d.found && !ready_agents.some((r) => r.id === d.id))
    .map((d) => {
      const p = probes[d.id];
      const state: ProbeState = !d.enabled ? (p ? agentState(p) : "unavailable") : p ? agentState(p) : "unavailable";
      const reason = !d.enabled
        ? `${d.name} 已安装，但尚未在 DevPulse 中启用`
        : state === "not_logged_in"
          ? p?.error || `${d.name} 尚未登录（${d.login_hint}）`
          : p?.error || `${d.name} 登录状态未确认，请先检测`;
      return {
        id: d.id,
        name: d.name,
        vendor: d.vendor,
        enabled: d.enabled,
        found: d.found,
        state,
        reason,
        install_hint: d.install_hint,
        login_hint: d.login_hint,
      };
    });

  const recommended_agent =
    (selected && ready_agents.some((r) => r.id === selected) ? selected : null) ??
    ready_agents[0]?.id ??
    null;

  const selDisc = selected ? discovered.find((d) => d.id === selected) : undefined;
  const selProbe = selected ? probes[selected] : undefined;
  const selReady = Boolean(selected && ready_agents.some((r) => r.id === selected));
  const selName = selected ? selDisc?.name ?? agentDisplayName(selected, st.agents) : null;
  const selState: ProbeState | null = selected
    ? selReady
      ? "ready"
      : selDisc && !selDisc.found
        ? "not_found"
        : selProbe
          ? agentState(selProbe)
          : "unavailable"
    : null;

  let summary: string;
  if (selReady && selName) {
    summary = `${selName} 已就绪`;
  } else if (selected && selName) {
    const alt = ready_agents.length > 0 ? `（可改用已就绪的 ${ready_agents.map((a) => a.name).join("、")}）` : "";
    if (selDisc && !selDisc.found) {
      summary = `当前所选 ${selName} 尚未安装，请先安装或切换其他已就绪 Agent${alt}`;
    } else if (selDisc && !selDisc.enabled) {
      summary = `当前所选 ${selName} 尚未在 DevPulse 中启用，请前往「设置 → Agent」启用${alt}`;
    } else if (selState === "not_logged_in") {
      summary = `当前所选 ${selName} 尚未登录，请先完成登录或切换其他已就绪 Agent${alt}`;
    } else {
      summary = `当前所选 ${selName} 暂未就绪，请先检测登录状态或切换其他已就绪 Agent${alt}`;
    }
  } else if (ready_agents.length > 0) {
    summary = `请先选择执行 Agent（本机已就绪：${ready_agents.map((a) => a.name).join("、")}）`;
  } else if (installed_unready.length > 0) {
    summary = `本机已检测到 ${installed_unready.map((a) => a.name).join("、")}，但尚未启用或未登录；请前往「设置 → Agent」完成绑定与登录。`;
  } else {
    summary = "本机暂未检测到已安装的 AI Agent，请先前往「设置 → Agent」安装并登录任意 Agent（如 Codex、Claude Code、Gemini CLI、OpenCode 等）。";
  }

  return {
    selected_agent: selected,
    selected_ready: selReady,
    selected_name: selName,
    selected_enabled: Boolean(selDisc?.enabled),
    selected_found: Boolean(selDisc?.found),
    selected_state: selState,
    selected_reason: selReady ? null : summary,
    selected_install_hint: selDisc?.install_hint ?? null,
    selected_login_hint: selDisc?.login_hint ?? null,
    ready_agents,
    installed_unready,
    recommended_agent,
    summary,
  };
}

/** 派活页/任务页/恢复弹窗内嵌的 Agent 未就绪引导条：不直接报错，引导选择已就绪 Agent 或去设置绑定。 */
export function AgentReadyGuardBanner({
  report,
  onSelectAgent,
  onRecheck,
  onDismiss,
  rechecking,
  compact,
}: {
  report: AgentReadinessReport;
  onSelectAgent?: (agentId: string) => void;
  onRecheck?: () => void;
  onDismiss?: () => void;
  rechecking?: boolean;
  compact?: boolean;
}) {
  const [enabling, setEnabling] = useState(false);
  const disabledInstalled = report.installed_unready.filter((a) => a.found && !a.enabled);

  const enableDetected = async () => {
    setEnabling(true);
    try {
      await api.agentsEnableDetected();
      await actions.scanAgents(true);
      toast("已启用本机已安装的 Agent", "正在重新核对登录状态…", "success");
      onRecheck?.();
    } catch (e) {
      toastError(e, "启用 Agent 失败");
    } finally {
      setEnabling(false);
    }
  };

  return (
    <div
      className={"banner warn agent-ready-guard" + (compact ? " small" : "")}
      data-testid="agent-ready-guard"
      role="status"
    >
      <Icon name="alert" size={15} />
      <div className="agent-ready-guard-body">
        <div className="agent-ready-guard-title">
          {report.ready_agents.length > 0
            ? report.selected_agent
              ? `当前所选 ${report.selected_name ?? report.selected_agent} 暂未就绪`
              : "请先选择已就绪的 Agent"
            : "本机暂无已就绪的 Agent"}
        </div>
        <div className="agent-ready-guard-desc">{report.summary}</div>
        <div className="agent-ready-guard-actions">
          {onSelectAgent &&
            report.ready_agents.slice(0, 4).map((a) => (
              <button
                key={a.id}
                type="button"
                className="btn primary small"
                data-testid={`guard-pick-agent-${a.id}`}
                onClick={() => onSelectAgent(a.id)}
              >
                选择 {a.name}
              </button>
            ))}
          {report.ready_agents.length === 0 && disabledInstalled.length > 0 && (
            <button
              type="button"
              className="btn primary small"
              disabled={enabling}
              onClick={() => void enableDetected()}
            >
              {enabling ? "启用中…" : `一键启用已安装 (${disabledInstalled.length})`}
            </button>
          )}
          <button
            type="button"
            className={report.ready_agents.length === 0 && disabledInstalled.length === 0 ? "btn primary small" : "btn small"}
            data-testid="guard-open-agent-settings"
            onClick={() =>
              actions.go({
                kind: "settings",
                pane: "engine",
                agentId: report.selected_agent ?? undefined,
              })
            }
          >
            前往设置绑定 / 登录 Agent
          </button>
          {onRecheck && (
            <button type="button" className="btn small" disabled={rechecking} onClick={onRecheck}>
              {rechecking ? "检测中…" : "重新检测"}
            </button>
          )}
          {onDismiss && (
            <button type="button" className="btn ghost small" onClick={onDismiss}>
              知道了
            </button>
          )}
        </div>
      </div>
    </div>
  );
}

/** 飞书任务 / 认领胶囊 / 待认领池触发但本机无已就绪 Agent 时的引导弹窗（带直达设置入口）。 */
export function AgentSetupRequiredModal({
  title,
  reason,
  installedUnready,
  secondaryLabel,
  onSecondary,
  onClose,
}: {
  title: string;
  reason: string;
  installedUnready?: string[];
  secondaryLabel?: string;
  onSecondary?: () => void;
  onClose: () => void;
}) {
  return (
    <Dialog title="需先绑定并登录 Agent" onClose={onClose}>
      <div className="col-gap" data-testid="agent-setup-required-modal">
        <p style={{ margin: 0, fontWeight: 500 }}>{title}</p>
        <p className="muted" style={{ margin: 0 }}>
          {reason || "本机暂未检测到已启用并登录的 AI Agent，暂未启动任务以免直接报错。"}
        </p>
        {installedUnready && installedUnready.length > 0 && (
          <p className="muted" style={{ margin: 0 }}>
            本机已检测到：{installedUnready.join("、")}（请在设置中确认已启用并完成登录）。
          </p>
        )}
        <p className="muted" style={{ margin: 0 }}>
          支持 Codex、Claude Code、Gemini CLI、OpenCode 等任意内置或自定义 Agent，配置好任意一个即可开始派活。
        </p>
        <div className="row-end" style={{ marginTop: 8 }}>
          <button type="button" className="btn" onClick={onClose}>
            稍后处理
          </button>
          {secondaryLabel && onSecondary && (
            <button
              type="button"
              className="btn"
              data-testid="agent-setup-secondary"
              onClick={() => {
                onClose();
                onSecondary();
              }}
            >
              {secondaryLabel}
            </button>
          )}
          <button
            type="button"
            className="btn primary"
            data-testid="agent-setup-open-settings"
            onClick={() => {
              onClose();
              actions.go({ kind: "settings", pane: "engine" });
            }}
          >
            前往设置绑定 Agent
          </button>
        </div>
      </div>
    </Dialog>
  );
}
