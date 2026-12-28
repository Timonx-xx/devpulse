import { useEffect, useRef, useState, type ReactNode } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { errText, type FeishuBrand, type FeishuRegistrationView } from "../api";
import { countdownText, humanizeFeishuText } from "../feishuText";
import { copyFeishuText, useNow } from "../feishuFlow";
import { Icon } from "./Icon";
import { Select } from "./Select";
import { Waiting, Whisper } from "./FeishuWizard";

const BRAND_OPTIONS = [
  { value: "feishu", label: "飞书（国内版）" },
  { value: "lark", label: "Lark（国际版）" },
];

export interface QrPoll {
  status: string;
  interval_secs?: number | null;
  message?: string | null;
}

/** 扫码创建机器人（个人与团队共用）：二维码带倒计时，过期或被拒时原位给出下一步。 */
export function FeishuQrStep<T extends QrPoll>({ defaultName, replace, denied, begin, poll, cancel, onDone }: {
  defaultName: string;
  replace?: boolean;
  /** 公司不允许普通成员创建机器人时的出路。 */
  denied?: ReactNode;
  begin: (brand: FeishuBrand, name: string) => Promise<FeishuRegistrationView>;
  poll: (sessionId: string) => Promise<T>;
  cancel: () => Promise<unknown>;
  onDone: (res: T, name: string) => void;
}) {
  const [name, setName] = useState(defaultName);
  const [brand, setBrand] = useState<FeishuBrand>("feishu");
  const [qr, setQr] = useState<FeishuRegistrationView | null>(null);
  const [problem, setProblem] = useState<{ kind: "expired" | "denied" | "error"; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const timer = useRef<number | null>(null);
  const live = useRef<string | null>(null);
  const now = useNow(Boolean(qr));

  const stop = () => {
    live.current = null;
    if (timer.current !== null) window.clearTimeout(timer.current);
    timer.current = null;
  };
  useEffect(() => () => {
    if (live.current) cancel().catch(() => {});
    stop();
  }, []);

  const schedule = (session: string, secs: number) => {
    timer.current = window.setTimeout(async () => {
      try {
        const res = await poll(session);
        if (live.current !== session) return;
        if (res.status === "pending") return schedule(session, res.interval_secs ?? 5);
        stop();
        setQr(null);
        if (res.status === "completed") return onDone(res, name.trim());
        const kind = res.status === "expired" || res.status === "denied" ? res.status : "error";
        setProblem({
          kind,
          text: kind === "expired" ? "二维码已过期" : kind === "denied" ? "没有创建成功，可能是取消了，或公司不允许自己创建" : humanizeFeishuText(res.message) || "没有创建成功",
        });
      } catch (e) {
        if (live.current !== session) return;
        stop();
        setQr(null);
        setProblem({ kind: "error", text: humanizeFeishuText(errText(e)) });
      }
    }, Math.max(2, secs) * 1000);
  };

  const start = async () => {
    stop();
    setBusy(true);
    setProblem(null);
    try {
      const reg = await begin(brand, name.trim() || defaultName);
      live.current = reg.session_id;
      setQr(reg);
      schedule(reg.session_id, reg.interval_secs);
    } catch (e) {
      setProblem({ kind: "error", text: humanizeFeishuText(errText(e)) || "获取二维码失败" });
    } finally {
      setBusy(false);
    }
  };

  if (qr) {
    const left = countdownText(qr.expires_at, now);
    return (
      <>
        <div className="feishu-qr-box">
          <div className="feishu-qr-svg" aria-label="飞书扫码二维码" dangerouslySetInnerHTML={{ __html: qr.qr_svg }} />
          <div className="feishu-qr-meta">
            <b>用手机飞书扫一扫，点「确认」</b>
            <span className="small muted">{left ? `${left} 内有效` : "二维码已过期"}</span>
            <div className="fw-acts">
              <button type="button" className="btn small" onClick={() => openUrl(qr.qr_url).catch(() => {})}>
                <Icon name="external" size={13} />没带手机？在浏览器确认
              </button>
              <button type="button" className="btn small" disabled={busy} onClick={start}><Icon name="refresh" size={13} />刷新二维码</button>
            </div>
          </div>
        </div>
        <Waiting>正在等你扫码，确认后会自动进入下一步</Waiting>
      </>
    );
  }

  return (
    <>
      <p className="fw-lead">扫码后会自动建好机器人，并认出你是它的主人。</p>
      {problem && (
        <div className="fw-rescue" role="alert">
          <b>{problem.text}</b>
          {problem.kind === "denied" && denied}
        </div>
      )}
      <div className="feishu-secret-row">
        <input className="input" aria-label="机器人名称" value={name} onChange={(e) => setName(e.target.value)} placeholder={defaultName} />
        <Select label="飞书平台" value={brand} onChange={(v) => setBrand(v as FeishuBrand)} options={BRAND_OPTIONS} />
      </div>
      <div className="fw-acts">
        <button type="button" className="btn small primary fw-beacon" disabled={busy} onClick={start}>
          {busy ? "正在生成…" : problem?.kind === "expired" ? "刷新二维码" : replace ? "扫码创建并替换" : "显示二维码"}
        </button>
        <Whisper>点一下，用手机扫</Whisper>
      </div>
    </>
  );
}

/** 已有现成应用时手动填写，密钥只写入加密存储。 */
export function FeishuManualKeys({ scopesJson, onSave }: {
  scopesJson?: unknown;
  onSave: (appId: string, secret: string) => Promise<unknown>;
}) {
  const [open, setOpen] = useState(false);
  const [appId, setAppId] = useState("");
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  if (!open) {
    return (
      <button type="button" className="link small" onClick={() => setOpen(true)}>让公司飞书管理员建好后，点此填入密钥</button>
    );
  }
  return (
    <div className="fw-manual">
      <input className="input" aria-label="应用编号" value={appId} onChange={(e) => setAppId(e.target.value)} placeholder="cli_xxxxxxxxxxxxxxxx" />
      <input className="input" aria-label="应用密钥" type="password" autoComplete="off" value={secret} onChange={(e) => setSecret(e.target.value)} placeholder="粘贴应用密钥" />
      <div className="fw-acts">
        <button
          type="button"
          className="btn small primary"
          disabled={busy || !appId.trim() || !secret.trim()}
          onClick={async () => {
            setBusy(true);
            try { await onSave(appId.trim(), secret.trim()); } finally { setBusy(false); }
          }}
        >
          保存并接通
        </button>
        {Boolean(scopesJson) && (
          <button type="button" className="btn small" onClick={() => copyFeishuText(JSON.stringify(scopesJson, null, 2), "权限清单，发给公司飞书管理员导入")}>
            <Icon name="copy" size={13} />复制权限清单
          </button>
        )}
      </div>
    </div>
  );
}
