import { Loading } from "../components/Status";
import { AgentMark } from "../components/AgentMark";
import { useEffect, useMemo, useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  formatBytes,
  type AgentConfig,
  type AgentDiscovery,
  type AgentDriver,
  type AgentExtensionOverrides,
  type AgentNativeProfile,
  type AgentOverrideScope,
  type AgentProbe,
  type AgentUpgradeResult,
  type AgentVersionInfo,
  type CoAuthorEntry,
  type EngineSettings,
  type ExplorerTier,
  type RuleArbitrationMode,
} from "../api";
import { actions, getState, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { formatTokenBrief } from "../components/KbContextBill";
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
  const [expanded, setExpanded] = useState<string | null>(null);
  const [probes, setProbes] = useState<Record<string, AgentProbe>>({});
  const [probingId, setProbingId] = useState<string | null>(null);
  const [upgradeResults, setUpgradeResults] = useState<Record<string, AgentUpgradeResult>>({});
  const [expandedLogs, setExpandedLogs] = useState<Record<string, boolean>>({});
  const [editingId, setEditingId] = useState<string | null>(null);
  const [showAdd, setShowAdd] = useState(false);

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
                </div>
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
                  <div className="agent-card-meta">
                    <span className="bad">安装：{item.install_hint} · 登录：{item.login_hint}</span>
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
                    onSaved={async (savedCfg, nextAgents) => {
                      setEditingId(null);
                      invalidateModelsCache(item.id);
                      if ((savedCfg.command ?? null) !== (item.command ?? null)) {
                        await actions.scanAgents(false);
                      } else {
                        actions.patchDiscoveredAgentConfig(savedCfg, nextAgents);
                      }
                    }}
                  />
                )}
                <AgentResourcesInspector agent={item} />
              </div>}
            </div>
          );
        })}
      </Group>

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
          <p className="hint" style={{ marginTop: 8 }}>
            Claude 和 Grok 会直接拒绝受限操作，如需逐次审批，请使用 Codex 或支持审批的 ACP Agent。
          </p>
        )}
      </Group>

      <CoAuthorSection />
    </>
  );
}

export function CoAuthorSection() {
  const [entries, setEntries] = useState<CoAuthorEntry[]>([]);
  const [loading, setLoading] = useState(true);
  const [editingKey, setEditingKey] = useState<string | null>(null);
  const [editName, setEditName] = useState("");
  const [editEmail, setEditEmail] = useState("");
  const [editNote, setEditNote] = useState("");
  const [saving, setSaving] = useState(false);
  const [showAdd, setShowAdd] = useState(false);
  const [newAgentId, setNewAgentId] = useState("");
  const [newModel, setNewModel] = useState("");
  const [newDisplayName, setNewDisplayName] = useState("");
  const [newEmail, setNewEmail] = useState("");
  const [newNote, setNewNote] = useState("");

  const load = async () => {
    setLoading(true);
    try {
      const list = await api.coauthorsList();
      setEntries(Array.isArray(list) ? list : []);
    } catch {
      // 测试环境未 mock coauthorsList 时静默降级
      setEntries([]);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const startEdit = (item: CoAuthorEntry) => {
    setEditingKey(item.key);
    setEditName(item.display_name);
    setEditEmail(item.email);
    setEditNote(item.note);
  };

  const saveEdit = async (item: CoAuthorEntry) => {
    setSaving(true);
    try {
      const list = await api.coauthorsSave({
        ...item,
        display_name: editName.trim(),
        email: editEmail.trim(),
        note: editNote.trim(),
      });
      setEntries(list);
      setEditingKey(null);
      toast("署名映射已保存", `${editName.trim()} <${editEmail.trim() || item.email}>`, "success");
    } catch (e) {
      toastError(e, "保存署名映射失败");
    } finally {
      setSaving(false);
    }
  };

  const resetOne = async (item: CoAuthorEntry) => {
    setSaving(true);
    try {
      const list = await api.coauthorsReset(item.key);
      setEntries(list);
      if (editingKey === item.key) setEditingKey(null);
      toast("已恢复默认署名", item.key, "success");
    } catch (e) {
      toastError(e, "恢复默认失败");
    } finally {
      setSaving(false);
    }
  };

  const deleteOne = async (item: CoAuthorEntry) => {
    setSaving(true);
    try {
      const list = await api.coauthorsDelete(item.key);
      setEntries(list);
      if (editingKey === item.key) setEditingKey(null);
      toast("已删除自定义署名", item.key, "success");
    } catch (e) {
      toastError(e, "删除署名失败");
    } finally {
      setSaving(false);
    }
  };

  const resetAll = async () => {
    const ok = await confirmDialog(
      "恢复全部默认署名？",
      <p>将清除所有自定义的 Agent 署名修改并恢复为内置默认映射表。</p>,
      { okText: "全部恢复" },
    );
    if (!ok) return;
    setSaving(true);
    try {
      const list = await api.coauthorsReset(null);
      setEntries(list);
      setEditingKey(null);
      toast("已恢复全部默认署名", undefined, "success");
    } catch (e) {
      toastError(e, "恢复默认失败");
    } finally {
      setSaving(false);
    }
  };

  const addNew = async () => {
    const aid = newAgentId.trim().toLowerCase();
    const dn = newDisplayName.trim();
    if (!aid || !dn) {
      toast("请补全必填项", "Agent ID 与署名显示名不能为空", "warn");
      return;
    }
    setSaving(true);
    try {
      const list = await api.coauthorsSave({
        key: "",
        agent_id: aid,
        model: newModel.trim() || null,
        display_name: dn,
        email: newEmail.trim(),
        builtin: false,
        customized: true,
        note: newNote.trim(),
      });
      setEntries(list);
      setShowAdd(false);
      setNewAgentId("");
      setNewModel("");
      setNewDisplayName("");
      setNewEmail("");
      setNewNote("");
      toast("已新增 Agent 署名映射", dn, "success");
    } catch (e) {
      toastError(e, "新增署名映射失败");
    } finally {
      setSaving(false);
    }
  };

  const hasCustomized = entries.some((e) => e.customized);

  return (
    <Group
      title="Agent 提交署名映射"
      note="派活约束与一键提交共用此映射表；无公开 noreply 邮箱时使用 @devpulse.local 本地标识，绝不冒充真人。"
    >
      <Row
        label="Co-authored-by 映射表"
        desc="支持按 Agent 或 Agent + 模型分别配置显示名与邮箱"
      >
        <div className="coauthor-head-acts">
          {hasCustomized && (
            <button type="button" className="btn small" disabled={saving} onClick={resetAll}>
              全部恢复默认
            </button>
          )}
          <button type="button" className="btn small" onClick={() => setShowAdd((v) => !v)}>
            <Icon name="plus" size={13} />
            {showAdd ? "收起新增" : "新增映射"}
          </button>
        </div>
      </Row>

      {showAdd && (
        <div className="agent-edit coauthor-add">
          <div className="agent-edit-grid">
            <label className="field">
              <span>Agent ID *</span>
              <input
                className="input"
                aria-label="新增署名 Agent ID"
                value={newAgentId}
                onChange={(e) => setNewAgentId(e.target.value)}
                placeholder="例如 antigravity、codex 或自定义 ID"
              />
            </label>
            <label className="field">
              <span>模型 ID（可选，留空表示该 Agent 默认）</span>
              <input
                className="input"
                aria-label="新增署名模型 ID"
                value={newModel}
                onChange={(e) => setNewModel(e.target.value)}
                placeholder="例如 gemini-4-neon-high"
              />
            </label>
          </div>
          <div className="agent-edit-grid">
            <label className="field">
              <span>署名显示名 *</span>
              <input
                className="input"
                aria-label="新增署名显示名"
                value={newDisplayName}
                onChange={(e) => setNewDisplayName(e.target.value)}
                placeholder="例如 Antigravity / Gemini Neon"
              />
            </label>
            <label className="field">
              <span>署名邮箱（留空自动生成 @devpulse.local）</span>
              <input
                className="input"
                aria-label="新增署名邮箱"
                value={newEmail}
                onChange={(e) => setNewEmail(e.target.value)}
                placeholder="例如 noreply@openai.com 或 my-agent@devpulse.local"
              />
            </label>
          </div>
          <label className="field">
            <span>备注（可选）</span>
            <input
              className="input"
              aria-label="新增署名备注"
              value={newNote}
              onChange={(e) => setNewNote(e.target.value)}
              placeholder="例如 厂商公开 noreply 邮箱 / DevPulse 本地标识"
            />
          </label>
          <div className="agent-edit-foot">
            <button type="button" className="btn small" onClick={() => setShowAdd(false)}>
              取消
            </button>
            <button
              type="button"
              className="btn small primary"
              disabled={saving || !newAgentId.trim() || !newDisplayName.trim()}
              onClick={addNew}
            >
              {saving ? "保存中…" : "保存映射"}
            </button>
          </div>
        </div>
      )}

      {loading && entries.length === 0 ? (
        <div className="pad"><Loading>正在读取署名映射表</Loading></div>
      ) : entries.length === 0 ? (
        <div className="muted small pad">暂无署名映射项</div>
      ) : (
        <div className="coauthor-list">
          {entries.map((item) => {
            const isEditing = editingKey === item.key;
            return (
              <div key={item.key} className="coauthor-item">
                <div className="coauthor-row">
                  <div className="coauthor-main">
                    <div className="coauthor-title">
                      <code>{item.key}</code>
                      {item.customized && <span className="opt-badge">已自定义</span>}
                      {!item.builtin && !item.customized && <span className="opt-badge">自定义 Agent</span>}
                    </div>
                    <div className="coauthor-trailer">
                      <code>{`Co-authored-by: ${item.display_name} <${item.email}>`}</code>
                    </div>
                    {item.note && <small className="muted">{item.note}</small>}
                  </div>
                  <div className="coauthor-acts">
                    <button
                      type="button"
                      className="btn small"
                      onClick={() => (isEditing ? setEditingKey(null) : startEdit(item))}
                    >
                      {isEditing ? "收起" : "编辑"}
                    </button>
                    {item.builtin && item.customized && (
                      <button
                        type="button"
                        className="btn small ghost"
                        disabled={saving}
                        onClick={() => resetOne(item)}
                      >
                        恢复默认
                      </button>
                    )}
                    {!item.builtin && item.customized && (
                      <button
                        type="button"
                        className="link danger"
                        disabled={saving}
                        onClick={() => deleteOne(item)}
                      >
                        删除
                      </button>
                    )}
                  </div>
                </div>
                {isEditing && (
                  <div className="agent-edit coauthor-edit">
                    <div className="agent-edit-grid">
                      <label className="field">
                        <span>署名显示名</span>
                        <input
                          className="input"
                          aria-label={`编辑 ${item.key} 显示名`}
                          value={editName}
                          onChange={(e) => setEditName(e.target.value)}
                        />
                      </label>
                      <label className="field">
                        <span>署名邮箱</span>
                        <input
                          className="input"
                          aria-label={`编辑 ${item.key} 邮箱`}
                          value={editEmail}
                          onChange={(e) => setEditEmail(e.target.value)}
                        />
                      </label>
                    </div>
                    <label className="field">
                      <span>备注</span>
                      <input
                        className="input"
                        aria-label={`编辑 ${item.key} 备注`}
                        value={editNote}
                        onChange={(e) => setEditNote(e.target.value)}
                      />
                    </label>
                    <div className="agent-edit-foot">
                      <button type="button" className="btn small" onClick={() => setEditingKey(null)}>
                        取消
                      </button>
                      <button
                        type="button"
                        className="btn small primary"
                        disabled={saving || !editName.trim()}
                        onClick={() => saveEdit(item)}
                      >
                        {saving ? "保存中…" : "保存"}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            );
          })}
        </div>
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
        <label className="field">
          <span>命令路径（留空自动查找）</span>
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
    disabled_mcps: [],
    readonly_marked_mcps: [],
    arbitration_mode: null,
    slot_overrides: {},
  };
}

function AgentResourcesInspector({ agent }: { agent: AgentDiscovery }) {
  const projects = useStore((st) => st.projects);
  const localProjects = useMemo(() => projects.filter((p) => Boolean(p.local_path)), [projects]);
  const [tab, setTab] = useState<"rules" | "skills" | "mcp">("rules");
  const [scopeProjectId, setScopeProjectId] = useState<string>("");
  const [profile, setProfile] = useState<AgentNativeProfile | null>(null);
  const [overrides, setOverrides] = useState<AgentExtensionOverrides | null>(null);
  const [loading, setLoading] = useState(false);
  const [saving, setSaving] = useState(false);
  const [previewPath, setPreviewPath] = useState<string | null>(null);
  const [previewText, setPreviewText] = useState<string | null>(null);
  const [previewLoading, setPreviewLoading] = useState(false);

  const loadData = async (forceRefresh = false) => {
    setLoading(true);
    try {
      const [prof, ov] = await Promise.all([
        api.agentProfileInspect(agent.id, scopeProjectId || null, forceRefresh),
        api.agentExtensionOverridesGet().catch(() => ({ global: {}, projects: {} })),
      ]);
      setProfile(prof);
      setOverrides(ov);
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

  const rules = profile?.rules ?? [];
  const skills = profile?.skills ?? [];
  const mcps = profile?.mcps ?? [];
  const activeSkillCount = skills.filter((s) => s.effective_enabled).length;

  return (
    <div className="agent-inspector">
      <div className="agent-inspector-bar">
        <div className="agent-inspector-tabs" role="tablist" aria-label={`${agent.name} 原生配置`}>
          <button type="button" role="tab" aria-selected={tab === "rules"} className={tab === "rules" ? "on" : ""} onClick={() => setTab("rules")}>
            全局规则{profile ? ` (${rules.length})` : ""}
          </button>
          <button type="button" role="tab" aria-selected={tab === "skills"} className={tab === "skills" ? "on" : ""} onClick={() => setTab("skills")}>
            Skills{profile ? ` (${activeSkillCount}/${skills.length})` : ""}
          </button>
          <button type="button" role="tab" aria-selected={tab === "mcp"} className={tab === "mcp" ? "on" : ""} onClick={() => setTab("mcp")}>
            MCP{profile ? ` (${mcps.length})` : ""}
          </button>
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

      {tab === "rules" && (
        <div className="agent-inspector-list">
          {rules.length === 0 ? (
            <div className="muted small">
              {loading ? "正在读取本机规则…" : "未检测到该 Agent 的原生规则文件（只读透视，不会修改原生配置）"}
            </div>
          ) : (
            rules.map((r) => (
              <div key={r.raw_path} className="agent-inspector-row">
                <div className="agent-inspector-main">
                  <div className="agent-inspector-title">
                    <span className="pill">{RULE_LAYER_LABEL[r.layer] ?? r.layer}</span>
                    <code>{r.path}</code>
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
