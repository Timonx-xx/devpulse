import { useEffect, useMemo, useState } from "react";
import { api, type KbEntry, type KnowledgeManifest, type KnowledgeManifestItem, type RuleResolutionEntry, type TaskProfile, type TurnUsage } from "../api";
import { resolveExpertFlags, useExpertFlags, type ExpertFlags } from "../expertMode";
import { actions } from "../store";
import { ATTR_LABEL } from "../kbLabels";
import { Icon } from "./Icon";
import { Select } from "./Select";

export interface L2ExpandedItem {
  path: string;
  title?: string;
  tokens?: number;
  source?: string;
}

const MODE_LABEL: Record<string, string> = {
  full: "全文",
  partial_pointer: "节选",
  pointer_degraded: "按需读取",
  index: "摘要",
};

const PROFILE_LABEL: Record<string, string> = {
  locate: "只读定位",
  small_edit: "小幅修改",
  standard_edit: "常规开发",
  knowledge_qa: "知识问答",
  requirement_split: "需求拆解",
};

const PROFILE_OPTIONS: { value: "auto" | TaskProfile; label: string }[] = [
  { value: "auto", label: "自动识别" },
  { value: "locate", label: "只读定位" },
  { value: "small_edit", label: "小幅修改" },
  { value: "standard_edit", label: "常规开发" },
  { value: "knowledge_qa", label: "知识问答" },
];

export function formatTokenBrief(n: number): string {
  const safe = Math.max(0, Math.round(n));
  if (safe >= 1000) {
    return `${(safe / 1000).toFixed(1).replace(/\.0$/, "")}k`;
  }
  return String(safe);
}

function labelPath(p: string) {
  return p.startsWith("docs/") || p.startsWith(".ai/") || p.includes("/.ai/") || p.includes("/docs/") ? p : `docs/${p}`;
}

export function KbContextBill({
  projectId,
  agentId,
  manifest,
  legacyEntries,
  l2Expanded = [],
  pinned = [],
  excluded = [],
  editable = false,
  compact = false,
  expertMode: expertModeProp,
  defaultOpen = false,
  onChangePrefs,
  taskProfileOverride = null,
  onChangeProfile,
  onFlipSlot,
  onDisableShadowed,
  onRevealConflictPaths,
  onIgnoreConflict,
  onUndoIgnoreConflict,
  onOpenProjectSlim,
  turnUsage = null,
  hintText,
}: {
  projectId?: string | null;
  agentId?: string | null;
  manifest?: KnowledgeManifest | null;
  legacyEntries?: { path: string; title: string; stale: boolean }[];
  l2Expanded?: L2ExpandedItem[];
  pinned?: string[];
  excluded?: string[];
  editable?: boolean;
  compact?: boolean;
  /** 显式覆盖专家模式（boolean 全开/全关，或传入部分子项）；未传时跟随全局独立开关。 */
  expertMode?: boolean | Partial<ExpertFlags>;
  defaultOpen?: boolean;
  onChangePrefs?: (nextPinned: string[], nextExcluded: string[]) => void;
  taskProfileOverride?: TaskProfile | null;
  onChangeProfile?: (nextProfile: TaskProfile | null) => void;
  onFlipSlot?: (slot: string, nextSide: "native" | "devpulse") => void;
  onDisableShadowed?: (entry: RuleResolutionEntry) => void | Promise<void>;
  onRevealConflictPaths?: (paths: string[]) => void | Promise<void>;
  onIgnoreConflict?: (entry: RuleResolutionEntry) => void | Promise<void>;
  onUndoIgnoreConflict?: (conflictKey: string) => void | Promise<void>;
  onOpenProjectSlim?: (tab?: "rules" | "skills" | "mcp" | "conflicts") => void;
  turnUsage?: TurnUsage | null;
  hintText?: string;
}) {
  const globalFlags = useExpertFlags();
  const flags = resolveExpertFlags(expertModeProp, globalFlags);
  const showTokenBill = flags.tokenBill;
  const showInjectionDetails = flags.injectionDetails;
  const showRuleConflicts = flags.ruleConflicts;
  const canToggleGlobal = expertModeProp === undefined;
  const [open, setOpen] = useState(defaultOpen);
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [adding, setAdding] = useState(false);
  const [query, setQuery] = useState("");
  const [allKb, setAllKb] = useState<KbEntry[] | null>(null);

  useEffect(() => {
    setAllKb(null);
    setAdding(false);
    setQuery("");
  }, [projectId]);

  useEffect(() => {
    if (!adding || !projectId || allKb !== null) return;
    let alive = true;
    api.kbList(projectId).then((list) => { if (alive) setAllKb(list); }).catch(() => { if (alive) setAllKb([]); });
    return () => { alive = false; };
  }, [adding, projectId, allKb]);

  // 合并 manifest 中的按需查阅路径与实时事件记录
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

  const toggleOpen = () => {
    setOpen((prev) => {
      if (prev) {
        setAdvancedOpen(false);
        setAdding(false);
        setQuery("");
      }
      return !prev;
    });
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
            {e.stale && <i className="dot dot-w" title={ATTR_LABEL.stale} />}
            {e.title}
          </button>
        ))}
      </div>
    );
  }

  const hasProfileInfo = !!manifest.task_profile;
  const isStaticIndex = manifest.index_mode === "static_index";
  const collapsedBuckets = manifest.collapsed_buckets ?? [];
  const collapsedCount = manifest.collapsed_count ?? 0;
  if (
    manifest.injected_count === 0 &&
    collapsedCount === 0 &&
    expandedList.length === 0 &&
    excluded.length === 0 &&
    !editable &&
    !hasProfileInfo
  ) {
    return null;
  }

  const profileText = manifest.task_profile ? (PROFILE_LABEL[manifest.task_profile] ?? manifest.task_profile) : "";
  const isOverridden = !!(manifest.profile_overridden || taskProfileOverride);
  const sysTok = manifest.system_prompt_tokens ?? 0;
  const toolTok = manifest.mcp_schema_tokens ?? 0;
  const totalEstimatedTok = manifest.injected_tokens + sysTok + toolTok;
  const dedupSaved = manifest.native_dedup_saved_tokens ?? 0;
  const dedupPaths = manifest.native_dedup_paths ?? [];
  const resolutions: RuleResolutionEntry[] = manifest.resolutions ?? [];
  const conflictResolutions = resolutions.filter((r) => r.kind !== "dedup_skipped");
  const ignoredConflicts = manifest.ignored_conflicts ?? [];
  const nativeTax = manifest.native_tax;
  const nativeTotalTok = manifest.native_prefix_estimated_tokens ?? nativeTax?.total_tokens ?? 0;
  const showNativeTax = Boolean(nativeTax && (nativeTotalTok > 0 || nativeTax.has_unknown_mcp));
  const nonCachedActual = turnUsage ? Math.max(0, turnUsage.input - turnUsage.cached) : null;
  const canManualAdd = !!(editable && projectId && onChangePrefs);
  const hasAnyMetaRow = showTokenBill || showInjectionDetails;
  const hasFooterActions = canManualAdd || (showInjectionDetails && !!onChangeProfile) || canToggleGlobal;

  const summaryText = isStaticIndex
    ? showTokenBill
      ? manifest.injected_count > 0 || collapsedCount > 0
        ? `知识目录 ${manifest.injected_count} 篇${collapsedCount > 0 ? `（另有 ${collapsedCount} 篇已折叠）` : ""} · 约 ${formatTokenBrief(manifest.injected_tokens)} token`
        : "按需查阅项目资料"
      : manifest.injected_count > 0 || collapsedCount > 0
        ? `知识目录 ${manifest.injected_count} 篇${collapsedCount > 0 ? `（已折叠 ${collapsedCount} 篇）` : ""}`
        : "按需查阅项目资料"
    : showTokenBill
      ? manifest.injected_count > 0
        ? `已添加项目资料 · 约 ${formatTokenBrief(manifest.injected_tokens)} token`
        : "需要时再查阅项目资料"
      : manifest.injected_count > 0
        ? `已参考 ${manifest.injected_count} 篇项目资料`
        : "按需查阅项目资料";

  return (
    <div className={"kb-bill" + (compact ? " compact" : "") + (open ? " open" : "")}>
      <div className="kb-bill-head-row">
        <button
          type="button"
          className="kb-bill-head"
          aria-expanded={open}
          onClick={toggleOpen}
        >
          <Icon name="book" size={13} className="kb-bill-ico" />
          <span className="kb-bill-summary">{summaryText}</span>
          {showRuleConflicts && conflictResolutions.length > 0 && (
            <span
              className="kb-badge warn"
              title="展开查看生效与让位的规则明细"
            >
              {`${conflictResolutions.length} 项规则冲突已裁决`}
            </span>
          )}
          {expandedList.length > 0 && (
            <span className="kb-bill-tail accent">
              {isStaticIndex
                ? `· 本轮查阅 ${expandedList.length} 篇`
                : showInjectionDetails
                  ? `· 按需查阅 ${expandedList.length} 篇`
                  : `· 已查阅 ${expandedList.length} 篇`}
            </span>
          )}
          {showTokenBill && nonCachedActual !== null && (
            <span
              className="kb-bill-tail accent"
              title={`本回合累计输入 ${turnUsage!.input.toLocaleString()} token（缓存命中 ${turnUsage!.cached.toLocaleString()}）`}
            >
              · 实耗约 {formatTokenBrief(nonCachedActual)} token
            </span>
          )}
          {showInjectionDetails && isOverridden && profileText && (
            <span className="kb-badge mute" title="已手动选择任务类型">
              手动·{profileText}
            </span>
          )}
          {excluded.length > 0 && <span className="kb-badge mute">已排除 {excluded.length}</span>}
          <span className="spacer" />
          <span className="kb-bill-toggle">
            <span>{open ? "收起" : (hasAnyMetaRow ? "详情" : "调整")}</span>
            <Icon name="chevron" size={11} className={"kb-bill-chev" + (open ? " rot" : "")} />
          </span>
        </button>
      </div>

      {open && (
        <div className="kb-bill-body">
          {hasAnyMetaRow ? (
            <div className="kb-bill-meta" data-testid="kb-expert-bill">
              {showTokenBill && (hasProfileInfo || sysTok > 0 || toolTok > 0) && (
                <span className="kb-bill-total" title={`首轮上下文预估合计 ${totalEstimatedTok.toLocaleString()} token`}>
                  首轮上下文合计约 <b>{formatTokenBrief(totalEstimatedTok)}</b> token
                </span>
              )}
              {showTokenBill ? (
                <span>
                  项目知识 {manifest.injected_count} 篇（约 {manifest.injected_tokens.toLocaleString()}
                  {manifest.total_budget > 0 ? ` / 上限 ${manifest.total_budget.toLocaleString()}` : ""} token）
                </span>
              ) : (
                <span>项目知识 {manifest.injected_count} 篇</span>
              )}
              {showInjectionDetails && (sysTok > 0 || hasProfileInfo) && (
                <span>{showTokenBill ? `系统指令约 ${sysTok.toLocaleString()} token` : "已附带系统指令"}</span>
              )}
              {showInjectionDetails && (toolTok > 0 || hasProfileInfo) && (
                <span>
                  {toolTok > 0
                    ? (showTokenBill ? `外置工具说明约 ${toolTok.toLocaleString()} token` : "已挂载外部工具")
                    : "未使用外部工具"}
                </span>
              )}
              {showTokenBill && nonCachedActual !== null && (
                <span className="accent">
                  本轮实测非缓存输入 {nonCachedActual.toLocaleString()} token（累计 {turnUsage!.input.toLocaleString()}，缓存命中 {turnUsage!.cached.toLocaleString()}）
                </span>
              )}
              {showInjectionDetails && dedupSaved > 0 && (
                <span className="ok">
                  Agent 已读取 {dedupPaths.join("、")}
                  {showTokenBill ? `，避免重复发送约 ${dedupSaved.toLocaleString()} token` : "（已自动跳过重复发送）"}
                </span>
              )}
              {showInjectionDetails && hasProfileInfo && (
                <span>
                  任务类型：{profileText}
                  {isOverridden ? "（手动指定）" : "（自动识别）"}
                </span>
              )}
              {showInjectionDetails && manifest.guardrail_count > 0 && <span>含避坑提醒 {manifest.guardrail_count} 篇</span>}
              {showInjectionDetails && manifest.l0_degraded_count > 0 && (
                <span className="warn">超长改为按需读取 {manifest.l0_degraded_count} 篇</span>
              )}
              {(manifest.plugin_injected_tokens ?? 0) > 0 && (
                <span>
                  {showTokenBill
                    ? `插件知识与钩子约 ${(manifest.plugin_injected_tokens ?? 0).toLocaleString()} / 1,200 token`
                    : "已附带插件知识或钩子上下文"}
                  {(manifest.plugin_degraded_count ?? 0) > 0 ? `（${manifest.plugin_degraded_count} 项超预算改为摘要）` : ""}
                </span>
              )}
              {showTokenBill && showNativeTax && nativeTax && (
                <span className="kb-bill-native-tax">
                  本机自带（估算）：约 <b>{formatTokenBrief(nativeTotalTok)}</b> token
                  （规则 ~{formatTokenBrief(nativeTax.rules_tokens)} · Skills 目录 ~{formatTokenBrief(nativeTax.skills_dir_tokens)} · 外部工具 {nativeTax.has_unknown_mcp ? `约 ${formatTokenBrief(nativeTax.mcp_schema_tokens)}（部分未知）` : `~${formatTokenBrief(nativeTax.mcp_schema_tokens)}`}）
                </span>
              )}
              {hintText && <span className="muted">{hintText}</span>}
            </div>
          ) : (
            <div className="kb-bill-plain-note" data-testid="kb-plain-note">
              <span>
                {isStaticIndex
                  ? "仅向 Agent 提供项目静态标题目录，无关任务可 0 读取，需要时自主按需选读。"
                  : items.length > 0
                    ? "AI 会自动参考以下项目文档，无需手动复制粘贴。"
                    : "AI 会先查看代码，需要时再自动查阅项目文档。"}
              </span>
              {hintText && <span className="muted">{hintText}</span>}
            </div>
          )}

          {showTokenBill && nativeTax?.recommend_slim && (
            <div className="kb-bill-slim-tip">
              <span>
                本机全局已加载 {nativeTax.skills_count} 个 Skills 与 {nativeTax.mcp_count} 个外部服务（固定前缀约 {formatTokenBrief(nativeTax.skills_dir_tokens + nativeTax.mcp_schema_tokens)} token），可按项目精简。
              </span>
              <button
                type="button"
                className="link small"
                onClick={() => {
                  if (onOpenProjectSlim) onOpenProjectSlim("skills");
                  else
                    actions.go({
                      kind: "settings",
                      pane: "engine",
                      agentId: agentId ?? undefined,
                      projectId: projectId ?? undefined,
                      agentTab: "skills",
                      at: Date.now(),
                    });
                }}
              >
                前往设置 →
              </button>
            </div>
          )}

          {!showRuleConflicts && conflictResolutions.length > 0 && (
            <div className="kb-bill-conflict-brief" data-testid="kb-conflict-brief">
              <span>已自动处理 {conflictResolutions.length} 处本机与项目重复设置。</span>
              {canToggleGlobal && (
                <button
                  type="button"
                  className="kb-bill-link-act kb-bill-show-conflicts"
                  onClick={() => actions.go({ kind: "settings", pane: "general" })}
                >
                  前往专家设置查看
                </button>
              )}
            </div>
          )}

          {showRuleConflicts && resolutions.length > 0 && (
            <div className="kb-bill-sub kb-bill-resolutions">
              <div className="kb-bill-sub-h">规则与工具裁决明细（{resolutions.length} 项）</div>
              <div className="kb-res-list">
                {resolutions.map((r, idx) => {
                  const badgeKind =
                    r.kind === "dedup_skipped"
                      ? { cls: "ok", text: "已去重" }
                      : r.kind === "readonly_suspended"
                        ? { cls: "l0", text: "阶段挂起" }
                        : { cls: "warn", text: "优先级覆盖" };
                  const nextFlipSide: "native" | "devpulse" =
                    r.winner_layer === "devpulse_team" ? "native" : "devpulse";
                  const flipLabel =
                    r.winner_layer === "devpulse_team" ? "本次改用本机规则" : "本次改用工作台规范";
                  const comparePaths = [
                    ...new Set(
                      [r.winner_raw_path, r.overridden_raw_path]
                        .map((p) => p?.trim() ?? "")
                        .filter(Boolean),
                    ),
                  ];
                  const isConflict = r.kind === "conflict_overridden";
                  const canDisableShadowed = Boolean(
                    editable && isConflict && r.disable_target_kind && r.disable_target_value && onDisableShadowed,
                  );
                  const canReveal = Boolean(editable && isConflict && comparePaths.length > 0 && onRevealConflictPaths);
                  const canIgnore = Boolean(editable && isConflict && onIgnoreConflict && (r.conflict_key || r.slot));
                  const canSlim = Boolean(editable && isConflict && (onOpenProjectSlim || projectId));
                  const slimTab: "rules" | "skills" | "mcp" | "conflicts" = r.slot.startsWith("skill")
                    ? "skills"
                    : r.slot.startsWith("mcp")
                      ? "mcp"
                      : "conflicts";
                  const hasAnyAction =
                    canDisableShadowed ||
                    Boolean(editable && r.overridable && onFlipSlot) ||
                    canReveal ||
                    canIgnore ||
                    canSlim;
                  return (
                    <div key={`${r.slot}-${r.conflict_key ?? idx}`} className="kb-res-row">
                      <div className="kb-res-main">
                        <span className={"kb-badge " + badgeKind.cls}>{badgeKind.text}</span>
                        <span className="kb-res-text">
                          <b>{r.winner_label}</b>
                          <span className="muted"> ← 已覆盖：{r.overridden_label}</span>
                          {showTokenBill && r.saved_tokens > 0 && (
                            <span className="ok">（省约 {formatTokenBrief(r.saved_tokens)} token）</span>
                          )}
                        </span>
                      </div>
                      {hasAnyAction && (
                        <div className="kb-res-acts">
                          {canDisableShadowed && (
                            <button
                              type="button"
                              className="kb-bill-link-act kb-res-disable"
                              onClick={() => void onDisableShadowed!(r)}
                            >
                              保留生效版并停用被遮蔽版
                            </button>
                          )}
                          {editable && r.overridable && onFlipSlot && (
                            <button
                              type="button"
                              className="kb-bill-link-act kb-res-flip"
                              onClick={() => onFlipSlot(r.slot, nextFlipSide)}
                            >
                              {r.flipped ? "已改用 · 切回" : flipLabel}
                            </button>
                          )}
                          {canReveal && (
                            <button
                              type="button"
                              className="kb-bill-link-act kb-res-reveal"
                              onClick={() => void onRevealConflictPaths!(comparePaths)}
                            >
                              {comparePaths.length >= 2 ? "打开两处文件位置对比" : "打开文件位置"}
                            </button>
                          )}
                          {canIgnore && (
                            <button
                              type="button"
                              className="kb-bill-link-act kb-res-ignore"
                              onClick={() => void onIgnoreConflict!(r)}
                            >
                              忽略此冲突
                            </button>
                          )}
                          {canSlim && (
                            <button
                              type="button"
                              className="kb-bill-link-act kb-res-slim"
                              onClick={() => {
                                if (onOpenProjectSlim) onOpenProjectSlim(slimTab);
                                else
                                  actions.go({
                                    kind: "settings",
                                    pane: "engine",
                                    agentId: agentId ?? undefined,
                                    projectId: projectId ?? undefined,
                                    agentTab: slimTab,
                                    at: Date.now(),
                                  });
                              }}
                            >
                              按项目精简
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            </div>
          )}

          {showRuleConflicts && editable && ignoredConflicts.length > 0 && onUndoIgnoreConflict && (
            <div className="kb-bill-sub kb-bill-ignored">
              <div className="kb-bill-sub-h">已忽略的冲突（{ignoredConflicts.length} 项）</div>
              <div className="kb-ignored-list">
                {ignoredConflicts.map((ig) => (
                  <div key={ig.key} className="kb-ignored-row">
                    <span className="muted small">{ig.label || ig.key}</span>
                    <button
                      type="button"
                      className="kb-bill-link-act kb-res-undo-ignore"
                      onClick={() => void onUndoIgnoreConflict(ig.key)}
                    >
                      撤销忽略
                    </button>
                  </div>
                ))}
              </div>
            </div>
          )}

          {items.length > 0 ? (
            <div className="kb-bill-list">
              {items.map((it) => {
                const isExcluded = excludedSet.has(it.path);
                const canPinFromIndex = Boolean(isStaticIndex && editable && onChangePrefs && it.layer === "L1" && !it.manual && !isExcluded);
                return (
                  <div key={it.path} className={"kb-bill-row" + (isExcluded ? " is-excluded" : "")}>
                    {showInjectionDetails && (
                      <>
                        <span className={"kb-badge " + (it.layer === "L0" ? "l0" : "l1")}>
                          {it.layer === "L0" ? (isStaticIndex ? "必读" : "核心") : isStaticIndex ? "目录" : "参考"}
                        </span>
                        <span className={"kb-badge " + (it.mode === "pointer_degraded" ? "warn" : "mute")}>
                          {MODE_LABEL[it.mode] ?? it.mode}
                        </span>
                      </>
                    )}
                    {it.guardrail && <span className="kb-badge guard" title="故障复盘或历史踩坑提醒">避坑</span>}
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
                    {showTokenBill && (
                      <span className="kb-bill-tok" title={`全文约 ${it.full_tokens.toLocaleString()} token`}>
                        ~{formatTokenBrief(it.estimated_tokens)} token
                      </span>
                    )}
                    {canPinFromIndex && (
                      <button
                        type="button"
                        className="kb-bill-link-act"
                        title="固定为本任务必读正文"
                        aria-label={`置顶 ${it.title}`}
                        onClick={() => handleAdd(it.path)}
                      >
                        必读
                      </button>
                    )}
                    {editable && onChangePrefs && !isExcluded && (
                      <button
                        type="button"
                        className="kb-bill-rm"
                        title="从本任务参考资料中移除（不会自动加回）"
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
          ) : hasAnyMetaRow && collapsedBuckets.length === 0 ? (
            <div className="muted small">Agent 会先查看代码，需要时再查阅文档。</div>
          ) : null}

          {collapsedBuckets.length > 0 && (
            <div className="kb-bill-sub" data-testid="kb-collapsed-buckets">
              <div className="kb-bill-sub-h">
                折叠目录（共 {collapsedCount} 篇，Agent 需要时按目录钻取或检索）
              </div>
              <div className="kb-bill-chips">
                {collapsedBuckets.map((b, idx) => (
                  <span key={`${b.kind}-${b.prefix}-${idx}`} className="kb-bill-chip" title={b.prefix || b.label}>
                    <span>{b.label}</span>
                  </span>
                ))}
              </div>
            </div>
          )}

          {expandedList.length > 0 && (
            <div className="kb-bill-sub">
              <div className="kb-bill-sub-h">
                {showInjectionDetails ? `按需查阅（${expandedList.length} 篇）` : `已查阅文档（${expandedList.length} 篇）`}
              </div>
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
                    {showTokenBill && (e.source === "local_read" ? <em>直读</em> : e.tokens ? <em>+{formatTokenBrief(e.tokens)} token</em> : null)}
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

          {canManualAdd && adding && (
            <div className="kb-bill-picker">
              <div className="kb-bill-picker-bar">
                <input
                  className="input small"
                  placeholder="搜索标题、路径或标签…"
                  value={query}
                  autoFocus
                  onChange={(e) => setQuery(e.target.value)}
                />
                <button type="button" className="kb-bill-link-act" onClick={() => { setAdding(false); setQuery(""); }}>收起</button>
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

          {hasFooterActions && (
            <div className="kb-bill-foot">
              {canManualAdd ? (
                <button
                  type="button"
                  className="kb-bill-link-act"
                  onClick={() => setAdding((v) => !v)}
                >
                  <Icon name="plus" size={11} />
                  {adding ? "收起文档选择" : "手动添加项目文档"}
                </button>
              ) : (
                <span />
              )}
              <div className="kb-bill-foot-end">
                {canToggleGlobal && (
                  <button
                    type="button"
                    className="kb-bill-link-act"
                    onClick={() => actions.go({ kind: "settings", pane: "general" })}
                  >
                    专家设置
                  </button>
                )}
                {showInjectionDetails && onChangeProfile && (
                  <button
                    type="button"
                    className={"kb-bill-link-act kb-bill-adv-btn" + (advancedOpen ? " on" : "")}
                    aria-expanded={advancedOpen}
                    onClick={() => setAdvancedOpen((v) => !v)}
                  >
                    <span>高级</span>
                    {taskProfileOverride && <i className="kb-bill-adv-dot" aria-hidden="true" />}
                    <Icon name="chevron" size={10} className={"kb-bill-chev" + (advancedOpen ? " rot" : "")} />
                  </button>
                )}
              </div>
            </div>
          )}

          {showInjectionDetails && onChangeProfile && advancedOpen && (
            <div className="kb-bill-adv">
              <div className="kb-bill-adv-field">
                <span className="kb-bill-adv-label">任务类型</span>
                <Select
                  label="选择任务类型"
                  value={taskProfileOverride ?? "auto"}
                  onChange={(v) => onChangeProfile(v === "auto" ? null : (v as TaskProfile))}
                  options={PROFILE_OPTIONS.map((opt) => ({
                    value: opt.value,
                    label: opt.value === "auto" && profileText ? `自动识别（当前：${profileText}）` : opt.label,
                  }))}
                />
              </div>
              {taskProfileOverride ? (
                <button type="button" className="kb-bill-link-act" onClick={() => onChangeProfile(null)}>
                  恢复自动
                </button>
              ) : (
                <span className="kb-bill-adv-hint">按任务类型选择参考资料</span>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
