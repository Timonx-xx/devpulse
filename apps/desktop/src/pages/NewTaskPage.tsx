import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type CodexProbe, type DocsState, type KbEntry } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { Icon } from "../components/Icon";
import { Select } from "../components/Select";
import { AttachStrip, useAttachments } from "../components/Attach";
import { ModelPicker, useModels } from "../components/ModelPicker";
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

export function NewTaskPage({
  initialProject,
  initialScratch,
  initialPrompt,
  initialBaseRef,
  fromCapsule,
  fromFeishu,
}: {
  initialProject?: string;
  initialScratch?: boolean;
  initialPrompt?: string;
  initialBaseRef?: string;
  fromCapsule?: { no: number; title: string; note?: string };
  fromFeishu?: { itemId: string; title: string; sourceUrl: string; bindingTitle: string; tableName?: string | null; itemType: string };
}) {
  const projects = useStore((s) => s.projects);
  const [projectId, setProjectId] = useState<string>(initialProject ?? localStorage.getItem("dp.lastProject") ?? "");
  const [scratch, setScratch] = useState(!!initialScratch);
  const [inPlace, setInPlace] = useState(false);
  const [baseRef, setBaseRef] = useState<string | null>(initialBaseRef ?? null);
  const [prompt, setPrompt] = useState(initialPrompt ?? "");
  const [kb, setKb] = useState<KbEntry[]>([]);
  const [busy, setBusy] = useState(false);
  const [probe, setProbe] = useState<CodexProbe | null>(probeCache);
  const settings = useStore((s) => s.settings);
  const att = useAttachments();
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

  // 输入停顿后预览会附带哪些知识库条目
  useEffect(() => {
    if (scratch || !projectId || settings?.knowledge_off !== false || prompt.trim().length < 4) return setKb([]);
    let off = false;
    const t = setTimeout(() => api.kbMatch(projectId, prompt).then((l) => !off && setKb(l)).catch(() => !off && setKb([])), 350);
    return () => { off = true; clearTimeout(t); };
  }, [prompt, projectId, scratch, settings?.knowledge_off]);

  const { models } = useModels();
  const chosen = models?.find((m) => (settings?.model ? m.id === settings.model : m.is_default));
  const noImage = !!chosen && !chosen.images && att.list.some((a) => a.kind === "image");

  const start = async () => {
    if (!prompt.trim() || busy || noImage) return;
    if (!scratch && !projectId) {
      toast("请先选择项目", "或切换为临时会话", "warn");
      return;
    }
    setBusy(true);
    try {
      localStorage.setItem("dp.lastProject", projectId);
      const d = await api.createTask(
        {
          title: fromCapsule ? `#H-${fromCapsule.no} ${fromCapsule.title}` : fromFeishu ? fromFeishu.title : null,
          project_id: scratch ? null : projectId,
          scratch,
          in_place: inPlace,
          base_ref: !scratch && !inPlace ? baseRef : null,
        },
        prompt,
        att.list.map((a) => a.path),
      );
      if (fromFeishu) {
        await api.feishuSetItemStatus(fromFeishu.itemId, "converted", d.task.id).catch(() => {});
      }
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
            要在<Select label="项目" value={projectId} onChange={async (v) => { const id = v === "+" ? await addProjectFlow() : v; if (id) setProjectId(id); }} options={[...projects.map((p) => ({ value: p.id, label: p.name })), { value: "+", label: "添加项目…" }]} />里做什么？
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
        {fromCapsule && (
          <div className="banner info">
            <Icon name="relay" />
            <span className="banner-t">
              正在接续胶囊 <b>#H-{fromCapsule.no}</b> {fromCapsule.title}
              {baseRef && !inPlace && <> · 隔离工作区基准：<code>{baseRef.length > 12 && /^[0-9a-f]+$/i.test(baseRef) ? baseRef.slice(0, 8) : baseRef}</code></>}
              {fromCapsule.note && <span className="muted"> — {fromCapsule.note}</span>}
            </span>
            {baseRef && !inPlace && <button className="btn small" onClick={() => setBaseRef(null)}>改用当前 HEAD</button>}
          </div>
        )}
        {fromFeishu && (
          <div className="banner info">
            <Icon name="link" />
            <span className="banner-t">
              来自飞书文档 <b>{fromFeishu.bindingTitle}</b>
              {fromFeishu.tableName && <> · 子表 <b>{fromFeishu.tableName}</b></>}
              {" · "}{fromFeishu.title}（已自动附带原文链接与完整字段上下文，创建任务后自动关联状态）
            </span>
            <button className="btn small" onClick={() => openUrl(fromFeishu.sourceUrl).catch(toastError)}>打开飞书原文</button>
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
        <div className={"nt-card glass" + (att.over ? " over" : "")}>
          <AttachStrip list={att.list} onRemove={att.remove} />
          <textarea
            className="nt-prompt"
            autoFocus
            placeholder="描述任务，可拖入图片或文件，Ctrl/⌘ + Enter 开始"
            value={prompt}
            onPaste={att.onPaste}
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
          {noImage && <p className="att-warn"><Icon name="alert" size={13} />{chosen!.name} 看不了图片，请换一个模型或移除图片</p>}
          <div className="nt-bar">
            <button className="btn icon ghost" title="添加图片或文件" aria-label="添加图片或文件" onClick={att.choose}><Icon name="clip" /></button>
            {!scratch && (
              <>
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
            {settings && <ModelPicker value={settings} onChange={(v) => actions.saveSettings({ ...settings, ...v }).catch(toastError)} />}
            <button className="btn primary send" title="开始" aria-label={busy ? "启动中" : "开始"} disabled={busy || !prompt.trim() || noImage} onClick={start}>{busy ? <span className="spin" /> : <Icon name="arrowUp" />}</button>
          </div>
        </div>
      </div>
    </div>
  );
}
