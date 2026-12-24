import { AgentMark } from "./AgentMark";
import { useEffect, useRef, useState } from "react";
import { agentDisplayName } from "../agent";
import { api, errText, type AgentConfig, type ModelInfo } from "../api";
import { actions, useStore } from "../store";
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

function cachedOrStoredModels(agentId: string): ModelInfo[] | null {
  const mem = cache.get(agentId);
  if (mem) return mem;
  const disk = readStoredModels(agentId);
  if (disk) cache.set(agentId, disk);
  return disk;
}

export function fetchModelsCached(agentId: string, refresh = false): Promise<ModelInfo[]> {
  const key = agentId || "codex";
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
  const key = agentId || "codex";
  if (cache.has(key) || inflight.has(key)) return;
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

/** 按 Agent ID 拉取并缓存可用模型目录；命中本地缓存立即返回并静默后台更新，切 Agent 不闪「正在读取」。 */
export function useModels(agentId = "codex") {
  const key = agentId || "codex";
  const [models, setModels] = useState<ModelInfo[] | null>(() => cachedOrStoredModels(key));
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const reqSeq = useRef(0);

  const load = (refresh = false) => {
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

export interface ModelChoice {
  model: string | null;
  effort: string | null;
}

const DRIVER_SHORT: Record<string, string> = {
  codex_app_server: "原生 Codex",
  claude_stream: "原生 Claude",
  grok_stream: "原生 Grok",
  acp: "ACP",
};

/** 派活 / 会话内切换执行 Agent 的轻量选择器。 */
export function AgentPicker({
  value,
  onChange,
  disabled,
  block,
}: {
  value: string;
  onChange: (agentId: string, cfg?: AgentConfig) => void;
  disabled?: boolean;
  block?: boolean;
}) {
  const ref = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const agents = useStore((s) => s.agents);
  const enabled = agents.filter((a) => a.enabled);
  const list = enabled.length > 0 ? enabled : agents;
  const current = list.find((a) => a.id === value) ?? agents.find((a) => a.id === value);
  const label = current?.name ?? agentDisplayName(value, agents);

  useEffect(() => {
    // 轻量后台预热其他已启用 Agent 的模型目录，切换时不再闪现「正在读取」
    for (const a of list) {
      if (a.id !== value) prefetchAgentModels(a.id);
    }
  }, [list.map((a) => a.id).join(","), value]);

  return (
    <>
      <button
        ref={ref}
        type="button"
        disabled={disabled}
        className={"select agent" + (block ? " block" : "") + (open ? " open" : "")}
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-label={`执行 Agent：${label}`}
        title="切换执行 Agent"
        onClick={() => {
          // 打开 Agent 菜单时顺手预热已启用 Agent 的模型列表，切换后立即可用
          for (const a of list) prefetchAgentModels(a.id);
          setOpen(true);
        }}
      >
        <AgentMark engine={value} />
        <span className="select-v">{label}</span>
        <Icon name="chevronDown" size={12} className="select-c" />
      </button>
      {open && (
        <Menu role="listbox" anchor={{ el: ref.current!, align: "right" }} onClose={() => setOpen(false)}>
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
              管理 / 扫描…
            </button>
          </div>
          {list.map((a) => (
            <button
              key={a.id}
              type="button"
              role="option"
              aria-selected={a.id === value}
              onClick={() => {
                onChange(a.id, a);
                setOpen(false);
              }}
            >
              <Icon name="check" className={a.id === value ? "" : "invisible"} />
              <AgentMark engine={a.id} />
              <span>
                {a.name}
                <small>
                  {a.vendor || "自定义"} · {DRIVER_SHORT[a.driver] ?? a.driver}
                  {a.default_model ? ` · 默认 ${a.default_model}` : ""}
                </small>
              </span>
            </button>
          ))}
          {!list.some((a) => a.id === value) && value && (
            <button
              type="button"
              role="option"
              aria-selected
              onClick={() => setOpen(false)}
            >
              <Icon name="check" />
              <AgentMark engine={value} />
              <span>
                {label}
                <small>当前会话 Agent（已停用）</small>
              </span>
            </button>
          )}
        </Menu>
      )}
    </>
  );
}

/** 模型与推理强度：左列选模型，右列选该模型支持的强度。都为空表示跟随当前 Agent 默认。 */
export function ModelPicker({
  agentId = "codex",
  value,
  onChange,
  block,
}: {
  agentId?: string;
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
  const def = models?.find((m) => m.is_default);
  const cur = value.model ? models?.find((m) => m.id === value.model) : def;
  const effort = value.model ? value.effort ?? cur?.default_effort : def?.default_effort;
  const name = value.model ? cur?.name ?? value.model : "默认模型";

  const applyCustom = () => {
    const id = customId.trim();
    if (!id) return;
    onChange({ model: id, effort: null });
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
        <Menu role="listbox" anchor={{ el: ref.current!, align: "right" }} onClose={() => setOpen(false)}>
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
                    onClick={() => {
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
                      onClick={() => {
                        onChange({
                          model: m.id,
                          effort: m.efforts.some((e) => e.id === value.effort) ? value.effort : m.default_effort,
                        });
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
                    onClick={() => {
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
