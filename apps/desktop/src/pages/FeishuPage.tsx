import { useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  timeAgo,
  type FeishuBinding,
  type FeishuConfigView,
  type FeishuDocKind,
  type FeishuDocType,
  type FeishuItem,
  type FeishuItemStatus,
  type FeishuItemType,
} from "../api";
import { actions, activeTeamOf, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { Dialog } from "../components/Dialog";
import { AgentSetupRequiredModal, checkLocalAgentReadiness } from "../components/AgentReadyGuard";
import { Icon } from "../components/Icon";
import { FeishuDocProbeField, type ProbeState } from "../components/FeishuDocProbeField";
import { FeishuGapCard } from "../components/FeishuGapCard";
import { setFeishuFlow } from "../feishuFlow";
import { FeishuLogo } from "../components/SourceBadge";
import { confirmDialog } from "../components/Modals";
import { RequirementSplitPanel } from "../components/RequirementSplitPanel";
import { Select } from "../components/Select";
import { paneVar, Splitter, usePaneWidth } from "../components/Splitter";
import { Overflow, Toolbar, ViewTabs } from "../components/Toolbar";
import { projectOptions, validProjectId } from "../projects";

const KIND_LABEL: Record<FeishuDocKind, string> = { buglist: "Buglist", requirement: "需求", doc: "文档" };
const DOC_TYPE_LABEL: Record<FeishuDocType, string> = { bitable: "多维表", docx: "云文档", sheet: "表格", wiki: "知识库" };
const ITEM_TYPE_LABEL: Record<FeishuItemType, string> = { bug: "Bug", requirement: "需求", mention: "@提及", comment: "评论" };

const COMMENTS_KEY = "__comments__";
const BODY_KEY = "__body__";

/** 列表分组：飞书源头已完成 / 已解决 / 已删除的单独归为「已完结」，不算待处理。 */
type ItemView = FeishuItemStatus | "closed";
const itemView = (it: FeishuItem): ItemView => (it.status === "open" && it.source_closed ? "closed" : it.status);

function itemTableKey(it: FeishuItem): string {
  if (it.table_id) return it.table_id;
  if (it.source_kind === "comment" || it.source_kind === "mention" && it.table_name === "文档评论") return COMMENTS_KEY;
  return BODY_KEY;
}

function itemTableLabel(it: FeishuItem): string {
  if (it.table_name && it.table_name.trim()) return it.table_name;
  if (it.source_kind === "comment" || it.source_kind === "mention") return "文档评论";
  return "文档正文";
}

const NAV = { min: 220, max: 560, def: 296 };
/** 与 styles.css 中 --kb-nav 的百分比上限一致。 */
const navLimit = (el: HTMLElement) => el.clientWidth * 0.4;

export function FeishuPage({ initialProject, mentions, itemId }: { initialProject?: string; mentions?: boolean; itemId?: string }) {
  const activeTeam = useStore(activeTeamOf);
  const projects = useStore(scopedProjectsOf);
  const [pid, setPid] = useState(initialProject ?? localStorage.getItem("dp.feishuProject") ?? "");
  const [pageMode, setPageMode] = useState<"docs" | "requirements">("docs");
  const [reqSeedDoc, setReqSeedDoc] = useState<{ url: string; title: string } | null>(null);
  const [navW, setNavW] = usePaneWidth("dp.feishuNavWidth", NAV);
  const [cfg, setCfg] = useState<FeishuConfigView | null>(null);
  const [bindings, setBindings] = useState<FeishuBinding[]>([]);
  const [items, setItems] = useState<FeishuItem[]>([]);
  const [selBinding, setSelBinding] = useState<string>("");
  const [selTable, setSelTable] = useState<string>("");
  const [typeFilter, setTypeFilter] = useState<"all" | "mention" | "bug" | "requirement" | "comment">(mentions ? "mention" : "all");
  const [statusFilter, setStatusFilter] = useState<ItemView>("open");
  const [query, setQuery] = useState("");
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [syncingAll, setSyncingAll] = useState(false);
  const [modal, setModal] = useState<"add" | FeishuBinding | null>(null);
  const [agentNeedPrompt, setAgentNeedPrompt] = useState<{
    title: string;
    reason: string;
    installedUnready: string[];
    onContinuePreview?: () => void;
  } | null>(null);

  useEffect(() => {
    setPid((cur) => validProjectId(projects, cur));
  }, [projects, pid]);

  const spotted = useRef(false);
  const spotlight = (el: HTMLElement | null) => {
    if (!el || spotted.current) return;
    spotted.current = true;
    el.scrollIntoView?.({ block: "center" });
  };
  // 指定了单条时切到它所在的分组
  useEffect(() => {
    const it = itemId && !spotted.current ? items.find((i) => i.id === itemId) : undefined;
    if (it) { setStatusFilter(itemView(it)); if (!it.mentioned_me) setTypeFilter("all"); }
  }, [items, itemId]);

  const load = async (targetPid = pid) => {
    try {
      setCfg(await api.feishuConfig());
    } catch {
      /* 忽略 */
    }
    if (!targetPid) {
      setBindings([]);
      setItems([]);
      return;
    }
    try {
      const [bs, its] = await Promise.all([api.feishuListBindings(targetPid), api.feishuListItems(targetPid)]);
      setBindings(bs);
      setItems(its);
      setSelBinding((cur) => (cur && !bs.some((b) => b.id === cur) ? "" : cur));
      actions.refreshFeishuMentions();
    } catch (e) {
      toastError(e, "加载飞书文档失败");
    }
  };

  useEffect(() => {
    if (pid) localStorage.setItem("dp.feishuProject", pid);
    setSelBinding("");
    setSelTable("");
    load(pid);
  }, [pid, projects.length]);

  useEffect(() => {
    const un = listen("dp-feishu-updated", () => { load(pid); });
    return () => { un.then((f) => f()); };
  }, [pid]);

  const bindingMap = useMemo(() => new Map((Array.isArray(bindings) ? bindings : []).map((b) => [b.id, b])), [bindings]);
  const activeBinding = selBinding ? bindingMap.get(selBinding) ?? null : null;

  // 当前文档作用域下的条目（尚未按子表/类型过滤，用来算各子表与筛选计数）
  const scopeItems = useMemo(() => {
    return (Array.isArray(items) ? items : []).filter((it) => {
      if (selBinding && it.binding_id !== selBinding) return false;
      if (itemView(it) !== statusFilter) return false;
      return true;
    });
  }, [items, selBinding, statusFilter]);

  // 当前选中的多维表/文档下的全部子表标签（支持切换与聚合）
  const activeSubTabs = useMemo(() => {
    if (!activeBinding) return [];
    const tabs: { key: string; label: string; total: number; mentions: number }[] = [];
    const seen = new Set<string>();
    for (const t of activeBinding.tables ?? []) {
      const list = scopeItems.filter((i) => i.table_id === t.table_id);
      tabs.push({
        key: t.table_id,
        label: t.name,
        total: list.length,
        mentions: list.filter((i) => i.mentioned_me).length,
      });
      seen.add(t.table_id);
    }
    for (const it of scopeItems) {
      const k = itemTableKey(it);
      if (seen.has(k)) continue;
      seen.add(k);
      const list = scopeItems.filter((i) => itemTableKey(i) === k);
      tabs.push({
        key: k,
        label: itemTableLabel(it),
        total: list.length,
        mentions: list.filter((i) => i.mentioned_me).length,
      });
    }
    return tabs;
  }, [activeBinding, scopeItems]);

  // 子表过滤后的条目（用于计算 @我 / Bug / 需求 / 评论 徽标数）
  const tableScopedItems = useMemo(() => {
    if (!selTable) return scopeItems;
    return scopeItems.filter((it) => itemTableKey(it) === selTable);
  }, [scopeItems, selTable]);

  // 最终展示的过滤后条目（@我严格按后端基于绑定 open_id 计算出的 mentioned_me 字段）
  const filteredItems = useMemo(() => {
    const q = query.trim().toLowerCase();
    return tableScopedItems.filter((it) => {
      if (typeFilter === "mention" && !it.mentioned_me) return false;
      if (typeFilter === "bug" && it.item_type !== "bug") return false;
      if (typeFilter === "requirement" && it.item_type !== "requirement") return false;
      if (typeFilter === "comment" && it.source_kind !== "comment" && it.item_type !== "comment" && it.item_type !== "mention") return false;
      if (q) {
        const meta = it.raw_meta ?? {};
        const hay = [
          it.title,
          it.content,
          it.table_name ?? "",
          it.author_name ?? "",
          String(meta.assignee ?? ""),
          String(meta.reporter ?? ""),
          String(meta.status ?? ""),
          String(meta.priority ?? ""),
          String(meta.module ?? ""),
        ]
          .join(" ")
          .toLowerCase();
        if (!hay.includes(q)) return false;
      }
      return true;
    });
  }, [tableScopedItems, typeFilter, query]);

  // 条目按「文档 + 子表」分组，含 @我 的子表优先置顶，其余按多维表原始子表顺序排列
  const groupedItems = useMemo(() => {
    const map = new Map<
      string,
      {
        groupKey: string;
        bindingId: string;
        bindingTitle: string;
        tableKey: string;
        tableName: string;
        order: number;
        items: FeishuItem[];
        mentions: number;
      }
    >();
    for (const it of filteredItems) {
      const b = bindingMap.get(it.binding_id);
      const tKey = itemTableKey(it);
      const tName = itemTableLabel(it);
      const gKey = `${it.binding_id}::${tKey}`;
      let g = map.get(gKey);
      if (!g) {
        const tblIdx = b?.tables?.findIndex((t) => t.table_id === tKey) ?? -1;
        const order = tKey === COMMENTS_KEY ? 9999 : tblIdx >= 0 ? tblIdx : 5000;
        g = {
          groupKey: gKey,
          bindingId: it.binding_id,
          bindingTitle: b?.title ?? "飞书文档",
          tableKey: tKey,
          tableName: tName,
          order,
          items: [],
          mentions: 0,
        };
        map.set(gKey, g);
      }
      g.items.push(it);
      if (it.mentioned_me) g.mentions += 1;
    }
    return [...map.values()].sort((a, b) => {
      if (a.mentions > 0 !== b.mentions > 0) return b.mentions - a.mentions;
      if (a.bindingId === b.bindingId) return a.order - b.order;
      return a.bindingTitle.localeCompare(b.bindingTitle);
    });
  }, [filteredItems, bindingMap]);

  const counts = useMemo(
    () => ({
      all: tableScopedItems.length,
      mention: tableScopedItems.filter((i) => i.mentioned_me).length,
      bug: tableScopedItems.filter((i) => i.item_type === "bug").length,
      requirement: tableScopedItems.filter((i) => i.item_type === "requirement").length,
      comment: tableScopedItems.filter((i) => i.source_kind === "comment" || i.item_type === "comment" || i.item_type === "mention").length,
    }),
    [tableScopedItems],
  );

  const totalOpenAll = useMemo(() => items.filter((i) => itemView(i) === "open").length, [items]);
  const totalMentionsAll = useMemo(() => items.filter((i) => itemView(i) === "open" && i.mentioned_me).length, [items]);

  const selectScope = (bindingId: string, tableKey = "") => {
    setSelBinding(bindingId);
    setSelTable(tableKey);
  };

  const syncOne = async (b: FeishuBinding) => {
    setSyncingId(b.id);
    try {
      const r = await api.feishuSyncBinding(b.id);
      const tCount = r.binding.tables?.length ?? 0;
      toast(
        `已同步：${r.binding.title}`,
        `${tCount ? `已同步 ${tCount} 张子表，` : ""}新增 ${r.new_items} 条，更新 ${r.changed_items} 条${r.kb_synced && r.kb_path ? ` · 已写入 docs/${r.kb_path}` : ""}`,
        "success",
      );
      await load();
    } catch (e) {
      toastError(e, `同步失败：${b.title}`);
      await load();
    } finally {
      setSyncingId(null);
    }
  };

  const syncAll = async () => {
    if (!bindings.length) return;
    setSyncingAll(true);
    try {
      let added = 0;
      let changed = 0;
      let failed = 0;
      for (const b of bindings) {
        try {
          const r = await api.feishuSyncBinding(b.id);
          added += r.new_items;
          changed += r.changed_items;
        } catch {
          failed += 1;
        }
      }
      toast("同步完成", `新增 ${added} 条、变更 ${changed} 条${failed ? `（${failed} 篇失败，请检查权限或错误详情）` : ""}`, failed ? "warn" : "success");
      await load();
    } finally {
      setSyncingAll(false);
    }
  };

  const convertToTask = async (item: FeishuItem) => {
    try {
      const draft = await api.feishuPrepareTaskDraft(item.id);
      const goNew = () => {
        actions.go({
          kind: "new",
          projectId: draft.project_id,
          prompt: draft.prompt,
          fromFeishu: {
            author: item.author_name,
            itemId: draft.item_id,
            externalId: item.external_id,
            tableId: item.table_id,
            sourceKind: item.source_kind,
            title: draft.title,
            sourceUrl: draft.source_url,
            bindingTitle: draft.binding_title,
            tableName: draft.table_name,
            itemType: draft.item_type,
          },
        });
      };
      const readiness = await checkLocalAgentReadiness(null);
      if (readiness.ready_agents.length === 0) {
        setAgentNeedPrompt({
          title: `开始飞书任务「${draft.title}」需先绑定 Agent`,
          reason: readiness.summary,
          installedUnready: readiness.installed_unready.map((a) => a.name),
          onContinuePreview: goNew,
        });
        return;
      }
      if (readiness.recommended_agent && !localStorage.getItem("dp.lastAgent")) {
        localStorage.setItem("dp.lastAgent", readiness.recommended_agent);
      }
      goNew();
    } catch (e) {
      toastError(e, "准备任务资料失败");
    }
  };

  const toggleDismiss = async (item: FeishuItem) => {
    try {
      const next: FeishuItemStatus = item.status === "dismissed" ? "open" : "dismissed";
      await api.feishuSetItemStatus(item.id, next);
      await load();
    } catch (e) {
      toastError(e);
    }
  };

  const removeBinding = async (b: FeishuBinding) => {
    if (!(await confirmDialog(`解绑文档「${b.title}」`, <p>解绑将清除本地条目缓存，保留飞书原文和知识库文件。</p>, { danger: true, okText: "解绑" }))) return;
    try {
      await api.feishuRemoveBinding(b.id);
      toast("已解绑文档", b.title, "info");
      await load();
    } catch (e) {
      toastError(e);
    }
  };

  const configured = !!cfg?.app_id && !!cfg?.has_app_secret;
  const openFeishuSetup = () => {
    setFeishuFlow("personal", "active");
    actions.go({ kind: "settings", pane: "feishu" });
  };
  const curProject = useMemo(() => projects.find((p) => p.id === pid) ?? null, [projects, pid]);
  // 团队飞书源由 Hub 统一同步，不在本机个人 OAuth 绑定列表中
  const teamSource = !!activeTeam?.connected && !!curProject?.hub_project_id && bindings.length === 0;

  return (
    <div className="page feishu-page">
      {agentNeedPrompt && (
        <AgentSetupRequiredModal
          title={agentNeedPrompt.title}
          reason={agentNeedPrompt.reason}
          installedUnready={agentNeedPrompt.installedUnready}
          secondaryLabel={agentNeedPrompt.onContinuePreview ? "仍前往新建任务页" : undefined}
          onSecondary={agentNeedPrompt.onContinuePreview}
          onClose={() => setAgentNeedPrompt(null)}
        />
      )}
      <Toolbar title="飞书文档">
        <Select
          label="项目"
          icon="folder"
          value={pid}
          onChange={setPid}
          placeholder="还没有项目"
          options={projectOptions(projects)}
        />
        {pid && (
          <ViewTabs label="飞书工作区视图" foldBelow={620} value={pageMode} onChange={setPageMode}
            items={[{ key: "docs", label: "文档与条目" }, { key: "requirements", label: "需求拆解分发" }]} />
        )}
        <div className="spacer" data-tauri-drag-region />
        {pageMode === "docs" && bindings.length > 0 && (
          <button className="btn icon ghost" title="同步全部文档" aria-label="同步全部文档" aria-busy={syncingAll} disabled={syncingAll || !configured} onClick={syncAll}>
            {syncingAll ? <span className="spin" /> : <Icon name="refresh" />}
          </button>
        )}
        {pageMode === "docs" && pid && (
          <button className="btn primary" onClick={() => setModal("add")}>
            <Icon name="plus" size={14} />绑定文档
          </button>
        )}
        <Overflow caption={cfg?.identity ? `已绑定：${cfg.identity.name}` : undefined} items={[
          { icon: "gear", label: "飞书设置…", onClick: () => actions.go({ kind: "settings", pane: "feishu" }) },
        ]} />
      </Toolbar>

      {pageMode === "requirements" && pid && curProject ? (
        <RequirementSplitPanel
          key={`${pid}:${reqSeedDoc?.url ?? ""}`}
          projectId={pid}
          projectName={curProject.name}
          hubProjectId={activeTeam?.connected ? curProject.hub_project_id ?? null : null}
          spaceId={activeTeam?.connected ? activeTeam.space_id : null}
          initialFeishuUrl={reqSeedDoc?.url ?? null}
          initialFeishuTitle={reqSeedDoc?.title ?? null}
        />
      ) : (
        <>
          {teamSource && (
            <div className="banner feishu-banner" data-testid="feishu-team-source-banner">
              <span className="banner-t">团队飞书源由团队中心自动同步。请在共享知识库查看文档，在协作胶囊查看提单与评论 @ 提及。</span>
              <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}>查看协作胶囊</button>
              <button className="btn small primary" onClick={() => actions.go({ kind: "docs", projectId: pid })}>共享知识库</button>
            </div>
          )}
          {!teamSource && cfg && !configured && (
            <FeishuGapCard step="手机扫码创建你的机器人" onContinue={openFeishuSetup}>
              {activeTeam?.connected && <button className="btn small" onClick={() => actions.go({ kind: "capsules" })}>团队的在协作胶囊里看</button>}
            </FeishuGapCard>
          )}
          {!teamSource && configured && !cfg?.identity && (
            <FeishuGapCard step="发一句口令认出你的账号" onContinue={openFeishuSetup} />
          )}

      {!pid ? (
        <div className="center muted">请先在「新任务」中添加本地项目。</div>
      ) : (
        <div className="docs-body feishu-body" style={paneVar("--kb-nav-w", navW, NAV)}>
          <Splitter className="kb-split-nav" label="调整文档列表宽度" cssVar="--kb-nav-w" size={NAV} width={navW} onCommit={setNavW} limit={navLimit} />
          {/* 左栏：已绑定文档与 Base 子表树 */}
          <div className="docs-nav feishu-nav">
            <div className="kb-top">
              <button
                className={"feishu-all-btn" + (!selBinding ? " sel" : "")}
                onClick={() => selectScope("", "")}
              >
                <Icon name="overview" size={14} />
                <span>全部文档聚合</span>
                <span className="spacer" />
                {totalMentionsAll > 0 && <span className="feishu-m-badge">@{totalMentionsAll}</span>}
                <span className="feishu-count">{totalOpenAll}</span>
              </button>
            </div>
            <div className="kb-list">
              {bindings.length === 0 ? (
                <div className="feishu-empty-side">
                  <p className="muted small">{teamSource ? "此处仅列出本机单独绑定的文档。" : "此项目还未绑定飞书文档，可添加多维表格、云文档、电子表格或知识库。"}</p>
                  <button className="btn small primary" onClick={() => setModal("add")}><Icon name="plus" size={13} />{teamSource ? "添加本机绑定" : "绑定第一篇文档"}</button>
                </div>
              ) : (
                bindings.map((b) => {
                  const isDocSelected = selBinding === b.id && !selTable;
                  const bOpen = items.filter((i) => i.binding_id === b.id && itemView(i) === "open");
                  const bMentions = bOpen.filter((i) => i.mentioned_me).length;
                  const commentOpen = bOpen.filter((i) => itemTableKey(i) === COMMENTS_KEY);
                  return (
                    <div key={b.id} className="feishu-doc-group">
                      <div className={"feishu-bind-card" + (isDocSelected ? " sel" : "")} onClick={() => selectScope(b.id, "")}>
                        <div className="feishu-bind-top">
                          <span className={"pill feishu-kind-" + b.kind}>{KIND_LABEL[b.kind]}</span>
                          <span className="cap-tag">{DOC_TYPE_LABEL[b.doc_type]}</span>
                          <span className="spacer" />
                          {bMentions > 0 && <span className="feishu-m-badge" title="待处理的 @我 条目">@{bMentions}</span>}
                          {bOpen.length > 0 && <span className="feishu-count">{bOpen.length}</span>}
                          <button
                            className="btn icon ghost"
                            title="立即同步"
                            disabled={syncingId === b.id || !configured}
                            onClick={(e) => { e.stopPropagation(); syncOne(b); }}
                          >
                            <Icon name="refresh" size={13} />
                          </button>
                        </div>
                        <div className="feishu-bind-title" title={b.title}>{b.title}</div>
                        <div className="feishu-bind-meta">
                          <span>{b.last_polled_at ? `${timeAgo(b.last_polled_at)}检查` : "尚未同步"}</span>
                          {b.tables?.length > 0 && <span>· {b.tables.length} 张子表</span>}
                          {b.sync_to_kb && <span>· 知识库</span>}
                        </div>
                        {b.last_error && <div className="feishu-bind-err" title={b.last_error}>{b.last_error}</div>}
                        <div className="feishu-bind-acts" onClick={(e) => e.stopPropagation()}>
                          <button
                            className="link small"
                            onClick={() => {
                              setReqSeedDoc({ url: b.doc_url, title: b.title });
                              setPageMode("requirements");
                            }}
                          >
                            拆解需求
                          </button>
                          <button className="link small" onClick={() => openUrl(b.doc_url).catch(toastError)}>原文</button>
                          {b.kb_path && (
                            <button className="link small" onClick={() => actions.go({ kind: "docs", projectId: pid, path: b.kb_path! })}>知识库</button>
                          )}
                          <button className="link small" onClick={() => setModal(b)}>设置</button>
                          <button className="link small danger" onClick={() => removeBinding(b)}>解绑</button>
                        </div>
                      </div>

                      {/* 多维表 / 表格的全部子表树：支持一键切换单个子表或回到 Base 聚合 */}
                      {(b.tables?.length > 0 || commentOpen.length > 0) && (
                        <div className="feishu-subtable-tree">
                          {(b.tables ?? []).map((t) => {
                            const tOpen = bOpen.filter((i) => i.table_id === t.table_id);
                            const tMentions = tOpen.filter((i) => i.mentioned_me).length;
                            const active = selBinding === b.id && selTable === t.table_id;
                            return (
                              <button
                                key={t.table_id}
                                className={"feishu-sub-row" + (active ? " sel" : "")}
                                onClick={() => selectScope(b.id, t.table_id)}
                                title={`只看子表：${t.name}`}
                              >
                                <span className="feishu-sub-name">{t.name}</span>
                                {tMentions > 0 && <span className="feishu-m-badge">@{tMentions}</span>}
                                <span className="feishu-sub-n">{tOpen.length}</span>
                              </button>
                            );
                          })}
                          {commentOpen.length > 0 && (
                            <button
                              className={"feishu-sub-row" + (selBinding === b.id && selTable === COMMENTS_KEY ? " sel" : "")}
                              onClick={() => selectScope(b.id, COMMENTS_KEY)}
                            >
                              <span className="feishu-sub-name">文档评论</span>
                              {commentOpen.filter((i) => i.mentioned_me).length > 0 && (
                                <span className="feishu-m-badge">@{commentOpen.filter((i) => i.mentioned_me).length}</span>
                              )}
                              <span className="feishu-sub-n">{commentOpen.length}</span>
                            </button>
                          )}
                        </div>
                      )}
                    </div>
                  );
                })
              )}
            </div>
          </div>

          {/* 右栏：子表快捷切换条 + 筛选栏 + 按子表分组的条目卡片 */}
          <div className="feishu-main">
            {/* 顶部视图定位 + 多子表快捷切换/聚合条 */}
            {activeBinding && activeSubTabs.length > 1 && (
              <div className="feishu-subbar" role="group" aria-label="子表筛选">
                <button
                  type="button"
                  className={"feishu-subtab" + (!selTable ? " on" : "")}
                  aria-pressed={!selTable}
                  onClick={() => setSelTable("")}
                >
                  全部子表聚合 <em>{scopeItems.length}</em>
                </button>
                {activeSubTabs.map((t) => (
                  <button
                    key={t.key}
                    type="button"
                    className={"feishu-subtab" + (selTable === t.key ? " on" : "")}
                    aria-pressed={selTable === t.key}
                    onClick={() => setSelTable(selTable === t.key ? "" : t.key)}
                  >
                    <span>{t.label}</span>
                    {t.mentions > 0 && <span className="feishu-m-badge">@{t.mentions}</span>}
                    <em>{t.total}</em>
                  </button>
                ))}
              </div>
            )}

            <div className="feishu-filters">
              <div className="kb-chips" role="group" aria-label="条目筛选">
                {([
                  ["all", "全部", counts.all],
                  ["mention", "@我", counts.mention],
                  ["bug", "Bug", counts.bug],
                  ["requirement", "需求", counts.requirement],
                  ["comment", "评论", counts.comment],
                ] as const).map(([k, label, n]) => (
                  <button
                    key={k}
                    type="button"
                    className={(typeFilter === k ? "on" : "") + (k === "mention" && n > 0 ? " feishu-chip-mention" : "")}
                    aria-pressed={typeFilter === k}
                    onClick={() => setTypeFilter(k)}
                  >
                    {label}<em>{n}</em>
                  </button>
                ))}
              </div>
              <div className="seg" role="group" aria-label="处理状态">
                {([["open", "待处理"], ["converted", "已转任务"], ["dismissed", "已忽略"], ["closed", "飞书已完结"]] as const).map(([st, label]) => (
                  <button key={st} className={statusFilter === st ? "on" : ""} onClick={() => setStatusFilter(st)}>{label}</button>
                ))}
              </div>
              <label className="side-filter feishu-search" aria-label="搜索条目">
                <Icon name="search" size={14} />
                <input placeholder="搜索标题、子表、状态、跟进人" value={query} onChange={(e) => setQuery(e.target.value)} />
                {query && <button aria-label="清空" onClick={() => setQuery("")}><Icon name="x" size={12} /></button>}
              </label>
            </div>

            <div className="feishu-items">
              {groupedItems.length === 0 ? (
                <div className="center muted feishu-empty">
                  <Icon name={bindings.length ? "search" : "link"} size={26} className="empty-i" />
                  <b>{teamSource ? "暂无本机文档绑定" : bindings.length === 0 ? "还没有绑定飞书文档" : "没有符合条件的条目"}</b>
                  <p>
                    {teamSource
                      ? "团队同步的文档请到共享知识库查看，飞书提单与评论请到协作胶囊处理"
                      : bindings.length === 0
                        ? "绑定飞书文档后，可在这里查看需求和缺陷"
                        : typeFilter === "mention"
                          ? "暂无提到你或指派给你的条目"
                          : "没有匹配的条目，请调整筛选或同步全部"}
                  </p>
                </div>
              ) : (
                groupedItems.map((group) => {
                  const isFolded = !!collapsed[group.groupKey];
                  return (
                    <section key={group.groupKey} className="feishu-group">
                      <header className="feishu-group-h">
                        <button
                          className="feishu-group-toggle"
                          onClick={() => setCollapsed((c) => ({ ...c, [group.groupKey]: !c[group.groupKey] }))}
                        >
                          <Icon name={isFolded ? "chevron" : "chevronDown"} size={13} />
                          <b>{group.tableName}</b>
                          {!selBinding && <span className="small muted">· {group.bindingTitle}</span>}
                          <span className="feishu-count">{group.items.length}</span>
                          {group.mentions > 0 && <span className="feishu-m-badge">@我 {group.mentions}</span>}
                        </button>
                        <span className="spacer" />
                        {selTable !== group.tableKey && (
                          <button className="link small" onClick={() => selectScope(group.bindingId, group.tableKey)}>
                            只看此子表
                          </button>
                        )}
                      </header>

                      {!isFolded && (
                        <div className="feishu-group-list">
                          {group.items.map((it) => {
                            const meta = it.raw_meta ?? {};
                            const assignee = typeof meta.assignee === "string" && meta.assignee.trim() ? meta.assignee.trim() : null;
                            const reporter = typeof meta.reporter === "string" && meta.reporter.trim() ? meta.reporter.trim() : null;
                            const statusText = typeof meta.status === "string" && meta.status.trim() ? meta.status.trim() : null;
                            const priorityText = typeof meta.priority === "string" && meta.priority.trim() ? meta.priority.trim() : null;
                            const moduleText = typeof meta.module === "string" && meta.module.trim() ? meta.module.trim() : null;
                            const mentionReason = typeof meta.mention_reason === "string" && meta.mention_reason.trim() ? meta.mention_reason.trim() : null;
                            const subLabel = itemTableLabel(it);

                            return (
                              <article key={it.id} ref={it.id === itemId ? spotlight : undefined} className={"feishu-item-card" + (it.mentioned_me ? " mention" : "") + (it.id === itemId ? " spot" : "")}>
                                <header className="feishu-item-h">
                                  <span className="pill feishu-table-pill source-badge source-badge-feishu" data-source="feishu" title="来源：飞书">
                                    <FeishuLogo size={12} title="飞书" />
                                    <span>{subLabel}</span>
                                  </span>
                                  <span className={"pill feishu-type-" + it.item_type}>{ITEM_TYPE_LABEL[it.item_type]}</span>
                                  {it.mentioned_me && (
                                    <span className="pill feishu-mention-pill">{mentionReason ? `@我 · ${mentionReason}` : "@我"}</span>
                                  )}
                                  {statusText && <span className="pill feishu-status-pill">{statusText}</span>}
                                  {priorityText && <span className="cap-tag">{priorityText}</span>}
                                  {moduleText && <span className="cap-tag">{moduleText}</span>}
                                  <span className="spacer" />
                                  <time className="small muted">{timeAgo(it.source_updated_at || it.updated_at)}</time>
                                </header>
                                <h4 className="feishu-item-t">{it.title}</h4>
                                {it.content && <p className="feishu-item-b">{it.content}</p>}
                                <div className="feishu-item-meta">
                                  {assignee && <span><b>跟进人</b>：{assignee}</span>}
                                  {reporter && <span><b>提出人</b>：{reporter}</span>}
                                  {!assignee && !reporter && it.author_name && <span><b>相关人</b>：{it.author_name}</span>}
                                  <span><b>子表</b>：{subLabel}</span>
                                  {statusText && <span><b>状态</b>：{statusText}</span>}
                                </div>
                                <footer className="feishu-item-f">
                                  <button className="link small" onClick={() => openUrl(it.source_url).catch(toastError)}>
                                    <Icon name="external" size={12} /> 打开飞书原文
                                  </button>
                                  <span className="spacer" />
                                  {it.linked_task_id ? (
                                    <button className="btn small" onClick={() => actions.go({ kind: "task", id: it.linked_task_id! })}>
                                      查看任务
                                    </button>
                                  ) : (
                                    <button className="btn small primary" onClick={() => convertToTask(it)}>
                                      <Icon name="spark" size={13} />转为任务
                                    </button>
                                  )}
                                  <button className="btn small" onClick={() => toggleDismiss(it)}>
                                    {it.status === "dismissed" ? "恢复" : "忽略"}
                                  </button>
                                </footer>
                              </article>
                            );
                          })}
                        </div>
                      )}
                    </section>
                  );
                })
              )}
            </div>
          </div>
        </div>
      )}
        </>
      )}

      {modal && pid && (
        <BindingDialog
          projectId={pid}
          docAppId={cfg?.app_id}
          editing={modal === "add" ? undefined : modal}
          onClose={() => setModal(null)}
          onSaved={async (b, syncNow) => {
            setModal(null);
            await load();
            if (syncNow && configured) await syncOne(b);
          }}
        />
      )}
    </div>
  );
}

function BindingDialog({
  projectId,
  docAppId,
  editing,
  onClose,
  onSaved,
}: {
  projectId: string;
  /** 本机读取文档所用的飞书应用；与聊天机器人不是同一个时不能给出机器人名。 */
  docAppId?: string;
  editing?: FeishuBinding;
  onClose: () => void;
  onSaved: (b: FeishuBinding, syncNow: boolean) => Promise<void>;
}) {
  const [url, setUrl] = useState(editing?.doc_url ?? "");
  const [kind, setKind] = useState<FeishuDocKind>(editing?.kind ?? "buglist");
  const [title, setTitle] = useState(editing?.title ?? "");
  const [syncToKb, setSyncToKb] = useState(editing?.sync_to_kb ?? true);
  const [pollEnabled, setPollEnabled] = useState(editing?.poll_enabled ?? true);
  const [busy, setBusy] = useState(false);
  const [botName, setBotName] = useState<string | null>(null);
  const [scopesJson, setScopesJson] = useState<unknown>(null);
  const [probe, setProbe] = useState<ProbeState>("idle");

  useEffect(() => {
    if (editing || !docAppId) return;
    api.feishuBotConfig()
      .then((c) => {
        setBotName(c.app_id === docAppId ? c.status.bot_name : null);
        setScopesJson(c.manual_guide?.scopes_import_json ?? null);
      })
      .catch(() => {});
  }, [docAppId]);

  const submit = async () => {
    if (!editing && !url.trim()) return;
    setBusy(true);
    try {
      const b = editing
        ? await api.feishuUpdateBinding(editing.id, { title: title.trim() || null, kind, sync_to_kb: syncToKb, poll_enabled: pollEnabled })
        : await api.feishuAddBinding({ project_id: projectId, doc_url: url.trim(), kind, title: title.trim() || null, sync_to_kb: syncToKb, poll_enabled: pollEnabled });
      toast(editing ? "已更新文档绑定" : "已绑定飞书文档", b.title, "success");
      await onSaved(b, !editing);
    } catch (e) {
      toastError(e, editing ? "更新失败" : "绑定失败");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      title={editing ? `文档设置：${editing.title}` : "关联飞书表格或文档"}
      onClose={onClose}
      actions={
        <>
          <button className="btn" onClick={onClose}>取消</button>
          <button className="btn primary" disabled={busy || (!editing && (!url.trim() || probe === "checking"))} onClick={submit}>
            {busy ? "保存中…" : editing ? "保存" : probe === "ok" ? "确认关联" : probe === "blocked" ? "仍然关联" : "关联并同步"}
          </button>
        </>
      }
    >
      {!editing && (
        <FeishuDocProbeField
          autoFocus
          value={url}
          onChange={setUrl}
          botName={botName}
          fallback="你在「设置 → 飞书」里使用的机器人"
          probe={(u) => api.feishuProbeDocUrl(u)}
          onState={(st, p) => {
            setProbe(st);
            if (p?.title && !title.trim()) setTitle(p.title);
            if (p?.ok && ["docx", "doc"].includes(p.doc_type)) setKind("doc");
          }}
          canOpenConsole
          scopesJson={scopesJson}
          onRescan={() => { onClose(); actions.go({ kind: "settings", pane: "feishu" }); }}
        />
      )}
      <label className="field">
        默认用途（按子表名称识别缺陷或需求）
        <div className="seg">
          {(["buglist", "requirement", "doc"] as FeishuDocKind[]).map((k) => (
            <button key={k} type="button" className={kind === k ? "on" : ""} onClick={() => setKind(k)}>
              {KIND_LABEL[k]}
            </button>
          ))}
        </div>
      </label>
      <label className="field">
        显示名称（首次同步后使用文档标题）
        <input className="input" value={title} onChange={(e) => setTitle(e.target.value)} placeholder="留空自动读取飞书标题" />
      </label>
      <label className="fr">
        <div className="fr-t">将正文同步到项目知识库<small>已绑定仓库时写入 <code>docs/feishu/</code>，否则保存在本机知识库</small></div>
        <input type="checkbox" className="switch" checked={syncToKb} onChange={(e) => setSyncToKb(e.target.checked)} />
      </label>
      <label className="fr">
        <div className="fr-t">自动同步<small>定期检查子表、评论和提及</small></div>
        <input type="checkbox" className="switch" checked={pollEnabled} onChange={(e) => setPollEnabled(e.target.checked)} />
      </label>
    </Dialog>
  );
}
