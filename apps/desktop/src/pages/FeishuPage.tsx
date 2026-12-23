import { useEffect, useMemo, useState } from "react";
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
import { actions, toast, toastError, useStore } from "../store";
import { Dialog } from "../components/Dialog";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { Toolbar } from "../components/Toolbar";

const KIND_LABEL: Record<FeishuDocKind, string> = { buglist: "Buglist", requirement: "需求", doc: "文档" };
const DOC_TYPE_LABEL: Record<FeishuDocType, string> = { bitable: "多维表", docx: "云文档", sheet: "表格", wiki: "知识库" };
const ITEM_TYPE_LABEL: Record<FeishuItemType, string> = { bug: "Bug", requirement: "需求", mention: "@提及", comment: "评论" };

export function FeishuPage({ initialProject }: { initialProject?: string }) {
  const projects = useStore((s) => s.projects);
  const [pid, setPid] = useState(initialProject ?? localStorage.getItem("dp.feishuProject") ?? "");
  const [cfg, setCfg] = useState<FeishuConfigView | null>(null);
  const [bindings, setBindings] = useState<FeishuBinding[]>([]);
  const [items, setItems] = useState<FeishuItem[]>([]);
  const [selBinding, setSelBinding] = useState<string>("");
  const [typeFilter, setTypeFilter] = useState<"all" | "mention" | "bug" | "requirement" | "comment">("all");
  const [statusFilter, setStatusFilter] = useState<FeishuItemStatus | "all">("open");
  const [query, setQuery] = useState("");
  const [syncingId, setSyncingId] = useState<string | null>(null);
  const [syncingAll, setSyncingAll] = useState(false);
  const [modal, setModal] = useState<"add" | FeishuBinding | null>(null);

  useEffect(() => {
    if (projects.length && !projects.some((p) => p.id === pid)) setPid(projects[0].id);
  }, [projects, pid]);

  const load = async (targetPid = pid) => {
    try {
      const c = await api.feishuConfig();
      setCfg(c);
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
      toastError(e, "加载飞书绑定失败");
    }
  };

  useEffect(() => {
    if (pid) localStorage.setItem("dp.feishuProject", pid);
    setSelBinding("");
    load(pid);
  }, [pid, projects.length]);

  useEffect(() => {
    const un = listen("dp-feishu-updated", () => { load(pid); });
    return () => { un.then((f) => f()); };
  }, [pid]);

  const bindingMap = useMemo(() => new Map(bindings.map((b) => [b.id, b])), [bindings]);

  const filteredItems = useMemo(() => {
    const q = query.trim().toLowerCase();
    return items.filter((it) => {
      if (selBinding && it.binding_id !== selBinding) return false;
      if (statusFilter !== "all" && it.status !== statusFilter) return false;
      if (typeFilter === "mention" && !it.mentioned_me && it.item_type !== "mention") return false;
      if (typeFilter !== "all" && typeFilter !== "mention" && it.item_type !== typeFilter) return false;
      if (q && !(it.title.toLowerCase().includes(q) || it.content.toLowerCase().includes(q) || (it.author_name ?? "").toLowerCase().includes(q))) {
        return false;
      }
      return true;
    });
  }, [items, selBinding, statusFilter, typeFilter, query]);

  const mentionCount = useMemo(() => items.filter((i) => i.status === "open" && (i.mentioned_me || i.item_type === "mention")).length, [items]);
  const openCount = useMemo(() => items.filter((i) => i.status === "open").length, [items]);

  const syncOne = async (b: FeishuBinding) => {
    setSyncingId(b.id);
    try {
      const r = await api.feishuSyncBinding(b.id);
      toast(
        `已同步：${r.binding.title}`,
        `共拉取 ${r.fetched_items} 条（新增 ${r.new_items}、变更 ${r.changed_items}）${r.kb_synced && r.kb_path ? ` · 已同步知识库 docs/${r.kb_path}` : ""}`,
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
      actions.go({
        kind: "new",
        projectId: draft.project_id,
        prompt: draft.prompt,
        fromFeishu: {
          itemId: draft.item_id,
          title: draft.title,
          sourceUrl: draft.source_url,
          bindingTitle: draft.binding_title,
          itemType: draft.item_type,
        },
      });
    } catch (e) {
      toastError(e, "准备任务上下文失败");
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
    if (!(await confirmDialog(`解绑文档「${b.title}」`, <p>将移除本项目对该飞书文档的绑定与本地条目缓存，不会删除飞书原文档或知识库文件。</p>, { danger: true, okText: "解绑" }))) return;
    try {
      await api.feishuRemoveBinding(b.id);
      toast("已解绑文档", b.title, "info");
      await load();
    } catch (e) {
      toastError(e);
    }
  };

  const configured = !!cfg?.app_id && !!cfg?.has_app_secret;

  return (
    <div className="page feishu-page">
      <Toolbar title="飞书文档">
        <Select
          label="项目"
          icon="folder"
          value={pid}
          onChange={setPid}
          placeholder="还没有项目"
          options={projects.map((p) => ({ value: p.id, label: p.name }))}
        />
        <div className="spacer" data-tauri-drag-region />
        <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "feishu" })}>
          <Icon name="gear" size={14} />飞书设置
        </button>
        {bindings.length > 0 && (
          <button className="btn small" disabled={syncingAll || !configured} onClick={syncAll}>
            <Icon name="refresh" size={14} />{syncingAll ? "同步中…" : "同步全部"}
          </button>
        )}
        {pid && (
          <button className="btn primary" onClick={() => setModal("add")}>
            <Icon name="plus" size={14} />绑定文档
          </button>
        )}
      </Toolbar>

      {!configured && (
        <div className="banner warn feishu-banner">
          <Icon name="alert" />
          <span className="banner-t">尚未配置飞书自建应用 App ID / Secret。填写并完成 OAuth 授权后，即可轮询感知评论、@提及、Buglist/需求变更并同步到项目知识库。</span>
          <button className="btn small primary" onClick={() => actions.go({ kind: "settings", pane: "feishu" })}>前往配置</button>
        </div>
      )}
      {configured && !cfg?.identity && (
        <div className="banner info feishu-banner">
          <Icon name="link" />
          <span className="banner-t">尚未绑定飞书个人身份（OAuth）。建议完成授权以精准识别 @你 的评论与指派条目，并用个人权限读取私有文档。</span>
          <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "feishu" })}>去授权</button>
        </div>
      )}

      {!pid ? (
        <div className="center muted">先在「新任务」中添加一个本地项目，再绑定项目关联的飞书文档</div>
      ) : (
        <div className="docs-body feishu-body">
          <div className="docs-nav feishu-nav">
            <div className="kb-top">
              <div className="sec-h">
                <span>已绑定文档</span>
                <span className="sec-n">{bindings.length}</span>
                <span className="spacer" />
                {selBinding && <button className="link small" onClick={() => setSelBinding("")}>查看全部</button>}
              </div>
            </div>
            <div className="kb-list">
              {bindings.length === 0 ? (
                <div className="feishu-empty-side">
                  <p className="muted small">当前项目尚未绑定飞书文档（支持 Buglist 多维表、需求云文档、电子表格、知识库链接）。</p>
                  <button className="btn small primary" onClick={() => setModal("add")}><Icon name="plus" size={13} />绑定第一篇文档</button>
                </div>
              ) : (
                bindings.map((b) => {
                  const active = selBinding === b.id;
                  const bItems = items.filter((i) => i.binding_id === b.id && i.status === "open").length;
                  return (
                    <div key={b.id} className={"feishu-bind-card" + (active ? " sel" : "")} onClick={() => setSelBinding(active ? "" : b.id)}>
                      <div className="feishu-bind-top">
                        <span className={"pill feishu-kind-" + b.kind}>{KIND_LABEL[b.kind]}</span>
                        <span className="cap-tag">{DOC_TYPE_LABEL[b.doc_type]}</span>
                        {bItems > 0 && <span className="feishu-count">{bItems}</span>}
                        <span className="spacer" />
                        <button className="btn icon ghost" title="立即同步" disabled={syncingId === b.id || !configured} onClick={(e) => { e.stopPropagation(); syncOne(b); }}>
                          <Icon name="refresh" size={13} />
                        </button>
                      </div>
                      <div className="feishu-bind-title" title={b.title}>{b.title}</div>
                      <div className="feishu-bind-meta">
                        <span>{b.last_polled_at ? `轮询 ${timeAgo(b.last_polled_at)}` : "尚未同步"}</span>
                        {b.sync_to_kb && <span>· 知识库</span>}
                        {!b.poll_enabled && <span>· 已暂停轮询</span>}
                      </div>
                      {b.last_error && <div className="feishu-bind-err" title={b.last_error}>{b.last_error}</div>}
                      <div className="feishu-bind-acts" onClick={(e) => e.stopPropagation()}>
                        <button className="link small" onClick={() => openUrl(b.doc_url).catch(toastError)}>原文</button>
                        {b.kb_path && (
                          <button className="link small" onClick={() => actions.go({ kind: "docs", projectId: pid, path: b.kb_path! })}>知识库</button>
                        )}
                        <button className="link small" onClick={() => setModal(b)}>设置</button>
                        <button className="link small danger" onClick={() => removeBinding(b)}>解绑</button>
                      </div>
                    </div>
                  );
                })
              )}
            </div>
          </div>

          <div className="feishu-main">
            <div className="feishu-filters">
              <div className="kb-chips" role="group" aria-label="条目类型">
                {([
                  ["all", "全部", openCount],
                  ["mention", "@我", mentionCount],
                  ["bug", "Bug", items.filter((i) => i.status === "open" && i.item_type === "bug").length],
                  ["requirement", "需求", items.filter((i) => i.status === "open" && i.item_type === "requirement").length],
                  ["comment", "评论", items.filter((i) => i.status === "open" && i.item_type === "comment").length],
                ] as const).map(([k, label, n]) => (
                  <button key={k} className={typeFilter === k ? "on" : ""} onClick={() => setTypeFilter(k)}>
                    {label}{n > 0 && <em>{n}</em>}
                  </button>
                ))}
              </div>
              <div className="spacer" />
              <div className="seg">
                {([["open", "待处理"], ["converted", "已转任务"], ["dismissed", "已忽略"]] as const).map(([st, label]) => (
                  <button key={st} className={statusFilter === st ? "on" : ""} onClick={() => setStatusFilter(st)}>{label}</button>
                ))}
              </div>
              <label className="side-filter feishu-search">
                <Icon name="search" size={14} />
                <input placeholder="筛选条目" value={query} onChange={(e) => setQuery(e.target.value)} />
                {query && <button aria-label="清空" onClick={() => setQuery("")}><Icon name="x" size={12} /></button>}
              </label>
            </div>

            <div className="feishu-items">
              {filteredItems.length === 0 ? (
                <div className="center muted">
                  <Icon name="link" size={26} className="empty-i" />
                  <p>{bindings.length === 0 ? "先在左侧绑定项目的飞书 Buglist 或需求文档" : "当前筛选下暂无条目，可点击右上角「同步全部」立即拉取"}</p>
                </div>
              ) : (
                filteredItems.map((it) => {
                  const b = bindingMap.get(it.binding_id);
                  const meta = it.raw_meta ?? {};
                  return (
                    <article key={it.id} className={"feishu-item-card" + (it.mentioned_me ? " mention" : "")}>
                      <header className="feishu-item-h">
                        <span className={"pill feishu-type-" + it.item_type}>{ITEM_TYPE_LABEL[it.item_type]}</span>
                        {it.mentioned_me && <span className="pill feishu-mention-pill">@我 / 指派给我</span>}
                        {meta.priority && <span className="cap-tag">{String(meta.priority)}</span>}
                        {meta.status && <span className="cap-tag">{String(meta.status)}</span>}
                        {b && <span className="small muted clip">{b.title}</span>}
                        <span className="spacer" />
                        <time className="small muted">{timeAgo(it.source_updated_at || it.updated_at)}</time>
                      </header>
                      <h4 className="feishu-item-t">{it.title}</h4>
                      {it.content && <p className="feishu-item-b">{it.content}</p>}
                      <footer className="feishu-item-f">
                        {it.author_name && <span className="small muted">相关人：{it.author_name}</span>}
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
                            <Icon name="spark" size={13} />一键转任务
                          </button>
                        )}
                        <button className="btn small" onClick={() => toggleDismiss(it)}>
                          {it.status === "dismissed" ? "恢复" : "忽略"}
                        </button>
                      </footer>
                    </article>
                  );
                })
              )}
            </div>
          </div>
        </div>
      )}

      {modal && pid && (
        <BindingDialog
          projectId={pid}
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
  editing,
  onClose,
  onSaved,
}: {
  projectId: string;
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
      title={editing ? `文档设置：${editing.title}` : "绑定项目飞书文档"}
      onClose={onClose}
      actions={
        <>
          <button className="btn" onClick={onClose}>取消</button>
          <button className="btn primary" disabled={busy || (!editing && !url.trim())} onClick={submit}>
            {busy ? "保存中…" : editing ? "保存" : "绑定并同步"}
          </button>
        </>
      }
    >
      {!editing && (
        <label className="field">
          飞书文档链接
          <input
            className="input"
            autoFocus
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="https://xxx.feishu.cn/base/... 或 /docx/... /sheets/... /wiki/..."
          />
        </label>
      )}
      <label className="field">
        文档用途
        <div className="seg">
          {(["buglist", "requirement", "doc"] as FeishuDocKind[]).map((k) => (
            <button key={k} type="button" className={kind === k ? "on" : ""} onClick={() => setKind(k)}>
              {KIND_LABEL[k]}
            </button>
          ))}
        </div>
      </label>
      <label className="field">
        显示名称（可选，首次同步后自动更新为飞书文档标题）
        <input className="input" value={title} onChange={(e) => setTitle(e.target.value)} placeholder="留空自动读取飞书标题" />
      </label>
      <label className="fr">
        <div className="fr-t">同步文档正文进项目知识库<small>自动写入 <code>docs/feishu/</code>，支持全文检索与派活自动附带</small></div>
        <input type="checkbox" className="switch" checked={syncToKb} onChange={(e) => setSyncToKb(e.target.checked)} />
      </label>
      <label className="fr">
        <div className="fr-t">启用本地轮询感知<small>定时拉取评论、@提及与条目变更</small></div>
        <input type="checkbox" className="switch" checked={pollEnabled} onChange={(e) => setPollEnabled(e.target.checked)} />
      </label>
    </Dialog>
  );
}
