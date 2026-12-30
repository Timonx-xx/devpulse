import { useEffect, useMemo, useRef, useState } from "react";
import { agentDisplayName } from "./agent";
import { RECHECK_MS, agentState, codexState, probeWithRetry } from "./agentProbe";
import { api, errText, type AgentProbe, type CodexProbe, type PilotEnvCheck } from "./api";
import { useStagedAgentProbe } from "./components/AgentProbeView";
import { invalidateModelsCache } from "./components/ModelPicker";
import { probeHint, type PilotActionKind, type PilotStage } from "./pilot";
import { actions, toast, toastError, useStore } from "./store";

// 探测结果只缓存「已就绪」；未就绪的结论随时可能过期，每次进入都重新探测
let probeCache: CodexProbe | null = null;
let envCheckCache: PilotEnvCheck | null = null;
const agentProbeCache: Record<string, AgentProbe> = {};

export function resetPilotPageCaches() {
  probeCache = null;
  envCheckCache = null;
  for (const k of Object.keys(agentProbeCache)) delete agentProbeCache[k];
}

/** 当前选用的 Agent：沿用上次明确选过且仍可用的，否则留空由用户选择。 */
export function useSelectedAgent() {
  const agents = useStore((s) => s.agents);
  const discovered = useStore((s) => s.discoveredAgents);
  const enabledAgents = useMemo(() => agents.filter((a) => a.enabled), [agents]);
  const defaultAgentId = useMemo(() => {
    const saved = localStorage.getItem("dp.lastAgent")?.trim();
    if (saved && enabledAgents.some((a) => a.id === saved)) {
      const disc = discovered.find((d) => d.id === saved);
      if (!disc || disc.found) return saved;
    }
    return "";
  }, [enabledAgents, discovered]);
  const [agentId, setAgentId] = useState<string>(defaultAgentId);

  useEffect(() => {
    if (agentId && enabledAgents.length > 0 && !enabledAgents.some((a) => a.id === agentId)) {
      setAgentId(defaultAgentId);
    } else if (!agentId && defaultAgentId) {
      setAgentId(defaultAgentId);
    }
  }, [enabledAgents, agentId, defaultAgentId]);

  const selectAgent = (id: string) => {
    setAgentId(id);
    if (id) localStorage.setItem("dp.lastAgent", id);
  };
  return { agentId, selectAgent };
}

/** 环境检测与所选 Agent 的就绪状态；全屏引导与新任务页共用。 */
export function useAgentReadiness(agentId: string) {
  const agents = useStore((s) => s.agents);
  const discovered = useStore((s) => s.discoveredAgents);
  const [probe, setProbe] = useState<CodexProbe | null>(probeCache);
  const [otherProbe, setOtherProbe] = useState<AgentProbe | null>(() => agentProbeCache[agentId] ?? null);
  const [agentProbing, setAgentProbing] = useState(false);
  const manualProbe = useStagedAgentProbe(agentId);
  const [manualRechecking, setManualRechecking] = useState(false);
  const [agentsScanning, setAgentsScanning] = useState(false);
  const [envCheck, setEnvCheck] = useState<PilotEnvCheck | null>(envCheckCache);
  const [envChecking, setEnvChecking] = useState(false);
  const [envError, setEnvError] = useState<string | null>(null);
  const [lastFailure, setLastFailure] = useState<{ stage: PilotStage; raw: string } | null>(null);

  const activeDisc = agentId ? discovered.find((d) => d.id === agentId) : undefined;
  const activeCfg = agentId ? agents.find((a) => a.id === agentId) : undefined;
  const activeName = activeCfg?.name ?? agentDisplayName(agentId, agents);

  const runEnvCheck = async (force = false) => {
    if (!force && envCheckCache) {
      setEnvCheck(envCheckCache);
      return;
    }
    if (!api.pilotEnvCheck) return;
    setEnvChecking(true);
    setEnvError(null);
    try {
      const res = await api.pilotEnvCheck();
      envCheckCache = res;
      setEnvCheck(res);
    } catch (e) {
      setEnvError(errText(e));
    } finally {
      setEnvChecking(false);
    }
  };

  useEffect(() => {
    void runEnvCheck(false);
  }, []);

  useEffect(() => {
    if (discovered.length === 0) {
      setAgentsScanning(true);
      actions.scanAgents().catch(() => {}).finally(() => setAgentsScanning(false));
    }
  }, [discovered.length]);

  const agentFound = Boolean(agentId) && Boolean(discovered.find((d) => d.id === agentId)?.found);
  const probeRun = useRef(0);
  /** quiet：后台复检，期间保留当前结论不闪动 */
  const runProbe = async (quiet = false) => {
    if (!agentId) {
      setAgentProbing(false);
      return;
    }
    const run = ++probeRun.current;
    const alive = () => probeRun.current === run;
    if (!quiet) setAgentProbing(true);
    if (agentId === "codex") {
      const p = quiet ? await api.codexProbe().catch(() => null) : await probeWithRetry(() => api.codexProbe(), codexState, alive);
      if (!alive()) return;
      probeCache = p && codexState(p) === "ready" ? p : null;
      if (p) {
        setProbe(p);
        actions.setAgentProbe?.("codex", {
          id: "codex",
          name: "Codex",
          driver: "codex_app_server",
          found: p.found,
          ok: codexState(p) === "ready",
          state: codexState(p),
          binary_path: p.binary_path,
          version: p.version,
          account_summary: p.account_type,
          protocol_info: p.app_server_ok ? "codex app-server JSON-RPC" : null,
          capabilities: [],
          error: p.error,
          elapsed_ms: p.elapsed_ms,
        });
      }
    } else {
      const p = quiet ? await api.agentProbe(agentId).catch(() => null) : await probeWithRetry(() => api.agentProbe(agentId), agentState, alive);
      if (!alive()) return;
      if (p && agentState(p) === "ready") agentProbeCache[agentId] = p; else delete agentProbeCache[agentId];
      if (p) {
        setOtherProbe(p);
        actions.setAgentProbe?.(agentId, p);
      }
    }
    setAgentProbing(false);
  };

  useEffect(() => {
    if (!agentId) {
      setProbe(null);
      setOtherProbe(null);
      setAgentProbing(false);
      return;
    }
    const cached = agentId === "codex" ? probeCache : agentProbeCache[agentId];
    if (agentId === "codex") setProbe(probeCache); else setOtherProbe(cached as AgentProbe ?? null);
    if (!cached && agentFound) void runProbe();
    else setAgentProbing(false);
    return () => { probeRun.current++; };
  }, [agentId, agentFound]);

  const probeState = !agentId || agentProbing ? null : agentId === "codex" ? probe && codexState(probe) : otherProbe?.id === agentId ? agentState(otherProbe) : null;
  const agentHint = agentId && probeState && probeState !== "ready"
    ? probeHint(probeState, (agentId === "codex" ? probe?.error : otherProbe?.error) ?? null, {
        os: envCheck?.os, agentName: activeName,
        installHint: activeDisc?.install_hint ?? "", loginHint: activeDisc?.login_hint ?? "",
      })
    : null;
  // 未就绪时自动复检：登录或安装完成后回到窗口即恢复，不必手动点
  useEffect(() => {
    if (!agentId || !probeState || probeState === "ready") return;
    const again = () => { void runProbe(true); };
    window.addEventListener("focus", again);
    const timer = setInterval(again, RECHECK_MS);
    return () => { window.removeEventListener("focus", again); clearInterval(timer); };
  }, [probeState, agentId]);

  /** true 已就绪；false 未安装或未登录；null 还不能确认 */
  const agentReady: boolean | null = !agentId
    ? false
    : probeState === "ready"
      ? true
      : agentProbing || probeState === "unavailable"
        ? null
        : probeState
          ? false
          : activeDisc && !activeDisc.found
            ? false
            : null;

  const applyProbeOutcome = (res: AgentProbe) => {
    if (res.id === "codex") {
      const mapped: CodexProbe = {
        state: res.state ?? (res.ok ? "ready" : res.found ? "unavailable" : "not_found"),
        found: res.found,
        binary_path: res.binary_path,
        native: true,
        version: res.version,
        app_server_ok: res.ok,
        account_type: res.account_summary,
        plan_type: null,
        logged_in: res.ok,
        error: res.error,
        elapsed_ms: res.elapsed_ms,
      };
      probeCache = mapped.state === "ready" ? mapped : null;
      setProbe(mapped);
    } else {
      if (agentState(res) === "ready") agentProbeCache[res.id] = res;
      else delete agentProbeCache[res.id];
      setOtherProbe(res);
    }
  };

  const recheck = async (relaxTimeout = false) => {
    if (manualRechecking || manualProbe.state.running) return;
    envCheckCache = null;
    probeCache = null;
    delete agentProbeCache[agentId];
    invalidateModelsCache(agentId);
    setManualRechecking(true);
    setAgentsScanning(true);
    try {
      const [, , res] = await Promise.all([
        runEnvCheck(true),
        actions.scanAgents(true).catch(() => []),
        manualProbe.runProbe({ relaxTimeout, notifyToast: true }),
      ]);
      if (res) {
        applyProbeOutcome(res);
        if (res.ok) setLastFailure(null);
      }
    } finally {
      setAgentsScanning(false);
      setManualRechecking(false);
    }
  };

  /** 处理两处共用的修复动作；返回 false 表示由页面自行处理。 */
  const runAction = async (kind: PilotActionKind): Promise<boolean> => {
    switch (kind) {
      case "recheck":
      case "repair_codex_config":
        await recheck();
        return true;
      case "enable_git_longpaths":
        try {
          const git = await api.gitEnableLongpaths();
          envCheckCache = envCheck ? { ...envCheck, git } : null;
          await runEnvCheck(true);
          if (git.longpaths_enabled) {
            setLastFailure(null);
            toast("已开启 Windows Git 长路径支持", "git config --global core.longpaths true 已生效", "success");
          } else {
            toast("长路径配置尚未生效", "请检查全局 .gitconfig 权限后在终端执行 git config --global core.longpaths true", "warn");
          }
        } catch (e) {
          toastError(e, "开启 Git 长路径失败");
        }
        return true;
      case "enable_agents":
        try {
          await api.agentsEnableDetected();
          await actions.scanAgents();
          toast("已启用本机发现的 Agent", "现在可以直接派活了", "success");
        } catch (e) {
          toastError(e, "启用 Agent 失败");
        }
        return true;
      default:
        return false;
    }
  };

  return {
    probe, otherProbe, agentProbing, probeState, agentHint, agentReady,
    manualProbe, manualRechecking, agentsScanning,
    envCheck, envChecking, envError,
    lastFailure, setLastFailure,
    activeDisc, activeCfg, activeName, agentFound,
    applyProbeOutcome, recheck, runAction,
  };
}
