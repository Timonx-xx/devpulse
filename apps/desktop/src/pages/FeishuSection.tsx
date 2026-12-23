import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, timeAgo, type FeishuConfigView, type FeishuOAuthStart } from "../api";
import { actions, activeTeamOf, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { FeishuBotSection } from "./FeishuBotSection";
import { TeamFeishuSection } from "./TeamFeishuSection";

const INTERVALS = [
  { value: "60", label: "每 1 分钟" },
  { value: "180", label: "每 3 分钟" },
  { value: "300", label: "每 5 分钟（推荐）" },
  { value: "900", label: "每 15 分钟" },
  { value: "1800", label: "每 30 分钟" },
];

/**
 * 设置页独立入口「飞书绑定」：
 * - 按当前空间自动分开显示个人版或团队版，互不混杂；
 * - 默认只露出扫码创建并绑定 + 启用开关 + 状态；
 * - App ID / App Secret / OAuth / 回调地址 / 令牌等高级项统一折叠隐藏。
 */
export function FeishuSection() {
  const activeTeam = useStore(activeTeamOf);
  if (activeTeam) {
    return (
      <>
        <div className="banner info" style={{ marginBottom: 12 }}>
          <Icon name="team" />
          <span className="banner-t">
            当前为团队空间「<b>{activeTeam.name}</b>」，此处仅管理该团队的飞书绑定。如需配置个人版飞书，请从左上角空间切换器切回「个人空间」。
          </span>
        </div>
        <TeamFeishuSection spaceId={activeTeam.space_id} />
      </>
    );
  }

  return (
    <>
      <div className="banner info" style={{ marginBottom: 12 }}>
        <Icon name="device" />
        <span className="banner-t">
          当前为「<b>个人空间</b>」，此处仅管理本机个人版飞书绑定。如需配置团队飞书，请先切换到对应团队空间。
        </span>
      </div>
      <FeishuBotSection />
      <PersonalFeishuAdvanced />
    </>
  );
}

/** 个人版高级项（默认折叠）：文档只读 OAuth 身份绑定、手动 App ID / Secret 与回调端口。 */
function PersonalFeishuAdvanced() {
  const [open, setOpen] = useState(false);
  const [cfg, setCfg] = useState<FeishuConfigView | null>(null);
  const [appId, setAppId] = useState("");
  const [appSecret, setAppSecret] = useState("");
  const [oauthPort, setOauthPort] = useState("17879");
  const [busy, setBusy] = useState(false);
  const [oauthFlow, setOauthFlow] = useState<FeishuOAuthStart | null>(null);
  const [manualCode, setManualCode] = useState("");
  const [showGuide, setShowGuide] = useState(false);

  const load = async () => {
    try {
      const c = await api.feishuConfig();
      setCfg(c);
      setAppId(c.app_id);
      setOauthPort(String(c.oauth_port));
    } catch {
      /* 忽略 */
    }
  };

  useEffect(() => {
    load();
    const un = listen<{ ok: boolean; identity?: { name: string }; error?: string }>("dp-feishu-oauth", (ev) => {
      setOauthFlow(null);
      if (ev.payload.ok) {
        toast("飞书身份绑定成功", ev.payload.identity?.name ?? "", "success");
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
        oauth_port: Number(oauthPort) || 17879,
      });
      setCfg(next);
      setAppSecret("");
      toast("高级配置已保存", clearSecret ? "已清除本机加密存储的 App Secret" : "凭据已加密写入独立保险箱", "success");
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
      toast("已在浏览器打开飞书授权页", "完成同意后会自动回跳 DevPulse", "info");
    } catch (e) {
      toastError(e, "发起 OAuth 授权失败");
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
      toast("飞书身份绑定成功", id.name, "success");
      await load();
    } catch (e) {
      toastError(e, "换取令牌失败");
    } finally {
      setBusy(false);
    }
  };

  const unbind = async () => {
    if (!(await confirmDialog("解除飞书 OAuth 授权", <p>将清除本机加密保存的 OAuth 令牌。</p>, { danger: true, okText: "解除绑定" }))) return;
    setBusy(true);
    try {
      await api.feishuOAuthUnbind();
      toast("已解除飞书 OAuth 授权", undefined, "info");
      await load();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  };

  if (!cfg) return null;
  const redirectPreview = `http://127.0.0.1:${Number(oauthPort) || cfg.oauth_port}/feishu/oauth/callback`;

  return (
    <Group title="高级设置（个人文档应用 / OAuth / 回调）">
      <Row
        label="手动凭证与 OAuth 授权"
        desc={
          cfg.identity
            ? `已授权个人文档身份：${cfg.identity.name}（${cfg.app_id || "未填 App ID"}）`
            : cfg.app_id
              ? `已配置 App ID：${cfg.app_id}，默认折叠`
              : "仅在需要独立配置飞书文档读取应用或手动填写 App ID / Secret / OAuth 回调时展开"
        }
      >
        <button className="btn small" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
          {open ? "收起高级设置" : "展开高级设置"}
        </button>
      </Row>

      {open && (
        <>
          <Row stack label="App ID" desc="飞书开放平台自建应用的凭证与基础信息（如 cli_xxxxxxxx）">
            <input className="input" aria-label="飞书 App ID" value={appId} onChange={(e) => setAppId(e.target.value)} placeholder="cli_xxxxxxxxxxxxxxxx" />
          </Row>
          <Row
            stack
            label="App Secret"
            desc={cfg.has_app_secret ? `已加密保存（${cfg.storage_backend}；留空保持不变）` : "填写后加密落盘，绝不明文回显"}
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
          <Row label="本地回调端口" desc="默认 17879，冲突时可更换（1024–65535）">
            <input className="input feishu-port" type="number" min={1024} max={65535} value={oauthPort} onChange={(e) => setOauthPort(e.target.value)} />
          </Row>
          <Row label="保存与验证">
            <button className="btn small" disabled={busy || !cfg.app_id || !cfg.has_app_secret} onClick={testConn}>测试连接</button>
            <button className="btn small primary" disabled={busy || !appId.trim()} onClick={() => saveConfig(false)}>
              {busy ? "保存中…" : "保存配置"}
            </button>
          </Row>

          {cfg.identity ? (
            <Row label="OAuth 身份绑定" desc={`open_id：${cfg.identity.open_id} · 绑定于 ${timeAgo(cfg.identity.bound_at)}`}>
              <span className="dot dot-ok" /><b>{cfg.identity.name}</b>
              <button className="btn small" disabled={busy} onClick={startOAuth}>重新授权</button>
              <button className="link danger" disabled={busy} onClick={unbind}>解绑</button>
            </Row>
          ) : (
            <Row label="OAuth 身份绑定" desc="用于按本人权限读取私有飞书文档及精准识别 @我">
              <button className="btn small primary" disabled={busy || !cfg.app_id || !cfg.has_app_secret} onClick={startOAuth}>
                <Icon name="external" size={13} />打开飞书授权
              </button>
            </Row>
          )}

          {oauthFlow && (
            <Row stack label="等待浏览器回跳…" desc="若回调被拦截，可复制授权链接手动打开或粘贴回跳 URL / 授权码">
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
  );
}

/**
 * 设置页独立入口「飞书文档」：
 * 只负责飞书文档同步策略与文档绑定管理入口，不再混杂应用凭据与飞书账号绑定。
 */
export function FeishuDocsSettings() {
  const activeTeam = useStore(activeTeamOf);
  const [cfg, setCfg] = useState<FeishuConfigView | null>(null);
  const [pollEnabled, setPollEnabled] = useState(true);
  const [pollInterval, setPollInterval] = useState("300");
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    api.feishuConfig().then((c) => {
      setCfg(c);
      setPollEnabled(c.poll_enabled);
      setPollInterval(String(c.poll_interval_secs));
    }).catch(() => {});
  }, []);

  const savePoll = async (nextEnabled: boolean, nextInterval: string) => {
    if (!cfg) return;
    setPollEnabled(nextEnabled);
    setPollInterval(nextInterval);
    setBusy(true);
    try {
      const saved = await api.feishuSaveConfig({
        app_id: cfg.app_id,
        poll_enabled: nextEnabled,
        poll_interval_secs: Number(nextInterval) || 300,
      });
      setCfg(saved);
      toast("飞书文档同步设置已保存", undefined, "success");
    } catch (e) {
      toastError(e, "保存文档同步设置失败");
    } finally {
      setBusy(false);
    }
  };

  if (activeTeam) {
    return (
      <Group
        title={`团队飞书文档绑定 · ${activeTeam.name}`}
        note="团队空间下飞书文档/多维表按项目隔离绑定，由团队中心统一拉取并同步到待认领池与项目共享知识库（支持无限分页多子表同步）。"
      >
        <Row label="项目飞书源管理" desc="在团队「项目」页为每个项目绑定缺陷表、需求多维表或云文档">
          <button className="btn small primary" onClick={() => actions.go({ kind: "team" })}>
            <Icon name="team" size={13} />前往团队项目配置…
          </button>
        </Row>
        <Row label="同步方式" desc="团队中心自动监听飞书文档变更事件，并每 2 分钟执行一次增量兜底同步">
          <span className="pill team-st-ok">中心自动同步</span>
        </Row>
      </Group>
    );
  }

  return (
    <Group
      title="个人飞书文档同步"
      note="此处仅管理本机飞书文档/多维表的同步频率与绑定入口；应用与飞书账号绑定已拆至左侧「飞书绑定」。"
    >
      <Row label="文档与多维表绑定" desc="为本机项目绑定飞书 Buglist、需求多维表、云文档或知识库（支持多子表与超 5 页完整分页）">
        <button className="btn small primary" onClick={() => actions.go({ kind: "feishu" })}>
          <Icon name="file" size={13} />管理文档绑定…
        </button>
      </Row>
      <label className="fr">
        <div className="fr-t">
          启用后台本地文档轮询
          <small>按周期自动检测已绑定文档的新评论、@提及、Buglist/需求变更并更新知识库</small>
        </div>
        <input
          type="checkbox"
          className="switch"
          disabled={busy || !cfg}
          checked={pollEnabled}
          onChange={(e) => savePoll(e.target.checked, pollInterval)}
        />
      </label>
      <Row label="轮询间隔">
        <Select
          label="轮询间隔"
          value={pollInterval}
          onChange={(v) => savePoll(pollEnabled, v)}
          options={INTERVALS}
        />
      </Row>
    </Group>
  );
}
