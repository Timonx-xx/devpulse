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

export function invalidateModelsCache(agentId?: string) {
  if (agentId) cache.delete(agentId);
  else cache.clear();
}

/** 按 Agent ID 拉取并缓存可用模型目录；默认读取 `codex`。 */
export function useModels(agentId = "codex") {
  const key = agentId || "codex";
  const [models, setModels] = useState<ModelInfo[] | null>(() => cache.get(key) ?? null);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const load = (refresh = false) => {
    setError(null);
    setLoading(true);
    api
      .agentModels(key, refresh)
      .then((m) => {
        cache.set(key, m);
        setModels(m);
      })
      .catch((e) => setError(errText(e)))
      .finally(() => setLoading(false));
  };

  useEffect(() => {
    const hit = cache.get(key) ?? null;
    setModels(hit);
    setError(null);
    if (!hit) load(false);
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
        onClick={() => setOpen(true)}
      >
        <Icon name="spark" size={13} />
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
              {error ? (
                <p className="mp-err">
                  读取模型列表失败：{error}
                  <button type="button" className="link" onClick={reload}>
                    重试
                  </button>
                </p>
              ) : !models && loading ? (
                <p className="mp-err">正在读取…</p>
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
                  {value.model && !cur && (
                    <button type="button" role="option" aria-selected className="gone" onClick={() => setOpen(false)}>
                      <Icon name="check" />
                      <span>
                        {value.model}
                        <small>手动指定或不在当前发现列表中</small>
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
