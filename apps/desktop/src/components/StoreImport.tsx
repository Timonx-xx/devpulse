import { useEffect, useMemo, useState } from "react";
import { api, errText, type ProjectView, type StoreLocalItem } from "../api";
import { AGENTS, KIND, agentNames, sizeText, type ImportItem } from "../storePkg";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Select } from "./Select";
import { Loading } from "./Status";

const SOURCE: Record<string, string> = { project: "项目目录", user: "用户目录" };

/** 扫描本机 Agent 目录，勾选后逐条进入上架表单。只读，不改动任何文件。 */
export function StoreImport({ onClose, onPicked }: { onClose: () => void; onPicked: (items: ImportItem[]) => void }) {
  const [projects, setProjects] = useState<ProjectView[]>([]);
  const [project, setProject] = useState("");
  const [items, setItems] = useState<StoreLocalItem[] | null>(null);
  const [picked, setPicked] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => { api.listProjects().then((l) => setProjects(l.filter((p) => p.local_path)), () => {}); }, []);
  useEffect(() => {
    let live = true;
    setItems(null);
    setPicked([]);
    setError(null);
    api.storeLocalList(project || null).then((r) => live && setItems(r), (e) => { if (live) { setItems([]); setError(errText(e)); } });
    return () => { live = false; };
  }, [project]);
  const groups = useMemo(() => ["rule", "skill", "mcp"].flatMap((kind) => ["project", "user"].map((source) => ({
    kind, source, rows: (items ?? []).filter((i) => i.kind === kind && i.source === source),
  }))).filter((g) => g.rows.length), [items]);
  const load = async () => {
    setBusy(true);
    setError(null);
    try {
      const out: ImportItem[] = [];
      for (const i of (items ?? []).filter((x) => picked.includes(x.raw_path))) {
        const got = await api.storeLocalRead(project || null, i.raw_path).catch((e) => { throw new Error(`${i.path}：${errText(e)}`); });
        out.push({ kind: i.kind, name: i.name, summary: i.description, agents: i.agents, files: got.files, mcp: i.mcp, path: i.path });
      }
      onPicked(out);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog title="从本机导入" wide onClose={onClose} actions={
      <>
        <span className="muted small store-lack">{picked.length ? `已选 ${picked.length} 项，将逐条填写与预览` : "勾选要上架的内容"}</span>
        <button className="btn" onClick={onClose}>返回</button>
        <button className="btn primary" disabled={!picked.length || busy} onClick={load}>{busy ? "读取中…" : "导入所选"}</button>
      </>
    }>
      <p className="muted small">扫描 {AGENTS.map(([, n]) => n).join("、")} 的用户目录和所选项目。MCP 只取命令、地址与变量名，变量的值在读取时就丢弃，不会显示也不会上传。只读取不改动，确认发布前内容不会离开本机。</p>
      <div className="team-bar">
        <Select label="项目" value={project} onChange={setProject}
          options={[{ value: "", label: "仅用户目录" }, ...projects.map((p) => ({ value: p.id, label: p.name }))]} />
      </div>
      {error && <div className="banner warn" role="alert"><Icon name="alert" /><span className="banner-t">{error}</span></div>}
      {!items ? <Loading /> : !groups.length ? !error && <p className="muted">没有找到规则、技能或 MCP。可以换一个项目，或返回后手动填写。</p> : groups.map((g) => (
        <fieldset key={g.kind + g.source} className="store-local">
          <legend>{SOURCE[g.source]} · {KIND[g.kind]}</legend>
          {g.rows.map((i) => (
            <label key={i.raw_path}>
              <input type="checkbox" disabled={!!i.blocked} checked={picked.includes(i.raw_path)}
                onChange={(e) => setPicked((p) => (e.target.checked ? [...p, i.raw_path] : p.filter((x) => x !== i.raw_path)))} />
              <span><b>{i.name || i.path}</b><small>{i.path} · {agentNames(i.agents)}{i.bytes ? ` · ${sizeText(i.bytes)}` : ""}</small>
                {i.blocked && <small className="store-no">{i.blocked}</small>}</span>
            </label>
          ))}
        </fieldset>
      ))}
    </Dialog>
  );
}
