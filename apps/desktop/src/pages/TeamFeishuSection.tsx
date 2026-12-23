import { useEffect, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  timeAgo,
  type HubFeishuCapabilities,
  type HubFeishuConfigView,
  type HubState,
} from "../api";
import { actions, toast, toastError } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";

const DEFAULT_OAUTH_REDIRECT = "http://127.0.0.1:17879/feishu/oauth/callback";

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

/**
 * 团队版飞书配置面板（DevPulse Hub）：
 * - 所有成员可查看当前团队飞书状态与回调地址；
 * - 管理员可在线配置 App ID / App Secret / Verification Token / Encrypt Key，
 *   敏感字段在 Hub 端加密写入数据库（不依赖环境变量），保存后立即生效、绝不回显明文。
 */
export function TeamFeishuSection({
  hub: externalHub,
  onAuthExpired,
}: {
  hub?: HubState | null;
  onAuthExpired?: () => void;
}) {
  const [hub, setHub] = useState<HubState | null>(externalHub ?? null);
  const [caps, setCaps] = useState<HubFeishuCapabilities | null>(null);
  const [cfg, setCfg] = useState<HubFeishuConfigView | null>(null);
  const [loading, setLoading] = useState(true);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const [legacyHub, setLegacyHub] = useState(false);

  const [appId, setAppId] = useState("");
  const [appSecret, setAppSecret] = useState("");
  const [verificationToken, setVerificationToken] = useState("");
  const [encryptKey, setEncryptKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [showGuide, setShowGuide] = useState(false);

  const load = async () => {
    setLoading(true);
    setLoadErr(null);
    setLegacyHub(false);
    try {
      const h = externalHub ?? (await api.hubState());
      setHub(h);
      if (!h.connected) {
        setCaps(null);
        setCfg(null);
        return;
      }
      const isAdmin = h.user?.role === "admin";
      if (isAdmin) {
        try {
          const res = await api.hub<{ config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>(
            "GET",
            "/api/feishu/config",
          );
          setCfg(res.config);
          setCaps(res.capabilities);
          setAppId(res.config.app_id ?? "");
          return;
        } catch (e) {
          const msg = errText(e);
          if (msg.includes("404") || msg.includes("Not Found")) {
            setLegacyHub(true);
          } else {
            if (!(await api.hubState()).connected) {
              onAuthExpired?.();
              return;
            }
            setLoadErr(msg);
          }
        }
      }
      const capRes = await api.hub<{ feishu: HubFeishuCapabilities }>("GET", "/api/feishu/capabilities");
      setCaps(capRes.feishu);
      setCfg(null);
    } catch (e) {
      if (!(await api.hubState()).connected) {
        onAuthExpired?.();
        return;
      }
      setLoadErr(errText(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    load();
    const onUpdated = () => {
      load();
    };
    window.addEventListener("dp-hub-feishu-updated", onUpdated);
    return () => window.removeEventListener("dp-hub-feishu-updated", onUpdated);
  }, [externalHub?.connected, externalHub?.url, externalHub?.user?.role]);

  const copy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast("已复制", label, "success");
    } catch (e) {
      toastError(e, "复制失败");
    }
  };

  const save = async (
    clearField?: "app_secret" | "verification_token" | "encrypt_key",
  ) => {
    setBusy(true);
    try {
      const payload = clearField
        ? {
            clear_app_secret: clearField === "app_secret",
            clear_verification_token: clearField === "verification_token",
            clear_encrypt_key: clearField === "encrypt_key",
          }
        : {
            app_id: appId,
            app_secret: appSecret.trim() || null,
            verification_token: verificationToken.trim() || null,
            encrypt_key: encryptKey.trim() || null,
          };

      const res = await api.hub<{ ok: boolean; config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>(
        "PUT",
        "/api/feishu/config",
        payload,
      );
      setCfg(res.config);
      setCaps(res.capabilities);
      setAppId(res.config.app_id ?? "");
      if (!clearField) {
        setAppSecret("");
        setVerificationToken("");
        setEncryptKey("");
      }
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
      const labelMap = {
        app_secret: "已清除 App Secret",
        verification_token: "已清除 Verification Token",
        encrypt_key: "已清除 Encrypt Key",
      };
      toast(
        clearField ? labelMap[clearField] : "团队飞书配置已保存",
        clearField
          ? "Hub 端已立即生效"
          : "敏感凭据已加密存入 Hub 数据库并立即生效，无需重启 Hub",
        "success",
      );
    } catch (e) {
      if (!(await api.hubState()).connected) {
        onAuthExpired?.();
        return;
      }
      toastError(e, "保存团队飞书配置失败");
    } finally {
      setBusy(false);
    }
  };

  const clearAll = async () => {
    const ok = await confirmDialog(
      "清空团队飞书配置",
      <p>
        将从 Hub 数据库中删除团队版飞书的 App ID、App Secret、Verification Token 与 Encrypt Key，团队飞书回调与 OAuth 将恢复为未配置状态。成员本机已绑定的个人版飞书不受影响。
      </p>,
      { okText: "确认清空", danger: true },
    );
    if (!ok) return;
    setBusy(true);
    try {
      const res = await api.hub<{ ok: boolean; config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>(
        "DELETE",
        "/api/feishu/config",
      );
      setCfg(res.config);
      setCaps(res.capabilities);
      setAppId("");
      setAppSecret("");
      setVerificationToken("");
      setEncryptKey("");
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
      toast("已清空团队飞书配置", "Hub 已恢复未配置状态", "info");
    } catch (e) {
      toastError(e, "清空配置失败");
    } finally {
      setBusy(false);
    }
  };

  if (!hub?.connected) {
    return (
      <Group
        title="团队版飞书（DevPulse Hub）"
        note="连接团队中心后，管理员可直接在 DevPulse 内配置团队飞书凭证（加密存入 Hub 数据库，不依赖环境变量），并在此获取回调地址填回飞书开放平台。"
      >
        <Row label="中心状态" desc="当前为单人模式（未连接团队中心）">
          <span className="dot dot-n" />
          <span>单人直连</span>
          <button className="btn small" onClick={() => actions.go({ kind: "team" })}>
            前往团队页
          </button>
        </Row>
      </Group>
    );
  }

  const isAdmin = hub.user?.role === "admin";
  const baseUrl = (hub.url ?? "").trim().replace(/\/+$/, "");
  const callbackPath = cfg?.callback_path ?? caps?.callback_path ?? "/api/feishu/events/callback";
  const eventCallbackUrl = baseUrl ? `${baseUrl}${callbackPath}` : callbackPath;
  const needsPublicHttpsHint = isLocalOrHttpUrl(baseUrl);
  const configured = caps?.mode === "configured";
  const hasAnyConfig = Boolean(
    cfg && (cfg.app_id || cfg.has_app_secret || cfg.has_verification_token || cfg.has_encrypt_key),
  );
  const dirty =
    Boolean(cfg) &&
    (appId.trim() !== (cfg?.app_id ?? "") ||
      appSecret.trim().length > 0 ||
      verificationToken.trim().length > 0 ||
      encryptKey.trim().length > 0);

  return (
    <>
      <Group
        title="团队版飞书配置（DevPulse Hub）"
        note={
          cfg
            ? `App Secret、Verification Token 与 Encrypt Key 在 Hub 端以 Encrypt-then-MAC 加密存入 Hub 数据库（${cfg.storage_backend}），不再依赖环境变量，保存后立即生效、绝不回显明文。`
            : "团队中心统一管理团队版飞书应用凭证与事件回调，所有配置加密保存在 Hub 数据库中，不再依赖环境变量。"
        }
      >
        <Row
          label="当前状态"
          desc={
            cfg?.updated_at
              ? `最近更新：${timeAgo(cfg.updated_at)}${cfg.updated_by_name ? ` · 操作人：${cfg.updated_by_name}` : ""}`
              : `已连接中心：${baseUrl || "—"}`
          }
        >
          <span className={"dot " + (configured ? "dot-ok" : "dot-n")} />
          <span>{loading ? "加载中…" : configured ? "已配置团队飞书" : "尚未配置"}</span>
          <button className="btn icon mini ghost" title="刷新状态" disabled={loading} onClick={load}>
            <Icon name="refresh" size={13} />
          </button>
        </Row>

        {loadErr && (
          <Row label="读取异常">
            <span className="small bad">{loadErr}</span>
          </Row>
        )}

        {legacyHub && (
          <Row
            stack
            label="需要升级 Hub"
            desc="当前连接的 devpulse-hub 版本不支持在线飞书配置接口（/api/feishu/config），请更新并重启团队中心容器或二进制。"
          >
            <span className="pill team-st-warn">Hub 版本较旧</span>
          </Row>
        )}

        <Row label="配置摘要">
          <div className="feishu-status-pills">
            <span className={"pill " + (caps?.app_id_configured ? "team-st-ok" : "team-st-muted")}>
              App ID：{caps?.app_id_configured ? "已填" : "未填"}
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

        <Row
          stack
          label="事件订阅回调地址（填飞书开放平台）"
          desc="复制到飞书开放平台「事件与回调 → 事件配置 → 请求地址」（支持 url_verification 挑战、Token 校验与 X-Lark-Signature 验签）"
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
              提示：当前 Hub 地址为局域网或 HTTP；飞书开放平台要求事件回调地址公网 HTTPS 可达。若前置了域名反代，请将域名替换为公网 HTTPS 地址，路径保持 <code>{callbackPath}</code> 不变。
            </small>
          )}
        </Row>

        <Row
          label="OAuth 重定向参考地址"
          desc="填到飞书开放平台「安全设置 → 重定向 URL」（客户端本地 OAuth 回跳默认端口 17879）"
        >
          <code className="clip feishu-uri" title={DEFAULT_OAUTH_REDIRECT}>{DEFAULT_OAUTH_REDIRECT}</code>
          <button
            type="button"
            className="btn small"
            onClick={() => copy(DEFAULT_OAUTH_REDIRECT, "OAuth 重定向 URL")}
          >
            <Icon name="copy" size={13} />复制
          </button>
        </Row>

        {isAdmin && cfg && !legacyHub && (
          <>
            <Row
              stack
              label="App ID"
              desc="飞书开放平台「凭证与基础信息」中的 App ID（例如 cli_xxxxxxxx）"
            >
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
              desc={
                cfg.has_app_secret
                  ? "已加密存入 Hub 数据库（绝不回显明文；留空保持不变，填入新值将加密覆盖）"
                  : "飞书开放平台「凭证与基础信息」中的 App Secret"
              }
            >
              <div className="feishu-secret-row">
                <input
                  className="input"
                  type="password"
                  aria-label="团队飞书 App Secret"
                  autoComplete="off"
                  value={appSecret}
                  onChange={(e) => setAppSecret(e.target.value)}
                  placeholder={cfg.has_app_secret ? "••••••••••••（已安全存储于 Hub 数据库）" : "粘贴 App Secret"}
                />
                {cfg.has_app_secret && (
                  <button
                    type="button"
                    className="link danger"
                    disabled={busy}
                    onClick={() => save("app_secret")}
                  >
                    清除
                  </button>
                )}
              </div>
            </Row>

            <Row
              stack
              label="Verification Token"
              desc={
                cfg.has_verification_token
                  ? "已加密存入 Hub 数据库（留空保持不变，填入新值将加密覆盖）"
                  : "飞书开放平台「事件与回调 → 加密策略」中的 Verification Token（校验事件来源）"
              }
            >
              <div className="feishu-secret-row">
                <input
                  className="input"
                  type="password"
                  aria-label="团队飞书 Verification Token"
                  autoComplete="off"
                  value={verificationToken}
                  onChange={(e) => setVerificationToken(e.target.value)}
                  placeholder={
                    cfg.has_verification_token
                      ? "••••••••••••（已安全存储于 Hub 数据库）"
                      : "粘贴 Verification Token"
                  }
                />
                {cfg.has_verification_token && (
                  <button
                    type="button"
                    className="link danger"
                    disabled={busy}
                    onClick={() => save("verification_token")}
                  >
                    清除
                  </button>
                )}
              </div>
            </Row>

            <Row
              stack
              label="Encrypt Key"
              desc={
                cfg.has_encrypt_key
                  ? "已加密存入 Hub 数据库，Hub 已强制校验 X-Lark-Signature（留空保持不变，填入新值将加密覆盖）"
                  : "飞书开放平台「事件与回调 → 加密策略」中的 Encrypt Key（配置后强制开启回调签名校验）"
              }
            >
              <div className="feishu-secret-row">
                <input
                  className="input"
                  type="password"
                  aria-label="团队飞书 Encrypt Key"
                  autoComplete="off"
                  value={encryptKey}
                  onChange={(e) => setEncryptKey(e.target.value)}
                  placeholder={
                    cfg.has_encrypt_key
                      ? "••••••••••••（已安全存储于 Hub 数据库）"
                      : "粘贴 Encrypt Key（可选，推荐开启验签）"
                  }
                />
                {cfg.has_encrypt_key && (
                  <button
                    type="button"
                    className="link danger"
                    disabled={busy}
                    onClick={() => save("encrypt_key")}
                  >
                    清除
                  </button>
                )}
              </div>
            </Row>

            <Row label="保存配置" desc="保存后 Hub 立即生效，无需重启服务或配置环境变量">
              {hasAnyConfig && (
                <button type="button" className="link danger" disabled={busy} onClick={clearAll}>
                  清空全部
                </button>
              )}
              <button
                type="button"
                className="btn small primary"
                disabled={busy || !dirty}
                onClick={() => save()}
              >
                {busy ? "保存中…" : "保存团队飞书配置"}
              </button>
            </Row>
          </>
        )}

        {!isAdmin && (
          <Row
            label="管理权限"
            desc="当前账号为普通成员；如需配置或修改团队飞书凭证，请联系团队管理员在「团队 → 飞书配置」或「设置 → 飞书文档」中操作。"
          >
            <span className="pill">仅管理员可编辑</span>
          </Row>
        )}

        <Row label="飞书开放平台团队配置步骤" desc="先在上方保存 Verification Token / Encrypt Key，再到飞书填写回调地址">
          <button
            type="button"
            className="btn small"
            aria-expanded={showGuide}
            onClick={() => setShowGuide(!showGuide)}
          >
            {showGuide ? "收起" : "查看步骤"}
          </button>
        </Row>
        {showGuide && (
          <div className="feishu-guide">
            <ol>
              <li>
                登录{" "}
                <button
                  type="button"
                  className="link"
                  onClick={() => openUrl("https://open.feishu.cn/app").catch(() => {})}
                >
                  飞书开放平台
                </button>{" "}
                → 创建或打开团队企业自建应用 → 在「凭证与基础信息」复制 <b>App ID</b> 与 <b>App Secret</b> 填到上方。
              </li>
              <li>
                进入「事件与回调 → 加密策略」→ 复制 <b>Verification Token</b> 与 <b>Encrypt Key</b> 填到上方，点击 <b>保存团队飞书配置</b>（Hub 加密落库并即时生效）。
              </li>
              <li>
                进入「事件与回调 → 事件配置」→ 请求方式选「将事件发送至开发者服务器」→ 将上方回调地址 <code>{eventCallbackUrl}</code> 填入「请求地址」并保存验证。
              </li>
              <li>
                进入「安全设置 → 重定向 URL」添加 <code>{DEFAULT_OAUTH_REDIRECT}</code>，并在「权限管理」开通文档/多维表/表格/知识库只读权限后发布版本即可生效。
              </li>
            </ol>
          </div>
        )}
      </Group>
    </>
  );
}
