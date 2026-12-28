import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  type BotStatusSnapshot,
  type FeishuBrand,
  type FeishuDiagnosticsReport,
  type FeishuVerifyPingView,
} from "../api";
import { toast, toastError } from "../store";
import {
  FEISHU_BAD_SECRET_TEXT,
  FEISHU_CONNECTING_TEXT,
  FEISHU_NOT_VISIBLE_TEXT,
  FEISHU_SLOW_TEXT,
  friendlyCheck,
  friendlyDoc,
  humanizeFeishuText,
  isBotConnecting,
  useSlowConnect,
} from "../feishuText";
import { isFeishuAvailabilityError } from "./FeishuBindGuide";
import { Icon } from "./Icon";
import { RawReason } from "./RawReason";

function clockOf(ms?: number | null): string | null {
  if (!ms || ms <= 0) return null;
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export interface FeishuPipelineProps {
  scope: "personal" | "team";
  spaceId?: string | null;
  brand?: FeishuBrand;
  bound: boolean;
  canVerify: boolean;
  verifyBlockReason?: string;
  status?: BotStatusSnapshot | null;
  scopesImportJson?: unknown;
  /** 只显示收发测试（团队普通成员）：不跑体检，也不出现管理员修复入口。 */
  verifyOnly?: boolean;
  onReconnect?: () => void;
  onCopy?: (text: string, label: string) => void;
}

type StepStatus = "done" | "active" | "warn" | "error" | "pending";

/**
 * 飞书接入进度（个人版与团队管理员共用）：
 * 创建机器人 → 接通飞书 → 自动检查 → 修复 → 收发测试。
 * 首次接通后静默检查一次；切换团队或更换机器人时由调用方通过 key 重新挂载。
 */
export function FeishuPipeline({
  scope,
  spaceId,
  bound,
  canVerify,
  verifyBlockReason,
  status,
  scopesImportJson,
  verifyOnly = false,
  onReconnect,
  onCopy,
}: FeishuPipelineProps) {
  const [diag, setDiag] = useState<FeishuDiagnosticsReport | null>(null);
  const [diagBusy, setDiagBusy] = useState(false);
  const [diagErr, setDiagErr] = useState<string | null>(null);
  const [verify, setVerify] = useState<FeishuVerifyPingView | null>(null);
  const [verifyBusy, setVerifyBusy] = useState(false);
  const [verifyErr, setVerifyErr] = useState<string | null>(null);
  const [showAllSteps, setShowAllSteps] = useState(false);
  const [showPassedChecks, setShowPassedChecks] = useState(false);
  const [showPassedDocs, setShowPassedDocs] = useState(false);
  const pollRef = useRef<number | null>(null);
  const autoChecked = useRef(false);
  const slow = useSlowConnect(status?.state);

  const stopVerifyPoll = () => {
    if (pollRef.current !== null) {
      window.clearInterval(pollRef.current);
      pollRef.current = null;
    }
  };

  const fetchVerifyStatus = async (pingId?: string | null) => {
    try {
      const view =
        scope === "personal"
          ? await api.feishuBotVerifyStatus?.(pingId ?? null)
          : await api.hub<FeishuVerifyPingView>(
              "GET",
              `/api/feishu/bot/verify/status${pingId ? `?ping_id=${encodeURIComponent(pingId)}` : ""}`,
              undefined,
              spaceId,
            );
      if (!view) return;
      setVerify(view);
      if (view.status === "confirmed") {
        stopVerifyPoll();
      } else if (view.status === "expired") {
        stopVerifyPoll();
      }
    } catch {
      /* 旧版 Hub 或未就绪时静默忽略初始查询 */
    }
  };

  useEffect(() => {
    if (!bound) {
      setDiag(null);
      setVerify(null);
      stopVerifyPoll();
      return;
    }
    void fetchVerifyStatus(null);

    const unPersonal =
      scope === "personal"
        ? listen<FeishuVerifyPingView>("dp-feishu-verify-confirmed", (ev) => {
            setVerify(ev.payload);
            stopVerifyPoll();
            toast("飞书收发正常", "已收到你在飞书里的确认", "success");
          })
        : Promise.resolve(() => {});

    const unHub =
      scope === "team"
        ? onHubEvent((ev) => {
            if (spaceId && ev.space_id !== spaceId) return;
            if (ev.kind === "event" && ev.event?.kind === "feishu_verify_confirmed") {
              void fetchVerifyStatus(verify?.ping_id ?? null);
              toast("飞书收发正常", "已收到你在飞书里的确认", "success");
            }
          })
        : Promise.resolve(() => {});

    return () => {
      stopVerifyPoll();
      unPersonal.then((f) => f());
      unHub.then((f) => f());
    };
  }, [bound, scope, spaceId]);

  const runDiagnostics = async (silent = false) => {
    if (!bound || diagBusy) return;
    setDiagBusy(true);
    setDiagErr(null);
    try {
      const rep =
        scope === "personal"
          ? await api.feishuBotDiagnostics()
          : await api.hub<FeishuDiagnosticsReport>("POST", "/api/feishu/bot/diagnostics", {}, spaceId);
      if (!Array.isArray(rep?.checks)) throw new Error("没有拿到检查结果，请稍后重试");
      setDiag(rep);
      if (silent) return;
      const errCount = rep.checks.filter((c) => c.status === "error").length;
      if (errCount === 0) {
        toast("飞书检查完成", rep.overall_ok ? "全部正常" : "没有发现影响使用的问题", "success");
      } else {
        toast("飞书检查发现问题", `有 ${errCount} 项需要处理，请按下方提示操作`, "warn");
      }
    } catch (e) {
      const msg = errText(e);
      if (scope === "team" && (msg.includes("404") || msg.includes("Not Found"))) {
        setDiagErr("团队中心版本较旧，暂不支持自动检查，请升级并重启团队中心后使用。");
      } else {
        setDiagErr(humanizeFeishuText(msg));
      }
    } finally {
      setDiagBusy(false);
    }
  };

  // 首次接通后静默检查一次，结果直接反映在进度条上；失败不重复触发
  const connected = status?.state === "connected";
  useEffect(() => {
    if (verifyOnly || !bound || !connected || autoChecked.current || diag || diagBusy) return;
    autoChecked.current = true;
    void runDiagnostics(true);
  }, [verifyOnly, bound, connected, diag, diagBusy]);

  const sendVerifyPing = async () => {
    if (!bound || !canVerify || verifyBusy) return;
    setVerifyBusy(true);
    setVerifyErr(null);
    stopVerifyPoll();
    try {
      const res =
        scope === "personal"
          ? await api.feishuBotVerifySend()
          : await api.hub<FeishuVerifyPingView>("POST", "/api/feishu/bot/verify/send", {}, spaceId);
      setVerify(res);
      toast("测试卡片已发送到飞书", "请打开飞书私聊，点卡片上的「确认收到」", "info");
      if (res.status === "sent") {
        pollRef.current = window.setInterval(() => {
          void fetchVerifyStatus(res.ping_id ?? null);
        }, 2000);
      }
    } catch (e) {
      const msg = errText(e);
      if (scope === "team" && (msg.includes("404") || msg.includes("Not Found"))) {
        setVerifyErr("团队中心版本较旧，请升级并重启团队中心后再发送测试卡片。");
      } else {
        setVerifyErr(
          isFeishuAvailabilityError(msg)
            ? verifyOnly
              ? "机器人还没对你开放，请提醒管理员在飞书后台开放可用范围并点「发布」。"
              : `${FEISHU_NOT_VISIBLE_TEXT}，请先开放可用范围并点「发布」。`
            : humanizeFeishuText(msg),
        );
      }
    } finally {
      setVerifyBusy(false);
    }
  };

  const openTarget = (url: string, label: string) => {
    openUrl(url).catch((e) => toastError(e, `打开${label}失败`));
  };

  const copyJson = () => {
    if (!scopesImportJson) return;
    const text = JSON.stringify(scopesImportJson, null, 2);
    if (onCopy) {
      onCopy(text, "权限清单");
    } else {
      navigator.clipboard?.writeText(text).then(
        () => toast("已复制", "权限清单", "success"),
        () => toast("复制失败", "请手动复制", "warn"),
      );
    }
  };

  // 每一步的实时状态
  const wsState = status?.state ?? "disconnected";
  const step1Status: StepStatus = bound ? "done" : "active";
  const step2Status: StepStatus = !bound
    ? "pending"
    : wsState === "connected"
      ? "done"
      : wsState === "connecting" || wsState === "reconnecting"
        ? "active"
        : wsState === "failed" || wsState === "not_ready" || wsState === "unauthorized"
          ? "error"
          : "warn";

  const checks = diag ? diag.checks.map((c) => friendlyCheck(c, scope)) : [];
  const diagErrors = checks.filter((c) => c.status === "error");
  const diagWarns = checks.filter((c) => c.status === "warn" && c.id !== "verify_roundtrip");
  const docIssues = diag ? diag.docs.filter((d) => d.status !== "ok") : [];
  const step3Status: StepStatus = !bound
    ? "pending"
    : diagBusy
      ? "active"
      : diag
        ? diagErrors.length > 0
          ? "error"
          : diagWarns.length > 0
            ? "warn"
            : "done"
        : "pending";
  const step4Status: StepStatus = !diag
    ? "pending"
    : diagErrors.length > 0 || docIssues.length > 0
      ? "error"
      : diagWarns.length > 0
        ? "warn"
        : "done";

  // last_verified_at 是全团队最近一次通过时间；成员只认自己发出并点过确认的那张卡片
  const verifiedAt = verify?.confirmed_at ?? (verifyOnly ? null : verify?.last_verified_at) ?? null;
  const confirmed = Boolean(verifiedAt) || (verify?.status === "confirmed" && (!verifyOnly || Boolean(verify.ping_id)));
  const step5Status: StepStatus = !bound
    ? "pending"
    : confirmed
      ? "done"
      : verify?.status === "sent"
        ? "active"
        : verifyErr
          ? "error"
          : "pending";

  const steps: { num: number; title: string; status: StepStatus; note: string }[] = [
    {
      num: 1,
      title: "创建机器人",
      status: step1Status,
      note: bound ? "已创建" : "等待扫码",
    },
    {
      num: 2,
      title: "接通飞书",
      status: step2Status,
      note:
        wsState === "connected"
          ? `已连通${status?.connected_at ? ` · ${clockOf(status.connected_at)}` : ""}`
          : isBotConnecting(wsState)
            ? slow
              ? FEISHU_SLOW_TEXT
              : FEISHU_CONNECTING_TEXT
            : wsState === "not_ready"
              ? "还差一步：去点「发布」"
              : wsState === "unauthorized"
                ? FEISHU_BAD_SECRET_TEXT
                : wsState === "failed"
                  ? "连接失败"
                  : "未启动",
    },
    {
      num: 3,
      title: "自动检查",
      status: step3Status,
      note: diagBusy
        ? "正在检查…"
        : diag
          ? diagErrors.length > 0
            ? `${diagErrors.length} 项待处理`
            : diagWarns.length > 0
              ? `${diagWarns.length} 项提醒`
              : "检查通过"
          : connected
            ? "点右上角重新检查"
            : "接通后自动检查",
    },
    {
      num: 4,
      title: "处理问题",
      status: step4Status,
      note: !diag
        ? "检查后按需提示"
        : diagErrors.length > 0 || docIssues.length > 0
          ? "按下方提示处理"
          : "无需处理",
    },
    {
      num: 5,
      title: "收发测试",
      status: step5Status,
      note:
        confirmed
          ? `收发正常${clockOf(verifiedAt) ? ` (${clockOf(verifiedAt)})` : ""}`
          : verify?.status === "sent"
            ? "等你在飞书点确认…"
            : "发一张测试卡片",
    },
  ];

  const fixItems = checks.filter(
    (c) => (c.status === "error" || c.status === "warn") && c.id !== "verify_roundtrip" && c.id !== "doc_permissions",
  );
  const doneStepsCount = steps.filter((s) => s.status === "done").length;
  const pendingSteps = steps.filter((s) => s.status !== "done");
  const allStepsDone = pendingSteps.length === 0;
  const visibleSteps = showAllSteps || doneStepsCount === 0 ? steps : pendingSteps;

  const passedChecks = checks.filter((c) => c.status === "ok");
  const pendingChecks = checks.filter((c) => c.status !== "ok");
  const visibleChecks = showPassedChecks || passedChecks.length === 0 ? checks : pendingChecks;

  const passedDocs = diag ? diag.docs.filter((d) => d.status === "ok") : [];
  const pendingDocs = diag ? diag.docs.filter((d) => d.status !== "ok") : [];
  const visibleDocs = diag ? (showPassedDocs || passedDocs.length === 0 ? diag.docs : pendingDocs) : [];

  const botName = diag?.bot_name ?? status?.bot_name;

  const verifyBox = (
    <div className="fp-verify-box" data-testid="fp-verify-box">
      <div className="fp-verify-top">
        <div>
          <b>收发测试</b>
          <div className="small muted">
            给你的飞书发一张测试卡片，在飞书点「确认收到」后这里会变绿。
          </div>
        </div>
        <button
          type="button"
          className="btn small primary"
          data-testid="fp-verify-send-btn"
          disabled={!bound || !canVerify || verifyBusy}
          onClick={sendVerifyPing}
        >
          {verifyBusy ? (
            <><span className="spin" />发送中…</>
          ) : (
            <><Icon name="relay" size={12} />发一张测试卡片</>
          )}
        </button>
      </div>

      {!canVerify && bound && verifyBlockReason && (
        <div className="small muted">{verifyBlockReason}</div>
      )}

      {verifyErr && (
        <div className="banner warn small" role="alert">
          <Icon name="alert" size={14} />
          <span className="banner-t">{verifyErr}</span>
        </div>
      )}

      <div className="fp-lamps">
        <span
          className={
            "pill " +
            (verify?.status === "sent" || confirmed
              ? "team-st-ok"
              : "")
          }
        >
          ① 测试卡片：
          {verify?.status === "sent" || confirmed ? "已发出" : "待发送"}
        </span>
        <span
          className={
            "pill " +
            (confirmed
              ? "team-st-ok"
              : verify?.status === "sent"
                ? "team-st-warn"
                : "")
          }
        >
          ② 飞书确认：
          {confirmed
            ? `飞书收发正常（${clockOf(verifiedAt) || "刚刚"}）`
            : verify?.status === "sent"
              ? "等待你在飞书点击「确认收到」…"
              : verify?.status === "expired"
                ? "已过期，请重新发送"
                : "待确认"}
        </span>
      </div>
    </div>
  );

  if (verifyOnly) return verifyBox;

  return (
    <div className="fp-wrap" data-testid="feishu-pipeline">
      <div className="fp-head">
        <div className="fp-head-l">
          <Icon name="shield" size={14} />
          <b>飞书接入进度</b>
          <span className={"pill" + (allStepsDone ? " team-st-ok" : "")}>
            {doneStepsCount} / {steps.length} 步完成
          </span>
          {doneStepsCount > 0 && (
            <button
              type="button"
              className="link small fp-toggle"
              data-testid="fp-toggle-steps"
              aria-expanded={showAllSteps}
              onClick={() => setShowAllSteps((v) => !v)}
            >
              {showAllSteps
                ? "收起已完成"
                : allStepsDone
                  ? `查看全部 ${steps.length} 步`
                  : `展开已完成（${doneStepsCount} 步）`}
            </button>
          )}
        </div>
        <div className="fp-head-r">
          {bound && onReconnect && wsState !== "connected" && (
            <button type="button" className="btn small" onClick={onReconnect}>
              <Icon name="refresh" size={12} />重连
            </button>
          )}
          <button
            type="button"
            className="btn small primary"
            data-testid="fp-run-diag-btn"
            disabled={!bound || diagBusy}
            onClick={() => runDiagnostics()}
          >
            {diagBusy ? <><span className="spin" />检查中…</> : <><Icon name="shield" size={12} />重新检查</>}
          </button>
        </div>
      </div>

      {visibleSteps.length > 0 && (
        <ol
          className={"fp-steps" + (visibleSteps.length < steps.length ? " fp-steps-compact" : "")}
          aria-label="飞书接入进度"
        >
          {visibleSteps.map((s) => (
            <li key={s.num} className={"fp-step st-" + s.status}>
              <span className="fp-step-badge">
                {s.status === "done" ? (
                  <Icon name="check" size={11} />
                ) : s.status === "error" ? (
                  <Icon name="alert" size={11} />
                ) : s.status === "active" ? (
                  <span className="spin" />
                ) : (
                  s.num
                )}
              </span>
              <div className="fp-step-info">
                <b>{s.title}</b>
                <small>{s.note}</small>
              </div>
            </li>
          ))}
        </ol>
      )}

      {/* 检查结果与处理办法 */}
      {diagErr && (
        <div className="banner warn small" role="alert">
          <Icon name="alert" size={14} />
          <span className="banner-t">{diagErr}</span>
        </div>
      )}

      {diag && (
        <div className="fp-diag-panel" data-testid="fp-diag-panel">
          <div className="fp-diag-h">
            <b>检查结果</b>
            <span className="small muted">检查于 {clockOf(diag.checked_at)}</span>
            {diag.chats.length > 0 && (
              <span className="pill team-st-ok">已入群 {diag.chats.length} 个</span>
            )}
            {passedChecks.length > 0 && pendingChecks.length === 0 && (
              <span className="pill team-st-ok">全部 {passedChecks.length} 项已通过</span>
            )}
            {passedChecks.length > 0 && (
              <button
                type="button"
                className="link small fp-toggle"
                data-testid="fp-toggle-passed-checks"
                aria-expanded={showPassedChecks}
                onClick={() => setShowPassedChecks((v) => !v)}
              >
                {showPassedChecks ? "收起已通过" : `展开已通过（${passedChecks.length} 项）`}
              </button>
            )}
          </div>
          {visibleChecks.length > 0 && (
            <div className="fp-diag-list">
              {visibleChecks.map((c) => (
                <div key={c.id} className={"fp-diag-item st-" + c.status}>
                  <span
                    className={
                      "dot " +
                      (c.status === "ok"
                        ? "dot-ok"
                        : c.status === "error"
                          ? "dot-bad"
                          : c.status === "warn"
                            ? "dot-w"
                            : "dot-n")
                    }
                  />
                  <b>{c.title}</b>
                  <span className="small">{c.summary}</span>
                </div>
              ))}
            </div>
          )}

          {/* 已关联的表格 / 文档逐篇结果 */}
          {diag.docs.length > 0 && (
            <div className="fp-doc-list" data-testid="fp-doc-diag-list">
              <div className="fp-diag-h">
                <span className="small muted"><b>已关联的表格和文档</b></span>
                {passedDocs.length > 0 && pendingDocs.length === 0 && (
                  <span className="pill team-st-ok">全部 {passedDocs.length} 篇正常</span>
                )}
                {passedDocs.length > 0 && (
                  <button
                    type="button"
                    className="link small fp-toggle"
                    data-testid="fp-toggle-passed-docs"
                    aria-expanded={showPassedDocs}
                    onClick={() => setShowPassedDocs((v) => !v)}
                  >
                    {showPassedDocs ? "收起已通过" : `展开已通过（${passedDocs.length} 篇）`}
                  </button>
                )}
              </div>
              {visibleDocs.map((d, idx) => {
                const f = friendlyDoc(d, botName);
                return (
                  <div key={`${d.url}-${idx}`} className={"fp-doc-item st-" + d.status}>
                    <div className="fp-doc-top">
                      <span className={"dot " + (d.status === "ok" ? "dot-ok" : "dot-bad")} />
                      <b>{d.title}</b>
                      <span className={"pill " + (d.status === "ok" ? "team-st-ok" : "ec-pill-bad")}>{f.label}</span>
                    </div>
                    <div className="small muted">{f.summary}</div>
                    {d.status !== "ok" && (
                      <div className="fp-fix-card">
                        <ol className="fp-fix-steps small">
                          {f.steps.map((st, si) => (
                            <li key={si}>{st}</li>
                          ))}
                        </ol>
                        <div className="fp-fix-acts">
                          {d.fix_url && (
                            <button
                              type="button"
                              className="btn small primary"
                              onClick={() => openTarget(d.status === "error" ? d.url : d.fix_url!, d.title)}
                            >
                              <Icon name="external" size={12} />{f.fixLabel}
                            </button>
                          )}
                          {d.status === "missing_app_scope" && Boolean(scopesImportJson) && (
                            <button type="button" className="btn small" onClick={copyJson}>
                              <Icon name="copy" size={12} />复制权限清单
                            </button>
                          )}
                          <button type="button" className="btn small" onClick={() => runDiagnostics()}>
                            处理好了，重新检查
                          </button>
                        </div>
                        <RawReason lines={f.raw} />
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          )}

          {fixItems.length > 0 && (
            <div className="fp-fix-stack" data-testid="fp-fix-stack">
              <div className="small"><b>需要处理</b></div>
              {fixItems.map((f) => (
                <div key={f.id} className="fp-fix-card">
                  <div className="fp-doc-top">
                    <Icon name="alert" size={13} />
                    <b>{f.summary}</b>
                  </div>
                  {f.steps.length > 0 && (
                    <ol className="fp-fix-steps small">
                      {f.steps.map((st, si) => (
                        <li key={si}>{st}</li>
                      ))}
                    </ol>
                  )}
                  <div className="fp-fix-acts">
                    {f.fixUrl && f.fixLabel && (
                      <button type="button" className="btn small primary" onClick={() => openTarget(f.fixUrl!, "飞书后台")}>
                        <Icon name="external" size={12} />{f.fixLabel}
                      </button>
                    )}
                    {f.needsPermission && Boolean(scopesImportJson) && (
                      <button type="button" className="btn small" onClick={copyJson}>
                        <Icon name="copy" size={12} />复制权限清单
                      </button>
                    )}
                    <button type="button" className="btn small" onClick={() => runDiagnostics()}>
                      处理好了，重新检查
                    </button>
                  </div>
                  <RawReason lines={f.raw} />
                </div>
              ))}
            </div>
          )}
        </div>
      )}

      {verifyBox}
    </div>
  );
}
