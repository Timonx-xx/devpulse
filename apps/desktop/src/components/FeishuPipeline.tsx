import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  type BotConnectionStage,
  type BotStatusSnapshot,
  type FeishuBrand,
  type FeishuDiagnosticsReport,
  type FeishuVerifyPingView,
} from "../api";
import { toast, toastError } from "../store";
import { Icon } from "./Icon";

const STAGE_ORDER: BotConnectionStage[] = ["fetch_token", "dial_ws", "wait_first_frame"];
const STAGE_LABEL: Record<BotConnectionStage, string> = {
  fetch_token: "取令牌",
  dial_ws: "建长连接",
  wait_first_frame: "等首帧",
};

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
  onReconnect?: () => void;
  onCopy?: (text: string, label: string) => void;
}

type StepStatus = "done" | "active" | "warn" | "error" | "pending";

/**
 * 飞书绑定 5 步可见流水线（个人版与团队版共用）：
 * 1. 创建/连接应用
 * 2. 建立实时通道（取令牌 → 建长连接 → 等首帧）
 * 3. 自动体检（凭据 / 版本发布 / 可用范围与入群 / 表格与文档协作者权限）
 * 4. 精准直达修复（仅亮异常项修复卡 + 开放平台/文档原文直达链接）
 * 5. 验证消息双向回执（发出测试卡片 → 飞书点击确认 → 桌面端实时亮绿）
 */
export function FeishuPipeline({
  scope,
  spaceId,
  bound,
  canVerify,
  verifyBlockReason,
  status,
  scopesImportJson,
  onReconnect,
  onCopy,
}: FeishuPipelineProps) {
  const [diag, setDiag] = useState<FeishuDiagnosticsReport | null>(null);
  const [diagBusy, setDiagBusy] = useState(false);
  const [diagErr, setDiagErr] = useState<string | null>(null);
  const [verify, setVerify] = useState<FeishuVerifyPingView | null>(null);
  const [verifyBusy, setVerifyBusy] = useState(false);
  const [verifyErr, setVerifyErr] = useState<string | null>(null);
  const pollRef = useRef<number | null>(null);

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
            toast("飞书双向验证已通过", "已收到你在飞书点击卡片的确认回执", "success");
          })
        : Promise.resolve(() => {});

    const unHub =
      scope === "team"
        ? onHubEvent((ev) => {
            if (spaceId && ev.space_id !== spaceId) return;
            if (ev.kind === "event" && ev.event?.kind === "feishu_verify_confirmed") {
              void fetchVerifyStatus(verify?.ping_id ?? null);
              toast("飞书双向验证已通过", "已收到你在飞书点击卡片的确认回执", "success");
            }
          })
        : Promise.resolve(() => {});

    return () => {
      stopVerifyPoll();
      unPersonal.then((f) => f());
      unHub.then((f) => f());
    };
  }, [bound, scope, spaceId]);

  const runDiagnostics = async () => {
    if (!bound || diagBusy) return;
    setDiagBusy(true);
    setDiagErr(null);
    try {
      const rep =
        scope === "personal"
          ? await api.feishuBotDiagnostics()
          : await api.hub<FeishuDiagnosticsReport>("POST", "/api/feishu/bot/diagnostics", {}, spaceId);
      setDiag(rep);
      const errCount = rep.checks.filter((c) => c.status === "error").length;
      if (errCount === 0) {
        toast("飞书自动体检完成", rep.overall_ok ? "核心配置全部通过" : "未发现阻塞异常，可按建议继续完善", "success");
      } else {
        toast("自动体检发现异常项", `共检出 ${errCount} 项需修复，请按下方直达指引处理`, "warn");
      }
    } catch (e) {
      const msg = errText(e);
      if (scope === "team" && (msg.includes("404") || msg.includes("Not Found"))) {
        setDiagErr("当前团队中心（Hub）版本较旧，尚未支持自动体检接口，请同步升级并重启 Hub 后使用。");
      } else {
        setDiagErr(msg);
      }
    } finally {
      setDiagBusy(false);
    }
  };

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
      toast("验证卡片已发送到飞书", "请打开飞书私聊点击卡片上的「确认收到（完成验证）」", "info");
      if (res.status === "sent") {
        pollRef.current = window.setInterval(() => {
          void fetchVerifyStatus(res.ping_id ?? null);
        }, 2000);
      }
    } catch (e) {
      const msg = errText(e);
      if (scope === "team" && (msg.includes("404") || msg.includes("Not Found"))) {
        setVerifyErr("当前团队中心（Hub）版本较旧，请同步升级并重启 Hub 后即可使用双向验证消息。");
      } else {
        setVerifyErr(msg);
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
      onCopy(text, "权限导入 JSON");
    } else {
      navigator.clipboard?.writeText(text).then(
        () => toast("已复制", "权限导入 JSON", "success"),
        () => toast("复制失败", "请手动复制", "warn"),
      );
    }
  };

  // 计算 5 步流水线每步实时状态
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

  const diagErrors = diag ? diag.checks.filter((c) => c.status === "error") : [];
  const diagWarns = diag ? diag.checks.filter((c) => c.status === "warn" && c.id !== "verify_roundtrip") : [];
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

  const verifiedAt = verify?.confirmed_at ?? verify?.last_verified_at ?? null;
  const step5Status: StepStatus = !bound
    ? "pending"
    : verify?.status === "confirmed" || verifiedAt
      ? "done"
      : verify?.status === "sent"
        ? "active"
        : verifyErr
          ? "error"
          : "pending";

  const steps: { num: number; title: string; status: StepStatus; note: string }[] = [
    {
      num: 1,
      title: "创建/连接应用",
      status: step1Status,
      note: bound ? "凭据已加密保存" : "等待扫码或填凭据",
    },
    {
      num: 2,
      title: "建立实时通道",
      status: step2Status,
      note:
        wsState === "connected"
          ? `已连通${status?.connected_at ? ` · ${clockOf(status.connected_at)}` : ""}`
          : wsState === "connecting" || wsState === "reconnecting"
            ? `连接中（${status?.stage ? STAGE_LABEL[status.stage] : "取令牌"}）`
            : wsState === "not_ready"
              ? "待发布版本/开长连接"
              : wsState === "failed" || wsState === "unauthorized"
                ? `失败${status?.last_error_code ? ` (${status.last_error_code})` : ""}`
                : "未启动",
    },
    {
      num: 3,
      title: "自动体检",
      status: step3Status,
      note: diagBusy
        ? "正在检测 API…"
        : diag
          ? diagErrors.length > 0
            ? `${diagErrors.length} 项异常`
            : diagWarns.length > 0
              ? `${diagWarns.length} 项提醒`
              : "体检通过"
          : "点下方一键体检",
    },
    {
      num: 4,
      title: "直达修复",
      status: step4Status,
      note: !diag
        ? "体检后按需提示"
        : diagErrors.length > 0 || docIssues.length > 0
          ? "按修复卡直达处理"
          : "无需额外修复",
    },
    {
      num: 5,
      title: "验证消息回执",
      status: step5Status,
      note:
        verify?.status === "confirmed" || verifiedAt
          ? `双向已通${clockOf(verifiedAt) ? ` (${clockOf(verifiedAt)})` : ""}`
          : verify?.status === "sent"
            ? "等待飞书端点击确认…"
            : "发测试卡验证闭环",
    },
  ];

  const fixItems = diag
    ? diag.checks.filter((c) => (c.status === "error" || c.status === "warn") && c.id !== "verify_roundtrip")
    : [];

  return (
    <div className="fp-wrap" data-testid="feishu-pipeline">
      <div className="fp-head">
        <div className="fp-head-l">
          <Icon name="shield" size={14} />
          <b>飞书接入 5 步流水线</b>
          <span className="pill">
            {steps.filter((s) => s.status === "done").length} / 5 步已通过
          </span>
        </div>
        <div className="fp-head-r">
          {bound && onReconnect && wsState !== "connected" && (
            <button type="button" className="btn small" onClick={onReconnect}>
              <Icon name="refresh" size={12} />重连通道
            </button>
          )}
          <button
            type="button"
            className="btn small primary"
            data-testid="fp-run-diag-btn"
            disabled={!bound || diagBusy}
            onClick={runDiagnostics}
          >
            {diagBusy ? <><span className="spin" />自动体检中…</> : <><Icon name="shield" size={12} />运行自动体检</>}
          </button>
        </div>
      </div>

      {/* 5 步状态进度条 */}
      <ol className="fp-steps" aria-label="飞书绑定 5 步进度">
        {steps.map((s) => (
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

      {/* 步骤 2：统一实时通道三阶段可视化（个人版与团队版共用） */}
      {bound && (wsState === "connecting" || wsState === "reconnecting") && (
        <div className="feishu-ws-stages" aria-label="飞书实时通道连接阶段">
          {STAGE_ORDER.map((stageKey, idx) => {
            const activeIdx = status?.stage ? STAGE_ORDER.indexOf(status.stage) : 0;
            const cls = idx < activeIdx ? "done" : idx === activeIdx ? "active" : "pending";
            return (
              <span key={stageKey} className={"feishu-ws-stage " + cls}>
                <b>{idx + 1}</b>
                {STAGE_LABEL[stageKey]}
              </span>
            );
          })}
        </div>
      )}

      {/* 步骤 3 & 4：自动体检明细与精准直达修复 */}
      {diagErr && (
        <div className="banner warn small" role="alert">
          <Icon name="alert" size={14} />
          <span className="banner-t">{diagErr}</span>
        </div>
      )}

      {diag && (
        <div className="fp-diag-panel" data-testid="fp-diag-panel">
          <div className="fp-diag-h">
            <b>步骤 3 · 自动体检结果</b>
            <span className="small muted">检测于 {clockOf(diag.checked_at)}</span>
            {diag.chats.length > 0 && (
              <span className="pill team-st-ok">已入群 {diag.chats.length} 个</span>
            )}
          </div>
          <div className="fp-diag-list">
            {diag.checks.map((c) => (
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
                {c.error_code && <span className="pill ec-pill-bad">错误码 {c.error_code}</span>}
              </div>
            ))}
          </div>

          {/* 表格 / 文档逐篇协作者权限明细 */}
          {diag.docs.length > 0 && (
            <div className="fp-doc-list" data-testid="fp-doc-diag-list">
              <div className="small muted"><b>已绑定多维表 / 云文档权限探针：</b></div>
              {diag.docs.map((d, idx) => (
                <div key={`${d.url}-${idx}`} className={"fp-doc-item st-" + d.status}>
                  <div className="fp-doc-top">
                    <span className={"dot " + (d.status === "ok" ? "dot-ok" : "dot-bad")} />
                    <b>{d.title}</b>
                    <span className={"pill " + (d.status === "ok" ? "team-st-ok" : "ec-pill-bad")}>
                      {d.status === "ok"
                        ? "权限正常"
                        : d.status === "missing_collaborator"
                          ? "缺少文档协作者"
                          : d.status === "missing_app_scope"
                            ? "缺少应用 API 权限"
                            : "读取异常"}
                    </span>
                    {d.error_code && <span className="pill">码 {d.error_code}</span>}
                  </div>
                  <div className="small muted">{d.summary}</div>
                  {d.status !== "ok" && (
                    <div className="fp-fix-card">
                      {d.fix_steps.length > 0 && (
                        <ol className="fp-fix-steps small">
                          {d.fix_steps.map((st, si) => (
                            <li key={si}>{st}</li>
                          ))}
                        </ol>
                      )}
                      <div className="fp-fix-acts">
                        {d.fix_url && (
                          <button
                            type="button"
                            className="btn small primary"
                            onClick={() =>
                              openTarget(
                                d.fix_url!,
                                d.status === "missing_app_scope" ? "开放平台权限管理" : d.title,
                              )
                            }
                          >
                            <Icon name="external" size={12} />
                            {d.status === "missing_app_scope" ? "直达开放平台补齐权限" : "打开该文档添加协作者"}
                          </button>
                        )}
                        {d.status === "missing_app_scope" && Boolean(scopesImportJson) && (
                          <button type="button" className="btn small" onClick={copyJson}>
                            <Icon name="copy" size={12} />复制权限 JSON
                          </button>
                        )}
                        <button type="button" className="btn small" onClick={runDiagnostics}>
                          修复后重新体检
                        </button>
                      </div>
                    </div>
                  )}
                </div>
              ))}
            </div>
          )}

          {/* 步骤 4：汇总精准直达修复卡（针对应用凭证 / 版本发布 / 可用范围等非文档项） */}
          {fixItems.filter((f) => f.id !== "doc_permissions").length > 0 && (
            <div className="fp-fix-stack" data-testid="fp-fix-stack">
              <div className="small"><b>步骤 4 · 精准直达修复指引</b></div>
              {fixItems
                .filter((f) => f.id !== "doc_permissions")
                .map((f) => (
                  <div key={f.id} className="fp-fix-card">
                    <div className="fp-doc-top">
                      <Icon name="alert" size={13} />
                      <b>{f.title}：{f.summary}</b>
                    </div>
                    {f.detail && <div className="small muted">{f.detail}</div>}
                    {f.fix_steps.length > 0 && (
                      <ol className="fp-fix-steps small">
                        {f.fix_steps.map((st, si) => (
                          <li key={si}>{st}</li>
                        ))}
                      </ol>
                    )}
                    <div className="fp-fix-acts">
                      {f.fix_url && f.fix_label && (
                        <button
                          type="button"
                          className="btn small primary"
                          onClick={() => openTarget(f.fix_url!, f.fix_label!)}
                        >
                          <Icon name="external" size={12} />{f.fix_label}
                        </button>
                      )}
                      {Boolean(scopesImportJson) && (
                        <button type="button" className="btn small" onClick={copyJson}>
                          <Icon name="copy" size={12} />复制权限 JSON
                        </button>
                      )}
                      <button type="button" className="btn small" onClick={runDiagnostics}>
                        修复后重新体检
                      </button>
                    </div>
                  </div>
                ))}
            </div>
          )}
        </div>
      )}

      {/* 步骤 5：一键双向验证卡片与双灯回执 */}
      <div className="fp-verify-box" data-testid="fp-verify-box">
        <div className="fp-verify-top">
          <div>
            <b>步骤 5 · 验证消息双向回执</b>
            <div className="small muted">
              向你的飞书发送一张测试卡片；在飞书点「确认收到」后，此处立即亮绿确认双向通道均正常。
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
              <><Icon name="relay" size={12} />发送验证消息测试</>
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
              (verify?.status === "sent" || verify?.status === "confirmed" || verifiedAt
                ? "team-st-ok"
                : "")
            }
          >
            ① 发出测试卡片：
            {verify?.status === "sent" || verify?.status === "confirmed" || verifiedAt ? "已发出" : "待发送"}
          </span>
          <span
            className={
              "pill " +
              (verify?.status === "confirmed" || verifiedAt
                ? "team-st-ok"
                : verify?.status === "sent"
                  ? "team-st-warn"
                  : "")
            }
          >
            ② 飞书点击回执：
            {verify?.status === "confirmed" || verifiedAt
              ? `飞书双向验证已通过（${clockOf(verifiedAt) || "刚验证"}）`
              : verify?.status === "sent"
                ? "等待你在飞书点击「确认收到」…"
                : verify?.status === "expired"
                  ? "已过期，请重新发送"
                  : "待确认"}
          </span>
        </div>
      </div>
    </div>
  );
}
