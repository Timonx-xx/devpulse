import { useEffect, useState } from "react";
import { openPath } from "@tauri-apps/plugin-opener";
import { codexState } from "../agentProbe";
import {
  api,
  errText,
  type AgentConnectivityResult,
  type CodexConfigBoolChoice,
  type CodexConfigContextLine,
  type CodexConfigDiagnosis,
  type CodexConfigRepairResult,
} from "../api";
import { toast, toastError } from "../store";
import { Icon } from "./Icon";

interface RetestStatus {
  ok: boolean;
  summary: string;
  detail?: string | null;
  elapsedMs?: number | null;
}

function ContextCodeBlock({
  lines,
  label,
}: {
  lines: CodexConfigContextLine[];
  label: string;
}) {
  if (!lines.length) return null;
  return (
    <div className="ccfg-code" role="region" aria-label={label} data-testid="ccfg-context-code">
      {lines.map((cl, idx) => (
        <div
          key={`${cl.line_no}-${idx}`}
          className={"ccfg-line" + (cl.is_error_line ? " is-err" : "")}
          data-error-line={cl.is_error_line ? "1" : "0"}
        >
          <span className="ccfg-ln">{cl.line_no}</span>
          <span className="ccfg-mark" aria-hidden="true">
            {cl.is_error_line ? ">" : " "}
          </span>
          <code className="ccfg-txt">{cl.text || " "}</code>
        </div>
      ))}
    </div>
  );
}

/**
 * Codex `config.toml` 交互式诊断与修复面板：
 * - 直接展示报错行原文与前后上下文、明确指出哪个开关被写成了表/错误类型；
 * - 提供两个明确按钮「设为 true（开启）」/「设为 false（关闭）」，点选后自动备份、修复并校验（失败自动回滚）；
 * - 全部修复通过后自动重跑 AI 连通测试并展示实时回执；
 * - 即使无法推断具体开关名（或语法错误），也直接定位并展示报错行与上下文，不让用户自己翻行号。
 */
export function CodexConfigFixer({
  initialDiagnosis,
  errorHint,
  compact = false,
  onRunConnectivityTest,
  onRepaired,
  onOpenConfig,
}: {
  initialDiagnosis?: CodexConfigDiagnosis | null;
  errorHint?: string | null;
  compact?: boolean;
  onRunConnectivityTest?: () => Promise<AgentConnectivityResult | null | void>;
  onRepaired?: (res: CodexConfigRepairResult) => void | Promise<void>;
  onOpenConfig?: () => void;
}) {
  const [diag, setDiag] = useState<CodexConfigDiagnosis | null>(initialDiagnosis ?? null);
  const [loading, setLoading] = useState(!initialDiagnosis);
  const [diagErr, setDiagErr] = useState<string | null>(null);
  const [repairingKey, setRepairingKey] = useState<string | null>(null);
  const [repairErr, setRepairErr] = useState<string | null>(null);
  const [repairedNotes, setRepairedNotes] = useState<string[]>([]);
  const [retestBusy, setRetestBusy] = useState(false);
  const [retestStatus, setRetestStatus] = useState<RetestStatus | null>(null);

  const loadDiagnosis = async (hint?: string | null) => {
    setLoading(true);
    setDiagErr(null);
    try {
      const next = await api.codexConfigDiagnose(hint ?? null);
      setDiag(next);
      return next;
    } catch (e) {
      setDiagErr(errText(e));
      return null;
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    let active = true;
    if (initialDiagnosis) {
      setDiag(initialDiagnosis);
      const hasDetail =
        (initialDiagnosis.issues?.length ?? 0) > 0 ||
        (initialDiagnosis.context_lines?.length ?? 0) > 0;
      const needsEnrich =
        Boolean(errorHint) &&
        !hasDetail &&
        initialDiagnosis.status !== "missing";
      if (!needsEnrich) {
        setLoading(false);
        return;
      }
    }
    setLoading(true);
    setDiagErr(null);
    api
      .codexConfigDiagnose(errorHint ?? null)
      .then((res) => {
        if (active) setDiag(res);
      })
      .catch((e) => {
        if (active) setDiagErr(errText(e));
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [initialDiagnosis, errorHint]);

  const runConnectivityCheck = async () => {
    setRetestBusy(true);
    setRetestStatus(null);
    try {
      if (onRunConnectivityTest) {
        const external = await onRunConnectivityTest();
        if (external && typeof external === "object" && "ok" in external) {
          setRetestStatus({
            ok: external.ok,
            summary: external.summary,
            detail: external.ok ? external.reply_preview : (external.error ?? external.fix_hint),
            elapsedMs: external.elapsed_ms,
          });
        } else {
          setRetestStatus({
            ok: true,
            summary: "已自动重跑 AI 连通测试",
          });
        }
        return;
      }
      if (typeof api.agentConnectivityTest === "function") {
        const res = await api.agentConnectivityTest({
          agentId: "codex",
          timeoutMs: 5000,
        });
        setRetestStatus({
          ok: res.ok,
          summary: res.summary,
          detail: res.ok ? res.reply_preview : (res.error ?? res.fix_hint),
          elapsedMs: res.elapsed_ms,
        });
        if (res.ok) {
          toast("AI 连通测试通过", res.summary, "success");
        } else {
          toast("AI 连通测试未通过", res.error ?? res.summary, "warn");
        }
        return;
      }
      if (typeof api.codexProbe === "function") {
        const p = await api.codexProbe();
        const ready = codexState(p) === "ready";
        setRetestStatus({
          ok: ready,
          summary: ready ? "Codex AI 连通测试通过" : "Codex 连通测试未通过",
          detail: ready
            ? [p.version, p.account_type].filter(Boolean).join(" · ") || "本机登录就绪"
            : (p.error ?? "请检查 Codex 登录状态"),
          elapsedMs: p.elapsed_ms,
        });
      }
    } catch (e) {
      setRetestStatus({
        ok: false,
        summary: "AI 连通测试执行失败",
        detail: errText(e),
      });
    } finally {
      setRetestBusy(false);
    }
  };

  const applyRepair = async (
    actionKey: string,
    choices?: CodexConfigBoolChoice[] | null,
  ) => {
    if (repairingKey || retestBusy) return;
    setRepairingKey(actionKey);
    setRepairErr(null);
    setRetestStatus(null);
    try {
      const res = await api.codexConfigRepair(choices ?? null);
      setRepairedNotes((prev) => [...prev, res.message]);
      toast("Codex 配置已备份并修复", res.message, "success");

      const remaining = res.remaining_issues ?? 0;
      if (remaining > 0) {
        await loadDiagnosis(null);
        return;
      }

      const fresh = await loadDiagnosis(null);
      const stillBroken =
        fresh &&
        fresh.status !== "ok" &&
        fresh.status !== "missing" &&
        ((fresh.issues?.length ?? 0) > 0 || fresh.status === "wrong_bool");
      if (stillBroken) {
        return;
      }

      // 全部修复验证通过：先自动重跑 AI 连通测试并拿到结果，再通知父组件刷新状态
      await runConnectivityCheck();
      await onRepaired?.(res);
    } catch (e) {
      const msg = errText(e);
      setRepairErr(msg);
      toastError(e, "修复 config.toml 失败");
      await loadDiagnosis(errorHint ?? null);
    } finally {
      setRepairingKey(null);
    }
  };

  const handleOpenFile = async () => {
    try {
      const target = diag ?? (await loadDiagnosis(errorHint ?? null));
      if (!target) return;
      const p = target.exists && target.config_path ? target.config_path : target.config_dir;
      if (p) {
        await openPath(p);
        onOpenConfig?.();
      }
    } catch (e) {
      toast("无法打开 config.toml", errText(e), "warn");
    }
  };

  const handleOpenDir = async () => {
    try {
      const target = diag ?? (await loadDiagnosis(errorHint ?? null));
      if (!target?.config_dir) return;
      await openPath(target.config_dir);
      onOpenConfig?.();
    } catch (e) {
      toast("无法打开配置目录", errText(e), "warn");
    }
  };

  const issues = diag?.issues ?? [];
  const fallbackContext = diag?.context_lines ?? [];
  const isOk = diag?.status === "ok" || diag?.status === "missing";
  const allInferrable =
    issues.length > 1 && issues.every((i) => typeof i.inferred_value === "boolean");

  return (
    <div
      className={"ccfg-wrap" + (compact ? " compact" : "")}
      data-testid="codex-config-fixer"
    >
      {loading && (
        <div className="ccfg-loading small muted">
          <span className="spin" />
          正在定位 config.toml 报错行与具体开关…
        </div>
      )}

      {!loading && diagErr && (
        <div className="ccfg-err small bad">
          <span>无法读取 Codex 配置诊断：{diagErr}</span>
          <button
            type="button"
            className="btn small"
            onClick={() => void loadDiagnosis(errorHint ?? null)}
          >
            重试定位
          </button>
        </div>
      )}

      {!loading && diag && !isOk && (
        <>
          <div className="ccfg-head">
            <span className="small">
              <b>配置文件：</b>
              <code>{diag.config_path || "~/.codex/config.toml"}</code>
              {diag.error_line ? <span className="pill">第 {diag.error_line} 行</span> : null}
            </span>
            <div className="spacer" />
            {allInferrable && (
              <button
                type="button"
                className="btn small primary"
                disabled={Boolean(repairingKey) || retestBusy}
                onClick={() =>
                  void applyRepair(
                    "__auto__",
                    issues.map((i) => ({
                      key_path: i.key_path,
                      value: Boolean(i.inferred_value),
                    })),
                  )
                }
              >
                {repairingKey === "__auto__" ? "备份并修复中…" : "按推荐一键修复全部"}
              </button>
            )}
          </div>

          {issues.length > 0 ? (
            <div className="ccfg-issues">
              {issues.map((issue) => {
                const lineRange =
                  issue.line && issue.end_line && issue.end_line > issue.line
                    ? `第 ${issue.line}–${issue.end_line} 行`
                    : issue.line
                      ? `第 ${issue.line} 行`
                      : null;
                const busyTrue = repairingKey === `${issue.key_path}:true`;
                const busyFalse = repairingKey === `${issue.key_path}:false`;
                const anyBusy = Boolean(repairingKey) || retestBusy;
                return (
                  <div
                    key={issue.key_path}
                    className="ccfg-issue"
                    data-testid={`ccfg-issue-${issue.key_path}`}
                  >
                    <div className="ccfg-issue-h">
                      <Icon name="alert" size={13} className="ccfg-warn-ic" />
                      <span>
                        开关 <code>{issue.key_path}</code> 被写成了{" "}
                        <b>{issue.actual_type_label}</b>
                        {lineRange ? <>（{lineRange}）</> : null}
                      </span>
                    </div>
                    <div className="small muted">{issue.reason}</div>
                    <ContextCodeBlock
                      lines={issue.context_lines}
                      label={`${issue.key_path} 报错行原文与上下文`}
                    />
                    <div className="ccfg-acts">
                      <button
                        type="button"
                        className={
                          "btn small" + (issue.inferred_value !== false ? " primary" : "")
                        }
                        data-testid={`ccfg-set-true-${issue.key_path}`}
                        disabled={anyBusy}
                        onClick={() =>
                          void applyRepair(`${issue.key_path}:true`, [
                            { key_path: issue.key_path, value: true },
                          ])
                        }
                      >
                        {busyTrue
                          ? "备份并设为 true 中…"
                          : issue.inferred_value === true
                            ? "设为 true（开启 · 推荐）"
                            : "设为 true（开启）"}
                      </button>
                      <button
                        type="button"
                        className={
                          "btn small" + (issue.inferred_value === false ? " primary" : "")
                        }
                        data-testid={`ccfg-set-false-${issue.key_path}`}
                        disabled={anyBusy}
                        onClick={() =>
                          void applyRepair(`${issue.key_path}:false`, [
                            { key_path: issue.key_path, value: false },
                          ])
                        }
                      >
                        {busyFalse
                          ? "备份并设为 false 中…"
                          : issue.inferred_value === false
                            ? "设为 false（关闭 · 推荐）"
                            : "设为 false（关闭）"}
                      </button>
                    </div>
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="ccfg-issue" data-testid="ccfg-fallback-context">
              <div className="ccfg-issue-h">
                <Icon name="alert" size={13} className="ccfg-warn-ic" />
                <span>
                  {diag.error_key_path ? (
                    <>
                      定位到配置项 <code>{diag.error_key_path}</code>
                      {diag.error_line ? <>（第 {diag.error_line} 行）</> : null}
                    </>
                  ) : diag.error_line ? (
                    <>定位到 config.toml 第 {diag.error_line} 行</>
                  ) : (
                    <>已定位到 config.toml 相关配置段</>
                  )}
                </span>
              </div>
              <div className="small muted">{diag.summary}</div>
              <ContextCodeBlock
                lines={fallbackContext}
                label="config.toml 报错行原文与上下文"
              />
              {diag.raw_error && (
                <pre className="out ccfg-raw-err">{diag.raw_error}</pre>
              )}
              <div className="ccfg-acts">
                <button
                  type="button"
                  className="btn small primary"
                  disabled={loading || retestBusy}
                  onClick={handleOpenFile}
                >
                  打开 config.toml
                </button>
                <button
                  type="button"
                  className="btn small"
                  disabled={loading || retestBusy}
                  onClick={async () => {
                    const next = await loadDiagnosis(null);
                    if (next && (next.status === "ok" || next.status === "missing")) {
                      await runConnectivityCheck();
                    }
                  }}
                >
                  <Icon name="refresh" size={12} />
                  改完后重新检查并测连通
                </button>
              </div>
            </div>
          )}

          <div className="ccfg-foot">
            <button
              type="button"
              className="link small"
              onClick={handleOpenFile}
            >
              直接打开 config.toml
            </button>
            <button
              type="button"
              className="link small"
              onClick={handleOpenDir}
            >
              <Icon name="folder" size={12} />
              打开配置目录
            </button>
          </div>
        </>
      )}

      {repairErr && (
        <div className="ccfg-err small bad" role="alert">
          {repairErr}
        </div>
      )}

      {repairedNotes.length > 0 && (
        <div className="ccfg-notes" data-testid="ccfg-repaired-notes">
          {repairedNotes.map((note, idx) => (
            <div key={idx} className="small ok">
              <Icon name="checkCircle" size={12} /> {note}
            </div>
          ))}
        </div>
      )}

      {retestBusy && (
        <div className="ccfg-retest small muted" data-testid="ccfg-retest-busy">
          <span className="spin" />
          正在自动重跑 AI 连通测试…
        </div>
      )}

      {!retestBusy && retestStatus && (
        <div
          className={"ccfg-retest " + (retestStatus.ok ? "ok-box" : "warn-box")}
          data-testid="ccfg-retest-result"
          role="status"
        >
          <div className="ccfg-retest-h">
            <Icon name={retestStatus.ok ? "checkCircle" : "alert"} size={13} />
            <b>{retestStatus.summary}</b>
            {retestStatus.elapsedMs != null && (
              <span className="pill">{(retestStatus.elapsedMs / 1000).toFixed(2)}s</span>
            )}
          </div>
          {retestStatus.detail && (
            <div className="small muted">{retestStatus.detail}</div>
          )}
          {!retestStatus.ok && (
            <div className="ccfg-acts">
              <button
                type="button"
                className="btn small"
                onClick={() => void runConnectivityCheck()}
              >
                <Icon name="refresh" size={12} />
                重跑 AI 连通测试
              </button>
            </div>
          )}
        </div>
      )}
    </div>
  );
}
