import { AgentSetup } from "./AgentSetup";
import { AgentProbePanel, useStagedAgentProbe } from "./AgentProbeView";
import { useState } from "react";
import { openPath } from "@tauri-apps/plugin-opener";
import { api, errText, type AgentProbe } from "../api";
import {
  type FeedbackContext,
  type HumanErrorHint,
  type PilotActionKind,
  type PilotFunnelState,
  type PilotStage,
} from "../pilot";
import { toast, toastError } from "../store";
import { openFeedbackDialog } from "./FeedbackDialog";
import { Icon } from "./Icon";

export function HumanErrorCard({
  agentId,
  agentName,
  hint,
  stage,
  compact = false,
  feedbackContext,
  onAction,
  onProbeResult,
  onRetryDispatch,
  onDismiss,
}: {
  agentId?: string;
  agentName?: string;
  hint: HumanErrorHint;
  stage: PilotStage;
  compact?: boolean;
  feedbackContext?: Partial<FeedbackContext>;
  onAction?: (kind: PilotActionKind) => void;
  onProbeResult?: (probe: AgentProbe) => void;
  onRetryDispatch?: () => void;
  onDismiss?: () => void;
}) {
  const [copiedCmd, setCopiedCmd] = useState(false);
  const [showRaw, setShowRaw] = useState(false);
  const [repairing, setRepairing] = useState(false);
  const [repairedNote, setRepairedNote] = useState<string | null>(null);
  const stagedProbe = useStagedAgentProbe(agentId);

  const canInlineAgentProbe =
    Boolean(agentId) &&
    (stage === "dispatch" || stage === "agent") &&
    hint.category !== "git_missing" &&
    hint.category !== "git_clt_missing";

  const handleRecheck = async (relaxTimeout = false) => {
    if (canInlineAgentProbe && agentId) {
      const res = await stagedProbe.runProbe({ relaxTimeout, notifyToast: true });
      if (res) onProbeResult?.(res);
      return;
    }
    onAction?.("recheck");
  };

  const handleRepairCodexConfig = async () => {
    if (repairing) return;
    setRepairing(true);
    try {
      const res = await api.codexConfigRepair();
      setRepairedNote(res.message);
      toast("Codex 配置已备份并修复", res.message, "success");
      onAction?.("repair_codex_config");
    } catch (e) {
      toastError(e, "自动修复失败");
    } finally {
      setRepairing(false);
    }
  };

  const handleOpenCodexConfigDir = async () => {
    try {
      const diag = await api.codexConfigDiagnose();
      await openPath(diag.config_dir);
      onAction?.("open_codex_config");
    } catch (e) {
      toast("无法打开配置目录", errText(e), "warn");
    }
  };

  const copyCommand = async () => {
    if (!hint.command) return;
    try {
      await navigator.clipboard.writeText(hint.command);
      setCopiedCmd(true);
      toast("已复制命令", hint.command, "success");
      setTimeout(() => setCopiedCmd(false), 1800);
    } catch {
      toast("复制失败", "请手动选中命令复制", "warn");
    }
  };

  const openFeedback = () => {
    openFeedbackDialog({
      ...feedbackContext,
      agentId: feedbackContext?.agentId ?? agentId,
      stage,
      category:
        feedbackContext?.category ??
        (stage === "git" || stage === "agent"
          ? "onboarding"
          : stage === "dispatch"
            ? "dispatch"
            : stage === "team"
              ? "collab"
              : "bug"),
      title: feedbackContext?.title ?? `[${stage === "git" || stage === "agent" ? "首装" : "排障"}] ${hint.title}`,
      phenomenon: feedbackContext?.phenomenon ?? hint.summary,
      hintSummary: hint.summary,
      errorRaw: feedbackContext?.errorRaw ?? hint.raw,
    });
  };

  return (
    <div className={"pilot-err" + (compact ? " compact" : "")} role="alert">
      <div className="pilot-err-h">
        <Icon name="alert" size={14} className="pilot-err-ic" />
        <strong>{hint.title}</strong>
        <div className="spacer" />
        {onDismiss && (
          <button type="button" className="btn icon ghost small" aria-label="关闭提示" onClick={onDismiss}>
            <Icon name="x" size={12} />
          </button>
        )}
      </div>
      <p className="pilot-err-sum">{hint.summary}</p>
      {hint.steps.length > 0 && (
        <ol className="pilot-err-steps">
          {hint.steps.map((s, idx) => (
            <li key={idx}>{s}</li>
          ))}
        </ol>
      )}
      {hint.command && agentId && (hint.category === "agent_missing" || hint.category === "agent_not_logged_in") ? (
        hint.command === "npm i -g @openai/codex && codex login" ? <>
          <AgentSetup agentId="codex" action="install" hint="npm i -g @openai/codex" onRefresh={() => onAction?.("recheck")} />
          <AgentSetup agentId="codex" action="login" hint="codex login" onRefresh={() => onAction?.("recheck")} />
        </> : <AgentSetup agentId={agentId} action={hint.category === "agent_missing" ? "install" : "login"} hint={hint.command}
          onRefresh={stage === "agent" ? () => onAction?.("recheck") : undefined} />
      ) : hint.command && (
        <div className="pilot-cmd">
          <code>{hint.command}</code>
          <button type="button" className="btn small" onClick={copyCommand}>
            <Icon name={copiedCmd ? "check" : "copy"} size={12} />
            {copiedCmd ? "已复制" : "复制命令"}
          </button>
        </div>
      )}
      <div className="pilot-err-acts">
        {hint.action === "repair_codex_config" && (
          <>
            <button
              type="button"
              className="btn small primary"
              disabled={repairing}
              onClick={handleRepairCodexConfig}
            >
              {repairing ? "备份并修复中…" : "一键备份并修复 config.toml"}
            </button>
            <button
              type="button"
              className="btn small"
              onClick={handleOpenCodexConfigDir}
            >
              <Icon name="folder" size={13} />打开配置目录
            </button>
          </>
        )}
        {hint.action === "use_in_place" && onAction && (
          <button type="button" className="btn small primary" onClick={() => onAction("use_in_place")}>
            改用「直接改项目目录」
          </button>
        )}
        {hint.action === "open_agents" && onAction && (
          <button type="button" className="btn small primary" onClick={() => onAction("open_agents")}>
            检查 Agent 设置
          </button>
        )}
        {hint.action === "recheck" && (canInlineAgentProbe || onAction) && (
          <button
            type="button"
            className="btn small primary"
            disabled={stagedProbe.state.running}
            onClick={() => void handleRecheck(false)}
          >
            {stagedProbe.state.running ? (
              <>
                <span className="spin" />
                检测中…
              </>
            ) : (
              <>
                <Icon name="refresh" size={12} />
                重新检测
              </>
            )}
          </button>
        )}
        {hint.action === "add_project" && onAction && (
          <button type="button" className="btn small primary" onClick={() => onAction("add_project")}>
            选择项目目录…
          </button>
        )}
        <button type="button" className="btn small" onClick={openFeedback}>
          <Icon name="info" size={13} />反馈与诊断
        </button>
        {hint.raw && (
          <button
            type="button"
            className="link small"
            aria-expanded={showRaw}
            onClick={() => setShowRaw((v) => !v)}
          >
            {showRaw ? "隐藏原始报错" : "查看原始报错"}
          </button>
        )}
      </div>
      {canInlineAgentProbe && agentId && (
        <AgentProbePanel
          agentId={agentId}
          agentName={agentName}
          running={stagedProbe.state.running}
          elapsedMs={stagedProbe.state.elapsedMs}
          stages={stagedProbe.state.stages}
          coldStartRelaxed={stagedProbe.state.coldStartRelaxed}
          result={stagedProbe.state.result}
          error={stagedProbe.state.error}
          compact
          onRetry={() => void handleRecheck(false)}
          onRetryRelaxed={() => void handleRecheck(true)}
          onOpenSettings={onAction ? () => onAction("open_agents") : undefined}
          onSuccessAction={onRetryDispatch}
          successActionLabel="重试本回合"
        />
      )}
      {repairedNote && (
        <div className="small" style={{ color: "var(--success-text)", marginTop: 6 }}>
          {repairedNote}
        </div>
      )}
      {showRaw && hint.raw && <pre className="out pilot-err-raw">{hint.raw}</pre>}
    </div>
  );
}

export function PilotChecklist({
  agentId,
  funnel,
  busy,
  onAction,
  onDismiss,
}: {
  agentId?: string;
  funnel: PilotFunnelState;
  busy?: boolean;
  onAction: (kind: PilotActionKind) => void;
  onDismiss?: () => void;
}) {
  const activeHintStep =
    funnel.firstBlocker ??
    funnel.steps.find((s) => s.status === "pending" && Boolean(s.hint)) ??
    null;

  return (
    <section className="pilot-card" aria-label="首装到首次派活就绪检查">
      <div className="pilot-head">
        <div className="pilot-head-l">
          <span className={"dot " + (funnel.hasBlocker ? "dot-w" : funnel.allReadyToDispatch ? "dot-ok" : "dot-off")} />
          <strong>首装就绪检查</strong>
          <span className="pill">{funnel.completedCount} / {funnel.totalCount}</span>
          {funnel.allReadyToDispatch && !funnel.firstTaskSucceeded && (
            <span className="muted small">环境已就绪，发送第一条任务即可完成验证</span>
          )}
        </div>
        <div className="pilot-head-r">
          <button
            type="button"
            className="btn small"
            disabled={busy}
            onClick={() => onAction("recheck")}
          >
            {busy ? <><span className="spin" />检测中…</> : <><Icon name="refresh" size={12} />重新检测</>}
          </button>
          <button
            type="button"
            className="btn small"
            onClick={() => onAction("open_feedback")}
          >
            <Icon name="info" size={12} />反馈与诊断
          </button>
          {onDismiss && !funnel.hasBlocker && (
            <button
              type="button"
              className="link small"
              onClick={onDismiss}
            >
              收起
            </button>
          )}
        </div>
      </div>

      <div className="pilot-steps">
        {funnel.steps.map((step, idx) => (
          <div key={step.id} className={"pilot-step st-" + step.status}>
            <div className="pilot-step-top">
              <span className="pilot-step-mark">
                {step.status === "done" ? (
                  <Icon name="checkCircle" size={14} />
                ) : step.status === "error" ? (
                  <Icon name="alert" size={14} />
                ) : step.status === "checking" ? (
                  <span className="spin" />
                ) : (
                  <span className="pilot-step-num">{idx + 1}</span>
                )}
              </span>
              <span className="pilot-step-title">{step.title}</span>
            </div>
            <div className="pilot-step-detail">{step.detail}</div>
            {(step.primaryAction || step.secondaryAction) && step.status !== "done" && (
              <div className="pilot-step-acts">
                {step.primaryAction && (
                  <button
                    type="button"
                    className={"btn small" + (step.status === "error" ? " primary" : "")}
                    disabled={busy}
                    onClick={() => onAction(step.primaryAction!.kind)}
                  >
                    {step.primaryAction.label}
                  </button>
                )}
                {step.secondaryAction && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={busy}
                    onClick={() => onAction(step.secondaryAction!.kind)}
                  >
                    {step.secondaryAction.label}
                  </button>
                )}
              </div>
            )}
          </div>
        ))}
      </div>

      {activeHintStep?.hint && (
        <HumanErrorCard
          agentId={agentId}
          hint={activeHintStep.hint}
          stage={
            activeHintStep.id === "git"
              ? "git"
              : activeHintStep.id === "agent"
                ? "agent"
                : activeHintStep.id === "workspace"
                  ? "project"
                  : "dispatch"
          }
          compact
          onAction={onAction}
        />
      )}
    </section>
  );
}
