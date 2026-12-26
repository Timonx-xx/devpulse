import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  type BotConnectionState,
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
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { groupProjects, projectOptions } from "../projects";

const STATE_LABEL: Record<BotConnectionState, { text: string; dot: string }> = {
  connected: { text: "已连接", dot: "dot-ok" },
  connecting: { text: "正在连接…", dot: "dot-warn" },
  reconnecting: { text: "断线重连中…", dot: "dot-warn" },
  not_ready: { text: "待应用发布或开启长连接", dot: "dot-warn" },
  unauthorized: { text: "凭据无效，已停止重试", dot: "dot-bad" },
  failed: { text: "连接失败，等待重试", dot: "dot-bad" },
  disconnected: { text: "未启动", dot: "dot-n" },
};

const BRAND_OPTIONS = [
  { value: "feishu", label: "飞书（国内版）" },
  { value: "lark", label: "Lark（国际版）" },
];

/** 已保存的默认项目可能是个人侧登记，保持其 ID 不变，避免静默切换任务所属空间。 */
function botProjectOptions(projects: ProjectView[], saved: string) {
  return projectOptions(groupProjects(projects).map((g) => ({ ...g, id: g.members.find((m) => m.id === saved)?.id ?? g.id })));
}

/** 设置页：个人版飞书派活（扫码一步创建自建应用 + 本机 WebSocket 长连接收事件 + 卡片回复）。 */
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
  const [busy, setBusy] = useState(false);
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

  const schedulePoll = (sessionId: string, secs: number) => {
    clearPoll();
    pollTimer.current = window.setTimeout(async () => {
      try {
        const res = await api.feishuBotQrPoll(sessionId);
        if (res.status === "pending") {
          setQrStatusText("等待手机飞书扫码确认创建应用…");
          schedulePoll(sessionId, res.interval_secs ?? 5);
        } else if (res.status === "completed") {
          setQr(null);
          setQrStatusText("");
          setJustBound(true);
          toast("扫码建应用成功", res.message ?? "已连接飞书", "success");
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
          toast("扫码创建未完成", res.message ?? res.status, res.status === "denied" ? "info" : "warn");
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
      setQrStatusText("用手机飞书扫码创建应用并授权连接");
      schedulePoll(reg.session_id, reg.interval_secs);
    } catch (e) {
      toastError(e, "获取扫码建应用二维码失败");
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
      toast("飞书绑定设置已保存", next.enabled ? "已启用连接" : "已关闭连接", "success");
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
      toast("已生成 6 位认领码", `请在飞书单聊机器人发送：${p.command_hint}`, "success");
    } catch (e) {
      toastError(e, "生成认领码失败");
    } finally {
      setBusy(false);
    }
  };

  const unbindOwner = async () => {
    const ok = await confirmDialog(
      "解除机器人绑定",
      <p>解绑后机器人将停止接收任务，重新扫码或使用认领码即可恢复。</p>,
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
      toast("已触发重连", "正在重新连接飞书", "info");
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
  const stMeta = STATE_LABEL[cfg.status.state] ?? STATE_LABEL.disconnected;
  const projectOptions = [
    { value: "", label: "使用首个本机项目，无项目时开启临时会话" },
    ...botProjectOptions(projects, defaultProjectId),
  ];

  return (
    <Group
      title="个人版飞书绑定"
      note="用手机飞书扫码创建应用并绑定你的账号。"
    >
      <Row
        label="连接状态"
        desc={
          cfg.status.reason
            ? cfg.status.reason
            : cfg.status.bot_name
              ? `机器人：${cfg.status.bot_name}${cfg.owner_name ? ` · 已绑定：${cfg.owner_name}` : ""}`
              : cfg.owner_name
                ? `已绑定：${cfg.owner_name}`
                : "创建应用后开启连接"
        }
      >
        <span className={"dot " + stMeta.dot} />
        <span>{stMeta.text}</span>
        {cfg.enabled && cfg.app_id && cfg.has_app_secret && (
          <button className="btn small" disabled={busy} onClick={reconnect}>
            <Icon name="refresh" size={13} />重连
          </button>
        )}
      </Row>

      <label className="fr">
        <div className="fr-t">
          启用个人飞书机器人
          <small>单聊机器人或在群里 @它，即可在本机启动任务</small>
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

      <Row
        stack
        label="扫码创建并绑定"
        desc="扫码账号将成为机器人的唯一所有者"
      >
        <div className="feishu-secret-row">
          <input
            className="input"
            aria-label="扫码创建的应用名称"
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
              扫码创建并绑定
            </button>
          ) : (
            <button className="btn small" onClick={cancelQr}>取消扫码</button>
          )}
        </div>

        {qr && (
          <div className="feishu-qr-box">
            <div
              className="feishu-qr-svg"
              aria-label="飞书扫码创建应用二维码"
              dangerouslySetInnerHTML={{ __html: qr.qr_svg }}
            />
            <div className="feishu-qr-meta">
              <b>{qrStatusText || "等待扫码…"}</b>
              <p className="muted small">
                默认仅创建者可用，请在飞书开放平台调整可用范围并发布版本。
              </p>
              <div className="feishu-secret-row">
                <button className="btn small" onClick={() => openUrl(qr.qr_url).catch(() => {})}>
                  <Icon name="external" size={13} />浏览器打开
                </button>
                <button className="btn small" onClick={() => copy(qr.qr_url, "扫码注册链接")}>
                  <Icon name="copy" size={13} />复制链接
                </button>
              </div>
            </div>
          </div>
        )}
      </Row>

      <FeishuPipeline
        scope="personal"
        brand={cfg.brand}
        bound={Boolean(cfg.app_id && cfg.has_app_secret)}
        canVerify={Boolean(cfg.owner_open_id)}
        verifyBlockReason="请先完成扫码绑定或在高级设置中用 6 位认领码绑定个人账号后，再发送验证消息测试。"
        status={cfg.status}
        scopesImportJson={cfg.manual_guide.scopes_import_json}
        onReconnect={reconnect}
        onCopy={copy}
      />

      <FeishuBindGuide
        scope="personal"
        brand={cfg.brand}
        appId={cfg.app_id}
        botName={cfg.status.bot_name || qrAppName}
        bound={Boolean(cfg.app_id && cfg.has_app_secret)}
        justBound={justBound}
        status={cfg.status}
        onCopy={copy}
      />

      <Row label="高级设置" desc="手动配置凭据、认领码和默认项目">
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

          <Row
            label="绑定账号"
            desc={
              cfg.owner_open_id
                ? "仅绑定账号可审批敏感操作"
                : "请在机器人单聊中发送 pair <认领码>"
            }
          >
            {cfg.owner_open_id ? (
              <>
                <span className="dot dot-ok" />
                <b>{cfg.owner_name || cfg.owner_open_id}</b>
                <button className="link danger" disabled={busy} onClick={unbindOwner}>解绑</button>
              </>
            ) : (
              <button className="btn small" disabled={busy || !cfg.app_id || !cfg.has_app_secret} onClick={genPairing}>
                生成 6 位认领码
              </button>
            )}
          </Row>

          {cfg.pairing && !cfg.owner_open_id && (
            <Row label="待认领口令" desc="请单聊发送，1 小时内有效，输错 5 次将锁定">
              <code className="feishu-uri">{cfg.pairing.command_hint}</code>
              <button className="btn small" onClick={() => copy(cfg.pairing!.command_hint, "认领口令")}>
                <Icon name="copy" size={13} />复制
              </button>
            </Row>
          )}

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
