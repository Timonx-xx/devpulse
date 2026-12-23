import { useEffect, useMemo, useRef, useState } from "react";
import { api, errText, timeAgo, type DocsState, type KbCategory, type KbEntry, type KbHit, type KbPolicy, type KbRoot } from "../api";
import { actions, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { Dialog } from "../components/Dialog";
import { Icon, type IconName } from "../components/Icon";
import { KbQaPanel } from "../components/KbQaPanel";
import { Markdown } from "../components/Markdown";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { Toolbar } from "../components/Toolbar";
import { layout } from "../layout";

export const CATS: Record<KbCategory, { label: string; icon: IconName; hint: string }> = {
  rule: { label: "规则", icon: "shield", hint: "AGENT_RULES 规则入口，高权重注入" },
  sop: { label: "SOP", icon: "checkCircle", hint: "标准作业程序与交付流程，高权重注入" },
  decision: { label: "决策", icon: "merge", hint: "为什么这么选，放弃了什么" },
  architecture: { label: "架构", icon: "overview", hint: "模块职责、结构与约束" },
  pitfall: { label: "踩坑", icon: "alert", hint: "现象、原因与如何避免" },
  contract: { label: "契约", icon: "swap", hint: "接口、数据与兼容约定" },
  guide: { label: "说明", icon: "file", hint: "其他文档" },
};
const CAT_KEYS = Object.keys(CATS) as KbCategory[];
const POLICY_META: Record<KbPolicy, { label: string; short: string; cls: string; tip: string }> = {
  priority: { label: "高权重注入", short: "高权重", cls: "priority", tip: "AGENT_RULES / SOP，派活时优先高权重注入" },
  normal: { label: "常规注入", short: "", cls: "normal", tip: "按任务相关性注入" },
  demoted: { label: "流水降权", short: "降权", cls: "demoted", tip: "变更流水类条目，派活与排序显著降权" },
  search_only: { label: "仅检索", short: "仅检索", cls: "search-only", tip: "历史快照条目，仅参与全文检索，不参与派活注入" },
};
const FRESH = { fresh: "与代码一致", stale: "待更新", unlinked: "未关联代码", unknown: "无法比对" } as const;
const body = (t: string) => t.replace(/^\uFEFF?---\r?\n(?=[^\n]*:)[\s\S]*?\r?\n---\r?\n/, "");
const words = (s: string) => s.split(/[,，、\n]/).map((x) => x.trim()).filter(Boolean);

function matchEntryPath(list: KbEntry[], want: string | null): string | null {
  if (!want) return null;
  const hit = list.find((e) => e.path === want || e.path === `docs/${want}`);
  return hit ? hit.path : null;
}

export function DocsPage({ initialProject, initialPath }: { initialProject?: string; initialPath?: string }) {
  const allSpaceProjects = useStore(scopedProjectsOf);
  const projects = useMemo(() => allSpaceProjects.filter((p) => !!p.local_path), [allSpaceProjects]);
  const settings = useStore((s) => s.settings);
  const [pid, setPid] = useState(initialProject ?? localStorage.getItem("dp.docsProject") ?? "");
  const [docs, setDocs] = useState<DocsState | null>(null);
  const [entries, setEntries] = useState<KbEntry[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [sel, setSel] = useState<string | null>(initialPath ?? null);
  const [text, setText] = useState<string | null>(null);
  const [draft, setDraft] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<KbHit[] | null>(null);
  const [cat, setCat] = useState<KbCategory | "stale" | "priority" | "search_only" | "all">("all");
  const [rootFilter, setRootFilter] = useState("");
  const [tag, setTag] = useState("");
  const [apifox, setApifox] = useState<string | null>(null);
  const imported = entries.find(e => e.source_kind === "apifox")?.path.split("/")[1];
  const [form, setForm] = useState<"new" | "meta" | null>(null);
  const [busy, setBusy] = useState(false);
  const [qaOpen, setQaOpen] = useState(false);
  const [qaFocusTick, setQaFocusTick] = useState(0);
  const seq = useRef(0);
  const autoScaffolded = useRef(new Set<string>());

  useEffect(() => {
    layout.setPanel(qaOpen);
    return () => layout.setPanel(false);
  }, [qaOpen]);

  useEffect(() => {
    if (projects.length && !projects.some((p) => p.id === pid)) setPid(projects[0].id);
  }, [projects, pid]);

  const load = async (select?: string) => {
    if (!pid || !projects.some((p) => p.id === pid)) return;
    const n = ++seq.current;
    try {
      let [d, list] = await Promise.all([api.projectDocs(pid), api.kbList(pid)]);
      if (n !== seq.current) return;
      // 若设置开启“自动创建骨架”且该项目无 docs/ 与 .ai/，自动补齐骨架一次
      if (!d.has_kb_dirs && settings?.auto_scaffold_kb && !autoScaffolded.current.has(pid)) {
        autoScaffolded.current.add(pid);
        try {
          const created = await api.scaffoldDocs(pid);
          if (created.length) {
            toast("已自动创建 .ai 与 docs 骨架", created.join("、"), "success");
            [d, list] = await Promise.all([api.projectDocs(pid), api.kbList(pid)]);
            if (n !== seq.current) return;
          }
        } catch (e) {
          toastError(e, "自动创建骨架失败");
        }
      }
      setDocs(d);
      setEntries(list);
      setError(null);
      setSel((cur) => {
        const want = select ?? cur;
        return (
          matchEntryPath(list, want) ??
          list.find((e) => e.policy === "priority" && e.category === "rule")?.path ??
          list.find((e) => e.path.toLowerCase().endsWith("/overview.md"))?.path ??
          list[0]?.path ??
          null
        );
      });
    } catch (e) {
      if (n === seq.current) {
        setDocs(null);
        setEntries([]);
        setError(errText(e));
      }
    }
  };

  useEffect(() => {
    if (pid) localStorage.setItem("dp.docsProject", pid);
    setDocs(null);
    setEntries([]);
    setTag("");
    setRootFilter("");
    setCat("all");
    setDraft(null);
    load();
  }, [pid, projects.length, settings?.auto_scaffold_kb]);

  const cur = entries.find((e) => e.path === sel);
  const curProject = projects.find((p) => p.id === pid);
  const askCurrentDoc = () => {
    setQaOpen(true);
    setQaFocusTick((n) => n + 1);
  };
  useEffect(() => {
    let off = false;
    setDraft(null);
    setText(null);
    if (sel && pid) api.readDoc(pid, sel).then((t) => !off && setText(t)).catch((e) => !off && setText(`读取失败：${errText(e)}`));
    return () => { off = true; };
  }, [sel, pid, cur?.updated_at]);

  useEffect(() => {
    if (!query.trim() || !pid) return setHits(null);
    let off = false;
    const t = setTimeout(() => api.kbSearch(pid, query).then((h) => !off && setHits(h)).catch(toastError), 160);
    return () => { off = true; clearTimeout(t); };
  }, [query, pid, entries]);

  const tags = useMemo(() => {
    const m = new Map<string, number>();
    for (const e of entries) for (const t of e.tags) m.set(t, (m.get(t) ?? 0) + 1);
    return [...m].sort((a, b) => b[1] - a[1]);
  }, [entries]);
  const rootCounts = useMemo(() => {
    const m = new Map<string, number>();
    for (const e of entries) m.set(e.root, (m.get(e.root) ?? 0) + 1);
    return m;
  }, [entries]);
  const stale = entries.filter((e) => e.freshness.state === "stale").length;
  const priorityCount = entries.filter((e) => e.policy === "priority").length;
  const snapCount = entries.filter((e) => e.policy === "search_only").length;
  const snippet = new Map(hits?.map((h) => [h.path, h]));
  const order = hits ? (hits.map((h) => entries.find((e) => e.path === h.path)).filter(Boolean) as KbEntry[]) : entries;
  const shown = order.filter((e) => {
    const catOk =
      cat === "all" ||
      (cat === "stale" ? e.freshness.state === "stale" : cat === "priority" ? e.policy === "priority" : cat === "search_only" ? e.policy === "search_only" : e.category === cat);
    return catOk && (!rootFilter || e.root === rootFilter) && (!tag || e.tags.includes(tag));
  });
  const groups = CAT_KEYS.map((k) => [k, shown.filter((e) => e.category === k)] as const).filter(([, l]) => l.length);

  const leave = async () => draft === null || draft === text || confirmDialog("放弃未保存的修改？", <p>当前文档的改动还没有保存。</p>, { danger: true, okText: "放弃" });
  const pick = async (path: string) => { if (path !== sel && (await leave())) setSel(path); };
  const act = async (f: () => Promise<unknown>) => { setBusy(true); try { await f(); } catch (e) { toastError(e); } finally { setBusy(false); } };

  // 仅当项目根及全部子项目均不存在 .ai/ 或 docs/ 时提示骨架缺失；任一存在即不再催补根骨架
  const missingItems: string[] = [];

  const row = (e: KbEntry) => {
    const pm = POLICY_META[e.policy] ?? POLICY_META.normal;
    return (
      <button key={e.path} className={"kb-row" + (sel === e.path ? " sel" : "")} aria-current={sel === e.path || undefined} title={`${e.path}${pm.tip ? ` · ${pm.tip}` : ""}`} onClick={() => pick(e.path)}>
        <span className="kb-row-t">
          <b>{e.title}</b>
          {pm.short && <em className={"kb-pol " + pm.cls}>{pm.short}</em>}
          {e.freshness.state === "stale" && <i className="dot dot-w" title="待更新" />}
        </span>
        <small>{snippet.get(e.path)?.snippet || (e.scope ? `${e.scope} · ` : "") + (e.tags.join(" · ") || e.summary || e.path)}</small>
      </button>
    );
  };

  return (
    <div className="page docspage">
      <Toolbar title="项目知识库">
        <Select label="项目" icon="folder" value={pid} onChange={async (v) => { if (await leave()) { setSel(null); setPid(v); } }} placeholder="还没有项目" options={projects.map((p) => ({ value: p.id, label: p.name }))} />
        <div className="spacer" data-tauri-drag-region />
        <button className="btn icon ghost" title="刷新" aria-label="刷新" onClick={async () => { if (await leave()) load(); }}><Icon name="refresh" /></button>
        {pid && curProject && (
          <button
            className={"btn" + (qaOpen ? " primary" : "")}
            title="选本机 Agent 自动带知识库检索上下文，流式查询总结项目信息或任意问题"
            aria-pressed={qaOpen}
            onClick={() => setQaOpen((v) => !v)}
          >
            <Icon name="spark" size={14} />问知识库
          </button>
        )}
        {docs?.has_kb_dirs && <button className="btn" onClick={() => setForm("new")}><Icon name="plus" size={14} />新建条目</button>}
        {pid && <button className="btn" onClick={async () => { if (await leave()) setApifox(imported ?? ""); }}>Apifox{imported ? " · 已启用" : ""}</button>}
      </Toolbar>
      {apifox !== null && <Dialog title="Apifox 接口文档" onClose={() => { if (!busy) setApifox(null); }} actions={<>
        {imported && <button className="btn" disabled={busy} onClick={() => act(async () => {
          await api.kbApifox(pid, null); setApifox(null); await load();
        })}>关闭并清除接口</button>}
        <button className="btn primary" disabled={busy || !/^[0-9]{1,20}$/.test(apifox)} onClick={() => act(async () => {
          const count = await api.kbApifox(pid, apifox);
          setApifox(null); setQuery(""); setCat("all"); setTag(""); setRootFilter("");
          await load(); toast("已导入 Apifox 接口", count + " 条", "success");
        })}>{busy ? "处理中…" : imported ? "刷新并替换" : "启用并导入"}</button>
      </>}>
        <p>请先安装并登录 apifox-cli。手动导入主分支接口，保存在本机，供此仓库的知识库检索、问答和派活按需引用。命中的内容会发送给所选模型。</p>
        <label>Apifox 项目 ID <input disabled={busy} value={apifox} onChange={e => setApifox(e.target.value.trim())} /></label>
      </Dialog>}
      {error ? <div className="center muted">{error}</div> : !docs ? <div className="center muted">{projects.length ? "加载中…" : "先在“新任务”中添加项目"}</div> : !docs.has_kb_dirs && !imported ? (
        <div className={"docs-empty-wrap" + (qaOpen ? " with-qa" : "")}>
          <div className="center">
            <Icon name="book" size={28} className="empty-i" />
            <p>这个项目还没有 <code>.ai/</code> 与 <code>docs/</code> 目录</p>
            <p className="muted small">DevPulse 支持自动发现项目内 <code>docs/</code> 与根/子项目 <code>.ai/</code>。现在创建可一键生成规则入口（<code>.ai/AGENT_RULES.md</code>）、SOP 模板（<code>.ai/sop/</code>）与项目速览骨架。</p>
            <div className="row gap">
              <button className="btn primary" disabled={busy} onClick={() => act(async () => { const c = await api.scaffoldDocs(pid); toast("已创建 .ai 与 docs 骨架", c.join("、"), "success"); await load(); })}>创建 .ai 与 docs 骨架</button>
              <button className="btn" onClick={() => setQaOpen(true)}><Icon name="spark" size={14} />直接问 Agent 总结项目</button>
              <button className="btn" onClick={() => actions.go({ kind: "settings", pane: "prompt" })}>设置自动创建开关</button>
            </div>
          </div>
          {qaOpen && curProject && (
            <KbQaPanel
              projectId={pid}
              projectName={curProject.name}
              entries={entries}
              onSelectDoc={(p) => { pick(p); }}
              onClose={() => setQaOpen(false)}
            />
          )}
        </div>
      ) : (
        <div className={"docs-body" + (qaOpen ? " with-qa" : "")}>
          <div className="docs-nav">
            <div className="kb-top">
              <label className="side-filter">
                <Icon name="search" size={14} />
                <input placeholder="搜索标题、标签、路径和正文" aria-label="搜索知识库" value={query} onChange={(e) => setQuery(e.target.value)} onKeyDown={(e) => e.key === "Escape" && setQuery("")} />
                {query && <button aria-label="清空搜索" onClick={() => setQuery("")}><Icon name="x" size={12} /></button>}
              </label>
              <div className="kb-chips" role="group" aria-label="分类与策略">
                {([
                  ["all", "全部", entries.length],
                  ...(priorityCount ? [["priority", "高权重", priorityCount] as const] : []),
                  ...(stale ? [["stale", "待更新", stale] as const] : []),
                  ...(snapCount ? [["search_only", "仅检索", snapCount] as const] : []),
                  ...CAT_KEYS.map((k) => [k, CATS[k].label, entries.filter((e) => e.category === k).length] as const).filter((x) => x[2]),
                ] as const).map(([k, label, n]) => (
                  <button key={k} className={cat === k ? "on" : ""} aria-pressed={cat === k} onClick={() => setCat(k)}>{label}<em>{n}</em></button>
                ))}
              </div>
              {docs.kb_roots.length > 1 && (
                <Select
                  label="目录"
                  icon="folder"
                  value={rootFilter}
                  onChange={setRootFilter}
                  options={[
                    { value: "", label: `全部目录（${docs.kb_roots.length} 个）` },
                    ...docs.kb_roots.map((r) => ({
                      value: r.path,
                      label: `${r.path}/`,
                      hint: `${r.kind === "ai" ? "AI 规则" : "文档"} · ${rootCounts.get(r.path) ?? 0} 篇`,
                    })),
                  ]}
                />
              )}
              {tags.length > 0 && <Select label="标签" icon="tag" value={tag} onChange={setTag} options={[{ value: "", label: "全部标签" }, ...tags.map(([t, n]) => ({ value: t, label: t, hint: `${n} 篇` }))]} />}
            </div>
            <div className="kb-list">
              {shown.length === 0 && <p className="sec-empty">{query ? `没有找到“${query}”` : "没有符合条件的条目"}</p>}
              {hits ? shown.map(row) : groups.map(([k, l]) => <div key={k} className="sec"><div className="sec-h">{CATS[k].label}<span className="sec-n">{l.length}</span></div>{l.map(row)}</div>)}
              {missingItems.length > 0 && (
                <p className="kb-miss">缺少 {missingItems.join("、")}
                  <button className="link" onClick={() => act(async () => { const c = await api.scaffoldDocs(pid); toast("已补齐骨架", c.join("、") || "无需新建", "success"); await load(); })}>补齐骨架</button></p>
              )}
            </div>
          </div>
          <div className="docs-content">
            {!cur ? <p className="muted center">已发现的目录里还没有 Markdown 文档，点右上角“新建条目”开始</p> : (
              <article className="kb-doc">
                <header className="kb-h">
                  <span className="pill">{CATS[cur.category].label}</span>
                  <span className={"kb-pol " + (POLICY_META[cur.policy]?.cls ?? "normal")} title={POLICY_META[cur.policy]?.tip}>{POLICY_META[cur.policy]?.label ?? "常规"}</span>
                  {cur.tags.map((t) => <button key={t} className="kb-tag" onClick={() => setTag(tag === t ? "" : t)}>#{t}</button>)}
                  <span className="kb-path">{cur.path} · {timeAgo(cur.updated_at)}</span>
                  <span className="spacer" />
                  {draft === null ? <>
                    <button className="btn small" title="打开问答面板并附带当前文档" onClick={askCurrentDoc}><Icon name="spark" size={12} />问这篇</button>
                    {cur.source_kind !== "apifox" && <><button className="btn small" onClick={() => setForm("meta")}>属性</button>
                    <button className="btn small" disabled={text === null} onClick={() => setDraft(text)}>编辑</button></>}
                  </> : <>
                    <button className="btn small" onClick={async () => { if (await leave()) setDraft(null); }}>取消</button>
                    <button className="btn small primary" disabled={busy || draft === text} onClick={() => act(async () => { await api.kbSave(pid, cur.path, draft, text ?? ""); setText(draft); setDraft(null); await load(); })}>保存</button>
                  </>}
                </header>
                {draft === null && cur.source_kind !== "apifox" && <Fresh e={cur} busy={busy}
                  onVerify={() => act(async () => { await api.kbVerify(pid, cur.path); await load(); toast("已标记核对", "核对记录写在文档头部，记得随代码提交", "success"); })}
                  onDispatch={() => actions.go({ kind: "new", projectId: pid, prompt: `${cur.path} 写成之后，这些关联代码有改动：${cur.freshness.changed.join("、")}。请对照当前代码核对这篇文档，原位更新不一致的内容；如果没有不一致，说明核对结论即可，不要改代码。` })} />}
                {draft !== null ? <textarea className="kb-edit" aria-label="编辑文档" autoFocus spellCheck={false} value={draft} onChange={(e) => setDraft(e.target.value)} /> : text !== null && <Markdown text={body(text)} />}
              </article>
            )}
          </div>
          {qaOpen && curProject && (
            <KbQaPanel
              projectId={pid}
              projectName={curProject.name}
              entries={entries}
              currentEntry={cur}
              focusTick={qaFocusTick}
              onSelectDoc={(p) => { pick(p); }}
              onClose={() => setQaOpen(false)}
            />
          )}
        </div>
      )}
      {form && <EntryForm entry={form === "meta" ? cur : undefined} roots={docs?.kb_roots ?? []} defaultRoot={rootFilter} onClose={() => setForm(null)} onSubmit={async (m) => {
        if (form === "meta" && cur) { await api.kbMeta(pid, cur.path, m); await load(); }
        else if (await leave()) { const p = await api.kbCreate(pid, m); setQuery(""); setCat("all"); setTag(""); setRootFilter(""); await load(p); toast("已新建条目", p, "success"); }
        setForm(null);
      }} />}
    </div>
  );
}

/** 保鲜状态：一致时只占一行小字，待更新时给出原因与两种处理方式。 */
function Fresh({ e, busy, onVerify, onDispatch }: { e: KbEntry; busy: boolean; onVerify: () => void; onDispatch: () => void }) {
  const f = e.freshness;
  if (f.state !== "stale") {
    const why = f.state === "fresh" ? `关联 ${e.covers.length} 处代码，文档之后没有改动` : f.state === "unlinked" ? "在“属性”里填写关联代码后，可自动提醒更新" : "不是 git 仓库，或文档还没有提交记录";
    return <p className="kb-ok"><span className={"dot " + (f.state === "fresh" ? "dot-ok" : "dot-n")} />{FRESH[f.state]}<span>{why}</span></p>;
  }
  return (
    <div className="banner warn kb-stale">
      <Icon name="alert" />
      <span className="banner-t"><b>待更新</b> 文档之后，关联代码有改动{e.inferred && "（关联由正文中的路径推断）"}
        <small>{f.changed.slice(0, 5).map((c) => <code key={c}>{c}</code>)}{f.changed.length > 5 && ` 等 ${f.changed.length} 个文件`}</small></span>
      <button className="btn small" disabled={busy} onClick={onVerify}>内容仍正确</button>
      <button className="btn small primary" onClick={onDispatch}>派活更新…</button>
    </div>
  );
}

function EntryForm({
  entry,
  roots,
  defaultRoot,
  onClose,
  onSubmit,
}: {
  entry?: KbEntry;
  roots: KbRoot[];
  defaultRoot: string;
  onClose: () => void;
  onSubmit: (m: { category: string; title: string; tags: string[]; covers: string[]; target_root?: string | null }) => Promise<void>;
}) {
  const [category, setCategory] = useState<KbCategory>(entry?.category ?? "decision");
  const [title, setTitle] = useState("");
  const [tags, setTags] = useState(entry?.tags.join("，") ?? "");
  const [covers, setCovers] = useState(entry?.covers.join("\n") ?? "");
  const [targetRoot, setTargetRoot] = useState(defaultRoot);
  const [busy, setBusy] = useState(false);
  const ok = !!entry || !!title.trim();
  const submit = async () => {
    if (!ok || busy) return;
    setBusy(true);
    try { await onSubmit({ category, title, tags: words(tags), covers: words(covers), target_root: targetRoot || null }); } catch (e) { toastError(e); } finally { setBusy(false); }
  };
  return (
    <Dialog title={entry ? `属性：${entry.title}` : "新建条目"} onClose={onClose} actions={<><button className="btn" onClick={onClose}>取消</button><button className="btn primary" disabled={!ok || busy} onClick={submit}>{entry ? "保存" : "按模板创建"}</button></>}>
      <div className="kb-cats" role="radiogroup" aria-label="分类">
        {CAT_KEYS.map((k) => (
          <button key={k} type="button" role="radio" aria-checked={category === k} className={category === k ? "on" : ""} onClick={() => setCategory(k)}>
            <Icon name={CATS[k].icon} /><b>{CATS[k].label}</b><small>{CATS[k].hint}</small>
          </button>
        ))}
      </div>
      {!entry && roots.length > 1 && (
        <label className="field">保存目录
          <Select
            label="保存目录"
            icon="folder"
            value={targetRoot}
            onChange={setTargetRoot}
            options={[
              { value: "", label: "自动（规则/SOP 存 .ai/，其余存 docs/）" },
              ...roots.map((r) => ({ value: r.path, label: `${r.path}/`, hint: r.kind === "ai" ? "AI 规则目录" : "文档目录" })),
            ]}
          />
        </label>
      )}
      {!entry && <label className="field">标题<input className="input" autoFocus value={title} onChange={(e) => setTitle(e.target.value)} onKeyDown={(e) => e.key === "Enter" && submit()} placeholder="一句话说清结论或主题" /></label>}
      <label className="field">标签<input className="input" value={tags} onChange={(e) => setTags(e.target.value)} placeholder="用逗号分隔，例如：登录，支付" /></label>
      <label className="field">关联代码<textarea className="input" rows={3} value={covers} onChange={(e) => setCovers(e.target.value)} placeholder={"每行一个文件或目录，例如：\nsrc/auth/session.ts"} /></label>
      <p className="muted small">关联代码改动而文档没有更新时，会标为待更新。</p>
    </Dialog>
  );
}
