import { useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, errText, type FeishuDiagnosticsReport } from "../api";
import { toastError } from "../store";
import { friendlyCheck, friendlyDoc, humanizeFeishuText, isMissingEndpoint } from "../feishuText";
import { copyFeishuText } from "../feishuFlow";
import { Icon } from "./Icon";
import { RawReason } from "./RawReason";

/** 飞书体检：接通后静默检查一次，失败不自动重复；`enabled` 为假（普通成员）时完全不请求。 */
export function useFeishuDiag({ scope, spaceId, connected, enabled }: {
  scope: "personal" | "team";
  spaceId?: string | null;
  connected: boolean;
  enabled: boolean;
}) {
  const [diag, setDiag] = useState<FeishuDiagnosticsReport | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const auto = useRef(false);

  const run = async () => {
    setBusy(true);
    setError(null);
    try {
      const rep = scope === "personal"
        ? await api.feishuBotDiagnostics()
        : await api.hub<FeishuDiagnosticsReport>("POST", "/api/feishu/bot/diagnostics", {}, spaceId);
      if (!Array.isArray(rep?.checks)) throw new Error("没有拿到检查结果，请稍后重试");
      setDiag(rep);
    } catch (e) {
      const msg = errText(e);
      setError(isMissingEndpoint(msg) ? "团队中心版本较旧，升级后才能体检" : humanizeFeishuText(msg));
    } finally {
      setBusy(false);
    }
  };
  useEffect(() => {
    if (!enabled || !connected || auto.current) return;
    auto.current = true;
    void run();
  }, [enabled, connected]);
  return { diag, busy, error, run };
}

export type FeishuDiagState = ReturnType<typeof useFeishuDiag>;

/** 体检结果。`problemsOnly` 用于稳态页：没有问题时什么都不显示，有问题也只展开第一张修复卡。 */
export function FeishuDiagPanel({ state, scope, botName, scopesJson, problemsOnly = false }: {
  state: FeishuDiagState;
  scope: "personal" | "team";
  botName?: string | null;
  scopesJson?: unknown;
  problemsOnly?: boolean;
}) {
  const { diag, busy, error, run } = state;
  if (!diag) return problemsOnly || !error ? null : <div className="banner warn small" role="alert"><Icon name="alert" size={14} /><span className="banner-t">{error}</span></div>;

  const checks = diag.checks.map((c) => friendlyCheck(c, scope));
  const fixes = [
    // 连接异常由总览卡头部说明；收发测试是操作不是故障
    ...checks
      .filter((c) => (c.status === "error" || c.status === "warn") && !["verify_roundtrip", "doc_permissions"].includes(c.id))
      .filter((c) => !problemsOnly || c.status === "error")
      .map((c) => ({ key: c.id, title: c.summary, steps: c.steps, label: c.fixLabel, url: c.fixUrl, permission: c.needsPermission, raw: c.raw })),
    ...diag.docs.filter((d) => d.status !== "ok").map((d, i) => {
      const f = friendlyDoc(d, botName ?? diag.bot_name);
      return {
        key: `doc-${i}`, title: `《${d.title}》${f.summary}`, steps: f.steps, label: f.fixLabel,
        url: d.status === "missing_app_scope" ? d.fix_url ?? null : d.url, permission: d.status === "missing_app_scope", raw: f.raw,
      };
    }),
  ];
  const shown = problemsOnly ? fixes.slice(0, 1) : fixes;
  if (problemsOnly && shown.length === 0) return null;

  return (
    <div className="fp-diag-panel" data-testid={problemsOnly ? "feishu-repair" : "feishu-diag"}>
      {!problemsOnly && (
        <div className="fp-diag-list">
          {checks.filter((c) => c.id !== "verify_roundtrip").map((c) => (
            <div key={c.id} className="fp-diag-item">
              <span className={"dot " + (c.status === "ok" ? "dot-ok" : c.status === "error" ? "dot-bad" : c.status === "warn" ? "dot-w" : "dot-n")} />
              <b>{c.title}</b>
              <span className="small">{c.summary}</span>
            </div>
          ))}
        </div>
      )}
      {shown.map((f) => (
        <div key={f.key} className="fp-fix-card">
          <div className="fp-doc-top"><Icon name="alert" size={13} /><b>{f.title}</b></div>
          {f.steps.length > 0 && <ol className="fp-fix-steps small">{f.steps.map((s, i) => <li key={i}>{s}</li>)}</ol>}
          <div className="fp-fix-acts">
            {f.url && f.label && (
              <button type="button" className="btn small primary" onClick={() => openUrl(f.url!).catch((e) => toastError(e, "打开失败"))}>
                <Icon name="external" size={12} />{f.label}
              </button>
            )}
            {f.permission && Boolean(scopesJson) && (
              <button type="button" className="btn small" onClick={() => copyFeishuText(JSON.stringify(scopesJson, null, 2), "权限清单")}>
                <Icon name="copy" size={12} />复制权限清单
              </button>
            )}
            <button type="button" className="btn small" disabled={busy} onClick={run}>{busy ? "检查中…" : "处理好了，重新检查"}</button>
          </div>
          <RawReason lines={f.raw} />
        </div>
      ))}
      {problemsOnly && fixes.length > 1 && <span className="small muted">还有 {fixes.length - 1} 处问题，处理完这一处会接着显示</span>}
    </div>
  );
}
