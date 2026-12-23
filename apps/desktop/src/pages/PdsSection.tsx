import { useEffect, useState } from "react";
import { api, timeAgo, type PdsCredentialMode, type PdsMcpConfigView, type PdsTestResult } from "../api";
import { toast, toastError } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";

/** 设置页：PDS 可选只读 MCP 数据源插件配置（不参与登录鉴权；无 PDS 团队零影响）。 */
export function PdsSection() {
  const [cfg, setCfg] = useState<PdsMcpConfigView | null>(null);
  const [enabled, setEnabled] = useState(false);
  const [url, setUrl] = useState("");
  const [serverName, setServerName] = useState("pds");
  const [credMode, setCredMode] = useState<PdsCredentialMode>("vault");
  const [tokenEnvVar, setTokenEnvVar] = useState("DEVPULSE_PDS_MCP_TOKEN");
  const [vaultToken, setVaultToken] = useState("");
  const [helperToken, setHelperToken] = useState("");
  const [readOnlyOnly, setReadOnlyOnly] = useState(true);
  const [allowedTools, setAllowedTools] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [lastTest, setLastTest] = useState<PdsTestResult | null>(null);
  const [showRefs, setShowRefs] = useState(false);

  const applyView = (c: PdsMcpConfigView) => {
    setCfg(c);
    setEnabled(c.enabled);
    setUrl(c.url);
    setServerName(c.server_name);
    setCredMode(c.credential_mode);
    setTokenEnvVar(c.token_env_var);
    setReadOnlyOnly(c.read_only_only);
    setAllowedTools(c.allowed_tools);
  };

  const load = async (silent = false) => {
    try {
      const c = await api.pdsMcpConfig();
      applyView(c);
    } catch (e) {
      if (!silent) toastError(e, "读取 PDS MCP 配置失败");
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

  const saveConfig = async (clearToken = false) => {
    setBusy(true);
    try {
      const next = await api.pdsMcpSaveConfig({
        enabled,
        url,
        server_name: serverName,
        credential_mode: cfg?.windows_env_only ? "env_var" : credMode,
        token_env_var: tokenEnvVar,
        token: clearToken || credMode === "env_var" || cfg?.windows_env_only ? null : (vaultToken.trim() || null),
        clear_token: clearToken,
        read_only_only: readOnlyOnly,
        allowed_tools: allowedTools,
      });
      applyView(next);
      setVaultToken("");
      toast(
        "PDS MCP 配置已保存",
        clearToken
          ? "已清除加密保存的令牌"
          : next.enabled
            ? "下次派活将自动向 agent 注入 PDS MCP 工具（只读优先）"
            : "已关闭 PDS MCP 注入，对无 PDS 团队零影响",
        "success",
      );
    } catch (e) {
      toastError(e, "保存 PDS MCP 配置失败");
    } finally {
      setBusy(false);
    }
  };

  const testConn = async () => {
    setTesting(true);
    try {
      // 测试前先保存地址与凭据设定，避免测到旧配置
      const saved = await api.pdsMcpSaveConfig({
        enabled,
        url,
        server_name: serverName,
        credential_mode: cfg?.windows_env_only ? "env_var" : credMode,
        token_env_var: tokenEnvVar,
        token: credMode === "env_var" || cfg?.windows_env_only ? null : (vaultToken.trim() || null),
        read_only_only: readOnlyOnly,
        allowed_tools: allowedTools,
      });
      applyView(saved);
      setVaultToken("");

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

  const toggleTool = (name: string) => {
    if (!cfg) return;
    const base = allowedTools.length > 0
      ? allowedTools
      : cfg.discovered_tools.filter((t) => !readOnlyOnly || t.read_only).map((t) => t.name);
    const has = base.includes(name);
    const next = has ? base.filter((x) => x !== name) : [...base, name];
    setAllowedTools(next);
  };

  if (!cfg) return null;

  const isEnvMode = cfg.windows_env_only || credMode === "env_var";
  const envName = tokenEnvVar.trim() || "DEVPULSE_PDS_MCP_TOKEN";
  const psCmd = `[Environment]::SetEnvironmentVariable('${envName}', '${helperToken.replace(/'/g, "''")}', 'User')`;
  const shCmd = `export ${envName}='${helperToken.replace(/'/g, "'\\''")}'`;
  const tools = cfg.discovered_tools;
  const readonlyCount = tools.filter((t) => t.read_only).length;
  const writeCount = tools.length - readonlyCount;

  return (
    <>
      <Group
        title="PDS MCP 数据源（可选插件）"
        note="PDS 在 DevPulse v2 中已降级为可选只读 MCP 数据源插件，绝不参与登录鉴权；默认关闭，未启用时不会注入任何参数，对无 PDS 的团队零影响。"
      >
        <label className="fr">
          <div className="fr-t">
            启用 PDS MCP 数据源
            <small>开启后，派活时自动把只读优先的 PDS MCP 工具注入 codex agent</small>
          </div>
          <input type="checkbox" className="switch" checked={enabled} onChange={(e) => setEnabled(e.target.checked)} />
        </label>
        <Row stack label="PDS MCP 地址" desc="Streamable HTTP MCP 端点（例如 https://pds.internal/mcp）">
          <input
            className="input"
            aria-label="PDS MCP 地址"
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="https://pds.internal/mcp"
          />
        </Row>
        <Row label="MCP 服务标识" desc="注入到 agent 的服务名（默认 pds）">
          <input
            className="input pds-short-input"
            aria-label="MCP 服务标识"
            value={serverName}
            onChange={(e) => setServerName(e.target.value)}
            placeholder="pds"
          />
        </Row>
      </Group>

      <Group
        title="访问令牌（安全存储）"
        note={
          cfg.windows_env_only
            ? "Windows 版 MCP 凭据统一走系统环境变量，绝不落入 devpulse.db 或磁盘文件；创建/修改后点“重新检测”即可生效，无需重启。"
            : isEnvMode
              ? "当前使用系统环境变量模式，派活时直接读取环境变量，令牌不落盘。"
              : `令牌采用 Encrypt-then-MAC 独立加密存储（${cfg.storage_backend}），绝不写入 devpulse.db、不进命令行参数与明文日志。`
        }
      >
        {!cfg.windows_env_only ? (
          <div role="radiogroup" aria-label="PDS 令牌来源">
            <label className="fr pick">
              <div className="fr-t">
                加密保险箱（推荐）
                <small>以 0600 权限加密存放在本机数据目录，派活时仅经子进程内存注入</small>
              </div>
              <input
                type="radio"
                name="pds-cred-mode"
                checked={credMode === "vault"}
                onChange={() => setCredMode("vault")}
              />
            </label>
            <label className="fr pick">
              <div className="fr-t">
                系统环境变量
                <small>与 Windows 版同口径，从环境变量读取令牌，不在磁盘保存凭据</small>
              </div>
              <input
                type="radio"
                name="pds-cred-mode"
                checked={credMode === "env_var"}
                onChange={() => setCredMode("env_var")}
              />
            </label>
          </div>
        ) : (
          <Row label="凭据存储方式" desc="Windows 版强制走系统环境变量，避免明文落盘">
            <span className="cap-tag">Windows 环境变量</span>
          </Row>
        )}

        {!isEnvMode ? (
          <Row
            stack
            label="PDS MCP 令牌"
            desc={cfg.has_vault_token ? "已加密保存（保存后不回显明文；留空保持不变，填写新值将覆盖）" : "填写个人或只读服务令牌（将以 Bearer Token 发送）"}
          >
            <div className="feishu-secret-row">
              <input
                className="input"
                type="password"
                aria-label="PDS MCP 令牌"
                autoComplete="off"
                value={vaultToken}
                onChange={(e) => setVaultToken(e.target.value)}
                placeholder={cfg.has_vault_token ? "••••••••••••（已安全保存）" : "粘贴 PDS MCP 令牌"}
              />
              {cfg.has_vault_token && (
                <button className="link danger" disabled={busy} onClick={() => saveConfig(true)}>清除令牌</button>
              )}
            </div>
          </Row>
        ) : (
          <>
            <Row label="环境变量名" desc="Codex 通过 bearer_token_env_var 读取该变量">
              <input
                className="input pds-env-input"
                aria-label="PDS 环境变量名"
                value={tokenEnvVar}
                onChange={(e) => setTokenEnvVar(e.target.value)}
                placeholder="DEVPULSE_PDS_MCP_TOKEN"
              />
              <button className="btn small" onClick={() => copy(envName, `变量名 ${envName}`)}>
                <Icon name="copy" size={13} />复制变量名
              </button>
            </Row>
            <Row label="检测状态" desc={`当前检查变量：${envName}（不回显变量值）`}>
              <span className={"dot " + (cfg.env_var_present ? "dot-ok" : "dot-w")} />
              <span>{cfg.env_var_present ? "已检测到环境变量" : "未检测到环境变量"}</span>
              <button className="btn small" onClick={() => load()}>
                <Icon name="refresh" size={13} />重新检测
              </button>
            </Row>
            <Row
              stack
              label="变量值复制助手（不落盘）"
              desc="可临时粘贴令牌以便一键复制变量名/值或设置命令；内容仅停留在本页内存，绝不写入数据库或磁盘"
            >
              <div className="feishu-secret-row">
                <input
                  className="input"
                  type="password"
                  aria-label="临时令牌值"
                  autoComplete="off"
                  value={helperToken}
                  onChange={(e) => setHelperToken(e.target.value)}
                  placeholder="粘贴令牌值用于复制（不保存）"
                />
                {helperToken && (
                  <button className="link" onClick={() => setHelperToken("")}>清空</button>
                )}
              </div>
              <div className="pds-btn-row">
                <button className="btn small" onClick={() => copy(envName, `变量名 ${envName}`)}>
                  <Icon name="copy" size={13} />复制变量名
                </button>
                <button className="btn small" disabled={!helperToken} onClick={() => copy(helperToken, "变量值")}>
                  <Icon name="copy" size={13} />复制变量值
                </button>
                <button
                  className="btn small"
                  disabled={!helperToken}
                  onClick={() => copy(cfg.windows_env_only ? psCmd : shCmd, cfg.windows_env_only ? "PowerShell 设置命令" : "Shell export 命令")}
                >
                  <Icon name="terminal" size={13} />{cfg.windows_env_only ? "复制 PowerShell 命令" : "复制 export 命令"}
                </button>
              </div>
            </Row>
            <Row
              label="系统环境变量设置"
              desc={
                cfg.windows_env_only
                  ? "一键打开 Windows“环境变量”窗口，新建用户变量后点上方“重新检测”"
                  : "Windows 版支持一键打开系统环境变量窗口；macOS/Linux 请写入 ~/.zshrc 或切换加密保险箱"
              }
            >
              <button className="btn small primary" onClick={openEnvDialog}>
                <Icon name="external" size={13} />打开系统环境变量设置
              </button>
            </Row>
          </>
        )}
      </Group>

      <Group
        title="只读优先与工具注入"
        note="派活时优先注入只读工具（项目运行版本、项目成员、历史错误日志快照等），写/变更/鉴权类工具默认拦截，保障只读边界。"
      >
        <label className="fr">
          <div className="fr-t">
            仅注入只读工具（只读优先）
            <small>自动依据 MCP annotations 与工具命名过滤写操作，并通过 enabled_tools 限制给 agent</small>
          </div>
          <input type="checkbox" className="switch" checked={readOnlyOnly} onChange={(e) => setReadOnlyOnly(e.target.checked)} />
        </label>
        <Row label="保存与探测" desc={cfg.last_checked_at ? `上次探测：${timeAgo(cfg.last_checked_at)}` : "保存后点击“测试连接”可自动发现并分类工具"}>
          <button className="btn small" disabled={testing || busy || !url.trim()} onClick={testConn}>
            {testing ? "探测中…" : "测试连接并发现工具"}
          </button>
          <button className="btn small primary" disabled={busy || testing} onClick={() => saveConfig(false)}>
            {busy ? "保存中…" : "保存配置"}
          </button>
        </Row>
        {lastTest && (
          <Row label="探测结果" desc={lastTest.server_name ? `${lastTest.server_name}${lastTest.server_version ? ` ${lastTest.server_version}` : ""} · ${lastTest.latency_ms}ms` : `${lastTest.latency_ms}ms`}>
            <span className={"dot " + (lastTest.ok ? "dot-ok" : "dot-w")} />
            <span className={lastTest.ok ? "ok small" : "bad small"}>{lastTest.message}</span>
          </Row>
        )}
        {!lastTest && cfg.last_error && (
          <Row label="上次错误">
            <span className="bad small">{cfg.last_error}</span>
          </Row>
        )}
        {tools.length > 0 && (
          <Row
            stack
            label={`已发现工具（${tools.length} 个：只读 ${readonlyCount}，受限 ${writeCount}）`}
            desc={allowedTools.length > 0 ? "已启用手动勾选白名单（修改后请点“保存配置”）" : "当前自动放行全部只读工具；也可勾选指定工具子集"}
          >
            <div className="pds-tool-list">
              {tools.map((t) => {
                const blocked = readOnlyOnly && !t.read_only;
                const checked = !blocked && (allowedTools.length === 0 ? t.read_only || !readOnlyOnly : allowedTools.includes(t.name));
                return (
                  <label key={t.name} className={"pds-tool-item" + (blocked ? " blocked" : "")}>
                    <input
                      type="checkbox"
                      checked={checked}
                      disabled={blocked}
                      onChange={() => toggleTool(t.name)}
                    />
                    <div className="pds-tool-main">
                      <div className="pds-tool-head">
                        <code>{t.name}</code>
                        <span className={"pds-pill " + (t.read_only ? "ro" : "rw")}>
                          {t.read_only ? "只读" : blocked ? "写入 · 已拦截" : "非只读"}
                        </span>
                      </div>
                      <small>{t.description || t.reason}</small>
                    </div>
                  </label>
                );
              })}
            </div>
            {allowedTools.length > 0 && (
              <div className="pds-btn-row">
                <button className="link" onClick={() => setAllowedTools([])}>恢复自动放行全部只读工具</button>
              </div>
            )}
          </Row>
        )}
      </Group>

      <Group title="只读接口范围参考（旧版 contracts/pds-api.md）">
        <Row label="查看只读能力对照" desc="完整接入规范见仓库 docs/pds-mcp.md">
          <button className="btn small" aria-expanded={showRefs} onClick={() => setShowRefs(!showRefs)}>
            {showRefs ? "收起" : "查看对照"}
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
            <p className="muted small" style={{ marginTop: 8 }}>
              说明：旧版登录与 Token 校验接口（<code>verify-token</code> / <code>verify-credentials</code> / <code>verify-subject</code>）已从 DevPulse v2 剥离，PDS 不参与任何登录鉴权。
            </p>
          </div>
        )}
      </Group>
    </>
  );
}
