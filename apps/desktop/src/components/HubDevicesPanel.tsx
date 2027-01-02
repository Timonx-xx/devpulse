import { useEffect, useState } from "react";
import { api, errText, timeAgo, type HubSpaceState } from "../api";
import { formatHubDateTime } from "../hubConfig";
import { toast } from "../store";
import { confirmDialog } from "./Modals";

export interface HubDeviceSession {
  id: string;
  device: string | null;
  current: boolean;
  created_at: number;
  last_seen: number;
}

async function copyPairingCode(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    toast("已复制配对码", undefined, "success");
  } catch {
    toast("复制失败", "请手动选中配对码复制", "warn");
  }
}

export function HubDevicesPanel({
  team,
  compact = false,
  onPersonalChange,
}: {
  team: HubSpaceState;
  compact?: boolean;
  onPersonalChange?: (spaceId: string, personal: boolean) => void;
}) {
  const [devices, setDevices] = useState<HubDeviceSession[]>([]);
  const [issued, setIssued] = useState<{ code: string; expires_at: number } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [personal, setPersonal] = useState(Boolean(team.personal));
  const sid = team.space_id;

  const refresh = async () => {
    const data = await api.hub("GET", "/api/auth/sessions", undefined, sid);
    setDevices(data.devices ?? []);
    const isPersonal = data.personal === true;
    setPersonal(isPersonal);
    onPersonalChange?.(sid, isPersonal);
  };

  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  useEffect(() => {
    setPersonal(Boolean(team.personal));
    setIssued(null);
    void run(refresh);
  }, [sid]);

  useEffect(() => {
    if (!issued) return;
    const timer = setTimeout(() => setIssued(null), Math.max(0, issued.expires_at - Date.now()));
    return () => clearTimeout(timer);
  }, [issued]);

  return (
    <section className={compact ? "hub-dev-inline" : "card team-panel"}>
      <div className="team-panel-h">
        <div>
          <h3>{personal ? "个人 Hub" : team.name} · @{team.user?.username}</h3>
          <p className="muted small">{team.url}</p>
        </div>
        <button type="button" className="btn small" disabled={busy} onClick={() => run(refresh)}>刷新设备</button>
      </div>
      <p className={compact ? "muted small" : undefined}>
        在自己的另一台电脑选择「设备配对」，输入上方地址和配对码。配对后可使用你的全部账号权限，请勿发给他人。
      </p>
      <div className="team-panel-acts">
        <button
          type="button"
          className="btn primary small"
          disabled={busy}
          onClick={() =>
            run(async () => {
              setIssued(await api.hub("POST", "/api/pairing", undefined, sid));
            })
          }
        >
          {issued ? "重新生成" : "生成配对码"}
        </button>
        {issued && (
          <>
            <strong><code>{issued.code}</code></strong>
            <button type="button" className="btn small" onClick={() => void copyPairingCode(issued.code)}>复制</button>
            <span className="muted small">仅限一次 · {new Date(issued.expires_at).toLocaleTimeString()} 到期</span>
          </>
        )}
        <button
          type="button"
          className="btn small"
          disabled={busy}
          onClick={() =>
            run(async () => {
              await api.hub("DELETE", "/api/pairing", undefined, sid);
              setIssued(null);
              toast("已作废未用配对码", team.name, "success");
            })
          }
        >
          作废未用配对码
        </button>
      </div>
      {error && <div className="banner warn" role="alert">{error} · 请确认 Hub 支持设备配对。</div>}
      <p className="muted small">配对码 5 分钟内有效，生成新码会作废旧码。授权会话自连接起有效 30 天。</p>
      {devices.map((d) => (
        <div key={d.id} className="team-panel-h hub-dev-row">
          <div>
            <b>{d.current && "本机 · "}{d.device || "未命名设备"}</b>
            <p className="muted small">授权于 {formatHubDateTime(d.created_at)} · 最近使用 {timeAgo(d.last_seen)}</p>
          </div>
          {!d.current && (
            <button
              type="button"
              className="btn small danger"
              disabled={busy}
              onClick={async () => {
                if (!await confirmDialog("撤销设备授权", <p>断开 {d.device || "此设备"} 与当前 Hub 的会话？</p>, { danger: true, okText: "撤销" })) return;
                await run(async () => {
                  await api.hub("DELETE", "/api/auth/sessions/" + d.id, undefined, sid);
                  await refresh();
                });
              }}
            >
              撤销
            </button>
          )}
        </div>
      ))}
    </section>
  );
}
