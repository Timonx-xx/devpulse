import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type CodexProbe, type DocsState } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { Icon } from "../components/Icon";
import { Select } from "../components/Select";
import { Toolbar } from "../components/Toolbar";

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
      <Toolbar />
      <div className="newtask-body" data-tauri-drag-region>
        <h1 className="hero">要做什么？</h1>
        {codexBad && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">{!probe!.found ? "未检测到 codex。请安装：npm i -g @openai/codex，然后在终端执行 codex login。" : !probe!.logged_in ? "codex 未登录：请在终端执行 codex login（DevPulse 复用本机官方登录，不读取凭据）。" : `codex app-server 不可用：${probe!.error ?? ""}`}</span>
            <button className="btn small" onClick={() => { probeCache = null; setProbe(null); api.codexProbe().then((p) => { probeCache = p; setProbe(p); }); }}>重新检测</button>
          </div>
        )}
        <div className="nt-card glass">
          <textarea
            className="nt-prompt"
            autoFocus
            placeholder="描述任务，例如：修复登录页在 Safari 下白屏的问题，并补一条回归测试。"
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) start();
            }}
          />
          <div className="nt-bar">
            {!scratch && (
              <>
                <Select label="项目" icon="folder" value={projectId} onChange={setProjectId} placeholder="还没有项目" options={projects.map((p) => ({ value: p.id, label: p.name }))} />
                <button className="btn icon ghost" title="添加项目…" aria-label="添加项目" onClick={async () => { const id = await addProjectFlow(); if (id) setProjectId(id); }}><Icon name="plus" /></button>
                <Select
                  label="工作区方式" icon="branch" value={inPlace ? "in_place" : "worktree"} onChange={(v) => setInPlace(v === "in_place")}
                  options={[
                    { value: "worktree", label: "隔离工作区", hint: "在新分支中改动，不影响当前检出" },
                    { value: "in_place", label: "直接改项目目录", hint: "改动立即出现在项目目录里" },
                  ]}
                />
              </>
            )}
            <label className="chip">
              <input type="checkbox" className="switch" checked={scratch} onChange={(e) => setScratch(e.target.checked)} /> 临时会话
            </label>
            <div className="spacer" />
            <span className="hint">Ctrl/⌘ Enter</span>
            <button className="btn primary send" title="开始" aria-label={busy ? "启动中" : "开始"} disabled={busy || !prompt.trim()} onClick={start}>{busy ? <span className="spin" /> : <Icon name="arrowUp" />}</button>
          </div>
        </div>
        {scratch && <p className="nt-note">临时会话在独立临时目录中运行，不进入同步；关闭即删除目录与记录，回合结束后可转为正式任务并保留文件。</p>}
        {docs && !docs.has_docs_dir && (
          <div className="banner info">
            <Icon name="book" />
            <span className="banner-t">该项目还没有 <code>docs/</code> 目录。强建议创建：项目百科与概览以 docs 为信息源，派活时 AI 也会按规范维护文档。</span>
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
          <p className="nt-note"><span className="dot dot-ok" />codex {probe.version?.replace("codex-cli ", "")} · {probe.account_type === "chatgpt" ? `ChatGPT ${probe.plan_type ?? ""}` : probe.account_type} · 复用本机官方登录</p>
        )}
      </div>
    </div>
  );
}
