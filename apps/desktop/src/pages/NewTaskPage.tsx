import { useEffect, useMemo, useRef, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { agentDisplayName } from "../agent";
import { api, type CodexProbe, type DocsState, type KnowledgeManifest, type TaskProfile } from "../api";
import { actions, activeSpaceOf, getState, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { Icon } from "../components/Icon";
import { TaskRequirementModal, type DraftRequirementValue } from "../components/DriftWidgets";
import { KbContextBill } from "../components/KbContextBill";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { AttachStrip, useAttachments } from "../components/Attach";
import { AgentPicker, ModelPicker, useModels, type ModelChoice } from "../components/ModelPicker";
import { Toolbar } from "../components/Toolbar";
import { projectOptions, validProjectId } from "../projects";

let probeCache: CodexProbe | null = null;

export async function addProjectFlow(): Promise<string | null> {
  const dir = await open({ directory: true, multiple: false, title: "选择 Git 仓库" });
  if (!dir || Array.isArray(dir)) return null;
  try {
    const st = getState();
    const activeSpace = activeSpaceOf(st);
    const settings = st.settings ?? await api.getSettings().catch(() => null);
    const p = await api.addProject(dir, activeSpace?.id ?? null);
    await actions.refreshProjects();
    if (settings?.auto_scaffold_kb) {
      toast("已添加项目", `${p.name}（已检查项目模板）`, "success");
      return p.id;
    }
    toast("已添加项目", p.name, "success");
    const ds = await api.projectDocs(p.id).catch(() => null);
    if (ds && !ds.has_kb_dirs) {
      const ok = await confirmDialog(
        `为 ${p.name} 创建项目模板？`,
        <p>将在 <code>.ai/</code> 和 <code>docs/</code> 添加规范和文档模板，已有文件不会被覆盖。</p>,
        { okText: "创建模板" },
      );
      if (ok) {
        const created = await api.scaffoldDocs(p.id);
        if (created.length) toast("已创建项目模板", created.join("、"), "success");
      }
    }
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
  fromCapsule?: { source?: import("../api").TaskSource; no: number; title: string; note?: string };
  fromFeishu?: { author?: string | null; itemId: string; title: string; sourceUrl: string; bindingTitle: string; tableName?: string | null; itemType: string };
}) {
  const spaceProjects = useStore(scopedProjectsOf);
  const activeSpace = useStore(activeSpaceOf);
  const inTeam = activeSpace?.kind === "team";
  // 团队空间拆开「中心团队项目」与「本地检出」：免仓库成员可直接选用全部已授权中心项目；个人空间仍只列本地项目
  const projects = useMemo(
    () => (inTeam ? spaceProjects : spaceProjects.filter((p) => !!p.local_path)),
    [spaceProjects, inTeam],
  );
  const agents = useStore((s) => s.agents);
  const discovered = useStore((s) => s.discoveredAgents);
  const settings = useStore((s) => s.settings);

  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);
  const defaultAgentId = useMemo(() => {
    const saved = localStorage.getItem("dp.lastAgent");
    if (saved && enabledAgents.some((a) => a.id === saved)) return saved;
    if (settings?.default_agent && enabledAgents.some((a) => a.id === settings.default_agent)) return settings.default_agent;
    return enabledAgents[0]?.id ?? "codex";
  }, [enabledAgents, settings?.default_agent]);

  const [agentId, setAgentId] = useState<string>(defaultAgentId);
  const [modelChoice, setModelChoice] = useState<ModelChoice>({
    model: settings?.model ?? null,
    effort: settings?.effort ?? null,
  });

  const [projectId, setProjectId] = useState<string>(initialProject ?? localStorage.getItem("dp.lastProject") ?? "");
  const [scratch, setScratch] = useState(!!initialScratch);
  const [inPlace, setInPlace] = useState(false);
  const [readOnly, setReadOnly] = useState(!!fromFeishu);
  const [baseRef, setBaseRef] = useState<string | null>(initialBaseRef ?? null);
  const [prompt, setPrompt] = useState(initialPrompt ?? "");
  const [kbPlan, setKbPlan] = useState<KnowledgeManifest | null>(null);
  const [pinnedKb, setPinnedKb] = useState<string[]>([]);
  const [excludedKb, setExcludedKb] = useState<string[]>([]);
  const [taskProfileOverride, setTaskProfileOverride] = useState<TaskProfile | null>(null);
  const [reqDraft, setReqDraft] = useState<DraftRequirementValue | null>(null);
  const [reqModalOpen, setReqModalOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [probe, setProbe] = useState<CodexProbe | null>(probeCache);
  const att = useAttachments();
  const [docs, setDocs] = useState<DocsState | null>(null);
  const autoScaffolded = useRef(new Set<string>());

  useEffect(() => {
    if (discovered.length === 0) actions.scanAgents().catch(() => {});
  }, [discovered.length]);

  useEffect(() => {
    if (enabledAgents.length > 0 && !enabledAgents.some((a) => a.id === agentId)) {
      setAgentId(defaultAgentId);
      const cfg = enabledAgents.find((a) => a.id === defaultAgentId);
      setModelChoice({ model: cfg?.default_model ?? null, effort: cfg?.default_effort ?? null });
    }
  }, [enabledAgents, agentId, defaultAgentId]);

  useEffect(() => {
    if (agentId === "codex" && !probeCache) {
      api.codexProbe().then((p) => { probeCache = p; setProbe(p); }).catch(() => {});
    }
  }, [agentId]);

  useEffect(() => {
    setProjectId((cur) => validProjectId(projects, cur));
  }, [projects, projectId]);

  const selectedProject = useMemo(() => projects.find((p) => p.id === projectId) ?? null, [projects, projectId]);
  const hasLocalRepo = !!selectedProject?.local_path;

  const bindOptionalCheckout = async () => {
    if (!selectedProject) return;
    const dir = await open({ directory: true, multiple: false, title: `为「${selectedProject.name}」选择本地目录` });
    if (!dir || Array.isArray(dir)) return;
    try {
      await api.bindProjectPath(selectedProject.id, dir);
      await actions.refreshProjects();
      toast("已绑定本地代码目录", `${selectedProject.name} → ${dir}`, "success");
    } catch (e) {
      toastError(e, "绑定目录失败");
    }
  };

  useEffect(() => {
    setDocs(null);
    if (!projectId || scratch || !hasLocalRepo) return;
    let off = false;
    api.projectDocs(projectId).then(async (d) => {
      if (off) return;
      if (!d.has_kb_dirs && settings?.auto_scaffold_kb && !autoScaffolded.current.has(projectId)) {
        autoScaffolded.current.add(projectId);
        try {
          const created = await api.scaffoldDocs(projectId);
          if (created.length) toast("已自动创建项目模板", created.join("、"), "success");
          const next = await api.projectDocs(projectId);
          if (!off) setDocs(next);
          return;
        } catch {
          /* 忽略自动创建失败，退回提示条 */
        }
      }
      setDocs(d);
    }).catch(() => {});
    return () => { off = true; };
  }, [projectId, scratch, hasLocalRepo, settings?.auto_scaffold_kb]);

  // 切换项目时重置手动增删清单与改档偏好
  useEffect(() => {
    setPinnedKb([]);
    setExcludedKb([]);
    setTaskProfileOverride(null);
  }, [projectId]);

  // 预览 L0-L3 分级上下文账单（Agent 三级 × 任务五档 + 手动增删 + 改档胶囊）
  useEffect(() => {
    if (scratch || !projectId || settings?.knowledge_off) {
      setKbPlan(null);
      return;
    }
    let off = false;
    const t = setTimeout(
      () =>
        api
          .kbPlan(projectId, prompt, {
            pinned: pinnedKb,
            excluded: excludedKb,
            agent: agentId,
            readOnly,
            taskProfile: taskProfileOverride ?? "auto",
            hasRequirementLink: !!reqDraft,
            isCapsuleRelay: !!fromCapsule,
          })
          .then((m) => !off && setKbPlan(m))
          .catch(() => !off && setKbPlan(null)),
      260,
    );
    return () => {
      off = true;
      clearTimeout(t);
    };
  }, [prompt, projectId, scratch, settings?.knowledge_off, pinnedKb, excludedKb, agentId, readOnly, taskProfileOverride, reqDraft, fromCapsule]);

  const { models } = useModels(agentId);
  const chosen = models?.find((m) => (modelChoice.model ? m.id === modelChoice.model : m.is_default));
  const noImage = !!chosen && !chosen.images && att.list.some((a) => a.kind === "image");

  const activeDisc = discovered.find((d) => d.id === agentId);
  const activeCfg = agents.find((a) => a.id === agentId);
  const activeName = activeCfg?.name ?? agentDisplayName(agentId, agents);

  const onSelectAgent = (nextId: string) => {
    setAgentId(nextId);
    localStorage.setItem("dp.lastAgent", nextId);
    const nextCfg = agents.find((a) => a.id === nextId);
    setModelChoice({
      model: nextCfg?.default_model ?? (nextId === "codex" ? settings?.model ?? null : null),
      effort: nextCfg?.default_effort ?? (nextId === "codex" ? settings?.effort ?? null : null),
    });
  };

  const onChangeModel = (v: ModelChoice) => {
    setModelChoice(v);
    if (agentId === "codex" && settings) {
      actions.saveSettings({ ...settings, model: v.model, effort: v.effort }).catch(() => {});
    }
  };

  const start = async () => {
    if (!prompt.trim() || busy || noImage) return;
    if (!scratch && !projectId) {
      toast("请先选择项目", "或切换为临时会话", "warn");
      return;
    }
    setBusy(true);
    try {
      localStorage.setItem("dp.lastProject", projectId);
      localStorage.setItem("dp.lastAgent", agentId);
      const d = await api.createTask(
        {
          source: fromCapsule?.source ?? (fromFeishu ? { kind: "feishu", name: fromFeishu.author } : { kind: "desktop" }),
          title: fromCapsule ? `#H-${fromCapsule.no} ${fromCapsule.title}` : fromFeishu ? fromFeishu.title : null,
          project_id: scratch ? null : projectId,
          space_id: activeSpace?.id ?? null,
          scratch,
          in_place: hasLocalRepo ? inPlace : false,
          base_ref: !scratch && hasLocalRepo && !inPlace ? baseRef : null,
          engine: agentId,
        },
        prompt,
        att.list.map((a) => a.path),
        modelChoice.model,
        modelChoice.effort,
        {
          read_only: readOnly,
          pinned_kb: pinnedKb,
          excluded_kb: excludedKb,
          task_profile: taskProfileOverride,
        },
      );
      if (fromFeishu) {
        await api.feishuSetItemStatus(fromFeishu.itemId, "converted", d.task.id).catch(() => {});
      }
      if (!scratch && reqDraft) {
        await api.driftTaskSpecSave({ task_id: d.task.id, ...reqDraft }).catch(() => {});
      } else if (!scratch && fromFeishu?.itemType === "requirement") {
        await api
          .driftTaskSpecSave({
            task_id: d.task.id,
            source: "feishu",
            requirement_title: fromFeishu.title,
            feishu_item_id: fromFeishu.itemId,
          })
          .catch(() => {});
      }
      await actions.refresh();
      actions.go({ kind: "task", id: d.task.id });
    } catch (e) {
      toastError(e, "启动任务失败");
      actions.refresh().catch(() => {});
    } finally {
      setBusy(false);
    }
  };

  const codexBad = agentId === "codex" && probe && (!probe.found || !probe.app_server_ok || !probe.logged_in);
  const otherMissing = agentId !== "codex" && activeDisc && !activeDisc.found;

  return (
    <div className="page newtask">
      <Toolbar />
      <div className="nt-hero" data-tauri-drag-region>
        <h1 className="hero">
          {scratch ? "想聊什么？" : projects.length === 0 ? (inTeam ? "暂无可用的团队项目" : "先添加一个项目") : <>
            要在<Select
              label="项目"
              value={projectId}
              onChange={async (v) => { const id = v === "+" ? await addProjectFlow() : v; if (id) setProjectId(id); }}
              options={[
                ...projectOptions(projects),
                ...(!inTeam ? [{ value: "+", label: "添加项目…" }] : []),
              ]}
            />里做什么？
          </>}
        </h1>
        {!scratch && projects.length === 0 && (
          inTeam ? (
            <div className="row gap">
              <button className="btn primary" onClick={() => actions.go({ kind: "team" })}><Icon name="team" size={14} />前往团队项目</button>
              <button className="btn" onClick={() => setScratch(true)}>开始临时会话</button>
            </div>
          ) : (
            <button className="btn primary" onClick={async () => { const id = await addProjectFlow(); if (id) setProjectId(id); }}><Icon name="folder" size={14} />添加项目…</button>
          )
        )}
        {!scratch && projects.length === 0 && inTeam && (
          <p className="nt-note">请联系管理员授予项目访问权限，或先开始临时会话。</p>
        )}
        {agentId === "codex" && probe && !codexBad && (
          <p className="nt-note"><span className="dot dot-ok" />Codex · {probe.account_type === "chatgpt" ? `ChatGPT ${probe.plan_type ?? ""}` : probe.account_type} · 使用本机账号</p>
        )}
        {agentId !== "codex" && activeDisc && activeDisc.found && (
          <p className="nt-note"><span className="dot dot-ok" />{activeName} · 使用本机账号</p>
        )}
      </div>
      <div className="nt-dock">
        {codexBad && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">{!probe!.found ? "请运行 npm i -g @openai/codex 安装 Codex，或切换 Agent。" : !probe!.logged_in ? "请在终端运行 codex login 登录。" : `无法连接 Codex：${probe!.error ?? ""}`}</span>
            <button className="btn small" onClick={() => { probeCache = null; setProbe(null); api.codexProbe().then((p) => { probeCache = p; setProbe(p); }); }}>重新检测</button>
            <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "engine" })}>管理 Agent</button>
          </div>
        )}
        {otherMissing && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">未找到 {activeName}（{activeDisc!.install_hint}），请在设置中指定路径或切换 Agent。</span>
            <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "engine" })}>去设置</button>
          </div>
        )}
        {fromCapsule && (
          <div className="banner info">
            <Icon name="relay" />
            <span className="banner-t">
              来自胶囊 <b>#H-{fromCapsule.no}</b> {fromCapsule.title}
              {baseRef && !inPlace && <> · 起始版本：<code>{baseRef.length > 12 && /^[0-9a-f]+$/i.test(baseRef) ? baseRef.slice(0, 8) : baseRef}</code></>}
              {fromCapsule.note && <span className="muted"> — {fromCapsule.note}</span>}
            </span>
            {baseRef && !inPlace && <button className="btn small" onClick={() => setBaseRef(null)}>改用当前版本</button>}
          </div>
        )}
        {fromFeishu && (
          <div className="banner info">
            <Icon name="link" />
            <span className="banner-t">
              来自飞书文档 <b>{fromFeishu.bindingTitle}</b>
              {fromFeishu.tableName && <> · 子表 <b>{fromFeishu.tableName}</b></>}
              {" · "}{fromFeishu.title}（已附原文和字段，创建后自动关联任务状态）
            </span>
            <button className="btn small" onClick={() => openUrl(fromFeishu.sourceUrl).catch(toastError)}>打开飞书原文</button>
          </div>
        )}
        {!scratch && selectedProject && !hasLocalRepo && (
          <div className="banner info">
            <Icon name="book" />
            <span className="banner-t">
              可参考「{selectedProject.name}」的共享资料分析需求，修改代码前请先绑定本地目录。
            </span>
            <button className="btn small" onClick={() => actions.go({ kind: "docs", projectId: selectedProject.id })}>共享知识库</button>
            <button className="btn small ghost" title="修改代码或查看差异时需要" onClick={bindOptionalCheckout}>绑定本地目录</button>
          </div>
        )}
        {hasLocalRepo && docs && !docs.has_kb_dirs && (
          <div className="banner info">
            <Icon name="book" />
            <span className="banner-t">项目缺少规范和文档，可创建 <code>.ai/</code> 和 <code>docs/</code> 模板。</span>
            <button className="btn small" onClick={async () => {
              try {
                const created = await api.scaffoldDocs(projectId);
                toast("已创建项目模板", created.join("、") || "无需新建", "success");
                setDocs(await api.projectDocs(projectId));
              } catch (e) { toastError(e); }
            }}>创建项目模板</button>
          </div>
        )}
        {scratch && <p className="nt-note">临时会话不同步，关闭后会删除记录和文件，想保留请先转为正式任务。</p>}
        <div className={"nt-card glass" + (att.over ? " over" : "")}>
          <AttachStrip list={att.list} onRemove={att.remove} />
          <textarea
            className="nt-prompt"
            autoFocus
            placeholder="描述任务（可拖入附件），按 Ctrl/⌘ + Enter 开始"
            value={prompt}
            onPaste={att.onPaste}
            onChange={(e) => setPrompt(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) start();
            }}
          />
          {kbPlan && !scratch && (
            <div className="nt-kb-wrap">
              <KbContextBill
                projectId={projectId}
                manifest={kbPlan}
                pinned={pinnedKb}
                excluded={excludedKb}
                editable
                compact
                taskProfileOverride={taskProfileOverride}
                onChangeProfile={setTaskProfileOverride}
                onChangePrefs={(nextPinned, nextExcluded) => {
                  setPinnedKb(nextPinned);
                  setExcludedKb(nextExcluded);
                }}
              />
            </div>
          )}
          {!scratch && reqDraft && (
            <div className="nt-req-strip">
              <Icon name="shield" size={13} />
              <span className="pill">已关联需求</span>
              {reqDraft.requirement_id && <code>{reqDraft.requirement_id}</code>}
              <b>{reqDraft.requirement_title || "未命名需求"}</b>
              <span className="muted small">验收 {reqDraft.acceptance_criteria.length} 条</span>
              {reqDraft.allowed_paths.length > 0 && <span className="muted small">路径 {reqDraft.allowed_paths.length} 条</span>}
              <div className="spacer" />
              <button type="button" className="link small" onClick={() => setReqModalOpen(true)}>编辑</button>
              <button type="button" className="link small" onClick={() => setReqDraft(null)}>移除</button>
            </div>
          )}
          {noImage && <p className="att-warn"><Icon name="alert" size={13} />{chosen!.name} 不支持图片，请切换模型或移除图片</p>}
          <div className="nt-bar">
            <div className="bar-start">
              <button className="btn icon ghost" title="添加图片或文件" aria-label="添加图片或文件" onClick={att.choose}><Icon name="clip" /></button>
              {!scratch && (
                <button
                  type="button"
                  className={"btn small" + (reqDraft ? " on" : "")}
                  title="关联需求和验收标准，提交或合并前检查改动"
                  onClick={() => setReqModalOpen(true)}
                >
                  <Icon name="shield" size={13} />{reqDraft ? `需求 ${reqDraft.requirement_id || "已关联"}` : "关联需求"}
                </button>
              )}
              {!scratch && hasLocalRepo && (
                <Select
                  label="工作区方式" icon="branch" value={inPlace ? "in_place" : "worktree"} onChange={(v) => setInPlace(v === "in_place")}
                  options={[
                    { value: "worktree", label: "隔离工作区", hint: "在新分支修改，不影响当前目录" },
                    { value: "in_place", label: "直接改项目目录", hint: "改动直接写入当前目录" },
                  ]}
                />
              )}
              {!scratch && selectedProject && !hasLocalRepo && (
                <span className="chip" title="附件和草稿保存在本机，可参考项目共享资料">
                  <Icon name="folder" size={13} />未绑定仓库
                </span>
              )}
              <label className="chip" title="只分析，不修改文件，点击「开始执行」后再改动">
                <input type="checkbox" className="switch" checked={readOnly} onChange={(e) => setReadOnly(e.target.checked)} /> 先只读分析
              </label>
              <label className="chip">
                <input type="checkbox" className="switch" checked={scratch} onChange={(e) => setScratch(e.target.checked)} /> 临时会话
              </label>
            </div>
            <div className="bar-end">
              <AgentPicker value={agentId} onChange={onSelectAgent} />
              <ModelPicker agentId={agentId} value={modelChoice} onChange={onChangeModel} />
              <button className="btn primary send" title="开始" aria-label={busy ? "启动中" : "开始"} disabled={busy || !prompt.trim() || noImage} onClick={start}>{busy ? <span className="spin" /> : <Icon name="arrowUp" />}</button>
            </div>
          </div>
        </div>
      </div>
      {reqModalOpen && (
        <TaskRequirementModal
          projectId={scratch ? null : projectId || null}
          initial={reqDraft}
          canDelete={!!reqDraft}
          onSave={(val) => setReqDraft(val)}
          onDelete={() => setReqDraft(null)}
          onClose={() => setReqModalOpen(false)}
        />
      )}
    </div>
  );
}
