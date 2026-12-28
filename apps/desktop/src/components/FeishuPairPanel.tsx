import { useEffect, useRef, useState } from "react";
import { api, errText, onHubEvent, type HubFeishuIdentityCheck, type HubFeishuMemberBinding, type HubFeishuPairCode } from "../api";
import { countdownText, humanizeFeishuText, isMissingEndpoint, realFeishuName } from "../feishuText";
import { copyFeishuText, useLivePoll, useNow } from "../feishuFlow";
import { Icon } from "./Icon";
import { Dialog } from "./Dialog";
import { Waiting, Whisper } from "./FeishuWizard";

export interface PairCode {
  code: string;
  expires_at: number;
  command_hint: string;
  bot_name?: string | null;
}

/** 绑定口令：展示、复制与倒计时，到期可换一个。 */
export function PairCodeView({ pair, botName, busy, error, onRenew }: {
  pair: PairCode | null;
  botName?: string | null;
  busy?: boolean;
  error?: string | null;
  onRenew: () => void;
}) {
  const now = useNow(Boolean(pair));
  const left = pair ? countdownText(pair.expires_at, now) : null;
  const name = (botName || pair?.bot_name || "").trim();
  return (
    <div className="fw-pair" data-testid="feishu-pair">
      <div className="fw-acts">
        <span className="fw-num">①</span>
        {pair && left ? (
          <>
            <code className="fw-code">{pair.command_hint}</code>
            <button type="button" className="btn small primary fw-beacon" onClick={() => copyFeishuText(pair.command_hint, "去飞书私聊机器人，粘贴发送")}>
              <Icon name="copy" size={13} />复制口令
            </button>
            <Whisper>点一下复制</Whisper>
            <span className="small muted">{left} 有效</span>
          </>
        ) : (
          <button type="button" className="btn small primary" disabled={busy} onClick={onRenew}>
            {busy ? "正在准备口令…" : pair ? "口令已过期，换一个" : "获取绑定口令"}
          </button>
        )}
      </div>
      <div className="fw-acts">
        <span className="fw-num">②</span>
        <span>打开飞书，搜索并私聊{name ? <>「<b>{name}</b>」</> : "机器人"}，把口令发给它</span>
        {name && (
          <button type="button" className="btn small" onClick={() => copyFeishuText(name, "在飞书搜索框粘贴即可找到")}>
            <Icon name="copy" size={13} />复制机器人名
          </button>
        )}
      </div>
      {error && <p className="small bad" role="alert">{error}</p>}
    </div>
  );
}

/** 团队成员绑定：进入即准备好口令，飞书侧发送后自动识别。 */
export function TeamPairPanel({ spaceId, botName, onBound }: {
  spaceId?: string | null;
  botName?: string | null;
  onBound: (binding: HubFeishuMemberBinding, identity: HubFeishuIdentityCheck | null) => void;
}) {
  const [pair, setPair] = useState<HubFeishuPairCode | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const bound = useRef(false);

  const check = async () => {
    const r = await api.hub<{ binding?: HubFeishuMemberBinding | null; identity?: HubFeishuIdentityCheck | null; pending_pair?: HubFeishuPairCode | null }>(
      "GET", "/api/feishu/oauth/binding", undefined, spaceId,
    );
    if (r.binding && !bound.current) {
      bound.current = true;
      onBound(r.binding, r.identity ?? null);
    }
    return r;
  };
  const renew = async () => {
    setBusy(true);
    setError(null);
    try {
      setPair(await api.hub<HubFeishuPairCode>("POST", "/api/feishu/binding/pair/start", {}, spaceId));
    } catch (e) {
      const msg = errText(e);
      setError(isMissingEndpoint(msg) ? "团队中心版本较旧，请管理员升级后再绑定" : humanizeFeishuText(msg) || "暂时拿不到口令，请重试");
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    let live = true;
    setBusy(true);
    check()
      .then((r) => {
        if (!live || r.binding) return;
        if (r.pending_pair && r.pending_pair.expires_at > Date.now() + 30_000) setPair(r.pending_pair);
        else return renew();
      })
      .catch(() => (live ? renew() : undefined))
      .finally(() => { if (live) setBusy(false); });
    const un = onHubEvent((ev) => {
      if (ev.space_id === spaceId && ev.kind === "event" && ev.event?.kind === "feishu_binding_updated") check().catch(() => {});
    });
    return () => {
      live = false;
      un.then((f) => f());
    };
  }, [spaceId]);
  useLivePoll(check, Boolean(pair), 3000);

  return <PairCodeView pair={pair} botName={botName} busy={busy} error={error} onRenew={renew} />;
}

/** 认领飞书单据时还没绑定：就地发口令，绑好后自动补写负责人，不用去设置页。 */
export function FeishuQuickBindDialog({ spaceId, onClose }: { spaceId: string; onClose: () => void }) {
  const [name, setName] = useState<string | null>(null);
  return (
    <Dialog
      title={name === null ? "认领成功，还差你的飞书名字" : "已绑定你的飞书"}
      onClose={onClose}
      actions={<button className={"btn" + (name === null ? "" : " primary")} onClick={onClose}>{name === null ? "稍后再绑" : "继续"}</button>}
    >
      {name === null ? (
        <>
          <p className="muted">发一句口令，飞书表格的负责人就会自动填上你。</p>
          <TeamPairPanel spaceId={spaceId} onBound={(b) => setName(realFeishuName(b.feishu_name))} />
          <Waiting>正在等你在飞书发送口令</Waiting>
        </>
      ) : (
        <div className="fw-ok"><Icon name="checkCircle" size={16} />已认出你{name ? `：${name}` : ""}，负责人会自动补上</div>
      )}
    </Dialog>
  );
}
