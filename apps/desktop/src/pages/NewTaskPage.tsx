import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type CodexProbe, type DocsState } from "../api";
import { actions, toast, toastError, useStore } from "../store";

let probeCache: CodexProbe | null = null;

export async function addProjectFlow(): Promise<string | null> {
  const dir = await open({ directory: true, multiple: false, title: "选择项目目录（git 仓库）" });
  if (!dir || Array.isArray(dir)) return null;
  try {
    const p = await api.addProject(dir);
    await actions.refreshProjects();
    toast("已添加项目", p.name, "success");
    return p.id;
  } catch (e) {
    toastError(e, "添加项目失败");
    return null;
  }
}

export function NewTaskPage({ initialProject, initialScratch }: { initialProject?: string; initialScratch?: boolean }) {
  const projects = useStore((s) => s.projects);
  const [projectId, setProjectId] = useState<string>(initialProject ?? localStorage.getItem("dp.lastProject") ?? "");
  const [scratch, setScratch] = useState(!!initialScratch);
  const [inPlace, setInPlace] = useState(false);
  const [prompt, setPrompt] = useState("");
  const [busy, setBusy] = useState(false);
  const [probe, setProbe] = useState<CodexProbe | null>(probeCache);
  const [docs, setDocs] = useState<DocsState | null>(null);

  useEffect(() => {
    if (!probeCache) api.codexProbe().then((p) => { probeCache = p; setProbe(p); }).catch(() => {});
  }, []);
  useEffect(() => {
    if (projects.length && !projects.some((p) => p.id === projectId)) setProjectId(projects[0].id);
  }, [projects, projectId]);
  useEffect(() => {
    setDocs(null);
    if (projectId && !scratch) api.projectDocs(projectId).then(setDocs).catch(() => {});
  }, [projectId, scratch]);

  const start = async () => {
    if (!prompt.trim() || busy) return;
    if (!scratch && !projectId) {
      toast("请先选择项目", "或切换为临时会话", "warn");
      return;
    }
    setBusy(true);
    try {
      localStorage.setItem("dp.lastProject", projectId);
      const d = await api.createTask({ project_id: scratch ? null : projectId, scratch, in_place: inPlace }, prompt);
      await actions.refresh();
      actions.go({ kind: "task", id: d.task.id });
    } catch (e) {
      toastError(e, "派活失败");
      actions.refresh().catch(() => {});
    } finally {
      setBusy(false);
    }
  };

  const codexBad = probe && (!probe.found || !probe.app_server_ok || !probe.logged_in);

  return (
    <div className="page newtask">
      <div className="ctool" data-tauri-drag-region><div className="ctool-title">新任务</div></div>
      <div className="newtask-body">
        <h1 className="hero">要做什么？</h1>
        {codexBad && (
          <div className="banner warn">
            {!probe!.found ? "未检测到 codex。请安装：npm i -g @openai/codex，然后在终端执行 codex login。" : !probe!.logged_in ? "codex 未登录：请在终端执行 codex login（DevPulse 复用本机官方登录，不读取凭据）。" : `codex app-server 不可用：${probe!.error ?? ""}`}
            <button className="link" onClick={() => { probeCache = null; setProbe(null); api.codexProbe().then((p) => { probeCache = p; setProbe(p); }); }}>重新检测</button>
          </div>
        )}
        <div className="nt-card">
          <textarea
            className="nt-prompt"
            autoFocus
            placeholder="描述任务，例如：修复登录页在 Safari 下白屏的问题，并补一条回归测试。Ctrl/⌘+Enter 开始"
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) start();
            }}
          />
          <div className="nt-bar">
            <label className="chip">
              <input type="checkbox" checked={scratch} onChange={(e) => setScratch(e.target.checked)} /> 临时会话
            </label>
            {!scratch && (
              <>
                <select value={projectId} onChange={(e) => setProjectId(e.target.value)}>
                  {projects.length === 0 && <option value="">（还没有项目）</option>}
                  {projects.map((p) => (
                    <option key={p.id} value={p.id}>{p.name}</option>
                  ))}
                </select>
                <button className="btn small" onClick={async () => { const id = await addProjectFlow(); if (id) setProjectId(id); }}>添加项目…</button>
                <select value={inPlace ? "in_place" : "worktree"} onChange={(e) => setInPlace(e.target.value === "in_place")}>
                  <option value="worktree">隔离工作区（新分支）</option>
                  <option value="in_place">直接改项目目录</option>
                </select>
              </>
            )}
            <div className="spacer" />
            <button className="btn primary" disabled={busy || !prompt.trim()} onClick={start}>{busy ? "启动中…" : "开始"}</button>
          </div>
        </div>
        {scratch && <p className="muted small">临时会话在独立临时目录中运行，不进入同步；关闭即删除目录与记录，回合结束后可转为正式任务并保留文件。</p>}
        {docs && !docs.has_docs_dir && (
          <div className="banner info">
            该项目还没有 <code>docs/</code> 目录。强建议创建：项目百科与概览以 docs 为信息源，派活时 AI 也会按规范维护文档。
            <button className="btn small" onClick={async () => {
              try {
                const created = await api.scaffoldDocs(projectId);
                toast("已创建文档骨架", created.join("、") || "无需新建", "success");
                setDocs(await api.projectDocs(projectId));
              } catch (e) { toastError(e); }
            }}>创建 docs 骨架</button>
          </div>
        )}
        {probe && !codexBad && (
          <p className="muted small">codex {probe.version?.replace("codex-cli ", "")} · {probe.account_type === "chatgpt" ? `ChatGPT ${probe.plan_type ?? ""}` : probe.account_type} · 复用本机官方登录</p>
        )}
      </div>
    </div>
  );
}
