import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type FeishuBrand, type HubFeishuMemberBinding, type HubFeishuOAuthStart } from "../api";
import { toast, toastError } from "../store";
import { classifyFeishuOAuthError, type ClassifiedFeishuOAuthError } from "../feishuOAuth";
import { copyFeishuText as copy } from "../feishuFlow";
import { DEFAULT_FEISHU_OAUTH_REDIRECT, feishuConsoleVersionUrl, realFeishuName } from "../feishuText";
import { Icon } from "./Icon";
import { RawReason } from "./RawReason";
import { Row } from "./Form";

/** 其他绑定方式：浏览器授权。默认折叠，成员侧不出现任何后台入口。 */
export function TeamFeishuOAuth({ spaceId, isAdmin, brand, appId, confirmed: oauthRedirectConfirmed, bound: myBinding, onBound }: {
  spaceId: string | null;
  isAdmin: boolean;
  brand: FeishuBrand;
  appId?: string | null;
  /** 管理员已开启浏览器授权。 */
  confirmed: boolean;
  bound: boolean;
  onBound: () => void;
}) {
  const [oauthFlow, setOauthFlow] = useState<HubFeishuOAuthStart | null>(null);
  const [oauthError, setOauthError] = useState<ClassifiedFeishuOAuthError | null>(null);
  const [manualOAuthCode, setManualOAuthCode] = useState("");
  const [showMemberOAuth, setShowMemberOAuth] = useState(false);
  const [memberBusy, setMemberBusy] = useState(false);
  const oauthOpen = showMemberOAuth || Boolean(oauthFlow) || Boolean(oauthError);

  useEffect(() => {
    const un = listen<{ space_id: string; ok: boolean; binding?: HubFeishuMemberBinding; error?: string }>("dp-hub-feishu-oauth", (ev) => {
      if (spaceId && ev.payload.space_id !== spaceId) return;
      setOauthFlow(null);
      setManualOAuthCode("");
      if (ev.payload.ok) {
        setOauthError(null);
        toast("已绑定你的飞书", realFeishuName(ev.payload.binding?.feishu_name) || undefined, "success");
        onBound();
      } else {
        setOauthError(classifyFeishuOAuthError(ev.payload.error ?? "飞书授权未完成"));
      }
    });
    return () => {
      api.hubFeishuOAuthCancel().catch(() => {});
      un.then((f) => f());
    };
  }, [spaceId]);

  const startMemberOAuth = async () => {
    setMemberBusy(true);
    setOauthError(null);
    try {
      const flow = await api.hubFeishuOAuthStart(spaceId);
      setOauthFlow(flow);
      await openUrl(flow.authorize_url).catch(() => {});
      toast("已在浏览器打开飞书授权页", "授权后自动返回 DevPulse", "info");
    } catch (e) {
      const classified = classifyFeishuOAuthError(e);
      setOauthError(classified);
      toast(classified.title, classified.detail, "error");
    } finally {
      setMemberBusy(false);
    }
  };

  const cancelMemberOAuth = async () => {
    setOauthFlow(null);
    setManualOAuthCode("");
    await api.hubFeishuOAuthCancel().catch(() => {});
  };

  const completeMemberOAuthManual = async () => {
    if (!manualOAuthCode.trim()) return;
    setMemberBusy(true);
    setOauthError(null);
    try {
      const binding = await api.hubFeishuOAuthComplete(manualOAuthCode, spaceId, oauthFlow?.state ?? null);
      setOauthFlow(null);
      setManualOAuthCode("");
      toast("已绑定你的飞书", realFeishuName(binding.feishu_name) || undefined, "success");
      onBound();
    } catch (e) {
      const classified = classifyFeishuOAuthError(e);
      setOauthError(classified);
      toast(classified.title, classified.detail, "error");
    } finally {
      setMemberBusy(false);
    }
  };

  return (
        <Row
          stack
          label="其他绑定方式 · 浏览器授权"
          desc={oauthRedirectConfirmed ? "不方便发口令时，可在浏览器里授权绑定" : "尚未开启，直接用绑定口令即可"}
        >
          <div className="feishu-secret-row">
            <button
              type="button"
              className="btn small"
              data-testid="toggle-member-oauth"
              aria-expanded={oauthOpen}
              onClick={() => {
                if (oauthOpen) {
                  setShowMemberOAuth(false);
                  setOauthError(null);
                  if (oauthFlow) void cancelMemberOAuth();
                } else setShowMemberOAuth(true);
              }}
            >
              {oauthOpen ? "收起" : "展开"}
            </button>
          </div>
          {oauthOpen && (
            <>
              {!oauthRedirectConfirmed && !oauthFlow && !oauthError && (
                <small className="muted">
                  浏览器授权尚未开启，请直接用上方「绑定口令」发给机器人即可完成绑定（无需任何配置）。
                </small>
              )}
              <div className="feishu-secret-row">
                {!oauthFlow ? (
                  <button
                    type="button"
                    className={"btn small" + (oauthRedirectConfirmed ? "" : " ghost")}
                    disabled={memberBusy}
                    onClick={startMemberOAuth}
                  >
                    <Icon name="external" size={13} />
                    {myBinding ? "重新授权" : oauthRedirectConfirmed ? "授权并绑定" : "仍要试试浏览器授权"}
                  </button>
                ) : (
                  <>
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => openUrl(oauthFlow.authorize_url).catch(() => {})}
                    >
                      <Icon name="external" size={13} />重新打开浏览器
                    </button>
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => copy(oauthFlow.authorize_url, "飞书授权链接")}
                    >
                      <Icon name="copy" size={13} />复制授权链接
                    </button>
                    <button type="button" className="btn small" onClick={cancelMemberOAuth}>
                      取消
                    </button>
                  </>
                )}
              </div>
              {oauthFlow && (
                <div className="feishu-secret-row">
                  <input
                    className="input"
                    aria-label="飞书授权返回链接或授权码"
                    value={manualOAuthCode}
                    onChange={(e) => setManualOAuthCode(e.target.value)}
                    placeholder="没有自动返回时，粘贴浏览器地址栏里的链接"
                  />
                  <button
                    type="button"
                    className="btn small primary"
                    disabled={memberBusy || !manualOAuthCode.trim()}
                    onClick={completeMemberOAuthManual}
                  >
                    提交
                  </button>
                </div>
              )}
              {oauthError && (
                <div
                  className="banner warn small"
                  role="alert"
                  style={{ flexDirection: "column", alignItems: "stretch", gap: 6, marginTop: 8 }}
                >
                  <div className="row-flex" style={{ gap: 6, margin: 0 }}>
                    <Icon name="alert" size={14} />
                    <b>{oauthError.title}</b>
                    <div className="spacer" />
                    <button type="button" className="link small" onClick={() => setOauthError(null)}>关闭</button>
                  </div>
                  <div className="small">{oauthError.detail}</div>
                  <div className="row-flex" style={{ gap: 6, flexWrap: "wrap", margin: 0 }}>
                    {oauthError.kind === "network" && (
                      <button type="button" className="btn small" disabled={memberBusy} onClick={startMemberOAuth}>
                        重试授权
                      </button>
                    )}
                    {isAdmin && oauthError.kind === "scope" && (
                      <button
                        type="button"
                        className="btn small"
                        onClick={() => openUrl(feishuConsoleVersionUrl(brand, appId)).catch(toastError)}
                      >
                        <Icon name="external" size={12} />打开飞书后台去开放并发布
                      </button>
                    )}
                  </div>
                  {isAdmin && (
                    <RawReason
                      lines={[
                        oauthError.raw,
                        ...(oauthError.kind === "redirect_20029"
                          ? [`需在飞书开放平台「安全设置 → 重定向 URL」添加 ${DEFAULT_FEISHU_OAUTH_REDIRECT}（见高级设置）`]
                          : []),
                      ].filter(Boolean)}
                    />
                  )}
                </div>
              )}
            </>
          )}
        </Row>
  );
}
