import { useState, useEffect } from "react";
import { api, errText, type StoreItem, type StoreScanReport, type StoreVersion } from "../api";
import { AGENTS, agentNames, KIND, type StorePack } from "../storePkg";
import { toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { DiffView } from "./DiffView";
import { Select } from "./Select";
import { lineDiff } from "../textDiff";
import { StoreFiles } from "./StoreFiles";
import { ScanResult } from "./StoreScanResult";
import { confirmDialog } from "./Modals";

interface Installed {
  id: string; item: string; agent: string; name: string; version: number; pinned: boolean; kind: string; path: string;
}
interface Registry {
  agents: string[];
  active: Installed[];
  history: (Installed & { at: number; action: string })[];
}
interface Preview {
  token: string; report: StoreScanReport; target: string; warnings: string[];
  before?: string; after?: string; old: Installed | null;
}
export function useInstalls(space: string, revision: number) {
  const [list, setList] = useState<Registry>();
  const [error, setError] = useState("");
  useEffect(() => {
    let live = true;
    api.storeInstall<Registry>({ action: "list", space }).then((r) => {
      if (live) { setList(r); setError(""); }
    }, (e) => live && setError(errText(e)));
    return () => { live = false; };
  }, [space, revision]);
  return { list, error };
}

export function InstallDialog({ item, row, pack, space, agents, close, done, preferred }: {
  item: StoreItem; row: StoreVersion; pack: StorePack; space: string; agents: string[];
  close: () => void; done: () => void; preferred?: string;
}) {
  const options = AGENTS.filter(([id]) => agents.includes(id)).map(([value, label]) => ({ value, label }));
  const defaultAgent = preferred ?? options.find((o) => pack.manifest.agents.includes(o.value))?.value ?? options[0]?.value ?? "";
  const [agent, setAgent] = useState(defaultAgent);
  useEffect(() => {
    if ((!agent || !options.some((o) => o.value === agent)) && defaultAgent) {
      setAgent(defaultAgent);
    }
  }, [agent, defaultAgent, agents]);
  const [preview, setPreview] = useState<Preview>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [values, setValues] = useState<Record<string, string>>({});
  const [pinned, setPinned] = useState(false);
  const [ack, setAck] = useState(false);
  const m = pack.manifest.mcp;
  const variables = m ? [...m.env, ...m.headers] : [];
  const historical = row.version < item.latest_version;
  const pkg = {
    agent, space, item: item.id, project: item.project_id, version: row.version, latest: item.latest_version,
    digest: row.digest, manifest: pack.manifest,
    metadata: { name: item.name, summary: item.summary, slug: item.slug, changelog: row.changelog },
    files: pack.files.map(({ path, content, script, exec }) => ({ path, content, exec: script ?? exec ?? false })),
  };
  useEffect(() => {
    let live = true;
    setError(""); setPreview(undefined); setValues({}); setAck(false);
    if (agent) api.storeInstall<Preview>({ action: "preview", package: pkg }).then((r) => {
      if (live) { setPreview(r); setPinned(!!r.old?.pinned); }
    }, (e) => live && setError(errText(e)));
    return () => { live = false; };
  }, [agent, item, row, pack, space]);
  const risky = !!m || pack.manifest.files.some((f) => f.script) || !!preview?.warnings.length || !!preview?.report.findings.length;
  const submit = async () => {
    if (!preview || busy) return;
    setBusy(true);
    try {
      // 发往 Hub 的读取请求与凭据严格分离，重查可见性和版本摘要。
      const fresh: { item: StoreItem; versions: StoreVersion[] } = await api.hub("GET", "/api/store/items/" + item.id, undefined, space);
      if (fresh.item.status !== "listed" || fresh.item.security || fresh.item.updated_at !== item.updated_at ||
          fresh.item.latest_version !== item.latest_version || !fresh.versions.some((r) => r.version === row.version && r.digest === row.digest))
        throw new Error("条目状态已变化，请重新打开预览");
      await api.storeInstall({ action: "apply", package: pkg, token: preview.token, pinned: pinned || historical, values });
      setValues({});
      toast(preview.old ? "已更新" : "已安装", item.name + " · " + agentNames([agent]), "success");
      done();
    } catch (e) { setError(errText(e)); } finally { setBusy(false); }
  };
  return <Dialog wide title={"安装预览 · " + item.name + " · 第 " + row.version + " 版"} onClose={() => !busy && close()} actions={<>
    <button className="btn" disabled={busy} onClick={close}>取消</button>
    <button className="btn primary" disabled={busy || !preview || (risky && !ack) || variables.some((v) => v.required && !values[v.key]?.trim())}
      onClick={submit}>{preview?.old ? "确认更新" : "确认安装"}</button>
  </>}>
    {!options.length ? <p role="alert">请先在设置中启用目标 Agent。</p> : <div className="team-bar">
      <Select label="安装到" value={agent} options={options} onChange={(id) => { if (!busy) setAgent(id); }} />
      <label><input type="checkbox" disabled={busy || historical} checked={historical || pinned} onChange={(e) => setPinned(e.target.checked)} /> 钉住此版本</label>
      <span className="small muted">{historical ? "安装旧版会自动钉住" : "新版本只提示，不自动安装"}</span>
    </div>}
    {error && <p role="alert">{error}</p>}
    {preview && <>
      <p className="small">{preview.old && "替换第 " + preview.old.version + " 版 · "}{preview.target}</p>
      {preview.warnings.map((w) => <p className="banner warn" key={w}>{w}</p>)}
      <ScanResult report={preview.report} />
      {item.kind === "rule" ? <div className="store-diff"><DiffView diff={lineDiff(preview.before ?? "", preview.after ?? "") || "规则内容未变化"} /></div>
        : <StoreFiles pack={pack} />}
      {m && <>
        <p className="small">只保存到本机系统凭据库。使用时交给此 MCP。参数和网址中的变量可能出现在进程参数或服务日志中。更新时请重新填写。</p>
        {variables.map((v) => <label key={v.key} className="field"><span>{m.headers.includes(v) ? "请求头" : "环境变量"} · {v.key}{v.required ? "（必填）" : ""} {v.note}</span>
          <input type="password" autoComplete="new-password" disabled={busy} className="input block" value={values[v.key] ?? ""}
            onChange={(e) => setValues({ ...values, [v.key]: e.target.value })} /></label>)}
      </>}
      {risky && <label className="small"><input type="checkbox" checked={ack} onChange={(e) => setAck(e.target.checked)} /> 我已核对风险。安装时不执行脚本或命令，后续调用可能以我的权限运行。</label>}
    </>}
  </Dialog>;
}

export function InstallRecords({ space, list, error, items, open, refresh }: {
  space: string; list?: Registry; error: string; items: StoreItem[] | null; open: (id: string, agent: string) => void; refresh: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const change = async (r: Installed, action: "pin" | "remove") => {
    if (action === "remove" && !await confirmDialog("卸载「" + r.name + "」", <p>{r.path || agentNames([r.agent])} · 仅移除本次安装的内容和对应凭据。若本机文件已改动，将停止卸载。</p>, { okText: "确认卸载" })) return;
    setBusy(true);
    try {
      await api.storeInstall({ action, space, id: r.id, pinned: !r.pinned });
      refresh();
    } catch (e) { toastError(e); } finally { setBusy(false); }
  };
  if (error) return <p role="alert">{error}</p>;
  return <>
    <p className="muted small">记录只保存在本机，不上传，也不统计安装人数。更新前会重新预览。</p>
    {!list?.active?.length ? <p className="muted">还没有已安装的条目</p> : list.active.map((r) => {
      const item = items?.find((i) => i.id === r.item);
      const unavailable = items && (!item || item.status !== "listed" || item.security);
      const update = item && !r.pinned && item.latest_version > r.version;
      return <div className="contact" key={r.id}>
        <div className="contact-t"><div className="contact-name"><b>{r.name}</b><span className="pill">{KIND[r.kind]}</span>
          {unavailable ? <span className="pill team-pill-danger">{item?.security ? "存在安全问题，建议卸载" : "已下架或不可见"}</span>
            : update && <span className="pill team-st-warn">有新版 · 第 {item.latest_version} 版</span>}</div>
          <span className="small muted">{agentNames([r.agent])} · 第 {r.version} 版{r.pinned && " · 已钉住"} · {r.path || "DevPulse"}</span></div>
        {item && !unavailable && <button className="btn small" onClick={() => open(r.item, r.agent)}>{update ? "查看更新" : "查看版本"}</button>}
        <button className="link small" disabled={busy} onClick={() => change(r, "pin")}>{r.pinned ? "取消钉住" : "钉住"}</button>
        <button className="link small danger" disabled={busy} onClick={() => change(r, "remove")}>卸载</button>
      </div>;
    })}
    {!!list?.history?.length && <><h4>本机操作历史</h4>{list.history.map((r, i) => <p className="small" key={i}>{new Date(r.at).toLocaleString()} · {r.action} · {r.name} · 第 {r.version} 版 · {agentNames([r.agent])}</p>)}</>}
  </>;
}
