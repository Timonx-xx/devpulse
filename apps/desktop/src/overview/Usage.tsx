import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { agentDisplayName } from "../agent";
import { api, errText, type AgentConfig, type UsageCommitCount, type UsageFilter, type UsageStats, type UsageSum } from "../api";
import { AgentMark } from "../components/AgentMark";
import { Icon } from "../components/Icon";
import { Menu } from "../components/Menu";
import { Loading } from "../components/Status";
import { actions, onPulse, toast, toastError, useStore } from "../store";
import { calcDelta, dayKey, dayText, localDayStart, PopButton } from "./shared";
import { UsageCard } from "./UsageCard";
import { buildUsageCard, type UsageCardData } from "./usageCardData";
import { imageName, paintUsageImage, usageImagePng } from "./usageImage";
import { exact, maskedText, maskProjects, percent, short, spanError, USAGE_RANGES, usagePlan, type DaySpan, type UsageRange } from "./usageRange";

export interface UsageViewState {
  range: UsageRange;
  /** 自定义范围；从未用过时为空。 */
  custom: DaySpan | null;
  filter: UsageFilter;
  showNames: boolean;
}

export const USAGE_INITIAL_STATE: UsageViewState = {
  range: "30",
  custom: null,
  filter: { engine: null, project: null, space: null, purpose: null },
  showNames: false,
};

const PURPOSES: Record<string, string> = { turn: "任务", kb_qa: "知识库问答", side_chat: "任务边聊", drift_audit: "需求偏离检测", other: "其他辅助调用" };
const WEEKS = 53;

function durationText(ms: number): string {
  const m = Math.round(ms / 60_000);
  if (ms <= 0) return "—";
  if (m < 1) return "不到 1 分";
  if (m < 60) return `${m} 分`;
  return `${Math.floor(m / 60)} 小时${m % 60 ? ` ${m % 60} 分` : ""}`;
}

/** 跨过零点后让「今天」自动前进。 */
function useToday(): string {
  const [day, setDay] = useState(() => dayKey(new Date()));
  useEffect(() => {
    const t = setInterval(() => setDay(dayKey(new Date())), 60_000);
    return () => clearInterval(t);
  }, []);
  return day;
}

/** 当前生效的主题；切换后预览要按新颜色重画。 */
function useAppliedTheme(): string {
  const read = () => document.documentElement.dataset.theme ?? "light";
  const [theme, setTheme] = useState(read);
  useEffect(() => {
    const ob = new MutationObserver(() => setTheme(read()));
    ob.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return () => ob.disconnect();
  }, []);
  return theme;
}

type Loaded = { key: string; stats: UsageStats; plan: ReturnType<typeof usagePlan>; now: Date };
type Commits = { key: string; value: UsageCommitCount | null };

export function Usage({ agents, state, onChange }: { agents: AgentConfig[]; state: UsageViewState; onChange: (next: UsageViewState) => void }) {
  const { range, custom, filter, showNames } = state;
  const spaces = useStore((s) => s.spaces);
  const today = useToday();
  const span = custom ?? { from: dayKey(localDayStart(new Date(), -29)), to: today };
  const [draft, setDraft] = useState<DaySpan | null>(null);
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [commits, setCommits] = useState<Commits | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ kind: keyof UsageFilter; el: HTMLElement } | null>(null);
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState<"copy" | "save" | null>(null);
  const turn = useRef(0);

  const key = JSON.stringify([range, range === "custom" ? span : null, filter, today]);
  // 提交与 Agent、用途没有对应关系，带这两种筛选时不统计
  const commitsApply = filter.engine === null && filter.purpose === null;

  const load = () => {
    const id = ++turn.current;
    const now = new Date();
    const plan = usagePlan(range, span, now);
    api.usageStats({ edges: plan.edges, previous: plan.previous, filter })
      .then((stats) => { if (id === turn.current) { setLoaded({ key, stats, plan, now }); setError(null); } })
      .catch((e) => { if (id === turn.current) setError(errText(e)); });
    if (!commitsApply) return;
    api.usageCommitCount(plan.edges[0], plan.edges.at(-1)!, filter.space, filter.project)
      .then((value) => { if (id === turn.current) setCommits({ key, value }); })
      .catch(() => { if (id === turn.current) setCommits({ key, value: null }); });
  };
  const latest = useRef(load);
  latest.current = load;
  useEffect(() => { latest.current(); }, [key]);
  useEffect(() => {
    const off = onPulse((p) => { if (p.kind === "done" || p.kind === "sync") latest.current(); });
    return () => { turn.current++; off(); };
  }, []);

  const set = (patch: Partial<UsageViewState>) => onChange({ ...state, ...patch });
  const setFilter = (patch: Partial<UsageFilter>) => { set({ filter: { ...filter, ...patch } }); setMenu(null); };

  const stats = loaded?.stats;
  const spaceName = (id: string) => spaces.find((s) => s.id === id)?.name ?? "已移除的空间";
  const projectName = (k: string) => stats?.directory.find((p) => p.key === k)?.name ?? "独立 / 临时任务";
  const commitsReady = !commitsApply || commits?.key === key;
  const ready = loaded?.key === key && commitsReady;

  const card = useMemo<UsageCardData | null>(() => {
    if (!loaded) return null;
    const masks = maskProjects(loaded.stats.directory);
    const project = filter.project;
    const filters = [
      filter.engine !== null && agentDisplayName(filter.engine, agents),
      project !== null && (project && !showNames ? masks.has(project) ? maskedText(masks.get(project)!) : "一个项目" : projectName(project)),
      filter.purpose !== null && (PURPOSES[filter.purpose] ?? filter.purpose),
      filter.space !== null && (showNames ? spaceName(filter.space) : "一个空间"),
    ].filter((x): x is string => !!x);
    return buildUsageCard({ ...loaded, commits: commitsApply && commits?.key === loaded.key ? commits.value : null, showNames, filters });
  }, [loaded, commits, showNames, agents, spaces]);

  const exportImage = async (kind: "copy" | "save") => {
    if (!card || busy) return;
    setBusy(kind);
    try {
      const png = await usageImagePng(card);
      if (kind === "copy") {
        await api.copyUsageImage(png);
        toast("完整长图已复制", undefined, "success");
      } else if (await api.saveUsageImage(png, imageName(card))) toast("完整长图已保存", undefined, "success");
    } catch (e) {
      toastError(e, kind === "copy" ? "复制图片失败" : "保存图片失败");
    } finally {
      setBusy(null);
    }
  };

  if (error && !loaded) return <div className="ov-card ov-empty">读取用量失败：{error}<br /><button className="btn" onClick={() => load()}>重试</button></div>;
  if (!loaded || !stats || !card) return <div className="ov-card ov-empty"><Loading /></div>;
  if (stats.first_at === null) {
    return (
      <div className="ov-card ov-empty">
        还没有用量记录。通过 DevPulse 发起任务、边聊或知识库问答后，会自动记到这里。<br />
        <button className="btn" onClick={() => actions.go({ kind: "new" })}>新建任务</button>
      </div>
    );
  }

  const chosen = (k: keyof UsageFilter) => filter[k] !== null;
  const chips: { kind: keyof UsageFilter; label: string; text: string }[] = [
    { kind: "engine", label: "Agent", text: filter.engine !== null ? agentDisplayName(filter.engine, agents) : "全部 Agent" },
    { kind: "project", label: "项目", text: filter.project !== null ? projectName(filter.project) : "全部项目" },
    { kind: "purpose", label: "用途", text: filter.purpose !== null ? PURPOSES[filter.purpose] ?? filter.purpose : "全部用途" },
    ...(stats.spaces.length > 1 || chosen("space") ? [{ kind: "space" as const, label: "空间", text: filter.space !== null ? spaceName(filter.space) : "全部空间" }] : []),
  ];
  const engines = [...new Set([...stats.engines.map((e) => e.key), ...agents.filter((a) => a.enabled).map((a) => a.id)])];
  const options: Record<keyof UsageFilter, { id: string; name: string }[]> = {
    engine: engines.map((id) => ({ id, name: agentDisplayName(id, agents) })),
    project: [...stats.directory, ...(stats.directory.some((p) => !p.key) ? [] : [{ key: "", name: "独立 / 临时任务" }])].map((p) => ({ id: p.key, name: p.name })),
    purpose: Object.entries(PURPOSES).map(([id, name]) => ({ id, name })),
    space: stats.spaces.map((id) => ({ id, name: spaceName(id) })),
  };
  const draftError = draft && spanError(draft, new Date());

  return (
    <section className="us" aria-label="用量">
      <div className="us-filters">
        {chips.map((c) => <PopButton key={c.kind} label={c.label} on={chosen(c.kind)} onClick={(el) => setMenu({ kind: c.kind, el })}>{c.text}</PopButton>)}
        {chips.some((c) => chosen(c.kind)) && <button type="button" className="link" onClick={() => set({ filter: USAGE_INITIAL_STATE.filter })}>清除筛选</button>}
        {error && <span className="bad small">刷新失败：{error}</span>}
      </div>
      {menu && (
        <Menu anchor={{ el: menu.el, minWidth: 220 }} onClose={() => setMenu(null)}>
          <button role="menuitemradio" aria-checked={!chosen(menu.kind)} onClick={() => setFilter({ [menu.kind]: null })}>
            <Icon name="check" className={chosen(menu.kind) ? "invisible" : ""} /><span>全部{chips.find((c) => c.kind === menu.kind)?.label}</span>
          </button>
          <div className="menu-sep" />
          {options[menu.kind].map((o) => (
            <button key={o.id} role="menuitemradio" aria-checked={filter[menu.kind] === o.id} onClick={() => setFilter({ [menu.kind]: o.id })}>
              <Icon name="check" className={filter[menu.kind] === o.id ? "" : "invisible"} />
              {menu.kind === "engine" && <AgentMark engine={o.id} />}<span>{o.name}</span>
            </button>
          ))}
        </Menu>
      )}

      <div className="mm" aria-busy={!ready}>
        <div className="mm-bar">
          <div className="mm-ranges" role="radiogroup" aria-label="时间范围">
            {USAGE_RANGES.map((r) => (
              <button key={r.id} type="button" role="radio" aria-checked={range === r.id}
                onClick={() => { if (r.id === "custom") setDraft(draft ? null : span); else { setDraft(null); set({ range: r.id }); } }}>{r.label}</button>
            ))}
          </div>
          <button type="button" disabled={!ready || !!busy} onClick={() => exportImage("copy")}><Icon name="copy" />{busy === "copy" ? "正在复制" : "复制图片"}</button>
          <button type="button" className="primary" disabled={!ready || !!busy} onClick={() => exportImage("save")}><Icon name="arrowDown" />{busy === "save" ? "正在保存" : "保存图片"}</button>
        </div>
        {draft && (
          <form className="mm-bar mm-dates" onSubmit={(e) => { e.preventDefault(); if (!draftError) { set({ range: "custom", custom: draft }); setDraft(null); } }}>
            {draftError && <span className="err" role="alert">{draftError}</span>}
            <label>从 <input type="date" required max={today} value={draft.from} onChange={(e) => setDraft({ ...draft, from: e.target.value })} /></label>
            <label>至 <input type="date" required max={today} value={draft.to} onChange={(e) => setDraft({ ...draft, to: e.target.value })} /></label>
            <button type="submit" disabled={!!draftError}>应用</button>
          </form>
        )}
        <div className="mm-bar sub">
          <span className="mm-note">长图包含全部 {card.models.length} 组模型和 {card.projectCount} 个项目</span>
          <label className="mm-switch">显示完整项目名<input type="checkbox" role="switch" className="switch" checked={showNames} onChange={(e) => set({ showNames: e.target.checked })} /></label>
          <button type="button" aria-pressed={preview} onClick={() => setPreview(!preview)}>{preview ? "返回分页视图" : "预览长图"}</button>
        </div>
        {preview ? <LongImage data={card} onFail={() => setPreview(false)} /> : <UsageCard data={card} />}
      </div>

      <Overview sum={stats.sum} previous={stats.previous} foreign={stats.foreign_turns} compare={loaded.plan.days === 1 ? "前一天同一时刻" : `前 ${loaded.plan.days} 天`} />
      {stats.models.length > 0 && <ModelTable stats={stats} />}
      <div className="us-ranks">
        <Rank title="Agent" rows={stats.engines.map((e) => ({ key: e.key, name: <><AgentMark engine={e.key} />{agentDisplayName(e.key, agents)}</>, sum: e.sum }))} total={stats.sum.total} />
        <Rank title="用途" rows={stats.purposes.map((p) => ({ key: p.key, name: PURPOSES[p.key] ?? p.key, sum: p.sum }))} total={stats.sum.total} />
        <Rank title="任务" rows={stats.tasks.map((t) => ({ key: t.task_id ?? "-", name: t.title, sum: t.sum, open: t.task_id ? () => actions.go({ kind: "task", id: t.task_id! }) : undefined }))} total={stats.sum.total} />
      </div>
      <YearHeatmap days={stats.days} />
      <div className="us-foot">
        只统计本机通过 DevPulse 发起的用量，直接在终端里使用 Agent 不计入。输入包含缓存读写，输出包含推理，请求为模型调用次数。删除任务后保留去掉标识的数字。
      </div>
    </section>
  );
}

/** 与导出完全相同的长图；画布直接上屏，不经过图片地址。 */
function LongImage({ data, onFail }: { data: UsageCardData; onFail: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  const [ready, setReady] = useState(false);
  const theme = useAppliedTheme();
  useEffect(() => {
    let off = false;
    paintUsageImage(data).then((canvas) => {
      if (off || !box.current) return;
      canvas.className = "mm-long";
      canvas.setAttribute("role", "img");
      canvas.setAttribute("aria-label", "全部模型组合和项目的完整导出长图");
      box.current.replaceChildren(canvas);
      setReady(true);
    }).catch((e) => { if (!off) { toastError(e, "长图生成失败"); onFail(); } });
    return () => { off = true; };
  }, [data, theme]);
  return <>{!ready && <Loading />}<div ref={box} /></>;
}

function Overview({ sum, previous, foreign, compare }: { sum: UsageSum; previous: UsageSum | null; foreign: number; compare: string }) {
  const delta = previous ? calcDelta(sum.total, previous.total) : null;
  const facts: [string, string][] = [
    ["Token 变化", delta === null ? "—" : `${delta >= 0 ? "↑" : "↓"} ${Math.abs(delta)}%`],
    ["回合", exact(sum.turns)],
    ["完成 / 出错 / 中断", `${exact(sum.completed)} / ${exact(sum.failed)} / ${exact(sum.interrupted)}`],
    ["工作时长", durationText(sum.busy_ms)],
    ["推理 Token", sum.reasoning ? short(sum.reasoning, 1e4) : "—"],
    ["用量记录", sum.turns_ended ? `${sum.turns_ended} 轮中 ${sum.turns_recorded} 轮有记录` : "—"],
  ];
  return (
    <div className="ov-card us-over" role="group" aria-label="运行情况">
      <dl className="us-facts">{facts.map(([k, v]) => <div key={k}><dt>{k}</dt><dd>{v}</dd></div>)}</dl>
      <small>{delta === null ? "上一周期没有用量，暂不对比。" : `Token 变化为与${compare}相比。`}{foreign > 0 && ` 另有 ${foreign} 轮由其他设备执行，请在对应设备上查看。`}</small>
    </div>
  );
}

const tok = (n: number | null) => (n === null ? "—" : short(n, 1e4));

function ModelTable({ stats }: { stats: UsageStats }) {
  // 同一厂家、同一模型相邻显示，重复的名称只写一次
  const groups = new Map<string, Map<string, UsageStats["models"]>>();
  for (const m of stats.models) {
    const vendor = groups.get(m.vendor) ?? new Map<string, UsageStats["models"]>();
    vendor.set(m.model, [...(vendor.get(m.model) ?? []), m]);
    groups.set(m.vendor, vendor);
  }
  return (
    <section className="ov-card us-models" aria-label="模型明细">
      <table>
        <thead><tr><th>厂家 / 模型</th><th className="l">思考强度</th><th>输入</th><th>缓存读</th><th>缓存写</th><th>命中率</th><th>输出</th><th>请求</th><th>合计</th></tr></thead>
        <tbody>
          {[...groups].flatMap(([vendor, models]) => [...models].flatMap(([id, rows]) => rows.map((m, i) => (
            <tr key={`${vendor}/${id}/${m.effort}`} className={i ? "cont" : ""}>
              <th scope="row" title={m.raw_ids.filter(Boolean).join("、") || undefined}>{!i && <><small>{vendor}</small> {m.name}</>}</th>
              <td className="l" title={m.effort_requested ? "按发起时的设置记录，上游没有回报实际强度" : undefined}>{m.effort || "未上报"}{m.effort_requested && <span className="muted"> *</span>}</td>
              <td>{tok(m.sum.input)}</td><td>{tok(m.sum.cache_read)}</td><td>{tok(m.sum.cache_write)}</td>
              <td>{m.sum.cache_read === null ? "—" : percent(m.sum.cache_read, m.sum.cache_base)}</td>
              <td>{tok(m.sum.output)}</td><td>{exact(m.sum.requests)}{m.sum.requests_estimated && <span className="muted"> *</span>}</td><td><b title={exact(m.sum.total)}>{tok(m.sum.total)}</b></td>
            </tr>
          ))))}
        </tbody>
      </table>
      <small className="us-tnote">「—」表示上游没有上报。带 * 的思考强度取自发起时的设置，请求数为估算。</small>
    </section>
  );
}

function Rank({ title, rows, total }: { title: string; rows: { key: string; name: ReactNode; sum: UsageSum; open?: () => void }[]; total: number }) {
  if (!rows.length) return null;
  return (
    <section className="ov-card us-rank" aria-label={`${title}用量`}>
      <h3>{title}</h3>
      {rows.map((r) => {
        const body = <><span>{r.name}</span><b title={exact(r.sum.total)}>{tok(r.sum.total)}</b><em>{percent(r.sum.total, total)}</em></>;
        return r.open ? <button key={r.key} type="button" onClick={r.open}>{body}</button> : <div key={r.key}>{body}</div>;
      })}
    </section>
  );
}

function YearHeatmap({ days }: { days: [string, number][] }) {
  const card = useRef<HTMLDivElement>(null);
  const [tip, setTip] = useState<{ i: number; x: number; y: number } | null>(null);
  const today = localDayStart(new Date());
  const todayKey = dayKey(today);
  const { cells, active, total } = useMemo(() => {
    const byDay = new Map(days);
    const start = localDayStart(today, -((WEEKS - 1) * 7 + today.getDay()));
    const all = Array.from({ length: WEEKS * 7 }, (_, i) => {
      const date = localDayStart(start, i);
      return date > today ? null : { date, value: byDay.get(dayKey(date)) ?? 0, level: 0 };
    });
    const used = all.flatMap((c) => (c?.value ? [c.value] : [])).sort((a, b) => a - b);
    const cuts = [0.25, 0.5, 0.75].map((p) => used[Math.min(used.length - 1, Math.floor(p * used.length))]);
    for (const c of all) if (c?.value) c.level = Math.min(4, 1 + cuts.filter((x) => c.value >= x).length);
    return { cells: all, active: used.length, total: used.reduce((a, b) => a + b, 0) };
  }, [days, todayKey]);

  let month = -1;
  const months = Array.from({ length: WEEKS }, (_, w) => {
    const m = cells[w * 7]?.date.getMonth() ?? month;
    const text = m !== month ? `${m + 1}月` : "";
    month = m;
    return text;
  });
  const hover = (i: number, el: HTMLElement) => {
    const r = el.getBoundingClientRect(), b = card.current!.getBoundingClientRect();
    setTip({ i, x: Math.min(Math.max(r.left - b.left + r.width / 2, 72), b.width - 72), y: r.top - b.top });
  };
  const at = tip && cells[tip.i];
  return (
    <div className="ov-card us-year" ref={card} role="group" aria-label="近一年">
      <div className="us-year-h"><b>近一年</b><span>{short(total)} Token · 活跃 {active} 天</span></div>
      <div style={{ ["--weeks" as string]: WEEKS }}>
        <div className="us-cells" role="img" aria-label={`近一年 ${short(total)} Token，${active} 天有用量`} onMouseLeave={() => setTip(null)}>
          {cells.map((c, i) => (c ? <div key={i} className={`l${c.level}`} onMouseEnter={(e) => hover(i, e.currentTarget)} /> : <div key={i} className="none" />))}
        </div>
        <div className="us-months" aria-hidden="true">{months.map((m, i) => <span key={i}>{m}</span>)}</div>
      </div>
      <div className="us-scale" aria-hidden="true">少{[0, 1, 2, 3, 4].map((l) => <div key={l} className={`l${l}`} />)}多</div>
      {tip && at && <div className="u-tip" style={{ left: tip.x, top: tip.y }}><b>{at.value ? `${exact(at.value)} Token` : "没有用量"}</b><br />{dayText(at.date)}</div>}
    </div>
  );
}
