import { useMemo, useState } from "react";
import { agentDisplayName } from "../agent";
import type { AgentConfig, AgentDiscovery, ProjectView } from "../api";
import { sampleTasksForMode, type SampleTaskTemplate } from "../onboarding";
import { type HumanErrorHint, type PilotActionKind, type PilotFunnelState } from "../pilot";
import { AgentDefaultsRows, saveAgentDefaults } from "./AgentDefaults";
import { AgentMark } from "./AgentMark";
import { AgentSetup } from "./AgentSetup";
import { toastError } from "../store";
import { Icon } from "./Icon";
import { HumanErrorCard } from "./PilotChecklist";

export type OnboardingStep = 1 | 2 | 3;
export type OnboardingStage = "welcome" | "setup";

const FEATURED_AGENT_ORDER = ["codex", "claude", "gemini", "codebuddy", "opencode", "qwen"];

export interface OnboardingWizardProps {
  agents: AgentConfig[];
  discovered: AgentDiscovery[];
  selectedAgentId: string;
  onSelectAgent: (id: string) => void;
  agentReady: boolean | null;
  agentProbing: boolean;
  /** 正在扫描本机 Agent */
  scanning?: boolean;
  agentHint: HumanErrorHint | null;
  funnel: PilotFunnelState;
  projects: ProjectView[];
  selectedProjectId: string;
  scratch: boolean;
  inTeam: boolean;
  busy?: boolean;
  initialStage?: OnboardingStage;
  onSelectProject: (id: string) => void;
  onSelectScratch: () => void;
  onAddProject: () => Promise<string | null>;
  /** 扫描本机仓库后选择添加 */
  onScanProjects: () => Promise<string | null>;
  onAction: (kind: PilotActionKind) => void;
  onOpenEnvCheck: () => void;
  onOpenTeamConnect: () => void;
  onApplySample: (sample: SampleTaskTemplate, runNow: boolean) => void;
  /** 走完最后一步但不跑示例，直接进入主界面 */
  onFinish: () => void;
  onSkip: () => void;
  /** 重新打开时改为「关闭引导」 */
  skipLabel?: string;
}

const STEP_META: { step: OnboardingStep; title: string; subtitle: string }[] = [
  { step: 1, title: "选 Agent", subtitle: "挑选本机已安装的 AI 助手" },
  { step: 2, title: "选项目", subtitle: "选择代码目录或先随便聊聊" },
  { step: 3, title: "示例任务", subtitle: "点一下安全只读试跑首单" },
];

/**
 * 首次使用欢迎页 + 三步设置向导（欢迎页 → 选 Agent → 选项目 → 示例任务）：
 * - 由 `OnboardingGate` 在主界面打开前全屏承载，本组件只负责内容；
 * - 首次进入先呈现品牌欢迎页，点击「开始设置」进入三步引导，可随时跳过；
 * - 保留 `.pilot-card` 语义类以兼容既有首装就绪流与测试契约。
 */
export function OnboardingWizard({
  agents,
  discovered,
  selectedAgentId,
  onSelectAgent,
  agentReady,
  agentProbing,
  scanning = false,
  agentHint,
  funnel,
  projects,
  selectedProjectId,
  scratch,
  inTeam,
  busy = false,
  initialStage = "welcome",
  onSelectProject,
  onSelectScratch,
  onAddProject,
  onScanProjects,
  onAction,
  onOpenEnvCheck,
  onOpenTeamConnect,
  onApplySample,
  onFinish,
  onSkip,
  skipLabel = "跳过引导",
}: OnboardingWizardProps) {
  const [stage, setStage] = useState<OnboardingStage>(initialStage);
  const [step, setStep] = useState<OnboardingStep>(1);
  const [showAllAgents, setShowAllAgents] = useState(false);
  const [addingProject, setAddingProject] = useState(false);

  const discMap = useMemo(() => {
    const m = new Map<string, AgentDiscovery>();
    for (const d of discovered) m.set(d.id, d);
    return m;
  }, [discovered]);

  const installedCount = useMemo(() => discovered.filter((d) => d.found).length, [discovered]);

  const sortedAgents = useMemo(() => {
    // 新装时没有任何已启用的 Agent，因此以本机扫描结果为准；扫描完成前先列已启用的
    const list: { id: string; name: string }[] = discovered.length ? discovered : agents.filter((a) => a.enabled);
    const rank = (id: string) => {
      const idx = FEATURED_AGENT_ORDER.indexOf(id);
      return idx === -1 ? 999 : idx;
    };
    return [...list].sort((a, b) => {
      const af = discMap.get(a.id)?.found ? 0 : 1;
      const bf = discMap.get(b.id)?.found ? 0 : 1;
      if (af !== bf) return af - bf;
      const ar = rank(a.id);
      const br = rank(b.id);
      if (ar !== br) return ar - br;
      return a.name.localeCompare(b.name);
    });
  }, [agents, discovered, discMap]);

  // 已安装的全部列出，不足 4 个时用常用的未安装 Agent 补齐
  const foldedCount = Math.max(4, installedCount);
  const visibleAgents = showAllAgents ? sortedAgents : sortedAgents.slice(0, foldedCount);
  const selectedDisc = discMap.get(selectedAgentId);
  const selectedCfg = agents.find((a) => a.id === selectedAgentId);
  const selectedName = selectedDisc?.name ?? agentDisplayName(selectedAgentId, agents);
  /** 本机有可用的 Agent 却没选时，停在第 1 步；一个都没装则允许先往下看 */
  const mustPickAgent = installedCount > 0 && !selectedDisc?.found;
  /** 示例能否派出去；还在检测时放行，由新任务页复核 */
  const canRun = Boolean(selectedAgentId) && selectedDisc?.found !== false && agentReady !== false;
  const selectedProject = projects.find((p) => p.id === selectedProjectId) ?? null;
  const hasLocalRepo = !scratch && Boolean(selectedProject?.local_path);
  const samples = useMemo(() => sampleTasksForMode(hasLocalRepo, inTeam), [hasLocalRepo, inTeam]);
  const [selectedSampleId, setSelectedSampleId] = useState<string>(samples[0]?.id ?? "");
  const activeSample = samples.find((s) => s.id === selectedSampleId) ?? samples[0];

  const handleAddProject = async (from: () => Promise<string | null>) => {
    if (addingProject) return;
    setAddingProject(true);
    try {
      const id = await from();
      if (id) {
        onSelectProject(id);
      }
    } finally {
      setAddingProject(false);
    }
  };

  const agentStatusBadge = !selectedAgentId
    ? { cls: "pill", text: "请选择" }
    : agentProbing
      ? { cls: "pill", text: "检测中…" }
      : agentReady === true
        ? { cls: "pill team-st-ok", text: "已就绪" }
        : selectedDisc && !selectedDisc.found
          ? { cls: "pill team-st-warn", text: "未安装" }
          : agentReady === false
            ? { cls: "pill team-st-warn", text: "需登录或检查" }
            : { cls: "pill", text: "状态未确认" };

  if (stage === "welcome") {
    return (
      <section
        className="pilot-card onboarding-wizard ob-welcome"
        data-testid="onboarding-wizard"
        aria-label="欢迎使用 Miaomo"
      >
        <div className="ob-welcome-inner" data-testid="onboarding-welcome">
          <div className="ob-welcome-visual" aria-hidden="true">
            <div className="ob-welcome-halo" />
            <div className="ob-welcome-mark" />
          </div>
          <span className="ob-welcome-brand">Miaomo</span>
          <h1 className="ob-welcome-title">欢迎使用 Miaomo</h1>
          <p className="ob-welcome-desc">
            在本机代码仓库中统一调度多个 AI Agent，隔离开发、清晰审阅并持续沉淀项目知识。
          </p>
          <div className="ob-welcome-meta">
            <span>复用本机官方 CLI</span>
            <span aria-hidden="true">·</span>
            <span>隔离分支不乱代码</span>
            <span aria-hidden="true">·</span>
            <span>
              {installedCount > 0 ? `已检测到 ${installedCount} 个本机 Agent` : "凭据不上传"}
            </span>
          </div>
          <div className="ob-welcome-actions">
            <button
              type="button"
              className="btn primary ob-welcome-cta"
              onClick={() => {
                setStep(1);
                setStage("setup");
              }}
            >
              开始设置
              <Icon name="arrowRight" size={14} />
            </button>
          </div>
          <div className="ob-welcome-links">
            <button type="button" className="link small" onClick={onSkip}>
              {skipLabel}
            </button>
            <span className="ob-welcome-sep" aria-hidden="true">·</span>
            <button type="button" className="link small" onClick={onOpenTeamConnect}>
              加入团队
            </button>
            <span className="ob-welcome-sep" aria-hidden="true">·</span>
            <button type="button" className="link small" onClick={onOpenEnvCheck}>
              环境自检
            </button>
          </div>
        </div>
      </section>
    );
  }

  return (
    <section
      className="pilot-card onboarding-wizard ob-setup"
      data-testid="onboarding-wizard"
      aria-label="首次使用三步向导"
    >
      <div className="ob-head">
        <div className="ob-head-l">
          <button
            type="button"
            className="btn ghost small ob-back-btn"
            onClick={() => setStage("welcome")}
            aria-label="返回欢迎页"
          >
            <Icon name="chevron" size={12} className="ob-back-ic" />
            欢迎
          </button>
          <span className={"dot " + (funnel.hasBlocker ? "dot-w" : "dot-ok")} />
          <strong>快速上手向导</strong>
          <span className="pill">第 {step} / 3 步</span>
        </div>
        <div className="ob-head-r">
          <button type="button" className="btn small" onClick={onOpenEnvCheck}>
            <Icon name="shield" size={12} />环境自检中心
          </button>
          <button type="button" className="link small" onClick={onSkip}>
            {skipLabel}
          </button>
        </div>
      </div>

      <ol className="ob-stepper" aria-label="引导步骤">
        {STEP_META.map((item) => {
          const active = step === item.step;
          const done =
            (item.step === 1 && agentReady === true && step > 1) ||
            (item.step === 2 && (Boolean(selectedProject) || scratch) && step > 2) ||
            step > item.step;
          return (
            <li key={item.step} className={"ob-step" + (active ? " active" : "") + (done ? " done" : "")}>
              <button
                type="button"
                className="ob-step-btn"
                aria-current={active ? "step" : undefined}
                onClick={() => setStep(item.step)}
              >
                <span className="ob-step-num">
                  {done ? <Icon name="check" size={11} /> : item.step}
                </span>
                <span className="ob-step-tx">
                  <b>{item.title}</b>
                  <small>{item.subtitle}</small>
                </span>
              </button>
            </li>
          );
        })}
      </ol>

      {step === 1 && (
        <div className="ob-body" data-testid="onboarding-step-1">
          <div className="ob-subhead">
            <div>
              <b>第 1 步：选择要使用的 AI Agent</b>
              <p className="muted small">Miaomo 直接复用你本机已登录的官方 CLI，不读取也不保存你的账号凭据。</p>
            </div>
            <div className="ob-subhead-acts">
              <span className={agentStatusBadge.cls}>{agentStatusBadge.text}</span>
              <button
                type="button"
                className="btn small"
                disabled={busy || agentProbing}
                onClick={() => onAction("recheck")}
              >
                {agentProbing ? <><span className="spin" />检测中…</> : <><Icon name="refresh" size={12} />重新检测</>}
              </button>
            </div>
          </div>

          {discovered.length > 0 && installedCount === 0 && (
            <div className="small" role="status">
              本机还没有可用的 Agent。选一个，按下方命令安装并登录，完成后点「重新检测」。
            </div>
          )}
          {sortedAgents.length === 0 && (
            <div className="muted small" role="status">
              {scanning ? <><span className="spin" />正在扫描本机 Agent…</> : "没有扫描到 Agent，请点「重新检测」。"}
            </div>
          )}

          <div className="ob-agent-grid" role="radiogroup" aria-label="选择默认 Agent">
            {visibleAgents.map((a) => {
              const disc = discMap.get(a.id);
              const selected = a.id === selectedAgentId;
              return (
                <button
                  key={a.id}
                  type="button"
                  role="radio"
                  aria-checked={selected}
                  className={"ob-choice-card" + (selected ? " sel" : "")}
                  onClick={() => onSelectAgent(a.id)}
                >
                  <div className="ob-choice-top">
                    <AgentMark engine={a.id} />
                    <b>{a.name}</b>
                    <span className={"pill " + (disc?.found ? "team-st-ok" : "")}>
                      {disc?.found ? "已安装" : disc ? "未安装" : "未检测"}
                    </span>
                  </div>
                  <div className="ob-choice-desc muted small">
                    {disc?.found
                      ? disc.version
                        ? `版本 ${disc.version}`
                        : "本机可执行文件已就绪"
                      : disc?.install_hint || "点击后可查看安装与登录指引"}
                  </div>
                </button>
              );
            })}
          </div>

          {sortedAgents.length > foldedCount && (
            <button type="button" className="link small" onClick={() => setShowAllAgents((v) => !v)}>
              {showAllAgents ? "收起其他 Agent" : `展开全部 ${sortedAgents.length} 个 Agent`}
            </button>
          )}

          {selectedCfg?.enabled && selectedDisc?.found && (
            <div className="fg-card ob-defaults">
              <AgentDefaultsRows
                agentId={selectedCfg.id}
                custom={selectedCfg.custom_models}
                value={{ model: selectedCfg.default_model ?? null, effort: selectedCfg.default_effort ?? null }}
                onChange={(v) => void saveAgentDefaults(selectedCfg, v).catch((e) => toastError(e, "保存模型设置失败"))}
              />
            </div>
          )}

          {agentReady !== true && selectedDisc && !selectedDisc.found && (
            <div className="ob-inline-fix">
              <div className="small">
                本机还没有安装 <b>{selectedName}</b>，可在终端安装{installedCount > 0 ? "，或改选上方已安装的 Agent" : ""}：
              </div>
              {selectedDisc.note && <div className="small" role="note">{selectedDisc.note}</div>}
              <AgentSetup
                agentId={selectedAgentId}
                action="install"
                hint={selectedDisc.install_hint}
                onRefresh={() => onAction("recheck")}
              />
            </div>
          )}

          {agentReady === false && agentHint && selectedDisc?.found !== false && (
            <HumanErrorCard
              agentId={selectedAgentId}
              hint={agentHint}
              stage="agent"
              compact
              onAction={onAction}
            />
          )}

          <div className="ob-foot">
            <button type="button" className="link small" onClick={onOpenTeamConnect}>
              有团队中心地址和邀请码？先加入团队 →
            </button>
            <div className="spacer" />
            {mustPickAgent && <span className="muted small">请先选一个已安装的 Agent</span>}
            <button
              type="button"
              className="btn small primary"
              disabled={mustPickAgent}
              onClick={() => setStep(2)}
            >
              下一步：选项目
              <Icon name="arrowRight" size={12} />
            </button>
          </div>
        </div>
      )}

      {step === 2 && (
        <div className="ob-body" data-testid="onboarding-step-2">
          <div className="ob-subhead">
            <div>
              <b>第 2 步：选择工作项目（或直接随便聊聊）</b>
              <p className="muted small">选择本地 Git 仓库后，默认在隔离工作区修改，不会弄乱当前目录。</p>
            </div>
            {!inTeam && (
              <div className="ob-subhead-acts">
                <button type="button" className="btn small" disabled={addingProject} onClick={() => void handleAddProject(onScanProjects)}>
                  <Icon name="search" size={12} />扫描本机仓库…
                </button>
                <button type="button" className="btn small primary" disabled={addingProject} onClick={() => void handleAddProject(onAddProject)}>
                  <Icon name="folder" size={12} />
                  {addingProject ? "选择中…" : "添加本地项目…"}
                </button>
              </div>
            )}
          </div>

          <div className="ob-proj-grid" role="radiogroup" aria-label="选择项目或临时会话">
            {projects.map((p) => {
              const sel = !scratch && selectedProjectId === p.id;
              return (
                <button
                  key={p.id}
                  type="button"
                  role="radio"
                  aria-checked={sel}
                  className={"ob-choice-card" + (sel ? " sel" : "")}
                  onClick={() => onSelectProject(p.id)}
                >
                  <div className="ob-choice-top">
                    <Icon name={p.local_path ? "folder" : "team"} size={15} />
                    <b>{p.name}</b>
                    {sel && <span className="pill team-st-ok">已选</span>}
                  </div>
                  <div className="ob-choice-desc muted small" title={p.local_path ?? undefined}>
                    {p.local_path ? p.local_path : "团队免仓项目（基于共享知识库分析）"}
                  </div>
                </button>
              );
            })}
            <button
              type="button"
              role="radio"
              aria-checked={scratch}
              className={"ob-choice-card" + (scratch ? " sel" : "")}
              onClick={onSelectScratch}
            >
              <div className="ob-choice-top">
                <Icon name="spark" size={15} />
                <b>暂不选项目 · 随便聊聊</b>
                {scratch && <span className="pill team-st-ok">已选</span>}
              </div>
              <div className="ob-choice-desc muted small">
                不绑定代码仓库，适合零负担试跑第一条对话或整理需求
              </div>
            </button>
          </div>

          {!funnel.steps.find((s) => s.id === "git")?.status.includes("done") && funnel.steps.find((s) => s.id === "git")?.hint && (
            <HumanErrorCard
              hint={funnel.steps.find((s) => s.id === "git")!.hint!}
              stage="git"
              compact
              onAction={onAction}
            />
          )}

          <div className="ob-foot">
            <button type="button" className="btn small" onClick={() => setStep(1)}>
              上一步
            </button>
            <div className="spacer" />
            <button
              type="button"
              className="btn small primary"
              onClick={() => setStep(3)}
            >
              下一步：示例任务
              <Icon name="arrowRight" size={12} />
            </button>
          </div>
        </div>
      )}

      {step === 3 && (
        <div className="ob-body" data-testid="onboarding-step-3">
          <div className="ob-subhead">
            <div>
              <b>第 3 步：选一条安全示例任务，跑通第一单</b>
              <p className="muted small">
                以下示例默认开启「先只读分析」，不会改动任何文件。当前目标：
                <b>{scratch ? "随便聊聊（临时会话）" : selectedProject?.name ?? "未选项目（将用临时会话）"}</b>
                {" · "}Agent：<b>{selectedName}</b>
              </p>
            </div>
          </div>

          <div className="ob-sample-grid" role="radiogroup" aria-label="选择示例任务">
            {samples.map((s) => {
              const sel = activeSample?.id === s.id;
              return (
                <button
                  key={s.id}
                  type="button"
                  role="radio"
                  aria-checked={sel}
                  className={"ob-choice-card ob-sample-card" + (sel ? " sel" : "")}
                  onClick={() => setSelectedSampleId(s.id)}
                >
                  <div className="nt-sample-title">{s.title}</div>
                  <p className="nt-sample-desc">{s.desc}</p>
                  <div className="nt-sample-foot">
                    <span className="nt-sample-badge">{s.badge}</span>
                  </div>
                </button>
              );
            })}
          </div>

          {activeSample && (
            <div className="ob-sample-preview">
              <div className="small muted">将发送的示例指令：</div>
              <div className="small">{activeSample.prompt}</div>
            </div>
          )}

          {!canRun && (
            <div className="ob-inline-fix" role="status">
              <div className="small">
                {!selectedAgentId ? "还没有选择 Agent，示例暂时不能运行。"
                  : selectedDisc?.found === false ? `本机还没有安装 ${selectedName}，示例暂时不能运行。`
                    : `${selectedName} 还没有就绪，登录后才能运行示例。`}
                <button type="button" className="link small" onClick={() => setStep(1)}>回第 1 步处理</button>
              </div>
            </div>
          )}

          <div className="ob-foot">
            <button type="button" className="btn small" onClick={() => setStep(2)}>
              上一步
            </button>
            <button type="button" className="link small" onClick={onOpenEnvCheck}>
              先去跑 5 秒 AI 连通测试 →
            </button>
            <div className="spacer" />
            <button type="button" className="btn small" onClick={onFinish}>
              进入主界面
            </button>
            <button
              type="button"
              className="btn small"
              disabled={!activeSample}
              onClick={() => activeSample && onApplySample(activeSample, false)}
            >
              填入输入框自己改
            </button>
            <button
              type="button"
              className="btn small primary"
              disabled={busy || !activeSample || !canRun}
              onClick={() => activeSample && onApplySample(activeSample, true)}
            >
              <Icon name="arrowUp" size={12} />立即运行示例
            </button>
          </div>
        </div>
      )}
    </section>
  );
}
