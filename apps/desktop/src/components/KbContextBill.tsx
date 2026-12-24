import { useEffect, useMemo, useState } from "react";
import { api, type KbEntry, type KnowledgeManifest, type KnowledgeManifestItem, type TaskProfile, type TurnUsage } from "../api";
import { actions } from "../store";
import { ATTR_LABEL } from "../kbLabels";
import { Icon } from "./Icon";

export interface L2ExpandedItem {
  path: string;
  title?: string;
  tokens?: number;
  source?: string;
}

const MODE_LABEL: Record<string, string> = {
  full: "全文",
  partial_pointer: "节选+指针",
  pointer_degraded: "超限降级指针",
  index: "索引",
};

const TIER_LABEL: Record<string, string> = {
  native_explorer: "Tier-A",
  guided_explorer: "Tier-B",
  repo_free: "免仓库",
};

const PROFILE_LABEL: Record<string, string> = {
  locate: "只读定位",
  small_edit: "明确小改",
  standard_edit: "常规改码",
  knowledge_qa: "知识问答",
  requirement_split: "需求拆解",
};

const PROFILE_OPTIONS: { value: "auto" | TaskProfile; label: string }[] = [
  { value: "auto", label: "自动识别" },
  { value: "locate", label: "只读定位" },
  { value: "small_edit", label: "明确小改" },
  { value: "standard_edit", label: "常规改码" },
  { value: "knowledge_qa", label: "知识问答" },
];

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
  taskProfileOverride = null,
  onChangeProfile,
  turnUsage = null,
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
  taskProfileOverride?: TaskProfile | null;
  onChangeProfile?: (nextProfile: TaskProfile | null) => void;
  turnUsage?: TurnUsage | null;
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
        source: e.source || prev?.source,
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

  const hasProfileInfo = !!manifest.task_profile;
  if (manifest.injected_count === 0 && expandedList.length === 0 && excluded.length === 0 && !editable && !hasProfileInfo) {
    return null;
  }

  const tierText = manifest.agent_tier ? (TIER_LABEL[manifest.agent_tier] ?? manifest.agent_tier) : "";
  const profileText = manifest.task_profile ? (PROFILE_LABEL[manifest.task_profile] ?? manifest.task_profile) : "";
  const isOverridden = !!(manifest.profile_overridden || taskProfileOverride);
  const sysTok = manifest.system_prompt_tokens ?? 0;
  const mcpTok = manifest.mcp_schema_tokens ?? 0;
  const overheadTok = sysTok + mcpTok;
  const mcpList = manifest.mcp_mounted ?? [];
  const dedupSaved = manifest.native_dedup_saved_tokens ?? 0;
  const dedupPaths = manifest.native_dedup_paths ?? [];
  const nonCachedActual = turnUsage ? Math.max(0, turnUsage.input - turnUsage.cached) : null;

  return (
    <div className={"kb-bill" + (compact ? " compact" : "") + (open ? " open" : "")}>
      <div className="kb-bill-head-row">
        <button
          type="button"
          className="kb-bill-head"
          aria-expanded={open}
          onClick={() => setOpen((v) => !v)}
        >
          <Icon name="book" size={13} />
          <span className="kb-bill-title">上下文账单</span>
          {hasProfileInfo && !onChangeProfile && (
            <span
              className="kb-badge tier"
              title={`Agent 分级：${tierText || "默认"} · 档位：${isOverridden ? "手动" : "自动识别"} ${profileText}`}
            >
              {tierText ? `${tierText} · ` : ""}{profileText}
            </span>
          )}
          <span className="kb-bill-stat" title={`L0 ${manifest.l0_tokens}/${manifest.l0_budget} tok · L1 ${manifest.l1_tokens}/${manifest.l1_budget} tok · 首轮知识上限 ${manifest.total_budget} tok`}>
            知识 L0+L1 约 <b>{manifest.injected_tokens.toLocaleString()}</b> tok
            <span className="muted">（{manifest.injected_count} 篇）</span>
          </span>
          {(sysTok > 0 || mcpTok > 0 || hasProfileInfo) && (
            <>
              <span className="kb-bill-sep">·</span>
              <span
                className="kb-bill-stat"
                title={`系统/阶段指令约 ${sysTok.toLocaleString()} tok · MCP（${mcpList.length ? mcpList.join("、") : "未挂载"}）约 ${mcpTok.toLocaleString()} tok`}
              >
                指令/MCP 约 <b>{overheadTok.toLocaleString()}</b> tok
              </span>
            </>
          )}
          {dedupSaved > 0 && (
            <span className="kb-badge dedup" title={`已由 Agent 原生加载，跳过重复注入：${dedupPaths.join("、")}`}>
              原生去重省 {dedupSaved.toLocaleString()} tok
            </span>
          )}
          {nonCachedActual !== null && (
            <>
              <span className="kb-bill-sep">·</span>
              <span
                className="kb-bill-stat accent"
                title={`本回合实测累计输入 ${turnUsage!.input.toLocaleString()}（缓存命中 ${turnUsage!.cached.toLocaleString()}），非缓存输入 ${nonCachedActual.toLocaleString()} tok`}
              >
                实测非缓存 <b>{nonCachedActual.toLocaleString()}</b> tok
              </span>
            </>
          )}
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
                省 <b>{manifest.saved_percent}%</b>
              </span>
            </>
          )}
          {excluded.length > 0 && <span className="kb-badge mute">已排除 {excluded.length}</span>}
          <span className="spacer" />
          <Icon name="chevron" size={12} className={"kb-bill-chev" + (open ? " rot" : "")} />
        </button>
        {onChangeProfile && (
          <label
            className="kb-bill-profile"
            title={`当前命中 ${tierText || "Agent"} × ${profileText || "自动"}；可一键改档并实时刷新上下文账单`}
            onClick={(e) => e.stopPropagation()}
          >
            <span className="kb-bill-profile-prefix">
              {taskProfileOverride ? "手动" : "自动"}
              {tierText ? `·${tierText}` : ""}
            </span>
            <select
              aria-label="切换上下文注入档位"
              value={taskProfileOverride ?? "auto"}
              onChange={(e) => {
                const v = e.target.value;
                onChangeProfile(v === "auto" ? null : (v as TaskProfile));
              }}
            >
              {PROFILE_OPTIONS.map((opt) => (
                <option key={opt.value} value={opt.value}>
                  {opt.value === "auto" && profileText ? `自动：${profileText}` : opt.label}
                </option>
              ))}
            </select>
          </label>
        )}
      </div>

      {open && (
        <div className="kb-bill-body">
          <div className="kb-bill-meta">
            {hasProfileInfo && (
              <span>
                档位：{tierText || "默认"} × {profileText}
                {isOverridden ? "（手动）" : "（自动识别）"}
              </span>
            )}
            <span>L0 核心 {manifest.l0_tokens.toLocaleString()}/{manifest.l0_budget.toLocaleString()} tok</span>
            <span>L1 索引 {manifest.l1_tokens.toLocaleString()}/{manifest.l1_budget.toLocaleString()} tok</span>
            {(sysTok > 0 || hasProfileInfo) && <span>指令 ~{sysTok.toLocaleString()} tok</span>}
            {hasProfileInfo && (
              <span>
                MCP：{mcpList.length ? `${mcpList.join("、")}（~${mcpTok} tok）` : "本地纯仓未挂载（0 tok）"}
              </span>
            )}
            {dedupSaved > 0 && (
              <span className="ok">
                原生加载去重：{dedupPaths.join("、")}（省 ~{dedupSaved.toLocaleString()} tok）
              </span>
            )}
            {manifest.guardrail_count > 0 && <span>红黑榜/复盘命中 {manifest.guardrail_count} 篇</span>}
            {manifest.l0_degraded_count > 0 && <span className="warn">L0 降级指针 {manifest.l0_degraded_count} 篇</span>}
            {manifest.skipped_low_relevance > 0 && <span>跳过低相关 {manifest.skipped_low_relevance} 篇</span>}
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
                    {it.guardrail && <span className="kb-badge guard" title="故障复盘或已否决红黑榜（按相关性命中并纳入 L1 预算上限）">避坑</span>}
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
            <div className="muted small">当前档位首轮知识零注入（0 tok），Agent 将直接检索源码或在需要时按需读取文档。</div>
          )}

          {expandedList.length > 0 && (
            <div className="kb-bill-sub">
              <div className="kb-bill-sub-h">L2 按需展开 / 本地直读（{expandedList.length} 篇）</div>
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
                    {e.source === "local_read" ? <em>直读</em> : e.tokens ? <em>+{e.tokens} tok</em> : null}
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
