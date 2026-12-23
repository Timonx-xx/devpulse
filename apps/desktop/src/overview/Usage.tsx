import { useEffect, useMemo, useState, type MouseEvent } from "react";
import { modelName, useModels } from "../components/ModelPicker";
import { api, errText, type ProjectView, type TurnActivity } from "../api";
import { fmtTok, span } from "../time";

const WEEKS = 53;
const WD = ["日", "一", "二", "三", "四", "五", "六"];
const dayKey = (ms: number) => { const d = new Date(ms); return `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`; };
/** 从今天往回数 n 天的本地零点（用日历运算，跨夏令时不漂移）。 */
const dayAt = (back: number) => { const d = new Date(); return new Date(d.getFullYear(), d.getMonth(), d.getDate() - back); };
const md = (d: Date) => `${d.getMonth() + 1}月${d.getDate()}日`;
const worked = (t: TurnActivity) => (t.started_at && t.ended_at ? Math.max(0, t.ended_at - t.started_at) : 0);

type Metric = "tasks" | "tokens";
const tok = (t: TurnActivity) => t.usage?.total ?? 0;
const sum = (l: TurnActivity[], f: (t: TurnActivity) => number) => l.reduce((a, t) => a + f(t), 0);

/** 取整到 1/2/5 的刻度上限。 */
function niceMax(v: number): number {
  if (v <= 2) return 2;
  const p = 10 ** Math.floor(Math.log10(v));
  const m = [1, 2, 4, 5, 6, 8, 10].find((k) => k * p >= v && (k * p) % 2 === 0) ?? 10;
  return m * p;
}

export function Usage({ projects }: { projects: ProjectView[] }) {
  const [turns, setTurns] = useState<TurnActivity[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [days, setDays] = useState<14 | 30>(14);
  const [metric, setMetric] = useState<Metric>("tokens");
  const [only, setOnly] = useState<string | null>(null);
  const [tip, setTip] = useState<{ x: number; y: number; title: string; lines: string[] } | null>(null);
  const { models } = useModels();
  useEffect(() => {
    api.turnActivity(dayAt(WEEKS * 7).getTime()).then(setTurns).catch((e) => setError(errText(e)));
  }, []);
  const val = metric === "tokens" ? tok : () => 1;
  const unit = (n: number) => (metric === "tokens" ? `${fmtTok(n)} Token` : `${n} 个回合`);

  const data = useMemo(() => {
    const all = turns ?? [];
    // 颜色跟随项目：按一年内回合数取前 4，其余归入“其他”，切换范围与指标都不变色
    const freq = new Map<string, number>();
    for (const t of all) if (t.project_id) freq.set(t.project_id, (freq.get(t.project_id) ?? 0) + 1);
    const top = [...freq].sort((a, b) => b[1] - a[1]).slice(0, 4).map(([id]) => id);
    const series = [...top.map((id, i) => ({ id, name: projects.find((p) => p.id === id)?.name ?? "已移除的项目", cls: `c${i + 1}` })), { id: "other", name: "其他", cls: "c0" }];
    const sid = (t: TurnActivity) => (t.project_id && top.includes(t.project_id) ? t.project_id : "other");
    const from = dayAt(days - 1).getTime(), prevFrom = dayAt(days * 2 - 1).getTime();
    const cur = all.filter((t) => t.created_at >= from);
    const prev = all.filter((t) => t.created_at >= prevFrom && t.created_at < from);
    const uniq = (l: TurnActivity[]) => new Set(l.map((t) => t.task_id)).size;
    const byDay = new Map<string, Record<string, number>>();
    const year = new Map<string, number>();
    for (const t of all) {
      const k = dayKey(t.created_at);
      year.set(k, (year.get(k) ?? 0) + val(t));
      if (t.created_at < from) continue;
      const r = byDay.get(k) ?? {};
      r[sid(t)] = (r[sid(t)] ?? 0) + val(t);
      byDay.set(k, r);
    }
    const bars = Array.from({ length: days }, (_, i) => {
      const date = dayAt(days - 1 - i);
      const v = byDay.get(dayKey(date.getTime())) ?? {};
      return { date, v, sum: Object.values(v).reduce((a, b) => a + b, 0) };
    });
    const ended = cur.filter((t) => ["completed", "failed", "interrupted"].includes(t.status));
    const rec = cur.filter((t) => t.usage);
    const byModel = new Map<string, TurnActivity[]>();
    for (const t of rec) byModel.set(t.usage!.model ?? "", [...(byModel.get(t.usage!.model ?? "") ?? []), t]);
    return {
      series: series.map((s) => ({ ...s, n: sum(cur.filter((t) => sid(t) === s.id), val) })).filter((s) => s.n > 0),
      bars, year, turns: cur.length, tasks: uniq(cur), prevTasks: uniq(prev), time: sum(cur, worked),
      done: ended.length ? Math.round((ended.filter((t) => t.status === "completed").length / ended.length) * 100) : null,
      rec: rec.length, everRec: all.some((t) => t.usage), tokens: sum(rec, tok), prevTokens: prev.some((t) => t.usage) ? sum(prev, tok) : null,
      input: sum(rec, (t) => t.usage!.input), cached: sum(rec, (t) => t.usage!.cached), output: sum(rec, (t) => t.usage!.output), reasoning: sum(rec, (t) => t.usage!.reasoning),
      models: [...byModel].map(([id, l]) => ({ id, n: l.length, input: sum(l, (t) => t.usage!.input), cached: sum(l, (t) => t.usage!.cached), output: sum(l, (t) => t.usage!.output), total: sum(l, tok) })).sort((a, b) => b.total - a.total),
    };
  }, [turns, days, projects, metric]);

  if (error) return <div className="ov-card ov-empty">读取活动记录失败：{error}</div>;
  if (!turns) return <div className="ov-card ov-empty">加载中…</div>;

  const peak = Math.max(...data.bars.map((b) => (only ? b.v[only] ?? 0 : b.sum)));
  const max = niceMax(peak);
  const hover = (title: string, lines: string[]) => (e: MouseEvent) => {
    const r = e.currentTarget.getBoundingClientRect();
    setTip({ x: Math.min(innerWidth - 100, Math.max(100, r.left + r.width / 2)), y: r.top, title, lines });
  };
  const leave = () => setTip(null);
  const diff = data.tasks - data.prevTasks;
  const pick = (m: Metric) => { setMetric(m); setOnly(null); };
  const pct = data.prevTokens ? Math.round((data.tokens / data.prevTokens - 1) * 100) : null;

  return (
    <div className="us">
      <div className="us-filters">
        <div className="seg" role="group" aria-label="时间范围">
          {([14, 30] as const).map((d) => <button key={d} className={days === d ? "on" : ""} aria-pressed={days === d} onClick={() => setDays(d)}>近 {d} 天</button>)}
        </div>
      </div>
      <div className="us-heads" role="group" aria-label="统计指标">
        <button className={"ov-card us-head" + (metric === "tasks" ? " on" : "")} aria-pressed={metric === "tasks"} onClick={() => pick("tasks")}>
          <span className="us-ttl">任务</span>
          <span className="us-big"><b>{data.tasks}</b><span>个</span></span>
          <span className="us-delta">{data.prevTasks || data.tasks ? `前 ${days} 天 ${data.prevTasks} 个${diff ? `，${diff > 0 ? "多" : "少"} ${Math.abs(diff)} 个` : "，持平"}` : "这段时间没有派活"}</span>
          <span className="us-facts"><span>回合<b>{data.turns}</b></span><span>运行时长<b>{data.time ? span(data.time) : "—"}</b></span><span>完成率<b>{data.done === null ? "—" : `${data.done}%`}</b></span></span>
        </button>
        <button className={"ov-card us-head" + (metric === "tokens" ? " on" : "")} aria-pressed={metric === "tokens"} onClick={() => pick("tokens")}>
          <span className="us-ttl">Token</span>
          <span className="us-big"><b className={data.rec ? "" : "none"}>{data.rec ? fmtTok(data.tokens) : "—"}</b></span>
          <span className="us-delta">{!data.rec ? "从本版本起记录，派活后即可看到" : data.rec < data.turns ? `${data.turns} 个回合中有 ${data.rec} 个有记录` : pct === null ? "全部回合都有记录" : `前 ${days} 天 ${fmtTok(data.prevTokens!)}，${pct === 0 ? "持平" : `${pct > 0 ? "多" : "少"} ${Math.abs(pct)}%`}`}</span>
          <span className="us-facts"><span>输入<b>{data.rec ? fmtTok(data.input) : "—"}</b></span><span>缓存命中<b>{data.input ? `${Math.round((data.cached / data.input) * 100)}%` : "—"}</b></span><span>输出<b>{data.rec ? fmtTok(data.output) : "—"}</b></span><span>其中推理<b>{data.rec ? fmtTok(data.reasoning) : "—"}</b></span></span>
        </button>
      </div>
      <section className="ov-card us-plot">
        <div className="us-legend">
          <span>{metric === "tokens" ? "每日 Token" : "每日回合"}</span>
          {data.series.map((s) => (
            <button key={s.id} aria-pressed={only === s.id} className={only && only !== s.id ? "dim" : ""} onClick={() => setOnly(only === s.id ? null : s.id)}><i className={s.cls} />{s.name}<em>{metric === "tokens" ? fmtTok(s.n) : s.n}</em></button>
          ))}
        </div>
        {peak === 0 ? <p className="us-none">{metric === "tokens" ? "这段时间没有 Token 记录" : "这段时间没有派活"}</p> : <>
          <div className="us-area" aria-hidden="true">
            {[max, max / 2, 0].map((v) => <div key={v} className="us-rule" style={{ bottom: `${(v / max) * 100}%` }}><span>{metric === "tokens" ? fmtTok(v) : v}</span></div>)}
            <div className="us-slots">
              {data.bars.map((b, i) => (
                <div key={i} className="us-slot" onMouseLeave={leave}
                  onMouseEnter={hover(`${md(b.date)} 周${WD[b.date.getDay()]}`, b.sum ? [...(data.series.length > 1 ? [`共 ${unit(b.sum)}`] : []), ...data.series.filter((s) => b.v[s.id]).map((s) => `${s.name} ${metric === "tokens" ? fmtTok(b.v[s.id]) : b.v[s.id]}`)] : ["没有记录"])}>
                  <div className="us-bar">
                    {data.series.filter((s) => b.v[s.id] && (!only || only === s.id)).map((s) => <u key={s.id} className={s.cls} style={{ height: `${(b.v[s.id] / max) * 100}%` }} />)}
                  </div>
                </div>
              ))}
            </div>
          </div>
          <div className="us-x" aria-hidden="true">
            {data.bars.map((b, i) => <span key={i} className={i === days - 1 ? "now" : ""}>{i === days - 1 ? "今天" : (days - 1 - i) % (days === 14 ? 2 : 5) === 0 ? `${b.date.getMonth() + 1}/${b.date.getDate()}` : ""}</span>)}
          </div>
          <table className="sr">
            <caption>{metric === "tokens" ? "每日 Token" : "每日回合数"}</caption>
            <thead><tr><th>日期</th>{data.series.map((s) => <th key={s.id}>{s.name}</th>)}</tr></thead>
            <tbody>{data.bars.filter((b) => b.sum).map((b, i) => <tr key={i}><th>{md(b.date)}</th>{data.series.map((s) => <td key={s.id}>{b.v[s.id] ?? 0}</td>)}</tr>)}</tbody>
          </table>
        </>}
      </section>
      {metric === "tokens" && data.models.length > 0 && (
        <section className="ov-card us-models">
          <table>
            <thead><tr><th>模型</th><th>回合</th><th>输入</th><th>缓存命中</th><th>输出</th><th>合计</th></tr></thead>
            <tbody>{data.models.map((m) => (
              <tr key={m.id}><th>{modelName(models, m.id) ?? "未知模型"}<i><u style={{ width: `${(m.total / data.models[0].total) * 100}%` }} /></i></th><td>{m.n}</td><td>{fmtTok(m.input)}</td><td>{m.input ? Math.round((m.cached / m.input) * 100) : 0}%</td><td>{fmtTok(m.output)}</td><td><b>{fmtTok(m.total)}</b></td></tr>
            ))}</tbody>
          </table>
        </section>
      )}
      {(metric === "tasks" || data.everRec) && <Year counts={data.year} unit={unit} hover={hover} leave={leave} />}
      {tip && <div className="tip" style={{ left: tip.x, top: tip.y }}><b>{tip.title}</b>{tip.lines.map((l) => <span key={l}>{l}</span>)}</div>}
    </div>
  );
}

function Year({ counts, unit, hover, leave }: { counts: Map<string, number>; unit: (n: number) => string; hover: (t: string, l: string[]) => (e: MouseEvent) => void; leave: () => void }) {
  const today = dayAt(0);
  const total = (WEEKS - 1) * 7 + today.getDay() + 1;
  const cells = Array.from({ length: total }, (_, i) => { const d = dayAt(total - 1 - i); return { d, n: counts.get(dayKey(d.getTime())) ?? 0 }; });
  const peak = Math.max(1, ...cells.map((c) => c.n));
  const level = (n: number) => (n === 0 ? 0 : Math.min(4, Math.ceil((n / peak) * 4)));
  const active = cells.filter((c) => c.n).length;
  const all = cells.reduce((a, c) => a + c.n, 0);
  return (
    <section className="ov-card">
      <div className="us-year-h"><b>近一年</b><span>{unit(all)}，{active} 天有活动</span></div>
      <div className="us-cells" role="img" aria-label={`近一年 ${unit(all)}，${active} 天有活动`} onMouseLeave={leave}>
        {cells.map((c, i) => <div key={i} className={"l" + level(c.n)} onMouseEnter={hover(`${c.d.getFullYear()}年${md(c.d)}`, [c.n ? unit(c.n) : "没有记录"])} />)}
      </div>
      <div className="us-months" aria-hidden="true">
        {Array.from({ length: WEEKS }, (_, w) => {
          const d = cells[w * 7]?.d;
          return <span key={w}>{d && d.getDate() <= 7 && w < WEEKS - 1 ? `${d.getMonth() + 1}月` : ""}</span>;
        })}
      </div>
      <div className="us-scale" aria-hidden="true">少{[0, 1, 2, 3, 4].map((l) => <div key={l} className={"l" + l} />)}多</div>
    </section>
  );
}

