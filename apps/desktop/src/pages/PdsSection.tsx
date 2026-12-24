import { useEffect, useState } from "react";
import { api, timeAgo, type PdsMcpConfigView, type PdsTestResult } from "../api";
import { getState, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import type { ConnectorDef, ConnectorStatus } from "./ConnectorsSection";

function statusOf(c: PdsMcpConfigView): ConnectorStatus {
  const base = { enabled: c.enabled, configured: !!c.url.trim() };
  if (!base.configured) return { ...base, tone: "off", text: "未配置" };
  if (!c.enabled) return { ...base, tone: "off", text: "已关闭" };
  if (!c.env_var_present) return { ...base, tone: "warn", text: `未检测到环境变量 ${c.token_env_var}` };
  if (c.last_error) return { ...base, tone: "warn", text: "上次连接测试失败" };
  const known = new Set(getState().projects.map((p) => p.id));
  const n = c.enabled_project_ids.filter((id) => known.has(id)).length;
  return n > 0 ? { ...base, tone: "ok", text: `已对 ${n} 个项目启用` } : { ...base, tone: "warn", text: "尚未选择启用项目" };
}

export const pdsConnector: ConnectorDef = {
  id: "pds",
  name: "PDS",
  icon: "tool",
  desc: "派活时让 Agent 只读查询项目运行版本、成员与错误日志，仅对选中的项目生效。",
  status: async () => statusOf(await api.pdsMcpConfig()),
  setEnabled: async (enabled) => statusOf(await api.pdsMcpSaveConfig({ enabled })),
  Config: PdsSection,
};

/** PDS 连接器配置页：默认关闭；填地址、环境变量名并勾选启用项目后开启。 */
export function PdsSection() {
  const projects = useStore((s) => s.projects);
  const [cfg, setCfg] = useState<PdsMcpConfigView | null>(null);
  const [url, setUrl] = useState("");
  const [tokenEnvVar, setTokenEnvVar] = useState("DEVPULSE_PDS_MCP_TOKEN");
  const [enabledProjects, setEnabledProjects] = useState<string[]>([]);
  const [helperValue, setHelperValue] = useState("");
  const [showHelper, setShowHelper] = useState(false);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [lastTest, setLastTest] = useState<PdsTestResult | null>(null);
  const [showRefs, setShowRefs] = useState(false);

  const applyView = (c: PdsMcpConfigView) => {
    setCfg(c);
    setUrl(c.url);
    setTokenEnvVar(c.token_env_var);
    setEnabledProjects(c.enabled_project_ids);
  };

  const load = async (silent = false) => {
    try {
      const c = await api.pdsMcpConfig();
      applyView(c);
    } catch (e) {
      if (!silent) toastError(e, "读取 PDS 配置失败");
    }
  };

  useEffect(() => { load(); }, []);

  const copy = async (text: string, label: string) => {
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      toast("已复制", label, "success");
    } catch (e) {
      toastError(e);
    }
  };

  const validIds = () => enabledProjects.filter((id) => projects.some((p) => p.id === id));

  const toggleEnabled = async (next: boolean) => {
    if (next && !url.trim()) {
      toast("请先填写 PDS 地址", "填好地址后即可开启", "warn");
      return;
    }
    setBusy(true);
    try {
      if (next) {
        // 开启时连同当前草稿一起保存，避免用旧地址或旧项目范围生效
        applyView(await api.pdsMcpSaveConfig({ enabled: true, url, token_env_var: tokenEnvVar, enabled_project_ids: validIds() }));
        toast("已开启 PDS", "仅对勾选的项目生效", "success");
      } else {
        // 关闭只改开关，保留未保存的草稿
        setCfg(await api.pdsMcpSaveConfig({ enabled: false }));
        toast("已关闭 PDS", "后续派活不再注入任何 PDS 工具", "info");
      }
    } catch (e) {
      toastError(e, next ? "开启 PDS 失败" : "关闭 PDS 失败");
    } finally {
      setBusy(false);
    }
  };

  const toggleProject = (id: string) => {
    setEnabledProjects((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  };

  const saveConfig = async () => {
    setBusy(true);
    try {
      const next = await api.pdsMcpSaveConfig({
        url,
        token_env_var: tokenEnvVar,
        enabled_project_ids: validIds(),
      });
      applyView(next);
      toast(
        "PDS 配置已保存",
        !next.enabled
          ? "开关仍为关闭，开启后生效"
          : next.enabled_project_ids.length > 0
            ? `仅对已选的 ${next.enabled_project_ids.length} 个项目注入只读 MCP 工具`
            : "尚未勾选启用项目，当前所有项目均不注入 MCP",
        "success",
      );
    } catch (e) {
      toastError(e, "保存 PDS 配置失败");
    } finally {
      setBusy(false);
    }
  };

  const testConn = async () => {
    setTesting(true);
    try {
      const saved = await api.pdsMcpSaveConfig({
        url,
        token_env_var: tokenEnvVar,
        enabled_project_ids: validIds(),
      });
      applyView(saved);
      const r = await api.pdsMcpTestConnection();
      setLastTest(r);
      await load(true);
      toast(r.ok ? "PDS MCP 连接正常" : "PDS MCP 连接异常", r.message, r.ok ? "success" : "error");
    } catch (e) {
      toastError(e, "测试连接失败");
    } finally {
      setTesting(false);
    }
  };

  const openEnvDialog = async () => {
    try {
      const msg = await api.pdsMcpOpenEnvSettings();
      toast("系统环境变量设置", msg, "info");
    } catch (e) {
      toastError(e);
    }
  };

  if (!cfg) return null;

  const envName = tokenEnvVar.trim() || "DEVPULSE_PDS_MCP_TOKEN";
  const selectedIds = validIds();
  const enabled = cfg.enabled;
  const psCmd = `[Environment]::SetEnvironmentVariable('${envName}', '${helperValue.replace(/'/g, "''")}', 'User')`;
  const shCmd = `export ${envName}='${helperValue.replace(/'/g, "'\\''")}'`;
  const readonlyCount = cfg.discovered_tools.filter((t) => t.read_only).length;
  const writeCount = cfg.discovered_tools.length - readonlyCount;

  return (
    <>
      <Group note="默认关闭，不参与登录鉴权。未勾选的项目与临时会话不受影响。">
        <label className="fr">
          <div className="fr-t">
            启用 PDS
            <small>{enabled ? "已开启：仅对下方勾选的项目生效" : "已关闭：派活不注入任何 PDS 工具"}</small>
          </div>
          <input
            type="checkbox"
            className="switch"
            disabled={busy}
            checked={enabled}
            onChange={(e) => toggleEnabled(e.target.checked)}
          />
        </label>
      </Group>

      <Group
        title="连接与环境变量"
        note="令牌统一走操作系统环境变量，绝不写入 devpulse.db 或磁盘文件；只读优先自动过滤写/发布/鉴权工具。"
      >
        <Row stack label="PDS 地址" desc="Streamable HTTP MCP 端点（例如 https://pds.internal/mcp）">
          <input
            className="input"
            aria-label="PDS 地址"
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="https://pds.internal/mcp"
          />
        </Row>

        <Row label="环境变量名" desc="Codex 通过 bearer_token_env_var 读取该变量">
          <input
            className="input pds-env-input"
            aria-label="环境变量名"
            value={tokenEnvVar}
            onChange={(e) => setTokenEnvVar(e.target.value)}
            placeholder="DEVPULSE_PDS_MCP_TOKEN"
          />
          <button className="btn small" onClick={() => copy(envName, `变量名 ${envName}`)}>
            <Icon name="copy" size={13} />复制变量名
          </button>
        </Row>

        <Row label="变量状态" desc={`当前检测：${envName}（不回显变量值）`}>
          <span className={"dot " + (cfg.env_var_present ? "dot-ok" : "dot-w")} />
          <span>{cfg.env_var_present ? "已检测到" : "未检测到"}</span>
          <button className="btn small" onClick={() => load()}>
            <Icon name="refresh" size={13} />重新检测
          </button>
        </Row>

        <Row label="系统环境变量" desc="一键打开系统环境变量设置，或展开助手复制变量名/值（不落盘）">
          <button className="btn small" onClick={openEnvDialog}>
            <Icon name="external" size={13} />打开系统环境变量设置
          </button>
          <button className="btn small" aria-expanded={showHelper} onClick={() => setShowHelper(!showHelper)}>
            {showHelper ? "收起复制助手" : "复制变量值"}
          </button>
        </Row>
        {showHelper && (
          <Row stack label="临时变量值（不保存）">
            <div className="feishu-secret-row">
              <input
                className="input"
                type="password"
                aria-label="临时变量值"
                autoComplete="off"
                value={helperValue}
                onChange={(e) => setHelperValue(e.target.value)}
                placeholder="粘贴令牌用于复制（绝不落盘）"
              />
              {helperValue && <button className="link" onClick={() => setHelperValue("")}>清空</button>}
            </div>
            <div className="pds-btn-row">
              <button className="btn small" onClick={() => copy(envName, `变量名 ${envName}`)}>
                <Icon name="copy" size={13} />复制变量名
              </button>
              <button className="btn small" disabled={!helperValue} onClick={() => copy(helperValue, "变量值")}>
                <Icon name="copy" size={13} />复制变量值
              </button>
              <button
                className="btn small"
                disabled={!helperValue}
                onClick={() => copy(
                  cfg.windows_env_settings_supported ? psCmd : shCmd,
                  cfg.windows_env_settings_supported ? "PowerShell 设置命令" : "Shell export 命令",
                )}
              >
                <Icon name="terminal" size={13} />{cfg.windows_env_settings_supported ? "复制 PowerShell 命令" : "复制 export 命令"}
              </button>
            </div>
          </Row>
        )}
      </Group>

      <Group
        title="启用项目"
        note="只有勾选的项目在派活时才会注入 PDS MCP；未勾选项目与临时会话完全不注入。"
      >
        <Row
          label={`已选 ${selectedIds.length} / ${projects.length} 个项目`}
          desc={projects.length === 0 ? "尚未登记项目，请先在「项目」中添加本地仓库" : "按项目勾选是否启用 PDS"}
        >
          {projects.length > 0 && (
            <>
              <button className="link" onClick={() => setEnabledProjects(projects.map((p) => p.id))}>全选</button>
              <button className="link" onClick={() => setEnabledProjects([])}>清空</button>
            </>
          )}
        </Row>
        {projects.length > 0 && (
          <div className="pds-proj-list">
            {projects.map((p) => {
              const on = selectedIds.includes(p.id);
              return (
                <label key={p.id} className="fr pick pds-proj-row">
                  <input type="checkbox" checked={on} onChange={() => toggleProject(p.id)} />
                  <div className="fr-t">
                    {p.name}
                    <small>{p.local_path ?? p.remote_url ?? "未检出路径"}</small>
                  </div>
                  <span className={"pds-pill " + (on ? "ro" : "off")}>{on ? "注入 MCP" : "不注入"}</span>
                </label>
              );
            })}
          </div>
        )}
      </Group>

      <Group title="保存与测试">
        <Row
          label="保存配置"
          desc={
            cfg.last_checked_at
              ? `上次测试：${timeAgo(cfg.last_checked_at)}${cfg.discovered_tools.length ? ` · 只读 ${readonlyCount} 个${writeCount ? `（已过滤 ${writeCount} 个非只读）` : ""}` : ""}`
              : "保存后可测试连接并自动发现只读工具"
          }
        >
          <button className="btn small" disabled={testing || busy || !url.trim()} onClick={testConn}>
            {testing ? "测试中…" : "测试连接"}
          </button>
          <button className="btn small primary" disabled={busy || testing || !url.trim()} onClick={saveConfig}>
            {busy ? "保存中…" : "保存配置"}
          </button>
        </Row>
        {lastTest && (
          <Row label="连接结果" desc={lastTest.server_name ? `${lastTest.server_name} · ${lastTest.latency_ms}ms` : `${lastTest.latency_ms}ms`}>
            <span className={"dot " + (lastTest.ok ? "dot-ok" : "dot-w")} />
            <span className={lastTest.ok ? "ok small" : "bad small"}>{lastTest.message}</span>
          </Row>
        )}
        {!lastTest && cfg.last_error && (
          <Row label="上次错误">
            <span className="bad small">{cfg.last_error}</span>
          </Row>
        )}
        <Row label="只读接口范围参考" desc="对齐旧版 contracts/pds-api.md（项目/成员/错误日志，不含鉴权）">
          <button className="btn small" aria-expanded={showRefs} onClick={() => setShowRefs(!showRefs)}>
            {showRefs ? "收起" : "查看"}
          </button>
        </Row>
        {showRefs && (
          <div className="feishu-guide">
            <ol>
              {cfg.readonly_contract_refs.map((r) => (
                <li key={r.legacy_endpoint}>
                  <b>{r.scope}</b>：<code>{r.legacy_endpoint}</code> — {r.summary}
                </li>
              ))}
            </ol>
          </div>
        )}
      </Group>
    </>
  );
}
