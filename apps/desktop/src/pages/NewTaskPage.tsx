import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { api, type CodexProbe, type DocsState, type EngineSettings, type KbEntry } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { Icon } from "../components/Icon";
import { Select } from "../components/Select";
import { promptDialog } from "../components/Modals";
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

export function NewTaskPage({ initialProject, initialScratch, initialPrompt }: { initialProject?: string; initialScratch?: boolean; initialPrompt?: string }) {
  const projects = useStore((s) => s.projects);
  const [projectId, setProjectId] = useState<string>(initialProject ?? localStorage.getItem("dp.lastProject") ?? "");
  const [scratch, setScratch] = useState(!!initialScratch);
  const [inPlace, setInPlace] = useState(false);
  const [prompt, setPrompt] = useState(initialPrompt ?? "");
  const [kb, setKb] = useState<KbEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const [probe, setProbe] = useState<CodexProbe | null>(probeCache);
  const [settings, setSettings] = useState<EngineSettings | null>(null);
  const [docs, setDocs] = useState<DocsState | null>(null);

  useEffect(() => {
    api.getSettings().then(setSettings).catch(() => {});
    if (!probeCache) api.codexProbe().then((p) => { probeCache = p; setProbe(p); }).catch(() => {});
  }, []);
  useEffect(() => {
    if (projects.length && !projects.some((p) => p.id === projectId)) setProjectId(projects[0].id);
  }, [projects, projectId]);
  useEffect(() => {
    setDocs(null);
    if (projectId && !scratch) api.projectDocs(projectId).then(setDocs).catch(() => {});
  }, [projectId, scratch]);

  // 输入停顿后预览会附带哪些知识库条目
  useEffect(() => {
    if (scratch || !projectId || settings?.knowledge_off !== false || prompt.trim().length < 4) return setKb([]);
    let off = false;
    const t = setTimeout(() => api.kbMatch(projectId, prompt).then((l) => !off && setKb(l)).catch(() => !off && setKb([])), 350);
    return () => { off = true; clearTimeout(t); };
  }, [prompt, projectId, scratch, settings?.knowledge_off]);

  const pickModel = async (v: string) => {
    if (!settings) return;
    const model = v === "+" ? (await promptDialog("指定模型", settings.model ?? "", { body: <p className="muted">填写 codex 支持的模型名，对之后的新会话生效。</p> }))?.trim() : v;
    if (model === undefined) return;
    const next = { ...settings, model: model || null };
    try { await api.saveSettings(next); setSettings(next); } catch (e) { toastError(e); }
  };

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
      <div className="nt-hero" data-tauri-drag-region>
        <h1 className="hero">
          {scratch ? "临时聊点什么？" : projects.length === 0 ? "先添加一个项目" : <>
            要在<Select label="项目" value={projectId} onChange={setProjectId} options={projects.map((p) => ({ value: p.id, label: p.name }))} />里做什么？
          </>}
        </h1>
        {!scratch && projects.length === 0 && <button className="btn primary" onClick={async () => { const id = await addProjectFlow(); if (id) setProjectId(id); }}><Icon name="folder" size={14} />添加项目…</button>}
        {probe && !codexBad && (
          <p className="nt-note"><span className="dot dot-ok" />codex {probe.version?.replace("codex-cli ", "")} · {probe.account_type === "chatgpt" ? `ChatGPT ${probe.plan_type ?? ""}` : probe.account_type} · 复用本机官方登录</p>
        )}
      </div>
      <div className="nt-dock">
        {codexBad && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">{!probe!.found ? "未检测到 codex。请安装：npm i -g @openai/codex，然后在终端执行 codex login。" : !probe!.logged_in ? "codex 未登录：请在终端执行 codex login（DevPulse 复用本机官方登录，不读取凭据）。" : `codex app-server 不可用：${probe!.error ?? ""}`}</span>
            <button className="btn small" onClick={() => { probeCache = null; setProbe(null); api.codexProbe().then((p) => { probeCache = p; setProbe(p); }); }}>重新检测</button>
          </div>
        )}
        {docs && !docs.has_docs_dir && (
          <div className="banner info">
            <Icon name="book" />
            <span className="banner-t">该项目还没有 <code>docs/</code> 目录。创建后可作为知识库检索，派活时自动附带相关内容。</span>
            <button className="btn small" onClick={async () => {
              try {
                const created = await api.scaffoldDocs(projectId);
                toast("已创建文档骨架", created.join("、") || "无需新建", "success");
                setDocs(await api.projectDocs(projectId));
              } catch (e) { toastError(e); }
            }}>创建 docs/</button>
          </div>
        )}
        {scratch && <p className="nt-note">临时会话在独立临时目录中运行，不进入同步；关闭即删除目录与记录，回合结束后可转为正式任务并保留文件。</p>}
        <div className="nt-card glass">
          <textarea
            className="nt-prompt"
            autoFocus
            placeholder="描述任务，Ctrl/⌘ + Enter 开始"
            value={prompt}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) start();
            }}
          />
          {kb.length > 0 && (
            <div className="kb-used"><Icon name="book" size={14} />将附带
              {kb.map((e) => <span key={e.path} title={`docs/${e.path}${e.freshness.state === "stale" ? "（可能过期，会一并提醒 AI 核对）" : ""}`}>{e.freshness.state === "stale" && <i className="dot dot-w" />}{e.title}</span>)}
            </div>
          )}
          <div className="nt-bar">
            {!scratch && (
              <>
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
            <Select label="模型（保存后对新会话生效）" value={settings?.model ?? ""} onChange={pickModel} options={[
              { value: "", label: "默认模型", hint: "由 codex 决定" },
              ...(settings?.model ? [{ value: settings.model, label: settings.model }] : []),
              { value: "+", label: "指定模型…" },
            ]} />
            <button className="btn primary send" title="开始" aria-label={busy ? "启动中" : "开始"} disabled={busy || !prompt.trim()} onClick={start}>{busy ? <span className="spin" /> : <Icon name="arrowUp" />}</button>
          </div>
        </div>
      </div>
    </div>
  );
}
