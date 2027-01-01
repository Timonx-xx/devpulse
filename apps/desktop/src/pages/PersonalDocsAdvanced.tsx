import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, timeAgo, type FeishuConfigView, type FeishuOAuthStart } from "../api";
import { toast, toastError } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";

const INTERVALS = [
  { value: "60", label: "每 1 分钟" },
  { value: "180", label: "每 3 分钟" },
  { value: "300", label: "每 5 分钟（推荐）" },
  { value: "900", label: "每 15 分钟" },
  { value: "1800", label: "每 30 分钟" },
];

/** 个人版文档高级项（仅在展开高级设置后渲染）：同步频率、浏览器授权、单独的文档应用与回调端口。 */
export function PersonalDocsAdvanced({ onChanged }: { onChanged?: () => void }) {
  const [cfg, setCfg] = useState<FeishuConfigView | null>(null);
  const [appId, setAppId] = useState("");
  const [appSecret, setAppSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [oauthFlow, setOauthFlow] = useState<FeishuOAuthStart | null>(null);
  const [manualCode, setManualCode] = useState("");
  const [showGuide, setShowGuide] = useState(false);
  const [showDedicatedApp, setShowDedicatedApp] = useState(false);

  const load = async () => {
    try {
      const c = await api.feishuConfig();
      setCfg(c);
      setAppId(c.app_id);
    } catch {
      /* 忽略 */
    }
  };

  useEffect(() => {
    load();
    const un = listen<{ ok: boolean; identity?: { name: string }; error?: string }>("dp-feishu-oauth", (ev) => {
      setOauthFlow(null);
      if (ev.payload.ok) {
        toast("飞书授权成功", ev.payload.identity?.name ?? "", "success");
      } else {
        toast("飞书授权未完成", ev.payload.error ?? "", "error");
      }
      load();
    });
    return () => {
      un.then((f) => f());
    };
  }, []);

  const copy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast("已复制", label, "success");
    } catch (e) {
      toastError(e);
    }
  };

  const saveConfig = async (clearSecret = false) => {
    setBusy(true);
    try {
      const next = await api.feishuSaveConfig({
        app_id: appId,
        app_secret: clearSecret ? null : (appSecret.trim() || null),
        clear_secret: clearSecret,
        oauth_port: cfg?.oauth_port || 17879,
      });
      setCfg(next);
      setAppSecret("");
      onChanged?.();
      toast("高级配置已保存", clearSecret ? "已清除本机加密存储的 App Secret" : "凭据已加密保存", "success");
    } catch (e) {
      toastError(e, "保存飞书配置失败");
    } finally {
      setBusy(false);
    }
  };

  const testConn = async () => {
    setBusy(true);
    try {
      const r = await api.feishuTestConnection();
      toast(r.ok ? "飞书应用连接正常" : "连接异常", r.message, r.ok ? "success" : "error");
    } catch (e) {
      toastError(e, "连接测试失败");
    } finally {
      setBusy(false);
    }
  };

  const startOAuth = async () => {
    setBusy(true);
    try {
      const flow = await api.feishuOAuthStart();
      setOauthFlow(flow);
      await openUrl(flow.authorize_url).catch(() => {});
      toast("已在浏览器打开飞书授权页", "授权后自动返回 Miaomo", "info");
    } catch (e) {
      toastError(e, "打开飞书授权失败");
    } finally {
      setBusy(false);
    }
  };

  const completeManual = async () => {
    if (!manualCode.trim()) return;
    setBusy(true);
    try {
      const id = await api.feishuOAuthComplete(manualCode);
      setManualCode("");
      setOauthFlow(null);
      toast("飞书授权成功", id.name, "success");
      await load();
    } catch (e) {
      toastError(e, "提交授权码失败");
    } finally {
      setBusy(false);
    }
  };

  const unbind = async () => {
    if (!(await confirmDialog("解除飞书文档授权", <p>将清除本机加密保存的授权信息。</p>, { danger: true, okText: "解除绑定" }))) return;
    setBusy(true);
    try {
      await api.feishuOAuthUnbind();
      toast("已解除飞书文档授权", undefined, "info");
      await load();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  };

  const savePoll = async (patch: { poll_enabled?: boolean; poll_interval_secs?: number }) => {
    if (!cfg) return;
    setBusy(true);
    try {
      setCfg(await api.feishuSaveConfig({ app_id: cfg.app_id, ...patch }));
      toast("同步设置已保存", undefined, "success");
    } catch (e) {
      toastError(e, "保存同步设置失败");
    } finally {
      setBusy(false);
    }
  };

  if (!cfg) return null;
  const redirectPreview = `http://127.0.0.1:${cfg.oauth_port || 17879}/feishu/oauth/callback`;
  const dedicatedVisible = !cfg.shared_with_bot || showDedicatedApp;

  return (
    <>
      <Group title="文档同步">
        <label className="fr">
          <div className="fr-t">自动同步文档<small>定期检查评论、提及和条目变更并更新知识库</small></div>
          <input type="checkbox" className="switch" disabled={busy} checked={cfg.poll_enabled} onChange={(e) => savePoll({ poll_enabled: e.target.checked })} />
        </label>
        <Row label="同步间隔">
          <Select label="同步间隔" value={String(cfg.poll_interval_secs)} onChange={(v) => savePoll({ poll_interval_secs: Number(v) || 300 })} options={INTERVALS} />
        </Row>
      </Group>
      <Group title="读取文档的应用" note={cfg.shared_with_bot ? "已与聊天机器人共用同一飞书应用，无需单独填写。" : undefined}>
        {cfg.shared_with_bot && (
          <Row label="应用来源" desc="当前已复用个人聊天机器人凭据自动读取文档">
            <button
              type="button"
              className="btn small"
              aria-expanded={showDedicatedApp}
              onClick={() => setShowDedicatedApp((v) => !v)}
            >
              {showDedicatedApp ? "收起独立应用配置" : "改用独立文档应用（高级）"}
            </button>
          </Row>
        )}
        {dedicatedVisible && (
          <>
            <Row stack label="App ID" desc="飞书开放平台自建应用的凭证与基础信息（如 cli_xxxxxxxx）">
              <input className="input" aria-label="飞书 App ID" value={appId} onChange={(e) => setAppId(e.target.value)} placeholder="cli_xxxxxxxxxxxxxxxx" />
            </Row>
            <Row
              stack
              label="App Secret"
              desc={cfg.has_app_secret ? `已加密保存，留空不变` : "保存后加密"}
            >
              <div className="feishu-secret-row">
                <input
                  className="input"
                  type="password"
                  aria-label="飞书 App Secret"
                  autoComplete="off"
                  value={appSecret}
                  onChange={(e) => setAppSecret(e.target.value)}
                  placeholder={cfg.has_app_secret ? "••••••••••••（已安全保存）" : "粘贴 App Secret"}
                />
                {cfg.has_app_secret && (
                  <button className="link danger" disabled={busy} onClick={() => saveConfig(true)}>清除密钥</button>
                )}
              </div>
            </Row>
            <Row label="OAuth 本地回调地址" desc="原样添加到飞书开放平台「安全设置 → 重定向 URL」">
              <code className="clip feishu-uri" title={redirectPreview}>{redirectPreview}</code>
              <button className="btn small" onClick={() => copy(redirectPreview, "OAuth 重定向 URL")}><Icon name="copy" size={13} />复制</button>
            </Row>
            <Row label="保存与验证">
              <button className="btn small" disabled={busy || !cfg.app_id || !cfg.has_app_secret} onClick={testConn}>测试连接</button>
              <button className="btn small primary" disabled={busy || !appId.trim()} onClick={() => saveConfig(false)}>
                {busy ? "保存中…" : "保存配置"}
              </button>
            </Row>

            {cfg.identity && cfg.user_authorized !== false ? (
              <Row label="OAuth 身份绑定" desc={`授权于 ${timeAgo(cfg.identity.bound_at)}`}>
                <span className="dot dot-ok" /><b>{cfg.identity.name}</b>
                <button className="btn small" disabled={busy} onClick={startOAuth}>重新授权</button>
                <button className="link danger" disabled={busy} onClick={unbind}>解绑</button>
              </Row>
            ) : (
              <Row label="OAuth 身份绑定" desc="按你的权限读取私有文档并识别提及">
                <button className="btn small primary" disabled={busy || !cfg.app_id || !cfg.has_app_secret} onClick={startOAuth}>
                  <Icon name="external" size={13} />打开飞书授权
                </button>
              </Row>
            )}

            {oauthFlow && (
              <Row stack label="等待授权…" desc="未自动返回时，可手动打开授权链接或粘贴回调地址">
                <div className="feishu-secret-row">
                  <button className="btn small" onClick={() => openUrl(oauthFlow.authorize_url).catch(() => {})}>重新打开浏览器</button>
                  <button className="btn small" onClick={() => copy(oauthFlow.authorize_url, "授权链接")}>复制授权链接</button>
                </div>
                <div className="feishu-secret-row">
                  <input className="input" value={manualCode} onChange={(e) => setManualCode(e.target.value)} placeholder="粘贴完整回调 URL 或 code 授权码" />
                  <button className="btn small primary" disabled={busy || !manualCode.trim()} onClick={completeManual}>提交授权码</button>
                </div>
              </Row>
            )}

            <Row label="建应用步骤参考">
              <button className="btn small" aria-expanded={showGuide} onClick={() => setShowGuide(!showGuide)}>{showGuide ? "收起" : "查看步骤"}</button>
            </Row>
            {showGuide && (
              <div className="feishu-guide">
                <ol>
                  <li>登录 <button className="link" onClick={() => openUrl("https://open.feishu.cn/app").catch(() => {})}>飞书开放平台</button> 创建企业自建应用并复制 App ID 与 App Secret。</li>
                  <li>在「安全设置 → 重定向 URL」添加 <code>{redirectPreview}</code>。</li>
                  <li>开通只读权限：<code>docx:document:readonly</code>、<code>bitable:app:readonly</code>、<code>sheets:spreadsheet:readonly</code>、<code>drive:drive:readonly</code>、<code>wiki:wiki:readonly</code>、<code>contact:user.base:readonly</code>，发布后点击上方授权。</li>
                </ol>
              </div>
            )}
          </>
        )}
      </Group>
    </>
  );
}

