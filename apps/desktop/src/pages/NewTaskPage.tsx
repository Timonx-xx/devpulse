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
  const dir = await open({ directory: true, multiple: false, title: "选择项目目录（git 仓库）" });
  if (!dir || Array.isArray(dir)) return null;
  try {
    const st = getState();
    const activeSpace = activeSpaceOf(st);
    const settings = st.settings ?? await api.getSettings().catch(() => null);
    const p = await api.addProject(dir, activeSpace?.id ?? null);
    await actions.refreshProjects();
    if (settings?.auto_scaffold_kb) {
      toast("已添加项目", `${p.name}（已按设置自动检查并补齐 .ai 与 docs 骨架）`, "success");
      return p.id;
    }
    toast("已添加项目", p.name, "success");
    const ds = await api.projectDocs(p.id).catch(() => null);
    if (ds && !ds.has_kb_dirs) {
      const ok = await confirmDialog(
        `为 ${p.name} 创建 .ai 与 docs 骨架？`,
        <p>项目根目录与子项目目录均未发现 <code>.ai/</code> 或 <code>docs/</code>。是否立即创建规范入口（<code>.ai/AGENT_RULES.md</code>）、操作规程模板（<code>.ai/sop/</code>）与文档骨架？（不会覆盖已有文件；也可在“设置 → 规范与知识库”开启自动创建）</p>,
        { okText: "创建骨架" },
      );
      if (ok) {
        const created = await api.scaffoldDocs(p.id);
        if (created.length) toast("已创建 .ai 与 docs 骨架", created.join("、"), "success");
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
  fromCapsule?: { no: number; title: string; note?: string };
  fromFeishu?: { itemId: string; title: string; sourceUrl: string; bindingTitle: string; tableName?: string | null; itemType: string };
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
    const dir = await open({ directory: true, multiple: false, title: `为「${selectedProject.name}」绑定本地代码目录（开发可选）` });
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
          if (created.length) toast("已自动创建 .ai 与 docs 骨架", created.join("、"), "success");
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
      toastError(e, "派活失败");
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
          {scratch ? "临时聊点什么？" : projects.length === 0 ? (inTeam ? "还没有可用的团队项目" : "先添加一个项目") : <>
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
              <button className="btn" onClick={() => setScratch(true)}>先开临时会话</button>
            </div>
          ) : (
            <button className="btn primary" onClick={async () => { const id = await addProjectFlow(); if (id) setProjectId(id); }}><Icon name="folder" size={14} />添加项目…</button>
          )
        )}
        {!scratch && projects.length === 0 && inTeam && (
          <p className="nt-note">加入团队后无需本地 Git 仓库；请联系管理员在「团队管理 → 项目」中为你授权项目即可直接提单、派活与查阅共享知识库。</p>
        )}
        {agentId === "codex" && probe && !codexBad && (
          <p className="nt-note"><span className="dot dot-ok" />Codex {probe.version?.replace("codex-cli ", "")} · {probe.account_type === "chatgpt" ? `ChatGPT ${probe.plan_type ?? ""}` : probe.account_type} · 复用本机官方登录</p>
        )}
        {agentId !== "codex" && activeDisc && activeDisc.found && (
          <p className="nt-note"><span className="dot dot-ok" />{activeName}{activeDisc.version ? ` ${activeDisc.version}` : ""} · {activeDisc.driver_label} · 复用本机官方登录</p>
        )}
      </div>
      <div className="nt-dock">
        {codexBad && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">{!probe!.found ? "未检测到 codex。请安装：npm i -g @openai/codex，或在右下角切换其他已安装的 Agent。" : !probe!.logged_in ? "codex 未登录：请在终端执行 codex login（DevPulse 复用本机官方登录，不读取凭据）。" : `codex app-server 不可用：${probe!.error ?? ""}`}</span>
            <button className="btn small" onClick={() => { probeCache = null; setProbe(null); api.codexProbe().then((p) => { probeCache = p; setProbe(p); }); }}>重新检测</button>
            <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "engine" })}>管理 Agent</button>
          </div>
        )}
        {otherMissing && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">未检测到 {activeName} CLI（{activeDisc!.install_hint}）。可前往「设置 → Agent」指定路径或扫描启用其他 Agent。</span>
            <button className="btn small" onClick={() => actions.go({ kind: "settings", pane: "engine" })}>去设置</button>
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
        {!scratch && selectedProject && !hasLocalRepo && (
          <div className="banner info">
            <Icon name="book" />
            <span className="banner-t">
              <b>免仓库协作模式</b>：无需本地 Git 仓库即可针对「{selectedProject.name}」派活、梳理需求或提单。Agent 将依托<b>共享知识库、飞书文档与 Apifox 接口摘要</b>辅助粗定位，附件保存在本机空工作区。
            </span>
            <button className="btn small" onClick={() => actions.go({ kind: "docs", projectId: selectedProject.id })}>共享知识库</button>
            <button className="btn small ghost" title="仅开发人员需要改代码/审阅 Diff 时使用" onClick={bindOptionalCheckout}>绑定本地目录（开发可选）</button>
          </div>
        )}
        {hasLocalRepo && docs && !docs.has_kb_dirs && (
          <div className="banner info">
            <Icon name="book" />
            <span className="banner-t">该项目及子目录均未发现 <code>.ai/</code> 或 <code>docs/</code> 目录。创建骨架可生成规范入口、操作规程模板与项目速览，派活时自动优先注入规范与操作规程。</span>
            <button className="btn small" onClick={async () => {
              try {
                const created = await api.scaffoldDocs(projectId);
                toast("已创建 .ai 与 docs 骨架", created.join("、") || "无需新建", "success");
                setDocs(await api.projectDocs(projectId));
              } catch (e) { toastError(e); }
            }}>创建 .ai 与 docs 骨架</button>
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
          {noImage && <p className="att-warn"><Icon name="alert" size={13} />{chosen!.name} 看不了图片，请换一个模型或移除图片</p>}
          <div className="nt-bar">
            <div className="bar-start">
              <button className="btn icon ghost" title="添加图片或文件" aria-label="添加图片或文件" onClick={att.choose}><Icon name="clip" /></button>
              {!scratch && (
                <button
                  type="button"
                  className={"btn small" + (reqDraft ? " on" : "")}
                  title="关联需求条目与验收标准（来自需求拆解或手动填写），供提交/合并前偏离检测使用"
                  onClick={() => setReqModalOpen(true)}
                >
                  <Icon name="shield" size={13} />{reqDraft ? `需求 ${reqDraft.requirement_id || "已关联"}` : "关联需求"}
                </button>
              )}
              {!scratch && hasLocalRepo && (
                <Select
                  label="工作区方式" icon="branch" value={inPlace ? "in_place" : "worktree"} onChange={(v) => setInPlace(v === "in_place")}
                  options={[
                    { value: "worktree", label: "隔离工作区", hint: "在新分支中改动，不影响当前检出" },
                    { value: "in_place", label: "直接改项目目录", hint: "改动立即出现在项目目录里" },
                  ]}
                />
              )}
              {!scratch && selectedProject && !hasLocalRepo && (
                <span className="chip" title="无需本地 Git 仓库，附件与草稿保存在本机空工作区；Agent 基于共享知识库 / 飞书 / Apifox 粗定位">
                  <Icon name="folder" size={13} />空工作区（免仓库）
                </span>
              )}
              <label className="chip" title="开启后首轮仅做只读分析定位，禁止修改文件；确认后再点击「开始执行」">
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
