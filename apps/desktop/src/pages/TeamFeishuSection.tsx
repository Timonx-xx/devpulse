import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  onHubEvent,
  timeAgo,
  type BotConnectionStage,
  type BotConnectionState,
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
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";

const BOT_STATE_LABEL: Record<BotConnectionState, { text: string; dot: string }> = {
  connected: { text: "已连接", dot: "dot-ok" },
  connecting: { text: "连接中", dot: "dot-warn" },
  reconnecting: { text: "重连中", dot: "dot-warn" },
  not_ready: { text: "待应用发布或开启长连接", dot: "dot-warn" },
  unauthorized: { text: "凭据无效，已停止重试", dot: "dot-bad" },
  failed: { text: "连接失败", dot: "dot-bad" },
  disconnected: { text: "未启动", dot: "dot-n" },
};

const BOT_STAGE_ORDER: BotConnectionStage[] = ["fetch_token", "dial_ws", "wait_first_frame"];
const BOT_STAGE_LABEL: Record<BotConnectionStage, string> = {
  fetch_token: "取令牌",
  dial_ws: "建长连接",
  wait_first_frame: "等首帧",
};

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

/** 飞书 OAuth 授权失败分类：20029 重定向未配置 / 应用可用范围仅创建者 / 网络异常。 */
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
      title: "授权失败（错误 20029：重定向 URL 未配置）",
      detail: `飞书开放平台尚未添加本地回调地址 ${DEFAULT_FEISHU_OAUTH_REDIRECT}。请优先使用上方「绑定码」零配置完成绑定，或联系管理员前往飞书开放平台「安全设置 → 重定向 URL」添加该地址后重试。`,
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
      title: "授权被拒（应用可用范围仅限创建者或未发布版本）",
      detail: "扫码创建的企业自建应用默认仅创建者本人可用。请联系管理员前往飞书开放平台「版本管理与发布」将可用范围扩大到全部成员或指定部门并发布版本后再试。",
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
      detail: "连接飞书或团队中心超时/中断，请检查本机网络与代理设置后重试，或改用绑定码完成绑定。",
      raw,
    };
  }
  return {
    kind: "other",
    title: "飞书授权未完成",
    detail: raw || "请重试，或直接使用上方「绑定码」免配置完成绑定。",
    raw,
  };
}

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

/**
 * 团队版飞书配置与成员身份绑定面板（DevPulse Hub）：
 * - 成员身份绑定区：明确提示无需自建应用；默认推荐零配置绑定码；OAuth 入口受管理员回调确认状态控制；
 *   错误分类覆盖 20029、应用可用范围仅创建者与网络异常。
 * - 团队应用配置区严格状态机：未绑定时管理员扫码创建；已绑定后展示「已绑定应用卡」（名称/AppID尾号/连接状态/清单进度），
 *   管理员可改显示名、重连、展开高级设置，替换应用收进危险区需二次确认；非管理员只读。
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
        setOauthError(null);
        toast(
          "团队飞书身份绑定成功",
          ev.payload.binding?.feishu_name ? `已绑定：${ev.payload.binding.feishu_name}` : undefined,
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
        toast("团队飞书身份绑定成功", ev.event.body ?? undefined, "success");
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
      toast("团队飞书身份绑定成功", binding.feishu_name, "success");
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
      toast("已生成 6 位团队绑定码", `请在飞书单聊团队机器人发送：${res.command_hint}`, "success");
    } catch (e) {
      const msg = errText(e);
      if (msg.includes("404") || msg.includes("Not Found")) {
        toast("当前版本不支持绑定码", "请管理员升级团队中心，或改用飞书授权", "warn");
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
          auto_bind_skipped_reason?: string | null;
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
          setReplacingApp(false);
          // 顺手保存本次输入的显示名称（不修改飞书侧应用名）
          if (qrAppName.trim()) {
            await api
              .hub("PUT", "/api/feishu/config", { app_display_name: qrAppName.trim() }, spaceId)
              .catch(() => {});
          }
          toast("团队扫码建应用成功", res.message ?? "团队中心已加密保存凭据并启动连接", "success");
          if (res.auto_bind_skipped_reason) {
            toast("未自动绑定个人飞书身份", res.auto_bind_skipped_reason, "warn");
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
          toast("团队扫码未完成", res.message ?? res.status, res.status === "denied" ? "info" : "warn");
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
      setQrStatusText("请管理员用手机飞书扫码创建团队应用");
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

  const isInFlightWs = botStatus?.state === "connecting" || botStatus?.state === "reconnecting";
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

  const reconnectHubWs = async () => {
    setBusy(true);
    try {
      const res = await api.hub<{ status: BotStatusSnapshot }>("POST", "/api/feishu/bot/reconnect", undefined, spaceId);
      setBotStatus(res.status);
      setNowTick(Date.now());
      if (res.status.state === "failed" || res.status.state === "unauthorized") {
        toast("重连失败", res.status.last_error || res.status.reason || "请检查飞书应用配置", "error");
      } else {
        const stageText = res.status.stage ? BOT_STAGE_LABEL[res.status.stage] : "取令牌";
        toast("正在重连", `当前阶段：${stageText}`, "info");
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
      "仅修改 DevPulse 内显示名，飞书侧应用名保持不变",
    );
    if (ok) setEditingDisplayName(false);
  };

  const startReplaceApp = async () => {
    const ok = await confirmDialog(
      "替换团队飞书应用（高风险操作）",
      <div>
        <p>替换应用会产生以下不可逆影响，请确认：</p>
        <ul style={{ margin: "6px 0 0 18px", padding: 0 }}>
          <li>所有团队成员现有的飞书身份绑定将失效，需重新使用绑定码或授权绑定；</li>
          <li>原机器人在各个飞书群聊中的接入将停止响应，新应用需重新配置可用范围并拉入群聊；</li>
          <li>新应用的 OAuth 重定向 URL 与可用范围确认状态将自动重置。</li>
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
        清除团队应用凭据后，飞书回调、长连接和成员授权将全部停用（现有成员绑定与群机器人将无法继续使用），个人绑定不受影响。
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
      toast("已清空团队飞书配置", "请重新绑定应用后再连接", "info");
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
        note="连接团队中心后，管理员可配置飞书应用和回调地址。"
      >
        <Row label="中心状态" desc="尚未连接团队中心">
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
  const appBound = Boolean(configured || (cfg?.app_id && cfg?.has_app_secret));
  const oauthRedirectConfirmed = Boolean(cfg?.oauth_redirect_confirmed ?? caps?.oauth_redirect_confirmed);
  const scopeConfirmed = Boolean(cfg?.scope_confirmed ?? caps?.scope_confirmed);
  const checklistDoneCount = (scopeConfirmed ? 1 : 0) + (oauthRedirectConfirmed ? 1 : 0);
  const appIdTail = tailOfId(cfg?.app_id, 6) ?? caps?.app_id_tail ?? null;
  const boundAppName =
    (cfg?.app_display_name || caps?.app_display_name || botStatus?.bot_name || "").trim() || "团队飞书应用";
  const botChatName = (botStatus?.bot_name || pairCode?.bot_name || boundAppName || "团队机器人").trim();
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
  const myIdTail = myBinding ? tailOfId(myBinding.open_id, 4) : null;

  const renderQrCreatePanel = (isReplace: boolean) => (
    <Row
      stack
      label={isReplace ? "扫码创建新应用并替换" : "扫码创建并绑定团队应用"}
      desc={isReplace ? "扫码完成后将覆盖原团队应用凭据，并重置配置清单" : "请管理员使用手机飞书扫码授权"}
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
            {isReplace ? "扫码创建替换应用" : "扫码创建并绑定"}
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
            aria-label="团队飞书扫码创建应用二维码"
            dangerouslySetInnerHTML={{ __html: qr.qr_svg }}
          />
          <div className="feishu-qr-meta">
            <b>{qrStatusText || "等待管理员扫码…"}</b>
            <p className="muted small">
              扫码创建后请按清单完成两项必做步骤：① 扩大应用可用范围并发布版本；② 在安全设置添加重定向 URL{" "}
              <code>{DEFAULT_FEISHU_OAUTH_REDIRECT}</code>。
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
  );

  return (
    <>
      <Group
        title="我的飞书账号"
        note="无需自建应用：直接绑定到团队飞书应用。推荐用绑定码（零配置），也可在管理员配置重定向 URL 后用飞书授权。"
      >
        <Row
          label="绑定状态"
          desc={
            myBinding
              ? `已绑定到「${boundAppName}」· 绑定于 ${timeAgo(myBinding.bound_at)}`
              : caps?.oauth_configured
                ? `未绑定 · 无需自建应用，请使用下方绑定码私聊机器人「${botChatName}」或飞书授权绑定`
                : "团队管理员尚未绑定团队飞书应用，请先联系管理员完成配置"
          }
        >
          {myBinding ? (
            <>
              <span className={"dot " + (myIdentity?.collision_with ? "dot-warn" : "dot-ok")} />
              <b>{myIdentity?.real_feishu_name || myBinding.feishu_name || "飞书未返回昵称"}</b>
              {myIdTail && <span className="pill">尾号 …{myIdTail}</span>}
              {myIdentity?.collision_with && (
                <span className="pill team-st-warn">疑似绑错</span>
              )}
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

        {caps?.oauth_configured && (
          <>
            <Row
              stack
              label="通过机器人绑定码（推荐 · 零配置）"
              desc={`无需配置重定向 URL，在 10 分钟内私聊机器人「${botChatName}」发送绑定口令即可`}
            >
              <div className="feishu-secret-row">
                <span className="pill team-st-ok">推荐</span>
                <button
                  type="button"
                  className="btn small primary"
                  disabled={memberBusy}
                  onClick={startMemberPairCode}
                >
                  {pairCode ? "重新生成绑定码" : myBinding ? "生成绑定码（换绑）" : "生成绑定码"}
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
                  请打开飞书单聊机器人「<b>{botChatName}</b>」并发送{" "}
                  <code>{pairCode.command_hint}</code>；绑定后此处会自动更新。
                  {botStatus && botStatus.state !== "connected" && (
                    <>（机器人当前离线，请联系管理员检查连接或改用飞书授权）</>
                  )}
                </small>
              )}
            </Row>

            <Row
              stack
              label="其他绑定方式 · 飞书浏览器 OAuth 授权（默认折叠）"
              desc={
                oauthRedirectConfirmed
                  ? "管理员已确认配置重定向 URL，如不便用绑定码可展开浏览器授权"
                  : "需管理员先配重定向 URL（未配置可能撞 20029 报错），成员默认推荐上方 6 位绑定码"
              }
            >
              <div className="feishu-secret-row">
                <span className={"pill " + (oauthRedirectConfirmed ? "team-st-ok" : "team-st-warn")}>
                  {oauthRedirectConfirmed ? "OAuth 可用" : "需管理员先配重定向 URL"}
                </span>
                <button
                  type="button"
                  className="btn small"
                  data-testid="toggle-member-oauth"
                  aria-expanded={showMemberOAuth || Boolean(oauthFlow) || Boolean(oauthError)}
                  onClick={() => setShowMemberOAuth((v) => !v)}
                >
                  {showMemberOAuth || oauthFlow || oauthError ? "收起 OAuth 授权" : "展开 OAuth 授权"}
                </button>
              </div>
              {(showMemberOAuth || oauthFlow || oauthError) && (
                <>
                  <div className="feishu-secret-row" style={{ marginTop: 6 }}>
                    {!oauthFlow ? (
                      <button
                        type="button"
                        className={"btn small" + (oauthRedirectConfirmed ? "" : " ghost")}
                        disabled={memberBusy}
                        onClick={startMemberOAuth}
                      >
                        <Icon name="external" size={13} />
                        {myBinding
                          ? "重新授权"
                          : oauthRedirectConfirmed
                            ? "授权并绑定"
                            : "授权并绑定（未确认回调）"}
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
                  {!oauthRedirectConfirmed && !oauthFlow && (
                    <div className="banner info small" style={{ marginTop: 6 }}>
                      <Icon name="alert" size={14} />
                      <span className="banner-t">
                        为避免撞 <b>20029</b> 重定向报错，建议优先点击上方「生成绑定码」。如需使用浏览器授权，请管理员先在飞书开放平台「安全设置 → 重定向 URL」添加{" "}
                        <code>{DEFAULT_FEISHU_OAUTH_REDIRECT}</code> 并在下方勾选「我已配置重定向 URL」。
                      </span>
                    </div>
                  )}
                  {oauthFlow && (
                    <>
                      <div className="feishu-secret-row" style={{ marginTop: 6 }}>
                        <input
                          className="input"
                          aria-label="飞书 OAuth 回调链接或授权码"
                          value={manualOAuthCode}
                          onChange={(e) => setManualOAuthCode(e.target.value)}
                          placeholder="未自动返回时，请粘贴回调地址或授权码"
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
                        重定向地址：<code>{oauthFlow.redirect_uri}</code>（如浏览器提示 20029，请改用上方绑定码）。
                      </small>
                    </>
                  )}
                  {oauthError && (
                    <div className="banner warn small" role="alert" style={{ flexDirection: "column", alignItems: "stretch", gap: 6, marginTop: 8 }}>
                      <div className="row-flex" style={{ gap: 6 }}>
                        <Icon name="alert" size={14} />
                        <b>{oauthError.title}</b>
                        <div className="spacer" />
                        <button type="button" className="link small" onClick={() => setOauthError(null)}>关闭</button>
                      </div>
                      <div className="small">{oauthError.detail}</div>
                      <div className="row-flex" style={{ gap: 6, flexWrap: "wrap" }}>
                        {oauthError.kind === "redirect_20029" && (
                          <>
                            <button
                              type="button"
                              className="btn small primary"
                              onClick={() => copy(DEFAULT_FEISHU_OAUTH_REDIRECT, "OAuth 重定向 URL")}
                            >
                              <Icon name="copy" size={12} />复制重定向 URL
                            </button>
                            {isAdmin && (
                              <button
                                type="button"
                                className="btn small"
                                onClick={() => openUrl(feishuConsoleSecurityUrl(brand, cfg?.app_id)).catch(toastError)}
                              >
                                <Icon name="external" size={12} />打开开放平台安全设置
                              </button>
                            )}
                          </>
                        )}
                        {oauthError.kind === "scope" && isAdmin && (
                          <button
                            type="button"
                            className="btn small primary"
                            onClick={() => openUrl(feishuConsoleVersionUrl(brand, cfg?.app_id)).catch(toastError)}
                          >
                            <Icon name="external" size={12} />打开开放平台扩大可用范围
                          </button>
                        )}
                        {oauthError.kind === "network" && (
                          <button type="button" className="btn small primary" disabled={memberBusy} onClick={startMemberOAuth}>
                            重试授权
                          </button>
                        )}
                        <button type="button" className="btn small" disabled={memberBusy} onClick={startMemberPairCode}>
                          改用绑定码
                        </button>
                      </div>
                    </div>
                  )}
                </>
              )}
            </Row>
          </>
        )}
      </Group>

      <Group
        title="团队版飞书应用（DevPulse Hub）"
        note={
          appBound
            ? "团队应用凭据由 Hub 加密保存；成员无需自建应用，直接绑定到本应用即可。"
            : "尚未绑定团队飞书应用，管理员扫码创建后全团队成员即可共用。"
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
            label="需要升级 Hub"
            desc="当前版本不支持在线配置飞书，请升级并重启团队中心。"
          >
            <span className="pill team-st-warn">团队中心版本较旧</span>
          </Row>
        )}

        {/* 状态 B：已绑定应用卡（不再常驻扫码创建入口） */}
        {appBound ? (
          <div data-testid="team-feishu-bound-card">
            <Row
              label="已绑定团队应用"
              desc={
                cfg?.updated_at
                  ? `最近更新：${timeAgo(cfg.updated_at)}${cfg.updated_by_name ? ` · 操作人：${cfg.updated_by_name}` : ""}`
                  : `已连接中心：${baseUrl || "—"}`
              }
            >
              <span className="dot dot-ok" />
              <b>{boundAppName}</b>
              <span className="pill">{brand === "lark" ? "Lark" : "飞书"}</span>
              {appIdTail && <span className="pill">AppID 尾号 …{appIdTail}</span>}
              <span className={"pill " + (checklistDoneCount === 2 ? "team-st-ok" : "team-st-warn")}>
                清单 {checklistDoneCount} / 2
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
              <button className="btn icon mini ghost" title="刷新状态" disabled={loading} onClick={load}>
                <Icon name="refresh" size={13} />
              </button>
            </Row>

            {isAdmin && cfg && editingDisplayName && (
              <Row
                stack
                label="修改显示名称"
                desc="仅修改 DevPulse 内显示的名称，不会修改飞书开放平台侧的应用名"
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
              stack={
                botStatus?.state === "connecting" ||
                botStatus?.state === "reconnecting" ||
                botStatus?.state === "failed" ||
                botStatus?.state === "not_ready" ||
                botStatus?.state === "unauthorized"
              }
              label="机器人连接状态"
              desc={(() => {
                const st = botStatus?.state ?? "disconnected";
                if (st === "connected") {
                  const clock = formatClockTime(botStatus?.connected_at);
                  const who = botStatus?.bot_name ? `机器人：${botStatus.bot_name}` : "团队飞书长连接正常";
                  return clock
                    ? `${who} · 已连接于 ${clock}（${timeAgo(botStatus!.connected_at!)}）`
                    : who;
                }
                if (st === "connecting" || st === "reconnecting") {
                  const stageName = botStatus?.stage ? BOT_STAGE_LABEL[botStatus.stage] : "取令牌";
                  const attemptClock = formatClockTime(botStatus?.last_attempt_at);
                  return `当前阶段：${stageName}${attemptClock ? ` · 尝试时间 ${attemptClock}` : ""}`;
                }
                if (st === "failed" || st === "not_ready" || st === "unauthorized") {
                  const attemptClock = formatClockTime(botStatus?.last_attempt_at);
                  return attemptClock ? `最近尝试：${attemptClock}` : "连接未成功，请查看下方原因";
                }
                return botStatus?.reason || "尚未启动团队飞书长连接；开启下方开关即可接收群聊提单与私聊绑定码";
              })()}
            >
              <div className="feishu-ws-status-line">
                <span className={"dot " + wsMeta.dot} />
                <span>
                  {wsMeta.text}
                  {(botStatus?.state === "connecting" || botStatus?.state === "reconnecting") && botStatus.stage
                    ? `（${BOT_STAGE_LABEL[botStatus.stage]}）`
                    : ""}
                </span>
                {isAdmin && caps?.ws_enabled && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={busy || isInFlightWs}
                    onClick={reconnectHubWs}
                  >
                    <Icon name="refresh" size={13} />
                    {isInFlightWs ? "连接中…" : "重连"}
                  </button>
                )}
              </div>

              {(botStatus?.state === "connecting" || botStatus?.state === "reconnecting") && (
                <div className="feishu-ws-stages" aria-label="飞书长连接阶段进度">
                  {BOT_STAGE_ORDER.map((stageKey, idx) => {
                    const activeIdx = botStatus.stage ? BOT_STAGE_ORDER.indexOf(botStatus.stage) : 0;
                    const cls = idx < activeIdx ? "done" : idx === activeIdx ? "active" : "pending";
                    return (
                      <span key={stageKey} className={"feishu-ws-stage " + cls}>
                        <b>{idx + 1}</b>
                        {BOT_STAGE_LABEL[stageKey]}
                      </span>
                    );
                  })}
                </div>
              )}

              {(botStatus?.state === "failed" ||
                botStatus?.state === "not_ready" ||
                botStatus?.state === "unauthorized") && (
                <div className="feishu-ws-error-box" role="status">
                  <div className="feishu-ws-error-head">
                    <b>{botStatus.last_error || botStatus.reason || "连接飞书长连接失败"}</b>
                    {botStatus.last_error_code && (
                      <span className="pill team-st-danger">错误码：{botStatus.last_error_code}</span>
                    )}
                  </div>
                  <div className="feishu-ws-error-meta small muted">
                    {botStatus.last_attempt_at && (
                      <span>最近尝试：{formatClockTime(botStatus.last_attempt_at)}</span>
                    )}
                    {botStatus.state === "unauthorized" ? (
                      <span>已停止自动重试，请核对应用凭据后重新保存</span>
                    ) : formatRetryCountdown(botStatus.next_retry_at, nowTick) ? (
                      <span>下次重试：{formatRetryCountdown(botStatus.next_retry_at, nowTick)}</span>
                    ) : null}
                  </div>
                </div>
              )}
            </Row>

            <Row
              label="清单与 OAuth 配置状态"
              desc="管理员确认状态实时同步到 Hub，成员绑定页据此显示 OAuth 可用性"
            >
              <span className={"pill " + (scopeConfirmed ? "team-st-ok" : "team-st-warn")}>
                可用范围：{scopeConfirmed ? "已开放发布" : "待确认"}
              </span>
              <span className={"pill " + (oauthRedirectConfirmed ? "team-st-ok" : "team-st-warn")}>
                重定向 URL：{oauthRedirectConfirmed ? "已配置" : "未确认"}
              </span>
            </Row>

            {isAdmin && cfg && !legacyHub && (
              <label className="fr">
                <div className="fr-t">
                  启用团队飞书连接
                  <small>实时接收群内提单与私聊绑定码，无需公网地址</small>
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
                      nextVal ? "已启用团队飞书连接" : "已关闭团队飞书连接",
                    );
                    if (ok) await loadBotStatus();
                    else setWsEnabled(!nextVal);
                  }}
                />
              </label>
            )}

            {isAdmin && replacingApp && renderQrCreatePanel(true)}

            <FeishuPipeline
              scope="team"
              spaceId={spaceId}
              brand={brand}
              bound={appBound}
              canVerify={Boolean(myBinding)}
              verifyBlockReason="请先在上方「我的飞书账号」中用 6 位绑定码绑定本人飞书后，即可发送验证消息测试双向回执。"
              status={botStatus}
              scopesImportJson={manualGuide?.scopes_import_json}
              onReconnect={isAdmin && caps?.ws_enabled ? reconnectHubWs : undefined}
              onCopy={copy}
            />
          </div>
        ) : (
          /* 状态 A：未绑定 -> 仅管理员展示扫码创建，非管理员只读 */
          <>
            <Row
              label="当前状态"
              desc={isAdmin ? "团队尚未绑定飞书应用，请扫码创建或展开高级设置手动填入" : "尚未绑定团队飞书应用，请联系管理员配置"}
            >
              <span className="dot dot-n" />
              <span>{loading ? "加载中…" : "尚未绑定"}</span>
              <button className="btn icon mini ghost" title="刷新状态" disabled={loading} onClick={load}>
                <Icon name="refresh" size={13} />
              </button>
            </Row>
            {isAdmin && cfg && !legacyHub && renderQrCreatePanel(false)}
          </>
        )}

        <FeishuBindGuide
          scope="team"
          brand={brand}
          appId={cfg?.app_id ?? appId}
          botName={botStatus?.bot_name || boundAppName}
          bound={appBound}
          justBound={justBound}
          isAdmin={isAdmin}
          status={botStatus}
          scopeConfirmed={scopeConfirmed}
          oauthRedirectConfirmed={oauthRedirectConfirmed}
          confirmBusy={busy}
          onToggleScopeConfirmed={
            isAdmin && cfg && !legacyHub
              ? (next) =>
                  void patchConfig(
                    { scope_confirmed: next },
                    next ? "已标记应用可用范围已开放" : "已取消可用范围标记",
                    "状态已同步到团队中心",
                  )
              : undefined
          }
          onToggleOauthRedirectConfirmed={
            isAdmin && cfg && !legacyHub
              ? (next) =>
                  void patchConfig(
                    { oauth_redirect_confirmed: next },
                    next ? "已确认配置 OAuth 重定向 URL" : "已取消 OAuth 回调确认",
                    next ? "成员页现已开放 OAuth 授权入口" : "成员页将默认引导使用绑定码，避免撞 20029",
                  )
              : undefined
          }
          onCopy={copy}
        />

        {!isAdmin && (
          <Row
            label="管理权限"
            desc="当前为只读状态。如需创建、修改或替换团队飞书应用，请联系团队管理员。"
          >
            <span className="pill">仅管理员可编辑</span>
          </Row>
        )}

        {isAdmin && (
          <Row
            label="高级设置（App ID / Secret / 回调 / 令牌）"
            desc="查看任务记录或手动配置应用凭据和回调地址"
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
        )}

        {isAdmin && showAdvanced && (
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
                  使用 HTTP 回调时，请换用公网 HTTPS 域名并保留路径 <code>{callbackPath}</code>。
                </small>
              )}
            </Row>

            <Row
              label="OAuth 重定向参考地址"
              desc="填到飞书开放平台「安全设置 → 重定向 URL」"
            >
              <code className="clip feishu-uri" title={DEFAULT_FEISHU_OAUTH_REDIRECT}>{DEFAULT_FEISHU_OAUTH_REDIRECT}</code>
              <button
                type="button"
                className="btn small"
                onClick={() => copy(DEFAULT_FEISHU_OAUTH_REDIRECT, "OAuth 重定向 URL")}
              >
                <Icon name="copy" size={13} />复制
              </button>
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

        {isAdmin && appBound && cfg && !legacyHub && (
          <>
            <Row
              label="危险操作（替换应用 / 清空配置）"
              desc="替换或清空将导致全团队现有飞书绑定与群机器人失效"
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
                label="替换或清空团队应用"
                desc="替换应用需二次确认并重新拉群和重新绑定成员身份"
              >
                <button type="button" className="btn small danger" disabled={busy} onClick={startReplaceApp}>
                  替换团队飞书应用…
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
