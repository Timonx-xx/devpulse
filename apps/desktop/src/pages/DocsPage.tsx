import { useEffect, useState } from "react";
import { api, type DocsState, errText } from "../api";
import { toast, toastError, useStore } from "../store";
import { Icon } from "../components/Icon";
import { Markdown } from "../components/Markdown";
import { Select } from "../components/Select";
import { Toolbar } from "../components/Toolbar";

/** 按所在目录分组（根目录在前，保持原有顺序）。 */
function groupByDir(files: string[]): [string, string[]][] {
  const m = new Map<string, string[]>([["", []]]);
  for (const f of files) {
    const dir = f.includes("/") ? f.slice(0, f.lastIndexOf("/")) : "";
    m.set(dir, [...(m.get(dir) ?? []), f]);
  }
  return [...m].filter(([, l]) => l.length > 0);
}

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
      <Toolbar title="项目百科">
        <Select label="项目" icon="folder" value={pid} onChange={setPid} placeholder="还没有项目" options={projects.map((p) => ({ value: p.id, label: p.name }))} />
        <div className="spacer" data-tauri-drag-region />
        <button className="btn icon ghost" title="刷新" aria-label="刷新" onClick={load}><Icon name="refresh" /></button>
      </Toolbar>
      {!docs ? <div className="center muted">{projects.length ? "加载中…" : "先在“新任务”中添加项目"}</div> : !docs.has_docs_dir ? (
        <div className="center">
          <Icon name="book" size={28} className="empty-i" />
          <p>该项目没有 <code>docs/</code> 目录。</p>
          <p className="muted small">强建议：docs/overview.md（一分钟速览）+ docs/CHANGELOG.md（演进历史）+ AGENTS.md（协作规范），百科与概览以此为信息源。</p>
          <button className="btn primary" onClick={async () => {
            try { const c = await api.scaffoldDocs(pid); toast("已创建文档骨架", c.join("、"), "success"); load(); } catch (e) { toastError(e); }
          }}>创建 docs 骨架</button>
        </div>
      ) : (
        <div className="docs-body">
          <div className="docs-nav">
            {groupByDir(docs.files).map(([dir, files]) => (
              <div key={dir} className="sec">
                {dir && <div className="sec-h">{dir}</div>}
                {files.map((f) => (
                  <button key={f} className={"doc-link" + (sel === f ? " sel" : "")} title={f} onClick={() => setSel(f)}>
                    <Icon name="file" /><span>{f.slice(dir ? dir.length + 1 : 0).replace(/\.md$/i, "")}</span>
                  </button>
                ))}
              </div>
            ))}
            {(!docs.has_overview || !docs.has_changelog || !docs.has_agents_md) && (
              <div className="banner info small">
                <span className="banner-t">缺少：{[!docs.has_overview && "overview.md", !docs.has_changelog && "CHANGELOG.md", !docs.has_agents_md && "AGENTS.md"].filter(Boolean).join("、")}</span>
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
