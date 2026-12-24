import { useEffect, useState } from "react";
import { api, timeAgo, type GrafanaConfigView, type GrafanaTestResult } from "../api";
import { getState, toast, toastError, useStore } from "../store";
import { Group, Row } from "../components/Form";
import { Icon } from "../components/Icon";
import { Select, type Option } from "../components/Select";
import type { ConnectorDef, ConnectorStatus } from "./ConnectorsSection";

function statusOf(c: GrafanaConfigView): ConnectorStatus {
  const configured = !!c.url.trim() && c.token_configured && !!c.datasource_uid.trim();
  const base = { enabled: c.enabled, configured };
  if (c.credential_error) return { ...base, tone: "warn", text: "系统凭据库读取异常" };
  if (!c.url.trim() && !c.token_configured) return { ...base, tone: "off", text: "未配置" };
  if (!c.url.trim() || !c.token_configured) return { ...base, tone: "off", text: "待补全地址或只读令牌" };
  if (!c.datasource_uid.trim()) return { ...base, tone: "off", text: "待选择 Loki 数据源" };
  if (!c.enabled) return { ...base, tone: "off", text: "已关闭" };
  if (c.last_error) return { ...base, tone: "warn", text: "上次连接测试失败" };
  const dsLabel = c.datasource_name.trim() || c.datasource_uid.trim();
  if (c.enabled_project_ids.length > 0) {
    const known = new Set(getState().projects.map((p) => p.id));
    const n = c.enabled_project_ids.filter((id) => known.has(id)).length;
    return n > 0
      ? { ...base, tone: "ok", text: `数据源 ${dsLabel} · 仅 ${n} 个项目` }
      : { ...base, tone: "warn", text: "已勾选项目均不存在" };
  }
  return { ...base, tone: "ok", text: `数据源 ${dsLabel} · L2 按需检索` };
}

export const grafanaConnector: ConnectorDef = {
  id: "grafana",
  name: "Grafana / Loki 日志",
  icon: "search",
  desc: "派活时按 L2 按需只读查 Loki 日志（限条数与时间窗），不预塞上下文；地址与令牌走系统凭据库。",
  status: async () => statusOf(await api.grafanaConfig()),
  setEnabled: async (enabled) => statusOf(await api.grafanaSaveConfig({ enabled })),
  Config: GrafanaSection,
};

/** Grafana / Loki 连接器配置页：默认关闭；地址与只读令牌存于系统凭据库，绝不落明文。 */
export function GrafanaSection() {
  const projects = useStore((s) => s.projects);
  const [cfg, setCfg] = useState<GrafanaConfigView | null>(null);
  const [url, setUrl] = useState("");
  const [tokenInput, setTokenInput] = useState("");
  const [datasourceUid, setDatasourceUid] = useState("");
  const [showManualUid, setShowManualUid] = useState(false);
  const [defaultWindow, setDefaultWindow] = useState(30);
  const [maxWindow, setMaxWindow] = useState(360);
  const [maxLines, setMaxLines] = useState(100);
  const [enabledProjects, setEnabledProjects] = useState<string[]>([]);
  const [showProjectScope, setShowProjectScope] = useState(false);
  const [busy, setBusy] = useState(false);
  const [testing, setTesting] = useState(false);
  const [lastTest, setLastTest] = useState<GrafanaTestResult | null>(null);

  const applyView = (c: GrafanaConfigView) => {
    setCfg(c);
    setUrl(c.url);
    setDatasourceUid(c.datasource_uid);
    setDefaultWindow(c.default_window_minutes);
    setMaxWindow(c.max_window_minutes);
    setMaxLines(c.max_lines);
    setEnabledProjects(c.enabled_project_ids);
    if (c.enabled_project_ids.length > 0) setShowProjectScope(true);
    if (c.datasource_uid && !c.discovered_datasources.some((d) => d.uid === c.datasource_uid)) {
      setShowManualUid(true);
    }
  };

  const load = async (silent = false) => {
    try {
      applyView(await api.grafanaConfig());
    } catch (e) {
      if (!silent) toastError(e, "读取 Grafana 配置失败");
    }
  };

  useEffect(() => { load(); }, []);

  const validProjectIds = () => enabledProjects.filter((id) => projects.some((p) => p.id === id));

  const resolveDatasourceName = (uid: string) =>
    cfg?.discovered_datasources.find((d) => d.uid === uid)?.name ?? uid;

  const draftPayload = () => {
    const trimmedUid = datasourceUid.trim();
    const req: Parameters<typeof api.grafanaSaveConfig>[0] = {
      url,
      datasource_uid: trimmedUid,
      datasource_name: trimmedUid ? resolveDatasourceName(trimmedUid) : "",
      enabled_project_ids: validProjectIds(),
      default_window_minutes: Math.max(5, Math.min(1440, Number(defaultWindow) || 30)),
      max_window_minutes: Math.max(5, Math.min(1440, Number(maxWindow) || 360)),
      max_lines: Math.max(10, Math.min(200, Number(maxLines) || 100)),
    };
    if (tokenInput.trim()) req.token = tokenInput.trim();
    return req;
  };

  const toggleEnabled = async (next: boolean) => {
    const hasToken = !!tokenInput.trim() || !!cfg?.token_configured;
    if (next && (!url.trim() || !hasToken || !datasourceUid.trim())) {
      toast("请先补全连接信息", "填写地址、只读令牌并选择 Loki 数据源后即可开启", "warn");
      return;
    }
    setBusy(true);
    try {
      if (next) {
        const saved = await api.grafanaSaveConfig({ ...draftPayload(), enabled: true });
        setTokenInput("");
        applyView(saved);
        toast("已开启 Grafana / Loki", "派活时将按 L2 按需只读检索（不预塞日志）", "success");
      } else {
        setCfg(await api.grafanaSaveConfig({ enabled: false }));
        toast("已关闭 Grafana / Loki", "后续派活不再挂载日志查询工具", "info");
      }
    } catch (e) {
      toastError(e, next ? "开启 Grafana 失败" : "关闭 Grafana 失败");
    } finally {
      setBusy(false);
    }
  };

  const saveConfig = async () => {
    setBusy(true);
    try {
      const saved = await api.grafanaSaveConfig(draftPayload());
      setTokenInput("");
      applyView(saved);
      toast(
        "Grafana 配置已保存",
        saved.enabled
          ? `凭据已存入${saved.credential_backend_label}，当前数据源：${saved.datasource_name || saved.datasource_uid}`
          : `凭据已存入${saved.credential_backend_label}，开关仍为关闭`,
        "success",
      );
    } catch (e) {
      toastError(e, "保存 Grafana 配置失败");
    } finally {
      setBusy(false);
    }
  };

  const clearToken = async () => {
    setBusy(true);
    try {
      const saved = await api.grafanaSaveConfig({ clear_token: true });
      setTokenInput("");
      setLastTest(null);
      applyView(saved);
      toast("已清除只读令牌", "同时已关闭 Grafana 连接器开关", "info");
    } catch (e) {
      toastError(e, "清除令牌失败");
    } finally {
      setBusy(false);
    }
  };

  const testAndFetchDatasources = async () => {
    const hasToken = !!tokenInput.trim() || !!cfg?.token_configured;
    if (!url.trim() || !hasToken) {
      toast("请先填写地址与只读令牌", "凭据会安全存入系统凭据库后再测试连接", "warn");
      return;
    }
    setTesting(true);
    try {
      const saved = await api.grafanaSaveConfig(draftPayload());
      setTokenInput("");
      applyView(saved);
      const res = await api.grafanaTestConnection();
      setLastTest(res);
      await load(true);
      toast(
        res.ok ? "Grafana 连接正常" : "Grafana 连接异常",
        res.message,
        res.ok ? "success" : "error",
      );
    } catch (e) {
      toastError(e, "测试连接失败");
    } finally {
      setTesting(false);
    }
  };

  const toggleProject = (id: string) => {
    setEnabledProjects((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));
  };

  if (!cfg) return null;

  const hasToken = !!tokenInput.trim() || cfg.token_configured;
  const dsOptions: Option[] = cfg.discovered_datasources.map((d) => ({
    value: d.uid,
    label: d.is_default ? `${d.name}（默认）` : d.name,
    hint: d.uid,
  }));
  const selectedIds = validProjectIds();

  return (
    <>
      <Group note="默认关闭。开启后派活不预塞日志到上下文，仅挂载本机只读 L2 工具供 Agent 按需查询。">
        <label className="fr">
          <div className="fr-t">
            启用 Grafana / Loki
            <small>
              {cfg.enabled
                ? `已开启：数据源 ${cfg.datasource_name || cfg.datasource_uid}（单次 ≤ ${cfg.max_lines} 条 / ${cfg.max_window_minutes} 分钟）`
                : "已关闭：派活不注入任何日志工具"}
            </small>
          </div>
          <input
            type="checkbox"
            className="switch"
            disabled={busy}
            checked={cfg.enabled}
            onChange={(e) => toggleEnabled(e.target.checked)}
          />
        </label>
      </Group>

      <Group
        title="连接与系统凭据库"
        note={`地址与只读令牌统一存于 ${cfg.credential_backend_label}，绝不写入 devpulse.db 或任何明文文件，也绝不传给 Agent 子进程。`}
      >
        <Row stack label="Grafana 地址" desc="支持 http:// 或 https://（自动剥离内嵌账号密码与查询参数）">
          <input
            className="input"
            aria-label="Grafana 地址"
            value={url}
            onChange={(e) => setUrl(e.target.value)}
            placeholder="https://grafana.internal"
          />
        </Row>

        <Row
          stack
          label="只读令牌"
          desc="推荐使用仅具 Viewer / 日志只读权限的 Service Account Token（glsa_…）"
        >
          <div className="feishu-secret-row">
            <input
              className="input"
              type="password"
              aria-label="Grafana 只读令牌"
              autoComplete="off"
              value={tokenInput}
              onChange={(e) => setTokenInput(e.target.value)}
              placeholder={
                cfg.token_configured
                  ? `已存入${cfg.credential_backend_label}（留空保持不变）`
                  : "粘贴 Grafana 只读 Service Account Token"
              }
            />
            {cfg.token_configured && (
              <button className="btn small" disabled={busy || testing} onClick={clearToken}>
                清除令牌
              </button>
            )}
          </div>
        </Row>

        <Row label="凭据存储" desc="不落明文、不进同步、不降级明文文件">
          <span className={"dot " + (cfg.credential_error ? "dot-w" : cfg.token_configured ? "dot-ok" : "dot-off")} />
          <span>
            {cfg.credential_error
              ? "读取异常"
              : cfg.token_configured
                ? `已安全存入 ${cfg.credential_backend_label}`
                : `待写入 ${cfg.credential_backend_label}`}
          </span>
        </Row>
        {cfg.credential_error && (
          <Row label="凭据库提示">
            <span className="bad small">{cfg.credential_error}</span>
          </Row>
        )}
      </Group>

      <Group
        title="Loki 数据源"
        note="先点击「测试连接并拉取数据源」自动发现 Grafana 中全部 type=loki 数据源（兼容只读 Viewer 权限回退）。"
      >
        <Row
          label="发现数据源"
          desc={
            cfg.last_checked_at
              ? `上次测试：${timeAgo(cfg.last_checked_at)} · 已发现 ${cfg.discovered_datasources.length} 个 Loki 数据源`
              : "拉取前会先将当前地址与令牌写入系统凭据库"
          }
        >
          <button
            className="btn small"
            disabled={testing || busy || !url.trim() || !hasToken}
            onClick={testAndFetchDatasources}
          >
            <Icon name="refresh" size={13} />
            {testing ? "拉取中…" : "测试连接并拉取数据源"}
          </button>
        </Row>

        <Row
          label="选择 Loki 数据源"
          desc={
            dsOptions.length > 0
              ? "Agent 查询日志时固定仅访问所选数据源"
              : "请先测试连接拉取列表，或展开下方手动填写数据源 UID"
          }
        >
          {dsOptions.length > 0 && (
            <Select
              label="Loki 数据源"
              value={datasourceUid}
              options={dsOptions}
              placeholder="请选择 Loki 数据源"
              onChange={(uid) => setDatasourceUid(uid)}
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
          <Row stack label="手动数据源 UID" desc="当令牌无权列举数据源时，可直接填 Grafana 数据源 UID">
            <input
              className="input pds-env-input"
              aria-label="Loki 数据源 UID"
              value={datasourceUid}
              onChange={(e) => setDatasourceUid(e.target.value)}
              placeholder="例如 loki-prod"
            />
          </Row>
        )}

        {lastTest && (
          <Row label="连接结果" desc={`${lastTest.latency_ms}ms`}>
            <span className={"dot " + (lastTest.ok ? "dot-ok" : "dot-w")} />
            <span className={lastTest.ok ? "ok small" : "bad small"}>{lastTest.message}</span>
          </Row>
        )}
        {!lastTest && cfg.last_error && (
          <Row label="上次错误">
            <span className="bad small">{cfg.last_error}</span>
          </Row>
        )}
        {lastTest && lastTest.sample_labels.length > 0 && (
          <Row stack label="可用标签示例（近 15 分钟）">
            <div className="graf-tags">
              {lastTest.sample_labels.slice(0, 16).map((l) => (
                <code key={l} className="graf-tag">{l}</code>
              ))}
            </div>
          </Row>
        )}
      </Group>

      <Group
        title="L2 按需检索限额"
        note="即使 Agent 请求更大范围，本机回环 MCP 也会按此处硬上限自动截断时间窗、条数与单次 Token 预算（≤ 2,400 tokens）。"
      >
        <Row label="默认回看时间窗（分钟）" desc="Agent 未指定时间范围时默认查询近 N 分钟（5～1440）">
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
        <Row label="单次最大时间窗（分钟）" desc="单次查询硬上限（默认 360 分钟 / 6 小时，硬顶 1440 分钟）">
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
        <Row label="单次最大条数" desc="单次日志返回硬上限（默认 100 条，范围 10～200 条）">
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

        <Row
          label="生效项目范围"
          desc={
            selectedIds.length === 0
              ? "默认对全部任务生效（按需调用，不预塞上下文）"
              : `当前仅对已选的 ${selectedIds.length} 个项目生效`
          }
        >
          <button
            className="btn small"
            aria-expanded={showProjectScope}
            onClick={() => setShowProjectScope(!showProjectScope)}
          >
            {showProjectScope ? "收起项目范围" : "限制指定项目"}
          </button>
        </Row>

        {showProjectScope && projects.length > 0 && (
          <>
            <Row
              label={`已选 ${selectedIds.length} / ${projects.length} 个项目`}
              desc="全不选表示对全部任务生效；勾选后仅对选中项目挂载日志工具"
            >
              <button className="link" onClick={() => setEnabledProjects([])}>恢复全部生效</button>
            </Row>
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
                    <span className={"pds-pill " + (on ? "ro" : "off")}>{on ? "已选" : "未选"}</span>
                  </label>
                );
              })}
            </div>
          </>
        )}

        <Row label="保存配置" desc="保存后立即对新回合生效；不预塞任何日志到上下文">
          <button
            className="btn small primary"
            disabled={busy || testing}
            onClick={saveConfig}
          >
            {busy ? "保存中…" : "保存配置"}
          </button>
        </Row>
      </Group>
    </>
  );
}
