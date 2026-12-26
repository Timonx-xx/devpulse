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
  type RuleArbitrationMode,
} from "../api";
import { actions, getState, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { formatTokenBrief } from "../components/KbContextBill";
import { setExpertFlag, useExpertFlag } from "../expertMode";
import { invalidateModelsCache, ModelPicker, useModels } from "../components/ModelPicker";
import { choiceKey, fitEffort, saveChoice } from "../modelChoice";
import { Select } from "../components/Select";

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
  const versions = useStore((st) => st.agentVersions);
  const versionsChecking = useStore((st) => st.agentVersionsChecking);
  const upgrading = useStore((st) => st.agentUpgrading);
  const [scanning, setScanning] = useState(false);
  const [checkingId, setCheckingId] = useState<string | null>(null);
  const [expanded, setExpanded] = useState<string | null>(() => initialAgentId ?? null);
  const [probes, setProbes] = useState<Record<string, AgentProbe>>({});
  const [probeStages, setProbeStages] = useState<Record<string, ProbeStageResult[]>>({});
  const [probeElapsed, setProbeElapsed] = useState<Record<string, number>>({});
  const [probeRelaxed, setProbeRelaxed] = useState<Record<string, boolean>>({});
  const [probeErrors, setProbeErrors] = useState<Record<string, string | null>>({});
  const [probingId, setProbingId] = useState<string | null>(null);
  const activeProbeRef = useRef<{ agentId: string; probeId: string; startedAt: number } | null>(null);
  const [upgradeResults, setUpgradeResults] = useState<Record<string, AgentUpgradeResult>>({});
  const [expandedLogs, setExpandedLogs] = useState<Record<string, boolean>>({});
  const [editingId, setEditingId] = useState<string | null>(null);
  const [showAdd, setShowAdd] = useState(false);
  const [profiles, setProfiles] = useState<Record<string, AgentNativeProfile>>({});
  const [resTab, setResTab] = useState<ResourceTab>(() => initialTab ?? "rules");

  useEffect(() => {
    if (initialAgentId) {
      setExpanded(initialAgentId);
      setEditingId(null);
      setResTab(initialTab ?? "conflicts");
    }
  }, [initialAgentId, initialTab, focusAt]);

  const runScan = async (silent = false, checkVersions = false, forceRefresh = false) => {
    setScanning(true);
    try {
      const list = await actions.scanAgents(forceRefresh);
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
  const installedCount = useMemo(() => discovered.filter((a) => a.found).length, [discovered]);
  const catalog = useMemo(() => [...discovered].sort((a, b) =>
    Number(b.enabled) - Number(a.enabled) || Number(b.found) - Number(a.found)
  ), [discovered]);

  // 折叠时也能看到计数：逐个读取已启用 Agent 的全局配置（后端按文件指纹缓存）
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

  const effectiveDefaultAgent = useMemo(() => {
    if (s.default_agent && enabledList.some((a) => a.id === s.default_agent)) return s.default_agent;
    return enabledList[0]?.id ?? "codex";
  }, [s.default_agent, enabledList]);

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

  const probeOne = async (id: string, relaxTimeout = false) => {
    const probeId = `settings-${id}-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
    activeProbeRef.current = { agentId: id, probeId, startedAt: Date.now() };
    setProbingId(id);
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

      const res = await api.agentProbe(id, { probeId, relaxTimeout });
      setProbes((p) => ({ ...p, [id]: res }));
      if (res.stages?.length) {
        setProbeStages((prev) => ({ ...prev, [id]: res.stages! }));
      }
      setProbeElapsed((prev) => ({ ...prev, [id]: res.elapsed_ms }));
      setProbeRelaxed((prev) => ({ ...prev, [id]: Boolean(res.cold_start_relaxed) }));
      setProbeErrors((prev) => ({ ...prev, [id]: res.ok ? null : (res.diagnostics?.root_cause_summary ?? res.error) }));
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
      toast("已删除自定义 Agent", item.name, "success");
    } catch (e) {
      toastError(e, "删除失败");
    }
  };

  const setDefaultAgent = (id: string) => {
    // model / effort 只属于 Codex，不随默认 Agent 改写
    save({ ...s, default_agent: id });
  };

  return (
    <>
      <div className="agent-scan-acts">
        <span>已启用 {enabledList.length} · 已安装 {installedCount}</span>
        <button className="btn small" disabled={scanning} onClick={() => runScan(false, true, true)}>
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

      <Group>
        {!catalog.length && <Row label={scanning ? "正在扫描…" : "暂无 Agent"} />}
        {catalog.map((item) => {
          const open = expanded === item.id;
          const pr = probes[item.id];
          const ver: AgentVersionInfo | undefined = versions[item.id];
          const up = upgradeResults[item.id];
          const isUpgrading = Boolean(upgrading[item.id]);
          const isCheckingOne = checkingId === item.id || (versionsChecking && !ver && item.found);
          const isDef = item.id === effectiveDefaultAgent;
          const isEditing = editingId === item.id;
          const localVerText = fmtVer(ver?.current_version) ?? fmtVer(item.version) ?? "已安装";
          const latestVerText = fmtVer(ver?.latest_version);
          return (
            <div key={item.id} className="agent-card">
              <div className="agent-card-top">
                <button className="agent-summary" aria-expanded={open} onClick={() => {
                  setExpanded(open ? null : item.id);
                  setEditingId(null);
                  setResTab("rules");
                }}>
                  <Icon name="chevron" size={13} />
                  <AgentMark engine={item.id} />
                  <span className="agent-identity">
                    <b>{item.name}</b>
                    <span>{item.vendor || "自定义"}</span>
                  </span>
                  <span className="agent-version">
                    {!item.found ? "未检测到" : isUpgrading ? "升级中…" : <>
                      {localVerText}
                      {isCheckingOne ? " · 检查中…" : ver?.has_update ? <strong>有更新</strong>
                        : ver?.status === "up_to_date" ? " · 最新" : null}
                    </>}
                  </span>
                </button>
                <input type="checkbox" className="switch" aria-label={`启用 ${item.name}`}
                  checked={item.enabled} onChange={(e) => toggleAgent(item, e.target.checked)} />
              </div>
              {item.enabled && item.found && profiles[item.id] && (
                <div className="agent-badges">
                  {resourceTabs(profiles[item.id]).map((t) => (
                    <button
                      key={t.id}
                      type="button"
                      className={"agent-badge" + (t.id === "conflicts" && t.count ? " warn" : "")}
                      aria-label={`查看 ${item.name} 的${t.label}，${t.count} 项`}
                      onClick={() => {
                        setExpanded(item.id);
                        setEditingId(null);
                        setResTab(t.id);
                      }}
                    >
                      {t.label}<b>{t.count}</b>
                    </button>
                  ))}
                </div>
              )}
              {open && <div className="agent-details">
                <div className="agent-card-acts">
                  <span className="muted">{item.driver_label}{isDef && item.enabled ? " · 默认" : ""}</span>
                  {item.found && ver?.can_upgrade && (ver.has_update || ver.status === "unknown") && (
                    <button
                      className={"btn small" + (ver.has_update ? " primary" : "")}
                      disabled={isUpgrading}
                      title={ver.upgrade_command ? `执行：${ver.upgrade_command}` : undefined}
                      onClick={() => runUpgrade(item)}
                    >
                      {isUpgrading ? <><span className="spin" />升级中…</> : "升级"}
                    </button>
                  )}
                  {item.found && ver?.has_update && !ver.can_upgrade && ver.release_url && (
                    <button className="btn small" onClick={() => openUrl(ver.release_url!).catch(toastError)}>
                      <Icon name="external" size={13} />查看新版
                    </button>
                  )}
                  {item.enabled && !isDef && (
                    <button className="btn small" onClick={() => setDefaultAgent(item.id)}>
                      设为默认
                    </button>
                  )}
                  <button className="btn small" disabled={probingId === item.id} onClick={() => void probeOne(item.id, false)}>
                    {probingId === item.id ? <><span className="spin" />检测中…</> : <><Icon name="refresh" size={12} />{pr ? "重新检测" : "测试探测"}</>}
                  </button>
                  <button className="btn small" onClick={() => setEditingId(isEditing ? null : item.id)}>
                    {isEditing ? "收起" : "配置"}
                  </button>
                  {!item.builtin && (
                    <button className="link danger" onClick={() => removeCustom(item)}>
                      删除
                    </button>
                  )}
                </div>
                {up && (
                  <div className={"agent-upgrade-res " + (up.ok ? "ok-box" : "warn-box")}>
                    <div className="agent-upgrade-top">
                      <span>
                        {up.ok
                          ? up.upgraded
                            ? `升级成功：${fmtVer(up.before_version) ?? "旧版"} → ${fmtVer(up.after_version) ?? "新版"}`
                            : `升级命令执行完成 · 当前版本 ${fmtVer(up.after_version) ?? "已检测"}`
                          : `升级失败：${up.error ?? "请查看日志"}`}
                      </span>
                      <div className="agent-upgrade-acts">
                        <code className="agent-ver-cmd" title={up.command}>{up.command}</code>
                        <small className="muted">{up.elapsed_ms} ms</small>
                        {up.output && (
                          <button
                            type="button"
                            className="link"
                            onClick={() => setExpandedLogs((prev) => ({ ...prev, [item.id]: !prev[item.id] }))}
                          >
                            {expandedLogs[item.id] ? "收起日志" : "查看日志"}
                          </button>
                        )}
                        <button
                          type="button"
                          className="link"
                          onClick={() =>
                            setUpgradeResults((prev) => {
                              const next = { ...prev };
                              delete next[item.id];
                              return next;
                            })
                          }
                        >
                          关闭
                        </button>
                      </div>
                    </div>
                    {expandedLogs[item.id] && up.output && <pre className="out agent-upgrade-log">{up.output}</pre>}
                  </div>
                )}
                {(probingId === item.id || pr || probeErrors[item.id]) && (
                  <AgentProbePanel
                    agentId={item.id}
                    agentName={item.name}
                    running={probingId === item.id}
                    elapsedMs={probeElapsed[item.id] ?? pr?.elapsed_ms ?? 0}
                    stages={probeStages[item.id] ?? pr?.stages ?? []}
                    coldStartRelaxed={probeRelaxed[item.id] ?? pr?.cold_start_relaxed ?? false}
                    result={probingId === item.id ? null : (pr ?? null)}
                    error={probeErrors[item.id] ?? null}
                    onRetry={() => void probeOne(item.id, false)}
                    onRetryRelaxed={() => void probeOne(item.id, true)}
                  />
                )}
                {item.id === "codex" &&
                  probingId !== item.id &&
                  (() => {
                    const errMsg = (pr && !pr.ok ? pr.error : null) ?? probeErrors[item.id] ?? null;
                    if (!errMsg) return null;
                    if (humanizePilotError(errMsg, "agent").category !== "codex_config_corrupt") return null;
                    return (
                      <CodexConfigFixer
                        errorHint={errMsg}
                        compact
                        onRepaired={async () => {
                          await probeOne(item.id, false);
                        }}
                      />
                    );
                  })()}
                {isEditing && (
                  <EditAgentInline
                    item={item}
                    onSaved={async (savedCfg, nextAgents) => {
                      setEditingId(null);
                      invalidateModelsCache(item.id);
                      if (savedCfg.default_model !== item.default_model || savedCfg.default_effort !== item.default_effort) {
                        saveChoice(choiceKey(item.id), null);   // 改了默认就以新默认为准
                      }
                      if ((savedCfg.command ?? null) !== (item.command ?? null)) {
                        await actions.scanAgents(false);
                      } else {
                        actions.patchDiscoveredAgentConfig(savedCfg, nextAgents);
                      }
                    }}
                  />
                )}
                <AgentResourcesInspector
                  agent={item}
                  tab={resTab}
                  onTab={setResTab}
                  initialProjectId={item.id === initialAgentId ? initialProjectId : undefined}
                  focusAt={focusAt}
                  onGlobalProfile={(p) => setProfiles((prev) => ({ ...prev, [item.id]: p }))}
                />
                {item.found ? (
                  <>
                    <div className="agent-ver-bar">
                      <span className="agent-ver-kv">
                        <span className="muted">最新版</span>
                        {isCheckingOne ? (
                          <span className="muted">检查中…</span>
                        ) : latestVerText ? (
                          ver?.release_url ? (
                            <button
                              type="button"
                              className="link agent-ver-link"
                              title={ver.source_label ?? ver.release_url}
                              onClick={() => openUrl(ver.release_url!).catch(toastError)}
                            >
                              {latestVerText}
                            </button>
                          ) : (
                            <b>{latestVerText}</b>
                          )
                        ) : (
                          <span className="muted">{ver?.error ?? "未检查"}</span>
                        )}
                      </span>
                      {ver?.source_label && <span className="muted agent-ver-src">({ver.source_label})</span>}
                      {ver?.upgrade_command && ver.has_update && (
                        <code className="agent-ver-cmd" title={ver.upgrade_command}>{ver.upgrade_command}</code>
                      )}
                      <button
                        type="button"
                        className="link agent-ver-refresh"
                        disabled={isCheckingOne || isUpgrading}
                        onClick={() => checkOneVersion(item.id)}
                      >
                        {isCheckingOne ? "检查中…" : "检查"}
                      </button>
                    </div>
                    <div className="agent-card-meta">
                      {ver?.install_method && <span className="pill">{ver.install_method}</span>}
                      <code>{item.binary_path}</code>
                    </div>
                  </>
                ) : (
                  <span className="muted small">未检测到命令行工具，可安装后重新检测或在配置中指定路径。</span>
                )}
                {!item.found && <AgentSetup key={item.id + "-install"} agentId={item.id} action="install" hint={item.install_hint}
                  onRefresh={async () => { await probeOne(item.id); void actions.checkAgentVersions(true); }} />}
                <AgentSetup key={item.id + "-login"} agentId={item.id} action="login" hint={item.login_hint}
                  onRefresh={() => probeOne(item.id)} />
              </div>}
            </div>
          );
        })}
      </Group>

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
  const [defaultModel, setDefaultModel] = useState<string | null>(item.default_model);
  const [defaultEffort, setDefaultEffort] = useState<string | null>(item.default_effort);
  const { models } = useModels(item.id);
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
        default_model: defaultModel,
        default_effort: fitEffort(models?.find((m) => (defaultModel ? m.id === defaultModel : m.is_default)), defaultEffort),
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
        <div className="field">
          <span>默认模型与推理强度</span>
          <ModelPicker
            agentId={item.id}
            block
            value={{ model: defaultModel, effort: defaultEffort }}
            onChange={(v) => {
              setDefaultModel(v.model);
              setDefaultEffort(v.effort);
            }}
          />
        </div>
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
