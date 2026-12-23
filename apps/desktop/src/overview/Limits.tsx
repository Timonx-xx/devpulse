import { useEffect, useState } from "react";
import { api, errText, type Quota } from "../api";
import { onQuota } from "../store";
import { useNow } from "../time";
import { Icon } from "../components/Icon";

const PLAN: Record<string, string> = { free: "Free", go: "Go", plus: "Plus", pro: "Pro", team: "Team", business: "Business", enterprise: "Enterprise", edu: "Edu" };
const WHY: Record<string, string> = {
  rate_limit_reached: "已达到用量上限", workspace_owner_credits_depleted: "工作区点数已用完", workspace_member_credits_depleted: "你的点数已用完",
  workspace_owner_usage_limit_reached: "工作区已达到用量上限", workspace_member_usage_limit_reached: "你已达到工作区分配的上限", spend_control: "已达到支出上限",
};
const span = (m: number | null) => (m === null ? "当前周期" : m === 10080 ? "每周" : m === 43200 ? "每月" : m % 1440 === 0 ? `${m / 1440} 天` : m % 60 === 0 ? `${m / 60} 小时` : `${m} 分钟`);
function until(at: number, now: number) {
  const m = Math.max(0, Math.round((at - now) / 60000));
  return m < 1 ? "即将重置" : m < 60 ? `${m} 分钟后重置` : m < 1440 ? `${Math.floor(m / 60)} 小时 ${m % 60} 分后重置` : `${Math.floor(m / 1440)} 天 ${Math.floor((m % 1440) / 60)} 小时后重置`;
}
const when = (at: number) => { const d = new Date(at); return `${d.getMonth() + 1}月${d.getDate()}日 ${d.toTimeString().slice(0, 5)}`; };

/** codex 官方额度；停留在本页时每分钟刷新，执行中收到变化通知也会刷新（至多 5 秒一次）。 */
export function Limits() {
  const [q, setQ] = useState<Quota | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const now = useNow(true);
  const load = () => { setBusy(true); api.codexQuota().then((v) => { setQ(v); setError(null); }).catch((e) => setError(errText(e))).finally(() => setBusy(false)); };
  useEffect(() => {
    load();
    const t = setInterval(() => !document.hidden && load(), 60_000);
    let soon: ReturnType<typeof setTimeout> | undefined;
    const off = onQuota(() => { soon ??= setTimeout(() => { soon = undefined; load(); }, 5000); });
    return () => { clearInterval(t); clearTimeout(soon); off(); };
  }, []);

  if (!q) return <div className="ov-card ov-empty">{error ? <>读取额度失败：{error}<br /><button className="btn small" disabled={busy} onClick={load}>重试</button></> : "正在向 codex 查询…"}</div>;
  const hit = q.limits.find((l) => l.reached)?.reached;
  const stop = q.allowed === false || !!hit;
  return (
    <div className="us">
      <div className="lim-h">
        <span className={"dot " + (stop ? "dot-w" : "dot-ok")} /><b>{hit ? WHY[hit] ?? "已触及限额" : q.allowed === false ? "当前不可用" : "额度可用"}</b>
        <span>{q.plan ? `ChatGPT ${PLAN[q.plan] ?? q.plan}` : "codex"} · {when(q.fetched_at)} 更新{error && "，最近一次刷新失败"}</span>
        <button className="btn icon ghost" title="刷新" aria-label="刷新额度" disabled={busy} onClick={load}><Icon name="refresh" /></button>
      </div>
      {q.limits.map((l) => (
        <section key={l.id}>
          {q.limits.length > 1 && <h2 className="ov-sec">{l.name ?? (l.id === "codex" ? "codex" : l.id)}</h2>}
          <div className="lim">
            {l.windows.map((w, i) => {
              const used = Math.min(100, Math.max(0, Math.round(w.used_percent)));
              const lv = used >= 90 ? " bad" : used >= 75 ? " warn" : "";
              return (
                <div key={i} className="ov-card lim-c">
                  <span className="us-ttl">{span(w.minutes)}</span>
                  <div className="us-big"><b>{100 - used}</b><span>% 剩余</span></div>
                  <div className={"meter" + lv} role="meter" aria-label={`${span(w.minutes)}已用`} aria-valuemin={0} aria-valuemax={100} aria-valuenow={used}><i style={{ width: `${used}%` }} /></div>
                  <p>已用 {used}%{w.resets_at && <> · <span title={when(w.resets_at)}>{until(w.resets_at, now)}</span></>}</p>
                </div>
              );
            })}
            {l.windows.length === 0 && <div className="ov-card ov-empty">codex 没有返回这项限额的用量</div>}
          </div>
          {(l.credits_unlimited || l.credits) && <div className="ov-card lim-row"><span>额外点数</span><b>{l.credits_unlimited ? "不限" : l.credits}</b></div>}
        </section>
      ))}
      {q.limits.length === 0 && <div className="ov-card ov-empty">当前账号没有返回限额信息，例如使用 API 密钥登录时按量计费</div>}
      {q.resets > 0 && <div className="ov-card lim-row"><span>可用的额度重置<small>需在 codex 官方界面使用</small></span><b>{q.resets} 次</b></div>}
      <p className="fg-note">由本机 codex 用官方登录查询。DevPulse 只显示用量、重置时间与套餐，不读取凭据，也不保存或同步这些数据。</p>
    </div>
  );
}
