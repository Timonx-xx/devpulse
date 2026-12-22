import { useEffect, useState } from "react";
import { api, type DocsState, errText } from "../api";
import { toast, toastError, useStore } from "../store";
import { Markdown } from "../components/Markdown";

export function DocsPage({ initialProject }: { initialProject?: string }) {
  const projects = useStore((s) => s.projects);
  const [pid, setPid] = useState(initialProject ?? localStorage.getItem("dp.docsProject") ?? "");
  const [docs, setDocs] = useState<DocsState | null>(null);
  const [sel, setSel] = useState<string | null>(null);
  const [content, setContent] = useState("");

  useEffect(() => {
    if (projects.length && !projects.some((p) => p.id === pid)) setPid(projects[0].id);
  }, [projects, pid]);
  const load = () => {
    if (!pid) return;
    localStorage.setItem("dp.docsProject", pid);
    api.projectDocs(pid).then((d) => {
      setDocs(d);
      const first = d.files.includes("overview.md") ? "overview.md" : d.files[0] ?? null;
      setSel(first);
    }).catch((e) => toastError(e));
  };
  useEffect(load, [pid]);
  useEffect(() => {
    if (sel && pid) api.readDoc(pid, sel).then(setContent).catch((e) => setContent(`读取失败：${errText(e)}`));
    else setContent("");
  }, [sel, pid]);

  return (
    <div className="page docspage">
      <div className="ctool" data-tauri-drag-region>
        <div className="ctool-title">项目百科</div>
        <select value={pid} onChange={(e) => setPid(e.target.value)}>
          {projects.map((p) => <option key={p.id} value={p.id}>{p.name}</option>)}
        </select>
        <div className="spacer" data-tauri-drag-region />
        <button className="btn small" onClick={load}>刷新</button>
      </div>
      {!docs ? <div className="center muted">{projects.length ? "加载中…" : "先在“新任务”中添加项目"}</div> : !docs.has_docs_dir ? (
        <div className="center">
          <p>该项目没有 <code>docs/</code> 目录。</p>
          <p className="muted small">强建议：docs/overview.md（一分钟速览）+ docs/CHANGELOG.md（演进历史）+ AGENTS.md（协作规范），百科与概览以此为信息源。</p>
          <button className="btn primary" onClick={async () => {
            try { const c = await api.scaffoldDocs(pid); toast("已创建文档骨架", c.join("、"), "success"); load(); } catch (e) { toastError(e); }
          }}>创建 docs 骨架</button>
        </div>
      ) : (
        <div className="docs-body">
          <div className="docs-nav">
            {docs.files.map((f) => (
              <button key={f} className={"doc-link" + (sel === f ? " sel" : "")} onClick={() => setSel(f)}>{f.replace(/\.md$/i, "")}</button>
            ))}
            {(!docs.has_overview || !docs.has_changelog || !docs.has_agents_md) && (
              <div className="banner info small">
                缺少：{[!docs.has_overview && "overview.md", !docs.has_changelog && "CHANGELOG.md", !docs.has_agents_md && "AGENTS.md"].filter(Boolean).join("、")}
                <button className="btn small" onClick={async () => { try { await api.scaffoldDocs(pid); load(); } catch (e) { toastError(e); } }}>补齐</button>
              </div>
            )}
          </div>
          <div className="docs-content">{sel ? <Markdown text={content} /> : <p className="muted">docs/ 目录为空</p>}</div>
        </div>
      )}
    </div>
  );
}
