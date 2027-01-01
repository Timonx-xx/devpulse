import { Loading } from "../components/Status";
import { useEffect, useState } from "react";
import {
  api,
  timeAgo,
  type ConnectorAuthMode,
  type ConnectorListResponse,
  type ConnectorProjectScope,
  type ConnectorTestResult,
  type ConnectorTransport,
  type ConnectorView,
  type SaveConnectorRequest,
} from "../api";
import { getState, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon, type IconName } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { ProjectScopeList } from "../components/ProjectScopeList";
import { Select, type Option } from "../components/Select";
import { groupProjects, groupSelection } from "../projects";

const DOT = { ok: "dot-ok", warn: "dot-w", off: "dot-off" } as const;

const TRANSPORT_OPTIONS: Option[] = [
  { value: "mcp_http", label: "MCP 服务地址（HTTP）", hint: "通过 HTTP 或 HTTPS 连接" },
  { value: "mcp_stdio", label: "MCP 本地命令", hint: "通过本机命令启动" },
];

const SCOPE_OPTIONS: Option[] = [
  { value: "all", label: "全部项目", hint: "任务需要时调用" },
  { value: "selected", label: "指定项目", hint: "仅对下方勾选的项目生效" },
];

function transportLabel(t: ConnectorTransport): string {
  switch (t) {
    case "mcp_http": return "MCP HTTP";
    case "mcp_stdio": return "MCP 命令";
    case "legacy_grafana": return "Grafana / Loki";
  }
}

function transportIcon(t: ConnectorTransport): IconName {
  switch (t) {
    case "mcp_http": return "link";
    case "mcp_stdio": return "terminal";
    case "legacy_grafana": return "search";
  }
}

/** 支持按行或按空格（含单双引号）解析命令参数。 */
export function parseArgsInput(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed) return [];
  if (trimmed.includes("\n")) {
    return trimmed
      .split(/\r?\n/)
      .map((l) => l.trim())
      .filter(Boolean);
  }
  const out: string[] = [];
  let cur = "";
  let quote: "'" | '"' | null = null;
  for (let i = 0; i < trimmed.length; i++) {
    const ch = trimmed[i];
    if (quote) {
      if (ch === quote) {
        quote = null;
      } else {
        cur += ch;
      }
    } else if (ch === "'" || ch === '"') {
      quote = ch;
    } else if (/\s/.test(ch)) {
      if (cur) {
        out.push(cur);
        cur = "";
      }
    } else {
      cur += ch;
    }
  }
  if (cur) out.push(cur);
  return out;
}

function formatArgsInput(args: string[]): string {
  if (!args.length) return "";
  return args.some((a) => /\s/.test(a)) ? args.join("\n") : args.join(" ");
}

function cardStatus(c: ConnectorView): { tone: "ok" | "warn" | "off"; text: string } {
  if (c.credential_error) return { tone: "warn", text: "系统凭据库读取异常" };
  if (!c.enabled) return { tone: "off", text: "已停用" };
  if (c.transport === "legacy_grafana") {
    if (!c.url.trim() || !c.token_configured) return { tone: "warn", text: "待补全地址或只读令牌" };
    if (!c.grafana?.datasource_uid?.trim()) return { tone: "warn", text: "待选择 Loki 数据源" };
  }
  if (c.auth_mode === "env_var" && !c.env_var_present) {
    return { tone: "warn", text: `未检测到环境变量 ${c.token_env_var}` };
  }
  if (c.auth_mode === "keyring" && !c.token_configured) {
    return { tone: "warn", text: "尚未存入系统凭据库令牌" };
  }
  if (c.last_error) return { tone: "warn", text: "上次连接测试失败" };

  if (c.project_scope === "selected") {
    const n = groupProjects(getState().projects).filter(
      (g) => groupSelection(g, c.enabled_project_ids) !== "none",
    ).length;
    if (n === 0) return { tone: "warn", text: "尚未选择适用项目" };
    return { tone: "ok", text: `已启用 · 仅 ${n} 个项目` };
  }
  if (c.transport === "legacy_grafana") {
    const ds = c.grafana?.datasource_name?.trim() || c.grafana?.datasource_uid?.trim() || "";
    return { tone: "ok", text: ds ? `已启用 · 数据源 ${ds} · 全部项目` : "已启用 · 全部项目" };
  }
  const toolNote = c.discovered_tools.length > 0 ? ` · ${c.discovered_tools.length} 个工具` : "";
  return { tone: "ok", text: `已启用 · 全部项目${toolNote}` };
}

function targetSummary(c: ConnectorView): string {
  if (c.transport === "mcp_stdio") {
    const args = c.args.length ? ` ${c.args.join(" ")}` : "";
    return `${c.command}${args}`;
  }
  return c.url || "未填写地址";
}

function authSummary(c: ConnectorView, backendLabel: string): string {
  if (c.auth_mode === "env_var") return `环境变量 ${c.token_env_var}`;
  if (c.auth_mode === "keyring") {
    return c.transport === "mcp_stdio" && c.token_env_var
      ? `${backendLabel} → ${c.token_env_var}`
      : backendLabel;
  }
  return "无鉴权";
}

/** 设置页「连接器」：无预设卡片，空状态 + 自定义添加、列表管理与测试连接。 */
export function ConnectorsSection() {
  const [data, setData] = useState<ConnectorListResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [mode, setMode] = useState<{ kind: "list" } | { kind: "create" } | { kind: "edit"; id: string }>({
    kind: "list",
  });
  const [busyId, setBusyId] = useState<string | null>(null);
  const [testingId, setTestingId] = useState<string | null>(null);

  const load = async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      setData(await api.connectorsList());
    } catch (e) {
      if (!silent) toastError(e, "读取连接器列表失败");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    load();
  }, []);

  const toggleEnabled = async (c: ConnectorView, next: boolean) => {
    setBusyId(c.id);
    try {
      const updated = await api.connectorsSetEnabled(c.id, next);
      setData((prev) =>
        prev
          ? { ...prev, connectors: prev.connectors.map((x) => (x.id === updated.id ? updated : x)) }
          : prev,
      );
      toast(next ? `已启用 ${updated.name}` : `已停用 ${updated.name}`, undefined, next ? "success" : "info");
    } catch (e) {
      toastError(e, next ? `启用 ${c.name} 失败` : `停用 ${c.name} 失败`);
    } finally {
      setBusyId(null);
    }
  };

  const testCard = async (c: ConnectorView) => {
    setTestingId(c.id);
    try {
      const r = await api.connectorsTestConnection(c.id);
      await load(true);
      toast(
        r.ok ? `${c.name} 连接正常` : `${c.name} 连接异常`,
        r.message,
        r.ok ? "success" : "error",
      );
    } catch (e) {
      toastError(e, `测试 ${c.name} 失败`);
    } finally {
      setTestingId(null);
    }
  };

  const deleteCard = async (c: ConnectorView) => {
    const ok = await confirmDialog(
      `删除连接器「${c.name}」？`,
      <div>
        <p>删除后，新任务将无法使用此连接器。</p>
        {c.auth_mode === "keyring" && (
          <p className="muted small">已保存在系统凭据库中的令牌也会一并清除。</p>
        )}
      </div>,
      { okText: "删除", danger: true },
    );
    if (!ok) return;
    setBusyId(c.id);
    try {
      await api.connectorsDelete(c.id);
      await load(true);
      toast(`已删除 ${c.name}`, undefined, "info");
    } catch (e) {
      toastError(e, `删除 ${c.name} 失败`);
    } finally {
      setBusyId(null);
    }
  };

  const backendLabel = data?.credential_backend_label ?? "系统凭据库";
  const winEnvSupported = data?.windows_env_settings_supported ?? false;

  if (mode.kind === "create") {
    return (
      <ConnectorEditor
        initial={null}
        backendLabel={backendLabel}
        windowsEnvSupported={winEnvSupported}
        onBack={() => setMode({ kind: "list" })}
        onSaved={async (saved, stay) => {
          await load(true);
          if (stay) {
            setMode({ kind: "edit", id: saved.id });
          } else {
            setMode({ kind: "list" });
          }
        }}
        onDeleted={async () => {
          await load(true);
          setMode({ kind: "list" });
        }}
      />
    );
  }

  if (mode.kind === "edit") {
    const editing = data?.connectors.find((c) => c.id === mode.id) ?? null;
    if (!editing) {
      return (
        <div className="conn-back">
          <button className="btn small" onClick={() => setMode({ kind: "list" })}>
            <Icon name="chevron" size={13} className="conn-back-i" />返回连接器列表
          </button>
          <span className="muted small">未找到该连接器</span>
        </div>
      );
    }
    return (
      <ConnectorEditor
        key={editing.id}
        initial={editing}
        backendLabel={backendLabel}
        windowsEnvSupported={winEnvSupported}
        onBack={() => setMode({ kind: "list" })}
        onSaved={async (_saved, stay) => {
          await load(true);
          if (!stay) setMode({ kind: "list" });
        }}
        onDeleted={async () => {
          await load(true);
          setMode({ kind: "list" });
        }}
      />
    );
  }

  const connectors = data?.connectors ?? [];

  if (loading && !data) {
    return <div className="pad"><Loading>正在读取连接器配置</Loading></div>;
  }

  if (connectors.length === 0) {
    return (
      <Group note="仅允许指定项目使用连接器，令牌不会以明文保存。">
        <div className="conn-empty">
          <span className="conn-empty-ic"><Icon name="tool" size={22} /></span>
          <b>尚未添加连接器</b>
          <p className="muted small">
            可连接远程服务或运行本机命令，令牌可存于 {backendLabel}。
          </p>
          <button className="btn primary" onClick={() => setMode({ kind: "create" })}>
            <Icon name="plus" size={14} />添加连接器
          </button>
        </div>
      </Group>
    );
  }

  return (
    <Group note="已启用的连接器仅在所选项目中可用。">
      <Row
        label={`已添加 ${connectors.length} 个连接器`}
        desc={`令牌可来自环境变量或 ${backendLabel}，不会同步`}
      >
        <button className="btn small primary" onClick={() => setMode({ kind: "create" })}>
          <Icon name="plus" size={13} />添加连接器
        </button>
      </Row>
      {connectors.map((c) => {
        const st = cardStatus(c);
        const busy = busyId === c.id;
        const testing = testingId === c.id;
        return (
          <div key={c.id} className="fr conn-card">
            <span className="conn-ic"><Icon name={transportIcon(c.transport)} size={18} /></span>
            <div className="fr-t">
              <div className="conn-title-row">
                <b>{c.name}</b>
                <span className="opt-badge">{transportLabel(c.transport)}</span>
                {c.readonly_only && c.transport !== "legacy_grafana" && (
                  <span className="opt-badge">仅只读</span>
                )}
              </div>
              <small className="clip" title={targetSummary(c)}>
                {targetSummary(c)} · {authSummary(c, backendLabel)}
              </small>
              <span className="conn-st">
                <span className={"dot " + DOT[st.tone]} />{st.text}
                {c.last_checked_at ? ` · 上次测试 ${timeAgo(c.last_checked_at)}` : ""}
              </span>
            </div>
            <div className="conn-acts">
              <button
                className="btn small"
                disabled={busy || testing}
                aria-label={`测试连接 ${c.name}`}
                onClick={() => testCard(c)}
              >
                {testing ? "测试中…" : "测试连接"}
              </button>
              <button
                className="btn small"
                disabled={busy || testing}
                aria-label={`编辑 ${c.name}`}
                onClick={() => setMode({ kind: "edit", id: c.id })}
              >
                编辑
              </button>
              <button
                className="btn small ghost"
                disabled={busy || testing}
                aria-label={`删除 ${c.name}`}
                title="删除连接器"
                onClick={() => deleteCard(c)}
              >
                <Icon name="trash" size={13} />
              </button>
              <input
                type="checkbox"
                className="switch"
                aria-label={`启用 ${c.name}`}
                disabled={busy || testing}
                checked={c.enabled}
                onChange={(e) => toggleEnabled(c, e.target.checked)}
              />
            </div>
          </div>
        );
      })}
    </Group>
  );
}

interface EditorProps {
  initial: ConnectorView | null;
  backendLabel: string;
  windowsEnvSupported: boolean;
  onBack: () => void;
  onSaved: (saved: ConnectorView, stay: boolean) => Promise<void>;
  onDeleted: () => Promise<void>;
}

function ConnectorEditor({
  initial,
  backendLabel,
  windowsEnvSupported,
  onBack,
  onSaved,
  onDeleted,
}: EditorProps) {
  const projects = useStore((s) => s.projects);
  const isLegacyGrafana = initial?.transport === "legacy_grafana";

  const [name, setName] = useState(initial?.name ?? "");
  const [enabled, setEnabled] = useState(initial?.enabled ?? true);
  const [transport, setTransport] = useState<ConnectorTransport>(initial?.transport ?? "mcp_http");
  const [url, setUrl] = useState(initial?.url ?? "");
  const [command, setCommand] = useState(initial?.command ?? "");
  const [argsText, setArgsText] = useState(formatArgsInput(initial?.args ?? []));
  const [authMode, setAuthMode] = useState<ConnectorAuthMode>(
    initial?.auth_mode ?? (isLegacyGrafana ? "keyring" : "none"),
  );
  const [tokenEnvVar, setTokenEnvVar] = useState(initial?.token_env_var ?? "");
  const [tokenInput, setTokenInput] = useState("");
  const [readonlyOnly, setReadonlyOnly] = useState(initial?.readonly_only ?? false);
  const [projectScope, setProjectScope] = useState<ConnectorProjectScope>(initial?.project_scope ?? "all");
  const [enabledProjects, setEnabledProjects] = useState<string[]>(initial?.enabled_project_ids ?? []);

  // 已迁移 LegacyGrafana 字段
  const [datasourceUid, setDatasourceUid] = useState(initial?.grafana?.datasource_uid ?? "");
  const [showManualUid, setShowManualUid] = useState(
    Boolean(
      initial?.grafana?.datasource_uid &&
        !initial.grafana.discovered_datasources.some((d) => d.uid === initial.grafana?.datasource_uid),
    ),
  );
  const [defaultWindow, setDefaultWindow] = useState(initial?.grafana?.default_window_minutes ?? 30);
  const [maxWindow, setMaxWindow] = useState(initial?.grafana?.max_window_minutes ?? 360);
  const [maxLines, setMaxLines] = useState(initial?.grafana?.max_lines ?? 100);

  // 辅助状态
  const [showGrafanaLimits, setShowGrafanaLimits] = useState(false);
  const [showEnvTools, setShowEnvTools] = useState(false);
  const [showEnvHelper, setShowEnvHelper] = useState(false);
  const [showStdioEnvName, setShowStdioEnvName] = useState(
    Boolean(initial?.token_env_var && initial.token_env_var !== "MCP_TOKEN"),
  );
  const [helperValue, setHelperValue] = useState("");
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [lastTest, setLastTest] = useState<ConnectorTestResult | null>(null);

  useEffect(() => {
    if (!initial) return;
    if (initial.grafana?.datasource_uid && !datasourceUid) {
      setDatasourceUid(initial.grafana.datasource_uid);
    }
  }, [initial?.grafana?.datasource_uid]);

  const validProjectIds = () => enabledProjects.filter((id) => projects.some((p) => p.id === id));

  const buildRequest = (): SaveConnectorRequest => {
    if (isLegacyGrafana) {
      const trimmedUid = datasourceUid.trim();
      const dsName =
        initial?.grafana?.discovered_datasources.find((d) => d.uid === trimmedUid)?.name ?? trimmedUid;
      const req: SaveConnectorRequest = {
        id: initial!.id,
        name: name.trim(),
        enabled,
        url: url.trim(),
        datasource_uid: trimmedUid,
        datasource_name: dsName,
        project_scope: projectScope,
        enabled_project_ids: projectScope === "selected" ? validProjectIds() : [],
        default_window_minutes: Math.max(5, Math.min(1440, Number(defaultWindow) || 30)),
        max_window_minutes: Math.max(5, Math.min(1440, Number(maxWindow) || 360)),
        max_lines: Math.max(10, Math.min(200, Number(maxLines) || 100)),
      };
      if (tokenInput.trim()) req.token = tokenInput.trim();
      return req;
    }

    const req: SaveConnectorRequest = {
      id: initial?.id,
      name: name.trim(),
      enabled,
      transport,
      auth_mode: authMode,
      readonly_only: readonlyOnly,
      project_scope: projectScope,
      enabled_project_ids: projectScope === "selected" ? validProjectIds() : [],
    };
    if (transport === "mcp_http") {
      req.url = url.trim();
    } else {
      req.command = command.trim();
      req.args = parseArgsInput(argsText);
    }
    if (authMode === "env_var") {
      req.token_env_var = tokenEnvVar.trim();
    } else if (authMode === "keyring" && transport === "mcp_stdio") {
      req.token_env_var = tokenEnvVar.trim() || "MCP_TOKEN";
    }
    if (authMode === "keyring" && tokenInput.trim()) {
      req.token = tokenInput.trim();
    }
    return req;
  };

  const validateDraft = (): string | null => {
    if (!name.trim()) return "请填写连接器名称";
    if (isLegacyGrafana) {
      if (!url.trim()) return "请填写 Grafana 地址";
      return null;
    }
    if (transport === "mcp_http" && !url.trim()) return "请输入以 http:// 或 https:// 开头的服务地址";
    if (transport === "mcp_stdio" && !command.trim()) return "请输入本地启动命令";
    if (authMode === "env_var" && !tokenEnvVar.trim()) return "请填写环境变量名";
    return null;
  };

  const handleSave = async (andTest = false) => {
    const err = validateDraft();
    if (err) {
      toast("配置不完整", err, "warn");
      return;
    }
    setBusy(true);
    try {
      const saved = await api.connectorsSave(buildRequest());
      setTokenInput("");
      if (!andTest) {
        toast(initial ? "已保存修改" : "已添加连接器", saved.name, "success");
        await onSaved(saved, false);
        return;
      }
      setTesting(true);
      const r = await api.connectorsTestConnection(saved.id);
      setLastTest(r);
      await onSaved(saved, true);
      toast(
        r.ok ? `${saved.name} 连接正常` : `${saved.name} 连接异常`,
        r.message,
        r.ok ? "success" : "error",
      );
    } catch (e) {
      toastError(e, andTest ? "保存或测试连接失败" : "保存连接器失败");
    } finally {
      setTesting(false);
      setBusy(false);
    }
  };

  const clearKeyringToken = async () => {
    if (!initial) return;
    setBusy(true);
    try {
      const saved = await api.connectorsSave({ id: initial.id, clear_token: true });
      setTokenInput("");
      setEnabled(saved.enabled);
      setLastTest(null);
      await onSaved(saved, true);
      toast("已清除令牌", `已从${backendLabel}移除该连接器令牌`, "info");
    } catch (e) {
      toastError(e, "清除令牌失败");
    } finally {
      setBusy(false);
    }
  };

  const handleDelete = async () => {
    if (!initial) return;
    const ok = await confirmDialog(
      `删除连接器「${initial.name}」？`,
      <p>删除后该连接器及已存入系统凭据库的令牌将一并清除。</p>,
      { okText: "删除", danger: true },
    );
    if (!ok) return;
    setBusy(true);
    try {
      await api.connectorsDelete(initial.id);
      toast(`已删除 ${initial.name}`, undefined, "info");
      await onDeleted();
    } catch (e) {
      toastError(e, "删除连接器失败");
    } finally {
      setBusy(false);
    }
  };

  const copy = async (text: string, label: string) => {
    if (!text) return;
    try {
      await navigator.clipboard.writeText(text);
      toast("已复制", label, "success");
    } catch (e) {
      toastError(e);
    }
  };

  const openEnvDialog = async () => {
    try {
      const msg = await api.connectorsOpenEnvSettings();
      toast("系统环境变量设置", msg, "info");
    } catch (e) {
      toastError(e);
    }
  };

  const authOptions: Option[] = [
    { value: "none", label: "无需鉴权", hint: "不附加令牌或额外环境变量" },
    { value: "env_var", label: "操作系统环境变量", hint: "仅保存变量名，令牌绝不落盘" },
    { value: "keyring", label: `系统凭据库（${backendLabel}）`, hint: "令牌加密保存在系统凭据库" },
  ];

  const selectedIds = validProjectIds();
  const groups = groupProjects(projects);
  const selectedCount = groups.filter((g) => groupSelection(g, selectedIds) !== "none").length;
  const envName = tokenEnvVar.trim() || "MY_MCP_TOKEN";
  const psCmd = `[Environment]::SetEnvironmentVariable('${envName}', '${helperValue.replace(/'/g, "''")}', 'User')`;
  const shCmd = `export ${envName}='${helperValue.replace(/'/g, "'\\''")}'`;
  const dsOptions: Option[] = (initial?.grafana?.discovered_datasources ?? []).map((d) => ({
    value: d.uid,
    label: d.is_default ? `${d.name}（默认）` : d.name,
    hint: d.uid,
  }));

  return (
    <>
      <div className="conn-back">
        <button className="btn small" autoFocus onClick={onBack}>
          <Icon name="chevron" size={13} className="conn-back-i" />全部连接器
        </button>
        <b>{initial ? `编辑：${initial.name}` : "添加连接器"}</b>
      </div>

      <Group title="基本配置" note="保存后，所选项目可按需调用此服务。">
        <Row stack label="连接器名称" desc="用于区分不同服务">
          <input
            className="input"
            aria-label="连接器名称"
            value={name}
            onChange={(e) => setName(e.target.value)}
            placeholder="例如：内部工单、日志检索"
          />
        </Row>

        <label className="fr">
          <div className="fr-t">
            启用连接器
            <small>{enabled ? "保存后将按适用项目范围生效" : "已停用，任务无法使用"}</small>
          </div>
          <input
            type="checkbox"
            className="switch"
            aria-label="启用连接器"
            checked={enabled}
            onChange={(e) => setEnabled(e.target.checked)}
          />
        </label>

        {!isLegacyGrafana && (
          <>
            <Row label="连接类型" desc="选择远程地址或本地命令">
              <Select
                label="连接类型"
                value={transport}
                options={TRANSPORT_OPTIONS}
                onChange={(v) => setTransport(v as ConnectorTransport)}
              />
            </Row>

            {transport === "mcp_http" ? (
              <Row stack label="MCP 服务地址" desc="自动移除地址中的账号和密码">
                <input
                  className="input"
                  aria-label="MCP 服务地址"
                  value={url}
                  onChange={(e) => setUrl(e.target.value)}
                  placeholder="https://mcp.example.com/mcp"
                />
              </Row>
            ) : (
              <>
                <Row stack label="本地启动命令" desc="可执行命令名（支持 PATH 查找）或绝对路径">
                  <input
                    className="input"
                    aria-label="本地启动命令"
                    value={command}
                    onChange={(e) => setCommand(e.target.value)}
                    placeholder="例如：npx、uvx、node 或 /usr/local/bin/my-mcp"
                  />
                </Row>
                <Row stack label="命令参数（可选）" desc="空格分隔或每行一个参数（含空格的参数请换行或加引号）">
                  <textarea
                    className="input"
                    aria-label="命令参数"
                    rows={2}
                    value={argsText}
                    onChange={(e) => setArgsText(e.target.value)}
                    placeholder="例如：-y @modelcontextprotocol/server-filesystem /path/to/dir"
                  />
                </Row>
              </>
            )}

            <label className="fr">
              <div className="fr-t">
                仅允许只读工具
                <small>根据工具声明和名称过滤写入、删除和发布操作</small>
              </div>
              <input
                type="checkbox"
                className="switch"
                aria-label="仅允许只读工具"
                checked={readonlyOnly}
                onChange={(e) => setReadonlyOnly(e.target.checked)}
              />
            </label>
          </>
        )}
      </Group>

      {isLegacyGrafana ? (
        <>
          <Group
            title="连接与系统凭据库"
            note={`地址和只读令牌保存在 ${backendLabel}。`}
          >
            <Row stack label="Grafana 地址" desc="支持 http:// 或 https://">
              <input
                className="input"
                aria-label="Grafana 地址"
                value={url}
                onChange={(e) => setUrl(e.target.value)}
                placeholder="https://grafana.internal"
              />
            </Row>
            <Row stack label="只读令牌" desc="仅具 Viewer / 日志只读权限的 Service Account Token">
              <div className="feishu-secret-row">
                <input
                  className="input"
                  type="password"
                  aria-label="访问令牌"
                  autoComplete="off"
                  value={tokenInput}
                  onChange={(e) => setTokenInput(e.target.value)}
                  placeholder={
                    initial?.token_configured
                      ? `已存入${backendLabel}（留空保持不变）`
                      : `粘贴只读令牌（存入${backendLabel}）`
                  }
                />
                {initial?.token_configured && (
                  <button className="btn small" disabled={busy || testing} onClick={clearKeyringToken}>
                    清除令牌
                  </button>
                )}
              </div>
            </Row>
            <Row label="Loki 数据源" desc="保存并测试连接后可自动拉取，也可手填数据源 UID">
              {dsOptions.length > 0 && (
                <Select
                  label="Loki 数据源"
                  value={datasourceUid}
                  options={dsOptions}
                  placeholder="请选择 Loki 数据源"
                  onChange={setDatasourceUid}
                />
              )}
              <button
                className="btn small"
                aria-expanded={showManualUid}
                onClick={() => setShowManualUid(!showManualUid)}
              >
                {showManualUid ? "收起手动 UID" : "手动填 UID"}
              </button>
            </Row>
            {showManualUid && (
              <Row stack label="手动数据源 UID">
                <input
                  className="input pds-env-input"
                  aria-label="Loki 数据源 UID"
                  value={datasourceUid}
                  onChange={(e) => setDatasourceUid(e.target.value)}
                  placeholder="例如 loki-prod"
                />
              </Row>
            )}
            <Row
              label="高级查询限制"
              desc={`默认回看 ${defaultWindow} 分钟 · 最大 ${maxWindow} 分钟 · 最多 ${maxLines} 条`}
            >
              <button
                type="button"
                className="btn small"
                aria-expanded={showGrafanaLimits}
                onClick={() => setShowGrafanaLimits((v) => !v)}
              >
                {showGrafanaLimits ? "收起查询限制" : "调整查询限制"}
              </button>
            </Row>
            {showGrafanaLimits && (
              <>
                <Row label="默认回看时间窗（分钟）">
                  <input
                    className="input graf-num"
                    type="number"
                    min={5}
                    max={1440}
                    aria-label="默认回看时间窗"
                    value={defaultWindow}
                    onChange={(e) => setDefaultWindow(Number(e.target.value))}
                  />
                </Row>
                <Row label="单次最大时间窗（分钟）">
                  <input
                    className="input graf-num"
                    type="number"
                    min={5}
                    max={1440}
                    aria-label="单次最大时间窗"
                    value={maxWindow}
                    onChange={(e) => setMaxWindow(Number(e.target.value))}
                  />
                </Row>
                <Row label="单次最大条数">
                  <input
                    className="input graf-num"
                    type="number"
                    min={10}
                    max={200}
                    aria-label="单次最大条数"
                    value={maxLines}
                    onChange={(e) => setMaxLines(Number(e.target.value))}
                  />
                </Row>
              </>
            )}
          </Group>
        </>
      ) : (
        <Group
          title="凭据与鉴权"
          note={`从环境变量读取令牌，或加密保存在 ${backendLabel}。`}
        >
          <Row label="鉴权方式" desc="远程服务使用 Bearer 令牌，本地命令使用环境变量">
            <Select
              label="鉴权方式"
              value={authMode}
              options={authOptions}
              onChange={(v) => setAuthMode(v as ConnectorAuthMode)}
            />
          </Row>

          {authMode === "env_var" && (
            <>
              <Row label="环境变量名" desc="变量名须以字母或下划线开头">
                <input
                  className="input pds-env-input"
                  aria-label="环境变量名"
                  value={tokenEnvVar}
                  onChange={(e) => setTokenEnvVar(e.target.value)}
                  placeholder="MY_MCP_TOKEN"
                />
                <button className="btn small" onClick={() => copy(envName, `变量名 ${envName}`)}>
                  <Icon name="copy" size={13} />复制变量名
                </button>
              </Row>
              {initial && initial.auth_mode === "env_var" && (
                <Row label="变量检测" desc={`当前检测：${initial.token_env_var}（不回显变量值）`}>
                  <span className={"dot " + (initial.env_var_present ? "dot-ok" : "dot-w")} />
                  <span>{initial.env_var_present ? "已检测到" : "未检测到"}</span>
                </Row>
              )}
              <Row label="环境变量配置助手" desc="需要配置系统环境变量时可展开辅助入口">
                <button
                  type="button"
                  className="btn small"
                  data-testid="connector-env-tools-toggle"
                  aria-expanded={showEnvTools}
                  onClick={() => setShowEnvTools((v) => !v)}
                >
                  {showEnvTools ? "收起配置助手" : "展开配置助手"}
                </button>
              </Row>
              {showEnvTools && (
                <>
                  <Row label="系统环境变量" desc="打开系统设置或展开临时命令复制助手（不落盘）">
                    <button className="btn small" onClick={openEnvDialog}>
                      <Icon name="external" size={13} />打开系统环境变量设置
                    </button>
                    <button className="btn small" aria-expanded={showEnvHelper} onClick={() => setShowEnvHelper(!showEnvHelper)}>
                      {showEnvHelper ? "收起复制助手" : "复制设置命令"}
                    </button>
                  </Row>
                  {showEnvHelper && (
                    <Row stack label="临时变量值（不保存）">
                      <div className="feishu-secret-row">
                        <input
                          className="input"
                          type="password"
                          aria-label="临时变量值"
                          autoComplete="off"
                          value={helperValue}
                          onChange={(e) => setHelperValue(e.target.value)}
                          placeholder="粘贴令牌用于生成命令（绝不落盘）"
                        />
                        {helperValue && <button className="link" onClick={() => setHelperValue("")}>清空</button>}
                      </div>
                      <div className="pds-btn-row">
                        <button
                          className="btn small"
                          disabled={!helperValue}
                          onClick={() => copy(
                            windowsEnvSupported ? psCmd : shCmd,
                            windowsEnvSupported ? "PowerShell 设置命令" : "Shell export 命令",
                          )}
                        >
                          <Icon name="terminal" size={13} />{windowsEnvSupported ? "复制 PowerShell 命令" : "复制 export 命令"}
                        </button>
                      </div>
                    </Row>
                  )}
                </>
              )}
            </>
          )}

          {authMode === "keyring" && (
            <>
              {transport === "mcp_stdio" && (
                <>
                  <Row
                    label="子进程环境变量名"
                    desc={`默认通过 ${tokenEnvVar.trim() || "MCP_TOKEN"} 注入给当前连接器`}
                  >
                    <button
                      type="button"
                      className="btn small"
                      aria-expanded={showStdioEnvName}
                      onClick={() => setShowStdioEnvName((v) => !v)}
                    >
                      {showStdioEnvName ? "收起自定义" : "自定义变量名"}
                    </button>
                  </Row>
                  {showStdioEnvName && (
                    <Row label="自定义变量名" desc="仅此连接器可通过该变量读取令牌">
                      <input
                        className="input pds-env-input"
                        aria-label="子进程环境变量名"
                        value={tokenEnvVar}
                        onChange={(e) => setTokenEnvVar(e.target.value)}
                        placeholder="MCP_TOKEN"
                      />
                    </Row>
                  )}
                </>
              )}
              <Row stack label="访问令牌" desc={`加密保存在 ${backendLabel}`}>
                <div className="feishu-secret-row">
                  <input
                    className="input"
                    type="password"
                    aria-label="访问令牌"
                    autoComplete="off"
                    value={tokenInput}
                    onChange={(e) => setTokenInput(e.target.value)}
                    placeholder={
                      initial?.token_configured
                        ? `已存入${backendLabel}（留空保持不变）`
                        : `粘贴令牌（安全存入${backendLabel}）`
                    }
                  />
                  {initial?.token_configured && (
                    <button className="btn small" disabled={busy || testing} onClick={clearKeyringToken}>
                      清除令牌
                    </button>
                  )}
                </div>
              </Row>
            </>
          )}
        </Group>
      )}

      <Group title="适用项目" note="选择可使用此连接器的项目。">
        <Row label="项目范围" desc={projectScope === "all" ? "所有项目均可使用" : `已选 ${selectedCount} / ${groups.length} 个项目`}>
          <Select
            label="项目范围"
            value={projectScope}
            options={SCOPE_OPTIONS}
            onChange={(v) => setProjectScope(v as ConnectorProjectScope)}
          />
        </Row>
        {projectScope === "selected" && (
          <>
            <Row
              label={`已选 ${selectedCount} / ${groups.length} 个项目`}
              desc={projects.length === 0 ? "尚未登记项目，请先在「项目」中添加本地仓库" : "选择适用项目"}
            >
              {projects.length > 0 && (
                <>
                  <button className="link" onClick={() => setEnabledProjects(projects.map((p) => p.id))}>全选</button>
                  <button className="link" onClick={() => setEnabledProjects([])}>清空</button>
                </>
              )}
            </Row>
            {projects.length > 0 && (
              <ProjectScopeList
                groups={groups}
                ids={selectedIds}
                onChange={setEnabledProjects}
                labels={{ on: "适用", off: "不适用" }}
              />
            )}
          </>
        )}
      </Group>

      <Group title="保存与测试">
        <Row
          label={initial ? "更新配置" : "保存并添加到列表"}
          desc={
            initial?.last_checked_at
              ? `上次测试：${timeAgo(initial.last_checked_at)}${initial.discovered_tools.length ? ` · 发现 ${initial.discovered_tools.length} 个工具` : ""}`
              : "保存后可测试连接并查看可用工具"
          }
        >
          <div className="pds-btn-row">
            {initial && (
              <button className="btn small danger" disabled={busy || testing} onClick={handleDelete}>
                删除
              </button>
            )}
            <button className="btn small" disabled={busy || testing} onClick={onBack}>
              取消
            </button>
            <button className="btn small" disabled={busy || testing} onClick={() => handleSave(true)}>
              {testing ? "测试中…" : "保存并测试连接"}
            </button>
            <button className="btn small primary" disabled={busy || testing} onClick={() => handleSave(false)}>
              {busy && !testing ? "保存中…" : "保存"}
            </button>
          </div>
        </Row>

        {lastTest && (
          <Row
            label="连接结果"
            desc={lastTest.server_name ? `${lastTest.server_name} · ${lastTest.latency_ms}ms` : `${lastTest.latency_ms}ms`}
          >
            <span className={"dot " + (lastTest.ok ? "dot-ok" : "dot-w")} />
            <span className={lastTest.ok ? "ok small" : "bad small"}>{lastTest.message}</span>
          </Row>
        )}
        {!lastTest && initial?.last_error && (
          <Row label="上次错误">
            <span className="bad small">{initial.last_error}</span>
          </Row>
        )}
        {lastTest && lastTest.sample_labels.length > 0 && (
          <Row stack label="可用标签示例">
            <div className="graf-tags">
              {lastTest.sample_labels.slice(0, 16).map((l) => (
                <code key={l} className="graf-tag">{l}</code>
              ))}
            </div>
          </Row>
        )}
      </Group>
    </>
  );
}
