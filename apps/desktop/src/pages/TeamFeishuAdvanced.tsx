import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  timeAgo,
  type FeishuBrand, type FeishuManualSetupGuide, type HubFeishuCapabilities, type HubFeishuConfigView, type HubFeishuDispatchSummary,
} from "../api";
import { toastError } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { copyFeishuText as copy } from "../feishuFlow";
import { DEFAULT_FEISHU_OAUTH_REDIRECT, feishuConsoleSecurityUrl } from "../feishuText";

const DISPATCH_STATUS_LABEL: Record<string, string> = {
  queued: "待领取",
  running: "执行中",
  awaiting_confirm: "待确认执行",
  completed: "已完成",
  failed: "失败",
  interrupted: "已停止",
  cancelled: "已取消",
};

function tailOfId(raw?: string | null, len = 4): string | null {
  const s = (raw ?? "").trim();
  if (!s) return null;
  if (s.length <= len) return s;
  return s.slice(-len);
}

function isLocalOrHttpUrl(raw: string): boolean {
  const s = raw.trim().toLowerCase();
  if (!s) return true;
  if (s.startsWith("http://")) return true;
  try {
    const host = new URL(s).hostname;
    return (
      host === "localhost" ||
      host === "127.0.0.1" ||
      host === "0.0.0.0" ||
      host.startsWith("192.168.") ||
      host.startsWith("10.") ||
      /^172\.(1[6-9]|2\d|3[0-1])\./.test(host)
    );
  } catch {
    return true;
  }
}

/** 团队管理员的高级与运维设置，仅在展开后渲染。 */
export function TeamFeishuAdvanced({ hubUrl, cfg, caps, manualGuide, dispatches, busy, patchConfig, onReplace, onClear }: {
  hubUrl: string;
  cfg: HubFeishuConfigView | null;
  caps: HubFeishuCapabilities | null;
  manualGuide: FeishuManualSetupGuide | null;
  dispatches: HubFeishuDispatchSummary[];
  busy: boolean;
  patchConfig: (payload: Record<string, unknown>, title: string, desc?: string) => Promise<boolean>;
  onReplace: () => void;
  onClear: () => void;
}) {
  const [appId, setAppId] = useState(cfg?.app_id ?? "");
  const [appSecret, setAppSecret] = useState("");
  const [verificationToken, setVerificationToken] = useState("");
  const [encryptKey, setEncryptKey] = useState("");
  const [displayName, setDisplayName] = useState(cfg?.app_display_name ?? "");
  const [showGuide, setShowGuide] = useState(false);
  const brand: FeishuBrand = cfg?.brand === "lark" ? "lark" : "feishu";
  const baseUrl = hubUrl.trim().replace(/\/+$/, "");
  const callbackPath = cfg?.callback_path ?? caps?.callback_path ?? "/api/feishu/events/callback";
  const eventCallbackUrl = baseUrl ? `${baseUrl}${callbackPath}` : callbackPath;
  const needsPublicHttpsHint = isLocalOrHttpUrl(baseUrl);
  const oauthRedirectConfirmed = Boolean(cfg?.oauth_redirect_confirmed ?? caps?.oauth_redirect_confirmed);
  const appIdTail = tailOfId(cfg?.app_id, 6) ?? caps?.app_id_tail ?? null;
  const hasAnyConfig = Boolean(cfg && (cfg.app_id || cfg.has_app_secret || cfg.has_verification_token || cfg.has_encrypt_key));
  const dirty = Boolean(cfg) && (appId.trim() !== (cfg?.app_id ?? "") || Boolean(appSecret.trim() || verificationToken.trim() || encryptKey.trim()));

  const save = async (clearField?: "app_secret" | "verification_token" | "encrypt_key") => {
    const label = { app_secret: "App Secret", verification_token: "Verification Token", encrypt_key: "Encrypt Key" };
    const ok = clearField
      ? await patchConfig({ [`clear_${clearField}`]: true }, `已清除 ${label[clearField]}`)
      : await patchConfig(
          { app_id: appId, app_secret: appSecret.trim() || null, verification_token: verificationToken.trim() || null, encrypt_key: encryptKey.trim() || null },
          "团队飞书配置已保存",
          "凭据已加密保存并生效",
        );
    if (ok && !clearField) {
      setAppSecret("");
      setVerificationToken("");
      setEncryptKey("");
    }
  };

  return (
    <Group title="团队机器人" note="全团队共用这一个机器人，成员不用自己创建。">
      {cfg && (
        <>
          <label className="fr">
            <div className="fr-t">启用团队飞书机器人<small>实时接收群里提单与成员绑定口令，无需配置公网域名</small></div>
            <input
              type="checkbox"
              className="switch"
              disabled={busy}
              checked={Boolean(cfg.ws_enabled)}
              onChange={(e) => void patchConfig({ ws_enabled: e.target.checked }, e.target.checked ? "已启用团队飞书机器人" : "已关闭团队飞书机器人")}
            />
          </label>
          <Row stack label="显示名称" desc="只改 DevPulse 里显示的名称，飞书里的机器人名不变">
            <div className="feishu-secret-row">
              <input className="input" aria-label="团队飞书显示名称" value={displayName} onChange={(e) => setDisplayName(e.target.value)} placeholder="例如：研发部派活机器人" />
              <button type="button" className="btn small" disabled={busy || displayName.trim() === (cfg.app_display_name ?? "")} onClick={() => void patchConfig({ app_display_name: displayName.trim() }, "已更新显示名称", "飞书里的机器人名不变")}>
                保存名称
              </button>
            </div>
          </Row>
        </>
      )}
            <Row stack label="配置摘要">
              <div className="feishu-status-pills">
                <span className={"pill " + (caps?.app_id_configured ? "team-st-ok" : "team-st-muted")}>
                  App ID：{caps?.app_id_configured ? `已填${appIdTail ? `（尾号 …${appIdTail}）` : ""}` : "未填"}
                </span>
                <span className={"pill " + (cfg?.has_app_secret ?? caps?.oauth_configured ? "team-st-ok" : "team-st-muted")}>
                  App Secret：{cfg ? (cfg.has_app_secret ? "已加密存储" : "未填") : caps?.oauth_configured ? "已就绪" : "未填"}
                </span>
                <span className={"pill " + (cfg?.has_verification_token ? "team-st-ok" : "team-st-muted")}>
                  Verification Token：{cfg ? (cfg.has_verification_token ? "已加密存储" : "未填") : caps?.callback_configured ? "已配置" : "未填"}
                </span>
                <span className={"pill " + (caps?.signature_enforced ? "team-st-ok" : "team-st-muted")}>
                  Encrypt Key：{caps?.signature_enforced ? "已加密 · 强制验签" : "未填"}
                </span>
              </div>
            </Row>

            {dispatches.length > 0 && (
              <Row stack label="最近的飞书任务" desc="任务在成员本机执行，团队中心仅同步卡片状态">
                <div className="feishu-dispatch-list">
                  {dispatches.slice(0, 6).map((d) => (
                    <div className="feishu-dispatch-row" key={d.id}>
                      <span className={"pill " + (d.status === "completed" ? "team-st-ok" : d.status === "failed" ? "team-st-warn" : "team-st-muted")}>
                        {DISPATCH_STATUS_LABEL[d.status] ?? d.status}
                      </span>
                      <span className="muted">
                        {d.sender_name || "成员"} → <b>{d.target_user_name}</b>
                        {d.project_hint ? ` #${d.project_hint}` : ""}
                      </span>
                      <span className="feishu-dispatch-prompt" title={d.prompt}>{d.prompt}</span>
                      <span className="muted small">{timeAgo(d.updated_at)}</span>
                    </div>
                  ))}
                </div>
              </Row>
            )}

            {manualGuide && (
              <Row label="手动建应用权限 JSON" desc="受限企业或国际版 Lark 手动建应用时可批量导入">
                <button
                  type="button"
                  className="btn small"
                  onClick={() => copy(JSON.stringify(manualGuide.scopes_import_json, null, 2), "团队权限导入 JSON")}
                >
                  <Icon name="copy" size={13} />复制权限 JSON
                </button>
              </Row>
            )}

            <Row
              stack
              label="备用通道 · HTTP 事件订阅回调地址"
              desc="仅公司防火墙禁止长连接时由运维配置；填到飞书开放平台「事件与回调 → 事件配置 → 请求地址」"
            >
              <div className="feishu-callback-row">
                <code className="feishu-callback-code" title={eventCallbackUrl}>{eventCallbackUrl}</code>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => copy(eventCallbackUrl, "团队飞书事件回调地址")}
                >
                  <Icon name="copy" size={13} />复制地址
                </button>
              </div>
              {needsPublicHttpsHint && (
                <small className="feishu-hint-warn">
                  使用 HTTP 回调时，请换用公网 HTTPS 域名并保留路径 <code>{callbackPath}</code>。
                </small>
              )}
            </Row>

            <Row
              stack
              label="浏览器授权（OAuth，可选）"
              desc="成员默认用绑定口令，无需此项。如需开启，把下方地址填到飞书开放平台「安全设置 → 重定向 URL」，再点「我已配置」"
            >
              <div className="feishu-secret-row">
                <code className="clip feishu-uri" title={DEFAULT_FEISHU_OAUTH_REDIRECT}>{DEFAULT_FEISHU_OAUTH_REDIRECT}</code>
                <button
                  type="button"
                  className="btn small"
                  onClick={() => copy(DEFAULT_FEISHU_OAUTH_REDIRECT, "OAuth 重定向 URL")}
                >
                  <Icon name="copy" size={13} />复制
                </button>
                <button type="button" className="btn small" onClick={() => openUrl(feishuConsoleSecurityUrl(brand, cfg?.app_id)).catch(toastError)}>
                  <Icon name="external" size={13} />打开安全设置
                </button>
                {cfg && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={busy}
                    onClick={() =>
                      void patchConfig(
                        { oauth_redirect_confirmed: !oauthRedirectConfirmed },
                        oauthRedirectConfirmed ? "已关闭浏览器授权" : "已开启浏览器授权",
                        oauthRedirectConfirmed ? "成员将使用绑定口令" : "成员现在也可以用浏览器授权绑定",
                      )
                    }
                  >
                    {oauthRedirectConfirmed ? "取消已配置标记" : "我已配置重定向 URL"}
                  </button>
                )}
              </div>
            </Row>

            {cfg && (
              <>
                <Row stack label="App ID" desc="飞书开放平台「凭证与基础信息」中的 App ID">
                  <input
                    className="input"
                    aria-label="团队飞书 App ID"
                    value={appId}
                    onChange={(e) => setAppId(e.target.value)}
                    placeholder="cli_xxxxxxxxxxxxxxxx"
                  />
                </Row>

                <Row
                  stack
                  label="App Secret"
                  desc={cfg.has_app_secret ? "已加密保存，留空不变" : "粘贴 App Secret"}
                >
                  <div className="feishu-secret-row">
                    <input
                      className="input"
                      type="password"
                      aria-label="团队飞书 App Secret"
                      autoComplete="off"
                      value={appSecret}
                      onChange={(e) => setAppSecret(e.target.value)}
                      placeholder={cfg.has_app_secret ? "••••••••••••（已保存）" : "粘贴 App Secret"}
                    />
                    {cfg.has_app_secret && (
                      <button type="button" className="link danger" disabled={busy} onClick={() => save("app_secret")}>
                        清除
                      </button>
                    )}
                  </div>
                </Row>

                <Row
                  stack
                  label="Verification Token"
                  desc={cfg.has_verification_token ? "已加密保存，留空不变" : "事件与回调中的 Verification Token"}
                >
                  <div className="feishu-secret-row">
                    <input
                      className="input"
                      type="password"
                      aria-label="团队飞书 Verification Token"
                      autoComplete="off"
                      value={verificationToken}
                      onChange={(e) => setVerificationToken(e.target.value)}
                      placeholder={cfg.has_verification_token ? "••••••••••••（已保存）" : "粘贴 Verification Token"}
                    />
                    {cfg.has_verification_token && (
                      <button type="button" className="link danger" disabled={busy} onClick={() => save("verification_token")}>
                        清除
                      </button>
                    )}
                  </div>
                </Row>

                <Row
                  stack
                  label="Encrypt Key"
                  desc={cfg.has_encrypt_key ? "已加密保存并启用签名验证" : "事件与回调中的 Encrypt Key（可选）"}
                >
                  <div className="feishu-secret-row">
                    <input
                      className="input"
                      type="password"
                      aria-label="团队飞书 Encrypt Key"
                      autoComplete="off"
                      value={encryptKey}
                      onChange={(e) => setEncryptKey(e.target.value)}
                      placeholder={cfg.has_encrypt_key ? "••••••••••••（已保存）" : "粘贴 Encrypt Key（可选）"}
                    />
                    {cfg.has_encrypt_key && (
                      <button type="button" className="link danger" disabled={busy} onClick={() => save("encrypt_key")}>
                        清除
                      </button>
                    )}
                  </div>
                </Row>

                <Row label="保存高级配置" desc="保存后立即生效">
                  <button type="button" className="btn small primary" disabled={busy || !dirty} onClick={() => save()}>
                    {busy ? "保存中…" : "保存团队飞书配置"}
                  </button>
                </Row>
              </>
            )}

            <Row label="手动配置步骤参考">
              <button type="button" className="btn small" aria-expanded={showGuide} onClick={() => setShowGuide(!showGuide)}>
                {showGuide ? "收起" : "查看步骤"}
              </button>
            </Row>
            {showGuide && (
              <div className="feishu-guide">
                <ol>
                  <li>
                    登录{" "}
                    <button type="button" className="link" onClick={() => openUrl("https://open.feishu.cn/app").catch(() => {})}>
                      飞书开放平台
                    </button>{" "}
                    创建企业自建应用，复制 App ID / App Secret 填入上方。
                  </li>
                  <li>优先启用长连接；如使用 HTTP 回调，请配置 Verification Token / Encrypt Key 并将回调地址设为 <code>{eventCallbackUrl}</code>。</li>
                  <li>在「安全设置 → 重定向 URL」添加 <code>{DEFAULT_FEISHU_OAUTH_REDIRECT}</code> 并发布版本生效。</li>
                </ol>
              </div>
            )}
      {hasAnyConfig && (
            <Row label="替换或清空团队机器人" desc="替换后需要重新拉群，成员也要重新绑定">
              <button type="button" className="btn small danger" disabled={busy} onClick={onReplace}>
                替换团队机器人…
              </button>
              <button type="button" className="link danger" disabled={busy} onClick={onClear}>
                清空全部配置
              </button>
            </Row>
      )}
    </Group>
  );
}
