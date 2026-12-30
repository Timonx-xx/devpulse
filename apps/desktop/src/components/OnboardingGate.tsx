import { useEffect, useMemo, useState } from "react";
import { useAgentReadiness, useSelectedAgent } from "../agentReadiness";
import { completeOnboarding, enableNewUserSampleTasks, queueSampleRun, dismissSampleTasks, type SampleTaskTemplate } from "../onboarding";
import { EnvCheckPage } from "../pages/EnvCheckPage";
import { api } from "../api";
import { addProjectFlow } from "../pages/NewTaskPage";
import { scanReposFlow } from "./RepoScanDialog";
import { buildPilotFunnel, humanizePilotError, type PilotActionKind } from "../pilot";
import { validProjectId } from "../projects";
import { actions, activeSpaceOf, scopedProjectsOf, toastError, useStore, type View } from "../store";
import { openFeedbackDialog } from "./FeedbackDialog";
import { Icon } from "./Icon";
import { OnboardingWizard } from "./OnboardingWizard";
import { HumanErrorCard } from "./PilotChecklist";

/** first 首次安装；reopen 用户从设置等入口重新打开 */
export type OnboardingMode = "first" | "reopen";

/**
 * 全屏引导：主界面打开前独占整个窗口，走完或跳过后才进入主界面。
 * 环境自检在引导内打开，返回后停留在原来的步骤；加入团队、管理 Agent 等需要离开的操作视为结束引导。
 */
export function OnboardingGate({ mode, onExit }: { mode: OnboardingMode; onExit: (next?: View) => void }) {
  const inTeam = useStore(activeSpaceOf)?.kind === "team";
  const spaceProjects = useStore(scopedProjectsOf);
  const projects = useMemo(() => (inTeam ? spaceProjects : spaceProjects.filter((p) => !!p.local_path)), [spaceProjects, inTeam]);
  const agents = useStore((s) => s.agents);
  const discovered = useStore((s) => s.discoveredAgents);
  const tasks = useStore((s) => s.tasks);
  const briefs = useStore((s) => s.briefs);

  const { agentId: enabledId, selectAgent } = useSelectedAgent();
  /** 点了还没安装的 Agent：只用来展示安装指引，装好后自动选中 */
  const [pendingId, setPendingId] = useState("");
  const agentId = pendingId || enabledId;
  const ready = useAgentReadiness(agentId);
  const { lastFailure, setLastFailure, envCheck, activeDisc, activeName } = ready;
  const [projectId, setProjectId] = useState(() => localStorage.getItem("dp.lastProject") ?? "");
  const [scratch, setScratch] = useState(false);
  const [envOpen, setEnvOpen] = useState(false);

  useEffect(() => {
    setProjectId((cur) => validProjectId(projects, cur));
  }, [projects, projectId]);

  /** 内置 Agent 默认停用，选中已安装的即启用 */
  const chooseAgent = async (id: string) => {
    if (!discovered.find((d) => d.id === id)?.found) {
      setPendingId(id);
      return;
    }
    try {
      if (!agents.find((a) => a.id === id)?.enabled) {
        actions.patchDiscoveredAgentEnabled(id, true, await api.agentsToggle(id, true));
      }
      selectAgent(id);
      setPendingId("");
    } catch (e) {
      toastError(e, "启用 Agent 失败");
    }
  };
  const pendingFound = Boolean(pendingId) && Boolean(discovered.find((d) => d.id === pendingId)?.found);
  useEffect(() => {
    if (pendingFound) void chooseAgent(pendingId);
  }, [pendingFound]);

  const funnel = buildPilotFunnel({
    env: envCheck,
    envChecking: ready.envChecking,
    envError: ready.envError,
    discoveredAgents: discovered,
    agentsScanning: ready.agentsScanning,
    selectedAgentId: agentId,
    codexProbe: ready.probe,
    agentProbe: ready.otherProbe,
    agentProbing: ready.agentProbing,
    projects,
    selectedProjectId: projectId,
    inTeam,
    scratch,
    tasks,
    briefs,
    lastFailure,
  });
  const failureHint = lastFailure
    ? humanizePilotError(lastFailure.raw, lastFailure.stage, {
        os: envCheck?.os,
        agentName: activeName,
        installHint: activeDisc?.install_hint,
        loginHint: activeDisc?.login_hint,
      })
    : null;

  const exit = (next?: View) => {
    if (!scratch && projectId) localStorage.setItem("dp.lastProject", projectId);
    completeOnboarding().catch(() => {});
    onExit(next);
  };
  const keepSamples = () => {
    if (mode === "first" && tasks.length === 0) enableNewUserSampleTasks();
  };
  /** 首次使用带着所选项目进入新任务页；重新打开的回到原来的页面。 */
  const enterMain = () => {
    keepSamples();
    exit(mode === "first" ? { kind: "new", projectId: projectId || undefined, scratch } : undefined);
  };

  const chooseProject = (id: string) => {
    setScratch(false);
    setProjectId(id);
    setLastFailure(null);
  };
  const chooseScratch = () => {
    setScratch(true);
    setLastFailure(null);
  };
  const addProject = () => addProjectFlow((raw) => setLastFailure({ stage: "project", raw }), { skipScaffoldPrompt: true });

  const applySample = (sample: SampleTaskTemplate, runNow: boolean) => {
    const useScratch = Boolean(sample.scratchOnly) || scratch || !projectId;
    if (runNow) {
      dismissSampleTasks();
      queueSampleRun();
    } else {
      keepSamples();
    }
    exit({ kind: "new", prompt: sample.prompt, readOnly: sample.readOnly, scratch: useScratch, projectId: useScratch ? undefined : projectId });
  };

  const onAction = async (kind: PilotActionKind) => {
    if (await ready.runAction(kind)) return;
    switch (kind) {
      case "open_agents":
        exit({ kind: "settings", pane: "engine" });
        break;
      case "open_team":
        exit({ kind: "team" });
        break;
      case "add_project": {
        const id = await addProject();
        if (id) chooseProject(id);
        break;
      }
      case "use_scratch":
        chooseScratch();
        break;
      case "open_feedback": {
        const hint = failureHint ?? funnel.firstBlocker?.hint;
        openFeedbackDialog({
          stage: lastFailure?.stage ?? (funnel.firstBlocker?.id === "git" ? "git" : "agent"),
          category: "onboarding",
          agentId,
          phenomenon: hint?.summary,
          hintSummary: hint?.summary,
          errorRaw: lastFailure?.raw ?? hint?.raw,
        });
        break;
      }
    }
  };

  return (
    <main className="ob-gate" data-testid="onboarding-gate" aria-label="首次使用引导">
      <div className="ob-gate-bar" data-tauri-drag-region />
      <div className="ob-gate-scroll">
        {envOpen && (
          <div className="ob-gate-stage ob-gate-env">
            <div>
              <button type="button" className="btn small" onClick={() => setEnvOpen(false)}>
                <Icon name="chevron" size={12} className="ob-back-ic" />返回引导
              </button>
            </div>
            <EnvCheckPage inOnboarding onNavigatePane={(pane) => exit({ kind: "settings", pane })} onGo={exit} />
          </div>
        )}
        <div className="ob-gate-stage" style={envOpen ? { display: "none" } : undefined}>
          <OnboardingWizard
            agents={agents}
            discovered={discovered}
            selectedAgentId={agentId}
            onSelectAgent={(id) => void chooseAgent(id)}
            scanning={ready.agentsScanning}
            agentReady={ready.agentReady}
            agentProbing={ready.agentProbing}
            agentHint={ready.agentHint}
            funnel={funnel}
            projects={projects}
            selectedProjectId={projectId}
            scratch={scratch}
            inTeam={inTeam}
            busy={ready.envChecking || ready.agentsScanning || ready.agentProbing || ready.manualRechecking || ready.manualProbe.state.running}
            onSelectProject={chooseProject}
            onSelectScratch={chooseScratch}
            onAddProject={addProject}
            onScanProjects={scanReposFlow}
            onAction={onAction}
            onOpenEnvCheck={() => setEnvOpen(true)}
            onOpenTeamConnect={() => exit({ kind: "team", connect: true })}
            onApplySample={applySample}
            onFinish={enterMain}
            onSkip={enterMain}
            skipLabel={mode === "reopen" ? "关闭引导" : undefined}
          />
          {lastFailure && failureHint && (
            <HumanErrorCard
              agentId={agentId}
              agentName={activeName}
              hint={failureHint}
              stage={lastFailure.stage}
              onAction={onAction}
              onProbeResult={(res) => {
                ready.applyProbeOutcome(res);
                if (res.ok) setLastFailure(null);
              }}
              onDismiss={() => setLastFailure(null)}
            />
          )}
        </div>
      </div>
    </main>
  );
}
