import { useBotAccess } from "./PrivateBots";
import { Select } from "./Select";
import { AgentMark } from "./AgentMark";
import { Fragment, useEffect, useRef, useState } from "react";
import { agentDisplayName } from "../agent";
import { api, errText, type AgentConfig, type ModelInfo } from "../api";
import { choiceKey, fitEffort, loadChoice, resolveChoice, saveChoice, type ModelChoice } from "../modelChoice";
import { actions, toast, useStore } from "../store";
import { Icon } from "./Icon";
import { Menu } from "./Menu";

const EFFORT: Record<string, string> = {
  none: "不推理",
  minimal: "极低",
  low: "低",
  medium: "中",
  high: "高",
  xhigh: "很高",
  max: "最高",
  ultra: "极限",
  persistent: "持续",
};
export const effortLabel = (e: string | null | undefined) => (e ? EFFORT[e] ?? e : "");

const cache = new Map<string, ModelInfo[]>();
const inflight = new Map<string, Promise<ModelInfo[]>>();
const MODEL_STORAGE_PREFIX = "dp.agentModels.";

function readStoredModels(agentId: string): ModelInfo[] | null {
  try {
    const raw = localStorage.getItem(MODEL_STORAGE_PREFIX + agentId);
    if (!raw) return null;
    const parsed = JSON.parse(raw);
    return Array.isArray(parsed) && parsed.length > 0 ? parsed : null;
  } catch {
    return null;
  }
}

function writeStoredModels(agentId: string, list: ModelInfo[]) {
  try {
    if (list.length > 0) localStorage.setItem(MODEL_STORAGE_PREFIX + agentId, JSON.stringify(list));
  } catch {
    /* 忽略受限存储异常 */
  }
}

export function cachedOrStoredModels(agentId: string): ModelInfo[] | null {
  const mem = cache.get(agentId);
  if (mem) return mem;
  const disk = readStoredModels(agentId);
  if (disk) cache.set(agentId, disk);
  return disk;
}

export function fetchModelsCached(agentId: string, refresh = false): Promise<ModelInfo[]> {
  const key = agentId?.trim();
  if (!key) return Promise.resolve([]);
  if (!refresh) {
    const pending = inflight.get(key);
    if (pending) return pending;
  }
  const req = api
    .agentModels(key, refresh)
    .then((m) => {
      cache.set(key, m);
      writeStoredModels(key, m);
      return m;
    })
    .finally(() => {
      if (inflight.get(key) === req) inflight.delete(key);
    });
  inflight.set(key, req);
  return req;
}

export function prefetchAgentModels(agentId: string) {
  const key = agentId?.trim();
  if (!key || cache.has(key) || inflight.has(key)) return;
  fetchModelsCached(key, false).catch(() => {});
}

export function invalidateModelsCache(agentId?: string) {
  if (agentId) {
    cache.delete(agentId);
    try { localStorage.removeItem(MODEL_STORAGE_PREFIX + agentId); } catch { /* 忽略 */ }
  } else {
    cache.clear();
  }
}

/** 按 Agent ID 拉取并缓存可用模型目录；未选择 Agent 时不触发请求，命中缓存立即返回。 */
export function useModels(agentId = "") {
  const key = agentId?.trim() || "";
  const [loaded, setLoaded] = useState<{ key: string; models: ModelInfo[] | null }>(() => ({
    key,
    models: key ? cachedOrStoredModels(key) : null,
  }));
  const setModels = (models: ModelInfo[] | null) => setLoaded({ key, models });
  // 切换 Agent 的首帧状态还属于旧 Agent，直接读新 Agent 的缓存
  const models = !key ? null : loaded.key === key ? loaded.models : cachedOrStoredModels(key);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const reqSeq = useRef(0);

  const load = (refresh = false) => {
    if (!key) {
      setModels(null);
      setLoading(false);
      return;
    }
    const seq = ++reqSeq.current;
    setError(null);
    setLoading(true);
    fetchModelsCached(key, refresh)
      .then((m) => {
        if (seq === reqSeq.current) setModels(m);
      })
      .catch((e) => {
        if (seq === reqSeq.current && !cachedOrStoredModels(key)) setError(errText(e));
      })
      .finally(() => {
        if (seq === reqSeq.current) setLoading(false);
      });
  };

  useEffect(() => {
    if (!key) {
      setModels(null);
      setError(null);
      setLoading(false);
      return;
    }
    const hit = cachedOrStoredModels(key);
    setModels(hit);
    setError(null);
    const seq = ++reqSeq.current;
    if (!hit) {
      load(false);
    } else if (!inflight.has(key)) {
      // 命中持久化缓存时，静默后台校验最新列表，不阻塞展示
      fetchModelsCached(key, false)
        .then((m) => {
          if (seq === reqSeq.current) setModels(m);
        })
        .catch(() => {});
    }
  }, [key]);

  return { models, loading, error, reload: () => load(true) };
}

export const modelName = (models: ModelInfo[] | null, id: string | null | undefined) =>
  id ? models?.find((m) => m.id === id)?.name ?? id : null;

export type { ModelChoice };

/** 该模型 ID 是否出现在其他 Agent 的目录里。 */
function isForeignModel(agentId: string, model: string): boolean {
  const ids = new Set(cache.keys());
  try {
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i);
      if (k?.startsWith(MODEL_STORAGE_PREFIX)) ids.add(k.slice(MODEL_STORAGE_PREFIX.length));
    }
  } catch {
    /* 忽略受限存储异常 */
  }
  ids.delete(agentId);
  return [...ids].some((id) => cachedOrStoredModels(id)?.some((m) => m.id === model));
}

const PREPARE_TIMEOUT = 3000;

/**
 * 某个 Agent 的模型选择。值按 Agent 归属推导，切换 Agent 即得到它自己的上次选择或默认，不会残留别家模型。
 * `initial` 是没有上次选择时的起始值；`prepare` 在发送前调用：必要时等待模型目录，配对非法则纠正、记住并提示。
 */
export function useAgentModel(agentId: string, storageKey?: string, initial?: ModelChoice) {
  const key = storageKey ?? choiceKey(agentId);
  const cfg = useStore((s) => s.agents).find((a) => a.id === agentId);
  const settings = useStore((s) => s.settings);
  const { models } = useModels(agentId);
  const [picked, setPicked] = useState<{ key: string; value: ModelChoice } | null>(null);
  const last = picked?.key === key ? picked.value : loadChoice(key) ?? initial ?? null;
  const resolve = (list: ModelInfo[] | null) =>
    resolveChoice({ agentId, last, cfg, settings, models: list, foreign: (m) => isForeignModel(agentId, m) });
  const { choice } = resolve(models);

  const setChoice = (value: ModelChoice) => {
    setPicked({ key, value });
    saveChoice(key, value);
    if (!storageKey && agentId === "codex" && settings) {
      actions.saveSettings({ ...settings, model: value.model, effort: value.effort }).catch(() => {});
    }
  };

  const prepare = async (): Promise<ModelChoice> => {
    if (!agentId?.trim()) return { model: null, effort: null };
    let timer: ReturnType<typeof setTimeout> | undefined;
    const list =
      models ??
      (await Promise.race([
        fetchModelsCached(agentId).catch(() => null),
        new Promise<null>((r) => { timer = setTimeout(() => r(null), PREPARE_TIMEOUT); }),
      ]));
    clearTimeout(timer);
    const r = resolve(list);
    if (r.rejected) {
      setChoice(r.choice);
      toast("已更正模型", `${cfg?.name ?? agentId} 不能使用 ${r.rejected}，已改用${r.choice.model ? ` ${modelName(list, r.choice.model)}` : "默认模型"}`, "warn");
    }
    return r.choice;
  };

  return { choice, setChoice, prepare, models };
}

const DRIVER_SHORT: Record<string, string> = {
  codex_app_server: "原生 Codex",
  claude_stream: "原生 Claude",
  grok_stream: "原生 Grok",
  acp: "ACP",
  external_bot: "外部执行",
};

/** 派活 / 会话内切换执行 Agent 的轻量选择器。 */
export function AgentPicker({
  projectId,
  value,
  onChange,
  onAdd,
  disabled,
  block,
  localOnly,
}: {
  value: string;
  /** 不列私人 Bot（不在本机工作区里运行） */
  localOnly?: boolean;
  projectId?: string | null;
  /** 按住 Shift 点选时调用：加入同题对比，不改变当前选择 */
  onAdd?: (agentId: string) => void;
  onChange: (agentId: string, cfg?: AgentConfig) => void;
  disabled?: boolean;
  block?: boolean;
}) {
  const ref = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const agents = useStore((s) => s.agents) ?? [];
  const discovered = useStore((s) => s.discoveredAgents) ?? [];
  const probes = useStore((s) => s.agentProbes) ?? {};
  const enabled = agents.filter((a) => a.enabled && !(localOnly && a.id.startsWith("bot:")));
  const hasBots=enabled.some(a=>a.id.startsWith("bot:"));
  const access=useBotAccess(open && hasBots);
  const list = enabled.toSorted((a,b)=>Number(a.id.startsWith("bot:"))-Number(b.id.startsWith("bot:")));
  const current = value ? (list.find((a) => a.id === value) ?? agents.find((a) => a.id === value)) : undefined;
  const label = value ? (current?.name ?? agentDisplayName(value, agents)) : "选择 Agent";

  const statusTagOf = (id: string): string => {
    if (id.startsWith("bot:")) {
      const seen = access.find(b => "bot:" + b.id === id)?.seen;
      if (!seen) return "离线可排队";
      const age = Math.max(0, Date.now() - seen);
      return age < 60000 ? "最近在线" : `离线可排队 · ${Math.floor(age / 60000)} 分钟前在线`;
    }
    const disc = discovered.find((d) => d.id === id);
    const pr = probes[id];
    if (disc && !disc.found) return "未安装";
    if (pr) {
      if (pr.ok || pr.state === "ready") return "已就绪";
      if (pr.state === "not_logged_in") return "未登录";
      if (pr.state === "not_found") return "未安装";
      return "待确认";
    }
    return "";
  };

  useEffect(() => {
    // 轻量后台预热其他已启用且已安装 Agent 的模型目录，切换时不再闪现「正在读取」
    for (const a of list) {
      const disc = discovered.find((d) => d.id === a.id);
      if (a.id !== value && (!disc || disc.found)) prefetchAgentModels(a.id);
    }
  }, [list.map((a) => a.id).join(","), value, discovered.length]);

  return (
    <>
      <button
        ref={ref}
        type="button"
        disabled={disabled}
        className={"select agent" + (block ? " block" : "") + (open ? " open" : "") + (!value ? " placeholder" : "")}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={`执行 Agent：${label}`}
        title={value ? "切换执行 Agent" : "请选择已就绪的执行 Agent"}
        onClick={() => {
          for (const a of list) {
            const disc = discovered.find((d) => d.id === a.id);
            if (!disc || disc.found) prefetchAgentModels(a.id);
          }
          setOpen(true);
        }}
      >
        {value ? <AgentMark engine={value} name={label} /> : <Icon name="cpu" size={14} />}
        <span className="select-v">{label}</span>
        <Icon name="chevronDown" size={12} className="select-c" />
      </button>
      {open && (
        <Menu role="listbox" anchor={{ el: ref.current! }} onClose={() => setOpen(false)}>
          <div className="ap-h">
            <span>选择 Agent</span>
            <button
              type="button"
              className="link"
              onClick={() => {
                setOpen(false);
                actions.go({ kind: "settings", pane: "engine" });
              }}
            >
              管理 / 绑定…
            </button>
          </div>
          {list.length === 0 && (
            <button
              type="button"
              role="option"
              aria-selected={false}
              onClick={() => {
                setOpen(false);
                actions.go({ kind: "settings", pane: "engine" });
              }}
            >
              <Icon name="alert" size={14} />
              <span>
                尚未绑定任何 Agent
                <small>前往「设置 → Agent」启用并登录已安装的 CLI</small>
              </span>
            </button>
          )}
          {list.map((a,i) => {
            const bot=a.id.startsWith("bot:");
            const denied=bot && projectId!==undefined && !access.find(b=>"bot:"+b.id===a.id)?.projects.some(p=>p.id===projectId);
            const tag = denied?"未授权 · 前往设置":statusTagOf(a.id);
            return (
              <Fragment key={a.id}>
              {hasBots && (i===0 || list[i-1].id.startsWith("bot:")!==bot) && <div className="menu-caption" role="presentation">{bot?"绑定 Bot":"本机 Agent"}</div>}
              <button
                style={denied?{opacity:0.6}:undefined}
                type="button"
                role="option"
                aria-selected={a.id === value}
                onClick={(e) => {
                  if(denied){setOpen(false);actions.go({kind:"settings",pane:"bot"});return;}
                  if (!bot && e.shiftKey && onAdd) return onAdd(a.id);
                  onChange(a.id, a);
                  setOpen(false);
                }}
              >
                <Icon name="check" className={a.id === value ? "" : "invisible"} />
                <AgentMark engine={a.id} name={a.name} />
                <span>
                  {a.name}
                  <small>
                    {tag ? `${tag} · ` : ""}
                    {a.vendor || "自定义"} · {DRIVER_SHORT[a.driver] ?? a.driver}
                    {a.default_model ? ` · 默认 ${a.default_model}` : ""}
                  </small>
                </span>
              </button></Fragment>
            );
          })}
          {!list.some((a) => a.id === value) && value && (
            <button
              type="button"
              role="option"
              aria-selected
              onClick={() => setOpen(false)}
            >
              <Icon name="check" />
              <AgentMark engine={value} name={label} />
              <span>
                {label}
                <small>当前会话 Agent（已停用）</small>
              </span>
            </button>
          )}
          {onAdd && list.length > 0 && <p className="menu-hint">按住 Shift 点选，加入同题对比</p>}
        </Menu>
      )}
    </>
  );
}

/** 模型与推理强度：左列选模型，右列选该模型支持的强度。未选择 Agent 时不展示。 */
export function ModelPicker({
  agentId = "",
  value,
  onChange,
  onAdd,
  block,
}: {
  agentId?: string;
  /** 按住 Shift 点选时调用：加入同题对比，不改变当前选择 */
  onAdd?: (v: ModelChoice) => void;
  value: ModelChoice;
  onChange: (v: ModelChoice) => void;
  block?: boolean;
}) {
  const ref = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const [customId, setCustomId] = useState("");
  const agents = useStore((s) => s.agents);
  const agentLabel = agentDisplayName(agentId, agents);
  const { models, loading, error, reload } = useModels(agentId);
  if (!agentId?.trim()) return null;
  if (agentId.startsWith("bot:")) {
    const roles=agents.find(a=>a.id===agentId)?.custom_models ?? [];
    return roles.length ? <Select label="子角色" value={value.model??roles[0]} onChange={model=>onChange({model,effort:null})}
      options={roles.map(role=>({value:role,label:role}))} /> : null;
  }
  const def = models?.find((m) => m.is_default);
  const cur = value.model ? models?.find((m) => m.id === value.model) : def;
  const effort = fitEffort(cur, value.model ? value.effort ?? cur?.default_effort ?? null : def?.default_effort ?? null);
  const name = value.model ? cur?.name ?? value.model : "默认模型";

  const applyCustom = () => {
    const id = customId.trim();
    if (!id) return;
    const known = models?.some((m) => m.id === id);
    if (!known && models?.length && isForeignModel(agentId, id)) {
      toast("模型不可用", `${id} 是其他 Agent 的模型。确需在 ${agentLabel} 使用，请到「设置 → Agent」补充自定义模型 ID`, "warn");
      return;
    }
    onChange({ model: id, effort: null, ...(known ? {} : { custom: true }) });
    setCustomId("");
    setOpen(false);
  };

  return (
    <>
      <button
        ref={ref}
        type="button"
        className={"select model" + (block ? " block" : "") + (open ? " open" : "")}
        aria-haspopup="dialog"
        aria-expanded={open}
        aria-label={`模型：${name}${value.model && effort ? `，推理强度${effortLabel(effort)}` : ""}`}
        title={`${agentLabel} 模型与推理强度`}
        onClick={() => setOpen(true)}
      >
        <span className="select-v">
          {name}
          {value.model && effort && <em>{effortLabel(effort)}</em>}
        </span>
        <Icon name="chevronDown" size={12} className="select-c" />
      </button>
      {open && (
        <Menu role="listbox" anchor={{ el: ref.current! }} onClose={() => setOpen(false)}>
          <div className="mp">
            <div className="mp-l">
              <div className="mp-h">
                <span>{agentLabel} 模型</span>
                <button type="button" className="link" onClick={reload}>
                  {loading ? "读取中…" : "刷新"}
                </button>
              </div>
              {error && !models?.length ? (
                <p className="mp-err">
                  读取模型列表失败：{error}
                  <button type="button" className="link" onClick={reload}>
                    重试
                  </button>
                </p>
              ) : (
                <div className="mp-list">
                  <button
                    type="button"
                    role="option"
                    aria-selected={!value.model}
                    onClick={(e) => {
                      if (e.shiftKey && onAdd) return onAdd({ model: null, effort: null });
                      onChange({ model: null, effort: null });
                      setOpen(false);
                    }}
                  >
                    <Icon name="check" className={value.model ? "invisible" : ""} />
                    <span>
                      跟随 {agentLabel} 默认
                      <small>{def ? `当前是 ${def.name}` : `由 ${agentLabel} 决定`}</small>
                    </span>
                  </button>
                  {!models && loading && <p className="mp-err mp-sync"><span className="spin" />正在加载 {agentLabel} 模型…</p>}
                  {value.model && !cur && (
                    <button type="button" role="option" aria-selected className="gone" onClick={() => setOpen(false)}>
                      <Icon name="check" />
                      <span>
                        {value.model}
                        <small>手动指定的模型</small>
                      </span>
                    </button>
                  )}
                  {(models ?? []).map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      role="option"
                      aria-selected={value.model === m.id}
                      onClick={(ev) => {
                        const next = { model: m.id, effort: m.efforts.some((e) => e.id === value.effort) ? value.effort : m.default_effort };
                        if (ev.shiftKey && onAdd) return onAdd(next);
                        onChange(next);
                        if (m.efforts.length === 0) setOpen(false);
                      }}
                    >
                      <Icon name="check" className={value.model === m.id ? "" : "invisible"} />
                      <span>
                        {m.name}
                        <small>{m.description || m.id}</small>
                      </span>
                    </button>
                  ))}
                  <div className="mp-custom" onClick={(e) => e.stopPropagation()}>
                    <input
                      className="input"
                      placeholder="输入自定义模型 ID…"
                      value={customId}
                      onChange={(e) => setCustomId(e.target.value)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter") {
                          e.preventDefault();
                          applyCustom();
                        }
                      }}
                    />
                    <button type="button" className="btn small" disabled={!customId.trim()} onClick={applyCustom}>
                      选用
                    </button>
                  </div>
                  {onAdd && <p className="menu-hint">按住 Shift 点选，加入同题对比</p>}
                </div>
              )}
            </div>
            {cur && cur.efforts.length > 0 && (
              <div className="mp-r">
                <div className="mp-h">推理强度</div>
                {cur.efforts.map((e) => (
                  <button
                    key={e.id}
                    type="button"
                    role="option"
                    aria-selected={effort === e.id}
                    title={e.description}
                    onClick={(ev) => {
                      if (ev.shiftKey && onAdd) return onAdd({ model: cur.id, effort: e.id });
                      onChange({ model: cur.id, effort: e.id });
                      setOpen(false);
                    }}
                  >
                    <Icon name="check" className={effort === e.id ? "" : "invisible"} />
                    <span>
                      {effortLabel(e.id)}
                      {e.id === cur.default_effort && <i>默认</i>}
                    </span>
                  </button>
                ))}
              </div>
            )}
          </div>
        </Menu>
      )}
    </>
  );
}
