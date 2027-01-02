import { useEffect, useRef, useState, type ReactNode } from "react";
import { api, errText, onKbProgress, type KbCategory, type KbHealth } from "../api";
import { getCachedKbHealth, setCachedKbHealth } from "../kbCache";
import { ATTR_LABEL, CAT_LABEL } from "../kbLabels";
import { Icon } from "./Icon";

const TOP = 10;
const pct = (n: number, of: number) => (of ? Math.round((n / of) * 100) : 0);
const num = (n: number) => n.toLocaleString();

/** 默认显示前 TOP 条，其余点击展开。 */
function Rows<T>({ items, render }: { items: T[]; render: (t: T) => ReactNode }) {
  const [all, setAll] = useState(false);
  return (
    <>
      <div className="kbh-rows">{(all ? items : items.slice(0, TOP)).map(render)}</div>
      {items.length > TOP && <button className="link kbh-more" onClick={() => setAll(!all)}>{all ? "收起" : `显示全部 ${items.length} 项`}</button>}
    </>
  );
}

function Card({ title, note, children }: { title: string; note: ReactNode; children: ReactNode }) {
  return <section className="kbh-card" aria-label={title}><h3>{title}</h3><p className="kbh-note">{note}</p>{children}</section>;
}

function Tile({ label, value, unit, sub, warn }: { label: string; value: ReactNode; unit?: string; sub: ReactNode; warn?: boolean }) {
  return (
    <div className="kbh-tile">
      <span>{label}</span>
      <b>{value}{unit && <small>{unit}</small>}{warn && <Icon name="alert" size={14} />}</b>
      <em>{sub}</em>
    </div>
  );
}

/** 知识库健康度：只呈现文档自身的状态，不含任何成员维度。`version` 变化时重新统计；命中缓存先出已有统计并后台刷新。 */
export function KbHealthPanel({
  projectId,
  version,
  syncing = false,
  progress = null,
  onOpenDoc,
  onShowCategory,
}: {
  projectId: string;
  version: unknown;
  syncing?: boolean;
  progress?: { processed: number; total: number } | null;
  onOpenDoc: (path: string) => void;
  onShowCategory: (c: KbCategory | "all", staleOnly: boolean) => void;
}) {
  const [data, setData] = useState<KbHealth | null>(() => getCachedKbHealth(projectId));
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [liveProgress, setLiveProgress] = useState<{ processed: number; total: number } | null>(progress);
  const [tick, setTick] = useState(0);
  const batchCounter = useRef(0);

  useEffect(() => {
    setLiveProgress(progress);
  }, [progress?.processed, progress?.total]);

  useEffect(() => {
    setData(getCachedKbHealth(projectId));
    setError(null);
    batchCounter.current = 0;
  }, [projectId]);

  useEffect(() => {
    let off = false;
    setError(null);
    setRefreshing(true);
    api
      .kbHealth(projectId)
      .then((d) => {
        if (off) return;
        setCachedKbHealth(projectId, d);
        setData(d);
      })
      .catch((e) => {
        if (!off) setError(errText(e));
      })
      .finally(() => {
        if (!off) setRefreshing(false);
      });
    return () => { off = true; };
  }, [projectId, version, tick]);

  useEffect(() => {
    if (!projectId || typeof onKbProgress !== "function") return;
    const un = onKbProgress((ev) => {
      if (ev.project_id !== projectId || ev.extra_project_ids.length > 0) return;
      if (ev.stage === "freshness") {
        setLiveProgress(ev.freshness_ready ? null : { processed: ev.processed, total: ev.total });
        batchCounter.current += 1;
        if (ev.freshness_ready || batchCounter.current % 3 === 0) {
          setTick((t) => t + 1);
        }
      } else if (ev.stage === "done" || ev.stage === "indexed") {
        setLiveProgress(ev.freshness_ready ? null : ev.total > 0 ? { processed: ev.processed, total: ev.total } : null);
        setTick((t) => t + 1);
      }
    });
    return () => {
      un.then((f) => f());
    };
  }, [projectId]);

  if (error && !data) return <div className="center muted">统计失败：{error}</div>;
  if (!data) return <div className="center muted">统计中…</div>;

  const { total, stale, modules, refs } = data;
  const comparable = data.fresh + stale;
  const gaps = modules?.filter((m) => !m.docs) ?? [];
  const covered = modules?.filter((m) => m.docs) ?? [];
  const cats = [...data.categories].sort((a, b) => b.count - a.count);
  const maxCat = Math.max(1, ...cats.map((c) => c.count));
  const maxRef = Math.max(1, ...refs.map((r) => r.uses + r.links));
  const where = (paths: string[]) => paths.map((p) => (p === "." ? "整个仓库" : p)).join("、");
  const activeProg = liveProgress && liveProgress.total > 0 ? liveProgress : null;
  const showBanner = Boolean(error || refreshing || syncing || activeProg);

  return (
    <div className="kbh">
      <div className="kbh-in">
        {showBanner && (
          <div className={"kbh-status" + (error ? " warn" : "")} role="status" aria-live="polite">
            {error ? (
              <>
                <Icon name="alert" size={13} />
                <span>刷新统计失败（当前展示已有缓存）：{error}</span>
              </>
            ) : (
              <>
                <span className="spin" />
                <span>
                  {activeProg
                    ? `后台分批校验代码保鲜度 ${activeProg.processed}/${activeProg.total}（${pct(activeProg.processed, activeProg.total)}%）…已先展示已有统计`
                    : "正在后台刷新健康度统计…已先展示已有数据"}
                </span>
                {activeProg && (
                  <span className="kb-prog-bar" aria-hidden="true">
                    <i style={{ width: `${Math.min(100, pct(activeProg.processed, activeProg.total))}%` }} />
                  </span>
                )}
              </>
            )}
          </div>
        )}
        <div className="kbh-tiles">
          <Tile label="文档" value={num(total)} unit="篇" sub={data.api_entries ? `另有 ${num(data.api_entries)} 条 Apifox 接口，不计入统计` : `${cats.filter((c) => c.count).length} 个分类`} />
          <Tile label={ATTR_LABEL.stale} value={comparable ? pct(stale, comparable) : "—"} unit={comparable ? "%" : undefined} warn={stale > 0}
            sub={comparable ? `可比对的 ${comparable} 篇中有 ${stale} 篇` : "没有可与代码比对的文档"} />
          <Tile label="模块覆盖" value={modules ? `${covered.length}/${modules.length}` : "—"} warn={gaps.length > 0}
            sub={!modules ? "未绑定本机代码目录" : gaps.length ? `${gaps.length} 个模块没有文档` : "全部模块都有文档"} />
          <Tile label="超长文档" value={data.long_docs.length} unit="篇" warn={data.long_docs.length > 0} sub={data.long_docs.length ? "Agent 难以一次读完" : "篇幅都合适"} />
        </div>

        <div className="kbh-grid">
          <div className="kbh-col">
          <Card title="分类数量" note={data.unlinked + data.unknown > 0 ? `${data.unlinked + data.unknown} 篇未关联代码或无法比对，不参与复核判断` : "全部文档都已关联代码"}>
            <div className="kbh-rows">
              {cats.map((c) => (
                <div key={c.category} className="kbh-cat">
                  <button className="kbh-row" disabled={!c.count} title={`查看${CAT_LABEL[c.category]}`} onClick={() => onShowCategory(c.category, false)}>
                    <span className="kbh-name">{CAT_LABEL[c.category]}</span>
                    <span className="kbh-bar"><i style={{ width: `${(c.count / maxCat) * 100}%` }} /></span>
                    <span className="kbh-n">{c.count}</span>
                  </button>
                  {c.stale > 0
                    ? <button className="kbh-stale" title={`查看${CAT_LABEL[c.category]}中${ATTR_LABEL.stale}的文档`} onClick={() => onShowCategory(c.category, true)}><i className="dot dot-w" />{c.stale} 篇{ATTR_LABEL.stale}</button>
                    : <span className="kbh-stale" />}
                </div>
              ))}
            </div>
            {stale > 0 && <button className="link kbh-more" onClick={() => onShowCategory("all", true)}>查看全部 {stale} 篇{ATTR_LABEL.stale}</button>}
          </Card>

          <Card title="引用排行" note={`派活：正文直注或 Agent 自主选读的回合数（仅列入静态目录不计），仅本机记录；互链：链接到它的文档数。${data.unreferenced ? `${data.unreferenced} 篇从未被引用` : ""}`}>
            {!refs.length ? <p className="kbh-empty">还没有文档被引用</p> : <Rows items={refs} render={(r) => (
              <button key={r.path} className="kbh-row kbh-ref" title={r.path} onClick={() => onOpenDoc(r.path)}>
                <span className="kbh-name">{r.title}</span>
                <span className="kbh-sub">派活 {r.uses} · 互链 {r.links}</span>
                <span className="kbh-bar"><i style={{ width: `${((r.uses + r.links) / maxRef) * 100}%` }} /></span>
                <span className="kbh-n">{r.uses + r.links}</span>
              </button>
            )} />}
          </Card>
          </div>
          <div className="kbh-col">
          <Card title="模块覆盖" note="文档放在模块目录内，或关联代码落在模块内，即算覆盖；变更流水与历史快照不算">
            {!modules ? <p className="kbh-empty">绑定本机代码目录后可统计</p> : (
              <>
                {gaps.length > 0 && <h4>无文档模块 <span>{gaps.length}</span></h4>}
                {gaps.length > 0 && <Rows items={gaps} render={(m) => (
                  <div key={m.paths.join()} className="kbh-mod"><i className="dot dot-w" title="这个模块还没有文档" /><b>{m.name}</b><code>{where(m.paths)}</code></div>
                )} />}
                {covered.length > 0 && <h4>已有文档 <span>{covered.length}</span></h4>}
                <Rows items={covered} render={(m) => (
                  <div key={m.paths.join()} className="kbh-mod"><i className="dot dot-ok" /><b>{m.name}</b><code>{where(m.paths)}</code><span>{m.docs} 篇{m.stale > 0 && ` · ${m.stale} 篇${ATTR_LABEL.stale}`}</span></div>
                )} />
              </>
            )}
          </Card>

          <Card title="超长文档预警" note="建议拆分，或把要点提到开头；变更流水与历史快照不检查">
            {!data.long_docs.length ? <p className="kbh-empty">没有超长文档</p> : <Rows items={data.long_docs} render={(d) => {
              const skipped = d.reason === "skipped";
              const why = skipped ? "超过 512 KB，未收录，检索和派活都用不到" : d.reason === "budget" ? `派活必读，超出 ${num(d.limit)} token 预算，会被截断` : `超出单次阅读上限 ${num(d.limit)} token，需分页读取`;
              const inner = <><span className="kbh-name">{d.title}</span><span className="kbh-n">{skipped ? `${num(Math.round(d.bytes / 1024))} KB` : `约 ${num(d.tokens)} token`}</span><span className="kbh-sub">{why}</span></>;
              return skipped
                ? <div key={d.path} className="kbh-row kbh-long" title={d.path}>{inner}</div>
                : <button key={d.path} className="kbh-row kbh-long" title={d.path} onClick={() => onOpenDoc(d.path)}>{inner}</button>;
            }} />}
          </Card>

          <Card title="可索引性体检" note="检查不利于 Agent 仅凭静态标题目录准确选读的活跃文档（标题笼统、重复标题或超长缺少二级标题）">
            {!(data.indexability_issues?.length) ? (
              <p className="kbh-empty">所有活跃文档标题清晰，利于 Agent 按需选读</p>
            ) : (
              <Rows
                items={data.indexability_issues}
                render={(it) => {
                  const tag = it.reason === "generic_title" ? "标题笼统" : it.reason === "duplicate_title" ? "标题重复" : "缺少分节";
                  return (
                    <button key={`${it.reason}-${it.path}`} className="kbh-row kbh-long" title={`${it.path}：${it.detail}`} onClick={() => onOpenDoc(it.path)}>
                      <span className="kbh-name">{it.title}</span>
                      <span className="kbh-n">{tag}</span>
                      <span className="kbh-sub">{it.detail}</span>
                    </button>
                  );
                }}
              />
            )}
          </Card>
          </div>
        </div>
      </div>
    </div>
  );
}
