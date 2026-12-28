import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, errText, onHubEvent, type FeishuVerifyPingView } from "./api";
import { humanizeFeishuText, isFeishuAvailabilityError, isMissingEndpoint } from "./feishuText";

/**
 * 发确认卡并等待本人在飞书点按钮。
 * 团队版只认本人发出的那一张，不把同事的测试结果当成自己的。
 */
export function useFeishuPing({ scope, spaceId, active, asAdmin }: {
  scope: "personal" | "team";
  spaceId?: string | null;
  active: boolean;
  asAdmin: boolean;
}) {
  const [view, setView] = useState<FeishuVerifyPingView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const pingId = useRef<string | null>(null);

  const refresh = async () => {
    const v = scope === "personal"
      ? await api.feishuBotVerifyStatus(pingId.current)
      : await api.hub<FeishuVerifyPingView>(
          "GET", `/api/feishu/bot/verify/status${pingId.current ? `?ping_id=${encodeURIComponent(pingId.current)}` : ""}`, undefined, spaceId,
        );
    if (v) setView(v);
  };

  useEffect(() => {
    if (!active) return;
    refresh().catch(() => {});
    const off = scope === "personal"
      ? listen<FeishuVerifyPingView>("dp-feishu-verify-confirmed", (ev) => setView(ev.payload))
      : onHubEvent((ev) => {
          if (ev.space_id === spaceId && ev.kind === "event" && ev.event?.kind === "feishu_verify_confirmed") refresh().catch(() => {});
        });
    return () => { off.then((f) => f()); };
  }, [active, scope, spaceId]);

  const confirmed = view?.status === "confirmed" && (scope === "personal" || Boolean(view.ping_id));
  const sent = view?.status === "sent";
  // 事件可能丢失，发出后轮询兜底
  useEffect(() => {
    if (!active || confirmed) return;
    const t = window.setInterval(() => refresh().catch(() => {}), sent ? 2000 : 4000);
    return () => window.clearInterval(t);
  }, [active, confirmed, sent, scope, spaceId]);

  const send = async (demo = false): Promise<boolean> => {
    setBusy(true);
    setError(null);
    try {
      const v = scope === "personal"
        ? await api.feishuBotVerifySend(demo)
        : await api.hub<FeishuVerifyPingView>("POST", "/api/feishu/bot/verify/send", { demo }, spaceId);
      pingId.current = v.ping_id ?? null;
      setView(v);
      return true;
    } catch (e) {
      const msg = errText(e);
      setError(
        isMissingEndpoint(msg) ? "团队中心版本较旧，请管理员升级后再试"
          : isFeishuAvailabilityError(msg) ? (asAdmin ? "机器人还没对你开放，请先在飞书后台开放并发布" : "机器人还没对你开放，请提醒管理员去发布一下")
            : humanizeFeishuText(msg) || "没有发出去，请重试",
      );
      return false;
    } finally {
      setBusy(false);
    }
  };

  return { view, confirmed, sent, busy, error, send };
}
