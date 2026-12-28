import { useState, type ReactNode } from "react";
import type { BotStatusSnapshot } from "../api";
import { BOT_STATE_META, FEISHU_SLOW_TEXT, botProblemText, botRawReasons, isBotConnecting, useSlowConnect } from "../feishuText";
import { copyFeishuText } from "../feishuFlow";
import { FeishuDiagPanel, type FeishuDiagState } from "./FeishuDiagPanel";
import { Icon } from "./Icon";
import { RawReason } from "./RawReason";

export interface HealthRow {
  key: string;
  tone: "ok" | "warn" | "bad" | "idle";
  label: string;
  value: ReactNode;
  action?: ReactNode;
}
export interface UsageTip { text: string; copy?: string; note?: string }

/** 绑定完成后的总览：机器人状态、几行健康信息和三句用法。只有出问题时才浮出一张修复卡。 */
export function FeishuSteadyCard({ scope, name, status, rows, tips, ping, diag, scopesJson, canRepair, onReconnect, children }: {
  scope: "personal" | "team";
  name: string;
  status?: BotStatusSnapshot | null;
  rows: HealthRow[];
  tips: UsageTip[];
  ping: { sent: boolean; confirmed: boolean; busy: boolean; error: string | null; send: (demo?: boolean) => Promise<boolean>; ready: boolean };
  diag?: FeishuDiagState;
  scopesJson?: unknown;
  /** 能处理机器人故障的人（本机用户或团队管理员）才看得到原因与重连。 */
  canRepair: boolean;
  onReconnect?: () => void;
  children?: ReactNode;
}) {
  const [checking, setChecking] = useState(false);
  const [sentKind, setSentKind] = useState<"test" | "demo" | null>(null);
  const slow = useSlowConnect(status?.state);
  const meta = BOT_STATE_META[status?.state ?? "disconnected"] ?? BOT_STATE_META.disconnected;
  const connecting = isBotConnecting(status?.state);
  const problem = botProblemText(status);
  const send = async (demo: boolean) => { if (await ping.send(demo)) setSentKind(demo ? "demo" : "test"); };

  return (
    <>
      <section className="fs-card" data-testid="feishu-steady">
        <header className="fs-head">
          <b>{name}</b>
          <span className="fs-state"><i className={"dot " + meta.dot} />{connecting && slow ? FEISHU_SLOW_TEXT : status?.state === "connected" ? "实时在线" : meta.text}</span>
          <span className="spacer" />
          {canRepair && onReconnect && status?.state !== "connected" && (
            <button type="button" className="btn small" disabled={connecting} onClick={onReconnect}><Icon name="refresh" size={13} />重连</button>
          )}
          <button type="button" className="btn small" disabled={!ping.ready || ping.busy} onClick={() => send(false)}>发测试卡</button>
          {diag && (
            <button
              type="button"
              className="btn small"
              aria-expanded={checking}
              disabled={diag.busy}
              onClick={() => { if (!checking) void diag.run(); setChecking((v) => !v); }}
            >
              {diag.busy ? "体检中…" : checking ? "收起体检" : "一键体检"}
            </button>
          )}
        </header>
        <ul className="fs-rows">
          {rows.map((r) => (
            <li key={r.key} data-testid={`fs-row-${r.key}`}>
              <i className={"dot " + { ok: "dot-ok", warn: "dot-w", bad: "dot-bad", idle: "dot-n" }[r.tone]} />
              <span className="fs-l">{r.label}</span>
              <span className="fs-v">{r.value}</span>
              {r.action}
            </li>
          ))}
        </ul>
        {sentKind && (
          <div className={ping.confirmed ? "fw-ok" : "fw-wait"} role="status">
            {ping.confirmed ? <><Icon name="checkCircle" size={15} />飞书收发正常</> : (
              <><span className="run-dots" aria-hidden="true"><i /><i /><i /></span>{sentKind === "demo" ? "示例卡已发出，去飞书点点看" : "测试卡已发出，去飞书点「确认收到」"}</>
            )}
          </div>
        )}
        {ping.error && <p className="small bad" role="alert">{ping.error}</p>}
        {problem && (
          <div className="fp-fix-card" data-testid="feishu-offline">
            <b>{canRepair ? problem : "团队机器人当前未在线，请通知管理员点一下重连"}</b>
            {canRepair && <RawReason lines={botRawReasons(status)} />}
          </div>
        )}
        {diag && <FeishuDiagPanel state={diag} scope={scope} botName={status?.bot_name} scopesJson={scopesJson} problemsOnly={!checking} />}
      </section>

      <section className="fs-tips" aria-label="用法速查">
        <h3>现在可以在飞书这样用</h3>
        <ul>
          {tips.map((t) => (
            <li key={t.text}>
              <span>{t.text}{t.note && <small>{t.note}</small>}</span>
              {t.copy && <button type="button" className="btn small" onClick={() => copyFeishuText(t.copy!, "去飞书粘贴发送")}><Icon name="copy" size={12} />复制</button>}
            </li>
          ))}
        </ul>
        <button type="button" className="btn small" disabled={!ping.ready || ping.busy} onClick={() => send(true)}>
          <Icon name="relay" size={13} />发一张交互示例卡到我的飞书
        </button>
      </section>
      {children}
    </>
  );
}

/** 稳态页底部的折叠区：专家参数只在展开后渲染。 */
export function FeishuMore({ label, children }: { label: string; children: ReactNode }) {
  const [open, setOpen] = useState(false);
  return (
    <div className="fs-more">
      <button type="button" className="link" aria-expanded={open} onClick={() => setOpen((v) => !v)}>{open ? "收起" : "展开"}{label}</button>
      {open && children}
    </div>
  );
}
