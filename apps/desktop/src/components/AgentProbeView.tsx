import { useCallback, useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  api,
  errText,
  type AgentProbe,
  type AgentProbeLogView,
  type AgentProbeStageEvent,
  type ProbeStageResult,
} from "../api";
import { actions, toast, toastError } from "../store";
import { AgentSetup } from "./AgentSetup";
import { Icon } from "./Icon";

export function formatProbeMs(ms: number | null | undefined): string {
  if (ms == null || Number.isNaN(ms)) return "";
  if (ms < 1000) return `${Math.max(0, Math.round(ms))} ms`;
  return `${(ms / 1000).toFixed(1)}s`;
}

export function defaultPendingStages(agentId: string): ProbeStageResult[] {
  if (agentId === "codex") {
    return [
      { id: "spawn", label: "进程启动", status: "running", detail: "准备启动 codex app-server…" },
      { id: "handshake", label: "协议握手", status: "pending" },
      { id: "account", label: "账号校验", status: "pending" },
    ];
  }
  if (agentId === "claude" || agentId === "grok") {
    return [
      { id: "spawn", label: "进程启动", status: "running", detail: "准备检查 CLI…" },
      { id: "auth", label: "登录校验", status: "pending" },
    ];
  }
  return [
    { id: "spawn", label: "进程启动", status: "running", detail: "准备代理环境并启动 ACP 进程…" },
    { id: "handshake", label: "ACP 握手", status: "pending" },
    { id: "session_new", label: "session/new", status: "pending" },
  ];
}

export interface StagedProbeState {
  running: boolean;
  elapsedMs: number;
  stages: ProbeStageResult[];
  coldStartRelaxed: boolean;
  result: AgentProbe | null;
  error: string | null;
}

/**
 * 统一分阶段 Agent 探活 Hook：
 * - 点击即刻进入进行中状态并实时计时；
 * - 实时接收后端 `dp-agent-probe-stage` 事件推进「进程启动 → ACP 握手 → session/new」；
 * - 返回明确成功/失败原因、总耗时与可执行诊断。
 */
export function useStagedAgentProbe(agentId: string | undefined) {
  const [state, setState] = useState<StagedProbeState>({
    running: false,
    elapsedMs: 0,
    stages: [],
    coldStartRelaxed: false,
    result: null,
    error: null,
  });
  const activeProbeIdRef = useRef<string | null>(null);
  const startedAtRef = useRef<number>(0);

  // 切换 agentId 时重置上次检测态
  useEffect(() => {
    activeProbeIdRef.current = null;
    setState({
      running: false,
      elapsedMs: 0,
      stages: [],
      coldStartRelaxed: false,
      result: null,
      error: null,
    });
  }, [agentId]);

  // 进行中实时计时（每 150ms 刷新已用耗时，避免看起来卡死没反应）
  useEffect(() => {
    if (!state.running) return;
    const timer = setInterval(() => {
      if (startedAtRef.current > 0) {
        setState((prev) => (prev.running ? { ...prev, elapsedMs: Date.now() - startedAtRef.current } : prev));
      }
    }, 150);
    return () => clearInterval(timer);
  }, [state.running]);

  const runProbe = useCallback(
    async (opts?: { relaxTimeout?: boolean; notifyToast?: boolean }): Promise<AgentProbe | null> => {
      if (!agentId) return null;
      const probeId = `probe-${agentId}-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
      activeProbeIdRef.current = probeId;
      startedAtRef.current = Date.now();
      const initialStages = defaultPendingStages(agentId);
      setState({
        running: true,
        elapsedMs: 0,
        stages: initialStages,
        coldStartRelaxed: Boolean(opts?.relaxTimeout),
        result: null,
        error: null,
      });

      let unlisten: (() => void) | null = null;
      try {
        unlisten = await listen<AgentProbeStageEvent>("dp-agent-probe-stage", (ev) => {
          const p = ev.payload;
          if (!p) return;
          if (activeProbeIdRef.current !== probeId) return;
          if (p.probe_id && p.probe_id !== probeId) return;
          if (!p.probe_id && p.agent_id !== agentId) return;
          setState((prev) => ({
            ...prev,
            stages: p.stages?.length ? p.stages : prev.stages,
            elapsedMs: Math.max(prev.elapsedMs, p.elapsed_ms ?? 0),
            coldStartRelaxed: p.cold_start_relaxed ?? prev.coldStartRelaxed,
          }));
        }).catch(() => null);

        const res = await api.agentProbe(agentId, {
          probeId,
          relaxTimeout: opts?.relaxTimeout ?? false,
        });
        if (activeProbeIdRef.current !== probeId) return null;
        const totalMs = res.elapsed_ms ?? Math.max(0, Date.now() - startedAtRef.current);
        setState({
          running: false,
          elapsedMs: totalMs,
          stages: res.stages?.length ? res.stages : initialStages.map((s) => ({ ...s, status: res.ok ? "ok" : "failed" })),
          coldStartRelaxed: Boolean(res.cold_start_relaxed),
          result: res,
          error: res.ok ? null : (res.diagnostics?.root_cause_summary ?? res.error ?? "检测未通过"),
        });
        if (opts?.notifyToast !== false) {
          if (res.ok) {
            toast(
              `${res.name} 检测通过（${formatProbeMs(totalMs)}）`,
              res.account_summary ?? res.protocol_info ?? undefined,
              "success",
            );
          } else {
            const stageLabel =
              res.stages?.find((s) => s.id === res.failed_stage)?.label ?? res.failed_stage ?? null;
            toast(
              `${res.name} 检测失败${stageLabel ? `（${stageLabel}）` : ""} · ${formatProbeMs(totalMs)}`,
              res.diagnostics?.root_cause_summary ?? res.error ?? "请展开诊断查看详情",
              "warn",
            );
          }
        }
        return res;
      } catch (e) {
        if (activeProbeIdRef.current !== probeId) return null;
        const msg = errText(e);
        const totalMs = Math.max(0, Date.now() - startedAtRef.current);
        setState((prev) => ({
          ...prev,
          running: false,
          elapsedMs: totalMs,
          result: null,
          error: msg,
        }));
        if (opts?.notifyToast !== false) {
          toastError(e, "重新检测失败");
        }
        return null;
      } finally {
        unlisten?.();
      }
    },
    [agentId],
  );

  return { state, runProbe };
}

function rootCauseTag(kind?: string | null): string | null {
  switch (kind) {
    case "auth_required":
      return "登录态 / 浏览器登录";
    case "welcome_prompt":
      return "首次欢迎确认阻塞";
    case "proxy_or_network":
      return "代理 / 网络建连";
    case "cold_start_timeout":
      return "冷启动超时";
    case "binary_missing":
      return "未找到 CLI";
    case "process_crash":
      return "进程启动失败";
    default:
      return null;
  }
}

export function AgentProbePanel({
  agentId,
  agentName,
  running,
  elapsedMs,
  stages,
  coldStartRelaxed,
  result,
  error,
  compact = false,
  onRetry,
  onRetryRelaxed,
  onOpenSettings,
  openSettingsLabel,
  onSuccessAction,
  successActionLabel,
}: {
  agentId: string;
  agentName?: string;
  running: boolean;
  elapsedMs: number;
  stages: ProbeStageResult[];
  coldStartRelaxed?: boolean;
  result: AgentProbe | null;
  error?: string | null;
  compact?: boolean;
  onRetry?: () => void;
  onRetryRelaxed?: () => void;
  onOpenSettings?: () => void;
  openSettingsLabel?: string;
  onSuccessAction?: () => void;
  successActionLabel?: string;
}) {
  const [copiedCmd, setCopiedCmd] = useState(false);
  const [logOpen, setLogOpen] = useState(false);
  const [logLoading, setLogLoading] = useState(false);
  const [logView, setLogView] = useState<AgentProbeLogView | null>(null);

  if (!running && !result && !error && stages.length === 0) return null;

  const displayName = result?.name ?? agentName ?? agentId;
  const effectiveStages = result?.stages?.length ? result.stages : stages;
  const diag = result?.diagnostics ?? null;
  const totalMs = result?.elapsed_ms ?? elapsedMs;
  const isOk = !running && Boolean(result?.ok);
  const isFail = !running && (!result?.ok || Boolean(error));
  const failedStageLabel =
    effectiveStages.find((s) => s.id === result?.failed_stage || s.status === "failed")?.label ??
    result?.failed_stage ??
    null;
  const causeBadge = rootCauseTag(diag?.root_cause_kind);

  const copyText = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedCmd(true);
      toast(`已复制${label}`, text, "success");
      setTimeout(() => setCopiedCmd(false), 1800);
    } catch {
      toast("复制失败", "请手动选中复制", "warn");
    }
  };

  const openLogDir = async () => {
    if (!api.openAgentProbeLogDir) return;
    try {
      const dir = await api.openAgentProbeLogDir();
      toast("已打开日志目录", dir, "info");
    } catch (e) {
      toastError(e, "打开日志目录失败");
    }
  };

  const toggleLogViewer = async () => {
    const next = !logOpen;
    setLogOpen(next);
    if (next && api.readAgentProbeLog) {
      setLogLoading(true);
      try {
        const view = await api.readAgentProbeLog(16384);
        setLogView(view);
      } catch (e) {
        toastError(e, "读取诊断日志失败");
      } finally {
        setLogLoading(false);
      }
    }
  };

  const handleOpenSettings = () => {
    if (onOpenSettings) onOpenSettings();
    else actions.go({ kind: "settings", pane: "engine", agentId });
  };

  const toneClass = running ? "running-box" : isOk ? "ok-box" : "warn-box";

  return (
    <div
      className={`agent-probe-panel ${toneClass}${compact ? " compact" : ""}`}
      role="status"
      aria-live="polite"
      data-probe-state={running ? "running" : isOk ? "ok" : "failed"}
    >
      <div className="agent-probe-head">
        <div className="agent-probe-title">
          {running ? (
            <>
              <span className="spin" />
              <strong>正在检测 {displayName}…</strong>
            </>
          ) : isOk ? (
            <>
              <Icon name="checkCircle" size={14} />
              <strong>{displayName} 检测通过</strong>
            </>
          ) : (
            <>
              <Icon name="alert" size={14} />
              <strong>
                {displayName} 检测失败{failedStageLabel ? `（卡在 ${failedStageLabel}）` : ""}
              </strong>
            </>
          )}
          {causeBadge && isFail && <span className="pill">{causeBadge}</span>}
          {(coldStartRelaxed || result?.cold_start_relaxed) && (
            <span className="pill" title="系统已自动识别冷启动并放宽本次等待时间">
              冷启动放宽
            </span>
          )}
        </div>
        <span className="agent-probe-elapsed">
          <Icon name="clock" size={12} />
          {formatProbeMs(totalMs)}
        </span>
      </div>

      {effectiveStages.length > 0 && (
        <ol className="agent-probe-stages" aria-label="检测阶段进度">
          {effectiveStages.map((st, idx) => (
            <li key={st.id} className={`probe-stage st-${st.status}`}>
              <span className="probe-stage-mark">
                {st.status === "ok" ? (
                  <Icon name="checkCircle" size={13} />
                ) : st.status === "failed" ? (
                  <Icon name="x" size={13} />
                ) : st.status === "running" ? (
                  <span className="spin" />
                ) : (
                  <span className="probe-stage-idx">{idx + 1}</span>
                )}
              </span>
              <span className="probe-stage-body">
                <span className="probe-stage-name">
                  {st.label}
                  {st.elapsed_ms != null && (
                    <small className="muted"> {formatProbeMs(st.elapsed_ms)}</small>
                  )}
                </span>
                {st.detail && <small className="probe-stage-detail">{st.detail}</small>}
              </span>
            </li>
          ))}
        </ol>
      )}

      {isOk && result && (
        <div className="agent-probe-ok-meta">
          <span>
            {[
              result.protocol_info,
              result.account_summary,
              result.capabilities?.length ? `支持：${result.capabilities.join(" / ")}` : null,
            ]
              .filter(Boolean)
              .join(" · ") || "连通正常，可以继续派活"}
          </span>
          {onSuccessAction && (
            <button type="button" className="btn small primary" onClick={onSuccessAction}>
              {successActionLabel ?? "立即重试"}
            </button>
          )}
        </div>
      )}

      {isFail && (
        <div className="agent-probe-diag">
          <p className="agent-probe-reason">
            {diag?.root_cause_summary ?? error ?? result?.error ?? "检测未通过，请查看下方诊断信息"}
          </p>

          {diag?.terminal_command && (
            <div className="probe-diag-row">
              <span className="probe-diag-label">终端直跑</span>
              <code className="probe-diag-code">{diag.terminal_command}</code>
              <button
                type="button"
                className="btn small"
                onClick={() => copyText(diag.terminal_command!, "终端直跑命令")}
              >
                <Icon name={copiedCmd ? "check" : "copy"} size={12} />
                {copiedCmd ? "已复制" : "一键复制"}
              </button>
            </div>
          )}

          {diag?.login_check && (
            <div className="probe-diag-row">
              <span className="probe-diag-label">登录态</span>
              <span className={"probe-diag-val st-" + diag.login_check.status}>
                {diag.login_check.summary}
              </span>
            </div>
          )}

          {diag?.login_check?.status === "not_logged_in" && (
            <AgentSetup
              agentId={agentId}
              action="login"
              hint={diag.login_check.command ?? `${agentId} login`}
              onRefresh={onRetry}
            />
          )}

          {diag?.proxy_check && (
            <div className="probe-diag-row">
              <span className="probe-diag-label">代理检查</span>
              <span className="probe-diag-val">
                {diag.proxy_check.summary}
                {(diag.proxy_check.https_proxy || diag.proxy_check.http_proxy || diag.proxy_check.all_proxy) && (
                  <code className="probe-diag-inline">
                    {[
                      diag.proxy_check.https_proxy ? `HTTPS=${diag.proxy_check.https_proxy}` : null,
                      diag.proxy_check.http_proxy && diag.proxy_check.http_proxy !== diag.proxy_check.https_proxy
                        ? `HTTP=${diag.proxy_check.http_proxy}`
                        : null,
                      diag.proxy_check.all_proxy ? `ALL=${diag.proxy_check.all_proxy}` : null,
                    ]
                      .filter(Boolean)
                      .join(" · ")}
                  </code>
                )}
              </span>
            </div>
          )}

          {diag?.suggestions && diag.suggestions.length > 0 && (
            <ol className="probe-diag-steps">
              {diag.suggestions.map((step, i) => (
                <li key={i}>{step}</li>
              ))}
            </ol>
          )}

          <div className="probe-diag-acts">
            {onRetryRelaxed && (
              <button type="button" className="btn small primary" disabled={running} onClick={onRetryRelaxed}>
                <Icon name="refresh" size={12} />
                放宽超时重试
              </button>
            )}
            {onRetry && !onRetryRelaxed && (
              <button type="button" className="btn small primary" disabled={running} onClick={onRetry}>
                <Icon name="refresh" size={12} />
                再次检测
              </button>
            )}
            <button type="button" className="btn small" onClick={handleOpenSettings}>
              <Icon name="sliders" size={12} />
              {openSettingsLabel ?? "连接与排查设置"}
            </button>
            <button type="button" className="btn small" onClick={toggleLogViewer}>
              <Icon name="file" size={12} />
              {logOpen ? "收起诊断日志" : "查看诊断日志"}
            </button>
            {typeof api.openAgentProbeLogDir === "function" && (
              <button type="button" className="btn small" onClick={openLogDir}>
                <Icon name="folder" size={12} />
                打开日志目录
              </button>
            )}
          </div>

          {logOpen && (
            <div className="probe-diag-logbox">
              {diag?.stderr_excerpt && (
                <>
                  <div className="muted small">本次进程 stderr / 内部日志摘录（已脱敏）：</div>
                  <pre className="out probe-diag-pre">{diag.stderr_excerpt}</pre>
                </>
              )}
              {logLoading ? (
                <div className="muted small">正在读取日志文件…</div>
              ) : logView ? (
                <>
                  <div className="probe-diag-loghead">
                    <span className="muted small">日志文件：<code>{logView.log_path}</code></span>
                    {logView.content && (
                      <button
                        type="button"
                        className="link small"
                        onClick={() => copyText(logView.content, "诊断日志")}
                      >
                        复制日志
                      </button>
                    )}
                  </div>
                  <pre className="out probe-diag-pre">
                    {logView.content || "暂无历史探活日志"}
                  </pre>
                </>
              ) : !diag?.stderr_excerpt ? (
                <div className="muted small">本次进程无额外 stderr 输出，可点「打开日志目录」查看完整记录。</div>
              ) : null}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
