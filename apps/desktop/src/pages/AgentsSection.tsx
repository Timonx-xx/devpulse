import { useEffect, useMemo, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  type AgentConfig,
  type AgentDiscovery,
  type AgentDriver,
  type AgentProbe,
  type AgentUpgradeResult,
  type AgentVersionInfo,
  type EngineSettings,
  type ExplorerTier,
} from "../api";
import { actions, getState, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { invalidateModelsCache, ModelPicker } from "../components/ModelPicker";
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

export function AgentsSection({ s, save }: { s: EngineSettings; save: (next: EngineSettings) => void }) {
  const discovered = useStore((st) => st.discoveredAgents);
  const versions = useStore((st) => st.agentVersions);
  const versionsChecking = useStore((st) => st.agentVersionsChecking);
  const upgrading = useStore((st) => st.agentUpgrading);
  const [scanning, setScanning] = useState(false);
  const [checkingId, setCheckingId] = useState<string | null>(null);
  const [enablingAll, setEnablingAll] = useState(false);
  const [filterMode, setFilterMode] = useState<"installed" | "all">("installed");
  const [query, setQuery] = useState("");
  const [probes, setProbes] = useState<Record<string, AgentProbe>>({});
  const [probingId, setProbingId] = useState<string | null>(null);
  const [upgradeResults, setUpgradeResults] = useState<Record<string, AgentUpgradeResult>>({});
  const [expandedLogs, setExpandedLogs] = useState<Record<string, boolean>>({});
  const [editingId, setEditingId] = useState<string | null>(null);
  const [showAdd, setShowAdd] = useState(false);

  const runScan = async (silent = false, checkVersions = false) => {
    setScanning(true);
    try {
      const list = await actions.scanAgents();
      if (!silent) {
        const foundCount = list.filter((a) => a.found).length;
        toast("Agent 扫描完成", `已扫描 ${list.length} 项，发现本机已安装 ${foundCount} 个`, "success");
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
    runScan(true, needInitialVersionCheck);
  }, []);

  const enabledList = useMemo(() => discovered.filter((a) => a.enabled), [discovered]);
  const installedCount = useMemo(() => discovered.filter((a) => a.found).length, [discovered]);
  const unenabledFoundCount = useMemo(() => discovered.filter((a) => a.found && !a.enabled).length, [discovered]);
  const updatableCount = useMemo(
    () => discovered.filter((a) => a.found && versions[a.id]?.has_update).length,
    [discovered, versions],
  );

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

  const catalogFiltered = useMemo(() => {
    const q = query.trim().toLowerCase();
    return discovered.filter((a) => {
      if (filterMode === "installed" && !a.found) return false;
      if (!q) return true;
      return (
        a.name.toLowerCase().includes(q) ||
        a.id.toLowerCase().includes(q) ||
        a.vendor.toLowerCase().includes(q) ||
        a.driver_label.toLowerCase().includes(q)
      );
    });
  }, [discovered, filterMode, query]);

  const toggleAgent = async (item: AgentDiscovery, nextEnabled: boolean) => {
    try {
      await api.agentsToggle(item.id, nextEnabled);
      await actions.scanAgents();
      toast(nextEnabled ? `已启用 ${item.name}` : `已停用 ${item.name}`, item.binary_path ?? undefined, "success");
    } catch (e) {
      toastError(e, "更新 Agent 状态失败");
    }
  };

  const enableAllDetected = async () => {
    setEnablingAll(true);
    try {
      const list = await api.agentsEnableDetected();
      await actions.scanAgents();
      const count = list.filter((a) => a.found && a.enabled).length;
      toast("已启用本机发现的全部 Agent", `当前共启用 ${count} 个已安装 Agent`, "success");
    } catch (e) {
      toastError(e, "批量启用失败");
    } finally {
      setEnablingAll(false);
    }
  };

  const probeOne = async (id: string) => {
    setProbingId(id);
    try {
      const res = await api.agentProbe(id);
      setProbes((p) => ({ ...p, [id]: res }));
      if (res.ok) {
        toast(`${res.name} 探测通过`, res.account_summary ?? res.protocol_info ?? `${res.elapsed_ms} ms`, "success");
      } else {
        toast(`${res.name} 不可用`, res.error ?? "请检查安装与登录状态", "warn");
      }
    } catch (e) {
      toastError(e, "探测失败");
    } finally {
      setProbingId(null);
    }
  };

  const removeCustom = async (item: AgentDiscovery) => {
    const ok = await confirmDialog(
      `删除自定义 Agent「${item.name}」`,
      <p>将从本机配置移除该自定义 Agent（不影响已有任务历史记录）。</p>,
      { danger: true, okText: "删除" },
    );
    if (!ok) return;
    try {
      await api.agentsRemove(item.id);
      invalidateModelsCache(item.id);
      await actions.scanAgents();
      toast("已删除自定义 Agent", item.name, "success");
    } catch (e) {
      toastError(e, "删除失败");
    }
  };

  const setDefaultAgent = (id: string) => {
    const picked = discovered.find((a) => a.id === id);
    save({
      ...s,
      default_agent: id,
      model: picked?.default_model ?? null,
      effort: picked?.default_effort ?? null,
    });
  };

  return (
    <>
      <Group
        title="多 Agent 发现与管理"
        note="自动扫描登录 Shell PATH 与常见安装目录（参考 Hermesh 21 内置 + 原生 Codex/Claude/Grok + 统一 ACP 驱动）。所有 Agent 复用本机官方登录，DevPulse 不读取凭据文件。"
      >
        <Row
          stack
          label="本机扫描概况"
          desc={`内置 21 个 + 自定义 ${discovered.filter((a) => !a.builtin).length} 个 · 本机发现 ${installedCount} 个已安装 · 当前启用 ${enabledList.length} 个${updatableCount > 0 ? ` · ${updatableCount} 个可升级` : ""}`}
        >
          <div className="agent-scan-acts">
            <button className="btn small" disabled={scanning} onClick={() => runScan(false, true)}>
              {scanning ? <><span className="spin" />扫描中…</> : <><Icon name="refresh" size={13} />重新扫描</>}
            </button>
            <button
              className="btn small"
              disabled={versionsChecking || installedCount === 0}
              onClick={() => actions.checkAgentVersions(false)}
            >
              {versionsChecking ? <><span className="spin" />检查版本中…</> : <><Icon name="arrowUp" size={13} />检查版本</>}
            </button>
            {unenabledFoundCount > 0 && (
              <button className="btn small primary" disabled={enablingAll} onClick={enableAllDetected}>
                {enablingAll ? "启用中…" : `一键启用已发现 (${unenabledFoundCount})`}
              </button>
            )}
            <button className="btn small" onClick={() => setShowAdd((v) => !v)}>
              <Icon name="plus" size={13} />
              {showAdd ? "收起添加" : "添加自定义 Agent"}
            </button>
          </div>
        </Row>
      </Group>

      {showAdd && (
        <AddCustomAgentForm
          onSaved={async () => {
            setShowAdd(false);
            await actions.scanAgents();
          }}
          onCancel={() => setShowAdd(false)}
        />
      )}

      <Group title={`已启用 Agent（${enabledList.length}）`} note="在「新任务」和「会话」输入框右下角可随时切换这里启用的任意 Agent 与模型。">
        {enabledList.length === 0 && (
          <Row label="尚未启用任何 Agent" desc="请在下方发现列表中打开开关，或点击「一键启用已发现」。" />
        )}
        {enabledList.map((item) => {
          const pr = probes[item.id];
          const ver: AgentVersionInfo | undefined = versions[item.id];
          const up = upgradeResults[item.id];
          const isUpgrading = Boolean(upgrading[item.id]);
          const isCheckingOne = checkingId === item.id || (versionsChecking && !ver && item.found);
          const isDef = item.id === effectiveDefaultAgent;
          const isEditing = editingId === item.id;
          const localVerText = fmtVer(ver?.current_version) ?? item.version ?? "已检测";
          const latestVerText = fmtVer(ver?.latest_version);
          return (
            <div key={item.id} className="agent-card">
              <div className="agent-card-top">
                <span className={"dot " + (pr ? (pr.ok ? "dot-ok" : "dot-w") : item.found ? "dot-ok" : "dot-w")} />
                <div className="agent-card-title">
                  <b>{item.name}</b>
                  <span className="pill">{item.vendor || "自定义"}</span>
                  <span className="pill">{item.driver_label}</span>
                  {isDef && <span className="pill s-done">默认</span>}
                  {!item.builtin && <span className="pill">自定义</span>}
                  {ver?.has_update && <span className="pill s-attention">有更新</span>}
                  {ver && !ver.has_update && ver.status === "up_to_date" && <span className="pill s-done">已是最新</span>}
                </div>
                <div className="agent-card-acts">
                  {item.found && ver?.can_upgrade && (ver.has_update || ver.status === "unknown") && (
                    <button
                      className={"btn small" + (ver.has_update ? " primary" : "")}
                      disabled={isUpgrading}
                      title={ver.upgrade_command ? `执行：${ver.upgrade_command}` : undefined}
                      onClick={() => runUpgrade(item)}
                    >
                      {isUpgrading ? <><span className="spin" />升级中…</> : "一键升级"}
                    </button>
                  )}
                  {item.found && ver?.has_update && !ver.can_upgrade && ver.release_url && (
                    <button className="btn small" onClick={() => openUrl(ver.release_url!).catch(toastError)}>
                      <Icon name="external" size={13} />查看新版
                    </button>
                  )}
                  {!isDef && (
                    <button className="btn small" onClick={() => setDefaultAgent(item.id)}>
                      设为默认
                    </button>
                  )}
                  <button className="btn small" disabled={probingId === item.id} onClick={() => probeOne(item.id)}>
                    {probingId === item.id ? <><span className="spin" />探测中…</> : "测试探测"}
                  </button>
                  <button className="btn small" onClick={() => setEditingId(isEditing ? null : item.id)}>
                    {isEditing ? "收起" : "配置"}
                  </button>
                  {!item.builtin && (
                    <button className="link danger" onClick={() => removeCustom(item)}>
                      删除
                    </button>
                  )}
                  <input
                    type="checkbox"
                    className="switch"
                    aria-label={`启用 ${item.name}`}
                    checked={item.enabled}
                    onChange={(e) => toggleAgent(item, e.target.checked)}
                  />
                </div>
              </div>
              {item.found ? (
                <>
                  <div className="agent-ver-bar">
                    <span className="agent-ver-kv">
                      <span className="muted">本机版本</span>
                      <b>{localVerText}</b>
                    </span>
                    <span className="agent-ver-sep">·</span>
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
                    <span className="agent-ver-sep">·</span>
                    <span className="agent-ver-kv">
                      {isCheckingOne ? (
                        <span className="muted">检测中…</span>
                      ) : ver?.has_update ? (
                        <span className="agent-ver-up">发现新版本</span>
                      ) : ver?.status === "up_to_date" ? (
                        <span className="agent-ver-ok">已是最新</span>
                      ) : (
                        <span className="muted">更新状态未知</span>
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
                    <code className="clip" title={item.binary_path ?? ""}>{item.binary_path}</code>
                  </div>
                </>
              ) : (
                <div className="agent-card-meta">
                  <span className="bad">未检测到 CLI：{item.install_hint}</span>
                </div>
              )}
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
              {pr && (
                <div className={"agent-probe " + (pr.ok ? "ok-box" : "warn-box")}>
                  <span>
                    {pr.ok ? "连通正常" : "探测未通过"}
                    {pr.protocol_info ? ` · ${pr.protocol_info}` : ""}
                    {pr.account_summary ? ` · ${pr.account_summary}` : ""}
                    {pr.capabilities.length > 0 ? ` · 支持：${pr.capabilities.join(" / ")}` : ""}
                    {pr.error ? ` · ${pr.error}` : ""}
                  </span>
                  <small className="muted">{pr.elapsed_ms} ms</small>
                </div>
              )}
              {isEditing && (
                <EditAgentInline
                  item={item}
                  onSaved={async () => {
                    setEditingId(null);
                    invalidateModelsCache(item.id);
                    await actions.scanAgents();
                  }}
                />
              )}
            </div>
          );
        })}
      </Group>

      <Group title="发现扫描目录（21 个内置 Agent）" note="打开开关即可将该 Agent 加入派活可选列表；未安装的 CLI 可按提示安装后点击「重新扫描」。">
        <div className="agent-filter-bar">
          <div className="seg" role="tablist" aria-label="Agent 过滤">
            <button
              type="button"
              role="tab"
              aria-selected={filterMode === "installed"}
              className={filterMode === "installed" ? "on" : ""}
              onClick={() => setFilterMode("installed")}
            >
              本机已安装（{installedCount}）
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={filterMode === "all"}
              className={filterMode === "all" ? "on" : ""}
              onClick={() => setFilterMode("all")}
            >
              全部内置（{discovered.length}）
            </button>
          </div>
          <input
            className="input agent-search"
            placeholder="筛选名称 / 厂商 / 驱动…"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </div>
        {catalogFiltered.length === 0 && (
          <Row
            label="没有匹配的 Agent"
            desc={filterMode === "installed" ? "可切换到「全部内置」查看全部 21 个支持的 Agent 及安装方式。" : undefined}
          />
        )}
        {catalogFiltered.map((item) => {
          const ver = versions[item.id];
          const isUpgrading = Boolean(upgrading[item.id]);
          const localVerText = fmtVer(ver?.current_version) ?? item.version;
          const latestVerText = fmtVer(ver?.latest_version);
          return (
            <Row
              key={item.id}
              label={
                <span className="agent-row-lbl">
                  <span className={"dot " + (item.found ? "dot-ok" : "dot-off")} />
                  <span>{item.name}</span>
                  <span className="pill">{item.vendor}</span>
                  <span className="pill">{item.driver_label}</span>
                  {ver?.has_update && <span className="pill s-attention">有更新</span>}
                  {ver && !ver.has_update && ver.status === "up_to_date" && <span className="pill s-done">已是最新</span>}
                </span>
              }
              desc={
                item.found ? (
                  <span className="clip" title={item.binary_path ?? ""}>
                    {localVerText ? `本机 ${localVerText}` : "已安装"}
                    {latestVerText ? ` · 最新 ${latestVerText}` : ver?.error ? ` · ${ver.error}` : ""}
                    {item.binary_path ? ` · ${item.binary_path}` : ""}
                  </span>
                ) : (
                  <span>
                    未安装 · 安装：<code>{item.install_hint}</code> · 登录：<code>{item.login_hint}</code>
                  </span>
                )
              }
            >
              <div className="agent-row-acts">
                {item.found && ver?.can_upgrade && (ver.has_update || ver.status === "unknown") && (
                  <button
                    className={"btn small" + (ver.has_update ? " primary" : "")}
                    disabled={isUpgrading}
                    title={ver.upgrade_command ? `执行：${ver.upgrade_command}` : undefined}
                    onClick={() => runUpgrade(item)}
                  >
                    {isUpgrading ? <><span className="spin" />升级中…</> : "一键升级"}
                  </button>
                )}
                <input
                  type="checkbox"
                  className="switch"
                  aria-label={`启用 ${item.name}`}
                  checked={item.enabled}
                  onChange={(e) => toggleAgent(item, e.target.checked)}
                />
              </div>
            </Row>
          );
        })}
      </Group>

      <Group title="默认权限档位" note="对之后的新会话生效，自动映射至 Codex、Claude、Grok 与 ACP 审批策略。">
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
          <p className="hint" style={{ marginTop: 8 }}>
            提示：单向流式 CLI（Claude / Grok）无交互审批卡，受限操作将由 CLI 直接拒绝；如需交互式审批，请选择 Codex 或 ACP 协议 Agent。
          </p>
        )}
      </Group>
    </>
  );
}

function EditAgentInline({ item, onSaved }: { item: AgentDiscovery; onSaved: () => Promise<void> }) {
  const [name, setName] = useState(item.name);
  const [command, setCommand] = useState(item.command ?? "");
  const [argsText, setArgsText] = useState(item.args.join(" "));
  const [defaultModel, setDefaultModel] = useState<string | null>(item.default_model);
  const [defaultEffort, setDefaultEffort] = useState<string | null>(item.default_effort);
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
        driver: item.driver,
        explorer_tier: explorerTier,
        command: command.trim() || null,
        args: argsText
          .split(/\s+/)
          .map((x) => x.trim())
          .filter(Boolean),
        default_model: defaultModel,
        default_effort: defaultEffort,
        custom_models: customModelsText
          .split(/[,\n]/)
          .map((x) => x.trim())
          .filter(Boolean),
      };
      await api.agentsSave(cfg);
      toast("Agent 配置已保存", cfg.name, "success");
      await onSaved();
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
        <label className="field">
          <span>CLI 路径覆盖（留空自动扫描）</span>
          <input
            className="input"
            value={command}
            onChange={(e) => setCommand(e.target.value)}
            placeholder={item.binary_path ?? "例如 /opt/homebrew/bin/agy"}
          />
        </label>
      </div>
      <div className="agent-edit-grid">
        <label className="field">
          <span>启动参数（空格分隔）</span>
          <input
            className="input"
            value={argsText}
            onChange={(e) => setArgsText(e.target.value)}
            placeholder={item.driver === "acp" ? "例如 acp 或 --acp" : "可选附加参数"}
          />
        </label>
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
          <span>上下文注入分级（ExplorerTier）</span>
          <select
            className="input"
            value={explorerTier}
            onChange={(e) => setExplorerTier(e.target.value as ExplorerTier)}
          >
            <option value="native_explorer">Tier-A 强探索（原生自加载规则 · 极简按需注入）</option>
            <option value="guided_explorer">Tier-B 弱探索（提供项目地图与 kb_mcp 引导）</option>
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
    <Group title="添加自定义 Agent" note="支持任何实现 ACP（stdio JSON-RPC）协议的本机 CLI，或自定义路径的 Claude / Grok / Codex。">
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
          <span>上下文注入分级（ExplorerTier）</span>
          <select
            className="input"
            value={explorerTier}
            onChange={(e) => setExplorerTier(e.target.value as ExplorerTier)}
          >
            <option value="guided_explorer">Tier-B 弱探索（默认：提供项目地图与 kb_mcp 引导）</option>
            <option value="native_explorer">Tier-A 强探索（原生自加载规则 · 极简按需注入）</option>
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
