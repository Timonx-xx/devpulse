import { useEffect, useRef, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api, errText, onHubEvent,
  type BotStatusSnapshot, type FeishuManualSetupGuide, type FeishuQrPollResponse, type FeishuRegistrationView,
  type HubFeishuCapabilities, type HubFeishuConfigView, type HubFeishuDispatchSummary, type HubFeishuIdentityCheck,
  type HubFeishuMemberBinding, type HubFeishuOnboarding, type HubState,
} from "../api";
import { actions, activeTeamOf, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { useFeishuDiag } from "../components/FeishuDiagPanel";
import { FeishuGapCard } from "../components/FeishuGapCard";
import { TeamPairPanel } from "../components/FeishuPairPanel";
import { FeishuManualKeys, FeishuQrStep } from "../components/FeishuQrStep";
import { FeishuMore, FeishuSteadyCard, type HealthRow } from "../components/FeishuSteadyCard";
import { FeishuWizard, Waiting, Whisper, type WizardStep } from "../components/FeishuWizard";
import { TeamFeishuOAuth } from "../components/TeamFeishuOAuth";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { RawReason } from "../components/RawReason";
import {
  FEISHU_CONNECTING_TEXT, FEISHU_REMIND_ADMIN_TEXT, botProblemText, botRawReasons, feishuConsoleVersionUrl,
  humanizeFeishuText, isBotConnecting, isMissingEndpoint, realFeishuName,
} from "../feishuText";
import { copyFeishuText, useFeishuFlow, useLivePoll, useNow } from "../feishuFlow";
import { useFeishuPing } from "../feishuPing";
import { TeamFeishuAdvanced } from "./TeamFeishuAdvanced";

export function formatRetryCountdown(nextRetryAt: number | null | undefined, nowMs: number): string | null {
  if (!nextRetryAt || nextRetryAt <= 0) return null;
  const remainSec = Math.ceil((nextRetryAt - nowMs) / 1000);
  if (remainSec <= 0) return "即将自动重试…";
  return `${remainSec} 秒后自动重试`;
}

type QrPollResult = Omit<FeishuQrPollResponse, "config"> & { auto_bind_skipped_reason?: string | null };

/**
 * 团队飞书，按角色分流：
 * - 普通成员：机器人没就绪只看等待卡；就绪后 2 步绑定，绑完看自己的总览。不请求也不渲染任何管理员内容；
 * - 管理员：3 步启用团队机器人，之后看健康总览，运维项全部折叠。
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
  const [binding, setBinding] = useState<HubFeishuMemberBinding | null>(null);
  const [identity, setIdentity] = useState<HubFeishuIdentityCheck | null>(null);
  const [bot, setBot] = useState<BotStatusSnapshot | null>(null);
  const [guide, setGuide] = useState<FeishuManualSetupGuide | null>(null);
  const [dispatches, setDispatches] = useState<HubFeishuDispatchSummary[]>([]);
  const [onboarding, setOnboarding] = useState<HubFeishuOnboarding | null>(null);
  /** 旧版团队中心没有实时进度接口，只能由管理员确认。 */
  const [oldHub, setOldHub] = useState(false);
  const [legacyHub, setLegacyHub] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const [loadErr, setLoadErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [replacing, setReplacing] = useState(false);
  const [rebinding, setRebinding] = useState(false);
  const [scopeSkipped, setScopeSkipped] = useState(false);
  const [identityOk, setIdentityOk] = useState(false);
  const [flow, setFlow] = useFeishuFlow(spaceId ?? "team");
  const alive = useRef(true);

  const isAdmin = hub?.user?.role === "admin";

  const loadBot = async () => {
    try {
      const st = await api.hub<{ status: BotStatusSnapshot; manual_guide?: FeishuManualSetupGuide; dispatches?: HubFeishuDispatchSummary[] }>(
        "GET", "/api/feishu/bot/status", undefined, spaceId,
      );
      if (!alive.current) return;
      setBot(st.status);
      setGuide(st.manual_guide ?? null);
      setDispatches(st.dispatches ?? []);
    } catch {
      if (alive.current) setBot(null);
    }
  };
  const loadBinding = async () => {
    const res = await api.hub<{ binding: HubFeishuMemberBinding | null; identity?: HubFeishuIdentityCheck | null }>(
      "GET", "/api/feishu/oauth/binding", undefined, spaceId,
    ).catch(() => null);
    if (!res || !alive.current) return;
    setBinding(res.binding ?? null);
    setIdentity(res.identity ?? null);
  };
  const loadOnboarding = async () => {
    try {
      const o = await api.hub<HubFeishuOnboarding>("POST", "/api/feishu/bot/onboarding", {}, spaceId);
      if (alive.current && o?.visibility) setOnboarding(o);
    } catch (e) {
      if (isMissingEndpoint(errText(e)) && alive.current) setOldHub(true);
    }
  };
  /** silent：后台刷新，不因一次网络抖动报错。 */
  const load = async (silent = false) => {
    try {
      const h = externalHub ?? (await api.hubState(spaceId));
      if (!alive.current) return;
      setHub(h);
      if (!h.connected) return;
      if (h.user?.role === "admin") {
        try {
          const res = await api.hub<{ config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>("GET", "/api/feishu/config", undefined, spaceId);
          setCfg(res.config);
          setCaps(res.capabilities);
          await Promise.all([loadBot(), loadBinding()]);
          setLoadErr(null);
          return;
        } catch (e) {
          if (!isMissingEndpoint(errText(e))) throw e;
          setLegacyHub(true);
        }
      }
      const res = await api.hub<{ feishu: HubFeishuCapabilities }>("GET", "/api/feishu/capabilities", undefined, spaceId);
      setCaps(res.feishu);
      await Promise.all([loadBot(), loadBinding()]);
      setLoadErr(null);
    } catch (e) {
      const st = await api.hubState(spaceId).catch(() => null);
      if (st && !st.connected) onAuthExpired?.();
      else if (!silent && alive.current) setLoadErr(errText(e));
    } finally {
      if (alive.current) setLoaded(true);
    }
  };
  const latestLoad = useRef(load);
  latestLoad.current = load;

  useEffect(() => {
    alive.current = true;
    void load();
    const onUpdated = () => void latestLoad.current(true);
    window.addEventListener("dp-hub-feishu-updated", onUpdated);
    const un = onHubEvent((ev) => {
      if (!spaceId || ev.space_id !== spaceId) return;
      if ((ev.kind === "event" && ev.event?.kind === "feishu_binding_updated") || (ev.kind === "signal" && ev.topic === "contacts.updated")) onUpdated();
    });
    return () => {
      alive.current = false;
      window.removeEventListener("dp-hub-feishu-updated", onUpdated);
      un.then((f) => f());
    };
  }, [spaceId, externalHub?.connected, externalHub?.url, externalHub?.user?.role]);

  const connected = Boolean(hub?.connected);
  const appBound = Boolean(caps?.mode === "configured" || (cfg?.app_id && cfg?.has_app_secret));
  const online = bot?.state === "connected";
  const retrying = Boolean(bot?.next_retry_at && (bot.state === "failed" || bot.state === "not_ready"));
  const scopeOpen = Boolean(cfg?.scope_confirmed ?? caps?.scope_confirmed) || onboarding?.visibility === "open";
  const chats = onboarding?.chats ?? [];
  // 仅用网页回调且开放了浏览器授权的团队收不到私聊口令，但成员仍可走浏览器授权
  const oauthOpen = Boolean(cfg?.oauth_redirect_confirmed ?? caps?.oauth_redirect_confirmed);
  const oauthOnly = appBound && !caps?.ws_enabled && oauthOpen;

  const adminWizard = isAdmin && !replacing && (flow === "active" || (flow === null && !appBound));
  const memberReady = appBound && (online || oauthOnly);
  const memberWizard = connected && !isAdmin && (flow === "active" || (flow === null && !binding));
  const ping = useFeishuPing({ scope: "team", spaceId, active: connected && Boolean(binding) && online, asAdmin: isAdmin });
  const diag = useFeishuDiag({ scope: "team", spaceId, connected: online, enabled: isAdmin && appBound && !adminWizard });

  useLivePoll(loadBot, connected && (isBotConnecting(bot?.state) || (adminWizard && appBound && !online)), 1500);
  useLivePoll(loadBot, connected && retrying, 3000);
  // 成员等管理员配好、管理员等同事可见与进群，都在后台自动确认
  useLivePoll(() => load(true), connected && loaded && !isAdmin && !memberReady, 5000);
  const waitScope = adminWizard && online && !scopeOpen && !scopeSkipped;
  const waitChat = adminWizard && online && (scopeOpen || scopeSkipped) && chats.length === 0;
  useLivePoll(loadOnboarding, isAdmin && !oldHub && waitScope, 3000);
  useLivePoll(loadOnboarding, isAdmin && !oldHub && waitChat, 4000);
  // 旧版团队中心没有实时进度，改用体检结果里的群列表
  useLivePoll(diag.run, isAdmin && oldHub && waitChat, 8000);
  useEffect(() => {
    if (isAdmin && online && !adminWizard) void loadOnboarding();
  }, [isAdmin, online, adminWizard]);
  // 向导一旦出现就记为进行中：口令、浏览器授权或后台事件任一途径绑定成功，都会继续到「核对身份」
  const memberStarted = loaded && memberWizard && memberReady && flow === null;
  useEffect(() => { if (memberStarted) setFlow("active"); }, [memberStarted]);
  const now = useNow(retrying);

  if (!hub && !loaded) return null;
  if (!connected) {
    return (
      <Group title="团队飞书" note="连接团队后即可绑定你的飞书账号。">
        <Row label="团队状态" desc="还没有连接团队">
          <span className="dot dot-n" /><span>未连接</span>
          <button type="button" className="btn small" onClick={() => actions.go({ kind: "team", connect: true })}>连接团队</button>
        </Row>
      </Group>
    );
  }
  if (!loaded) return <Group title="团队飞书"><Row label="正在读取团队飞书状态…" /></Group>;
  if (loadErr && !caps) {
    return (
      <Group title="团队飞书">
        <Row label="暂时读不到团队飞书状态" desc={humanizeFeishuText(loadErr)}>
          <button type="button" className="btn small" onClick={() => void load()}><Icon name="refresh" size={13} />重试</button>
        </Row>
      </Group>
    );
  }

  const brand = cfg?.brand === "lark" || caps?.brand === "lark" ? "lark" as const : "feishu" as const;
  // 飞书里只能按机器人真名搜到，DevPulse 内的显示名可能被改过
  const realName = (bot?.bot_name || onboarding?.bot_name || "").trim();
  const botName = realName || (cfg?.app_display_name || caps?.app_display_name || "").trim() || "团队机器人";
  const myName = realFeishuName(identity?.real_feishu_name) || realFeishuName(binding?.feishu_name) || hub?.user?.display_name?.trim() || "已绑定";
  const myTail = binding ? identity?.open_id_tail || binding.open_id.trim().slice(-4) : "";
  const wrongAccount = Boolean(binding && identity?.name_mismatch);
  const problem = botProblemText(bot);
  const groupNotice = `团队飞书机器人「${botName}」已启用。绑定只要 2 步：\n1. 打开 DevPulse「设置 → 飞书」，点「复制口令」\n2. 在飞书私聊「${botName}」，把口令发给它\n绑好后，在群里 @${botName} 就能提单。`;
  const remind = (
    <button type="button" className="btn small" onClick={() => copyFeishuText(FEISHU_REMIND_ADMIN_TEXT, "发给团队管理员即可")}>
      <Icon name="copy" size={13} />复制提醒发给管理员
    </button>
  );

  const refresh = async () => {
    window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
    await load(true);
  };
  const patchConfig = async (payload: Record<string, unknown>, title: string, desc?: string) => {
    setBusy(true);
    try {
      const res = await api.hub<{ config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>("PUT", "/api/feishu/config", payload, spaceId);
      setCfg(res.config);
      setCaps(res.capabilities);
      await loadBot();
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
      toast(title, desc, "success");
      return true;
    } catch (e) {
      if (!(await api.hubState(spaceId)).connected) onAuthExpired?.();
      else toastError(e, "保存团队飞书配置失败");
      return false;
    } finally {
      setBusy(false);
    }
  };
  const reconnect = async () => {
    setBusy(true);
    try {
      const res = await api.hub<{ status: BotStatusSnapshot }>("POST", "/api/feishu/bot/reconnect", undefined, spaceId);
      setBot(res.status);
      const bad = botProblemText(res.status);
      toast(bad ? "重连失败" : FEISHU_CONNECTING_TEXT, bad ?? undefined, bad ? "error" : "info");
    } catch (e) {
      toastError(e, "重连失败");
    } finally {
      setBusy(false);
    }
  };
  const onBound = (b: HubFeishuMemberBinding, i: HubFeishuIdentityCheck | null) => {
    setBinding(b);
    setIdentity(i);
    setRebinding(false);
    window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
  };
  const unbind = async (again: boolean) => {
    const ok = await confirmDialog(
      again ? "换绑飞书账号" : "解除我的飞书绑定",
      <p>{again ? "会先解除当前绑定，再给你一句新口令，用本人飞书发送即可。" : "解绑后机器人认不出你，认领时也不会自动填写飞书负责人。"}</p>,
      { okText: again ? "换绑" : "确认解绑", danger: true },
    );
    if (!ok) return;
    setBusy(true);
    try {
      await api.hub("DELETE", "/api/feishu/oauth/binding", undefined, spaceId);
      setBinding(null);
      setIdentity(null);
      setIdentityOk(false);
      if (!isAdmin) setFlow("active");
      else setRebinding(true);
      window.dispatchEvent(new CustomEvent("dp-hub-feishu-updated"));
    } catch (e) {
      toastError(e, "操作没有成功");
    } finally {
      setBusy(false);
    }
  };

  const mismatch = wrongAccount && (
    <div className="fw-rescue" role="alert" data-testid="feishu-mismatch">
      <b>这个飞书名字好像不是你</b>
      <p className="small">
        绑定的是「{myName}」，你在团队里叫「{hub?.user?.display_name ?? "当前账号"}」
        {identity?.collision_with ? `，而且和团队成员「${identity.collision_with}」同名，疑似绑错` : ""}。认领任务后，飞书表格会写上「{myName}」。
      </p>
      <button type="button" className="btn small" disabled={busy} onClick={() => void unbind(true)}>立即换绑本人飞书</button>
    </div>
  );
  const oauth = caps?.oauth_configured && (oauthOpen || caps.oauth_redirect_confirmed === undefined) && (
    <TeamFeishuOAuth spaceId={spaceId} isAdmin={isAdmin} brand={brand} appId={cfg?.app_id} confirmed={oauthOpen} bound={Boolean(binding)} onBound={() => void refresh()} />
  );

  // ---------------------------------------------------------------- 普通成员
  if (!isAdmin) {
    if (!memberReady && !binding) {
      return (
        <section className="fw" data-testid="team-feishu-waiting-card">
          <h4>{appBound ? "团队飞书机器人暂时不在线" : "团队飞书机器人还在准备中"}</h4>
          <p className="fw-lead">
            {appBound ? "请提醒团队管理员检查一下机器人，恢复后这里会自动解锁。" : "团队共用同一个机器人，你不需要自己创建。管理员启用后这里会自动解锁，发一句口令就能绑好。"}
          </p>
          <div className="fw-acts">{remind}</div>
          <Waiting>正在自动等待管理员完成设置</Waiting>
        </section>
      );
    }
    if (memberWizard) {
      const steps: WizardStep[] = [
        {
          key: "pair",
          title: "发口令认出账号",
          goal: "在飞书给机器人发一句口令",
          done: Boolean(binding),
          result: `已绑定你的飞书：${myName}${myTail ? `（尾号 …${myTail}）` : ""}`,
          body: oauthOnly
            ? <p className="fw-lead">你们团队用浏览器授权绑定，展开下方的「其他绑定方式」即可。</p>
            : <TeamPairPanel spaceId={spaceId} botName={realName} onBound={(b, i) => { setFlow("active"); onBound(b, i); }} />,
          waiting: oauthOnly ? null : "正在等你在飞书发送口令，发完这里会自动变绿",
          rescue: (
            <>
              <b>飞书里搜不到「{botName}」？</b>
              <p className="small">管理员可能还没把它对你开放，复制一句话提醒对方即可。</p>
              <b>发了没反应？</b>
              <p className="small">{online ? `请确认是在和「${botName}」的一对一私聊里发送，不是群里。` : "团队机器人当前未在线，请通知管理员点一下重连。"}</p>
              <div className="fw-acts">{remind}</div>
            </>
          ),
        },
        {
          key: "confirm",
          title: "核对身份",
          goal: "确认飞书名字是你本人",
          done: Boolean(binding) && (ping.confirmed || identityOk),
          result: ping.confirmed ? "飞书收发双向已通" : "身份已确认",
          body: (
            <>
              <p className="fw-lead">你的飞书：<b>{myName}</b>{myTail && `（尾号 …${myTail}）`}。认领任务时，会把这个名字写进飞书表格。</p>
              {mismatch}
              <div className="fw-acts">
                <button type="button" className="btn small primary fw-beacon" disabled={ping.busy || !online} onClick={() => void ping.send()}>
                  {ping.busy ? "发送中…" : ping.sent ? "再发一张确认卡" : "发一张确认卡到我的飞书"}
                </button>
                <button type="button" className="btn small" onClick={() => setIdentityOk(true)}>身份无误，完成绑定</button>
              </div>
              {ping.error && <p className="small bad" role="alert">{ping.error}</p>}
            </>
          ),
          waiting: ping.sent ? "正在等你在飞书点「确认收到」" : null,
          rescue: <><b>没收到卡片？</b><p className="small">在飞书打开和「{botName}」的私聊看看；名字没错的话，也可以直接点「身份无误，完成绑定」。</p></>,
        },
      ];
      return (
        <>
          <FeishuWizard
            title="绑定我的团队飞书"
            steps={steps}
            onLater={() => setFlow("later")}
            onFinish={() => setFlow(null)}
            finale={
              <ul className="fw-sum">
                <li><Icon name="check" size={13} /><span><b>机器人认得你了</b>认领任务会自动在飞书表格填上「{myName}」</span></li>
                <li><Icon name="check" size={13} /><span><b>群里可以提单</b>@{botName} 说清问题，就会进待认领池</span></li>
              </ul>
            }
          />
          {!binding && oauth}
        </>
      );
    }
    const gap = !binding ? "发一句口令认出你的账号" : flow === "later" ? "确认飞书名字是你本人" : null;
    return (
      <>
        {gap && <FeishuGapCard step={gap} onContinue={() => setFlow("active")} />}
        {binding && (
          <FeishuSteadyCard
            scope="team"
            name={botName}
            status={bot}
            canRepair={false}
            ping={{ ...ping, ready: online }}
            rows={[{
              key: "me", tone: wrongAccount ? "warn" : "ok", label: "我的飞书", value: <>{myName}{myTail && `（尾号 …${myTail}）`}</>,
              action: (
                <>
                  <button type="button" className="link small" disabled={busy} onClick={() => void unbind(true)}>换绑</button>
                  <button type="button" className="link small" disabled={busy} onClick={() => void unbind(false)}>解绑</button>
                </>
              ),
            }]}
            tips={teamTips(botName)}
          >
            {mismatch}
          </FeishuSteadyCard>
        )}
      </>
    );
  }

  // ---------------------------------------------------------------- 管理员
  if (legacyHub) {
    return (
      <Group title="团队飞书">
        <Row label="需要升级团队中心" desc="当前版本不支持在线设置飞书，请升级并重启团队中心。" />
      </Group>
    );
  }
  const consoleUrl = onboarding?.console_url || feishuConsoleVersionUrl(brand, cfg?.app_id);
  const scopesJson = guide?.scopes_import_json;
  const openConsole = (label: string, primary = true) => (
    <button type="button" className={"btn small" + (primary ? " primary fw-beacon" : "")} onClick={() => openUrl(consoleUrl).catch((e) => toastError(e, "打开失败"))}>
      <Icon name="external" size={13} />{label}
    </button>
  );
  const adopt = async () => {
    setReplacing(false);
    setScopeSkipped(false);
    setOnboarding(null);
    setFlow("active");
    await refresh();
  };
  const qr = (
    <FeishuQrStep<QrPollResult>
      defaultName="DevPulse 团队派活助手"
      replace={replacing}
      denied={
        <FeishuManualKeys scopesJson={scopesJson} onSave={async (app_id, app_secret) => { if (await patchConfig({ app_id, app_secret, ws_enabled: true }, "已保存，正在接通")) await adopt(); }} />
      }
      begin={async (b, name) => (await api.hub<{ registration: FeishuRegistrationView }>("POST", "/api/feishu/bot/register/begin", { brand: b, name }, spaceId)).registration}
      poll={(session_id) => api.hub<QrPollResult>("POST", "/api/feishu/bot/register/poll", { session_id }, spaceId)}
      cancel={() => api.hub("POST", "/api/feishu/bot/register/cancel", undefined, spaceId)}
      onDone={(res) => {
        if (res.auto_bind_skipped_reason) toast("没有自动绑定你的飞书", humanizeFeishuText(res.auto_bind_skipped_reason), "warn");
        void adopt();
      }}
    />
  );
  const clearAll = async () => {
    if (!(await confirmDialog("清空团队飞书配置", <p>清空后团队机器人将停止工作，成员绑定和群里的机器人都无法继续使用，个人飞书不受影响。</p>, { okText: "确认清空", danger: true }))) return;
    setBusy(true);
    try {
      const res = await api.hub<{ config: HubFeishuConfigView; capabilities: HubFeishuCapabilities }>("DELETE", "/api/feishu/config", undefined, spaceId);
      setCfg(res.config);
      setCaps(res.capabilities);
      setBot(null);
      setOnboarding(null);
      setFlow(null);
      await refresh();
      toast("已清空团队飞书配置", "重新扫码创建机器人后即可恢复", "info");
    } catch (e) {
      toastError(e, "清空配置失败");
    } finally {
      setBusy(false);
    }
  };
  const startReplace = async () => {
    const ok = await confirmDialog(
      "替换团队机器人（高风险操作）",
      <div>
        <p>替换后以下影响无法撤销，请确认：</p>
        <ul className="fw-list">
          <li>所有成员现有的飞书绑定将失效，需要重新用绑定口令绑定；</li>
          <li>原机器人在各个飞书群里将停止响应，新机器人需重新拉进群；</li>
          <li>新机器人需要重新在飞书后台对同事开放并发布。</li>
        </ul>
      </div>,
      { okText: "我了解影响，继续替换", danger: true },
    );
    if (ok) setReplacing(true);
  };

  if (replacing) {
    return (
      <section className="fw">
        <h4>换一个新的团队机器人</h4>
        <p className="fw-lead">扫码完成后，原机器人将停止工作。</p>
        {qr}
        <button type="button" className="link small" onClick={() => setReplacing(false)}>取消替换</button>
      </section>
    );
  }

  const more = (
    <FeishuMore label="高级与运维设置">
      {oauth}
      <TeamFeishuAdvanced
        key={cfg?.app_id}
        hubUrl={hub?.url ?? ""}
        cfg={cfg}
        caps={caps}
        manualGuide={guide}
        dispatches={dispatches}
        busy={busy}
        patchConfig={patchConfig}
        onReplace={() => void startReplace()}
        onClear={() => void clearAll()}
      />
    </FeishuMore>
  );
  const seenChats = chats.length ? chats : diag.diag?.chats ?? [];
  const confirmOpen = oldHub && (
    <button type="button" className="btn small" disabled={busy} onClick={() => void patchConfig({ scope_confirmed: true }, "已记录：机器人对同事开放")}>我已开放并发布</button>
  );

  if (adminWizard) {
    const steps: WizardStep[] = [
      {
        key: "scan",
        title: "扫码建机器人",
        goal: "用手机飞书扫一下，全团队共用这一个",
        done: appBound && online,
        result: `已接通「${botName}」${binding ? ` · 绑定：${myName}` : ""}`,
        body: !appBound ? qr : (
          <>
            <p className="fw-lead">{problem ?? "机器人已建好，正在接通。"}{retrying && ` ${formatRetryCountdown(bot?.next_retry_at, now) ?? ""}`}</p>
            {problem && (
              <div className="fw-acts">
                {bot?.state !== "unauthorized" && openConsole("打开飞书后台去发布")}
                {bot?.state === "unauthorized" && <button type="button" className="btn small primary" onClick={() => setReplacing(true)}>重新扫码</button>}
                <button type="button" className="btn small" disabled={busy} onClick={reconnect}><Icon name="refresh" size={13} />重连</button>
              </div>
            )}
            {bot && !caps?.ws_enabled && (
              <button type="button" className="btn small primary" disabled={busy} onClick={() => void patchConfig({ ws_enabled: true }, "正在接通飞书")}>启用团队飞书机器人</button>
            )}
            <RawReason lines={botRawReasons(bot)} />
          </>
        ),
        waiting: appBound && !problem && caps?.ws_enabled ? FEISHU_CONNECTING_TEXT : null,
        rescue: appBound ? (
          <><b>接通花的时间有点长</b><p className="small">请确认团队中心所在的服务器能上网，再点「重连」。</p><button type="button" className="btn small" disabled={busy} onClick={reconnect}>重连</button></>
        ) : (
          <>
            <b>手机提示没有权限创建？</b>
            <p className="small">你们公司的飞书管理员限制了创建机器人，可以请对方建好后填入密钥。</p>
            <FeishuManualKeys scopesJson={scopesJson} onSave={async (app_id, app_secret) => { if (await patchConfig({ app_id, app_secret, ws_enabled: true }, "已保存，正在接通")) await adopt(); }} />
          </>
        ),
      },
      {
        key: "open",
        title: "开放给同事",
        goal: "让同事在飞书里能搜到它",
        done: appBound && online && (scopeOpen || scopeSkipped),
        result: scopeOpen ? "已对同事开放" : "已跳过，等公司审批通过后生效",
        body: (
          <>
            <p className="fw-lead">现在只有你能看见它，开放后同事才能搜到、拉进群。</p>
            <ol className="fw-list">
              <li>打开飞书后台，点「创建版本」</li>
              <li>把「可用范围」改成「全部成员」或所在部门，点「发布」</li>
            </ol>
            <div className="fw-acts">
              {openConsole("打开飞书后台去开放并发布")}
              <button type="button" className="btn small" onClick={() => copyFeishuText(consoleUrl, "飞书后台链接")}><Icon name="copy" size={13} />复制后台链接</button>
              {confirmOpen}
              <Whisper>选全部成员，再发布</Whisper>
            </div>
            <button type="button" className="link small" onClick={() => setScopeSkipped(true)}>公司飞书需要审批？先继续下一步</button>
          </>
        ),
        waiting: oldHub ? null : onboarding?.pending_review ? "新版本正在等公司飞书管理员审批" : "正在自动检测，发布生效后会自动变绿",
        rescue: (
          <>
            <b>已经发布了还没变绿？</b>
            <p className="small">
              {onboarding?.visibility === "unknown"
                ? "这个机器人缺少查看自己可见范围的权限，暂时不能自动确认。有同事绑定成功后会自动变绿，也可以先继续下一步。"
                : "常见原因是改了范围但没点「发布」，或者还在等公司审批。"}
            </p>
          </>
        ),
      },
      {
        key: "group",
        title: "拉进首个群",
        goal: "把机器人拉进一个项目群",
        done: seenChats.length > 0,
        result: `已进入飞书群「${seenChats[0]?.name ?? ""}」`,
        body: (
          <>
            <p className="fw-lead">在飞书群里点「群设置 → 群机器人 → 添加机器人」，搜索并添加它。</p>
            <div className="fw-acts">
              <button type="button" className="btn small primary fw-beacon" onClick={() => copyFeishuText(botName, "在「添加机器人」里粘贴搜索")}><Icon name="copy" size={13} />复制机器人名</button>
              <Whisper>去群里粘贴搜索</Whisper>
            </div>
          </>
        ),
        waiting: "正在等机器人进群，进群后会自动变绿",
        rescue: (
          <>
            <b>拉不进群？</b>
            <p className="small">可能是还没对同事开放并发布，或者这个群只允许群主添加机器人。</p>
            <div className="fw-acts">{openConsole("打开飞书后台检查", false)}</div>
          </>
        ),
      },
    ];
    return (
      <>
        <FeishuWizard
          title="启用团队飞书"
          steps={steps}
          onLater={() => setFlow("later")}
          onFinish={() => setFlow(null)}
          finale={
            <>
              <ul className="fw-sum">
                <li><Icon name="check" size={13} /><span><b>机器人已进群</b>群里 @{botName} 就能提单，进待认领池</span></li>
                <li><Icon name="check" size={13} /><span><b>{scopeOpen ? "同事可以绑定了" : "等审批通过后同事即可绑定"}</b>每人发一句口令，2 步完成</span></li>
              </ul>
              <button type="button" className="btn small" onClick={() => copyFeishuText(groupNotice, "发到群里，同事照着做即可")}><Icon name="copy" size={13} />复制绑定指引发到群里</button>
            </>
          }
        />
        {appBound && more}
      </>
    );
  }

  const gap = !appBound ? "扫码创建团队机器人" : flow === "later" ? (!online ? "接通团队机器人" : !scopeOpen ? "把机器人开放给同事" : seenChats.length === 0 ? "把机器人拉进一个群" : null) : null;
  const gapCard = gap && <FeishuGapCard step={gap} onContinue={() => setFlow("active")} />;
  if (!appBound) return <>{gapCard}</>;

  const docs = diag.diag?.docs ?? [];
  const badDocs = docs.filter((d) => d.status !== "ok");
  const rows: HealthRow[] = [
    {
      key: "me", tone: !binding || wrongAccount ? "warn" : "ok", label: "我的飞书", value: binding ? <>{myName}{myTail && `（尾号 …${myTail}）`}</> : "还没绑定你本人",
      action: binding
        ? <button type="button" className="link small" disabled={busy} onClick={() => void unbind(true)}>换绑</button>
        : <button type="button" className="link small" onClick={() => setRebinding((v) => !v)}>{rebinding ? "收起" : "用口令绑定"}</button>,
    },
    {
      key: "scope", tone: scopeOpen ? "ok" : "warn", label: "同事可见", value: scopeOpen ? "已对同事开放" : onboarding?.pending_review ? "等公司审批" : onboarding?.visibility === "creator_only" ? "目前只有你能看见" : "还没确认",
      action: !scopeOpen && <>{confirmOpen}<button type="button" className="link small" onClick={() => setFlow("active")}>去开放 →</button></>,
    },
    {
      key: "chats", tone: seenChats.length ? "ok" : "idle", label: "飞书群", value: seenChats.length ? `已进 ${seenChats.length} 个群：${seenChats.slice(0, 3).map((c) => c.name).join("、")}` : "还没进群",
      action: <button type="button" className="link small" onClick={() => copyFeishuText(botName, "在群设置「添加机器人」里粘贴搜索")}>拉进新群</button>,
    },
    {
      key: "docs", tone: badDocs.length ? "warn" : docs.length ? "ok" : "idle", label: "表格和文档", value: badDocs.length ? `${badDocs.length} 篇读不到` : docs.length ? `${docs.length} 篇都能正常读取` : "还没有关联",
      action: <button type="button" className="link small" onClick={() => actions.go({ kind: "team" })}>在项目里管理 →</button>,
    },
  ];
  const countdown = retrying ? formatRetryCountdown(bot?.next_retry_at, now) : null;
  return (
    <>
      {gapCard}
      <FeishuSteadyCard
        scope="team"
        name={botName}
        status={bot}
        rows={rows}
        ping={{ ...ping, ready: online && Boolean(binding) }}
        diag={diag}
        scopesJson={scopesJson}
        canRepair
        onReconnect={caps?.ws_enabled ? reconnect : undefined}
        tips={teamTips(botName)}
      >
        {countdown && <p className="small muted" role="status">{countdown}</p>}
        {rebinding && !binding && (
          <section className="fw">
            <h4>绑定我的飞书</h4>
            <TeamPairPanel spaceId={spaceId} botName={realName} onBound={onBound} />
            <Waiting>正在等你在飞书发送口令</Waiting>
          </section>
        )}
        {mismatch}
        {more}
      </FeishuSteadyCard>
    </>
  );
}

function teamTips(bot: string) {
  return [
    { text: `群里提单：@${bot} #项目名 导出订单报 502`, copy: `@${bot} #项目名 导出订单报 502`, note: "只记到待认领池和飞书表格，不会自动跑任何人的电脑" },
    { text: `指派同事：@${bot} @同事 #项目名 帮忙看下登录超时`, copy: `@${bot} @同事 #项目名 帮忙看下登录超时` },
    { text: `私聊派活：直接给「${bot}」发一句话`, copy: "帮我看看登录为什么超时", note: "先由你的本机 AI 只读分析，确认后才会改代码" },
  ];
}
