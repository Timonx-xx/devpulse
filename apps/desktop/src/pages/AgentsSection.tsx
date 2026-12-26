import { AgentSetup } from "../components/AgentSetup";
import { AgentProbePanel, defaultPendingStages, formatProbeMs } from "../components/AgentProbeView";
import { AgentMark } from "../components/AgentMark";
import { CodexConfigFixer } from "../components/CodexConfigFixer";
import { humanizePilotError } from "../pilot";
import { useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  formatBytes,
  type AcpAdaptiveStatus,
  type AgentConfig,
  type AgentDiscovery,
  type AgentDriver,
  type AgentExtensionOverrides,
  type AgentNativeProfile,
  type AgentOverrideScope,
  type AgentProbe,
  type AgentProbeStageEvent,
  type AgentUpgradeResult,
  type AgentVersionInfo,
  type EngineSettings,
  type ExplorerTier,
  type IgnoredConflictEntry,
  type NativeConflictItem,
  type ProbeStageResult,
  type ProxyEnvInspection,
  type RuleArbitrationMode,
} from "../api";
import { actions, getState, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { formatTokenBrief } from "../components/KbContextBill";
import { setExpertFlag, useExpertFlag } from "../expertMode";
import { effortLabel, invalidateModelsCache, useModels } from "../components/ModelPicker";
import { choiceKey, fitEffort, saveChoice } from "../modelChoice";
import { Select, type Option } from "../components/Select";

function fmtVer(ver?: string | null): string | null {
  if (!ver) return null;
  const s = ver.trim();
  if (!s) return null;
  return /^\d/.test(s) ? `v${s}` : s;
}

const DRIVER_OPTIONS: { value: AgentDriver; label: string; hint: string }[] = [
  { value: "acp", label: "ACP 统一驱动", hint: "Agent Client Protocol stdio JSON-RPC（推荐）" },
  { value: "claude_stream", label: "原生 Claude Stream", hint: "claude -p --output-format stream-json" },
  { value: "grok_stream", label: "原生 Grok Stream", hint: "grok -p --output-format stream-json" },
  { value: "codex_app_server", label: "原生 Codex App-Server", hint: "codex app-server JSON-RPC" },
];

const PROXY_SOURCE_LABEL: Record<string, string> = {
  process_env: "进程环境变量",
  windows_registry_env: "Windows 环境变量",
  windows_system_proxy: "Windows 系统代理",
  macos_system_proxy: "macOS 系统代理",
  none: "直连（未配置代理）",
};

function isAgentLoggedIn(probe?: AgentProbe | null): boolean {
  if (!probe) return false;
  return Boolean(probe.ok || probe.state === "ready");
}

function loginRank(probe?: AgentProbe | null): number {
  if (!probe) return 1;
  if (probe.ok || probe.state === "ready") return 0;
  if (probe.state === "not_logged_in") return 2;
  return 3;
}

function formatProxyEndpoints(proxy: ProxyEnvInspection): string[] {
  const parts: string[] = [];
  if (proxy.https_proxy) parts.push(`HTTPS ${proxy.https_proxy}`);
  if (proxy.http_proxy && proxy.http_proxy !== proxy.https_proxy) parts.push(`HTTP ${proxy.http_proxy}`);
  if (proxy.all_proxy) parts.push(`ALL ${proxy.all_proxy}`);
  return parts;
}

const EMPTY_PROBES: Record<string, AgentProbe> = {};

function buildAgentConfig(item: AgentDiscovery, patch: Partial<AgentConfig> = {}): AgentConfig {
  return {
    id: item.id,
    name: item.name,
    vendor: item.vendor,
    builtin: item.builtin,
    enabled: item.enabled,
    driver: item.driver,
    explorer_tier: item.explorer_tier ?? "guided_explorer",
    command: item.command ?? null,
    args: item.args ?? [],
    default_model: item.default_model ?? null,
    default_effort: item.default_effort ?? null,
    custom_models: item.custom_models ?? [],
    ...patch,
  };
}

export function AgentsSection({
  s,
  save,
  initialAgentId,
  initialProjectId,
  initialTab,
  focusAt,
}: {
  s: EngineSettings;
  save: (next: EngineSettings) => void;
  initialAgentId?: string;
  initialProjectId?: string;
  initialTab?: ResourceTab;
  focusAt?: number;
}) {
  const discovered = useStore((st) => st.discoveredAgents);
  const storedProbes = useStore((st) => st.agentProbes) ?? EMPTY_PROBES;
  const [localProbes, setLocalProbes] = useState<Record<string, AgentProbe>>({});
  const probes = useMemo(
    () => (Object.keys(localProbes).length > 0 ? { ...storedProbes, ...localProbes } : storedProbes),
    [storedProbes, localProbes],
  );
  const recordProbe = (id: string, res: AgentProbe) => {
    if (typeof actions.setAgentProbe === "function") {
      actions.setAgentProbe(id, res);
    } else {
      setLocalProbes((prev) => ({ ...prev, [id]: res }));
    }
  };
  const versions = useStore((st) => st.agentVersions);
  const versionsChecking = useStore((st) => st.agentVersionsChecking);
  const upgrading = useStore((st) => st.agentUpgrading);
  const [scanning, setScanning] = useState(false);
  const [checkingId, setCheckingId] = useState<string | null>(null);
  const [selectedId, setSelectedId] = useState<string | null>(() => initialAgentId ?? null);
  const [showUninstalled, setShowUninstalled] = useState(false);
  const [bgProbing, setBgProbing] = useState<Record<string, boolean>>({});
  const bgProbedRef = useRef(new Set<string>());
  const [probeStages, setProbeStages] = useState<Record<string, ProbeStageResult[]>>({});
  const [probeElapsed, setProbeElapsed] = useState<Record<string, number>>({});
  const [probeRelaxed, setProbeRelaxed] = useState<Record<string, boolean>>({});
  const [probeErrors, setProbeErrors] = useState<Record<string, string | null>>({});
  const [manualProbedIds, setManualProbedIds] = useState<Record<string, boolean>>({});
  const [probingId, setProbingId] = useState<string | null>(null);
  const activeProbeRef = useRef<{ agentId: string; probeId: string; startedAt: number } | null>(null);
  const [upgradeResults, setUpgradeResults] = useState<Record<string, AgentUpgradeResult>>({});
  const [expandedLogs, setExpandedLogs] = useState<Record<string, boolean>>({});
  const [showAdd, setShowAdd] = useState(false);
  const [profiles, setProfiles] = useState<Record<string, AgentNativeProfile>>({});
  const [resTab, setResTab] = useState<ResourceTab>(() => initialTab ?? "rules");

  useEffect(() => {
    if (initialAgentId) {
      setSelectedId(initialAgentId);
      setResTab(initialTab ?? "conflicts");
    }
  }, [initialAgentId, initialTab, focusAt]);

  const runScan = async (silent = false, checkVersions = false, forceRefresh = false) => {
    setScanning(true);
    try {
      const list = await actions.scanAgents(forceRefresh);
      if (forceRefresh) {
        bgProbedRef.current.clear();
      }
      if (!silent) {
        const foundCount = list.filter((a) => a.found).length;
        toast("Agent 扫描完成", `找到 ${foundCount} 个已安装的 Agent`, "success");
      }
      if (checkVersions) {
        void actions.checkAgentVersions(true);
      }
    } catch (e) {
      toastError(e, "扫描 Agent 失败");
    } finally {
      setScanning(false);
    }
  };

  useEffect(() => {
    const needInitialVersionCheck = Object.keys(getState().agentVersions).length === 0;
    runScan(true, needInitialVersionCheck, false);
  }, []);

  const enabledList = useMemo(() => discovered.filter((a) => a.enabled), [discovered]);
  const effectiveDefaultAgent = useMemo(() => {
    if (s.default_agent && enabledList.some((a) => a.id === s.default_agent)) return s.default_agent;
    return enabledList[0]?.id ?? "codex";
  }, [s.default_agent, enabledList]);

  // 后台轻量探测已安装 Agent 的登录态与代理状态（每项至多探测一次，不弹打扰提示）
  const installedIdsKey = useMemo(
    () => discovered.filter((a) => a.found).map((a) => a.id).join(","),
    [discovered],
  );
  useEffect(() => {
    if (typeof api.agentProbe !== "function") return;
    const curProbes = getState().agentProbes ?? EMPTY_PROBES;
    const ids = installedIdsKey
      .split(",")
      .filter(Boolean)
      .filter((id) => !curProbes[id] && !bgProbedRef.current.has(id));
    if (ids.length === 0) return;

    let live = true;
    const queue = [...ids];
    for (const id of queue) bgProbedRef.current.add(id);

    const worker = async () => {
      while (live && queue.length > 0) {
        const id = queue.shift()!;
        if (!live) return;
        setBgProbing((prev) => ({ ...prev, [id]: true }));
        try {
          const res = await api.agentProbe(id);
          if (live && res && typeof res.id === "string") {
            recordProbe(id, res);
          }
        } catch {
          // 后台静默探测失败不弹报错，用户可进入详情页点重新检测
        } finally {
          if (live) {
            setBgProbing((prev) => {
              if (!prev[id]) return prev;
              const next = { ...prev };
              delete next[id];
              return next;
            });
          }
        }
      }
    };

    const concurrency = Math.min(2, queue.length);
    for (let i = 0; i < concurrency; i++) {
      void worker();
    }
    return () => {
      live = false;
    };
  }, [installedIdsKey]);

  const installedList = useMemo(() => {
    const order = new Map(discovered.map((a, idx) => [a.id, idx]));
    return discovered
      .filter((a) => a.found)
      .sort((a, b) => {
        const lr = loginRank(probes[a.id]) - loginRank(probes[b.id]);
        if (lr !== 0) return lr;
        const en = Number(b.enabled) - Number(a.enabled);
        if (en !== 0) return en;
        const def = Number(b.id === effectiveDefaultAgent) - Number(a.id === effectiveDefaultAgent);
        if (def !== 0) return def;
        return (order.get(a.id) ?? 0) - (order.get(b.id) ?? 0);
      });
  }, [discovered, probes, effectiveDefaultAgent]);

  const uninstalledList = useMemo(() => {
    const order = new Map(discovered.map((a, idx) => [a.id, idx]));
    return discovered
      .filter((a) => !a.found)
      .sort((a, b) => Number(b.enabled) - Number(a.enabled) || (order.get(a.id) ?? 0) - (order.get(b.id) ?? 0));
  }, [discovered]);

  const loggedInCount = useMemo(
    () => installedList.filter((a) => isAgentLoggedIn(probes[a.id])).length,
    [installedList, probes],
  );

  // 共享本机代理观测（系统/环境代理对全部本机 Agent 同源）
  const sharedProxyCheck = useMemo<ProxyEnvInspection | null>(() => {
    for (const p of Object.values(probes)) {
      if (p?.diagnostics?.proxy_check) return p.diagnostics.proxy_check;
    }
    return null;
  }, [probes]);

  // 列表内显示冲突轻提醒：逐个读取已启用已安装 Agent 的全局配置（后端按文件指纹缓存）
  const profileIds = enabledList.filter((a) => a.found).map((a) => a.id).join(",");
  useEffect(() => {
    let live = true;
    void (async () => {
      for (const id of profileIds.split(",").filter(Boolean)) {
        const p = await api.agentProfileInspect(id, null, false).catch(() => null);
        if (!live) return;
        if (p) setProfiles((prev) => ({ ...prev, [id]: p }));
      }
    })();
    return () => { live = false; };
  }, [profileIds]);

  const checkOneVersion = async (id: string) => {
    setCheckingId(id);
    try {
      await actions.checkAgentVersions(false, id);
    } finally {
      setCheckingId(null);
    }
  };

  const runUpgrade = async (item: AgentDiscovery) => {
    try {
      const res = await actions.upgradeAgent(item.id);
      setUpgradeResults((prev) => ({ ...prev, [item.id]: res }));
      invalidateModelsCache(item.id);
      if (!res.ok && res.output) {
        setExpandedLogs((prev) => ({ ...prev, [item.id]: true }));
      }
    } catch (e) {
      toastError(e, `升级 ${item.name} 失败`);
    }
  };

  const toggleAgent = async (item: AgentDiscovery, nextEnabled: boolean) => {
    try {
      const nextAgents = await api.agentsToggle(item.id, nextEnabled);
      // ARC-01：原地更新状态，绝不再触发 21 路子进程全量扫描
      actions.patchDiscoveredAgentEnabled(item.id, nextEnabled, nextAgents);
      toast(nextEnabled ? `已启用 ${item.name}` : `已停用 ${item.name}`, item.binary_path ?? undefined, "success");
    } catch (e) {
      toastError(e, "更新 Agent 状态失败");
    }
  };

  useEffect(() => {
    if (!probingId) return;
    const timer = setInterval(() => {
      const cur = activeProbeRef.current;
      if (cur && cur.agentId === probingId) {
        setProbeElapsed((prev) => ({ ...prev, [probingId]: Date.now() - cur.startedAt }));
      }
    }, 150);
    return () => clearInterval(timer);
  }, [probingId]);

  const probeOne = async (id: string, relaxTimeout = false, opts?: { refreshScanAndVersion?: boolean }) => {
    const probeId = `settings-${id}-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
    activeProbeRef.current = { agentId: id, probeId, startedAt: Date.now() };
    setProbingId(id);
    setManualProbedIds((prev) => ({ ...prev, [id]: true }));
    setProbeStages((prev) => ({ ...prev, [id]: defaultPendingStages(id) }));
    setProbeElapsed((prev) => ({ ...prev, [id]: 0 }));
    setProbeRelaxed((prev) => ({ ...prev, [id]: relaxTimeout }));
    setProbeErrors((prev) => ({ ...prev, [id]: null }));

    let unlisten: (() => void) | null = null;
    try {
      unlisten = await listen<AgentProbeStageEvent>("dp-agent-probe-stage", (ev) => {
        const p = ev.payload;
        if (!p || p.agent_id !== id) return;
        if (p.probe_id && p.probe_id !== probeId) return;
        if (p.stages?.length) {
          setProbeStages((prev) => ({ ...prev, [id]: p.stages }));
        }
        setProbeElapsed((prev) => ({ ...prev, [id]: Math.max(prev[id] ?? 0, p.elapsed_ms ?? 0) }));
        setProbeRelaxed((prev) => ({ ...prev, [id]: p.cold_start_relaxed }));
      }).catch(() => null);

      if (opts?.refreshScanAndVersion) {
        invalidateModelsCache(id);
        await actions.scanAgents(true).catch(() => []);
      }

      const res = await api.agentProbe(id, { probeId, relaxTimeout });
      if (res && typeof res.id === "string") {
        recordProbe(id, res);
      }
      if (res.stages?.length) {
        setProbeStages((prev) => ({ ...prev, [id]: res.stages! }));
      }
      setProbeElapsed((prev) => ({ ...prev, [id]: res.elapsed_ms }));
      setProbeRelaxed((prev) => ({ ...prev, [id]: Boolean(res.cold_start_relaxed) }));
      setProbeErrors((prev) => ({ ...prev, [id]: res.ok ? null : (res.diagnostics?.root_cause_summary ?? res.error) }));
      if (opts?.refreshScanAndVersion) {
        void actions.checkAgentVersions(true, id);
      }
      if (res.ok) {
        toast(`${res.name} 检测通过（${formatProbeMs(res.elapsed_ms)}）`, res.account_summary ?? res.protocol_info ?? undefined, "success");
      } else {
        const failedStageLabel = res.stages?.find((st) => st.id === res.failed_stage)?.label ?? res.failed_stage;
        toast(
          `${res.name} 检测失败${failedStageLabel ? `（${failedStageLabel}）` : ""} · ${formatProbeMs(res.elapsed_ms)}`,
          res.diagnostics?.root_cause_summary ?? res.error ?? "请查看下方诊断信息",
          "warn",
        );
      }
    } catch (e) {
      setProbeErrors((prev) => ({ ...prev, [id]: errText(e) }));
      toastError(e, "探测失败");
    } finally {
      unlisten?.();
      if (activeProbeRef.current?.probeId === probeId) {
        activeProbeRef.current = null;
      }
      setProbingId((cur) => (cur === id ? null : cur));
    }
  };

  const removeCustom = async (item: AgentDiscovery) => {
    const ok = await confirmDialog(
      `删除自定义 Agent「${item.name}」`,
      <p>移除后仍保留历史任务。</p>,
      { danger: true, okText: "删除" },
    );
    if (!ok) return;
    try {
      const nextAgents = await api.agentsRemove(item.id);
      invalidateModelsCache(item.id);
      actions.removeDiscoveredAgent(item.id, nextAgents);
      if (selectedId === item.id) setSelectedId(null);
      toast("已删除自定义 Agent", item.name, "success");
    } catch (e) {
      toastError(e, "删除失败");
    }
  };

  const setDefaultAgent = (id: string) => {
    // model / effort 只属于 Codex，不随默认 Agent 改写
    save({ ...s, default_agent: id });
  };

  const selectedItem = useMemo(
    () => (selectedId ? discovered.find((a) => a.id === selectedId) ?? null : null),
    [selectedId, discovered],
  );

  // 点击某 Agent 进入二级详情页
  if (selectedItem) {
    const ver = versions[selectedItem.id];
    const pr = probes[selectedItem.id];
    const isUpgrading = Boolean(upgrading[selectedItem.id]);
    const isCheckingOne =
      checkingId === selectedItem.id || (versionsChecking && !ver && selectedItem.found);
    const isProbingThis = probingId === selectedItem.id || Boolean(bgProbing[selectedItem.id]);
    const isDef = selectedItem.id === effectiveDefaultAgent;

    return (
      <AgentDetailPage
        item={selectedItem}
        isDef={isDef}
        ver={ver}
        probe={pr}
        sharedProxyCheck={sharedProxyCheck}
        isUpgrading={isUpgrading}
        isCheckingVersion={isCheckingOne}
        isProbing={isProbingThis}
        manualProbing={probingId === selectedItem.id}
        manualProbed={Boolean(manualProbedIds[selectedItem.id])}
        probeElapsedMs={probeElapsed[selectedItem.id] ?? pr?.elapsed_ms ?? 0}
        probeStages={probeStages[selectedItem.id] ?? pr?.stages ?? []}
        probeRelaxed={probeRelaxed[selectedItem.id] ?? pr?.cold_start_relaxed ?? false}
        probeError={probeErrors[selectedItem.id] ?? null}
        upgradeResult={upgradeResults[selectedItem.id]}
        logExpanded={Boolean(expandedLogs[selectedItem.id])}
        resTab={resTab}
        initialProjectId={selectedItem.id === initialAgentId ? initialProjectId : undefined}
        focusAt={focusAt}
        onBack={() => setSelectedId(null)}
        onToggle={(nextEnabled) => void toggleAgent(selectedItem, nextEnabled)}
        onSetDefault={() => setDefaultAgent(selectedItem.id)}
        onRemove={() => void removeCustom(selectedItem)}
        onRecheck={(relax = false) => void probeOne(selectedItem.id, relax, { refreshScanAndVersion: true })}
        onCheckVersion={() => void checkOneVersion(selectedItem.id)}
        onUpgrade={() => void runUpgrade(selectedItem)}
        onToggleLog={() =>
          setExpandedLogs((prev) => ({ ...prev, [selectedItem.id]: !prev[selectedItem.id] }))
        }
        onCloseUpgradeResult={() =>
          setUpgradeResults((prev) => {
            const next = { ...prev };
            delete next[selectedItem.id];
            return next;
          })
        }
        onResTab={setResTab}
        onGlobalProfile={(p) => setProfiles((prev) => ({ ...prev, [selectedItem.id]: p }))}
      />
    );
  }

  const renderAgentRow = (item: AgentDiscovery) => {
    const pr = probes[item.id];
    const ver = versions[item.id];
    const isUpgrading = Boolean(upgrading[item.id]);
    const isCheckingBg = Boolean(bgProbing[item.id]) || probingId === item.id;
    const isDef = item.id === effectiveDefaultAgent;
    const conflictCount = profiles[item.id]?.conflicts?.length ?? 0;
    const localVerText = fmtVer(ver?.current_version) ?? fmtVer(item.version);

    let statusText = "未安装";
    let statusTone: "ok" | "warn" | "muted" = "muted";
    let dotCls = "dot-off";
    if (!item.found) {
      statusText = "未安装";
      statusTone = "muted";
      dotCls = "dot-off";
    } else if (isUpgrading) {
      statusText = "升级中…";
      statusTone = "muted";
      dotCls = "dot-off";
    } else if (isCheckingBg) {
      statusText = "检测中…";
      statusTone = "muted";
      dotCls = "dot-off";
    } else if (isAgentLoggedIn(pr)) {
      statusText = "已登录";
      statusTone = "ok";
      dotCls = "dot-ok";
    } else if (pr?.state === "not_logged_in") {
      statusText = "未登录";
      statusTone = "warn";
      dotCls = "dot-w";
    } else if (pr && !pr.ok) {
      statusText = "需检查";
      statusTone = "warn";
      dotCls = "dot-w";
    } else {
      statusText = "已安装";
      statusTone = "muted";
      dotCls = "dot-off";
    }

    return (
      <div key={item.id} className="agent-row" data-agent-id={item.id}>
        <button
          type="button"
          className="agent-row-btn"
          aria-label={`查看 ${item.name} 详情`}
          onClick={() => {
            setSelectedId(item.id);
            setResTab("rules");
          }}
        >
          <AgentMark engine={item.id} />
          <span className="agent-row-main">
            <span className="agent-row-name">{item.name}</span>
            {isDef && item.enabled && <span className="agent-row-tag accent">默认</span>}
            {item.found && ver?.has_update && <span className="agent-row-tag warn">有更新</span>}
            {item.enabled && item.found && conflictCount > 0 && (
              <span
                className="agent-row-tag warn"
                onClick={(e) => {
                  e.stopPropagation();
                  setSelectedId(item.id);
                  setResTab("conflicts");
                }}
              >
                冲突 {conflictCount}
              </span>
            )}
          </span>
          <span className={`agent-row-status st-${statusTone}`}>
            {isCheckingBg || isUpgrading ? <span className="spin" /> : <span className={`dot ${dotCls}`} aria-hidden="true" />}
            <span>{statusText}</span>
            {item.found && localVerText && !isUpgrading && (
              <span className="agent-row-ver">{localVerText}</span>
            )}
          </span>
          <Icon name="chevron" size={13} className="agent-row-chev" />
        </button>
        <input
          type="checkbox"
          className="switch"
          aria-label={`启用 ${item.name}`}
          checked={item.enabled}
          onChange={(e) => void toggleAgent(item, e.target.checked)}
        />
      </div>
    );
  };

  return (
    <>
      <div className="agent-scan-acts">
        <span>
          {loggedInCount > 0
            ? `已登录 ${loggedInCount} · 已安装 ${installedList.length} · 已启用 ${enabledList.length}`
            : `已安装 ${installedList.length} · 已启用 ${enabledList.length}`}
        </span>
        <button className="btn small" disabled={scanning} onClick={() => void runScan(false, true, true)}>
          {scanning ? <><span className="spin" />扫描中…</> : <><Icon name="refresh" size={13} />重新扫描</>}
        </button>
        <button className="btn small" onClick={() => setShowAdd((v) => !v)}>
          <Icon name="plus" size={13} />
          {showAdd ? "收起添加" : "添加自定义 Agent"}
        </button>
      </div>

      {showAdd && (
        <AddCustomAgentForm
          onSaved={async () => {
            setShowAdd(false);
            await actions.scanAgents();
          }}
          onCancel={() => setShowAdd(false)}
        />
      )}

      <Group title="已安装 Agent">
        {!discovered.length && <Row label={scanning ? "正在扫描…" : "暂无 Agent"} />}
        {discovered.length > 0 && installedList.length === 0 && (
          <Row
            label="暂未检测到已安装的 Agent"
            desc="可展开下方未安装列表查看安装指引，或添加自定义 Agent 路径。"
          />
        )}
        {installedList.map(renderAgentRow)}
      </Group>

      {uninstalledList.length > 0 && (
        <div className="agent-uninstalled-card" data-testid="agent-uninstalled-group">
          <button
            type="button"
            className="agent-uninstalled-toggle"
            aria-expanded={showUninstalled}
            onClick={() => setShowUninstalled((v) => !v)}
          >
            <Icon name="chevron" size={13} />
            <span className="agent-uninstalled-title">未安装</span>
            <span className="pill">{uninstalledList.length}</span>
            <span className="agent-uninstalled-hint">{showUninstalled ? "收起" : "展开查看"}</span>
          </button>
          {showUninstalled && (
            <div className="agent-uninstalled-list" data-testid="agent-uninstalled-list">
              {uninstalledList.map(renderAgentRow)}
            </div>
          )}
        </div>
      )}

      <AcpStartupSettingsGroup s={s} save={save} />

      <Group title="默认权限" note="仅对新会话生效。">
        <div role="radiogroup" aria-label="权限">
          {([
            ["supervised", "严格监督", "每条命令和每次改动都先问你"],
            ["auto", "自动", "工作区内自动执行，联网或写到工作区外时先问你"],
            ["full_access", "完全放开", "不询问也不隔离，只在可信环境使用"],
          ] as const).map(([v, label, desc]) => (
            <label key={v} className="fr pick">
              <div className="fr-t">
                {label}
                <small>{desc}</small>
              </div>
              <input type="radio" name="mode" checked={s.mode === v} onChange={() => save({ ...s, mode: v })} />
            </label>
          ))}
        </div>
        {s.mode === "supervised" && (
          <p className="hint" style={{ margin: "8px 14px 12px" }}>
            Claude 和 Grok 会直接拒绝受限操作，如需逐次审批，请使用 Codex 或支持审批的 ACP Agent。
          </p>
        )}
      </Group>
    </>
  );
}

function AgentDetailPage({
  item,
  isDef,
  ver,
  probe,
  sharedProxyCheck,
  isUpgrading,
  isCheckingVersion,
  isProbing,
  manualProbing,
  manualProbed,
  probeElapsedMs,
  probeStages,
  probeRelaxed,
  probeError,
  upgradeResult,
  logExpanded,
  resTab,
  initialProjectId,
  focusAt,
  onBack,
  onToggle,
  onSetDefault,
  onRemove,
  onRecheck,
  onCheckVersion,
  onUpgrade,
  onToggleLog,
  onCloseUpgradeResult,
  onResTab,
  onGlobalProfile,
}: {
  item: AgentDiscovery;
  isDef: boolean;
  ver?: AgentVersionInfo;
  probe?: AgentProbe;
  sharedProxyCheck: ProxyEnvInspection | null;
  isUpgrading: boolean;
  isCheckingVersion: boolean;
  isProbing: boolean;
  manualProbing: boolean;
  manualProbed: boolean;
  probeElapsedMs: number;
  probeStages: ProbeStageResult[];
  probeRelaxed: boolean;
  probeError: string | null;
  upgradeResult?: AgentUpgradeResult;
  logExpanded: boolean;
  resTab: ResourceTab;
  initialProjectId?: string;
  focusAt?: number;
  onBack: () => void;
  onToggle: (nextEnabled: boolean) => void;
  onSetDefault: () => void;
  onRemove: () => void;
  onRecheck: (relax?: boolean) => void;
  onCheckVersion: () => void;
  onUpgrade: () => void;
  onToggleLog: () => void;
  onCloseUpgradeResult: () => void;
  onResTab: (tab: ResourceTab) => void;
  onGlobalProfile: (p: AgentNativeProfile) => void;
}) {
  const { models, loading: modelsLoading, reload: reloadModels } = useModels(item.id);
  const [savingModel, setSavingModel] = useState(false);
  const [showAdvanced, setShowAdvanced] = useState(false);
  const [showRelogin, setShowRelogin] = useState(false);

  const localVerText = fmtVer(ver?.current_version) ?? fmtVer(item.version);
  const latestVerText = fmtVer(ver?.latest_version);
  const loggedIn = isAgentLoggedIn(probe);
  const effectiveProxy = probe?.diagnostics?.proxy_check ?? sharedProxyCheck;

  const defModel = useMemo(() => models?.find((m) => m.is_default) ?? null, [models]);
  const activeModel = useMemo(
    () => (item.default_model ? models?.find((m) => m.id === item.default_model) ?? null : defModel),
    [models, item.default_model, defModel],
  );
  const availableEfforts = activeModel?.efforts ?? [];

  const modelOptions = useMemo<Option[]>(() => {
    const opts: Option[] = [
      {
        value: "",
        label: defModel ? `跟随默认（${defModel.name}）` : "跟随 CLI 默认",
        hint: "未指定时使用 CLI 自身默认模型",
      },
    ];
    const seen = new Set<string>();
    for (const m of models ?? []) {
      seen.add(m.id);
      opts.push({
        value: m.id,
        label: m.name,
        hint: m.description || m.id,
      });
    }
    for (const cid of item.custom_models ?? []) {
      if (cid && !seen.has(cid)) {
        seen.add(cid);
        opts.push({ value: cid, label: cid, hint: "自定义模型 ID" });
      }
    }
    if (item.default_model && !seen.has(item.default_model)) {
      opts.push({ value: item.default_model, label: item.default_model, hint: "当前已配置模型" });
    }
    return opts;
  }, [models, defModel, item.custom_models, item.default_model]);

  const persistModelChoice = async (nextModel: string | null, nextEffort: string | null) => {
    setSavingModel(true);
    try {
      const targetModel = nextModel ? models?.find((m) => m.id === nextModel) : defModel ?? undefined;
      const fittedEffort = fitEffort(targetModel, nextEffort);
      const cfg = buildAgentConfig(item, {
        default_model: nextModel,
        default_effort: fittedEffort,
      });
      const nextAgents = await api.agentsSave(cfg);
      saveChoice(choiceKey(item.id), null);
      actions.patchDiscoveredAgentConfig(cfg, nextAgents);
      toast("已更新默认模型设置", cfg.name, "success");
    } catch (e) {
      toastError(e, "保存模型设置失败");
    } finally {
      setSavingModel(false);
    }
  };

  const copyBinaryPath = async () => {
    if (!item.binary_path) return;
    try {
      await navigator.clipboard.writeText(item.binary_path);
      toast("已复制可执行文件路径", item.binary_path, "success");
    } catch {
      toast("复制失败", "请手动选中路径复制", "warn");
    }
  };

  const loginBadge = !item.found
    ? { cls: "pill", text: "未安装" }
    : isProbing
      ? { cls: "pill", text: "检测中…" }
      : loggedIn
        ? { cls: "pill team-st-ok", text: "已登录" }
        : probe?.state === "not_logged_in"
          ? { cls: "pill team-st-warn", text: "未登录" }
          : probe && !probe.ok
            ? { cls: "pill team-st-warn", text: "需检查" }
            : { cls: "pill", text: "待检测" };

  const loginDesc = !item.found
    ? "未检测到命令行工具，请先安装后再完成登录"
    : isProbing
      ? "正在核验进程启动、协议与登录态…"
      : loggedIn
        ? [probe?.account_summary, probe?.protocol_info].filter(Boolean).join(" · ") || "账号与协议连通正常"
        : probe?.state === "not_logged_in"
          ? probe.error ?? "尚未登录官方账号，请在终端完成登录"
          : probe && !probe.ok
            ? probe.diagnostics?.root_cause_summary ?? probe.error ?? "探测未通过，请查看下方诊断信息"
            : "点击「重新检测」立即核验登录态与可用性";

  const proxySourceText = effectiveProxy
    ? PROXY_SOURCE_LABEL[effectiveProxy.source] ?? effectiveProxy.summary ?? effectiveProxy.source
    : "自动继承系统与终端代理";
  const proxyEndpoints = effectiveProxy ? formatProxyEndpoints(effectiveProxy) : [];
  const proxyDesc = effectiveProxy
    ? proxyEndpoints.length > 0
      ? `${proxySourceText} · 本机回环自动放行（NO_PROXY）`
      : `${effectiveProxy.summary || proxySourceText} · 未检测到 HTTP/HTTPS 代理`
    : "未运行检测前自动跟随本机系统与 Shell 代理，点击「重新检测」查看详情";

  const installMethodLabel = !item.found
    ? "未安装"
    : item.command
      ? "自定义路径"
      : ver?.install_method ?? "本机 PATH";

  const showProbePanel =
    manualProbing ||
    Boolean(probeError) ||
    (Boolean(probe) && (!probe!.ok || manualProbed));

  const codexErrMsg =
    item.id === "codex" && !manualProbing
      ? (probe && !probe.ok ? probe.error : null) ?? probeError
      : null;
  const showCodexFixer = Boolean(
    codexErrMsg && humanizePilotError(codexErrMsg, "agent").category === "codex_config_corrupt",
  );

  return (
    <div className="agent-detail-page" data-testid="agent-detail-page" data-agent-id={item.id}>
      <div className="agent-detail-nav">
        <button type="button" className="btn ghost small agent-back-btn" onClick={onBack}>
          <Icon name="chevron" size={13} className="agent-back-ic" />
          返回 Agent 列表
        </button>
      </div>

      <div className="agent-detail-hero">
        <div className="agent-detail-hero-l">
          <div className="agent-detail-mark">
            <AgentMark engine={item.id} />
          </div>
          <div className="agent-detail-id">
            <div className="agent-detail-title-row">
              <h3>{item.name}</h3>
              {isDef && item.enabled && <span className="agent-row-tag accent">默认</span>}
              <span className={loginBadge.cls}>{loginBadge.text}</span>
            </div>
            <span className="agent-detail-sub">
              {item.vendor || "自定义"} · {item.driver_label}
            </span>
          </div>
        </div>
        <div className="agent-detail-hero-r">
          <button
            type="button"
            className="btn small"
            disabled={isProbing}
            onClick={() => onRecheck(false)}
          >
            {isProbing ? <><span className="spin" />检测中…</> : <><Icon name="refresh" size={12} />重新检测</>}
          </button>
          {item.enabled && !isDef && (
            <button type="button" className="btn small" onClick={onSetDefault}>
              设为默认
            </button>
          )}
          {!item.builtin && (
            <button type="button" className="link danger" onClick={onRemove}>
              删除
            </button>
          )}
          <input
            type="checkbox"
            className="switch"
            aria-label={`启用 ${item.name}`}
            checked={item.enabled}
            onChange={(e) => onToggle(e.target.checked)}
          />
        </div>
      </div>

      <Group title="状态与环境">
        <Row
          label="版本"
          desc={
            !item.found
              ? "尚未安装命令行工具"
              : isCheckingVersion
                ? "正在检查上游最新版本…"
                : ver?.has_update && latestVerText
                  ? `发现新版本 ${latestVerText}${ver.source_label ? `（${ver.source_label}）` : ""}`
                  : ver?.status === "up_to_date"
                    ? `已是最新版本${ver.source_label ? `（${ver.source_label}）` : ""}`
                    : latestVerText
                      ? `上游版本 ${latestVerText}`
                      : ver?.error ?? "点击检查更新获取上游版本"
          }
        >
          <div className="agent-detail-val">
            <code>{item.found ? localVerText ?? "已安装" : "未安装"}</code>
            {item.found && ver?.can_upgrade && (ver.has_update || ver.status === "unknown") && (
              <button
                type="button"
                className={"btn small" + (ver.has_update ? " primary" : "")}
                disabled={isUpgrading}
                title={ver.upgrade_command ? `执行：${ver.upgrade_command}` : undefined}
                onClick={onUpgrade}
              >
                {isUpgrading ? <><span className="spin" />升级中…</> : "升级"}
              </button>
            )}
            {item.found && ver?.has_update && !ver.can_upgrade && ver.release_url && (
              <button
                type="button"
                className="btn small"
                onClick={() => openUrl(ver.release_url!).catch(toastError)}
              >
                <Icon name="external" size={13} />查看新版
              </button>
            )}
            {item.found && (
              <button
                type="button"
                className="btn small"
                disabled={isCheckingVersion || isUpgrading}
                onClick={onCheckVersion}
              >
                {isCheckingVersion ? "检查中…" : "检查更新"}
              </button>
            )}
          </div>
        </Row>
        {upgradeResult && (
          <div className="agent-detail-block">
            <div className={"agent-upgrade-res " + (upgradeResult.ok ? "ok-box" : "warn-box")}>
              <div className="agent-upgrade-top">
                <span>
                  {upgradeResult.ok
                    ? upgradeResult.upgraded
                      ? `升级成功：${fmtVer(upgradeResult.before_version) ?? "旧版"} → ${fmtVer(upgradeResult.after_version) ?? "新版"}`
                      : `升级命令执行完成 · 当前版本 ${fmtVer(upgradeResult.after_version) ?? "已检测"}`
                    : `升级失败：${upgradeResult.error ?? "请查看日志"}`}
                </span>
                <div className="agent-upgrade-acts">
                  <code className="agent-ver-cmd" title={upgradeResult.command}>{upgradeResult.command}</code>
                  <small className="muted">{upgradeResult.elapsed_ms} ms</small>
                  {upgradeResult.output && (
                    <button type="button" className="link" onClick={onToggleLog}>
                      {logExpanded ? "收起日志" : "查看日志"}
                    </button>
                  )}
                  <button type="button" className="link" onClick={onCloseUpgradeResult}>
                    关闭
                  </button>
                </div>
              </div>
              {logExpanded && upgradeResult.output && (
                <pre className="out agent-upgrade-log">{upgradeResult.output}</pre>
              )}
            </div>
          </div>
        )}

        <Row label="登录态" desc={loginDesc}>
          <div className="agent-detail-val">
            <span className={loginBadge.cls}>{loginBadge.text}</span>
            {item.found && loggedIn && (
              <button
                type="button"
                className="btn small"
                onClick={() => setShowRelogin((v) => !v)}
              >
                {showRelogin ? "收起登录指引" : "重新登录"}
              </button>
            )}
          </div>
        </Row>
        {(showProbePanel || showCodexFixer || (item.found && (!loggedIn || showRelogin))) && (
          <div className="agent-detail-block">
            {showProbePanel && (
              <AgentProbePanel
                agentId={item.id}
                agentName={item.name}
                running={manualProbing}
                elapsedMs={probeElapsedMs}
                stages={probeStages}
                coldStartRelaxed={probeRelaxed}
                result={manualProbing ? null : (probe ?? null)}
                error={probeError}
                onRetry={() => onRecheck(false)}
                onRetryRelaxed={() => onRecheck(true)}
              />
            )}
            {showCodexFixer && codexErrMsg && (
              <CodexConfigFixer
                errorHint={codexErrMsg}
                compact
                onRepaired={async () => {
                  onRecheck(false);
                }}
              />
            )}
            {item.found && (!loggedIn || showRelogin) && (
              <AgentSetup
                key={item.id + "-login"}
                agentId={item.id}
                action="login"
                hint={item.login_hint}
                onRefresh={() => onRecheck(false)}
              />
            )}
          </div>
        )}

        <Row label="代理" desc={proxyDesc}>
          <div className="agent-detail-val">
            <span className="pill">{proxySourceText}</span>
            {proxyEndpoints.map((ep) => (
              <code key={ep} className="agent-ver-cmd" title={ep}>{ep}</code>
            ))}
          </div>
        </Row>

        <Row
          label="安装来源"
          desc={
            item.found
              ? ver?.source_label
                ? `来源：${ver.source_label}`
                : "通过本机可执行文件自动发现"
              : "未在本机 PATH 或常见安装目录中找到该 CLI"
          }
        >
          <div className="agent-detail-val">
            <span className="pill">{installMethodLabel}</span>
            {item.found && item.binary_path && (
              <>
                <code className="agent-detail-path" title={item.binary_path}>
                  {item.binary_path}
                </code>
                <button
                  type="button"
                  className="btn small"
                  aria-label="复制可执行文件路径"
                  onClick={() => void copyBinaryPath()}
                >
                  <Icon name="copy" size={12} />复制
                </button>
              </>
            )}
          </div>
        </Row>
        {!item.found && (
          <div className="agent-detail-block">
            <AgentSetup
              key={item.id + "-install"}
              agentId={item.id}
              action="install"
              hint={item.install_hint}
              onRefresh={async () => {
                onRecheck(false);
                void actions.checkAgentVersions(true, item.id);
              }}
            />
          </div>
        )}
      </Group>

      <Group title="模型与推理" note="作为该 Agent 新建任务时的默认选择，单次派活仍可临时切换。">
        <Row
          label="默认模型"
          desc={
            modelsLoading
              ? "正在加载可用模型列表…"
              : activeModel?.description || "留空时跟随 CLI 自身默认模型"
          }
        >
          <div className="agent-detail-val">
            <Select
              label="默认模型"
              value={item.default_model ?? ""}
              onChange={(v) => {
                if (savingModel) return;
                const nextModel = v || null;
                void persistModelChoice(nextModel, item.default_effort ?? null);
              }}
              options={modelOptions}
            />
            <button
              type="button"
              className="btn small"
              disabled={modelsLoading}
              aria-label="刷新模型列表"
              onClick={reloadModels}
            >
              <Icon name="refresh" size={12} />
            </button>
          </div>
        </Row>
        <Row
          label="推理强度"
          desc={
            availableEfforts.length > 0
              ? "控制思考深度与响应耗时"
              : "当前模型未提供可调节的推理强度档位"
          }
        >
          {availableEfforts.length > 0 ? (
            <div className="agent-effort-group" role="group" aria-label="默认推理强度">
              <button
                type="button"
                className={"preset-chip" + (!item.default_effort ? " on" : "")}
                aria-pressed={!item.default_effort}
                disabled={savingModel}
                onClick={() => void persistModelChoice(item.default_model ?? null, null)}
              >
                默认
              </button>
              {availableEfforts.map((ef) => {
                const on = item.default_effort === ef.id;
                return (
                  <button
                    key={ef.id}
                    type="button"
                    className={"preset-chip" + (on ? " on" : "")}
                    aria-pressed={on}
                    disabled={savingModel}
                    title={ef.description}
                    onClick={() => void persistModelChoice(item.default_model ?? null, ef.id)}
                  >
                    {effortLabel(ef.id)}
                  </button>
                );
              })}
            </div>
          ) : (
            <span className="muted small">自动</span>
          )}
        </Row>
      </Group>

      <Group title="规则、Skills 与 MCP">
        <div className="agent-detail-block">
          <AgentResourcesInspector
            agent={item}
            tab={resTab}
            onTab={onResTab}
            initialProjectId={initialProjectId}
            focusAt={focusAt}
            onGlobalProfile={onGlobalProfile}
          />
        </div>
      </Group>

      <Group title="高级配置">
        <button
          type="button"
          className="agent-adv-toggle"
          aria-expanded={showAdvanced}
          onClick={() => setShowAdvanced((v) => !v)}
        >
          <span className="agent-adv-toggle-l">
            <Icon name="chevron" size={13} />
            <span>驱动协议、自定义路径与启动参数</span>
          </span>
          <span className="muted small">{showAdvanced ? "收起" : "配置"}</span>
        </button>
        {showAdvanced && (
          <div className="agent-detail-block">
            <EditAgentInline
              item={item}
              onSaved={async (savedCfg, nextAgents) => {
                setShowAdvanced(false);
                invalidateModelsCache(item.id);
                if (
                  savedCfg.default_model !== item.default_model ||
                  savedCfg.default_effort !== item.default_effort
                ) {
                  saveChoice(choiceKey(item.id), null);
                }
                if ((savedCfg.command ?? null) !== (item.command ?? null)) {
                  await actions.scanAgents(false);
                } else {
                  actions.patchDiscoveredAgentConfig(savedCfg, nextAgents);
                }
              }}
            />
          </div>
        )}
      </Group>
    </div>
  );
}

function AcpStartupSettingsGroup({
  s,
  save,
}: {
  s: EngineSettings;
  save: (next: EngineSettings) => void;
}) {
  const showExpert = useExpertFlag("acpTimeout");
  const [resetting, setResetting] = useState(false);
  const [statusLoading, setStatusLoading] = useState(false);
  const [adaptive, setAdaptive] = useState<AcpAdaptiveStatus | null>(null);

  const loadAdaptiveStatus = async () => {
    if (typeof api.acpAdaptiveStatus !== "function") return;
    setStatusLoading(true);
    try {
      const snap = await api.acpAdaptiveStatus();
      setAdaptive(snap);
    } catch {
      // 只读状态读取失败不阻塞设置页
    } finally {
      setStatusLoading(false);
    }
  };

  useEffect(() => {
    if (!showExpert) return;
    void loadAdaptiveStatus();
  }, [showExpert]);

  const handleResetDefaults = async () => {
    if (resetting) return;
    setResetting(true);
    try {
      if (typeof api.acpResetAdaptiveDefaults === "function") {
        const nextSnap = await api.acpResetAdaptiveDefaults();
        setAdaptive(nextSnap);
      }
      save({
        ...s,
        acp_init_timeout_secs: 30,
        acp_session_new_timeout_secs: 45,
        acp_cold_start_relax: true,
      });
      toast("已恢复默认启动设置", "系统将在下次启动时重新按实际耗时自适应", "success");
    } catch (e) {
      toastError(e, "恢复默认失败");
    } finally {
      setResetting(false);
    }
  };

  return (
    <Group title="启动与连接">
      <Row
        label="智能等待"
        desc="首次启动或电脑较忙时会自动多等一会儿，并按历史启动耗时动态放宽，无需手动设置。"
      >
        <button
          type="button"
          className="btn small"
          disabled={resetting}
          onClick={() => void handleResetDefaults()}
        >
          {resetting ? "恢复中…" : "恢复默认"}
        </button>
      </Row>
      {showExpert && (
        <>
          <Row label="专家排查视图" desc="已通过专家模式展开，不需要排查时可随时收起">
            <button
              type="button"
              className="btn small"
              onClick={() => setExpertFlag("acpTimeout", false)}
            >
              收起专家视图
            </button>
          </Row>
          <div className="acp-expert-box">
            <div className="acp-expert-head">
              <span>
                <strong>自适应启动档案（只读）</strong>
                <small className="muted">
                  超时完全由系统按冷启动与历史启动耗时自动放宽，不支持手工改秒数
                </small>
              </span>
              <button
                type="button"
                className="btn small"
                disabled={statusLoading}
                onClick={() => void loadAdaptiveStatus()}
              >
                <Icon name="refresh" size={12} />
                {statusLoading ? "刷新中…" : "刷新状态"}
              </button>
            </div>
            {adaptive && adaptive.agents.length > 0 ? (
              <div className="acp-adaptive-list">
                {adaptive.agents.map((a) => {
                  const badge = a.cold_start_relaxed && a.adaptive_relaxed
                    ? "冷启动 + 历史放宽"
                    : a.cold_start_relaxed
                      ? "冷启动自动放宽"
                      : a.adaptive_relaxed
                        ? "按历史耗时放宽"
                        : "标准自适应";
                  const initHist = a.avg_init_ms != null ? formatProbeMs(a.avg_init_ms) : "暂无样本";
                  const sessHist = a.avg_session_new_ms != null ? formatProbeMs(a.avg_session_new_ms) : "暂无样本";
                  return (
                    <div key={a.agent_id} className="acp-adaptive-item">
                      <div className="acp-adaptive-title">
                        <b>{a.agent_id}</b>
                        <span className="pill">{badge}</span>
                        {a.consecutive_timeouts > 0 && (
                          <span className="pill">连续超时 {a.consecutive_timeouts} 次 · 已退避</span>
                        )}
                      </div>
                      <div className="acp-adaptive-meta muted small">
                        <span>历史均耗：握手 {initHist} · 建会话 {sessHist}（已成功 {a.success_count} 次）</span>
                        <span>当前自动上限：握手 {a.current_init_budget_secs}s · 建会话 {a.current_session_new_budget_secs}s</span>
                      </div>
                    </div>
                  );
                })}
              </div>
            ) : (
              <div className="muted small">
                {statusLoading
                  ? "正在读取各 ACP Agent 的历史启动记录…"
                  : "暂无已记录的 ACP 启动样本，首次探活或派活后将自动学习。"}
              </div>
            )}
          </div>
          {typeof api.openAgentProbeLogDir === "function" && (
            <Row label="探活诊断日志" desc="脱敏记录每次 Agent 检测的阶段耗时、代理状态与 stderr 尾部">
              <button
                type="button"
                className="btn small"
                onClick={() =>
                  api
                    .openAgentProbeLogDir()
                    .then((dir) => toast("已打开日志目录", dir, "info"))
                    .catch((e) => toastError(e, "打开日志目录失败"))
                }
              >
                <Icon name="folder" size={13} />
                打开日志目录
              </button>
            </Row>
          )}
        </>
      )}
    </Group>
  );
}

function EditAgentInline({
  item,
  onSaved,
}: {
  item: AgentDiscovery;
  onSaved: (cfg: AgentConfig, nextAgents: AgentConfig[]) => Promise<void>;
}) {
  const [name, setName] = useState(item.name);
  const [driver, setDriver] = useState<AgentDriver>(item.driver);
  const [command, setCommand] = useState(item.command ?? "");
  const [argsText, setArgsText] = useState(item.args.join(" "));
  const [explorerTier, setExplorerTier] = useState<ExplorerTier>(item.explorer_tier ?? "guided_explorer");
  const [customModelsText, setCustomModelsText] = useState(item.custom_models.join(", "));
  const [saving, setSaving] = useState(false);

  const submit = async () => {
    setSaving(true);
    try {
      const cfg: AgentConfig = {
        id: item.id,
        name: name.trim() || item.name,
        vendor: item.vendor,
        builtin: item.builtin,
        enabled: item.enabled,
        driver,
        explorer_tier: explorerTier,
        command: command.trim() || null,
        args: argsText
          .split(/\s+/)
          .map((x) => x.trim())
          .filter(Boolean),
        default_model: item.default_model ?? null,
        default_effort: item.default_effort ?? null,
        custom_models: customModelsText
          .split(/[,\n]/)
          .map((x) => x.trim())
          .filter(Boolean),
      };
      const nextAgents = await api.agentsSave(cfg);
      toast("Agent 配置已保存", cfg.name, "success");
      await onSaved(cfg, nextAgents);
    } catch (e) {
      toastError(e, "保存配置失败");
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="agent-edit">
      <div className="agent-edit-grid">
        <label className="field">
          <span>显示名称</span>
          <input className="input" value={name} onChange={(e) => setName(e.target.value)} />
        </label>
        <div className="field">
          <span>驱动协议（原生 / ACP）</span>
          <Select
            label="驱动协议"
            block
            value={driver}
            onChange={(v) => {
              const next = v as AgentDriver;
              setDriver(next);
              if (next === "acp" && !argsText.trim()) setArgsText("acp");
              if (next !== "acp" && (argsText.trim() === "acp" || argsText.trim() === "--acp")) setArgsText("");
            }}
            options={DRIVER_OPTIONS}
          />
        </div>
      </div>
      <div className="agent-edit-grid">
        <label className="field">
          <span>命令路径（留空自动查找）</span>
          <input
            className="input"
            value={command}
            onChange={(e) => setCommand(e.target.value)}
            placeholder={item.binary_path ?? "例如 /opt/homebrew/bin/agy"}
          />
        </label>
        <label className="field">
          <span>启动参数（空格分隔）</span>
          <input
            className="input"
            value={argsText}
            onChange={(e) => setArgsText(e.target.value)}
            placeholder={driver === "acp" ? "例如 acp 或 --acp" : "可选附加参数"}
          />
        </label>
      </div>
      <div className="agent-edit-grid">
        <label className="field">
          <span>项目资料读取方式</span>
          <select
            className="input"
            value={explorerTier}
            onChange={(e) => setExplorerTier(e.target.value as ExplorerTier)}
          >
            <option value="native_explorer">由 Agent 自行查找</option>
            <option value="guided_explorer">提供项目目录和检索指引</option>
          </select>
        </label>
        <label className="field">
          <span>补充自定义模型 ID（逗号分隔，可选）</span>
          <input
            className="input"
            value={customModelsText}
            onChange={(e) => setCustomModelsText(e.target.value)}
            placeholder="例如 claude-opus-4-6, gemini-2.5-pro"
          />
        </label>
      </div>
      <div className="agent-edit-foot">
        <button className="btn small primary" disabled={saving} onClick={submit}>
          {saving ? "保存中…" : "保存配置"}
        </button>
      </div>
    </div>
  );
}

function AddCustomAgentForm({ onSaved, onCancel }: { onSaved: () => Promise<void>; onCancel: () => void }) {
  const [name, setName] = useState("");
  const [id, setId] = useState("");
  const [driver, setDriver] = useState<AgentDriver>("acp");
  const [explorerTier, setExplorerTier] = useState<ExplorerTier>("guided_explorer");
  const [command, setCommand] = useState("");
  const [argsText, setArgsText] = useState("acp");
  const [modelsText, setModelsText] = useState("");
  const [saving, setSaving] = useState(false);

  const inferredId = useMemo(() => {
    if (id.trim()) return id.trim().toLowerCase();
    return name
      .trim()
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 32);
  }, [id, name]);

  const submit = async () => {
    if (!name.trim() || !command.trim() || !inferredId) {
      toast("请补全必填项", "名称、ID 与 CLI 命令均不能为空", "warn");
      return;
    }
    setSaving(true);
    try {
      const cfg: AgentConfig = {
        id: inferredId,
        name: name.trim(),
        vendor: "自定义",
        builtin: false,
        enabled: true,
        driver,
        explorer_tier: explorerTier,
        command: command.trim(),
        args: argsText
          .split(/\s+/)
          .map((x) => x.trim())
          .filter(Boolean),
        default_model: null,
        default_effort: null,
        custom_models: modelsText
          .split(/[,\n]/)
          .map((x) => x.trim())
          .filter(Boolean),
      };
      await api.agentsSave(cfg);
      toast("已添加并启用自定义 Agent", cfg.name, "success");
      await onSaved();
    } catch (e) {
      toastError(e, "添加失败");
    } finally {
      setSaving(false);
    }
  };

  return (
    <Group title="添加自定义 Agent" note="添加支持 ACP 的本机工具，或指定 Claude、Grok、Codex 的路径。">
      <div className="agent-add">
        <div className="agent-edit-grid">
          <label className="field">
            <span>名称 *</span>
            <input className="input" value={name} onChange={(e) => setName(e.target.value)} placeholder="例如 My ACP Agent" />
          </label>
          <label className="field">
            <span>唯一 ID（小写英文/数字/-）</span>
            <input className="input" value={id} onChange={(e) => setId(e.target.value)} placeholder={inferredId || "my-agent"} />
          </label>
        </div>
        <div className="agent-edit-grid">
          <div className="field">
            <span>驱动协议</span>
            <Select
              label="驱动协议"
              block
              value={driver}
              onChange={(v) => {
                const next = v as AgentDriver;
                setDriver(next);
                if (next === "acp" && !argsText.trim()) setArgsText("acp");
                if (next !== "acp" && argsText.trim() === "acp") setArgsText("");
              }}
              options={DRIVER_OPTIONS}
            />
          </div>
          <label className="field">
            <span>CLI 命令或绝对路径 *</span>
            <input className="input" value={command} onChange={(e) => setCommand(e.target.value)} placeholder="例如 my-agent 或 ~/.local/bin/my-agent" />
          </label>
        </div>
        <div className="agent-edit-grid">
          <label className="field">
            <span>启动参数（空格分隔）</span>
            <input className="input" value={argsText} onChange={(e) => setArgsText(e.target.value)} placeholder="acp 或 --acp" />
          </label>
          <label className="field">
            <span>预设模型列表（逗号分隔，可选）</span>
            <input className="input" value={modelsText} onChange={(e) => setModelsText(e.target.value)} placeholder="model-a, model-b" />
          </label>
        </div>
        <label className="field">
          <span>项目资料读取方式</span>
          <select
            className="input"
            value={explorerTier}
            onChange={(e) => setExplorerTier(e.target.value as ExplorerTier)}
          >
            <option value="guided_explorer">提供项目目录和检索指引</option>
            <option value="native_explorer">由 Agent 自行查找</option>
          </select>
        </label>
        <div className="agent-edit-foot">
          <button className="btn small" onClick={onCancel}>取消</button>
          <button className="btn small primary" disabled={saving || !name.trim() || !command.trim()} onClick={submit}>
            {saving ? "添加中…" : "添加并启用"}
          </button>
        </div>
      </div>
    </Group>
  );
}

const RULE_LAYER_LABEL: Record<string, string> = {
  user_global: "用户全局",
  project_root: "项目根",
  project_subdir: "子目录",
  plugin: "插件附带",
};

const SKILL_SOURCE_LABEL: Record<string, string> = {
  project_dir: "项目目录",
  project_manifest: "项目清单",
  user_global: "用户全局",
  plugin_bundled: "插件捆绑",
  shadowed: "同名被遮蔽",
};

const MCP_SOURCE_LABEL: Record<string, string> = {
  user_global: "用户全局",
  project: "项目配置",
  plugin: "插件附带",
};

function emptyOverrideScope(): AgentOverrideScope {
  return {
    disabled_skills: [],
    disabled_skill_paths: [],
    disabled_rule_paths: [],
    disabled_mcps: [],
    disabled_mcp_paths: [],
    readonly_marked_mcps: [],
    arbitration_mode: null,
    slot_overrides: {},
    ignored_conflicts: [],
  };
}

function normPathKey(raw: string): string {
  return raw.trim().replace(/\\/g, "/").replace(/\/+$/, "").toLowerCase();
}

type ResourceTab = "rules" | "skills" | "mcp" | "conflicts";

const AREA_LABEL: Record<string, string> = { rules: "规则", skills: "Skills", mcp: "MCP" };

function resourceTabs(p: AgentNativeProfile | null): { id: ResourceTab; label: string; count: number }[] {
  return [
    { id: "rules", label: "规则", count: p?.rules.length ?? 0 },
    { id: "skills", label: "Skills", count: p?.skills.length ?? 0 },
    { id: "mcp", label: "MCP", count: p?.mcps.length ?? 0 },
    { id: "conflicts", label: "冲突", count: p?.conflicts?.length ?? 0 },
  ];
}

function AgentResourcesInspector({
  agent,
  tab,
  onTab: setTab,
  initialProjectId,
  focusAt,
  onGlobalProfile,
}: {
  agent: AgentDiscovery;
  tab: ResourceTab;
  onTab: (tab: ResourceTab) => void;
  initialProjectId?: string;
  focusAt?: number;
  onGlobalProfile: (p: AgentNativeProfile) => void;
}) {
  const projects = useStore((st) => st.projects);
  const localProjects = useMemo(() => projects.filter((p) => Boolean(p.local_path)), [projects]);
  const [scopeProjectId, setScopeProjectId] = useState<string>(() => initialProjectId ?? "");
  const [profile, setProfile] = useState<AgentNativeProfile | null>(null);
  const [overrides, setOverrides] = useState<AgentExtensionOverrides | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [previewPath, setPreviewPath] = useState<string | null>(null);
  const [previewText, setPreviewText] = useState<string | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);
  const [projectConflicts, setProjectConflicts] = useState<{ id: string; name: string; count: number }[]>([]);

  useEffect(() => {
    if (initialProjectId !== undefined) {
      setScopeProjectId(initialProjectId);
    }
  }, [initialProjectId, focusAt]);

  const loadData = async (forceRefresh = false) => {
    setLoading(true);
    try {
      const [prof, ov] = await Promise.all([
        api.agentProfileInspect(agent.id, scopeProjectId || null, forceRefresh),
        api.agentExtensionOverridesGet().catch(() => ({ global: {}, projects: {} })),
      ]);
      setProfile(prof);
      setOverrides(ov);
      if (!scopeProjectId) onGlobalProfile(prof);
    } catch {
      setProfile(null);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    setPreviewPath(null);
    setPreviewText(null);
    void loadData(false);
  }, [agent.id, scopeProjectId]);

  // 全局视角看不到项目内的冲突，逐个项目统计后列在「冲突」分区里
  const wantProjects = tab === "conflicts" && !scopeProjectId;
  useEffect(() => {
    if (!wantProjects) return;
    let live = true;
    void (async () => {
      const found: { id: string; name: string; count: number }[] = [];
      for (const p of localProjects.slice(0, 20)) {
        const prof = await api.agentProfileInspect(agent.id, p.id, false).catch(() => null);
        if (!live) return;
        if (prof?.conflicts?.length) found.push({ id: p.id, name: p.name, count: prof.conflicts.length });
      }
      setProjectConflicts(found);
    })();
    return () => { live = false; };
  }, [wantProjects, agent.id, localProjects, overrides]);

  const currentScope: AgentOverrideScope = useMemo(() => {
    if (!overrides) return emptyOverrideScope();
    if (scopeProjectId) {
      return overrides.projects?.[scopeProjectId]?.[agent.id] ?? emptyOverrideScope();
    }
    return overrides.global?.[agent.id] ?? emptyOverrideScope();
  }, [overrides, scopeProjectId, agent.id]);

  const saveScope = async (next: AgentOverrideScope, okMsg: string) => {
    setSaving(true);
    try {
      const updated = await api.agentExtensionOverridesSave(agent.id, scopeProjectId || null, next);
      setOverrides(updated);
      const prof = await api.agentProfileInspect(agent.id, scopeProjectId || null, false);
      setProfile(prof);
      if (!scopeProjectId) onGlobalProfile(prof);
      toast(okMsg, "仅保存在 DevPulse 本机，对新会话生效", "success");
    } catch (e) {
      toastError(e, "保存扩展覆盖失败");
    } finally {
      setSaving(false);
    }
  };

  const toggleSkill = (name: string, nextEnabled: boolean) => {
    const set = new Set(currentScope.disabled_skills);
    if (nextEnabled) {
      set.delete(name);
    } else {
      set.add(name);
    }
    void saveScope(
      { ...currentScope, disabled_skills: [...set].sort() },
      nextEnabled ? `已恢复 Skill：${name}` : `已停用 Skill：${name}`,
    );
  };

  const toggleMcp = (name: string, nextEnabled: boolean) => {
    const set = new Set(currentScope.disabled_mcps);
    if (nextEnabled) {
      set.delete(name);
    } else {
      set.add(name);
    }
    void saveScope(
      { ...currentScope, disabled_mcps: [...set].sort() },
      nextEnabled ? `已恢复 MCP：${name}` : `已停用 MCP：${name}`,
    );
  };

  const toggleReadonlyMark = (name: string, nextMarked: boolean) => {
    const set = new Set(currentScope.readonly_marked_mcps);
    if (nextMarked) {
      set.add(name);
    } else {
      set.delete(name);
    }
    void saveScope(
      { ...currentScope, readonly_marked_mcps: [...set].sort() },
      nextMarked ? `已标定 ${name} 为只读 MCP` : `已取消 ${name} 的只读标定`,
    );
  };

  const updateProjectArbitrationMode = (raw: string) => {
    const nextMode: RuleArbitrationMode | null =
      raw === "trust_native" || raw === "devpulse_first" || raw === "granular" ? raw : null;
    void saveScope(
      { ...currentScope, arbitration_mode: nextMode },
      nextMode ? "已更新规则冲突策略覆盖" : "已恢复跟随全局规则策略",
    );
  };

  const openPreview = async (rawPath: string) => {
    if (previewPath === rawPath) {
      setPreviewPath(null);
      setPreviewText(null);
      return;
    }
    setPreviewPath(rawPath);
    setPreviewLoading(true);
    try {
      const txt = await api.agentRulePreview(agent.id, rawPath, scopeProjectId || null);
      setPreviewText(txt);
    } catch (e) {
      toastError(e, "读取规则预览失败");
      setPreviewPath(null);
    } finally {
      setPreviewLoading(false);
    }
  };

  const openExternal = (rawPath: string) => {
    api.openRuleInEditor(agent.id, rawPath, scopeProjectId || null).catch((e) => toastError(e, "打开外部编辑器失败"));
  };

  const copyPath = (p: string) => {
    navigator.clipboard?.writeText(p).then(
      () => toast("已复制路径", p, "success"),
      () => {},
    );
  };

  const disableConflictLoser = (c: NativeConflictItem) => {
    if (!c.disable_target_kind || !c.disable_target_value) return;
    const val = c.disable_target_value;
    const next: AgentOverrideScope = {
      ...emptyOverrideScope(),
      ...currentScope,
      disabled_skill_paths: [...(currentScope.disabled_skill_paths ?? [])],
      disabled_rule_paths: [...(currentScope.disabled_rule_paths ?? [])],
      disabled_mcp_paths: [...(currentScope.disabled_mcp_paths ?? [])],
      disabled_mcps: [...(currentScope.disabled_mcps ?? [])],
      ignored_conflicts: [...(currentScope.ignored_conflicts ?? [])],
    };
    if (c.disable_target_kind === "skill_path") {
      if (!next.disabled_skill_paths!.some((p) => normPathKey(p) === normPathKey(val))) {
        next.disabled_skill_paths!.push(val);
      }
    } else if (c.disable_target_kind === "rule_path") {
      if (!next.disabled_rule_paths!.some((p) => normPathKey(p) === normPathKey(val))) {
        next.disabled_rule_paths!.push(val);
      }
    } else if (c.disable_target_kind === "mcp_path") {
      if (!next.disabled_mcp_paths!.some((p) => normPathKey(p) === normPathKey(val))) {
        next.disabled_mcp_paths!.push(val);
      }
    } else if (c.disable_target_kind === "mcp_name") {
      if (!next.disabled_mcps.includes(val)) {
        next.disabled_mcps.push(val);
      }
    }
    void saveScope(next, "已保留生效版并停用被遮蔽版");
  };

  const restoreDisabledPath = (kind: "skill_path" | "rule_path" | "mcp_path", target: string) => {
    const k = normPathKey(target);
    const next: AgentOverrideScope = {
      ...emptyOverrideScope(),
      ...currentScope,
      disabled_skill_paths: (currentScope.disabled_skill_paths ?? []).filter((p) => kind !== "skill_path" || normPathKey(p) !== k),
      disabled_rule_paths: (currentScope.disabled_rule_paths ?? []).filter((p) => kind !== "rule_path" || normPathKey(p) !== k),
      disabled_mcp_paths: (currentScope.disabled_mcp_paths ?? []).filter((p) => kind !== "mcp_path" || normPathKey(p) !== k),
    };
    void saveScope(next, "已恢复该项");
  };

  const ignoreConflict = (c: NativeConflictItem) => {
    const key = c.conflict_key?.trim() || `${c.kind}|${c.title}|${c.winner_path ?? ""}|${c.loser_path ?? ""}`;
    const entry: IgnoredConflictEntry = {
      key,
      label: `${c.title}（${c.loser}）`,
      winner_path: c.winner_path ?? null,
      loser_path: c.loser_path ?? null,
    };
    const prev = currentScope.ignored_conflicts ?? [];
    const nextIgnored = [...prev.filter((i) => i.key !== key), entry];
    void saveScope(
      { ...emptyOverrideScope(), ...currentScope, ignored_conflicts: nextIgnored },
      "已忽略此冲突（可随时撤销）",
    );
  };

  const undoIgnoreConflict = (key: string) => {
    const nextIgnored = (currentScope.ignored_conflicts ?? []).filter((i) => i.key !== key);
    void saveScope(
      { ...emptyOverrideScope(), ...currentScope, ignored_conflicts: nextIgnored },
      "已撤销忽略该冲突",
    );
  };

  const revealConflictPaths = async (paths: string[]) => {
    const clean = [...new Set(paths.map((p) => p.trim()).filter(Boolean))];
    if (!clean.length) return;
    try {
      const n = await api.revealAgentConflictPaths(agent.id, clean, scopeProjectId || null);
      toast(n >= 2 ? `已打开 ${n} 处文件位置对比` : "已打开文件位置", undefined, "success");
    } catch (e) {
      toastError(e, "打开文件位置失败");
    }
  };

  const rules = profile?.rules ?? [];
  const skills = profile?.skills ?? [];
  const mcps = profile?.mcps ?? [];
  const conflicts = profile?.conflicts ?? [];
  const ignoredConflicts = currentScope.ignored_conflicts ?? [];
  const activeSkillCount = skills.filter((s) => s.effective_enabled).length;

  return (
    <div className="agent-inspector">
      <div className="agent-inspector-bar">
        <div className="agent-inspector-tabs" role="tablist" aria-label={`${agent.name} 原生配置`}>
          {resourceTabs(profile).map((t) => (
            <button key={t.id} type="button" role="tab" aria-selected={tab === t.id} className={tab === t.id ? "on" : ""} onClick={() => setTab(t.id)}>
              {t.label}
              {profile && <b className={"agent-count" + (t.id === "conflicts" && t.count ? " warn" : "")}>{t.count}</b>}
            </button>
          ))}
        </div>

        <div className="agent-inspector-scope">
          <select
            className="input small"
            aria-label="选择配置视角"
            value={scopeProjectId}
            onChange={(e) => setScopeProjectId(e.target.value)}
          >
            <option value="">全局默认</option>
            {localProjects.map((p) => (
              <option key={p.id} value={p.id}>
                项目覆盖：{p.name}
              </option>
            ))}
          </select>
          {scopeProjectId && (
            <select
              className="input small"
              aria-label="项目规则冲突策略"
              disabled={saving}
              value={currentScope.arbitration_mode ?? ""}
              onChange={(e) => updateProjectArbitrationMode(e.target.value)}
            >
              <option value="">冲突策略：跟随全局</option>
              <option value="trust_native">信任本机规则</option>
              <option value="devpulse_first">DevPulse 优先</option>
              <option value="granular">逐项自定义</option>
            </select>
          )}
          {profile?.capability && (
            <span className="pill" title={profile.capability.note}>{profile.capability.badge}</span>
          )}
          <button type="button" className="link small" disabled={loading} onClick={() => void loadData(true)}>
            {loading ? "读取中…" : "刷新"}
          </button>
        </div>
      </div>

      {tab === "conflicts" && (
        <div className="agent-inspector-list">
          {conflicts.length === 0 && (
            <div className="muted small">{loading ? "正在扫描…" : scopeProjectId ? "该项目没有发现冲突" : "全局配置没有发现冲突"}</div>
          )}
          {conflicts.map((c, i) => {
            const comparePaths = [c.winner_path, c.loser_path].filter((p): p is string => Boolean(p && p.trim()));
            return (
              <div key={`${c.kind}-${i}`} className="agent-inspector-row">
                <div className="agent-inspector-main">
                  <div className="agent-inspector-title">
                    <span className="pill s-attention">{AREA_LABEL[c.area] ?? c.area}</span>
                    <b>{c.title}</b>
                  </div>
                  <dl className="agent-conflict">
                    <dt>{c.kind === "mcp_same_target" || c.kind === "rule_duplicate" ? "已有" : "生效"}</dt>
                    <dd title={c.winner_path ?? undefined}>{c.winner}</dd>
                    <dt>{c.kind === "mcp_same_target" || c.kind === "rule_duplicate" ? "重复" : "未采用"}</dt>
                    <dd title={c.loser_path ?? undefined}>{c.loser}</dd>
                  </dl>
                  <div className="muted small">{c.advice}</div>
                  <div className="agent-conflict-acts">
                    {c.disable_target_kind && c.disable_target_value && (
                      <button type="button" className="link small" disabled={saving} onClick={() => disableConflictLoser(c)}>
                        保留生效版并停用被遮蔽版
                      </button>
                    )}
                    {comparePaths.length > 0 && (
                      <button type="button" className="link small" onClick={() => void revealConflictPaths(comparePaths)}>
                        {comparePaths.length >= 2 ? "打开两处文件位置对比" : "打开文件位置"}
                      </button>
                    )}
                    <button type="button" className="link small" disabled={saving} onClick={() => ignoreConflict(c)}>
                      忽略此冲突
                    </button>
                    <button type="button" className="link small" onClick={() => setTab(c.area)}>
                      {`查看 ${AREA_LABEL[c.area] ?? ""}`}
                    </button>
                  </div>
                </div>
              </div>
            );
          })}
          {ignoredConflicts.length > 0 && (
            <div className="agent-inspector-ignored">
              <div className="muted small">已忽略的冲突（{ignoredConflicts.length} 项，同名同路径不再提示）：</div>
              {ignoredConflicts.map((ig) => (
                <div key={ig.key} className="agent-inspector-ignored-row">
                  <span>{ig.label || ig.key}</span>
                  <button type="button" className="link small" disabled={saving} onClick={() => undoIgnoreConflict(ig.key)}>
                    撤销忽略
                  </button>
                </div>
              ))}
            </div>
          )}
          {!scopeProjectId && projectConflicts.length > 0 && (
            <div className="agent-inspector-note">
              <span>项目内：</span>
              {projectConflicts.map((p) => (
                <button key={p.id} type="button" className="agent-badge warn" onClick={() => setScopeProjectId(p.id)}>
                  {p.name}<b>{p.count}</b>
                </button>
              ))}
            </div>
          )}
        </div>
      )}

      {tab === "rules" && (
        <div className="agent-inspector-list">
          {rules.length === 0 ? (
            <div className="muted small">
              {loading ? "正在读取本机规则…" : "未检测到该 Agent 的原生规则文件（只读透视，不会修改原生配置）"}
            </div>
          ) : (
            rules.map((r) => (
              <div key={r.raw_path} className={"agent-inspector-row" + (r.overridden ? " is-dim" : "")}>
                <div className="agent-inspector-main">
                  <div className="agent-inspector-title">
                    <span className="pill">{RULE_LAYER_LABEL[r.layer] ?? r.layer}</span>
                    <code>{r.path}</code>
                    {r.overridden && <span className="pill">已在工作台停用</span>}
                    <span className="muted small">
                      {formatBytes(r.bytes)} · ~{formatTokenBrief(r.estimated_tokens)} tok
                    </span>
                    <span className="muted small">{r.trigger === "on_demand" ? "按需触发" : "始终加载"}</span>
                    {r.truncation_warning && (
                      <span className="bad small" title={r.truncation_warning}>⚠ 超出原生上限</span>
                    )}
                  </div>
                  {previewPath === r.raw_path && (
                    <pre className="out agent-rule-preview">
                      {previewLoading ? "正在脱敏加载预览…" : (previewText ?? "")}
                    </pre>
                  )}
                </div>
                <div className="agent-inspector-acts">
                  {r.overridden && (
                    <button type="button" className="link small" disabled={saving} onClick={() => restoreDisabledPath("rule_path", r.raw_path)}>
                      恢复
                    </button>
                  )}
                  <button type="button" className="link small" onClick={() => void openPreview(r.raw_path)}>
                    {previewPath === r.raw_path ? "收起预览" : "只读预览"}
                  </button>
                  <button type="button" className="link small" onClick={() => openExternal(r.raw_path)}>
                    外部打开
                  </button>
                  <button type="button" className="link small" onClick={() => copyPath(r.raw_path)}>
                    复制路径
                  </button>
                </div>
              </div>
            ))
          )}
        </div>
      )}

      {tab === "skills" && (
        <div className="agent-inspector-list">
          {profile && skills.length > 0 && (
            <div className="agent-inspector-note">
              <span>已启用 {activeSkillCount} 个 Skills · 首轮目录固定开销约 {formatTokenBrief(profile.total_skills_dir_tokens)} tok</span>
            </div>
          )}
          {skills.length === 0 ? (
            <div className="muted small">{loading ? "正在读取本机 Skills…" : "未检测到该 Agent 的原生 Skills"}</div>
          ) : (
            skills.map((sk) => {
              const isShadowed = Boolean(sk.shadowed_by);
              const canToggle = Boolean(profile?.capability.can_toggle_skills) && !isShadowed;
              return (
                <div key={`${sk.name}-${sk.path}`} className={"agent-inspector-row" + (!sk.effective_enabled ? " is-dim" : "")}>
                  <div className="agent-inspector-main">
                    <div className="agent-inspector-title">
                      <b>{sk.name}</b>
                      <span className="pill">{SKILL_SOURCE_LABEL[sk.source] ?? sk.source}</span>
                      {sk.overridden && <span className="pill">已在工作台停用</span>}
                    </div>
                    {sk.description && <div className="muted small">{sk.description}</div>}
                    <div className="agent-inspector-meta">
                      <code>{sk.path}</code>
                      <span>目录 ~{sk.dir_tokens} tok</span>
                      {sk.body_tokens > 0 && <span>触发后正文 ~{formatTokenBrief(sk.body_tokens)} tok</span>}
                      {sk.shadowed_by && <span>已被 {sk.shadowed_by} 覆盖</span>}
                    </div>
                  </div>
                  <div className="agent-inspector-acts">
                    {isShadowed && sk.overridden && (
                      <button
                        type="button"
                        className="link small"
                        disabled={saving}
                        onClick={() => restoreDisabledPath("skill_path", sk.raw_path)}
                      >
                        恢复
                      </button>
                    )}
                    {canToggle && (
                      <input
                        type="checkbox"
                        className="switch"
                        aria-label={`启停 Skill ${sk.name}`}
                        disabled={saving}
                        checked={sk.effective_enabled}
                        onChange={(e) => toggleSkill(sk.name, e.target.checked)}
                      />
                    )}
                  </div>
                </div>
              );
            })
          )}
        </div>
      )}

      {tab === "mcp" && (
        <div className="agent-inspector-list">
          {mcps.length === 0 ? (
            <div className="muted small">{loading ? "正在读取本机 MCP 配置…" : "未检测到该 Agent 的原生 MCP 配置"}</div>
          ) : (
            mcps.map((m) => {
              const canToggle = Boolean(profile?.capability.can_toggle_mcp) && m.native_enabled;
              return (
                <div key={`${m.name}-${m.source_path}`} className={"agent-inspector-row" + (!m.effective_enabled ? " is-dim" : "")}>
                  <div className="agent-inspector-main">
                    <div className="agent-inspector-title">
                      <b>{m.name}</b>
                      <span className="pill">{MCP_SOURCE_LABEL[m.source] ?? m.source}</span>
                      <span className="pill">{m.transport.toUpperCase()}</span>
                      <span className="pill">
                        {m.confirmed_readonly ? "已确认只读" : "未确认只读（只读阶段默认禁用）"}
                      </span>
                      {!m.native_enabled && <span className="pill">原生已停用</span>}
                      {m.overridden && <span className="pill">已在工作台停用</span>}
                    </div>
                    <div className="agent-inspector-meta">
                      {m.sanitized_target && <code>{m.sanitized_target}</code>}
                      <span>
                        {m.tools_count != null
                          ? `${m.tools_count} 个工具 · ~${formatTokenBrief(m.estimated_schema_tokens)} tok`
                          : `工具数未知 · 估算 ~${formatTokenBrief(m.estimated_schema_tokens)} tok`}
                      </span>
                      {m.env_keys.length > 0 && (
                        <span>环境变量键：{m.env_keys.join(", ")}（值未读取）</span>
                      )}
                      {m.header_keys.length > 0 && (
                        <span>请求头键：{m.header_keys.join(", ")}（值未读取）</span>
                      )}
                    </div>
                  </div>
                  <div className="agent-inspector-acts">
                    {m.native_enabled && (
                      <button
                        type="button"
                        className="link small"
                        disabled={saving}
                        title="确认该服务仅含只读查询工具，允许在只读分析阶段保留"
                        onClick={() => toggleReadonlyMark(m.name, !currentScope.readonly_marked_mcps.includes(m.name))}
                      >
                        {currentScope.readonly_marked_mcps.includes(m.name) ? "取消只读标定" : "标为只读"}
                      </button>
                    )}
                    {canToggle && (
                      <input
                        type="checkbox"
                        className="switch"
                        aria-label={`启停 MCP ${m.name}`}
                        disabled={saving}
                        checked={m.effective_enabled}
                        onChange={(e) => toggleMcp(m.name, e.target.checked)}
                      />
                    )}
                  </div>
                </div>
              );
            })
          )}
        </div>
      )}

      <div className="agent-inspector-note">
        <span>规则正文仅支持只读预览与外部打开，不直接编辑；Skills 与 MCP 启停按全局/项目保存在 DevPulse 本机，绝不写回原生配置，对新会话生效。</span>
      </div>
    </div>
  );
}
