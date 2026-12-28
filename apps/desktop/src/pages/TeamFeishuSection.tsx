import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  timeAgo,
  type BotStatusSnapshot,
  type FeishuBrand,
  type FeishuManualSetupGuide,
  type FeishuRegistrationView,
  type HubFeishuCapabilities,
  type HubFeishuConfigView,
  type HubFeishuDispatchSummary,
  type HubFeishuIdentityCheck,
  type HubFeishuMemberBinding,
  type HubFeishuOAuthStart,
  type HubFeishuPairCode,
  type HubState,
} from "../api";
import { actions, activeTeamOf, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import {
  DEFAULT_FEISHU_OAUTH_REDIRECT,
  FeishuBindGuide,
  feishuConsoleSecurityUrl,
  feishuConsoleVersionUrl,
} from "../components/FeishuBindGuide";
import { FeishuPipeline } from "../components/FeishuPipeline";
import { Icon } from "../components/Icon";
import { RawReason } from "../components/RawReason";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import {
  BOT_STATE_META,
  FEISHU_CONNECTING_TEXT,
  FEISHU_REMIND_ADMIN_TEXT,
  FEISHU_SLOW_TEXT,
  botProblemText,
  botRawReasons,
  humanizeFeishuText,
  isBotConnecting,
  useSlowConnect,
} from "../feishuText";

function formatClockTime(ms?: number | null): string | null {
  if (!ms || ms <= 0) return null;
  const d = new Date(ms);
  const pad = (n: number) => String(n).padStart(2, "0");
  return `${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}`;
}

export function formatRetryCountdown(nextRetryAt: number | null | undefined, nowMs: number): string | null {
  if (!nextRetryAt || nextRetryAt <= 0) return null;
  const remainSec = Math.ceil((nextRetryAt - nowMs) / 1000);
  if (remainSec <= 0) return "即将自动重试…";
  return `${remainSec} 秒后自动重试`;
}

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

export interface ClassifiedFeishuOAuthError {
  kind: "redirect_20029" | "scope" | "network" | "other";
  title: string;
  detail: string;
  raw: string;
}

/** 飞书浏览器授权失败分类：授权未开启（20029） / 机器人未对本人开放 / 网络异常；title 与 detail 不含内部机制词。 */
export function classifyFeishuOAuthError(rawInput: unknown): ClassifiedFeishuOAuthError {
  const raw = errText(rawInput);
  const low = raw.toLowerCase();
  if (
    low.includes("20029") ||
    low.includes("redirect_uri") ||
    low.includes("redirect url") ||
    raw.includes("重定向")
  ) {
    return {
      kind: "redirect_20029",
      title: "浏览器授权尚未开启",
      detail: "请直接用上方「绑定口令」发给机器人即可完成绑定（无需任何配置）。",
      raw,
    };
  }
  if (
    low.includes("20003") ||
    low.includes("20006") ||
    low.includes("20010") ||
    low.includes("20013") ||
    low.includes("20014") ||
    low.includes("20027") ||
    low.includes("20028") ||
    low.includes("20063") ||
    low.includes("99991672") ||
    low.includes("99991679") ||
    low.includes("access_denied") ||
    low.includes("no permission") ||
    low.includes("availability") ||
    low.includes("visible") ||
    raw.includes("可用范围") ||
    raw.includes("仅创建者") ||
    raw.includes("无权限")
  ) {
    return {
      kind: "scope",
      title: "机器人还没有对你开放",
      detail: "请管理员去飞书后台把「可用范围」改成全部成员或所在部门，并点「发布」，然后再试。",
      raw,
    };
  }
  if (
    low.includes("timeout") ||
    low.includes("timed out") ||
    low.includes("dns") ||
    low.includes("connect") ||
    low.includes("network") ||
    low.includes("tls") ||
    low.includes("reset") ||
    low.includes("502") ||
    low.includes("503") ||
    low.includes("504") ||
    raw.includes("网络") ||
    raw.includes("超时")
  ) {
    return {
      kind: "network",
      title: "网络异常导致授权失败",
      detail: "连接飞书或团队中心超时/中断，请检查本机网络与代理设置后重试，或改用绑定口令完成绑定。",
      raw,
    };
  }
  return {
    kind: "other",
    title: "飞书授权未完成",
    detail: "请重试，或直接用上方「绑定口令」完成绑定。",
    raw,
  };
}

function tailOfId(raw?: string | null, len = 4): string | null {
  const s = (raw ?? "").trim();
  if (!s) return null;
  if (s.length <= len) return s;
  return s.slice(-len);
}

/** 清洗飞书昵称：过滤空串、占位名「飞书个人用户」及原始 open_id，未拿到时不展示吓人报错文案。 */
function cleanFeishuDisplayName(raw?: string | null): string | null {
  const s = (raw ?? "").trim();
  if (!s || s === "飞书个人用户" || s.startsWith("ou_") || s.startsWith("飞书用户(ou_")) {
    return null;
  }
  return s;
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

/**
 * 团队飞书页，按角色隔离：
 * - 普通成员：机器人没就绪时只看等待卡；就绪后只看「绑定我的飞书」与收发测试，不渲染任何管理员配置与飞书后台链接；
 * - 管理员：本人绑定 + 团队机器人配置。未绑定时扫码创建，已绑定后展示机器人卡，替换与清空收进危险区。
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
  const [myIdentity, setMyIdentity] = useState<HubFeishuIdentityCheck | null>(null);
  const [pairCode, setPairCode] = useState<HubFeishuPairCode | null>(null);
  const [oauthFlow, setOauthFlow] = useState<HubFeishuOAuthStart | null>(null);
  const [oauthError, setOauthError] = useState<ClassifiedFeishuOAuthError | null>(null);
  const [manualOAuthCode, setManualOAuthCode] = useState("");
  const [showMemberOAuth, setShowMemberOAuth] = useState(false);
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
  const [displayNameDraft, setDisplayNameDraft] = useState("");
  const [editingDisplayName, setEditingDisplayName] = useState(false);
  const [botStatus, setBotStatus] = useState<BotStatusSnapshot | null>(null);
  const [manualGuide, setManualGuide] = useState<FeishuManualSetupGuide | null>(null);
  const [dispatches, setDispatches] = useState<HubFeishuDispatchSummary[]>([]);
  const [qrAppName, setQrAppName] = useState("DevPulse 团队派活助手");
  const [qr, setQr] = useState<FeishuRegistrationView | null>(null);
  const [qrStatusText, setQrStatusText] = useState("");
  const [justBound, setJustBound] = useState(false);
  const [replacingApp, setReplacingApp] = useState(false);
  const [showDanger, setShowDanger] = useState(false);
  const [busy, setBusy] = useState(false);
  const [nowTick, setNowTick] = useState(() => Date.now());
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
        identity?: HubFeishuIdentityCheck | null;
        pending_pair?: HubFeishuPairCode | null;
        capabilities?: HubFeishuCapabilities;
      }>("GET", "/api/feishu/oauth/binding", undefined, spaceId);
      setMyBinding(res.binding ?? null);
      setMyIdentity(res.identity ?? null);
      if (res.capabilities) {
        setCaps(res.capabilities);
      }
      if (res.binding) {
        setPairCode(null);
        setOauthError(null);
      } else if (res.pending_pair) {
        setPairCode(res.pending_pair);
      }
    } catch {
      setMyBinding(null);
    }
  };

  /** silent：等待管理员配置期间的后台刷新，不闪加载态、不因一次网络抖动报错。 */
  const load = async (silent = false) => {
    if (!silent) {
      setLoading(true);
      setLoadErr(null);
      setLegacyHub(false);
    }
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
          setDisplayNameDraft(res.config.app_display_name ?? "");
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
      setLoadErr(null);
      setCfg(null);
      setWsEnabled(!!capRes.feishu.ws_enabled);
      setBrand((capRes.feishu.brand as FeishuBrand) || "feishu");
      await Promise.all([loadBotStatus(), loadMyBinding()]);
    } catch (e) {
      if (!(await api.hubState(spaceId)).connected) {
        onAuthExpired?.();
        return;
      }
      if (!silent) setLoadErr(errText(e));
    } finally {
      if (!silent) setLoading(false);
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
        setOauthError(null);
        const boundName =
          cleanFeishuDisplayName(ev.payload.binding?.feishu_name) ??
          hub?.user?.display_name?.trim() ??
          null;
        toast(
          "已绑定你的飞书",
          boundName ? `已绑定：${boundName}` : undefined,
          "success",
        );
        window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
        loadMyBinding();
      } else {
        const classified = classifyFeishuOAuthError(ev.payload.error ?? "飞书授权未完成");
        setOauthError(classified);
        toast(classified.title, classified.detail, "error");
      }
    });
    const unHub = onHubEvent((ev) => {
      if (!spaceId || ev.space_id !== spaceId) return;
      if (ev.kind === "event" && ev.event?.kind === "feishu_binding_updated") {
        setPairCode(null);
        setOauthError(null);
        toast("已绑定你的飞书", ev.event.body ?? undefined, "success");
        window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
        loadMyBinding();
      } else if (ev.kind === "signal" && ev.topic === "contacts.updated") {
        load();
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
      setMyBinding(binding);
      setOauthFlow(null);
      setManualOAuthCode("");
      setPairCode(null);
      toast(
        "已绑定你的飞书",
        cleanFeishuDisplayName(binding.feishu_name) ?? hub?.user?.display_name?.trim() ?? undefined,
        "success",
      );
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
    } catch (e) {
      const classified = classifyFeishuOAuthError(e);
      setOauthError(classified);
      toast(classified.title, classified.detail, "error");
    } finally {
      setMemberBusy(false);
    }
  };

  const startMemberPairCode = async () => {
    setMemberBusy(true);
    try {
      const res = await api.hub<HubFeishuPairCode>("POST", "/api/feishu/binding/pair/start", {}, spaceId);
      setPairCode(res);
      toast("绑定口令已生成", `在飞书私聊机器人发送：${res.command_hint}`, "success");
    } catch (e) {
      const msg = errText(e);
      if (msg.includes("404") || msg.includes("Not Found")) {
        toast("团队中心版本较旧，不支持绑定口令", "请管理员升级团队中心，或改用浏览器授权", "warn");
      } else {
        toastError(e, "获取绑定口令失败");
      }
    } finally {
      setMemberBusy(false);
    }
  };

  const unbindMyFeishu = async () => {
    const ok = await confirmDialog(
      "解除我的飞书绑定",
      <p>
        解绑后无法通过机器人启动本机任务，认领时也不会自动填写飞书负责人。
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
      setOauthError(null);
      toast("已解除飞书绑定", undefined, "info");
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
    } catch (e) {
      toastError(e, "解绑失败");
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
          auto_bind_skipped_reason?: string | null;
          config?: HubFeishuConfigView;
          capabilities?: HubFeishuCapabilities;
        }>("POST", "/api/feishu/bot/register/poll", { session_id: sessionId }, spaceId);
        if (res.status === "pending") {
          setQrStatusText("等待手机飞书扫码确认…");
          scheduleQrPoll(sessionId, res.interval_secs ?? 5);
        } else if (res.status === "completed") {
          setQr(null);
          setQrStatusText("");
          setJustBound(true);
          setReplacingApp(false);
          // 顺手保存本次输入的显示名称（不修改飞书侧应用名）
          if (qrAppName.trim()) {
            await api
              .hub("PUT", "/api/feishu/config", { app_display_name: qrAppName.trim() }, spaceId)
              .catch(() => {});
          }
          toast("团队机器人创建成功", "正在接通飞书，下一步对同事开放", "success");
          if (res.auto_bind_skipped_reason) {
            toast("未自动绑定你的飞书", humanizeFeishuText(res.auto_bind_skipped_reason), "warn");
          }
          window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
          await load();
          clearPoll();
          pollTimer.current = window.setTimeout(() => {
            loadBotStatus();
          }, 2500);
        } else {
          setQr(null);
          setQrStatusText("");
          toast("扫码未完成", humanizeFeishuText(res.message ?? res.status), res.status === "denied" ? "info" : "warn");
        }
      } catch (e) {
        setQr(null);
        setQrStatusText("");
        toastError(e, "查询扫码状态失败");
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
      setQrStatusText("请用手机飞书扫码");
      scheduleQrPoll(res.registration.session_id, res.registration.interval_secs);
    } catch (e) {
      toastError(e, "获取二维码失败");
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

  const isInFlightWs = isBotConnecting(botStatus?.state);
  const slowConnect = useSlowConnect(botStatus?.state);
  const hasRetryCountdown = Boolean(
    (botStatus?.state === "failed" || botStatus?.state === "not_ready") && botStatus?.next_retry_at,
  );

  // 连接中/重连中高频轮询（800ms）实时展示阶段推进；失败等待重试期间低频同步（3s）并在到点自动刷新
  useEffect(() => {
    if (!hub?.connected) return;
    if (!isInFlightWs && !hasRetryCountdown) return;
    const intervalMs = isInFlightWs ? 800 : 3000;
    const timer = window.setInterval(() => {
      void loadBotStatus();
    }, intervalMs);
    return () => window.clearInterval(timer);
  }, [hub?.connected, spaceId, isInFlightWs, hasRetryCountdown]);

  // 失败/未就绪存在自动重试倒计时时每秒刷新本地倒计时显示
  useEffect(() => {
    if (!hasRetryCountdown) return;
    setNowTick(Date.now());
    const timer = window.setInterval(() => setNowTick(Date.now()), 1000);
    return () => window.clearInterval(timer);
  }, [hasRetryCountdown, botStatus?.next_retry_at]);

  // 普通成员等待机器人就绪期间静默刷新，管理员配好后自动解锁
  const waitingForBot = Boolean(hub?.connected && hub.user?.role !== "admin" && botStatus?.state !== "connected");
  useEffect(() => {
    if (!waitingForBot) return;
    const timer = window.setInterval(() => void load(true), 5000);
    return () => window.clearInterval(timer);
  }, [spaceId, waitingForBot]);

  const reconnectHubWs = async () => {
    setBusy(true);
    try {
      const res = await api.hub<{ status: BotStatusSnapshot }>("POST", "/api/feishu/bot/reconnect", undefined, spaceId);
      setBotStatus(res.status);
      setNowTick(Date.now());
      if (res.status.state === "failed" || res.status.state === "unauthorized") {
        toast("重连失败", botProblemText(res.status) ?? "请检查机器人设置", "error");
      } else {
        toast(FEISHU_CONNECTING_TEXT, undefined, "info");
      }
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

  const patchConfig = async (
    payload: Record<string, unknown>,
    successTitle: string,
    successDesc?: string,
  ) => {
    setBusy(true);
    try {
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
      setDisplayNameDraft(res.config.app_display_name ?? "");
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
      toast(successTitle, successDesc, "success");
      return true;
    } catch (e) {
      if (!(await api.hubState(spaceId)).connected) {
        onAuthExpired?.();
        return false;
      }
      toastError(e, "保存团队飞书配置失败");
      return false;
    } finally {
      setBusy(false);
    }
  };

  const save = async (
    clearField?: "app_secret" | "verification_token" | "encrypt_key",
  ) => {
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
    const labelMap = {
      app_secret: "已清除 App Secret",
      verification_token: "已清除 Verification Token",
      encrypt_key: "已清除 Encrypt Key",
    };
    const ok = await patchConfig(
      payload,
      clearField ? labelMap[clearField] : "团队飞书配置已保存",
      clearField ? "团队设置已生效" : "凭据已加密保存并生效",
    );
    if (ok) {
      await loadBotStatus();
      if (!clearField) {
        setAppSecret("");
        setVerificationToken("");
        setEncryptKey("");
      }
    }
  };

  const saveDisplayName = async () => {
    const ok = await patchConfig(
      { app_display_name: displayNameDraft.trim() },
      "已更新显示名称",
      "飞书里的机器人名不变",
    );
    if (ok) setEditingDisplayName(false);
  };

  const startReplaceApp = async () => {
    const ok = await confirmDialog(
      "替换团队机器人（高风险操作）",
      <div>
        <p>替换后以下影响无法撤销，请确认：</p>
        <ul style={{ margin: "6px 0 0 18px", padding: 0 }}>
          <li>所有成员现有的飞书绑定将失效，需要重新用绑定口令绑定；</li>
          <li>原机器人在各个飞书群里将停止响应，新机器人需重新拉进群；</li>
          <li>新机器人需要重新在飞书后台对同事开放并发布。</li>
        </ul>
      </div>,
      { okText: "我了解影响，继续替换", danger: true },
    );
    if (!ok) return;
    setReplacingApp(true);
  };

  const clearAll = async () => {
    const ok = await confirmDialog(
      "清空团队飞书配置",
      <p>
        清空后团队机器人将停止工作，成员绑定和群里的机器人都无法继续使用，个人飞书不受影响。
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
      setDisplayNameDraft("");
      setJustBound(false);
      setReplacingApp(false);
      setShowDanger(false);
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
      toast("已清空团队飞书配置", "重新扫码创建机器人后即可恢复", "info");
    } catch (e) {
      toastError(e, "清空配置失败");
    } finally {
      setBusy(false);
    }
  };

  if (!hub?.connected) {
    return (
      <Group
        title="团队飞书"
        note="连接团队后即可绑定你的飞书账号。"
      >
        <Row label="团队状态" desc="还没有连接团队">
          <span className="dot dot-n" />
          <span>未连接</span>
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
  const appBound = Boolean(configured || (cfg?.app_id && cfg?.has_app_secret));
  const oauthRedirectConfirmed = Boolean(cfg?.oauth_redirect_confirmed ?? caps?.oauth_redirect_confirmed);
  const scopeConfirmed = Boolean(cfg?.scope_confirmed ?? caps?.scope_confirmed);
  const appIdTail = tailOfId(cfg?.app_id, 6) ?? caps?.app_id_tail ?? null;
  const boundAppName =
    (cfg?.app_display_name || caps?.app_display_name || botStatus?.bot_name || "").trim() || "团队机器人";
  // 飞书里只能按机器人真名搜到，DevPulse 内的显示名可能被改过，所以只有真名才给复制按钮
  const botRealName = (botStatus?.bot_name || pairCode?.bot_name || "").trim();
  const botChatName = botRealName || boundAppName;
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
  const wsMeta = BOT_STATE_META[botStatus?.state ?? "disconnected"] ?? BOT_STATE_META.disconnected;
  const botOnline = botStatus?.state === "connected";
  // 「等待发布」由下方带直达按钮的提示卡说明，这里不重复
  const botProblem = botStatus?.state === "not_ready" ? null : botProblemText(botStatus);
  const myIdTail = myBinding ? tailOfId(myBinding.open_id, 4) : null;
  const myFeishuDisplayName =
    cleanFeishuDisplayName(myIdentity?.real_feishu_name) ??
    cleanFeishuDisplayName(myBinding?.feishu_name) ??
    (hub?.user?.display_name?.trim() || null) ??
    "已绑定";

  const renderQrCreatePanel = (isReplace: boolean) => (
    <Row
      stack
      label={isReplace ? "扫码创建新机器人并替换" : "扫码创建团队机器人"}
      desc={isReplace ? "扫码完成后原机器人将停止工作" : "用手机飞书扫码，全团队共用这一个机器人"}
    >
      <div className="feishu-secret-row">
        <input
          className="input"
          aria-label="团队机器人名称"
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
            {isReplace ? "扫码创建并替换" : "扫码创建并绑定"}
          </button>
        ) : (
          <button type="button" className="btn small" onClick={cancelHubQr}>
            取消扫码
          </button>
        )}
        {isReplace && !qr && (
          <button type="button" className="btn small" onClick={() => setReplacingApp(false)}>
            取消替换
          </button>
        )}
      </div>
      {qr && (
        <div className="feishu-qr-box">
          <div
            className="feishu-qr-svg"
            aria-label="团队飞书扫码二维码"
            dangerouslySetInnerHTML={{ __html: qr.qr_svg }}
          />
          <div className="feishu-qr-meta">
            <b>{qrStatusText || "等待扫码…"}</b>
            <p className="muted small">
              扫码的人会自动绑定为本人。刚创建的机器人只有你能看见，下一步再对同事开放。
            </p>
            <div className="feishu-secret-row">
              <button type="button" className="btn small" onClick={() => openUrl(qr.qr_url).catch(() => {})}>
                <Icon name="external" size={13} />浏览器打开
              </button>
              <button type="button" className="btn small" onClick={() => copy(qr.qr_url, "扫码链接")}>
                <Icon name="copy" size={13} />复制链接
              </button>
            </div>
          </div>
        </div>
      )}
    </Row>
  );

  // 仅用网页回调且开放了浏览器授权的团队收不到私聊口令，但成员仍可走浏览器授权
  const oauthOnly = appBound && !caps?.ws_enabled && oauthRedirectConfirmed;
  const memberWaiting = !isAdmin && !myBinding && !(appBound && botOnline) && !oauthOnly;

  if (!isAdmin && loading && !caps) {
    return (
      <Group title="绑定我的飞书">
        <Row label="正在读取团队飞书状态…" />
      </Group>
    );
  }

  if (!isAdmin && loadErr) {
    return (
      <Group title="绑定我的飞书">
        <Row label="暂时读不到团队飞书状态" desc={humanizeFeishuText(loadErr)}>
          <button type="button" className="btn small" disabled={loading} onClick={() => load()}>
            <Icon name="refresh" size={13} />重试
          </button>
        </Row>
      </Group>
    );
  }

  if (memberWaiting) {
    return (
      <Group title="绑定我的飞书">
        <div data-testid="team-feishu-waiting-card">
          <Row
            stack
            label={appBound ? "团队飞书机器人暂时不在线" : "团队飞书机器人还在准备中"}
            desc={
              appBound
                ? "请提醒团队管理员检查一下机器人，恢复后本页会自动解锁。"
                : "团队共用同一个飞书机器人，你不需要自己创建。管理员扫码启用后本页会自动解锁，发一句绑定口令即可完成绑定。"
            }
          >
            <div className="feishu-secret-row">
              <button
                type="button"
                className="btn small primary"
                onClick={() => copy(FEISHU_REMIND_ADMIN_TEXT, "发给团队管理员即可")}
              >
                <Icon name="copy" size={13} />复制提醒发给管理员
              </button>
              <span className="spin" />
              <span className="small muted">正在自动等待管理员完成设置…</span>
            </div>
          </Row>
        </div>
      </Group>
    );
  }

  // 未开启时不向成员展示；旧版团队中心不返回该标记，保留入口兜底
  const showOAuthRow =
    appBound && Boolean(caps?.oauth_configured) &&
    (isAdmin || oauthRedirectConfirmed || caps?.oauth_redirect_confirmed === undefined);
  const oauthOpen = showMemberOAuth || Boolean(oauthFlow) || Boolean(oauthError);
  const bindingGroup = (
    <Group title="绑定我的飞书" note="绑定后，机器人能认出你，认领任务时会自动填上你的名字。">
      <Row
        label="我的飞书"
        desc={
          myBinding
            ? `已绑定到「${boundAppName}」· ${timeAgo(myBinding.bound_at)}`
            : appBound
              ? "把绑定口令私聊发给机器人，1 秒自动认出你"
              : "先在下方扫码创建团队机器人"
        }
      >
        {myBinding ? (
          <>
            <span className={"dot " + (myIdentity?.collision_with ? "dot-warn" : "dot-ok")} />
            <b>{myFeishuDisplayName}</b>
            {myIdTail && <span className="pill">尾号 …{myIdTail}</span>}
            {myIdentity?.collision_with && <span className="pill team-st-warn">疑似绑错</span>}
            <button type="button" className="link danger" disabled={memberBusy} onClick={unbindMyFeishu}>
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

      {myBinding && myIdentity?.name_mismatch && (
        <div className="banner warn" style={{ margin: "0 14px 12px" }}>
          <Icon name="alert" />
          <span>
            当前绑定的飞书账号实名为「<b>{myIdentity.real_feishu_name}</b>」
            {myIdTail ? `（尾号 …${myIdTail}）` : ""}，与你的团队显示名「<b>{hub?.user?.display_name ?? "当前账号"}</b>」不一致
            {myIdentity.collision_with
              ? `，且与团队成员「${myIdentity.collision_with}」同名（疑似绑错账号）！`
              : "。"}
            你在 DevPulse 认领任务后，飞书多维表人员列会显示为「<b>{myIdentity.real_feishu_name}</b>」；如绑错请点击上方「解绑」后用本人飞书重新绑定。
          </span>
        </div>
      )}

      {!isAdmin && myBinding && !botOnline && !oauthOnly && (
        <Row label="团队机器人当前未在线" desc="请通知管理员点一下重连，你的绑定不受影响。">
          <span className="dot dot-warn" />
        </Row>
      )}

      {appBound && !oauthOnly && (
        <Row
          stack
          label={myBinding ? "换绑其他飞书账号" : "用绑定口令绑定"}
          desc={`获取口令后，在飞书搜索并私聊机器人「${botChatName}」，把口令发给它（10 分钟内有效）`}
        >
          <div className="feishu-secret-row">
            <button
              type="button"
              className={"btn small" + (pairCode || myBinding ? "" : " primary")}
              disabled={memberBusy}
              onClick={startMemberPairCode}
            >
              {pairCode ? "换一个口令" : "获取绑定口令"}
            </button>
            {pairCode && (
              <>
                <code className="feishu-uri" title={pairCode.command_hint}>{pairCode.command_hint}</code>
                <button
                  type="button"
                  className="btn small primary"
                  onClick={() => copy(pairCode.command_hint, "去飞书私聊机器人发送即可")}
                >
                  <Icon name="copy" size={13} />复制口令
                </button>
              </>
            )}
            {botRealName && (
              <button type="button" className="btn small" onClick={() => copy(botRealName, "在飞书搜索框粘贴即可找到")}>
                <Icon name="copy" size={13} />复制机器人名
              </button>
            )}
          </div>
          {pairCode && (
            <small className="muted">
              {isAdmin && !botOnline
                ? "机器人当前不在线，请先在下方点「重连」再发送口令。"
                : "口令要私聊发给机器人，不要发在群里；绑定后这里会自动更新。"}
            </small>
          )}
          {!isAdmin && !myBinding && !scopeConfirmed && (
            <small className="muted">
              如在飞书搜不到机器人，请提醒管理员完成机器人发布。{" "}
              <button
                type="button"
                className="link small"
                onClick={() => copy(FEISHU_REMIND_ADMIN_TEXT, "发给团队管理员即可")}
              >
                复制提醒
              </button>
            </small>
          )}
        </Row>
      )}

      {showOAuthRow && (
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
                    {!oauthOnly && (
                      <button type="button" className="btn small primary" disabled={memberBusy} onClick={startMemberPairCode}>
                        获取绑定口令
                      </button>
                    )}
                    {oauthError.kind === "network" && (
                      <button type="button" className="btn small" disabled={memberBusy} onClick={startMemberOAuth}>
                        重试授权
                      </button>
                    )}
                    {isAdmin && oauthError.kind === "scope" && (
                      <button
                        type="button"
                        className="btn small"
                        onClick={() => openUrl(feishuConsoleVersionUrl(brand, cfg?.app_id)).catch(toastError)}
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
      )}

      {!isAdmin && myBinding && botOnline && (
        <FeishuPipeline
          key={spaceId}
          scope="team"
          spaceId={spaceId}
          bound
          canVerify
          verifyOnly
          status={botStatus}
          onCopy={copy}
        />
      )}
    </Group>
  );

  if (!isAdmin) return bindingGroup;

  return (
    <>
      {bindingGroup}

      <Group
        title="团队机器人"
        note={
          appBound
            ? "全团队共用这一个机器人，成员不用自己创建。"
            : "扫码创建后，全团队即可共用。"
        }
      >
        {loadErr && (
          <Row label="读取异常">
            <span className="small bad">{loadErr}</span>
          </Row>
        )}

        {legacyHub && (
          <Row
            stack
            label="需要升级团队中心"
            desc="当前版本不支持在线设置飞书，请升级并重启团队中心。"
          >
            <span className="pill team-st-warn">团队中心版本较旧</span>
          </Row>
        )}

        {/* 已创建：展示机器人卡，不再常驻扫码入口 */}
        {appBound ? (
          <div data-testid="team-feishu-bound-card">
            <Row
              label="机器人"
              desc={
                cfg?.updated_at
                  ? `最近更新：${timeAgo(cfg.updated_at)}${cfg.updated_by_name ? ` · 操作人：${cfg.updated_by_name}` : ""}`
                  : undefined
              }
            >
              <span className="dot dot-ok" />
              <b>{boundAppName}</b>
              <span className="pill">{brand === "lark" ? "Lark" : "飞书"}</span>
              <span className={"pill " + (scopeConfirmed ? "team-st-ok" : "team-st-warn")}>
                {scopeConfirmed ? "已对成员开放" : "待对成员开放"}
              </span>
              {isAdmin && cfg && !legacyHub && !editingDisplayName && (
                <button
                  type="button"
                  className="btn small"
                  onClick={() => {
                    setDisplayNameDraft(cfg.app_display_name ?? boundAppName);
                    setEditingDisplayName(true);
                  }}
                >
                  修改显示名
                </button>
              )}
              <button className="btn icon mini ghost" title="刷新状态" disabled={loading} onClick={() => load()}>
                <Icon name="refresh" size={13} />
              </button>
            </Row>

            {isAdmin && cfg && editingDisplayName && (
              <Row
                stack
                label="修改显示名称"
                desc="只改 DevPulse 里显示的名称，飞书里的机器人名不变"
              >
                <div className="feishu-secret-row">
                  <input
                    className="input"
                    aria-label="团队飞书显示名称"
                    value={displayNameDraft}
                    onChange={(e) => setDisplayNameDraft(e.target.value)}
                    placeholder="例如：研发部派活机器人"
                  />
                  <button type="button" className="btn small primary" disabled={busy} onClick={saveDisplayName}>
                    保存名称
                  </button>
                  <button type="button" className="btn small" onClick={() => setEditingDisplayName(false)}>
                    取消
                  </button>
                </div>
              </Row>
            )}

            <Row
              stack={Boolean(botProblem)}
              label="连接状态"
              desc={
                botOnline
                  ? botStatus?.connected_at
                    ? `已连接于 ${formatClockTime(botStatus.connected_at)}（${timeAgo(botStatus.connected_at)}）`
                    : undefined
                  : isInFlightWs || botProblem
                    ? undefined
                    : "打开下方开关后，机器人就能接收群里提单和绑定口令"
              }
            >
              <div className="feishu-ws-status-line">
                <span className={"dot " + wsMeta.dot} />
                <span>{isInFlightWs && slowConnect ? FEISHU_SLOW_TEXT : wsMeta.text}</span>
                {caps?.ws_enabled && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={busy || isInFlightWs}
                    onClick={reconnectHubWs}
                  >
                    <Icon name="refresh" size={13} />重连
                  </button>
                )}
              </div>

              {botProblem && (
                <div className="feishu-ws-error-box" role="status">
                  <div className="feishu-ws-error-head">
                    <b>{botProblem}</b>
                  </div>
                  <div className="feishu-ws-error-meta small muted">
                    {botStatus?.last_attempt_at && <span>最近尝试：{formatClockTime(botStatus.last_attempt_at)}</span>}
                    {botStatus?.state !== "unauthorized" && formatRetryCountdown(botStatus?.next_retry_at, nowTick) && (
                      <span>{formatRetryCountdown(botStatus?.next_retry_at, nowTick)}</span>
                    )}
                  </div>
                  <RawReason lines={botRawReasons(botStatus)} />
                </div>
              )}
            </Row>

            {cfg && !legacyHub && (
              <label className="fr">
                <div className="fr-t">
                  启用团队飞书机器人
                  <small>实时接收群里提单与成员绑定口令，无需配置公网域名</small>
                </div>
                <input
                  type="checkbox"
                  className="switch"
                  disabled={busy}
                  checked={wsEnabled}
                  onChange={async (e) => {
                    const nextVal = e.target.checked;
                    setWsEnabled(nextVal);
                    const ok = await patchConfig(
                      { ws_enabled: nextVal, brand },
                      nextVal ? "已启用团队飞书机器人" : "已关闭团队飞书机器人",
                    );
                    if (ok) await loadBotStatus();
                    else setWsEnabled(!nextVal);
                  }}
                />
              </label>
            )}

            {replacingApp && renderQrCreatePanel(true)}

            <FeishuPipeline
              key={`${spaceId}:${appIdTail}`}
              scope="team"
              spaceId={spaceId}
              brand={brand}
              bound={appBound}
              canVerify={Boolean(myBinding)}
              verifyBlockReason="先在上方用绑定口令绑定你的飞书，再发测试卡片。"
              status={botStatus}
              scopesImportJson={manualGuide?.scopes_import_json}
              onReconnect={caps?.ws_enabled ? reconnectHubWs : undefined}
              onCopy={copy}
            />
          </div>
        ) : (
          /* 还没创建：扫码创建 */
          <>
            <Row
              label="当前状态"
              desc="还没有团队机器人，用手机飞书扫码即可创建"
            >
              <span className="dot dot-n" />
              <span>{loading ? "加载中…" : "未创建"}</span>
              <button className="btn icon mini ghost" title="刷新状态" disabled={loading} onClick={() => load()}>
                <Icon name="refresh" size={13} />
              </button>
            </Row>
            {cfg && !legacyHub && renderQrCreatePanel(false)}
          </>
        )}

        <FeishuBindGuide
          scope="team"
          brand={brand}
          appId={cfg?.app_id ?? appId}
          botName={botChatName}
          bound={appBound}
          justBound={justBound}
          status={botStatus}
          scopeConfirmed={scopeConfirmed}
          confirmBusy={busy}
          onToggleScopeConfirmed={
            cfg && !legacyHub
              ? (next) =>
                  void patchConfig(
                    { scope_confirmed: next },
                    next ? "已记录：机器人对成员开放" : "已改回未发布",
                    "状态已同步到团队中心",
                  )
              : undefined
          }
          onCopy={copy}
        />

        <Row label="高级设置" desc="手动填写密钥、浏览器授权、备用通道与任务记录">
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
                {cfg && !legacyHub && (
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

            {cfg && !legacyHub && (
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
          </>
        )}

        {appBound && cfg && !legacyHub && (
          <>
            <Row
              label="危险操作"
              desc="替换或清空后，全团队的飞书绑定和群机器人都会失效"
            >
              <button
                type="button"
                className="btn small danger"
                aria-expanded={showDanger}
                onClick={() => setShowDanger((v) => !v)}
              >
                {showDanger ? "收起危险操作" : "展开危险操作"}
              </button>
            </Row>
            {showDanger && (
              <Row
                label="替换或清空团队机器人"
                desc="替换后需要重新拉群，成员也要重新绑定"
              >
                <button type="button" className="btn small danger" disabled={busy} onClick={startReplaceApp}>
                  替换团队机器人…
                </button>
                {hasAnyConfig && (
                  <button type="button" className="link danger" disabled={busy} onClick={clearAll}>
                    清空全部配置
                  </button>
                )}
              </Row>
            )}
          </>
        )}
      </Group>
    </>
  );
}
