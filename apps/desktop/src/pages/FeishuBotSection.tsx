import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  type BotStatusSnapshot,
  type FeishuBotConfigView,
  type FeishuBrand,
  type FeishuRegistrationView,
  type ProjectView,
} from "../api";
import { toast, toastError } from "../store";
import { Group, Row } from "../components/Form";
import { FeishuBindGuide } from "../components/FeishuBindGuide";
import { FeishuPipeline } from "../components/FeishuPipeline";
import { Icon } from "../components/Icon";
import { RawReason } from "../components/RawReason";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import {
  BOT_STATE_META,
  FEISHU_CONNECTING_TEXT,
  FEISHU_SLOW_TEXT,
  botProblemText,
  botRawReasons,
  humanizeFeishuText,
  isBotConnecting,
  useSlowConnect,
} from "../feishuText";
import { groupProjects, projectOptions } from "../projects";

const BRAND_OPTIONS = [
  { value: "feishu", label: "飞书（国内版）" },
  { value: "lark", label: "Lark（国际版）" },
];

/** 已保存的默认项目可能是个人侧登记，保持其 ID 不变，避免静默切换任务所属空间。 */
function botProjectOptions(projects: ProjectView[], saved: string) {
  return projectOptions(groupProjects(projects).map((g) => ({ ...g, id: g.members.find((m) => m.id === saved)?.id ?? g.id })));
}

/** 设置页：个人飞书机器人。未绑定时只露出扫码创建；绑定后收起创建框，展示机器人卡与接入进度。 */
export function FeishuBotSection() {
  const [cfg, setCfg] = useState<FeishuBotConfigView | null>(null);
  const [projects, setProjects] = useState<ProjectView[]>([]);
  const [enabled, setEnabled] = useState(false);
  const [brand, setBrand] = useState<FeishuBrand>("feishu");
  const [appId, setAppId] = useState("");
  const [appSecret, setAppSecret] = useState("");
  const [defaultProjectId, setDefaultProjectId] = useState("");
  const [allowOthers, setAllowOthers] = useState(false);
  const [qrAppName, setQrAppName] = useState("DevPulse 个人派活助手");
  const [qr, setQr] = useState<FeishuRegistrationView | null>(null);
  const [qrStatusText, setQrStatusText] = useState("");
  const [justBound, setJustBound] = useState(false);
  const [showManual, setShowManual] = useState(false);
  const [replacing, setReplacing] = useState(false);
  const [busy, setBusy] = useState(false);
  const slowConnect = useSlowConnect(cfg?.status.state);
  const pollTimer = useRef<number | null>(null);

  const clearPoll = () => {
    if (pollTimer.current !== null) {
      window.clearTimeout(pollTimer.current);
      pollTimer.current = null;
    }
  };

  const load = async () => {
    try {
      const [c, ps] = await Promise.all([api.feishuBotConfig(), api.listProjects()]);
      setCfg(c);
      setProjects(ps.filter((p) => !!p.local_path));
      setEnabled(c.enabled);
      setBrand(c.brand);
      setAppId(c.app_id);
      setDefaultProjectId(c.default_project_id ?? "");
      setAllowOthers(c.allow_others);
    } catch (e) {
      toastError(e, "读取飞书机器人设置失败");
    }
  };

  useEffect(() => {
    load();
    const un = listen<BotStatusSnapshot>("dp-feishu-bot-status", (ev) => {
      setCfg((prev) => (prev ? { ...prev, status: ev.payload } : prev));
    });
    return () => {
      clearPoll();
      un.then((f) => f());
    };
  }, []);

  // 口令发给机器人后自动刷新，无需手动点
  const waitingPair = Boolean(cfg?.pairing && !cfg.owner_open_id);
  useEffect(() => {
    if (!waitingPair) return;
    const timer = window.setInterval(() => {
      api.feishuBotConfig().then(setCfg).catch(() => {});
    }, 3000);
    return () => window.clearInterval(timer);
  }, [waitingPair]);

  const schedulePoll = (sessionId: string, secs: number) => {
    clearPoll();
    pollTimer.current = window.setTimeout(async () => {
      try {
        const res = await api.feishuBotQrPoll(sessionId);
        if (res.status === "pending") {
          setQrStatusText("等待手机飞书扫码确认…");
          schedulePoll(sessionId, res.interval_secs ?? 5);
        } else if (res.status === "completed") {
          setQr(null);
          setQrStatusText("");
          setJustBound(true);
          setReplacing(false);
          toast("机器人创建成功", "正在接通飞书，接通后单聊即可使用", "success");
          if (res.config) {
            setCfg(res.config);
            setEnabled(res.config.enabled);
            setBrand(res.config.brand);
            setAppId(res.config.app_id);
          } else {
            await load();
          }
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

  const beginQr = async () => {
    setBusy(true);
    try {
      const reg = await api.feishuBotQrBegin({ brand, name: qrAppName });
      setQr(reg);
      setQrStatusText("请用手机飞书扫码");
      schedulePoll(reg.session_id, reg.interval_secs);
    } catch (e) {
      toastError(e, "获取二维码失败");
    } finally {
      setBusy(false);
    }
  };

  const cancelQr = async () => {
    clearPoll();
    setQr(null);
    setQrStatusText("");
    await api.feishuBotQrCancel().catch(() => {});
  };

  const save = async (opts?: { clearSecret?: boolean; reuseDocApp?: boolean; enabledOverride?: boolean }) => {
    setBusy(true);
    const nextEnabled = opts?.enabledOverride ?? enabled;
    try {
      const next = await api.feishuBotSaveConfig({
        enabled: nextEnabled,
        brand,
        app_id: opts?.reuseDocApp ? null : appId,
        app_secret: opts?.clearSecret || opts?.reuseDocApp ? null : (appSecret.trim() || null),
        clear_secret: !!opts?.clearSecret,
        reuse_doc_app: !!opts?.reuseDocApp,
        default_project_id: defaultProjectId || null,
        allow_others: allowOthers,
      });
      setCfg(next);
      setEnabled(next.enabled);
      setAppId(next.app_id);
      setAppSecret("");
      if (opts?.clearSecret) setJustBound(false);
      toast("飞书设置已保存", next.enabled ? "已开启接收飞书消息" : "已停止接收飞书消息", "success");
    } catch (e) {
      toastError(e, "保存飞书配置失败");
    } finally {
      setBusy(false);
    }
  };

  const genPairing = async () => {
    setBusy(true);
    try {
      const p = await api.feishuBotPairingCode();
      setCfg((prev) => (prev ? { ...prev, pairing: p } : prev));
      toast("绑定口令已生成", `在飞书私聊机器人发送：${p.command_hint}`, "success");
    } catch (e) {
      toastError(e, "获取绑定口令失败");
    } finally {
      setBusy(false);
    }
  };

  const unbindOwner = async () => {
    const ok = await confirmDialog(
      "解除我的飞书绑定",
      <p>解绑后机器人将停止接收任务，重新发一次绑定口令即可恢复。</p>,
      { okText: "解除绑定", danger: true },
    );
    if (!ok) return;
    setBusy(true);
    try {
      const next = await api.feishuBotUnbindOwner();
      setCfg(next);
      toast("已解除绑定", undefined, "info");
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  };

  const reconnect = async () => {
    setBusy(true);
    try {
      const st = await api.feishuBotReconnect();
      setCfg((prev) => (prev ? { ...prev, status: st } : prev));
      toast(FEISHU_CONNECTING_TEXT, undefined, "info");
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  };

  const copy = async (text: string, label: string) => {
    try {
      await navigator.clipboard.writeText(text);
      toast("已复制", label, "success");
    } catch (e) {
      toastError(e);
    }
  };

  if (!cfg) return null;
  const stMeta = BOT_STATE_META[cfg.status.state] ?? BOT_STATE_META.disconnected;
  const bound = Boolean(cfg.app_id && cfg.has_app_secret);
  // 「等待发布」由下方带直达按钮的提示卡说明，这里不重复
  const problem = cfg.status.state === "not_ready" ? null : botProblemText(cfg.status);
  const connecting = isBotConnecting(cfg.status.state);
  const botName = cfg.status.bot_name?.trim() || "个人机器人";
  const projectOptions = [
    { value: "", label: "使用首个本机项目，无项目时开启临时会话" },
    ...botProjectOptions(projects, defaultProjectId),
  ];

  return (
    <Group title="个人飞书机器人" note="任务只在你这台电脑上运行。">
      {bound && (
        <div data-testid="personal-feishu-bound-card">
          <Row
            stack={Boolean(problem)}
            label={botName}
            desc={cfg.status.state === "disconnected" ? "打开下方开关后即可接收飞书消息" : undefined}
          >
            <div className="feishu-ws-status-line">
              <span className={"dot " + stMeta.dot} />
              <span>{connecting && slowConnect ? FEISHU_SLOW_TEXT : stMeta.text}</span>
              {cfg.enabled && (
                <button className="btn small" disabled={busy || connecting} onClick={reconnect}>
                  <Icon name="refresh" size={13} />重连
                </button>
              )}
              {!replacing && (
                <button className="btn small" disabled={busy} onClick={() => setReplacing(true)}>
                  重新扫码更换
                </button>
              )}
            </div>
            {problem && (
              <div className="feishu-ws-error-box" role="status">
                <div className="feishu-ws-error-head">
                  <b>{problem}</b>
                </div>
                <RawReason lines={botRawReasons(cfg.status)} />
              </div>
            )}
          </Row>

          <Row
            label="我的飞书"
            desc={cfg.owner_open_id ? "只有你能让机器人执行敏感操作" : "把绑定口令私聊发给机器人，1 秒自动认出你"}
          >
            {cfg.owner_open_id ? (
              <>
                <span className="dot dot-ok" />
                <b>{cfg.owner_name || "已绑定"}</b>
                <button className="link danger" disabled={busy} onClick={unbindOwner}>解绑</button>
              </>
            ) : (
              <button className="btn small primary" disabled={busy} onClick={genPairing}>
                获取绑定口令
              </button>
            )}
          </Row>

          {cfg.pairing && !cfg.owner_open_id && (
            <Row label="绑定口令" desc="私聊发给机器人，1 小时内有效，输错 5 次需重新获取">
              <code className="feishu-uri">{cfg.pairing.command_hint}</code>
              <button className="btn small" onClick={() => copy(cfg.pairing!.command_hint, "去飞书私聊机器人发送即可")}>
                <Icon name="copy" size={13} />复制口令
              </button>
            </Row>
          )}

          <label className="fr">
            <div className="fr-t">
              接收飞书消息派活
              <small>DevPulse 运行时，在飞书给机器人发消息即可启动本机任务</small>
            </div>
            <input
              type="checkbox"
              className="switch"
              disabled={busy}
              checked={enabled}
              onChange={(e) => {
                const v = e.target.checked;
                setEnabled(v);
                save({ enabledOverride: v });
              }}
            />
          </label>
        </div>
      )}

      {(!bound || replacing) && (
        <Row
          stack
          label={bound ? "扫码创建新机器人并替换" : "扫码创建机器人"}
          desc={bound ? "扫码完成后原机器人将停止工作" : "用手机飞书扫一下，生成只听你指挥的专属机器人"}
        >
          <div className="feishu-secret-row">
            <input
              className="input"
              aria-label="机器人名称"
              value={qrAppName}
              onChange={(e) => setQrAppName(e.target.value)}
              placeholder="DevPulse 个人助手"
              disabled={!!qr}
            />
            <Select
              label="飞书平台"
              value={brand}
              onChange={(v) => setBrand(v as FeishuBrand)}
              options={BRAND_OPTIONS}
            />
            {!qr ? (
              <button className="btn small primary" disabled={busy} onClick={beginQr}>
                {bound ? "扫码创建并替换" : "扫码创建并绑定"}
              </button>
            ) : (
              <button className="btn small" onClick={cancelQr}>取消扫码</button>
            )}
            {bound && !qr && (
              <button className="btn small" onClick={() => {
                setReplacing(false);
                setBrand(cfg.brand);
              }}>取消更换</button>
            )}
          </div>

          {qr && (
            <div className="feishu-qr-box">
              <div
                className="feishu-qr-svg"
                aria-label="飞书扫码二维码"
                dangerouslySetInnerHTML={{ __html: qr.qr_svg }}
              />
              <div className="feishu-qr-meta">
                <b>{qrStatusText || "等待扫码…"}</b>
                <p className="muted small">
                  扫码的人会自动绑定为机器人的主人，接通后单聊即可使用。
                </p>
                <div className="feishu-secret-row">
                  <button className="btn small" onClick={() => openUrl(qr.qr_url).catch(() => {})}>
                    <Icon name="external" size={13} />浏览器打开
                  </button>
                  <button className="btn small" onClick={() => copy(qr.qr_url, "扫码链接")}>
                    <Icon name="copy" size={13} />复制链接
                  </button>
                </div>
              </div>
            </div>
          )}
        </Row>
      )}

      {bound && (
        <FeishuPipeline
          key={cfg.app_id}
          scope="personal"
          brand={cfg.brand}
          bound
          canVerify={Boolean(cfg.owner_open_id)}
          verifyBlockReason="先在上方用绑定口令绑定你的飞书，再发测试卡片。"
          status={cfg.status}
          scopesImportJson={cfg.manual_guide.scopes_import_json}
          onReconnect={reconnect}
          onCopy={copy}
        />
      )}

      <FeishuBindGuide
        scope="personal"
        brand={cfg.brand}
        appId={cfg.app_id}
        botName={cfg.status.bot_name}
        bound={bound}
        justBound={justBound}
        chatReady={cfg.status.state === "connected" && Boolean(cfg.owner_open_id)}
        status={cfg.status}
        onCopy={copy}
      />

      <Row label="高级设置" desc="默认项目、群成员权限与手动填写密钥">
        <button className="btn small" aria-expanded={showManual} onClick={() => setShowManual(!showManual)}>
          {showManual ? "收起高级设置" : "展开高级设置"}
        </button>
      </Row>

      {showManual && (
        <>
          <Row label="默认项目" desc="消息中未指定 #项目名 时使用">
            <Select
              label="默认项目"
              value={defaultProjectId}
              onChange={setDefaultProjectId}
              options={projectOptions}
            />
          </Row>

          <label className="fr">
            <div className="fr-t">
              允许群成员发起任务
              <small>关闭时仅限本人发起，敏感操作始终由本人审批</small>
            </div>
            <input
              type="checkbox"
              className="switch"
              checked={allowOthers}
              onChange={(e) => setAllowOthers(e.target.checked)}
            />
          </label>

          <Row stack label="机器人 App ID" desc="手工建应用或复用文档应用时填写">
            <div className="feishu-secret-row">
              <input
                className="input"
                aria-label="机器人 App ID"
                value={appId}
                onChange={(e) => setAppId(e.target.value)}
                placeholder="cli_xxxxxxxxxxxxxxxx"
              />
              <button className="btn small" disabled={busy} onClick={() => save({ reuseDocApp: true })}>
                复用文档应用
              </button>
            </div>
          </Row>
          <Row
            stack
            label="机器人 App Secret"
            desc={cfg.has_app_secret ? "已加密保存，留空不变" : "粘贴 App Secret"}
          >
            <div className="feishu-secret-row">
              <input
                className="input"
                type="password"
                aria-label="机器人 App Secret"
                autoComplete="off"
                value={appSecret}
                onChange={(e) => setAppSecret(e.target.value)}
                placeholder={cfg.has_app_secret ? "••••••••••••（已安全保存）" : "粘贴 App Secret"}
              />
              {cfg.has_app_secret && (
                <button className="link danger" disabled={busy} onClick={() => save({ clearSecret: true })}>
                  清除密钥
                </button>
              )}
            </div>
          </Row>
          <Row stack label="手动建应用批量导入权限 JSON" desc="在飞书开放平台批量导入权限，将事件与回调设为长连接接收">
            <div className="feishu-secret-row">
              <button
                className="btn small"
                onClick={() => copy(JSON.stringify(cfg.manual_guide.scopes_import_json, null, 2), "权限导入 JSON")}
              >
                <Icon name="copy" size={13} />复制权限 JSON
              </button>
              <button className="btn small primary" disabled={busy} onClick={() => save()}>
                {busy ? "保存中…" : "保存高级设置"}
              </button>
            </div>
          </Row>
        </>
      )}
    </Group>
  );
}
