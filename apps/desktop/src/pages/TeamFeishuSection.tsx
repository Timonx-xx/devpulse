import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  timeAgo,
  type BotConnectionState,
  type BotStatusSnapshot,
  type FeishuBrand,
  type FeishuManualSetupGuide,
  type FeishuRegistrationView,
  type HubFeishuCapabilities,
  type HubFeishuConfigView,
  type HubFeishuDispatchSummary,
  type HubFeishuMemberBinding,
  type HubFeishuOAuthStart,
  type HubFeishuPairCode,
  type HubState,
} from "../api";
import { actions, activeTeamOf, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { FeishuBindGuide } from "../components/FeishuBindGuide";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";

const DEFAULT_OAUTH_REDIRECT = "http://127.0.0.1:17879/feishu/oauth/callback";

const BOT_STATE_LABEL: Record<BotConnectionState, { text: string; dot: string }> = {
  connected: { text: "中心长连接已在线", dot: "dot-ok" },
  connecting: { text: "正在建立中心长连接…", dot: "dot-warn" },
  reconnecting: { text: "中心长连接重连中…", dot: "dot-warn" },
  not_ready: { text: "待应用发布或开启长连接", dot: "dot-warn" },
  unauthorized: { text: "凭据无效，已停止重试", dot: "dot-bad" },
  failed: { text: "连接失败，等待重试", dot: "dot-bad" },
  disconnected: { text: "未启动", dot: "dot-n" },
};

const BRAND_OPTIONS = [
  { value: "feishu", label: "飞书（国内版）" },
  { value: "lark", label: "Lark（国际版）" },
];

const DISPATCH_STATUS_LABEL: Record<string, string> = {
  queued: "待领取",
  running: "执行中",
  awaiting_confirm: "待确认执行",
  completed: "已完成",
  failed: "失败",
  interrupted: "已停止",
  cancelled: "已取消",
};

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
  spaceId: externalSpaceId,
  onAuthExpired,
}: {
  hub?: HubState | null;
  spaceId?: string | null;
  onAuthExpired?: () => void;
}) {
  const activeTeam = useStore(activeTeamOf);
  const spaceId = externalSpaceId ?? externalHub?.space_id ?? activeTeam?.space_id ?? null;
  const [hub, setHub] = useState<HubState | null>(externalHub ?? null);
  const [caps, setCaps] = useState<HubFeishuCapabilities | null>(null);
  const [cfg, setCfg] = useState<HubFeishuConfigView | null>(null);
  const [myBinding, setMyBinding] = useState<HubFeishuMemberBinding | null>(null);
  const [pairCode, setPairCode] = useState<HubFeishuPairCode | null>(null);
  const [oauthFlow, setOauthFlow] = useState<HubFeishuOAuthStart | null>(null);
  const [manualOAuthCode, setManualOAuthCode] = useState("");
  const [memberBusy, setMemberBusy] = useState(false);
  const [loading, setLoading] = useState(true);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const [legacyHub, setLegacyHub] = useState(false);

  const [appId, setAppId] = useState("");
  const [appSecret, setAppSecret] = useState("");
  const [verificationToken, setVerificationToken] = useState("");
  const [encryptKey, setEncryptKey] = useState("");
  const [wsEnabled, setWsEnabled] = useState(false);
  const [brand, setBrand] = useState<FeishuBrand>("feishu");
  const [botStatus, setBotStatus] = useState<BotStatusSnapshot | null>(null);
  const [manualGuide, setManualGuide] = useState<FeishuManualSetupGuide | null>(null);
  const [dispatches, setDispatches] = useState<HubFeishuDispatchSummary[]>([]);
  const [qrAppName, setQrAppName] = useState("DevPulse 团队派活助手");
  const [qr, setQr] = useState<FeishuRegistrationView | null>(null);
  const [qrStatusText, setQrStatusText] = useState("");
  const [justBound, setJustBound] = useState(false);
  const [busy, setBusy] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [showGuide, setShowGuide] = useState(false);
  const pollTimer = useRef<number | null>(null);

  const clearPoll = () => {
    if (pollTimer.current !== null) {
      window.clearTimeout(pollTimer.current);
      pollTimer.current = null;
    }
  };

  const loadBotStatus = async () => {
    try {
      const st = await api.hub<{
        status: BotStatusSnapshot;
        ws_enabled: boolean;
        brand: FeishuBrand;
        manual_guide?: FeishuManualSetupGuide;
        dispatches?: HubFeishuDispatchSummary[];
      }>("GET", "/api/feishu/bot/status", undefined, spaceId);
      setBotStatus(st.status);
      setManualGuide(st.manual_guide ?? null);
      setDispatches(st.dispatches ?? []);
    } catch {
      setBotStatus(null);
      setDispatches([]);
    }
  };

  const loadMyBinding = async () => {
    try {
      const res = await api.hub<{
        binding: HubFeishuMemberBinding | null;
        pending_pair?: HubFeishuPairCode | null;
        capabilities?: HubFeishuCapabilities;
      }>("GET", "/api/feishu/oauth/binding", undefined, spaceId);
      setMyBinding(res.binding ?? null);
      if (res.binding) {
        setPairCode(null);
      } else if (res.pending_pair) {
        setPairCode(res.pending_pair);
      }
    } catch {
      setMyBinding(null);
    }
  };

  const load = async () => {
    setLoading(true);
    setLoadErr(null);
    setLegacyHub(false);
    try {
      const h = externalHub ?? (await api.hubState(spaceId));
      setHub(h);
      if (!h.connected) {
        setCaps(null);
        setCfg(null);
        setMyBinding(null);
        setPairCode(null);
        setBotStatus(null);
        setDispatches([]);
        return;
      }
      const isAdmin = h.user?.role === "admin";
      if (isAdmin) {
        try {
          const res = await api.hub<{ config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>(
            "GET",
            "/api/feishu/config",
            undefined,
            spaceId,
          );
          setCfg(res.config);
          setCaps(res.capabilities);
          setAppId(res.config.app_id ?? "");
          setWsEnabled(!!res.config.ws_enabled);
          setBrand((res.config.brand as FeishuBrand) || "feishu");
          await Promise.all([loadBotStatus(), loadMyBinding()]);
          return;
        } catch (e) {
          const msg = errText(e);
          if (msg.includes("404") || msg.includes("Not Found")) {
            setLegacyHub(true);
          } else {
            if (!(await api.hubState(spaceId)).connected) {
              onAuthExpired?.();
              return;
            }
            setLoadErr(msg);
          }
        }
      }
      const capRes = await api.hub<{ feishu: HubFeishuCapabilities }>("GET", "/api/feishu/capabilities", undefined, spaceId);
      setCaps(capRes.feishu);
      setCfg(null);
      setWsEnabled(!!capRes.feishu.ws_enabled);
      setBrand((capRes.feishu.brand as FeishuBrand) || "feishu");
      await Promise.all([loadBotStatus(), loadMyBinding()]);
    } catch (e) {
      if (!(await api.hubState(spaceId)).connected) {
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
    const unOAuth = listen<{
      space_id: string;
      ok: boolean;
      binding?: HubFeishuMemberBinding;
      error?: string;
    }>("dp-hub-feishu-oauth", (ev) => {
      if (spaceId && ev.payload.space_id !== spaceId) return;
      setOauthFlow(null);
      setManualOAuthCode("");
      if (ev.payload.ok) {
        if (ev.payload.binding) setMyBinding(ev.payload.binding);
        setPairCode(null);
        toast(
          "团队飞书身份绑定成功",
          ev.payload.binding?.feishu_name ? `已绑定：${ev.payload.binding.feishu_name}` : undefined,
          "success",
        );
        window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
        loadMyBinding();
      } else {
        toast("飞书 OAuth 授权未完成", ev.payload.error ?? "", "error");
      }
    });
    const unHub = onHubEvent((ev) => {
      if (!spaceId || ev.space_id !== spaceId) return;
      if (ev.kind === "event" && ev.event?.kind === "feishu_binding_updated") {
        setPairCode(null);
        toast("团队飞书身份绑定成功", ev.event.body ?? undefined, "success");
        window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
        loadMyBinding();
      } else if (ev.kind === "signal" && ev.topic === "contacts.updated") {
        loadMyBinding();
      }
    });
    return () => {
      clearPoll();
      api.hubFeishuOAuthCancel().catch(() => {});
      window.removeEventListener("dp-hub-feishu-updated", onUpdated);
      unOAuth.then((f) => f());
      unHub.then((f) => f());
    };
  }, [spaceId, externalHub?.connected, externalHub?.url, externalHub?.user?.role]);

  const startMemberOAuth = async () => {
    setMemberBusy(true);
    try {
      const flow = await api.hubFeishuOAuthStart(spaceId);
      setOauthFlow(flow);
      await openUrl(flow.authorize_url).catch(() => {});
      toast("已在浏览器打开飞书授权页", "可手机飞书扫码或直接同意，完成后自动回跳 DevPulse", "info");
    } catch (e) {
      toastError(e, "发起团队飞书 OAuth 授权失败");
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
    try {
      const binding = await api.hubFeishuOAuthComplete(manualOAuthCode, spaceId, oauthFlow?.state ?? null);
      setMyBinding(binding);
      setOauthFlow(null);
      setManualOAuthCode("");
      setPairCode(null);
      toast("团队飞书身份绑定成功", binding.feishu_name, "success");
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
    } catch (e) {
      toastError(e, "提交飞书授权码失败");
    } finally {
      setMemberBusy(false);
    }
  };

  const startMemberPairCode = async () => {
    setMemberBusy(true);
    try {
      const res = await api.hub<HubFeishuPairCode>("POST", "/api/feishu/binding/pair/start", {}, spaceId);
      setPairCode(res);
      toast("已生成 6 位团队绑定码", `请在飞书单聊团队机器人发送：${res.command_hint}`, "success");
    } catch (e) {
      const msg = errText(e);
      if (msg.includes("404") || msg.includes("Not Found")) {
        toast("当前 Hub 版本暂不支持口令绑定", "请管理员升级并重启 devpulse-hub，或改用上方 OAuth 授权绑定", "warn");
      } else {
        toastError(e, "生成团队绑定码失败");
      }
    } finally {
      setMemberBusy(false);
    }
  };

  const unbindMyFeishu = async () => {
    const ok = await confirmDialog(
      "解除本人团队飞书绑定",
      <p>
        解绑后，你将无法通过 @团队机器人 派活到本机，认领飞书待认领池任务时也不会自动回写你的负责人身份；随时可重新绑定。
      </p>,
      { okText: "确认解绑", danger: true },
    );
    if (!ok) return;
    setMemberBusy(true);
    try {
      await api.hub("DELETE", "/api/feishu/oauth/binding", undefined, spaceId);
      setMyBinding(null);
      setPairCode(null);
      setOauthFlow(null);
      toast("已解除团队飞书身份绑定", undefined, "info");
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
    } catch (e) {
      toastError(e, "解绑飞书身份失败");
    } finally {
      setMemberBusy(false);
    }
  };

  const scheduleQrPoll = (sessionId: string, secs: number) => {
    clearPoll();
    pollTimer.current = window.setTimeout(async () => {
      try {
        const res = await api.hub<{
          status: string;
          interval_secs?: number;
          message?: string;
          config?: HubFeishuConfigView;
          capabilities?: HubFeishuCapabilities;
        }>("POST", "/api/feishu/bot/register/poll", { session_id: sessionId }, spaceId);
        if (res.status === "pending") {
          setQrStatusText("等待手机飞书扫码确认创建团队自建应用…");
          scheduleQrPoll(sessionId, res.interval_secs ?? 5);
        } else if (res.status === "completed") {
          setQr(null);
          setQrStatusText("");
          setJustBound(true);
          toast("团队扫码建应用成功", res.message ?? "Hub 已加密保存并启动中心长连接", "success");
          window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
          await load();
          clearPoll();
          pollTimer.current = window.setTimeout(() => {
            loadBotStatus();
          }, 2500);
        } else {
          setQr(null);
          setQrStatusText("");
          toast("团队扫码未完成", res.message ?? res.status, res.status === "denied" ? "info" : "warn");
        }
      } catch (e) {
        setQr(null);
        setQrStatusText("");
        toastError(e, "轮询团队扫码状态失败");
      }
    }, Math.max(2, secs) * 1000);
  };

  const beginHubQr = async () => {
    setBusy(true);
    try {
      const res = await api.hub<{ registration: FeishuRegistrationView }>(
        "POST",
        "/api/feishu/bot/register/begin",
        { brand, name: qrAppName },
        spaceId,
      );
      setQr(res.registration);
      setQrStatusText("请用管理员手机飞书扫码，一步创建团队自建应用并自动启动 Hub 中心长连接");
      scheduleQrPoll(res.registration.session_id, res.registration.interval_secs);
    } catch (e) {
      toastError(e, "获取团队扫码建应用二维码失败");
    } finally {
      setBusy(false);
    }
  };

  const cancelHubQr = async () => {
    clearPoll();
    setQr(null);
    setQrStatusText("");
    await api.hub("POST", "/api/feishu/bot/register/cancel", undefined, spaceId).catch(() => {});
  };

  const reconnectHubWs = async () => {
    setBusy(true);
    try {
      const res = await api.hub<{ status: BotStatusSnapshot }>("POST", "/api/feishu/bot/reconnect", undefined, spaceId);
      setBotStatus(res.status);
      toast("已触发中心长连接重连", "Hub 正在重新握手飞书长连接", "info");
    } catch (e) {
      toastError(e, "触发重连失败");
    } finally {
      setBusy(false);
    }
  };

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
            ws_enabled: wsEnabled,
            brand,
          };

      const res = await api.hub<{ ok: boolean; config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>(
        "PUT",
        "/api/feishu/config",
        payload,
        spaceId,
      );
      setCfg(res.config);
      setCaps(res.capabilities);
      setAppId(res.config.app_id ?? "");
      setWsEnabled(!!res.config.ws_enabled);
      setBrand((res.config.brand as FeishuBrand) || "feishu");
      await loadBotStatus();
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
      if (!(await api.hubState(spaceId)).connected) {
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
        undefined,
        spaceId,
      );
      setCfg(res.config);
      setCaps(res.capabilities);
      setAppId("");
      setAppSecret("");
      setVerificationToken("");
      setEncryptKey("");
      setJustBound(false);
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
          <button className="btn small" onClick={() => actions.go({ kind: "team", connect: true })}>
            连接团队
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
      encryptKey.trim().length > 0 ||
      wsEnabled !== Boolean(cfg?.ws_enabled) ||
      brand !== ((cfg?.brand as FeishuBrand) || "feishu"));
  const wsMeta = BOT_STATE_LABEL[botStatus?.state ?? "disconnected"] ?? BOT_STATE_LABEL.disconnected;

  return (
    <>
      <Group
        title="我的团队飞书身份（本人 open_id）"
        note="绑定本人飞书 open_id 后，可在飞书单聊或群里 @团队机器人 派活到本机隔离工作区；认领飞书待认领池任务时也会自动回写你为多维表负责人。"
      >
        <Row
          label="绑定状态"
          desc={
            myBinding
              ? `open_id：${myBinding.open_id} · 绑定于 ${timeAgo(myBinding.bound_at)}`
              : caps?.oauth_configured
                ? "尚未绑定；请通过下方飞书扫码 / OAuth 或团队机器人单聊口令自助绑定"
                : "团队管理员尚未配置团队飞书应用，配置完成后即可在此自助绑定"
          }
        >
          {myBinding ? (
            <>
              <span className="dot dot-ok" />
              <b>{myBinding.feishu_name}</b>
              <button
                type="button"
                className="link danger"
                disabled={memberBusy}
                onClick={unbindMyFeishu}
              >
                解绑
              </button>
            </>
          ) : (
            <>
              <span className="dot dot-n" />
              <span>未绑定</span>
            </>
          )}
          <button
            type="button"
            className="btn icon mini ghost"
            title="刷新绑定状态"
            disabled={loading || memberBusy}
            onClick={loadMyBinding}
          >
            <Icon name="refresh" size={13} />
          </button>
        </Row>

        {caps?.oauth_configured && (
          <>
            <Row
              stack
              label="方式一：团队机器人单聊绑定码（推荐 · 免配回调地址）"
              desc="生成 6 位一次性绑定码（10 分钟有效），打开飞书单聊团队机器人发送即可自动绑定本人 open_id"
            >
              <div className="feishu-secret-row">
                <button
                  type="button"
                  className="btn small primary"
                  disabled={memberBusy}
                  onClick={startMemberPairCode}
                >
                  {pairCode ? "重新生成 6 位绑定码" : myBinding ? "生成绑定码（换绑）" : "生成 6 位绑定码"}
                </button>
                {pairCode && (
                  <>
                    <code className="feishu-uri" title={pairCode.command_hint}>{pairCode.command_hint}</code>
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => copy(pairCode.command_hint, "团队飞书绑定口令")}
                    >
                      <Icon name="copy" size={13} />复制口令
                    </button>
                  </>
                )}
              </div>
              {pairCode && (
                <small className="muted">
                  请打开飞书单聊机器人「<b>{botStatus?.bot_name || pairCode.bot_name || "团队机器人"}</b>」并发送{" "}
                  <code>{pairCode.command_hint}</code>；机器人确认后此处会自动更新为已绑定。
                  {botStatus && botStatus.state !== "connected" && (
                    <>（当前中心长连接未在线，若机器人无响应请联系管理员检查长连接或改用下方 OAuth 绑定）</>
                  )}
                </small>
              )}
            </Row>

            <Row
              stack
              label="方式二：飞书扫码 / OAuth 授权绑定"
              desc="在浏览器打开飞书官方授权页（支持手机飞书扫码登录或直接同意），完成后自动回跳本机并绑定 open_id"
            >
              <div className="feishu-secret-row">
                {!oauthFlow ? (
                  <button
                    type="button"
                    className="btn small"
                    disabled={memberBusy}
                    onClick={startMemberOAuth}
                  >
                    <Icon name="external" size={13} />
                    {myBinding ? "重新 OAuth 扫码绑定" : "飞书扫码 / OAuth 绑定"}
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
                      onClick={() => copy(oauthFlow.authorize_url, "飞书 OAuth 授权链接")}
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
                <>
                  <div className="feishu-secret-row" style={{ marginTop: 6 }}>
                    <input
                      className="input"
                      aria-label="飞书 OAuth 回调链接或授权码"
                      value={manualOAuthCode}
                      onChange={(e) => setManualOAuthCode(e.target.value)}
                      placeholder="若浏览器未自动回跳，可粘贴完整回调 URL 或 code 授权码"
                    />
                    <button
                      type="button"
                      className="btn small primary"
                      disabled={memberBusy || !manualOAuthCode.trim()}
                      onClick={completeMemberOAuthManual}
                    >
                      提交授权码
                    </button>
                  </div>
                  <small className="muted">
                    提示：使用 OAuth 需管理员在飞书开放平台「安全设置 → 重定向 URL」添加{" "}
                    <code>{oauthFlow.redirect_uri}</code>；如未配置可直接使用上方「6 位绑定码」。
                  </small>
                </>
              )}
            </Row>
          </>
        )}
      </Group>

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

        <Row
          label="中心长连接状态"
          desc={
            botStatus?.reason
              ? botStatus.reason
              : botStatus?.bot_name
                ? `机器人：${botStatus.bot_name} · 已收事件 ${botStatus.events_received} 条${botStatus.connected_at ? ` · 连接于 ${timeAgo(botStatus.connected_at)}` : ""}`
                : "扫码创建团队应用并开启开关后，Hub 自动建立中心长连接，支持群内提单与派活"
          }
        >
          <span className={"dot " + wsMeta.dot} />
          <span>{wsMeta.text}</span>
          {isAdmin && caps?.ws_enabled && (
            <button type="button" className="btn small" disabled={busy} onClick={reconnectHubWs}>
              <Icon name="refresh" size={13} />重连
            </button>
          )}
        </Row>

        {isAdmin && cfg && !legacyHub && (
          <>
            <label className="fr">
              <div className="fr-t">
                启用团队飞书中心长连接
                <small>开启后 Hub 实时接收群内提单与派活，无需配置公网域名或回调加密</small>
              </div>
              <input
                type="checkbox"
                className="switch"
                disabled={busy}
                checked={wsEnabled}
                onChange={async (e) => {
                  const nextVal = e.target.checked;
                  setWsEnabled(nextVal);
                  setBusy(true);
                  try {
                    const res = await api.hub<{ config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>(
                      "PUT",
                      "/api/feishu/config",
                      { ws_enabled: nextVal, brand },
                      spaceId,
                    );
                    setCfg(res.config);
                    setCaps(res.capabilities);
                    window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
                    await loadBotStatus();
                    toast(nextVal ? "已启用团队飞书连接" : "已关闭团队飞书连接", undefined, "success");
                  } catch (err) {
                    setWsEnabled(!nextVal);
                    toastError(err, "切换团队飞书开关失败");
                  } finally {
                    setBusy(false);
                  }
                }}
              />
            </label>

            <Row
              stack
              label="扫码创建并绑定团队应用（推荐）"
              desc="管理员用手机飞书扫码一步建应用、自动开通长连接权限并加密存入 Hub"
            >
              <div className="feishu-secret-row">
                <input
                  className="input"
                  aria-label="团队扫码应用名称"
                  value={qrAppName}
                  onChange={(e) => setQrAppName(e.target.value)}
                  placeholder="DevPulse 团队助手"
                  disabled={!!qr}
                />
                <Select
                  label="团队飞书平台"
                  value={brand}
                  onChange={(v) => setBrand(v as FeishuBrand)}
                  options={BRAND_OPTIONS}
                />
                {!qr ? (
                  <button type="button" className="btn small primary" disabled={busy} onClick={beginHubQr}>
                    扫码创建并绑定
                  </button>
                ) : (
                  <button type="button" className="btn small" onClick={cancelHubQr}>
                    取消扫码
                  </button>
                )}
              </div>
              {qr && (
                <div className="feishu-qr-box">
                  <div
                    className="feishu-qr-svg"
                    aria-label="团队飞书扫码创建应用二维码"
                    dangerouslySetInnerHTML={{ __html: qr.qr_svg }}
                  />
                  <div className="feishu-qr-meta">
                    <b>{qrStatusText || "等待管理员扫码…"}</b>
                    <p className="muted small">
                      扫码后 App Secret 将由 Hub 加密落库并自动上线中心长连接；扫码应用默认可用范围仅创建者，绑定后请按页面下一步清单在开放平台放开可用范围并发布版本。
                    </p>
                    <div className="feishu-secret-row">
                      <button type="button" className="btn small" onClick={() => openUrl(qr.qr_url).catch(() => {})}>
                        <Icon name="external" size={13} />浏览器打开
                      </button>
                      <button type="button" className="btn small" onClick={() => copy(qr.qr_url, "团队扫码注册链接")}>
                        <Icon name="copy" size={13} />复制链接
                      </button>
                    </div>
                  </div>
                </div>
              )}
            </Row>
          </>
        )}

        <FeishuBindGuide
          scope="team"
          brand={brand}
          appId={cfg?.app_id ?? appId}
          botName={botStatus?.bot_name || qrAppName}
          bound={Boolean((cfg?.app_id && cfg?.has_app_secret) || configured)}
          justBound={justBound}
          isAdmin={isAdmin}
          status={botStatus}
          onCopy={copy}
        />

        {!isAdmin && (
          <Row
            label="管理权限"
            desc="当前账号为普通成员；如需扫码建应用或修改团队飞书绑定，请联系团队管理员操作。"
          >
            <span className="pill">仅管理员可编辑</span>
          </Row>
        )}

        <Row
          label="高级设置（App ID / Secret / 回调 / 令牌）"
          desc="手动配置企业应用凭证、HTTP 回调地址、Verification Token、Encrypt Key 与派活记录时展开"
        >
          <button
            type="button"
            className="btn small"
            aria-expanded={showAdvanced}
            onClick={() => setShowAdvanced((v) => !v)}
          >
            {showAdvanced ? "收起高级设置" : "展开高级设置"}
          </button>
        </Row>

        {showAdvanced && (
          <>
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

            {dispatches.length > 0 && (
              <Row stack label="最近团队飞书派活记录" desc="任务在目标成员本机隔离工作区执行，Hub 仅同步卡片回传">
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

            {manualGuide && isAdmin && (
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
              label="HTTP 事件订阅回调地址（可选备用）"
              desc="复制到飞书开放平台「事件与回调 → 事件配置 → 请求地址」"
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
                  提示：当前 Hub 地址为局域网或 HTTP；如启用 HTTP 回调，请替换为公网 HTTPS 域名并保留路径 <code>{callbackPath}</code>。
                </small>
              )}
            </Row>

            <Row
              label="OAuth 重定向参考地址"
              desc="填到飞书开放平台「安全设置 → 重定向 URL」"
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
                  desc={cfg.has_app_secret ? "已加密存入 Hub 数据库（留空保持不变）" : "粘贴 App Secret"}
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
                      <button type="button" className="link danger" disabled={busy} onClick={() => save("app_secret")}>
                        清除
                      </button>
                    )}
                  </div>
                </Row>

                <Row
                  stack
                  label="Verification Token"
                  desc={cfg.has_verification_token ? "已加密存入 Hub 数据库（留空保持不变）" : "事件与回调中的 Verification Token"}
                >
                  <div className="feishu-secret-row">
                    <input
                      className="input"
                      type="password"
                      aria-label="团队飞书 Verification Token"
                      autoComplete="off"
                      value={verificationToken}
                      onChange={(e) => setVerificationToken(e.target.value)}
                      placeholder={cfg.has_verification_token ? "••••••••••••（已安全存储于 Hub 数据库）" : "粘贴 Verification Token"}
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
                  desc={cfg.has_encrypt_key ? "已加密存入 Hub 数据库，已强制校验签名" : "事件与回调中的 Encrypt Key（可选）"}
                >
                  <div className="feishu-secret-row">
                    <input
                      className="input"
                      type="password"
                      aria-label="团队飞书 Encrypt Key"
                      autoComplete="off"
                      value={encryptKey}
                      onChange={(e) => setEncryptKey(e.target.value)}
                      placeholder={cfg.has_encrypt_key ? "••••••••••••（已安全存储于 Hub 数据库）" : "粘贴 Encrypt Key（可选）"}
                    />
                    {cfg.has_encrypt_key && (
                      <button type="button" className="link danger" disabled={busy} onClick={() => save("encrypt_key")}>
                        清除
                      </button>
                    )}
                  </div>
                </Row>

                <Row label="保存高级配置" desc="保存后 Hub 立即生效，无需重启服务">
                  {hasAnyConfig && (
                    <button type="button" className="link danger" disabled={busy} onClick={clearAll}>
                      清空全部
                    </button>
                  )}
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
                  <li>在「安全设置 → 重定向 URL」添加 <code>{DEFAULT_OAUTH_REDIRECT}</code> 并发布版本生效。</li>
                </ol>
              </div>
            )}
          </>
        )}
      </Group>
    </>
  );
}
