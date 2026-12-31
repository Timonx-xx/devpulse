import { useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, errText, type HubProject, type StoreFile, type StoreInspection, type StoreMcp, type StoreItem } from "../api";
import { toast } from "../store";
import { StoreMcpForm } from "./StoreMcpForm";
import { AGENTS, legacyAgents, EMPTY_MCP, KIND, agentNames, decodeText, encodeText, slugOf, type ImportItem, type StorePack } from "../storePkg";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Select } from "./Select";
import { StoreMcpImport } from "./StoreMcp";
import { StoreFiles } from "./StoreFiles";
import { ScanResult, isBlocked } from "./StoreScanResult";

/** `base` 为预览时对比的内容：发新版本时是最新版，另存时是来源版本。 */
export type Draft = { mode: "new" } | { mode: "import"; items: ImportItem[]; total: number } | { mode: "version" | "fork"; item: StoreItem; pack: StorePack; base: StorePack };

type PublishInput = { agents: string[]; files: StoreFile[]; mcp?: StoreMcp } & (
  { changelog: string } |
  { name: string; summary: string; kind: string; project_id: string | null; slug: string | null; forked_from: string | null }
);

export function StorePublish({ spaceId, features, projects, draft, onClose, onDone, onImport }: {
  spaceId: string; features: string[]; projects: HubProject[]; draft: Draft; onClose: () => void; onDone: (id: string | null) => void; onImport: () => void;
}) {
  const from = draft.mode === "version" || draft.mode === "fork" ? draft : null;
  const local = draft.mode === "import" ? draft.items[0] : null;
  const rest = draft.mode === "import" ? draft.items.length - 1 : 0;
  const update = draft.mode === "version";
  const [kind, setKind] = useState<string>(from?.item.kind ?? local?.kind ?? "rule");
  const [name, setName] = useState(from?.item.name ?? local?.name.slice(0, 64) ?? "");
  const [summary, setSummary] = useState(from?.item.summary ?? local?.summary.slice(0, 200) ?? "");
  const [agents, setAgents] = useState<string[]>(from?.pack.manifest.agents ?? local?.agents.filter((id) => features.includes("store_layouts") || legacyAgents.includes(id)) ?? legacyAgents);
  // 首次上架不预选范围：公开后收不回
  const [scope, setScope] = useState("");
  const [slug, setSlug] = useState(from && (from.item.kind === "skill" || from.item.kind === "plugin") ? from.item.slug : local ? slugOf(local.name) : "");
  const [changelog, setChangelog] = useState("");
  const seed = from?.pack.files ?? local?.files ?? [];
  const [body, setBody] = useState(kind === "rule" ? decodeText(seed[0]?.content ?? "") ?? "" : "");
  const [skill, setSkill] = useState<StoreFile[]>(kind === "skill" || kind === "plugin" ? seed : []);
  const [mcp, setMcp] = useState<StoreMcp>(from?.pack.manifest.mcp ?? local?.mcp ?? EMPTY_MCP);
  const [preview, setPreview] = useState<(StoreInspection & { input: PublishInput }) | null>(null);
  const [confirmed, setConfirmed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const mine = projects.filter((p) => p.is_member && !p.archived_at);
  const noMcp = kind === "mcp" && !features.includes("store_mcp");
  const noPlugin = kind === "plugin" && !features.includes("store_plugins");
  const effectiveAgents = kind === "plugin" ? ["all"] : agents;
  const files = (): StoreFile[] => kind === "mcp" ? [] : kind === "rule"
    ? [{ path: "RULE.md", content: encodeText(body) }]
    : skill.map(({ path, content, exec, script }) => ({ path, content, exec: !!(exec ?? script) }));
  const lacking = [
    !update && !name.trim() && "名称",
    !update && !scope && "谁能看到",
    kind !== "plugin" && !agents.length && "适用 Agent",
    kind === "rule" && !body.trim() && "规则正文",
    kind === "mcp" && !(mcp.transport === "http" ? mcp.url : mcp.command).trim() && (mcp.transport === "http" ? "地址" : "启动命令"),
    kind === "skill" && !skill.length && "技能目录",
    kind === "skill" && !update && !slug.trim() && "技能标识",
    kind === "plugin" && !skill.length && ".mpkg 插件包",
    kind === "plugin" && !update && !slug.trim() && "插件标识",
  ].filter(Boolean);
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
      if (!slug) setSlug(slugOf(got.name));
    }
  });
  const pickPlugin = () => run(async () => {
    const file = await open({ multiple: false, title: "选择已签名的 .mpkg 插件包", filters: [{ name: "Miaomo Plugin", extensions: ["mpkg"] }] });
    if (!file || Array.isArray(file)) return;
    const got = await api.pluginsReadMpkgForStore(file);
    setSkill(got.files);
    if (!update) {
      if (!name) setName(got.name);
      if (!summary && got.summary) setSummary(got.summary);
      setSlug(got.slug);
    }
  });
  const check = () => run(async () => {
    const pack = { agents: effectiveAgents, files: files(), ...(kind === "mcp" && { mcp }) };
    const input: PublishInput = update ? { ...pack, changelog } : {
      ...pack, kind, name: name.trim(), summary, project_id: scope === "general" ? null : scope,
      slug: kind === "skill" || kind === "plugin" ? slug.trim() : null, forked_from: from?.item.id ?? null,
    };
    const metadata = "changelog" in input
      ? { changelog: input.changelog }
      : { name: input.name, summary: input.summary, slug: input.slug ?? "" };
    const inspection = await api.storeCheck(kind, effectiveAgents, pack.files, metadata, pack.mcp ?? null);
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
        const r = await api.hub("POST", `/api/store/items/${from!.item.id}/versions`, body, spaceId);
        toast("已发布新版本", `${from!.item.name} 第 ${r.version} 版`, "success");
        return onDone(from!.item.id);
      }
      const r = await api.hub("POST", "/api/store/items", body, spaceId);
      toast("已上架", r.item.name, "success");
      onDone(r.item.id);
    });
  };
  const title = update ? `发布新版本 · ${from!.item.name}` : draft.mode === "fork" ? `另存为新条目 · 来自 ${from!.item.author_name}` : draft.mode === "import" && draft.total > 1 ? `上架到共享中心 · 第 ${draft.total - rest} / ${draft.total} 项` : "上架到共享中心";
  const visibility = preview && "project_id" in preview.input ? preview.input.project_id : null;
  const scopeText = visibility ? `仅「${mine.find((p) => p.id === visibility)?.name}」成员可见` : "全团队可见";
  return (
    <Dialog title={title} wide onClose={() => { if (!busy) onClose(); }} actions={preview ? (
      <>
        <button className="btn" disabled={busy} onClick={() => setPreview(null)}>返回修改</button>
        <button className="btn primary" disabled={busy || !!blocked || (!!preview.report.warning_digest && !confirmed)} onClick={publish}>{busy ? "发布中…" : "确认发布"}</button>
      </>
    ) : (
      <>
        {lacking.length > 0 && <span className="muted small store-lack">还需填写：{lacking.join("、")}</span>}
        <button className="btn" disabled={busy} onClick={onClose}>{rest ? "全部取消" : "取消"}</button>
        {rest > 0 && <button className="btn" disabled={busy} onClick={() => onDone(null)}>跳过此项</button>}
        <button className="btn primary" disabled={!!lacking.length || busy || noMcp || noPlugin} onClick={check}>{busy ? "处理中…" : "预览"}</button>
      </>
    )}>
      <ol className="store-steps" aria-label="步骤">
        <li className={preview ? "" : "on"} aria-current={preview ? undefined : "step"}>填写内容</li>
        <li className={preview ? "on" : ""} aria-current={preview ? "step" : undefined}>预览并确认</li>
      </ol>
      {error && <div className="banner warn" role="alert"><Icon name="alert" /><span className="banner-t">{error}</span></div>}
      {noMcp && <div className="banner warn"><Icon name="alert" /><span className="banner-t">团队中心版本较旧，还不支持 MCP 条目。请先由服务器维护者升级团队中心。</span></div>}
      {noPlugin && <div className="banner warn"><Icon name="alert" /><span className="banner-t">团队中心版本较旧（需 Schema v11+），还不支持标准插件条目。请先由服务器维护者升级团队中心。</span></div>}
      {preview ? (
        <>
          <ScanResult report={preview.report} />
          {!blocked && (
            <>
              <dl className="store-facts">
                <dt>条目</dt><dd>{"name" in preview.input ? preview.input.name : from!.item.name}（{KIND[preview.manifest.kind]}）</dd>
                <dt>谁能看到</dt><dd>{update ? "与现有版本相同" : `${scopeText}，发布后不能改`}</dd>
                <dt>适用 Agent</dt><dd>{agentNames(preview.manifest.agents)}</dd>
                {"changelog" in preview.input && preview.input.changelog.trim() && <><dt>版本说明</dt><dd>{preview.input.changelog.trim()}</dd></>}
                {"summary" in preview.input && preview.input.summary.trim() && <><dt>说明</dt><dd>{preview.input.summary.trim()}</dd></>}
              </dl>
              {from && <p className="muted small">{update ? `与第 ${from.item.latest_version} 版的差异` : "与来源条目的差异"}</p>}
              <StoreFiles pack={{ manifest: preview.manifest, files: preview.input.files }} base={from?.base} />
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
        <div className="store-form" inert={busy}>
          <div>
            {draft.mode === "new" && (
              <div className="store-src">
                <button type="button" className="btn small" onClick={onImport}><Icon name="folder" size={14} />从本机导入…</button>
                <span className="muted small">或在下面手动填写</span>
              </div>
            )}
            {local && <p className="muted small">导入自 {local.path}，路径不会上传。可以修改后再发布，本机文件不变。</p>}
            {draft.mode === "new" && (
              <div className="seg" role="group" aria-label="类型">
                {["rule", "skill", "mcp", "plugin"].map((k) => <button key={k} className={kind === k ? "on" : ""} aria-pressed={kind === k} onClick={() => { setKind(k); if (k === "plugin" || kind === "plugin") setSkill([]); }}>{KIND[k]}</button>)}
              </div>
            )}
            {!update && (
              <>
                <label className="field"><span>名称</span><input className="input block" maxLength={64} value={name} onChange={(e) => setName(e.target.value)} /></label>
                <label className="field"><span>一句话说明（选填）</span><input className="input block" maxLength={200} value={summary} onChange={(e) => setSummary(e.target.value)} /></label>
                <div className="field"><span>谁能看到（发布后不能改）</span>
                  <Select label="范围" block value={scope} placeholder="请选择范围" onChange={setScope}
                    options={[{ value: "general", label: "通用", hint: "全团队可见" }, ...mine.map((p) => ({ value: p.id, label: p.name, hint: "仅该项目成员可见" }))]} />
                </div>
              </>
            )}
            {kind !== "plugin" && <div className="field"><span>适用 Agent</span>
              {!features.includes("store_layouts") && <span className="muted small">升级团队中心后可选择更多产品。</span>}
              <div className="team-chips">
                {AGENTS.filter(([id]) => features.includes("store_layouts") || legacyAgents.includes(id) || agents.includes(id)).map(([id, label]) => {
                  const on = agents.includes(id);
                  return <button key={id} type="button" className={"team-chip" + (on ? " on" : "")} aria-pressed={on}
                    onClick={() => setAgents((a) => (on ? a.filter((x) => x !== id) : [...a, id]))}>{on ? "✓ " : ""}{label}</button>;
                })}
              </div>
            </div>}
            {update && <label className="field"><span>版本说明（选填）</span><input className="input block" maxLength={500} placeholder="这一版改了什么" value={changelog} onChange={(e) => setChangelog(e.target.value)} /></label>}
          </div>
          <div>
            {kind === "mcp" ? (
              <><StoreMcpImport onChange={setMcp} run={run} onName={(n) => { if (!update && !name.trim()) setName(n); }} /><StoreMcpForm value={mcp} onChange={setMcp} /></>
            ) : kind === "rule" ? (
              <label className="field"><span>规则正文（Markdown）</span><textarea className="input" rows={16} value={body} onChange={(e) => setBody(e.target.value)} /></label>
            ) : kind === "plugin" ? (
              <>
                <div className="field"><span>标准插件包（需经 miaomo-plugin pack --sign 签名的 .mpkg）</span>
                  <div className="team-bar">
                    <button type="button" className="btn small" disabled={busy} onClick={pickPlugin}><Icon name="folder" size={14} />{skill.length ? "重新选择 .mpkg" : "选择 .mpkg 文件"}</button>
                    {skill.length > 0 && <span className="muted small">共 {skill.length} 个文件（含 SIGNATURE.json）</span>}
                  </div>
                  {skill.length > 0 && <ul className="store-picked">{skill.map((f) => <li key={f.path}>{f.path}</li>)}</ul>}
                </div>
                {!update && <label className="field"><span>插件标识（来自 plugin.toml 的 slug）</span><input className="input block" readOnly value={slug} /></label>}
              </>
            ) : (
              <>
                <div className="field"><span>技能目录（需包含 SKILL.md）</span>
                  <div className="team-bar">
                    <button type="button" className="btn small" disabled={busy} onClick={pick}><Icon name="folder" size={14} />{skill.length ? "重新选择" : "选择目录"}</button>
                    {skill.length > 0 && <span className="muted small">共 {skill.length} 个文件</span>}
                  </div>
                  {skill.length > 0 && <ul className="store-picked">{skill.map((f) => <li key={f.path}>{f.path}</li>)}</ul>}
                </div>
                {!update && <label className="field"><span>技能标识（小写字母、数字、短横线，安装后用作目录名）</span><input className="input block" maxLength={64} value={slug} onChange={(e) => setSlug(e.target.value)} /></label>}
              </>
            )}
          </div>
        </div>
      )}
    </Dialog>
  );
}
