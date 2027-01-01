import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import {
  api,
  errText,
  timeAgo,
  type PluginConfigProperty,
  type PluginInstallOutcome,
  type PluginListResponse,
  type PluginPermissionDiff,
  type PluginPermissions,
  type PluginPreviewResponse,
  type PluginView,
} from "../api";
import { Dialog } from "../components/Dialog";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { confirmDialog } from "../components/Modals";
import { ProjectScopeList } from "../components/ProjectScopeList";
import { Select, type Option } from "../components/Select";
import { Loading } from "../components/Status";
import { ScanResult, isBlocked } from "../components/StoreScanResult";
import { groupProjects, groupSelection } from "../projects";
import { getState, toast, toastError, useStore } from "../store";

const DOT = { ok: "dot-ok", warn: "dot-w", off: "dot-off" } as const;

const CAP_LABEL: Record<string, string> = {
  "agent-driver": "Agent 驱动",
  "channel-provider": "消息渠道",
  "mcp-provider": "MCP 工具",
  "kb-source": "外部知识库源",
  "task-hook": "任务钩子",
  command: "快捷命令",
};

const FS_LABEL: Record<string, string> = {
  plugin_data: "插件专属数据目录（plugin-data/<slug>）",
  workspace_read: "只读访问当前任务工作区",
  workspace_write: "读写当前任务工作区",
};

const SOURCE_LABEL: Record<string, string> = {
  mpkg: "本地 .mpkg 包",
  url: "HTTPS 远程包",
  dev_link: "本地开发目录",
  hub_store: "团队共享中心",
};

const SCOPE_OPTIONS: Option[] = [
  { value: "all", label: "全部项目", hint: "对本机所有项目按需生效" },
  { value: "selected", label: "指定项目", hint: "仅对下方勾选的项目生效" },
];

export function pluginStatusSummary(p: PluginView): { tone: "ok" | "warn" | "off"; text: string } {
  if (p.security_flagged) {
    return { tone: "warn", text: "安全风险已强制停用" };
  }
  if (!p.api_compatible) {
    return { tone: "warn", text: `API 版本不兼容（${p.plugin_api_version}）` };
  }
  if (p.pending_permissions) {
    return { tone: "warn", text: "待确认新增权限" };
  }
  if (p.disabled_reason === "circuit_breaker") {
    return { tone: "warn", text: "连续异常已自动熔断" };
  }
  if (!p.enabled) {
    return { tone: "off", text: "已停用" };
  }
  if (p.runtime_check && !(p.runtime_check.available ?? p.runtime_check.found ?? true)) {
    return { tone: "warn", text: `缺少运行环境 ${p.runtime_check.runtime}` };
  }
  const missingSecret = p.secrets_status.find((s) => s.required && !s.configured);
  if (missingSecret) {
    return { tone: "warn", text: `待填写凭据 ${missingSecret.label || missingSecret.key}` };
  }
  if (p.project_scope === "selected") {
    const n = groupProjects(getState().projects).filter(
      (g) => groupSelection(g, p.enabled_project_ids) !== "none",
    ).length;
    if (n === 0) return { tone: "warn", text: "尚未选择适用项目" };
    return { tone: "ok", text: `已启用 · 仅 ${n} 个项目${p.running ? " · 运行中" : ""}` };
  }
  return { tone: "ok", text: `已启用 · 全部项目${p.running ? " · 运行中" : ""}` };
}

function shortPubkey(pk?: string | null): string {
  if (!pk) return "未签名（开发者模式）";
  return pk.length <= 16 ? pk : `${pk.slice(0, 10)}…${pk.slice(-6)}`;
}

/** 规范「本机 + 凭据后端」中英文混排空格（如 `本机 macOS 系统钥匙串` / `本机系统凭据库`）。 */
function formatLocalBackend(backendLabel: string): string {
  const clean = backendLabel.trim() || "系统凭据库";
  return /^[A-Za-z0-9]/.test(clean) ? `本机 ${clean}` : `本机${clean}`;
}

export function PermissionSummaryBlock({
  permissions,
  diff,
  runtimeCheck,
  backendLabel,
}: {
  permissions: PluginPermissions;
  diff?: PluginPermissionDiff | null;
  runtimeCheck?: PluginPreviewResponse["runtime_check"] | null;
  backendLabel?: string;
}) {
  const proc = permissions.process;
  return (
    <div className="plugin-perms">
      {proc && (
        <div className="banner warn" data-testid="plugin-process-banner">
          <Icon name="terminal" />
          <div className="banner-t">
            <b>将以受管本地子进程运行</b>
            <div className="small">
              运行环境：<code>{proc.runtime}</code>
              {proc.entrypoint ? <> · 入口：<code>{proc.entrypoint}</code></> : null}
              {proc.args.length > 0 ? <> · 参数：<code>{proc.args.join(" ")}</code></> : null}
            </div>
            {runtimeCheck && (
              <div className="small">
                {(runtimeCheck.available ?? runtimeCheck.found ?? true) ? (
                  <span>已检测到本机环境：{runtimeCheck.resolved_binary ?? runtimeCheck.resolved_path ?? runtimeCheck.runtime}</span>
                ) : (
                  <span>{runtimeCheck.hint ?? `未检测到 ${runtimeCheck.runtime}，请先在本机安装`}</span>
                )}
              </div>
            )}
          </div>
        </div>
      )}
      {diff?.has_escalation && (
        <div className="banner warn" data-testid="plugin-escalation-banner">
          <Icon name="alert" />
          <div className="banner-t">
            <b>此版本申请了额外权限，确认后才会启用</b>
            <ul className="small">
              {diff.process_changed && <li>新增或变更了本地子进程启动命令</li>}
              {diff.added_fs.map((f) => <li key={`fs-${f}`}>新增目录权限：{FS_LABEL[f] ?? f}</li>)}
              {diff.added_net.map((n) => <li key={`net-${n}`}>新增出站域名：{n}</li>)}
              {diff.added_secrets.map((s) => <li key={`sec-${s}`}>新增凭据槽位：{s}</li>)}
            </ul>
          </div>
        </div>
      )}
      <dl className="store-facts small">
        <dt>文件范围</dt>
        <dd>
          {permissions.fs.length
            ? permissions.fs.map((f) => FS_LABEL[f] ?? f).join("、")
            : "不访问工作区与本地磁盘"}
        </dd>
        <dt>出站网络</dt>
        <dd>{permissions.net.length ? permissions.net.join("、") : "无出站网络声明"}</dd>
        <dt>凭据槽位</dt>
        <dd>
          {permissions.secrets.length
            ? permissions.secrets
                .map(
                  (s) =>
                    `${s.label || s.key}（${s.key}${s.required ? "，必填" : ""}${
                      s.inject_header ? `，由宿主网关代注入 ${s.inject_header}` : ""
                    }）`,
                )
                .join("；")
            : `无需密钥（密钥统一由${/^[A-Za-z0-9]/.test((backendLabel ?? "系统凭据库").trim()) ? ` ${(backendLabel ?? "系统凭据库").trim()} ` : (backendLabel ?? "系统凭据库").trim()}托管）`}
        </dd>
      </dl>
    </div>
  );
}

function PreviewInstallDialog({
  title,
  preview,
  backendLabel,
  onClose,
  onConfirm,
}: {
  title: string;
  preview: PluginPreviewResponse;
  backendLabel: string;
  onClose: () => void;
  onConfirm: () => Promise<void>;
}) {
  const blocked = isBlocked(preview.scan_report) || !preview.api_compatible;
  const needsAck =
    !!preview.manifest.permissions.process ||
    !!preview.scan_report.warning_digest ||
    preview.permission_diff.has_escalation ||
    !preview.signed;
  const [ack, setAck] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    if (blocked || (needsAck && !ack) || busy) return;
    setBusy(true);
    setError(null);
    try {
      await onConfirm();
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      wide
      title={title}
      onClose={() => {
        if (!busy) onClose();
      }}
      actions={
        <>
          <button className="btn" disabled={busy} onClick={onClose}>
            取消
          </button>
          <button
            className="btn primary"
            disabled={busy || blocked || (needsAck && !ack)}
            onClick={submit}
          >
            {busy ? "安装中…" : preview.is_upgrade ? "确认升级并授权" : "确认安装并授权"}
          </button>
        </>
      }
    >
      {error && (
        <div className="banner warn" role="alert">
          <Icon name="alert" />
          <span className="banner-t">{error}</span>
        </div>
      )}
      {!preview.api_compatible && (
        <div className="banner warn" role="alert">
          <Icon name="alert" />
          <span className="banner-t">
            插件声明的 API 版本（{preview.manifest.plugin_api_version}）与当前桌面端（1.x）不兼容，无法启用。
          </span>
        </div>
      )}
      <dl className="store-facts">
        <dt>插件名称</dt>
        <dd>
          <b>{preview.manifest.name}</b>（<code>{preview.manifest.slug}</code> · v{preview.manifest.version}）
          {preview.is_upgrade && preview.existing_version && (
            <span className="muted small"> · 当前已装 v{preview.existing_version}</span>
          )}
        </dd>
        {preview.manifest.summary && (
          <>
            <dt>说明</dt>
            <dd>{preview.manifest.summary}</dd>
          </>
        )}
        <dt>扩展能力</dt>
        <dd>
          {preview.capabilities.length
            ? preview.capabilities.map((c) => CAP_LABEL[c] ?? c).join("、")
            : "基础声明"}
        </dd>
        <dt>作者与签名</dt>
        <dd>
          {preview.manifest.author || "未署名"} ·{" "}
          {preview.signed ? `Ed25519 已验签（${shortPubkey(preview.author_pubkey)}）` : "本地开发免签（仅限本机）"}
        </dd>
      </dl>
      <PermissionSummaryBlock
        permissions={preview.manifest.permissions}
        diff={preview.is_upgrade ? preview.permission_diff : null}
        runtimeCheck={preview.runtime_check}
        backendLabel={backendLabel}
      />
      <ScanResult report={preview.scan_report} />
      {!blocked && needsAck && (
        <label className="small">
          <input
            type="checkbox"
            checked={ack}
            disabled={busy}
            onChange={(e) => setAck(e.target.checked)}
          />{" "}
          我已核对以上权限范围与来源签名，确认在本机授权运行此插件
        </label>
      )}
    </Dialog>
  );
}

function UrlInstallDialog({
  onClose,
  onInstalled,
}: {
  onClose: () => void;
  onInstalled: (outcome: PluginInstallOutcome) => void;
}) {
  const [url, setUrl] = useState("");
  const [ack, setAck] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    if (!url.trim() || !ack || busy) return;
    setBusy(true);
    setError(null);
    try {
      // 首次从 URL 拉取：默认先不自动放行新增权限，或勾确认后直接授权经过 Ed25519 验签的包
      const outcome = await api.pluginsInstallUrl(url.trim(), true);
      onInstalled(outcome);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      title="从 HTTPS 链接安装插件包"
      onClose={() => {
        if (!busy) onClose();
      }}
      actions={
        <>
          <button className="btn" disabled={busy} onClick={onClose}>
            取消
          </button>
          <button className="btn primary" disabled={!url.trim() || !ack || busy} onClick={submit}>
            {busy ? "下载验签中…" : "下载并验签安装"}
          </button>
        </>
      }
    >
      <p className="muted small">
        支持 GitHub Release 或企业制品库的 <code>.mpkg</code> HTTPS 直链。下载后会在本机强制校验 Ed25519 作者签名、TOFU 公钥一致性与静态安全扫描，未通过不会落盘。
      </p>
      {error && (
        <div className="banner warn" role="alert">
          <Icon name="alert" />
          <span className="banner-t">{error}</span>
        </div>
      )}
      <label className="field">
        <span>插件包 HTTPS 地址</span>
        <input
          className="input block"
          type="url"
          placeholder="https://github.com/org/plugin/releases/download/v0.1.0/my-plugin.mpkg"
          value={url}
          disabled={busy}
          onChange={(e) => setUrl(e.target.value)}
        />
      </label>
      <label className="small">
        <input type="checkbox" checked={ack} disabled={busy} onChange={(e) => setAck(e.target.checked)} />{" "}
        我信任此链接发布者的签名公钥，并授权按包内清单运行
      </label>
    </Dialog>
  );
}

/** 根据 `[config_schema.properties]` 自动生成原生配置控件，零第三方 WebView。 */
export function SchemaConfigFields({
  properties,
  values,
  disabled,
  onChange,
}: {
  properties: Record<string, PluginConfigProperty>;
  values: Record<string, unknown>;
  disabled?: boolean;
  onChange: (key: string, next: unknown) => void;
}) {
  const entries = Object.entries(properties);
  if (!entries.length) return null;

  return (
    <Group title="插件参数配置">
      {entries.map(([key, prop]) => {
        const pType = prop.type || prop.prop_type || "string";
        const enumOpts = prop.enum ?? prop.enum_values ?? [];
        const cur = values[key] !== undefined ? values[key] : prop.default;
        const label = prop.required ? `${prop.title || key} *` : prop.title || key;
        const desc = prop.description ?? undefined;

        if (pType === "boolean") {
          return (
            <Row key={key} label={label} desc={desc}>
              <input
                type="checkbox"
                aria-label={prop.title || key}
                checked={Boolean(cur)}
                disabled={disabled}
                onChange={(e) => onChange(key, e.target.checked)}
              />
            </Row>
          );
        }

        if (enumOpts.length > 0) {
          const strVal = cur != null ? String(cur) : enumOpts[0] ?? "";
          return (
            <Row key={key} label={label} desc={desc}>
              <Select
                label={prop.title || key}
                value={strVal}
                options={enumOpts.map((v) => ({ value: v, label: v }))}
                onChange={(v) => {
                  if (!disabled) onChange(key, v);
                }}
              />
            </Row>
          );
        }

        if (pType === "number" || pType === "integer") {
          return (
            <Row key={key} label={label} desc={desc}>
              <input
                className="input"
                type="number"
                aria-label={prop.title || key}
                step={pType === "integer" ? 1 : "any"}
                value={cur != null ? String(cur) : ""}
                disabled={disabled}
                onChange={(e) => {
                  const raw = e.target.value;
                  if (raw === "") {
                    onChange(key, undefined);
                  } else {
                    const num = pType === "integer" ? parseInt(raw, 10) : parseFloat(raw);
                    if (!Number.isNaN(num)) onChange(key, num);
                  }
                }}
              />
            </Row>
          );
        }

        return (
          <Row key={key} label={label} desc={desc}>
            <input
              className="input"
              type="text"
              aria-label={prop.title || key}
              value={cur != null ? String(cur) : ""}
              disabled={disabled}
              onChange={(e) => onChange(key, e.target.value)}
            />
          </Row>
        );
      })}
    </Group>
  );
}

function PluginEditor({
  plugin,
  backendLabel,
  onBack,
  onUpdated,
  onRemoved,
}: {
  plugin: PluginView;
  backendLabel: string;
  onBack: () => void;
  onUpdated: (next: PluginView) => void;
  onRemoved: () => void;
}) {
  const projects = useStore((s) => s.projects);
  const [scope, setScope] = useState<"all" | "selected">(
    plugin.project_scope === "selected" ? "selected" : "all",
  );
  const [projectIds, setProjectIds] = useState<string[]>(plugin.enabled_project_ids);
  const [config, setConfig] = useState<Record<string, unknown>>(() => {
    const base: Record<string, unknown> = {};
    for (const [k, prop] of Object.entries(plugin.manifest.config_schema.properties ?? {})) {
      if (prop.default !== undefined && prop.default !== null) base[k] = prop.default;
    }
    if (plugin.config && typeof plugin.config === "object" && !Array.isArray(plugin.config)) {
      Object.assign(base, plugin.config as Record<string, unknown>);
    }
    return base;
  });
  const [secretInputs, setSecretInputs] = useState<Record<string, string>>({});
  const [clearSecrets, setClearSecrets] = useState<string[]>([]);
  const [showTechDetails, setShowTechDetails] = useState(false);
  const [showDiagDetails, setShowDiagDetails] = useState(false);
  const [busy, setBusy] = useState(false);
  const [syncingKb, setSyncingKb] = useState(false);

  const st = pluginStatusSummary(plugin);
  const schemaProps = plugin.manifest.config_schema?.properties ?? {};
  const hasKbSource = plugin.capabilities.includes("kb-source");

  const save = async () => {
    setBusy(true);
    try {
      const secrets: Record<string, string> = {};
      for (const [k, v] of Object.entries(secretInputs)) {
        if (v.trim()) secrets[k] = v.trim();
      }
      const next = await api.pluginsSaveSettings({
        slug: plugin.slug,
        project_scope: scope,
        enabled_project_ids: projectIds,
        config,
        secrets,
        clear_secrets: clearSecrets,
      });
      setSecretInputs({});
      setClearSecrets([]);
      onUpdated(next);
      toast("插件配置已保存", plugin.name, "success");
    } catch (e) {
      toastError(e, "保存插件配置失败");
    } finally {
      setBusy(false);
    }
  };

  const confirmPending = async () => {
    setBusy(true);
    try {
      const next = await api.pluginsConfirmPermissions(plugin.slug);
      onUpdated(next);
      toast("已确认新增权限并启用", next.name, "success");
    } catch (e) {
      toastError(e, "确认权限失败");
    } finally {
      setBusy(false);
    }
  };

  const syncKb = async () => {
    setSyncingKb(true);
    try {
      const targetPid = scope === "selected" ? projectIds[0] ?? null : null;
      const count = await api.pluginsSyncKb(plugin.slug, targetPid);
      toast(`已同步 ${count} 篇外部知识文档`, `@plugin/${plugin.slug}/`, "success");
    } catch (e) {
      toastError(e, "同步外部知识库失败");
    } finally {
      setSyncingKb(false);
    }
  };

  const remove = async () => {
    const ok = await confirmDialog(
      `卸载插件「${plugin.name}」？`,
      <div>
        <p>卸载后会立即终止关联子进程、清理回环路由并删除系统凭据库中的专属密钥。</p>
        <p className="muted small">插件本机缓存目录（plugin-data/{plugin.slug}）也会一并清理。</p>
      </div>,
      { okText: "卸载", danger: true },
    );
    if (!ok) return;
    setBusy(true);
    try {
      await api.pluginsRemove(plugin.slug, true);
      toast(`已卸载 ${plugin.name}`, undefined, "info");
      onRemoved();
    } catch (e) {
      toastError(e, `卸载 ${plugin.name} 失败`);
    } finally {
      setBusy(false);
    }
  };

  return (
    <div className="plugin-editor">
      <div className="conn-back">
        <button className="btn small" onClick={onBack}>
          <Icon name="chevron" size={13} className="conn-back-i" />返回插件列表
        </button>
        <span className="muted small">
          <i className={`dot ${DOT[st.tone]}`} /> {st.text}
        </span>
        <div className="spacer" />
        {plugin.source_kind === "dev_link" && (
          <button
            className="btn small"
            disabled={busy}
            onClick={async () => {
              setBusy(true);
              try {
                const next = await api.pluginsReloadDev(plugin.slug);
                onUpdated(next);
                toast("已热重载开发目录插件", next.name, "success");
              } catch (e) {
                toastError(e, "热重载失败");
              } finally {
                setBusy(false);
              }
            }}
          >
            <Icon name="refresh" size={13} />热重载
          </button>
        )}
        {hasKbSource && plugin.enabled && !plugin.security_flagged && (
          <button className="btn small" disabled={syncingKb || busy} onClick={syncKb}>
            <Icon name="book" size={13} />
            {syncingKb ? "同步中…" : "同步外部知识库"}
          </button>
        )}
        <button className="btn small danger" disabled={busy} onClick={remove}>
          卸载
        </button>
      </div>

      {plugin.security_flagged && (
        <div className="banner warn" role="alert" data-testid="plugin-security-stopped">
          <Icon name="alert" />
          <span className="banner-t">
            团队共享中心已标记此插件存在安全风险并自动终止进程（{plugin.last_error || "安全下架"}）。请卸载此插件。
          </span>
        </div>
      )}

      {plugin.pending_permissions && plugin.pending_permission_diff && (
        <div className="banner warn" data-testid="plugin-pending-perms">
          <Icon name="shield" />
          <div className="banner-t">
            <b>新版本 v{plugin.version} 请求了额外权限，已暂停运行</b>
            <PermissionSummaryBlock
              permissions={plugin.pending_permissions}
              diff={plugin.pending_permission_diff}
              runtimeCheck={plugin.runtime_check}
              backendLabel={backendLabel}
            />
          </div>
          <button className="btn small primary" disabled={busy} onClick={confirmPending}>
            授权并恢复启用
          </button>
        </div>
      )}

      {plugin.disabled_reason === "circuit_breaker" && (
        <div className="banner warn" data-testid="plugin-circuit-breaker">
          <Icon name="alert" />
          <span className="banner-t">
            此插件连续 3 次超时或异常退出，已自动熔断停用（不影响主工作台派活）。排查无误后可在下方重新启用。
          </span>
        </div>
      )}

      <Group title="基本信息">
        <Row label="名称与版本" desc={SOURCE_LABEL[plugin.source_kind] ?? plugin.source_kind}>
          <span className="small">
            <code>{plugin.slug}</code> · v{plugin.version}
          </span>
        </Row>
        <Row
          label="启用此插件"
          desc={
            plugin.security_flagged
              ? "已被共享中心标记安全风险，禁止重新启用"
              : "按需懒启动受管子进程，空闲或停用时自动回收"
          }
        >
          <input
            type="checkbox"
            className="switch"
            aria-label={`启用插件 ${plugin.name}`}
            checked={plugin.enabled}
            disabled={busy || plugin.security_flagged || !!plugin.pending_permissions || !plugin.api_compatible}
            onChange={async (e) => {
              setBusy(true);
              try {
                const next = await api.pluginsSetEnabled(plugin.slug, e.target.checked);
                onUpdated(next);
              } catch (err) {
                toastError(err, "切换插件状态失败");
              } finally {
                setBusy(false);
              }
            }}
          />
        </Row>
        <Row label="签名与权限明细" desc={`${plugin.author || "未署名"} · API ${plugin.plugin_api_version}`}>
          <button
            type="button"
            className="btn small"
            data-testid="plugin-tech-details-toggle"
            aria-expanded={showTechDetails}
            onClick={() => setShowTechDetails((v) => !v)}
          >
            {showTechDetails ? "收起明细" : "查看签名与权限"}
          </button>
        </Row>
      </Group>

      {showTechDetails && (
        <>
          <Group title="作者与签名校验">
            <Row label="作者与公钥">
              <span className="small">
                {plugin.author || "未署名"} · {shortPubkey(plugin.author_pubkey)}
              </span>
            </Row>
            <Row label="包摘要">
              <code className="small">{plugin.digest}</code>
            </Row>
          </Group>
          <PermissionSummaryBlock
            permissions={plugin.granted_permissions}
            runtimeCheck={plugin.runtime_check}
            backendLabel={backendLabel}
          />
        </>
      )}

      <SchemaConfigFields
        properties={schemaProps}
        values={config}
        disabled={busy}
        onChange={(k, v) => setConfig((prev) => ({ ...prev, [k]: v }))}
      />

      {plugin.secrets_status.length > 0 && (
        <Group title={`凭据槽位（仅存${formatLocalBackend(backendLabel)}，不写入数据库与同步日志）`}>
          {plugin.secrets_status.map((sec) => {
            const markedClear = clearSecrets.includes(sec.key);
            const configured = sec.configured && !markedClear;
            return (
              <Row
                key={sec.key}
                label={`${sec.label || sec.key}${sec.required ? " *" : ""}`}
                desc={
                  sec.inject_header
                    ? `${sec.key} · 由宿主回环网关代注入请求头 ${sec.inject_header}（零明文进子进程）`
                    : `${sec.key} · ${configured ? "已存入系统凭据库" : "尚未配置"}`
                }
              >
                <div className="team-bar">
                  <input
                    className="input"
                    type="password"
                    autoComplete="new-password"
                    aria-label={sec.label || sec.key}
                    placeholder={configured ? "已配置（留空保持不变）" : "输入密钥"}
                    value={secretInputs[sec.key] ?? ""}
                    disabled={busy}
                    onChange={(e) => {
                      const val = e.target.value;
                      setSecretInputs((prev) => ({ ...prev, [sec.key]: val }));
                      if (val.trim()) {
                        setClearSecrets((prev) => prev.filter((x) => x !== sec.key));
                      }
                    }}
                  />
                  {configured && (
                    <button
                      type="button"
                      className="link small danger"
                      disabled={busy}
                      onClick={() => setClearSecrets((prev) => [...prev, sec.key])}
                    >
                      清除
                    </button>
                  )}
                </div>
              </Row>
            );
          })}
        </Group>
      )}

      <Group title="适用项目范围">
        <Row label="生效范围" desc="限制插件仅在选定项目挂载 MCP、知识库源、钩子或命令">
          <Select
            label="生效范围"
            value={scope}
            options={SCOPE_OPTIONS}
            onChange={(v) => setScope(v === "selected" ? "selected" : "all")}
          />
        </Row>
        {scope === "selected" && (
          <ProjectScopeList
            groups={groupProjects(projects)}
            ids={projectIds}
            onChange={setProjectIds}
            labels={{ on: "在此项目启用", off: "未启用" }}
          />
        )}
      </Group>

      {(plugin.last_error || plugin.stderr_tail) && (
        <Group title="最近运行诊断（已自动脱敏）">
          {plugin.last_error && (
            <Row label="最近错误">
              <code className="small">{plugin.last_error}</code>
            </Row>
          )}
          {plugin.stderr_tail && (
            <>
              <Row label="子进程标准错误输出尾部">
                <button
                  type="button"
                  className="btn small"
                  aria-expanded={showDiagDetails}
                  onClick={() => setShowDiagDetails((v) => !v)}
                >
                  {showDiagDetails ? "收起日志" : "查看日志"}
                </button>
              </Row>
              {showDiagDetails && (
                <div className="field">
                  <pre className="small">{plugin.stderr_tail}</pre>
                </div>
              )}
            </>
          )}
        </Group>
      )}

      <div className="team-bar">
        <button className="btn primary" disabled={busy} onClick={save}>
          {busy ? "保存中…" : "保存设置"}
        </button>
      </div>
    </div>
  );
}

/** 设置页「插件」：轻量标准插件基座管理、权限审查、Schema 自动配置与开发者模式挂载。 */
export function PluginsSection() {
  const [data, setData] = useState<PluginListResponse | null>(null);
  const [loading, setLoading] = useState(true);
  const [editingSlug, setEditingSlug] = useState<string | null>(null);
  const [busySlug, setBusySlug] = useState<string | null>(null);
  const [urlOpen, setUrlOpen] = useState(false);
  const [showMoreInstall, setShowMoreInstall] = useState(false);
  const [pendingPreview, setPendingPreview] = useState<{
    title: string;
    preview: PluginPreviewResponse;
    apply: () => Promise<PluginInstallOutcome>;
  } | null>(null);

  const load = async (silent = false) => {
    if (!silent) setLoading(true);
    try {
      setData(await api.pluginsList());
    } catch (e) {
      if (!silent) toastError(e, "读取插件列表失败");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  const pickMpkg = async () => {
    try {
      const picked = await open({
        multiple: false,
        title: "选择 .mpkg 标准插件包",
        filters: [{ name: "Miaomo Plugin Package", extensions: ["mpkg"] }],
      });
      if (!picked || Array.isArray(picked)) return;
      const preview = await api.pluginsPreviewMpkg(picked);
      setPendingPreview({
        title: `安装插件预览 · ${preview.manifest.name}`,
        preview,
        apply: () => api.pluginsInstallMpkg(picked, true),
      });
    } catch (e) {
      toastError(e, "读取插件包失败");
    }
  };

  const pickDevDir = async () => {
    try {
      const dir = await open({
        directory: true,
        multiple: false,
        title: "选择包含 plugin.toml 的本地开发目录",
      });
      if (!dir || Array.isArray(dir)) return;
      const preview = await api.pluginsPreviewDevDir(dir);
      setPendingPreview({
        title: `挂载开发目录 · ${preview.manifest.name}`,
        preview,
        apply: () => api.pluginsLinkDevDir(dir, true),
      });
    } catch (e) {
      toastError(e, "读取插件开发目录失败");
    }
  };

  const toggleDevMode = async (next: boolean) => {
    try {
      const enabled = await api.pluginsSetDevMode(next);
      setData((prev) => (prev ? { ...prev, developer_mode: enabled } : prev));
      toast(
        enabled ? "已开启插件开发者模式" : "已关闭插件开发者模式",
        enabled ? "现在可直接挂载本机免签插件目录并热重载" : undefined,
        "info",
      );
    } catch (e) {
      toastError(e, "切换开发者模式失败");
    }
  };

  if (loading && !data) return <Loading />;

  const backendLabel = data?.credential_backend_label ?? "系统凭据库";
  const plugins = data?.plugins ?? [];
  const devMode = data?.developer_mode ?? false;

  if (editingSlug) {
    const target = plugins.find((p) => p.slug === editingSlug);
    if (target) {
      return (
        <PluginEditor
          plugin={target}
          backendLabel={backendLabel}
          onBack={() => setEditingSlug(null)}
          onUpdated={(next) =>
            setData((prev) =>
              prev
                ? { ...prev, plugins: prev.plugins.map((x) => (x.slug === next.slug ? next : x)) }
                : prev,
            )
          }
          onRemoved={() => {
            setEditingSlug(null);
            void load(true);
          }}
        />
      );
    }
  }

  return (
    <div className="plugins-pane">
      <p className="muted small">
        扩展 Agent 驱动、消息渠道、MCP 工具、外部知识库源与任务钩子。所有第三方插件均在进程外隔离运行，清单只声明权限与凭据槽位，密钥仅保存在{formatLocalBackend(backendLabel)}。
      </p>

      <div className="team-bar">
        <button className="btn small primary" onClick={pickMpkg}>
          <Icon name="plus" size={14} />导入 .mpkg 插件包
        </button>
        {devMode && (
          <button className="btn small" onClick={pickDevDir}>
            <Icon name="folder" size={14} />挂载本地开发目录
          </button>
        )}
        <div className="spacer" />
        <button
          type="button"
          className="btn small ghost"
          data-testid="plugins-more-toggle"
          aria-expanded={showMoreInstall || devMode}
          onClick={() => setShowMoreInstall((v) => !v)}
        >
          <Icon name="sliders" size={13} />
          <span>{showMoreInstall ? "收起高级选项" : "HTTPS 安装与开发者模式"}</span>
        </button>
      </div>

      {(showMoreInstall || devMode) && (
        <div className="team-bar" data-testid="plugins-more-panel">
          <button className="btn small" onClick={() => setUrlOpen(true)}>
            <Icon name="link" size={14} />从 HTTPS 链接安装
          </button>
          <div className="spacer" />
          <label className="plugins-dev-toggle small" title="允许免签挂载本机开发目录并一键热重载（免签目录禁止上架共享中心）">
            <span>开发者模式</span>
            <input
              className="switch"
              type="checkbox"
              checked={devMode}
              onChange={(e) => void toggleDevMode(e.target.checked)}
            />
          </label>
        </div>
      )}

      {!plugins.length ? (
        <div className="empty">
          <Icon name="cpu" size={26} className="empty-i" />
          <span>尚未安装标准插件</span>
          <span className="muted small">
            可导入已签名的 <code>.mpkg</code> 插件包、从团队共享中心挑选安装，或开启开发者模式挂载本地目录调试。
          </span>
        </div>
      ) : (
        <div className="list">
          {plugins.map((p) => {
            const st = pluginStatusSummary(p);
            return (
              <div className="contact" key={p.slug} data-testid={`plugin-card-${p.slug}`}>
                <div
                  className="contact-t"
                  style={{ cursor: "pointer" }}
                  onClick={() => setEditingSlug(p.slug)}
                >
                  <div className="contact-name">
                    <i className={`dot ${DOT[st.tone]}`} />
                    <b>{p.name}</b>
                    <span className="pill">v{p.version}</span>
                    {p.capabilities.map((c) => (
                      <span className="pill" key={c}>
                        {CAP_LABEL[c] ?? c}
                      </span>
                    ))}
                    {p.source_kind === "dev_link" && <span className="pill team-st-warn">开发目录</span>}
                    {p.security_flagged && <span className="pill team-pill-danger">安全停用</span>}
                    {p.pending_permissions && <span className="pill team-st-warn">待确认权限</span>}
                  </div>
                  {p.summary && <span className="store-sum">{p.summary}</span>}
                  <span className="muted small">
                    {st.text} · {SOURCE_LABEL[p.source_kind] ?? p.source_kind} · 更新于 {timeAgo(p.updated_at)}
                  </span>
                </div>
                {p.pending_permissions ? (
                  <button className="btn small primary" onClick={() => setEditingSlug(p.slug)}>
                    确认权限
                  </button>
                ) : (
                  <>
                    {p.source_kind === "dev_link" && (
                      <button
                        className="btn small"
                        disabled={busySlug === p.slug}
                        onClick={async () => {
                          setBusySlug(p.slug);
                          try {
                            const next = await api.pluginsReloadDev(p.slug);
                            setData((prev) =>
                              prev
                                ? { ...prev, plugins: prev.plugins.map((x) => (x.slug === next.slug ? next : x)) }
                                : prev,
                            );
                            toast("已热重载", next.name, "success");
                          } catch (e) {
                            toastError(e, "热重载失败");
                          } finally {
                            setBusySlug(null);
                          }
                        }}
                      >
                        热重载
                      </button>
                    )}
                    <button className="btn small" onClick={() => setEditingSlug(p.slug)}>
                      配置
                    </button>
                    <input
                      type="checkbox"
                      aria-label={`启用 ${p.name}`}
                      checked={p.enabled}
                      disabled={busySlug === p.slug || p.security_flagged || !p.api_compatible}
                      onChange={async (e) => {
                        setBusySlug(p.slug);
                        try {
                          const next = await api.pluginsSetEnabled(p.slug, e.target.checked);
                          setData((prev) =>
                            prev
                              ? { ...prev, plugins: prev.plugins.map((x) => (x.slug === next.slug ? next : x)) }
                              : prev,
                          );
                        } catch (err) {
                          toastError(err, "切换插件状态失败");
                        } finally {
                          setBusySlug(null);
                        }
                      }}
                    />
                  </>
                )}
              </div>
            );
          })}
        </div>
      )}

      {pendingPreview && (
        <PreviewInstallDialog
          title={pendingPreview.title}
          preview={pendingPreview.preview}
          backendLabel={backendLabel}
          onClose={() => setPendingPreview(null)}
          onConfirm={async () => {
            const outcome = await pendingPreview.apply();
            setPendingPreview(null);
            await load(true);
            toast(
              outcome.is_upgrade ? "插件已升级" : "插件已安装",
              outcome.record.name,
              "success",
            );
          }}
        />
      )}

      {urlOpen && (
        <UrlInstallDialog
          onClose={() => setUrlOpen(false)}
          onInstalled={(outcome) => {
            setUrlOpen(false);
            void load(true);
            toast(
              outcome.suspended_for_permissions
                ? "插件已下载，请先核对新增权限"
                : "插件已安装",
              outcome.record.name,
              outcome.suspended_for_permissions ? "info" : "success",
            );
            if (outcome.suspended_for_permissions) {
              setEditingSlug(outcome.record.slug);
            }
          }}
        />
      )}
    </div>
  );
}
