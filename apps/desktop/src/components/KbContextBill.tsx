import { useEffect, useMemo, useState } from "react";
import { api, type KbEntry, type KnowledgeManifest, type KnowledgeManifestItem } from "../api";
import { actions } from "../store";
import { ATTR_LABEL } from "../kbLabels";
import { Icon } from "./Icon";

export interface L2ExpandedItem {
  path: string;
  title?: string;
  tokens?: number;
}

const MODE_LABEL: Record<string, string> = {
  full: "全文",
  partial_pointer: "节选+指针",
  pointer_degraded: "超限降级指针",
  index: "索引",
};

function labelPath(p: string) {
  return p.startsWith("docs/") || p.startsWith(".ai/") || p.includes("/.ai/") || p.includes("/docs/") ? p : `docs/${p}`;
}

export function KbContextBill({
  projectId,
  manifest,
  legacyEntries,
  l2Expanded = [],
  pinned = [],
  excluded = [],
  editable = false,
  compact = false,
  onChangePrefs,
  hintText,
}: {
  projectId?: string | null;
  manifest?: KnowledgeManifest | null;
  legacyEntries?: { path: string; title: string; stale: boolean }[];
  l2Expanded?: L2ExpandedItem[];
  pinned?: string[];
  excluded?: string[];
  editable?: boolean;
  compact?: boolean;
  onChangePrefs?: (nextPinned: string[], nextExcluded: string[]) => void;
  hintText?: string;
}) {
  const [open, setOpen] = useState(false);
  const [adding, setAdding] = useState(false);
  const [query, setQuery] = useState("");
  const [allKb, setAllKb] = useState<KbEntry[] | null>(null);

  useEffect(() => {
    if (!adding || !projectId || allKb !== null) return;
    let alive = true;
    api.kbList(projectId).then((list) => { if (alive) setAllKb(list); }).catch(() => { if (alive) setAllKb([]); });
    return () => { alive = false; };
  }, [adding, projectId, allKb]);

  // 合并 manifest 中的 L2 展开路径与实时事件记录
  const expandedList = useMemo(() => {
    const map = new Map<string, L2ExpandedItem>();
    for (const p of manifest?.l2_expanded_paths ?? []) {
      map.set(p, { path: p });
    }
    for (const e of l2Expanded) {
      const prev = map.get(e.path);
      map.set(e.path, {
        path: e.path,
        title: e.title || prev?.title,
        tokens: (prev?.tokens ?? 0) + (e.tokens ?? 0) || e.tokens,
      });
    }
    return [...map.values()];
  }, [manifest?.l2_expanded_paths, l2Expanded]);

  const items: KnowledgeManifestItem[] = manifest?.items ?? [];
  const injectedSet = useMemo(() => new Set(items.map((i) => i.path)), [items]);
  const excludedSet = useMemo(() => new Set(excluded), [excluded]);

  const candidates = useMemo(() => {
    if (!allKb) return [];
    const q = query.trim().toLowerCase();
    return allKb
      .filter((e) => !injectedSet.has(e.path))
      .filter((e) => !q || e.title.toLowerCase().includes(q) || e.path.toLowerCase().includes(q) || e.tags.some((t) => t.toLowerCase().includes(q)))
      .slice(0, 12);
  }, [allKb, injectedSet, query]);

  const handleRemove = (path: string) => {
    if (!onChangePrefs) return;
    const nextPinned = pinned.filter((p) => p !== path);
    const nextExcluded = excluded.includes(path) ? excluded : [...excluded, path];
    onChangePrefs(nextPinned, nextExcluded);
  };

  const handleAdd = (path: string) => {
    if (!onChangePrefs) return;
    const nextExcluded = excluded.filter((p) => p !== path);
    const nextPinned = pinned.includes(path) ? pinned : [...pinned, path];
    onChangePrefs(nextPinned, nextExcluded);
  };

  const handleRestore = (path: string) => {
    if (!onChangePrefs) return;
    onChangePrefs(pinned, excluded.filter((p) => p !== path));
  };

  // 兼容旧历史记录（无 manifest 字段）
  if (!manifest) {
    if (!legacyEntries?.length) return null;
    return (
      <div className="kb-used">
        <Icon name="book" size={14} />附带知识
        {legacyEntries.map((e) => (
          <button
            key={e.path}
            title={e.stale ? `${labelPath(e.path)}（${ATTR_LABEL.stale}）` : labelPath(e.path)}
            onClick={() => actions.go({ kind: "docs", projectId: projectId ?? undefined, path: e.path })}
          >
            {e.stale && <i className="dot dot-w" />}
            {e.title}
          </button>
        ))}
      </div>
    );
  }

  if (manifest.injected_count === 0 && expandedList.length === 0 && excluded.length === 0 && !editable) {
    return null;
  }

  return (
    <div className={"kb-bill" + (compact ? " compact" : "") + (open ? " open" : "")}>
      <button
        type="button"
        className="kb-bill-head"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name="book" size={13} />
        <span className="kb-bill-title">上下文账单</span>
        <span className="kb-bill-stat">
          带了 <b>{manifest.injected_count}</b> 篇
          <span className="muted">（L0 {manifest.l0_count} · L1 {manifest.l1_count}）</span>
        </span>
        <span className="kb-bill-sep">·</span>
        <span className="kb-bill-stat" title={`L0 ${manifest.l0_tokens}/${manifest.l0_budget} tok · L1 ${manifest.l1_tokens}/${manifest.l1_budget} tok · 首轮上限 ${manifest.total_budget} tok`}>
          约 <b>{manifest.injected_tokens.toLocaleString()}</b> tok
        </span>
        {expandedList.length > 0 && (
          <>
            <span className="kb-bill-sep">·</span>
            <span className="kb-bill-stat accent">按需展开 <b>{expandedList.length}</b> 篇</span>
          </>
        )}
        {manifest.full_corpus_tokens > manifest.injected_tokens && manifest.saved_percent > 0 && (
          <>
            <span className="kb-bill-sep">·</span>
            <span className="kb-bill-stat ok" title={`项目知识库全量约 ${manifest.full_corpus_tokens.toLocaleString()} tok（共 ${manifest.total_kb_entries} 篇）`}>
              较全量省 <b>{manifest.saved_percent}%</b>
            </span>
          </>
        )}
        {excluded.length > 0 && <span className="kb-badge mute">已排除 {excluded.length}</span>}
        <span className="spacer" />
        <Icon name="chevron" size={12} className={"kb-bill-chev" + (open ? " rot" : "")} />
      </button>

      {open && (
        <div className="kb-bill-body">
          <div className="kb-bill-meta">
            <span>L0 核心 {manifest.l0_tokens.toLocaleString()}/{manifest.l0_budget.toLocaleString()} tok</span>
            <span>L1 索引 {manifest.l1_tokens.toLocaleString()}/{manifest.l1_budget.toLocaleString()} tok</span>
            {manifest.guardrail_count > 0 && <span>红黑榜/复盘保护 {manifest.guardrail_count} 篇</span>}
            {manifest.l0_degraded_count > 0 && <span className="warn">L0 超限降级指针 {manifest.l0_degraded_count} 篇</span>}
            {manifest.skipped_low_relevance > 0 && <span>未预载低相关 {manifest.skipped_low_relevance} 篇（Agent 可 L2 按需检索）</span>}
            {hintText && <span className="muted">{hintText}</span>}
          </div>

          {items.length > 0 ? (
            <div className="kb-bill-list">
              {items.map((it) => {
                const isExcluded = excludedSet.has(it.path);
                return (
                  <div key={it.path} className={"kb-bill-row" + (isExcluded ? " is-excluded" : "")}>
                    <span className={"kb-badge " + (it.layer === "L0" ? "l0" : "l1")}>
                      {it.layer}
                    </span>
                    <span className={"kb-badge " + (it.mode === "pointer_degraded" ? "warn" : "mute")}>
                      {MODE_LABEL[it.mode] ?? it.mode}
                    </span>
                    {it.guardrail && <span className="kb-badge guard" title="故障复盘或已否决红黑榜，L1 永不裁剪">永不裁</span>}
                    {it.manual && <span className="kb-badge manual">手动</span>}
                    {it.stale && <span className="dot dot-w" title={ATTR_LABEL.stale} />}
                    <button
                      type="button"
                      className="kb-bill-link"
                      title={`${labelPath(it.path)}${it.summary ? `\n${it.summary}` : ""}`}
                      onClick={() => actions.go({ kind: "docs", projectId: projectId ?? undefined, path: it.path })}
                    >
                      {it.title}
                    </button>
                    <code className="kb-bill-path">{it.path}</code>
                    <span className="kb-bill-tok" title={`全文约 ${it.full_tokens.toLocaleString()} tok`}>
                      ~{it.estimated_tokens} tok
                    </span>
                    {editable && onChangePrefs && !isExcluded && (
                      <button
                        type="button"
                        className="kb-bill-rm"
                        title="从本任务知识注入中移除"
                        aria-label={`移除 ${it.title}`}
                        onClick={() => handleRemove(it.path)}
                      >
                        <Icon name="x" size={11} />
                      </button>
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            <div className="muted small">当前无自动注入条目，Agent 将在需要时通过 L2 检索工具按需拉取。</div>
          )}

          {expandedList.length > 0 && (
            <div className="kb-bill-sub">
              <div className="kb-bill-sub-h">L2 按需展开（{expandedList.length} 篇）</div>
              <div className="kb-bill-chips">
                {expandedList.map((e) => (
                  <button
                    key={e.path}
                    type="button"
                    className="kb-bill-chip"
                    title={labelPath(e.path)}
                    onClick={() => actions.go({ kind: "docs", projectId: projectId ?? undefined, path: e.path })}
                  >
                    <span>{e.title || e.path.split("/").pop()}</span>
                    {e.tokens ? <em>+{e.tokens} tok</em> : null}
                  </button>
                ))}
              </div>
            </div>
          )}

          {editable && onChangePrefs && excluded.length > 0 && (
            <div className="kb-bill-sub">
              <div className="kb-bill-sub-h">已手动排除（{excluded.length} 篇）</div>
              <div className="kb-bill-chips">
                {excluded.map((p) => (
                  <span key={p} className="kb-bill-chip excluded">
                    <code>{p}</code>
                    <button type="button" className="link small" onClick={() => handleRestore(p)}>恢复</button>
                  </span>
                ))}
              </div>
            </div>
          )}

          {editable && projectId && onChangePrefs && (
            <div className="kb-bill-add">
              {!adding ? (
                <button type="button" className="btn small ghost" onClick={() => setAdding(true)}>
                  <Icon name="plus" size={12} />手动添加知识库文档…
                </button>
              ) : (
                <div className="kb-bill-picker">
                  <div className="kb-bill-picker-bar">
                    <input
                      className="input small"
                      placeholder="搜索标题、路径或标签以手动加入…"
                      value={query}
                      autoFocus
                      onChange={(e) => setQuery(e.target.value)}
                    />
                    <button type="button" className="btn small ghost" onClick={() => { setAdding(false); setQuery(""); }}>收起</button>
                  </div>
                  <div className="kb-bill-picker-list">
                    {allKb === null ? (
                      <div className="muted small">加载项目知识库…</div>
                    ) : candidates.length === 0 ? (
                      <div className="muted small">没有可添加的匹配文档</div>
                    ) : (
                      candidates.map((c) => (
                        <button key={c.path} type="button" className="kb-bill-pick-row" onClick={() => handleAdd(c.path)}>
                          <Icon name="plus" size={11} />
                          <span className="kb-bill-pick-t">{c.title}</span>
                          <code>{c.path}</code>
                        </button>
                      ))
                    )}
                  </div>
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
