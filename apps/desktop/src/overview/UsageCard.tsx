import { useEffect, useRef, useState, type KeyboardEvent } from "react";
import { toast } from "../store";
import { ART, GLYPHS, type ArtName, type GlyphName } from "./miaomo";
import "./usageCard.css";
import { exact, maskedText, percent, short, type MaskedName } from "./usageRange";
import { metricText, restLabel, type CardRow, type UsageCardData } from "./usageCardData";

const PAGE = 6;
const TOP = 5;

export function Artwork({ name, className, label }: { name: ArtName; className?: string; label?: string }) {
  const art = ART[name];
  // 内容是源码里的常量，不含任何用户数据
  return (
    <svg className={className} viewBox={art.viewBox.join(" ")} preserveAspectRatio={name === "barcode" ? "none" : undefined}
      {...(label ? { role: "img", "aria-label": label } : { "aria-hidden": true })} dangerouslySetInnerHTML={{ __html: art.body }} />
  );
}

export function Glyph({ name }: { name: GlyphName }) {
  return (
    <svg className="mm-glyph" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      <path d={GLYPHS[name]} />
    </svg>
  );
}

/** 缩写数字：悬停看原值，点击或回车弹出原值。 */
function Num({ value, threshold, suffix = "" }: { value: number; threshold?: number; suffix?: string }) {
  const text = short(value, threshold);
  if (text === exact(value)) return <>{text}{suffix}</>;
  const show = () => toast(exact(value));
  return (
    <span className="mm-num" role="button" tabIndex={0} title={exact(value)} onClick={show}
      onKeyDown={(e) => { if (e.key === "Enter" || e.key === " ") { e.preventDefault(); show(); } }}>
      {text}{suffix}
    </span>
  );
}

function Masked({ name }: { name: MaskedName }) {
  return (
    <span className="mm-mask" role="img" aria-label={maskedText(name)}>
      {name.first}<Artwork name="paw" /><Artwork name="paw" /><Artwork name="paw" />{name.last}{name.id && <small>{name.id}</small>}
    </span>
  );
}

function Chart({ data }: { data: UsageCardData }) {
  const box = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState<{ i: number; x: number } | null>(null);
  const peak = Math.max(0, ...data.bars.map((b) => b.value));
  const top = data.bars.findIndex((b) => b.value === peak);
  const hover = (i: number, el: HTMLElement) => {
    const b = box.current!.getBoundingClientRect(), r = el.getBoundingClientRect();
    setAt({ i, x: Math.min(Math.max(r.left - b.left + r.width / 2, 72), b.width - 72) });
  };
  const tip = at && data.bars[at.i];
  return (
    <div className="mm-chart" ref={box} onMouseLeave={() => setAt(null)}>
      <div className="mm-cap"><b>{data.chartTitle}</b>{peak > 0 && <span><i />峰值 <Num value={peak} /></span>}</div>
      <div className="mm-bars" role="img" aria-label={`${data.chartTitle}：${data.bars.filter((b) => b.value).map((b) => `${b.text} ${exact(b.value)}`).join("；") || "没有用量"}`}>
        {data.bars.map((b, i) => (
          <i key={i} onMouseEnter={(e) => hover(i, e.currentTarget)}>
            <u className={peak > 0 && i === top ? "peak" : b.value ? "" : "zero"} style={{ height: `${peak ? Math.max(4, (100 * b.value) / peak) : 4}%` }} />
          </i>
        ))}
      </div>
      <div className="mm-axis" aria-hidden="true">{data.axis.map((t, i) => <span key={i}>{t}</span>)}</div>
      {at && tip && <div className="u-tip" style={{ left: at.x, top: 32 }}><b>{exact(tip.value)} Token</b><br />{tip.text}</div>}
    </div>
  );
}

function Row({ row, total, project }: { row: CardRow; total: number; project: boolean }) {
  const share = percent(row.value, total);
  return (
    <div className={`mm-row c-${row.color}${project ? " project" : ""}`} role="row">
      <span role="cell" className={project ? "mm-rank" : "mm-vendor"}>{!project && <i />}{row.lead}</span>
      <span role="cell" className="mm-name" title={typeof row.name === "string" ? row.hint ?? row.name : undefined}>{typeof row.name === "string" ? row.name : <Masked name={row.name} />}</span>
      <span role="cell" className="mm-dist">{!project && <em>{row.effort}</em>}<Track row={row} total={total} /></span>
      <b role="cell"><Num value={row.value} /></b>
      <span role="cell">{share}</span>
    </div>
  );
}

const Track = ({ row, total }: { row: Pick<CardRow, "value">; total: number }) => (
  <span className="mm-track" aria-hidden="true"><i style={{ width: `${total ? (100 * row.value) / total : 0}%` }} /></span>
);

function Details({ data }: { data: UsageCardData }) {
  const [tab, setTab] = useState<"model" | "project">("model");
  const [page, setPage] = useState(0);
  const project = tab === "project";
  const list = project ? data.projects : data.models;
  const pages = Math.max(1, Math.ceil(list.length / PAGE));
  const at = Math.min(page, pages);
  useEffect(() => setPage(0), [data.date, data.scope]);
  const pick = (next: typeof tab) => { setTab(next); setPage(0); };
  const keys = (e: KeyboardEvent<HTMLDivElement>) => {
    const next = e.key === "Home" ? "model" : e.key === "End" ? "project" : e.key === "ArrowLeft" || e.key === "ArrowRight" ? (project ? "model" : "project") : null;
    if (!next) return;
    e.preventDefault();
    pick(next);
    e.currentTarget.querySelector<HTMLElement>(`[data-tab="${next}"]`)?.focus();
  };
  const compact = at === 0;
  const more = list.length > TOP;
  const rows = compact ? list.slice(0, TOP) : list.slice((at - 1) * PAGE, at * PAGE);
  const rest = compact ? list.slice(TOP) : [];
  const restValue = rest.reduce((n, r) => n + r.value, 0);
  const heads = project ? ["排名", "项目", "用量分布", "Token", "占比"] : ["模型厂家", "模型", "思考强度", "Token", "占比"];
  return (
    <section className="mm-details" aria-label="用量明细">
      <div className="mm-sum">
        <h3>用量明细</h3>
        <div className="mm-tabs" role="tablist" aria-label="切换用量明细" onKeyDown={keys}>
          {([["model", "按模型", data.models.length], ["project", "按项目", data.projectCount]] as const).map(([id, label, n]) => (
            <button key={id} type="button" role="tab" data-tab={id} aria-selected={tab === id} tabIndex={tab === id ? 0 : -1} onClick={() => pick(id)}>
              <Glyph name={id} />{label}<b>{n}</b>
            </button>
          ))}
        </div>
        <div className="mm-paging">
          <span>{compact ? (more ? "Top 5 + 其他" : list.length ? "全部" : "") : `${at} / ${pages}`}</span>
          {!compact && pages > 1 && <>
            <button type="button" aria-label="上一页" disabled={at <= 1} onClick={() => setPage(at - 1)}>‹</button>
            <button type="button" aria-label="下一页" disabled={at >= pages} onClick={() => setPage(at + 1)}>›</button>
          </>}
          {more && <button type="button" onClick={() => setPage(compact ? 1 : 0)}>{compact ? "查看全部" : "收起"}</button>}
        </div>
      </div>
      {list.length ? (
        <div role="table" aria-label={project ? "按项目" : "按模型"}>
          <div className={`mm-row head${project ? " project" : ""}`} role="row">{heads.map((h) => <span key={h} role="columnheader">{h}</span>)}</div>
          {rows.map((r) => <Row key={r.key} row={r} total={data.total} project={project} />)}
          {rest.length > 0 && (
            <div className={`mm-row other${project ? " project" : ""}`} role="row">
              <span role="cell" className="mm-rest">{restLabel(rest, project)}</span>
              <span role="cell" className="mm-dist"><Track row={{ value: restValue }} total={data.total} /></span>
              <b role="cell"><Num value={restValue} /></b>
              <span role="cell">{percent(restValue, data.total)}</span>
            </div>
          )}
        </div>
      ) : <p className="mm-none">所选日期没有模型请求</p>}
    </section>
  );
}

export function UsageCard({ data }: { data: UsageCardData }) {
  return (
    <article className="mm-card" aria-label="Miaomo 用量纪念卡">
      <div className="mm-hero">
        <Artwork name="trail" className="mm-trail" />
        <div className="mm-post">
          <div className="mm-photo"><Artwork name="cat" label="蜷着尾巴小憩的 Miaomo" /></div>
          <div className="mm-tape" />
          <div className="mm-seal"><Artwork name="paw" />连续使用 <b>{data.streak}</b> 天</div>
        </div>
        <div className="mm-brand"><Artwork name="logo" className="mm-logo" /><Artwork name="word" className="mm-word" label="Miaomo" /><span>用量纪念卡</span></div>
        <div className="mm-date">{data.date}</div>
        <h2>Token 总量</h2>
        <div className="mm-total"><Num value={data.total} threshold={1e8} /></div>
        <dl className="mm-split">
          <div><dt>输入 Token</dt><dd><Num value={data.input} threshold={1e7} /></dd></div>
          <div><dt>输出 Token</dt><dd><Num value={data.output} threshold={1e7} /></dd></div>
          <div><dt>缓存命中率</dt><dd>{data.cache}</dd></div>
        </dl>
      </div>
      <div className="mm-activity">
        <Chart data={data} />
        <div className="mm-metrics">
          {data.metrics.map((m) => (
            <div key={m.label} title={m.hint}>
              <Glyph name={m.glyph} /><span>{m.label}</span>
              <b>{m.value === null ? metricText(m) : <Num value={m.value} threshold={1e4} suffix={m.more ? "+" : ""} />}</b>
            </div>
          ))}
        </div>
      </div>
      <Details data={data} />
      <footer className="mm-stub"><b>{data.serial}</b><span>{data.scope}</span><Artwork name="barcode" /></footer>
    </article>
  );
}
