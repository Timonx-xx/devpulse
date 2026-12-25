import { useCallback, useEffect, useMemo, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, errText, onHubEvent, timeAgo, type HubProject, type StoreItem, type StoreManifest, type StoreFile, type StoreInspection, type StoreScanReport, type StoreVersion } from "../api";
import { toast, toastError } from "../store";
import { Dialog } from "../components/Dialog";
import { Icon } from "../components/Icon";
import { confirmDialog, promptDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { Loading } from "../components/Status";
import { Overflow } from "../components/Toolbar";

const KIND: Record<string, string> = { rule: "规则", skill: "技能", mcp: "MCP" };
const AGENTS = [["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"]] as const;
const agentNames = (ids: string[] | null) => AGENTS.filter(([id]) => ids?.includes(id)).map(([, n]) => n).join("、");

export const encodeText = (s: string) => {
  let bin = "";
  for (const b of new TextEncoder().encode(s)) bin += String.fromCharCode(b);
  return btoa(bin);
};
/** 非文本文件返回 null。 */
export const decodeText = (b64: string): string | null => {
  try {
    const text = new TextDecoder("utf-8", { fatal: true }).decode(Uint8Array.from(atob(b64), (c) => c.charCodeAt(0)));
    return text.includes("\0") ? null : text;
  } catch {
    return null;
  }
};
/** 团队中心 `/api/health` 里描述程序自身的字段；旧程序没有 schema 与 commit。 */
interface HubProgram { version?: string; schema?: number; commit?: string | null; features?: string[] }
const FEATURE: Record<string, string> = { owner: "超级管理员", audit: "审计日志", store: "共享中心" };
const programText = (p: HubProgram) => [
  `版本 ${p.version ?? "未知"}`,
  p.commit ? `构建 ${p.commit.slice(0, 8)}` : "未上报构建提交",
  p.schema ? `数据库 v${p.schema}` : null,
].filter(Boolean).join(" · ");

const sizeText = (n: number) => (n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${(n / 1024).toFixed(1)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`);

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

/** 文件清单，点开查看全文；脚本单独标出。 */
function FileList({ manifest, files }: { manifest: StoreManifest; files: StoreFile[] }) {
  const [sel, setSel] = useState(manifest.kind === "rule" ? "RULE.md" : "SKILL.md");
  const cur = files.find((f) => f.path === sel);
  const text = useMemo(() => (cur ? decodeText(cur.content) : null), [cur]);
  const scripts = manifest.files.filter((f) => f.script).length;
  return (
    <>
      {scripts > 0 && <div className="banner warn"><Icon name="alert" /><span className="banner-t">包含 {scripts} 个脚本，请逐个查看。脚本标记只作提醒，不代表已通过安全检查。</span></div>}
      <div className="store-files" role="group" aria-label="文件清单">
        {manifest.files.map((f) => (
          <button key={f.path} className={f.path === sel ? "on" : ""} aria-pressed={f.path === sel} onClick={() => setSel(f.path)}>
            <Icon name={f.script ? "terminal" : "file"} size={13} /><span>{f.path}</span>{f.script && <em>脚本</em>}<small>{sizeText(f.size)}</small>
          </button>
        ))}
      </div>
      <pre className="out">{text ?? "非文本文件，无法预览"}</pre>
    </>
  );
}

const isBlocked = (report: StoreScanReport) => report.findings.some((finding) => finding.severity === "block");

function ScanResult({ report }: { report: StoreScanReport }) {
  const blocked = isBlocked(report);
  return (
    <section aria-label="安全扫描结果" className="field">
      <strong>{blocked ? "安全扫描已拦截" : report.findings.length ? "安全扫描有警告" : "安全扫描未发现风险"}</strong>
      {report.findings.length > 0 && (
        <ul>
          {report.findings.map(({ severity, location, code, message }) => (
            <li key={`${location}/${code}`}>{severity === "block" ? "拦截" : "警告"} · {location} · {message}</li>
          ))}
        </ul>
      )}
      {blocked && <span className="muted small">请返回修改，重新扫描后再发布。</span>}
    </section>
  );
}

type PublishInput = { agents: string[]; files: StoreFile[] } & (
  { changelog: string } |
  { name: string; summary: string; kind: string; project_id: string | null; slug: string | null; forked_from: string | null }
);

type Draft = { mode: "new" } | { mode: "version" | "fork"; item: StoreItem; files: StoreFile[]; agents: string[] };

function PublishDialog({ spaceId, projects, draft, onClose, onDone }: {
  spaceId: string; projects: HubProject[]; draft: Draft; onClose: () => void; onDone: (id: string) => void;
}) {
  const base = draft.mode === "new" ? null : draft;
  const update = draft.mode === "version";
  const [kind, setKind] = useState<string>(base?.item.kind ?? "rule");
  const [name, setName] = useState(base?.item.name ?? "");
  const [summary, setSummary] = useState(base?.item.summary ?? "");
  const [agents, setAgents] = useState<string[]>(base?.agents ?? AGENTS.map(([id]) => id));
  // 首次上架不预选范围：公开后收不回
  const [scope, setScope] = useState("");
  const [slug, setSlug] = useState(base?.item.kind === "skill" ? base.item.slug : "");
  const [changelog, setChangelog] = useState("");
  const [body, setBody] = useState(base?.item.kind === "rule" ? decodeText(base.files[0]?.content ?? "") ?? "" : "");
  const [skill, setSkill] = useState<StoreFile[]>(base?.item.kind === "skill" ? base.files : []);
  const [preview, setPreview] = useState<(StoreInspection & { input: PublishInput }) | null>(null);
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const mine = projects.filter((p) => p.is_member && !p.archived_at);
  const files = (): StoreFile[] => kind === "rule"
    ? [{ path: "RULE.md", content: encodeText(body) }]
    : skill.map(({ path, content, exec, script }) => ({ path, content, exec: !!(exec ?? script) }));
  const ready = agents.length > 0 && (kind === "rule" ? !!body.trim() : skill.length > 0) && (update || (!!name.trim() && !!scope && (kind !== "skill" || !!slug.trim())));
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try { await f(); } catch (e) { setError(errText(e)); } finally { setBusy(false); }
  };
  const pick = () => run(async () => {
    const dir = await open({ directory: true, multiple: false, title: "选择技能目录" });
    if (!dir || Array.isArray(dir)) return;
    const got = await api.storeReadSkill(dir);
    setSkill(got.files);
    if (!update) {
      if (!name) setName(got.name);
      if (!slug) setSlug(got.name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "").slice(0, 64));
    }
  });
  const check = () => run(async () => {
    const pack = { agents, files: files() };
    const input: PublishInput = update ? { ...pack, changelog } : {
      ...pack, kind, name: name.trim(), summary, project_id: scope === "general" ? null : scope,
      slug: kind === "skill" ? slug.trim() : null, forked_from: base?.item.id ?? null,
    };
    const metadata = "changelog" in input
      ? { changelog: input.changelog }
      : { name: input.name, summary: input.summary, slug: input.slug ?? "" };
    const inspection = await api.storeCheck(kind, agents, pack.files, metadata);
    setConfirmed(false);
    setPreview({ ...inspection, input });
  });
  const blocked = preview && isBlocked(preview.report);
  const publish = () => {
    if (!preview || blocked || (preview.report.warning_digest && !confirmed) || busy) return;
    void run(async () => {
      const body = {
        ...preview.input,
        ...(preview.report.warning_digest && { warning_digest: preview.report.warning_digest }),
      };
      if (update) {
        const r = await api.hub("POST", `/api/store/items/${base!.item.id}/versions`, body, spaceId);
        toast("已发布新版本", `${base!.item.name} 第 ${r.version} 版`, "success");
        return onDone(base!.item.id);
      }
      const r = await api.hub("POST", "/api/store/items", body, spaceId);
      toast("已上架", r.item.name, "success");
      onDone(r.item.id);
    });
  };
  const title = update ? `发布新版本 · ${base!.item.name}` : draft.mode === "fork" ? `另存为新条目 · 来自 ${base!.item.author_name}` : "上架到共享中心";
  const visibility = preview && "project_id" in preview.input ? preview.input.project_id : null;
  const scopeText = visibility ? `仅「${mine.find((p) => p.id === visibility)?.name}」成员可见` : "全团队可见";
  return (
    <Dialog title={title} wide onClose={() => { if (!busy) onClose(); }} actions={preview ? (
      <>
        <button className="btn" disabled={busy} onClick={() => setPreview(null)}>返回修改</button>
        <button className="btn primary" disabled={busy || !!blocked || (!!preview.report.warning_digest && !confirmed)} onClick={publish}>确认发布</button>
      </>
    ) : (
      <>
        <button className="btn" disabled={busy} onClick={onClose}>取消</button>
        <button className="btn primary" disabled={!ready || busy} onClick={check}>{busy ? "处理中…" : "预览"}</button>
      </>
    )}>
      {error && <div className="banner warn" role="alert"><Icon name="alert" /><span className="banner-t">{error}</span></div>}
      {preview ? (
        <>
          <ScanResult report={preview.report} />
          {!blocked && (
            <>
              <p>{"name" in preview.input ? `「${preview.input.name}」发布后${scopeText}，范围不能再改。` : "发布后内容不能修改。"}适用 {agentNames(preview.manifest.agents)}。</p>
              <FileList manifest={preview.manifest} files={preview.input.files} />
              {preview.report.warning_digest && (
                <label className="small">
                  <input type="checkbox" checked={confirmed} disabled={busy} onChange={(e) => setConfirmed(e.target.checked)} />
                  我已阅读安全警告，确认继续发布
                </label>
              )}
            </>
          )}
        </>
      ) : (
        <>
          {!base && (
            <div className="seg" role="group" aria-label="类型">
              {["rule", "skill"].map((k) => <button key={k} className={kind === k ? "on" : ""} aria-pressed={kind === k} onClick={() => setKind(k)}>{KIND[k]}</button>)}
            </div>
          )}
          {!update && (
            <>
              <label className="field"><span>名称</span><input className="input block" maxLength={64} value={name} onChange={(e) => setName(e.target.value)} /></label>
              <label className="field"><span>一句话说明</span><input className="input block" maxLength={200} value={summary} onChange={(e) => setSummary(e.target.value)} /></label>
              <div className="field"><span>谁能看到（发布后不能改）</span>
                <Select label="范围" block value={scope} placeholder="请选择范围" onChange={setScope}
                  options={[{ value: "general", label: "通用", hint: "全团队可见" }, ...mine.map((p) => ({ value: p.id, label: p.name, hint: "仅该项目成员可见" }))]} />
              </div>
            </>
          )}
          <div className="field"><span>适用 Agent</span>
            <div className="team-chips">
              {AGENTS.map(([id, label]) => {
                const on = agents.includes(id);
                return <button key={id} type="button" className={"team-chip" + (on ? " on" : "")} aria-pressed={on}
                  onClick={() => setAgents((a) => (on ? a.filter((x) => x !== id) : [...a, id]))}>{on ? "✓ " : ""}{label}</button>;
              })}
            </div>
          </div>
          {kind === "rule" ? (
            <label className="field"><span>规则正文（Markdown）</span><textarea className="input" rows={12} value={body} onChange={(e) => setBody(e.target.value)} /></label>
          ) : (
            <>
              <div className="field"><span>技能目录（需包含 SKILL.md）</span>
                <div className="team-bar">
                  <button type="button" className="btn small" disabled={busy} onClick={pick}><Icon name="folder" size={14} />{skill.length ? "重新选择" : "选择目录"}</button>
                  {skill.length > 0 && <span className="muted small">共 {skill.length} 个文件</span>}
                </div>
              </div>
              {!update && <label className="field"><span>技能标识（小写字母、数字、短横线，安装后用作目录名）</span><input className="input block" maxLength={64} value={slug} onChange={(e) => setSlug(e.target.value)} /></label>}
            </>
          )}
          {update && <label className="field"><span>版本说明</span><input className="input block" maxLength={500} value={changelog} onChange={(e) => setChangelog(e.target.value)} /></label>}
        </>
      )}
    </Dialog>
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

function ItemDialog({ id, spaceId, revision, onClose, onChanged, onDraft }: {
  id: string; spaceId: string; revision: number; onClose: () => void; onChanged: () => void; onDraft: (d: Draft) => void;
}) {
  const [data, setData] = useState<{ item: StoreItem; versions: StoreVersion[] } | null>(null);
  const [version, setVersion] = useState<number | null>(null);
  const [content, setContent] = useState<{ version: number; manifest: StoreManifest; files: StoreFile[] } | null>(null);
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
  const draft = (mode: "version" | "fork") => current && onDraft({ mode, item: it, files: current.files, agents: current.manifest.agents });
  const listed = it.status === "listed";
  const note = versions.find((v) => v.version === shown)?.changelog;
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
        {it.can_edit && listed && <button className="btn primary" disabled={!current} onClick={() => draft("version")}>发布新版本</button>}
      </>
    }>
      <div className="contact-name"><Pills it={it} /></div>
      {it.status_reason && <div className="banner warn"><Icon name="alert" /><span className="banner-t">下架理由：{it.status_reason}</span></div>}
      {it.summary && <p>{it.summary}</p>}
      <p className="muted small">
        {it.author_name}{it.author_active ? "" : "（已离开，无人维护）"} · 适用 {agentNames(it.agents)} · 更新于 {timeAgo(it.updated_at)}
        {it.forked_credit && ` · 另存自 ${it.forked_credit}`}
      </p>
      <div className="team-bar">
        <Select label="版本" value={String(shown)} onChange={(v) => setVersion(Number(v))}
          options={versions.map((v) => ({ value: String(v.version), label: `第 ${v.version} 版${v.version === it.latest_version ? "（最新）" : ""}`, hint: new Date(v.published_at).toLocaleDateString() }))} />
        {note && <span className="muted small">{note}</span>}
      </div>
      {current ? <FileList key={shown} manifest={current.manifest} files={current.files} /> : <Loading />}
      <p className="muted small">当前版本可浏览与上架，安装功能将在后续版本提供。</p>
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
    <Dialog title="未加入项目的条目" onClose={onClose}>
      <p className="muted small">这里只显示标题与发布者，用于下架违规内容。需要查看正文时，请先加入对应项目。</p>
      {!items ? <Loading /> : !items.length ? <p className="muted">没有这类条目</p> : (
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
  const [checking, setChecking] = useState(false);
  const [kind, setKind] = useState("");
  const [scope, setScope] = useState("");
  const [q, setQ] = useState("");
  const [openId, setOpenId] = useState<string | null>(initialItem ?? null);
  const [draft, setDraft] = useState<Draft | null>(null);
  const [moderating, setModerating] = useState(false);
  const [revision, setRevision] = useState(0);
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
  const shown = (items ?? []).filter((i) => (!kind || i.kind === kind) && (!scope || (scope === "general" ? !i.project_id : i.project_id === scope))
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
        <div className="seg" role="group" aria-label="类型">
          {[["", "全部"], ["rule", "规则"], ["skill", "技能"]].map(([k, label]) => <button key={k} className={kind === k ? "on" : ""} aria-pressed={kind === k} onClick={() => setKind(k)}>{label}</button>)}
        </div>
        <Select label="范围" value={scope} onChange={setScope} options={[{ value: "", label: "全部范围" }, { value: "general", label: "通用" }, ...scopes.map(([value, label]) => ({ value, label }))]} />
        <input className="input store-q" type="search" placeholder="搜索名称、说明或作者" aria-label="搜索条目" value={q} onChange={(e) => setQ(e.target.value)} />
        <div className="spacer" />
        {isAdmin && <button className="link small" onClick={() => setModerating(true)}>未加入项目的条目</button>}
        <button className="btn small primary" onClick={() => setDraft({ mode: "new" })}><Icon name="plus" size={14} />上架</button>
      </div>
      {state !== "ok" && <div className="banner warn"><Icon name="alert" /><span className="banner-t">{state}</span><button className="btn small" onClick={load}>重试</button></div>}
      {!items ? state === "ok" && <Loading /> : !shown.length ? (
        <div className="empty"><Icon name="layers" size={26} className="empty-i" /><span>{items.length ? "没有符合条件的条目" : "还没有共享内容"}</span>
          {!items.length && <span className="muted small">把常用的规则或技能上架，同事可以自己挑选。不会自动安装给任何人。</span>}</div>
      ) : (
        <div className="list">
          {shown.map((i) => (
            <button key={i.id} className="contact store-row" onClick={() => setOpenId(i.id)}>
              <span className="contact-t">
                <span className="contact-name"><b>{i.name}</b><Pills it={i} /></span>
                {i.summary && <span className="store-sum">{i.summary}</span>}
                <span className="muted small">{i.author_name}{i.author_active ? "" : "（已离开）"} · 第 {i.latest_version} 版 · {agentNames(i.agents)} · {timeAgo(i.updated_at)}</span>
              </span>
              <Icon name="chevron" size={13} />
            </button>
          ))}
        </div>
      )}
      {openId && !draft && <ItemDialog key={openId} id={openId} spaceId={spaceId} revision={revision} onClose={() => setOpenId(null)} onChanged={changed} onDraft={setDraft} />}
      {draft && <PublishDialog spaceId={spaceId} projects={projects} draft={draft} onClose={() => setDraft(null)} onDone={(id) => { setDraft(null); setOpenId(id); changed(); }} />}
      {moderating && <ModerationDialog spaceId={spaceId} onClose={() => { setModerating(false); changed(); }} />}
    </>
  );
}
