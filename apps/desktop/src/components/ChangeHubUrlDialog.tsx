import { useEffect, useState } from "react";
import { api, errText, type HubProbeResult, type HubSpaceState, type HubSwitchResult } from "../api";
import { toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";

function isInsecureHttp(url: string): boolean {
  try {
    const { protocol, hostname } = new URL(url);
    return (
      protocol === "http:" &&
      !["localhost", "[::1]"].includes(hostname) &&
      !/^127\.\d+\.\d+\.\d+$/.test(hostname)
    );
  } catch {
    return false;
  }
}

export function ChangeHubUrlDialog({
  team,
  initialNewUrl,
  onClose,
  onSwitched,
}: {
  team: HubSpaceState;
  initialNewUrl?: string;
  onClose: () => void;
  onSwitched: (res: HubSwitchResult) => Promise<void> | void;
}) {
  const [newUrl, setNewUrl] = useState(initialNewUrl?.trim() || "");
  const [probing, setProbing] = useState(false);
  const [probe, setProbe] = useState<HubProbeResult | null>(null);
  const [probeErr, setProbeErr] = useState<string | null>(null);

  const [username, setUsername] = useState(team.user?.username ?? "");
  const [password, setPassword] = useState("");
  const [switching, setSwitching] = useState(false);
  const [switchErr, setSwitchErr] = useState<string | null>(null);

  const runProbe = async (targetUrl = newUrl) => {
    const clean = targetUrl.trim().replace(/\/+$/, "");
    if (!clean || !(clean.startsWith("http://") || clean.startsWith("https://"))) {
      setProbe(null);
      setProbeErr("请输入以 http:// 或 https:// 开头的新团队中心地址");
      return;
    }
    setProbing(true);
    setProbeErr(null);
    setSwitchErr(null);
    try {
      const res = await api.hubProbe(clean, team.team_id ?? null);
      setProbe(res);
    } catch (e) {
      setProbe(null);
      setProbeErr(errText(e));
    } finally {
      setProbing(false);
    }
  };

  useEffect(() => {
    if (initialNewUrl?.trim()) {
      void runProbe(initialNewUrl);
    }
  }, [initialNewUrl]);

  const cleanNew = newUrl.trim().replace(/\/+$/, "");
  const cleanCurrent = team.url.trim().replace(/\/+$/, "");
  const sameAsCurrent = cleanNew.toLowerCase() === cleanCurrent.toLowerCase();
  const probeMatchesCurrentInput = !!probe && probe.url.toLowerCase() === cleanNew.toLowerCase();
  const teamIdMismatch = probeMatchesCurrentInput && probe?.team_id_status === "mismatch";
  const canProceed = probeMatchesCurrentInput && !!probe?.can_switch_to && !sameAsCurrent && !switching;

  const doSwitch = async (withLogin: boolean) => {
    if (!canProceed) return;
    if (withLogin && (!username.trim() || password.length < 6)) {
      setSwitchErr("请填写用户名和至少 6 位密码后再重新登录，或选择「仅切换地址」");
      return;
    }
    setSwitching(true);
    setSwitchErr(null);
    try {
      const res = await api.hubChangeUrl(
        team.space_id,
        cleanNew,
        withLogin ? username.trim() : null,
        withLogin ? password : null,
      );
      toast(
        res.reauthenticated ? "已切换团队中心并重新登录" : "已更换团队中心地址",
        res.message,
        "success",
      );
      await onSwitched(res);
      onClose();
    } catch (e) {
      const msg = errText(e);
      setSwitchErr(msg);
      toastError(e, "切换中心地址失败");
    } finally {
      setSwitching(false);
    }
  };

  return (
    <Dialog
      title={`更换团队中心地址 · ${team.name}`}
      onClose={onClose}
      actions={
        <>
          <button type="button" className="btn" disabled={switching} onClick={onClose}>
            取消
          </button>
          <button
            type="button"
            className="btn"
            disabled={!canProceed}
            onClick={() => doSwitch(false)}
          >
            仅切换地址（稍后登录）
          </button>
          <button
            type="button"
            className="btn primary"
            disabled={!canProceed || !username.trim() || password.length < 6}
            onClick={() => doSwitch(true)}
          >
            {switching ? "正在切换并同步…" : "切换并重新登录"}
          </button>
        </>
      }
    >
      <div className="mig-stack">
        <div className="mig-meta-box">
          <div>
            <span className="muted small">当前地址：</span>
            <code>{team.url}</code>
          </div>
          <div>
            <span className="muted small">当前团队标识（team_id）：</span>
            <code>{team.team_id || "未记录（连接后自动补齐）"}</code>
          </div>
        </div>

        <p className="muted small">
          用于团队更换服务器、域名或端口后原地切到新 Hub。本机团队空间、本地仓库目录绑定与历史任务都会完整保留；切换前会强制校验目标中心的{" "}
          <code>team_id</code>，防止误连到其他团队。
        </p>

        <label className="field">
          <span>新团队中心地址</span>
          <div className="mig-inline">
            <input
              className="input"
              aria-label="新团队中心地址"
              value={newUrl}
              onChange={(e) => {
                setNewUrl(e.target.value);
                setSwitchErr(null);
              }}
              placeholder="例如 https://new-hub.example.com"
              disabled={switching}
            />
            <button
              type="button"
              className="btn small"
              disabled={probing || switching || !newUrl.trim()}
              onClick={() => runProbe()}
            >
              {probing ? "探测中…" : "测试连接并校验团队"}
            </button>
          </div>
        </label>

        {isInsecureHttp(cleanNew) && (
          <div className="banner warn small">HTTP 会明文传输密码和令牌，公网环境建议使用 HTTPS。</div>
        )}

        {sameAsCurrent && cleanNew && (
          <div className="banner warn small">新地址与当前团队中心地址相同，请输入迁移后的新地址。</div>
        )}

        {probeErr && (
          <div className="banner danger small" role="alert">
            <Icon name="alert" size={14} />
            <span className="banner-t">连接测试失败：{probeErr}</span>
          </div>
        )}

        {probeMatchesCurrentInput && probe && (
          <div
            className={
              "mig-probe-card " +
              (teamIdMismatch || !probe.protocol_ok || probe.closed
                ? "is-danger"
                : probe.can_switch_to
                  ? "is-ok"
                  : "is-warn")
            }
            role="status"
          >
            <div className="mig-probe-head">
              <b>
                {teamIdMismatch
                  ? "团队标识不一致（已拦截切换）"
                  : !probe.protocol_ok
                    ? "协议版本不兼容"
                    : probe.closed
                      ? "目标团队中心已关闭"
                      : !probe.initialized
                        ? "目标中心尚未导入数据"
                        : probe.team_id_status === "match"
                          ? "连接正常 · team_id 一致，可安全切换"
                          : "连接正常（旧空间未记录 team_id）"}
              </b>
              <span className="muted small">
                {probe.latency_ms} ms · v{probe.version || "?"} (Schema v{probe.schema})
              </span>
            </div>
            <div className="mig-probe-grid small">
              <span>目标团队：{probe.team_name || "（未命名）"}</span>
              <span>
                目标 team_id：<code>{probe.team_id || "无"}</code>
              </span>
            </div>
            {teamIdMismatch && (
              <p className="danger small" style={{ margin: "6px 0 0" }}>
                目标中心属于另一个团队，已阻止更换地址以防混用本地空间。如需加入其他团队，请使用右上角「连接其他团队」。
              </p>
            )}
            {!probe.protocol_ok && probe.protocol_error && (
              <p className="danger small" style={{ margin: "6px 0 0" }}>{probe.protocol_error}</p>
            )}
            {!probe.initialized && (
              <p className="muted small" style={{ margin: "6px 0 0" }}>
                该服务器还是空白 Hub，请等待超级管理员在「迁移向导」中完成数据导入后再切换。
              </p>
            )}
            {probe.migration_status === "frozen" && (
              <p className="muted small" style={{ margin: "6px 0 0" }}>
                提示：目标中心当前处于只读冻结态。
              </p>
            )}
          </div>
        )}

        <div className="mig-relogin-box">
          <div className="hook-title-row">
            <Icon name="shield" size={14} />
            <b>重新登录以立即同步（推荐）</b>
          </div>
          <p className="muted small" style={{ margin: "4px 0 8px" }}>
            整站迁移已保留你的原有用户名和密码，但旧登录令牌会在新中心自动作废。填写账号密码可一步切换并重新同步项目与共享知识库。
          </p>
          <div className="team-form-grid">
            <label className="field">
              <span>用户名</span>
              <input
                className="input"
                aria-label="重新登录用户名"
                value={username}
                onChange={(e) => setUsername(e.target.value)}
                disabled={switching}
              />
            </label>
            <label className="field">
              <span>密码</span>
              <input
                className="input"
                type="password"
                aria-label="重新登录密码"
                autoComplete="current-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && canProceed && username.trim() && password.length >= 6) {
                    void doSwitch(true);
                  }
                }}
                placeholder="输入你在本团队的登录密码"
                disabled={switching}
              />
            </label>
          </div>
        </div>

        {switchErr && (
          <div className="banner danger small" role="alert">
            <Icon name="alert" size={14} />
            <span className="banner-t">{switchErr}</span>
          </div>
        )}
      </div>
    </Dialog>
  );
}
