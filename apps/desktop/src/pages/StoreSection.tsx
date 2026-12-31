import { useCallback, useEffect, useMemo, useState } from "react";
import { api, errText, onHubEvent, timeAgo, type HubProject, type StoreItem, type StoreVersion, type StoreScanReport } from "../api";
import { ScanResult, isBlocked } from "../components/StoreScanResult";
import { toast, toastError } from "../store";
import { Dialog } from "../components/Dialog";
import { Icon } from "../components/Icon";
import { confirmDialog, promptDialog } from "../components/Modals";
import { AuditDialog, ItemAudit } from "../components/TeamOwner";
import { Select } from "../components/Select";
import { Loading } from "../components/Status";
import { InstallDialog, InstallRecords, useInstalls } from "../components/StoreInstall";
import { StoreHistory } from "../components/StoreHistory";
import { StoreFiles } from "../components/StoreFiles";
import { StoreImport } from "../components/StoreImport";
import { StorePublish, type Draft } from "../components/StorePublish";
import { Overflow } from "../components/Toolbar";
import { KIND, agentNames, type StorePack } from "../storePkg";

/** 团队中心 `/api/health` 里描述程序自身的字段；旧程序没有 schema 与 commit。 */
interface HubProgram { version?: string; schema?: number; commit?: string | null; features?: string[] }
const FEATURE: Record<string, string> = { owner: "超级管理员", audit: "审计日志", store: "共享中心", store_mcp: "MCP 条目", store_scan: "上架安全扫描", store_history: "版本回滚", store_plugins: "标准插件" };
const programText = (p: HubProgram) => [
  `版本 ${p.version ?? "未知"}`,
  p.commit ? `构建 ${p.commit.slice(0, 8)}` : "未上报构建提交",
  p.schema ? `数据库 v${p.schema}` : null,
].filter(Boolean).join(" · ");

function Pills({ it }: { it: StoreItem }) {
  return (
    <>
      <span className="pill">{KIND[it.kind] ?? it.kind}</span>
      <span className="pill">{it.project_id ? it.project_name ?? "项目专属" : "通用"}</span>
      {it.recommended && <span className="pill team-pill-admin">推荐</span>}
      {it.has_script && <span className="pill team-st-warn">含脚本</span>}
      {it.security ? <span className="pill team-pill-danger">安全问题</span> : it.status === "removed" && <span className="pill team-pill-danger">已下架</span>}
      {it.status === "withdrawn" && <span className="pill">已撤回</span>}
    </>
  );
}

function EditDialog({ spaceId, item, onClose, onDone }: { spaceId: string; item: StoreItem; onClose: () => void; onDone: () => void }) {
  const [name, setName] = useState(item.name);
  const [summary, setSummary] = useState(item.summary);
  const [report, setReport] = useState<StoreScanReport | null>(null);
  const [busy, setBusy] = useState(false);
  const save = async () => {
    setBusy(true);
    try {
      const metadata = { name, summary };
      const checked = await api.storeCheckMetadata(metadata);
      setReport(checked);
      if (isBlocked(checked)) return;
      if (checked.warning_digest && !await confirmDialog("确认保存", <ScanResult report={checked} />, { okText: "确认并保存" })) return;
      await api.hub("PUT", `/api/store/items/${item.id}`, {
        ...metadata, ...(checked.warning_digest && { warning_digest: checked.warning_digest }),
      }, spaceId);
      onDone();
    } catch (e) {
      toastError(e, "保存失败");
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog title="修改名称与说明" onClose={() => { if (!busy) onClose(); }} actions={<><button className="btn" disabled={busy} onClick={onClose}>取消</button><button className="btn primary" disabled={!name.trim() || busy} onClick={save}>保存</button></>}>
      <label className="field"><span>名称</span><input className="input block" disabled={busy} maxLength={64} value={name} onChange={(e) => { setName(e.target.value); setReport(null); }} /></label>
      <label className="field"><span>一句话说明</span><input className="input block" disabled={busy} maxLength={200} value={summary} onChange={(e) => { setSummary(e.target.value); setReport(null); }} /></label>
      {report && <ScanResult report={report} />}
    </Dialog>
  );
}

async function restoreListing(spaceId: string, id: string, action: "restore" | "relist"): Promise<boolean> {
  const path = `/api/store/items/${id}/status`;
  const { report }: { report: StoreScanReport } = await api.hub("POST", `${path}/scan`, { action }, spaceId);
  const blocked = isBlocked(report);
  if (blocked || report.warning_digest) {
    const ok = await confirmDialog(blocked ? "无法上架" : "确认上架", <ScanResult report={report} />,
      { okText: blocked ? "关闭" : "确认并上架" });
    if (blocked || !ok) return false;
  }
  await api.hub("POST", path, { action, ...(report.warning_digest && { warning_digest: report.warning_digest }) }, spaceId);
  return true;
}

/** 填写下架理由并提交；取消或留空则不执行。 */
async function takeDown(spaceId: string, item: { id: string; name: string; author_name: string }, security: boolean): Promise<boolean> {
  const reason = await promptDialog(`${security ? "标记安全问题并下架" : "下架"}「${item.name}」`, "", {
    okText: "确认下架", body: <p>理由会通知发布者 {item.author_name} 并写入审计日志。已安装的内容不会被移除。</p>,
  });
  if (reason === null) return false;
  if (!reason.trim()) { toast("请填写理由", undefined, "warn"); return false; }
  await api.hub("POST", `/api/store/items/${item.id}/status`, { action: security ? "security" : "remove", reason }, spaceId);
  toast("已下架", item.name, "success");
  return true;
}

function ItemDialog({ id, spaceId, features, revision, agents, preferred, onClose, onChanged, onDraft }: {
  id: string; spaceId: string; features: string[]; revision: number; agents: string[]; preferred?: string; onClose: () => void; onChanged: () => void; onDraft: (d: Draft) => void;
}) {
  const [data, setData] = useState<{ item: StoreItem; versions: StoreVersion[] } | null>(null);
  const [version, setVersion] = useState<number | null>(null);
  const [content, setContent] = useState<(StorePack & { version: number }) | null>(null);
  const [tab, setTab] = useState<"content" | "history" | "audit">("content");
  const [installing, setInstalling] = useState(false);
  const [editing, setEditing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    api.hub("GET", `/api/store/items/${id}`, undefined, spaceId).then(
      (r) => { if (live) { setData(r); setError(null); } }, (e) => live && setError(errText(e)));
    return () => { live = false; };
  }, [id, spaceId, revision]);
  const shown = version ?? data?.item.latest_version;
  useEffect(() => {
    if (!shown) return;
    let live = true;
    api.hub("GET", `/api/store/items/${id}/versions/${shown}`, undefined, spaceId).then(
      (r) => live && setContent(r), (e) => live && setError(errText(e)));
    return () => { live = false; };
  }, [id, spaceId, shown]);
  if (error || !data) return <Dialog title="共享中心条目" onClose={onClose}>{error ? <p role="alert">{error}</p> : <Loading />}</Dialog>;
  const { item: it, versions } = data;
  const act = async (f: () => Promise<unknown>, done?: string) => {
    try { if ((await f()) !== false) { if (done) toast(done, it.name, "success"); onChanged(); } } catch (e) { toastError(e); onChanged(); }
  };
  const status = (action: string) => api.hub("POST", `/api/store/items/${id}/status`, { action }, spaceId);
  const current = content?.version === shown ? content : null;
  // 新版本始终与最新版对比；从旧版起草时另取一次最新内容
  const draft = (mode: "version" | "fork") => act(async () => {
    if (!current) return false;
    const base: StorePack = mode === "fork" || shown === it.latest_version ? current
      : await api.hub("GET", `/api/store/items/${id}/versions/${it.latest_version}`, undefined, spaceId);
    onDraft({ mode, item: it, pack: current, base });
    return false;
  });
  const listed = it.status === "listed";
  const row = versions.find((v) => v.version === shown);
  const note = row?.changelog;
  if (installing && listed && !it.security && current && row) return <InstallDialog key={row.version} item={it} row={row} pack={current}
    agents={agents} preferred={preferred} space={spaceId} close={() => setInstalling(false)} done={() => { onChanged(); onClose(); }} />;
  return (
    <Dialog title={it.name} wide onClose={onClose} actions={
      <>
        <Overflow items={[
          it.can_moderate && listed && { icon: "spark", label: it.recommended ? "取消推荐" : "推荐", onClick: () => act(() => api.hub("POST", `/api/store/items/${id}/recommend`, { on: !it.recommended }, spaceId), it.recommended ? "已取消推荐" : "已推荐") },
          it.can_edit && { icon: "pencil", label: "修改名称与说明…", onClick: () => setEditing(true) },
          it.can_edit && listed && { icon: "archive", label: "撤回…", onClick: () => act(async () => (await confirmDialog(`撤回「${it.name}」`, <p>撤回后其他人不再看到，你可以随时重新上架。已安装的内容不受影响。</p>, { okText: "撤回" })) && status("withdraw"), "已撤回") },
          it.can_edit && it.status === "withdrawn" && { icon: "arrowUp", label: "重新上架", onClick: () => act(() => restoreListing(spaceId, id, "relist"), "已重新上架") },
          it.can_moderate && listed && { icon: "stop", label: "下架…", onClick: () => act(() => takeDown(spaceId, it, false)) },
          it.can_moderate && !it.security && { icon: "alert", label: "标记安全问题…", onClick: () => act(() => takeDown(spaceId, it, true)) },
          it.can_moderate && it.status === "removed" && { icon: "arrowUp", label: "恢复上架", onClick: () => act(() => restoreListing(spaceId, id, "restore"), "已恢复上架") },
        ]} />
        <div className="spacer" />
        <button className="btn" disabled={!current} onClick={() => draft("fork")}>另存为新条目</button>
        {it.can_edit && listed && <button className="btn" disabled={!current} onClick={() => draft("version")}>发布新版本</button>}
        {listed && !it.security && <button className="btn primary" disabled={!current || !row} onClick={() => setInstalling(true)}>安装第 {shown} 版</button>}
      </>
    }>
      <div className="contact-name"><Pills it={it} /></div>
      {it.status_reason && <div className="banner warn"><Icon name="alert" /><span className="banner-t">下架理由：{it.status_reason}</span></div>}
      {it.summary && <p>{it.summary}</p>}
      <p className="muted small">
        {it.author_name}{it.author_active ? "" : "（已离开，无人维护）"} · 适用 {agentNames(it.agents)} · 更新于 {timeAgo(it.updated_at)}
        {it.forked_credit && ` · 另存自 ${it.forked_credit}`}
      </p>
      <div className="seg" role="group" aria-label="查看内容">
        {([["content", "内容"], ["history", `历史版本 ${versions.length}`], ["audit", "操作记录"]] as const).map(([k, label]) => (
          <button key={k} className={tab === k ? "on" : ""} aria-pressed={tab === k} onClick={() => setTab(k)}>{label}</button>
        ))}
      </div>
      {tab === "history" && <StoreHistory spaceId={spaceId} item={it} versions={versions} canRollback={it.can_edit && listed && features.includes("store_history")}
        onRolledBack={() => { setVersion(null); setTab("content"); onChanged(); }} />}
      {tab === "audit" && <ItemAudit key={revision} spaceId={spaceId} itemId={id} />}
      {tab === "content" && <>
      <div className="team-bar">
        <Select label="版本" value={String(shown)} onChange={(v) => setVersion(Number(v))}
          options={versions.map((v) => ({ value: String(v.version), label: `第 ${v.version} 版${v.version === it.latest_version ? "（最新）" : ""}`, hint: new Date(v.published_at).toLocaleDateString() }))} />
        {note && <span className="muted small">{note}</span>}
      </div>
      {row?.scan && <ScanResult report={{ findings: row.scan, warning_digest: null }} />}
      {current ? <StoreFiles key={shown} pack={current} /> : <Loading />}
      </>}
      {editing && <EditDialog spaceId={spaceId} item={it} onClose={() => setEditing(false)} onDone={() => { setEditing(false); toast("已保存", undefined, "success"); onChanged(); }} />}
    </Dialog>
  );
}

interface LimitedItem { id: string; name: string; author_name: string; status: string; security: boolean }

function ModerationDialog({ spaceId, onClose }: { spaceId: string; onClose: () => void }) {
  const [items, setItems] = useState<LimitedItem[] | null>(null);
  const load = useCallback(() => api.hub("GET", "/api/store/moderation", undefined, spaceId).then((r) => setItems(r.items ?? []), (e) => { setItems([]); toastError(e); }), [spaceId]);
  useEffect(() => { void load(); }, [load]);
  const act = (f: () => Promise<unknown>) => f().catch(toastError).finally(load);
  return (
    <Dialog title="下架其他项目的条目" onClose={onClose}>
      <p className="muted small">这里列出你没有加入的项目里的专属条目，只有管理员能看到这个入口。你只能看到标题与发布者，可以下架、标记安全问题或恢复；要看正文，请先加入对应项目。每次操作都会通知发布者并写入审计日志。</p>
      {!items ? <Loading /> : !items.length ? <p className="muted">其他项目没有专属条目</p> : (
        <div className="list">
          {items.map((i) => (
            <div key={i.id} className="contact">
              <div className="contact-t"><div className="contact-name"><b>{i.name}</b>{i.status === "removed" && <span className="pill team-pill-danger">{i.security ? "安全问题" : "已下架"}</span>}</div><span className="muted small">{i.author_name}</span></div>
              {i.status === "removed"
                ? <button className="link small" onClick={() => act(() => restoreListing(spaceId, i.id, "restore"))}>恢复</button>
                : <><button className="link small" onClick={() => act(() => takeDown(spaceId, i, false))}>下架</button><button className="link small danger" onClick={() => act(() => takeDown(spaceId, i, true))}>标记安全问题</button></>}
            </div>
          ))}
        </div>
      )}
    </Dialog>
  );
}

export function StoreSection({ spaceId, isAdmin, projects, initialItem }: { spaceId: string; isAdmin: boolean; projects: HubProject[]; initialItem?: string }) {
  const [items, setItems] = useState<StoreItem[] | null>(null);
  const [state, setState] = useState<"ok" | string>("ok");
  const [lacking, setLacking] = useState<HubProgram | null>(null);
  const [features, setFeatures] = useState<string[]>([]);
  const [checking, setChecking] = useState(false);
  const [kind, setKind] = useState("");
  const [view, setView] = useState<"all" | "mine" | "installed">("all");
  const [showAudit, setShowAudit] = useState(false);
  const [scope, setScope] = useState("");
  const [q, setQ] = useState("");
  const [openId, setOpenId] = useState<string | null>(initialItem ?? null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [importing, setImporting] = useState(false);
  const [moderating, setModerating] = useState(false);
  const [revision, setRevision] = useState(0);
  const { list, plugins, error: installError } = useInstalls(spaceId, revision);
  const [preferred, setPreferred] = useState<string>();

  // 同步已安装的共享中心插件是否有管理员标记的 security_flag = 1（发现风险立即停用子进程）
  useEffect(() => {
    if (!plugins.length) return;
    const hubIds = [...new Set(plugins.map((p) => p.hub_item_id).filter((x): x is string => !!x))];
    if (!hubIds.length) return;
    api.hub("POST", "/api/store/updates", { item_ids: hubIds }, spaceId)
      .then((r) => {
        if (Array.isArray(r?.items) && r.items.length) {
          void api.pluginsSyncHubUpdates(spaceId, r.items);
        }
      })
      .catch(() => {});
  }, [spaceId, revision, plugins.length]);
  const load = useCallback(async () => {
    try {
      const all: StoreItem[] = [];
      for (let offset = 0; ;) {
        // 以接口是否真的可用为准；能力列表可能来自中间层缓存，只用来解释原因
        const r = await api.hub("GET", `/api/store/items?offset=${offset}`, undefined, spaceId).catch(async (e) => {
          const health: HubProgram | null = offset ? null : await api.hub("GET", "/api/health", undefined, spaceId).catch(() => null);
          if (!health || health.features?.includes("store")) throw e;
          return { lacking: health };
        });
        if (r.lacking) { setLacking(r.lacking); setState("ok"); return; }
        all.push(...r.items);
        if (!r.has_more) break;
        offset = r.next_offset;
      }
      // 翻页期间排序可能变化，按 ID 去重
      setItems([...new Map(all.map((i) => [i.id, i])).values()]);
      setLacking(null);
      setState("ok");
    } catch (e) {
      setState(errText(e));
    }
  }, [spaceId]);
  useEffect(() => { api.hub("GET", "/api/health", undefined, spaceId).then((h: HubProgram) => setFeatures(h.features ?? []), () => {}); }, [spaceId, revision]);
  const changed = useCallback(() => { setRevision((r) => r + 1); void load(); }, [load]);
  useEffect(() => {
    void load();
    let timer: ReturnType<typeof setTimeout> | undefined;
    const un = onHubEvent((ev) => {
      if (ev.space_id !== spaceId) return;
      if ((ev.kind === "signal" && ["store.updated", "projects.updated"].includes(ev.topic)) || (ev.kind === "stream_status" && ev.mode === "sse")) {
        clearTimeout(timer);
        timer = setTimeout(changed, 150);
      }
    });
    return () => { clearTimeout(timer); un.then((f) => f()); };
  }, [load, changed, spaceId]);

  const scopes = useMemo(() => [...new Map((items ?? []).filter((i) => i.project_id).map((i) => [i.project_id!, i.project_name ?? "未命名项目"])).entries()], [items]);
  const shown = (items ?? []).filter((i) => (view !== "mine" || i.can_edit) && (!kind || i.kind === kind) && (!scope || (scope === "general" ? !i.project_id : i.project_id === scope))
    && (!q.trim() || `${i.name} ${i.summary} ${i.author_name}`.toLowerCase().includes(q.trim().toLowerCase())));

  // 服务器升级后自动恢复，不必重启桌面端
  useEffect(() => {
    if (!lacking) return;
    const again = () => { void load(); };
    window.addEventListener("focus", again);
    const timer = setInterval(again, 60_000);
    return () => { window.removeEventListener("focus", again); clearInterval(timer); };
  }, [lacking, load]);

  if (lacking) {
    const recheck = async () => { setChecking(true); try { await load(); } finally { setChecking(false); } };
    return (
      <div className="empty store-old">
        <Icon name="layers" size={26} className="empty-i" />
        <span>团队中心正在运行的程序还没有共享中心</span>
        <dl className="small">
          <dt>正在运行</dt><dd>{programText(lacking)}</dd>
          <dt>缺少能力</dt><dd>共享中心（store）</dd>
          <dt>已有能力</dt><dd>{lacking.features?.length ? lacking.features.map((f) => FEATURE[f] ?? f).join("、") : "未上报"}</dd>
        </dl>
        <span className="muted small">如果更新面板显示已是最新，通常是代码更新了但容器没有重建。请服务器维护者在部署目录执行 <code>docker compose up -d --build</code>，完成后这里会自动恢复。</span>
        <button className="btn small" disabled={checking} onClick={recheck}>{checking ? "检测中…" : "重新检测"}</button>
      </div>
    );
  }
  return (
    <>
      <div className="team-bar">
        <div className="seg" role="group" aria-label="视图">
          {([["all", "全部条目"], ["mine", "我的上架"], ["installed", "安装记录"]] as const).map(([k, label]) => <button key={k} className={view === k ? "on" : ""} aria-pressed={view === k} onClick={() => setView(k)}>{label}</button>)}
        </div>
        <div className="spacer" />
        <button className="link small" onClick={() => setShowAudit(true)}>审计日志</button>
      </div>
      {showAudit && <AuditDialog spaceId={spaceId} isAdmin={isAdmin} onClose={() => setShowAudit(false)} />}
      {view === "installed" ? (
        <InstallRecords list={list} plugins={plugins} error={installError} items={items} space={spaceId} refresh={changed} open={(id, agent) => { setPreferred(agent); setOpenId(id); }} />
      ) : <>
      <div className="team-bar">
        <div className="seg" role="group" aria-label="类型">
          {[["", "全部"], ["rule", "规则"], ["skill", "技能"], ["mcp", "MCP"], ["plugin", "插件"]].map(([k, label]) => <button key={k} className={kind === k ? "on" : ""} aria-pressed={kind === k} onClick={() => setKind(k)}>{label}</button>)}
        </div>
        <Select label="范围" value={scope} onChange={setScope} options={[{ value: "", label: "全部范围" }, { value: "general", label: "通用" }, ...scopes.map(([value, label]) => ({ value, label }))]} />
        <input className="input store-q" type="search" placeholder="搜索名称、说明或作者" aria-label="搜索条目" value={q} onChange={(e) => setQ(e.target.value)} />
        <div className="spacer" />
        {isAdmin && <button className="link small" title="仅管理员可见：下架你没加入的项目里的违规条目" onClick={() => setModerating(true)}>下架其他项目的条目</button>}
        <button className="btn small primary" onClick={() => setDraft({ mode: "new" })}><Icon name="plus" size={14} />上架</button>
      </div>
      {state !== "ok" && <div className="banner warn"><Icon name="alert" /><span className="banner-t">{state}</span><button className="btn small" onClick={load}>重试</button></div>}
      {!items ? state === "ok" && <Loading /> : !shown.length ? (
        <div className="empty"><Icon name="layers" size={26} className="empty-i" /><span>{view === "mine" && !items.some((i) => i.can_edit) ? "你还没有上架过条目" : items.length ? "没有符合条件的条目" : "还没有共享内容"}</span>
          {!items.length && <span className="muted small">把常用的规则、技能或 MCP 上架，同事可以自己挑选。不会自动安装给任何人。</span>}</div>
      ) : (
        <div className="list">
          {shown.map((i) => (
            <button key={i.id} className="contact store-row" onClick={() => setOpenId(i.id)}>
              <span className="contact-t">
                <span className="contact-name"><b>{i.name}</b><Pills it={i} />
                  {list?.active?.filter((r) => r.item === i.id).map((r) => <span className="pill" key={r.id}>{agentNames([r.agent])} · 已装第 {r.version} 版{r.pinned ? " · 已钉住" : r.version < i.latest_version ? " · 有新版" : ""}</span>)}
                  {plugins.filter((p) => p.hub_item_id === i.id).map((p) => <span className="pill" key={p.slug}>已装插件 v{p.version}{p.hub_version && p.hub_version < i.latest_version ? " · 有新版" : ""}</span>)}</span>
                {i.summary && <span className="store-sum">{i.summary}</span>}
                <span className="muted small">{i.author_name}{i.author_active ? "" : "（已离开）"} · 第 {i.latest_version} 版 · {agentNames(i.agents)} · {timeAgo(i.updated_at)}</span>
              </span>
              <Icon name="chevron" size={13} />
            </button>
          ))}
        </div>
      )}
      </>}
      {openId && !draft && <ItemDialog agents={list?.agents ?? []} preferred={preferred} features={features} key={openId} id={openId} spaceId={spaceId} revision={revision} onClose={() => { setPreferred(undefined); setOpenId(null); }} onChanged={changed} onDraft={setDraft} />}
      {draft && !importing && (
        <StorePublish features={features} key={draft.mode === "import" ? draft.items.length : draft.mode} spaceId={spaceId} projects={projects} draft={draft}
          onClose={() => setDraft(null)} onImport={() => setImporting(true)}
          onDone={(id) => {
            const more = draft.mode === "import" && draft.items.length > 1;
            setDraft(more ? { ...draft, items: draft.items.slice(1) } : null);
            if (id && !more) setOpenId(id);
            if (id) changed();
          }} />
      )}
      {importing && <StoreImport onClose={() => setImporting(false)} onPicked={(list) => { setImporting(false); setDraft({ mode: "import", items: list, total: list.length }); }} />}
      {moderating && <ModerationDialog spaceId={spaceId} onClose={() => { setModerating(false); changed(); }} />}
    </>
  );
}
