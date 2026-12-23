import { useEffect, useRef, useState } from "react";
import { api, errText, timeAgo, type AgentQuotaCard, type AgentQuotaWindow } from "../api";
import { Icon } from "../components/Icon";
import { onQuota } from "../store";
import { useNow } from "../time";

const PLAN: Record<string, string> = {
  free: "Free",
  go: "Go",
  plus: "Plus",
  pro: "Pro",
  max: "Max",
  team: "Team",
  business: "Business",
  enterprise: "Enterprise",
  edu: "Edu",
};

const WHY: Record<string, string> = {
  rate_limit_reached: "已达到用量上限",
  workspace_owner_credits_depleted: "工作区点数已用完",
  workspace_member_credits_depleted: "你的点数已用完",
  workspace_owner_usage_limit_reached: "工作区已达到用量上限",
  workspace_member_usage_limit_reached: "你已达到工作区分配的上限",
  spend_control: "已达到支出上限",
};

const WD = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];

/** 5 小时窗口 / 每周窗口 / N 小时窗口 / N 天窗口。 */
function windowTitle(minutes: number): string {
  if (minutes === 300) return "5 小时窗口";
  if (minutes === 10_080) return "每周窗口";
  if (minutes === 43_200) return "每月窗口";
  if (minutes < 1440) return `${Math.max(1, Math.round(minutes / 60))} 小时窗口`;
  return `${Math.max(1, Math.round(minutes / 1440))} 天窗口`;
}

function sameLocalDay(a: Date, b: Date): boolean {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
}

function hhmm(d: Date): string {
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

/**
 * 窗口重置文案：
 * - 无重置时间 → 「使用后开始计时」
 * - 当天重置 → 「16:40 重置 · 还有 3 小时 20 分」
 * - 跨日重置（超过 1 天窗口）→ 「周一 09:43 重置」
 */
function resetLine(w: AgentQuotaWindow, nowMs: number): string {
  if (!w.resets_at) return "使用后开始计时";
  const d = new Date(w.resets_at);
  const now = new Date(nowMs);
  const time = hhmm(d);
  const at = sameLocalDay(d, now) ? `${time} 重置` : `${WD[d.getDay()]} ${time} 重置`;
  if (w.minutes > 1440) return at;
  const mins = Math.max(1, Math.ceil((w.resets_at - nowMs) / 60_000));
  if (mins < 60) return `${at} · 还有 ${mins} 分`;
  const h = Math.floor(mins / 60);
  const m = mins % 60;
  return m ? `${at} · 还有 ${h} 小时 ${m} 分` : `${at} · 还有 ${h} 小时`;
}

function timeLeftPercent(w: AgentQuotaWindow, nowMs: number): number {
  if (!w.resets_at || w.minutes <= 0) return 100;
  const totalMs = w.minutes * 60_000;
  return Math.min(100, Math.max(0, Math.round(((w.resets_at - nowMs) / totalMs) * 100)));
}

function formatPlan(plan: string | null): string | null {
  if (!plan) return null;
  const key = plan.toLowerCase();
  return PLAN[key] ?? plan.charAt(0).toUpperCase() + plan.slice(1);
}

/** DevPulse 原创几何徽标（按 Agent 区分底色与字母，不复用第三方素材）。 */
function AgentMonogram({ agent, name }: { agent: string; name: string }) {
  const palette: Record<string, { bg: string; fg: string; abbr: string }> = {
    codex: { bg: "var(--lim-bg-codex)", fg: "var(--lim-fg-codex)", abbr: "CX" },
    antigravity: { bg: "var(--lim-bg-agy)", fg: "var(--lim-fg-agy)", abbr: "AG" },
    claude: { bg: "var(--lim-bg-claude)", fg: "var(--lim-fg-claude)", abbr: "CL" },
    gemini: { bg: "var(--lim-bg-gemini)", fg: "var(--lim-fg-gemini)", abbr: "GM" },
    grok: { bg: "var(--lim-bg-grok)", fg: "var(--lim-fg-grok)", abbr: "GK" },
  };
  const item = palette[agent] ?? {
    bg: "var(--fill2)",
    fg: "var(--l1)",
    abbr: (name || agent).slice(0, 2).toUpperCase(),
  };
  return (
    <span className="lim-logo" style={{ background: item.bg, color: item.fg }} aria-hidden="true">
      {item.abbr}
    </span>
  );
}

/** 多 Agent 实时额度窗口；停留在本页时每分钟刷新，执行中收到额度变化通知也会节流刷新。 */
export function Limits() {
  const [cards, setCards] = useState<AgentQuotaCard[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const inFlightRef = useRef(false);
  const pendingRef = useRef(false);
  const mountedRef = useRef(true);
  const now = useNow(true);

  const load = () => {
    if (inFlightRef.current) {
      pendingRef.current = true;
      return;
    }
    inFlightRef.current = true;
    setBusy(true);
    api
      .agentQuotas()
      .then((list) => {
        if (!mountedRef.current) return;
        setCards(list);
        setError(null);
      })
      .catch((e) => {
        if (!mountedRef.current) return;
        setError(errText(e));
      })
      .finally(() => {
        inFlightRef.current = false;
        if (!mountedRef.current) return;
        setBusy(false);
        if (pendingRef.current) {
            pendingRef.current = false;
            load();
        }
      });
  };

  useEffect(() => {
    mountedRef.current = true;
    load();
    const timer = setInterval(() => {
      if (!document.hidden) load();
    }, 60_000);
    let soon: ReturnType<typeof setTimeout> | undefined;
    const off = onQuota(() => {
      soon ??= setTimeout(() => {
        soon = undefined;
        load();
      }, 5000);
    });
    return () => {
      mountedRef.current = false;
      clearInterval(timer);
      clearTimeout(soon);
      off();
    };
  }, []);

  if (!cards) {
    return (
      <div className="ov-card ov-empty">
        {error ? (
          <>
            读取额度失败：{error}
            <br />
            <button className="btn small" disabled={busy} onClick={load}>重试</button>
          </>
        ) : (
          "正在查询本机 Agent 额度…"
        )}
      </div>
    );
  }

  return (
    <section className="us" aria-label="额度">
      <div className="lim-bar">
        <span className="lim-bar-hint">
          {error ? `最近一次刷新失败：${error}` : `已检测 ${cards.length} 个已启用 Agent`}
        </span>
        <button className="btn icon ghost" title="刷新额度" aria-label="刷新额度" disabled={busy} onClick={load}>
          <Icon name="refresh" />
        </button>
      </div>

      {cards.length === 0 ? (
        <div className="ov-card ov-empty">当前没有已启用且可用的 Agent，可在设置页扫描并启用</div>
      ) : (
        <div className="us-stack">
          {cards.map((c) => (
            <QuotaCard key={c.agent} c={c} now={now} busy={busy} onRetry={load} />
          ))}
        </div>
      )}

      <div className="us-foot">
        额度由各官方 CLI / App-Server 直接返回：打开此页时向本机 Codex、Antigravity 与 Claude Code 查询，运行任务时也会同步更新。DevPulse 仅只读展示，绝不读取凭据文件，也不落库或同步这些数据。
      </div>
    </section>
  );
}

function QuotaCard({
  c,
  now,
  busy,
  onRetry,
}: {
  c: AgentQuotaCard;
  now: number;
  busy: boolean;
  onRetry: () => void;
}) {
  const plan = formatPlan(c.plan);
  const liveWindows = c.windows.filter((w) => !w.resets_at || w.resets_at > now);
  const isStale = (c.windows.length > 0 && liveWindows.length === 0) || c.status === "stale";
  const hasGroups = liveWindows.some((w) => !!w.group);
  const groupNames = hasGroups ? [...new Set(liveWindows.map((w) => w.group || "默认"))] : [];
  const showReported = !!c.observed_at && (c.status !== "no_compliant_query" || liveWindows.length > 0);
  const hitReason = c.reached ? WHY[c.reached] ?? "已触及限额" : c.allowed === false ? "当前不可用" : null;

  const emptyText =
    c.status === "no_compliant_query"
      ? "暂无官方合规余量查询支持"
      : isStale
        ? "窗口已重置，下次查询或运行后更新"
        : c.status === "not_yet"
          ? "还没有读到，用订阅账号登录或运行任务后显示"
          : c.status === "error"
            ? `查询失败：${c.error ?? "未知错误"}`
            : "它没有提供额度信息";

  return (
    <div className="ov-card lim" role="group" aria-label={c.name}>
      <div className="lim-id">
        <AgentMonogram agent={c.agent} name={c.name} />
        <div className="lim-tx">
          <b>{c.name}</b>
          {showReported && <small>本机上报 · {timeAgo(c.observed_at!)}</small>}
          <div className="lim-badges">
            {plan && <span className="lim-badge">{plan}</span>}
            {hitReason && <span className="lim-badge warn">{hitReason}</span>}
            {(c.credits_unlimited || c.credits) && (
              <span className="lim-badge">额外点数 {c.credits_unlimited ? "不限" : c.credits}</span>
            )}
            {c.resets > 0 && <span className="lim-badge">重置券 {c.resets}</span>}
          </div>
        </div>
      </div>

      {hasGroups ? (
        <div className="lim-groups">
          {groupNames.map((g) => (
            <div key={g} className="lim-grp" role="group" aria-label={g}>
              <div className="lim-gname">{g}</div>
              <div className="lim-ws">
                {liveWindows
                  .filter((w) => (w.group || "默认") === g)
                  .map((w, idx) => (
                    <WindowMeter key={`${w.minutes}-${idx}`} w={w} now={now} />
                  ))}
              </div>
            </div>
          ))}
        </div>
      ) : liveWindows.length > 0 ? (
        <div className="lim-ws">
          {liveWindows.map((w, idx) => (
            <WindowMeter key={`${w.minutes}-${idx}`} w={w} now={now} />
          ))}
        </div>
      ) : (
        <div className="lim-none">
          <span>{emptyText}</span>
          {c.status === "error" && (
            <button className="btn small" disabled={busy} onClick={onRetry}>
              重试
            </button>
          )}
        </div>
      )}
    </div>
  );
}

function WindowMeter({ w, now }: { w: AgentQuotaWindow; now: number }) {
  const left = Math.min(100, Math.max(0, Math.round(w.left_percent)));
  const tLeft = timeLeftPercent(w, now);
  const warn = left <= 20;
  const title = windowTitle(w.minutes);

  return (
    <div className={`lim-w${warn ? " warn" : ""}`} role="group" aria-label={title}>
      <div className="lim-name">{title}</div>
      <div className="lim-left">
        <b>{left}</b>
        <i>%</i>
        <small>剩余</small>
      </div>
      <div className="lim-bars" aria-hidden="true">
        <small>额度</small>
        <div className="lim-ticks" style={{ ["--n" as string]: left }}>
          <u />
        </div>
        <small>时间</small>
        <div className="lim-time">
          <u style={{ width: `${tLeft}%` }} />
        </div>
      </div>
      <div className="lim-reset">{resetLine(w, now)}</div>
    </div>
  );
}
