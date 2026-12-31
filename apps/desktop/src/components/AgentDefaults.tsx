import { useMemo, useState } from "react";
import { api, type AgentConfig } from "../api";
import { choiceKey, fitEffort, saveChoice } from "../modelChoice";
import { actions, toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { Row } from "./Form";
import { customDialog } from "./Modals";
import { effortLabel, useModels } from "./ModelPicker";
import { Select, type Option } from "./Select";

export interface AgentDefaultsValue { model: string | null; effort: string | null }

/** 默认模型与默认推理（思考）强度。两项都可以跟随 Agent 自身设置。 */
export function AgentDefaultsRows({ agentId, custom = [], value, onChange, disabled }: {
  agentId: string; custom?: string[]; value: AgentDefaultsValue; onChange: (v: AgentDefaultsValue) => void; disabled?: boolean;
}) {
  const { models, loading, error, reload } = useModels(agentId);
  const def = models?.find((m) => m.is_default) ?? null;
  const active = value.model ? models?.find((m) => m.id === value.model) ?? null : def;
  const options = useMemo<Option[]>(() => {
    const known = models ?? [];
    const extra = [...custom, value.model ?? ""].filter((id, i, a) => id && a.indexOf(id) === i && !known.some((m) => m.id === id));
    return [
      { value: "", label: def ? `跟随 Agent 设置（当前 ${def.name}）` : "跟随 Agent 设置", hint: "Agent 自己换了默认模型时随之变化" },
      ...known.map((m) => ({ value: m.id, label: m.name, hint: m.description || m.id })),
      ...extra.map((id) => ({ value: id, label: id, hint: "自定义模型 ID" })),
    ];
  }, [models, custom.join(), value.model]);
  const pick = (id: string | null) => onChange({ model: id, effort: fitEffort(id ? models?.find((m) => m.id === id) : def ?? undefined, value.effort) });
  const efforts = active?.efforts ?? [];
  return (
    <>
      <Row label="默认模型" desc={loading && !models ? "正在加载可用模型…" : error && !models?.length ? "模型列表读取失败，可先跟随 Agent 设置" : active?.description || "新建任务时默认使用"}>
        <div className="agent-detail-val">
          <Select label="默认模型" disabled={disabled} value={value.model ?? ""} onChange={(v) => pick(v || null)} options={options} />
          <button type="button" className="btn small" disabled={loading || disabled} aria-label="刷新模型列表" onClick={reload}>刷新</button>
        </div>
      </Row>
      <Row label="默认推理强度" desc={efforts.length ? "即思考强度，越高越慢，用量也更多" : "当前模型没有可调的强度档位"}>
        <div className="agent-effort-group" role="group" aria-label="默认推理强度">
          <button type="button" className={"preset-chip" + (!value.effort ? " on" : "")} aria-pressed={!value.effort} disabled={disabled} onClick={() => onChange({ ...value, effort: null })}>跟随 Agent 设置</button>
          {efforts.map((e) => (
            <button key={e.id} type="button" className={"preset-chip" + (value.effort === e.id ? " on" : "")} aria-pressed={value.effort === e.id} disabled={disabled} title={e.description}
              onClick={() => onChange({ ...value, effort: e.id })}>{effortLabel(e.id)}</button>
          ))}
        </div>
      </Row>
    </>
  );
}

function DefaultsDialog({ cfg, done }: { cfg: AgentConfig; done: (v: AgentDefaultsValue | null) => void }) {
  const [value, setValue] = useState<AgentDefaultsValue>({ model: cfg.default_model ?? null, effort: cfg.default_effort ?? null });
  return (
    <Dialog wide title={`${cfg.name} 已接入，选择默认模型与思考强度`} onClose={() => done(null)} actions={<>
      <button type="button" className="btn" onClick={() => done(null)}>暂不设置</button>
      <button type="button" className="btn primary" onClick={() => done(value)}>保存</button>
    </>}>
      <div className="fg-card"><AgentDefaultsRows agentId={cfg.id} custom={cfg.custom_models} value={value} onChange={setValue} /></div>
      <p className="muted small">之后可在 Agent 详情里修改；单次任务仍可临时切换。</p>
    </Dialog>
  );
}

export async function saveAgentDefaults(cfg: AgentConfig, v: AgentDefaultsValue) {
  const next = { ...cfg, default_model: v.model, default_effort: v.effort };
  const agents = await api.agentsSave(next);
  // 清掉上次临时选择，新默认值才会生效
  saveChoice(choiceKey(cfg.id), null);
  actions.patchDiscoveredAgentConfig(next, agents);
}

/** 接入 Agent 后询问默认模型与推理强度；关闭即保持跟随 Agent 设置。 */
export async function askAgentDefaults(cfg: AgentConfig) {
  const v = await customDialog<AgentDefaultsValue | null>((done) => <DefaultsDialog cfg={cfg} done={done} />);
  if (!v || (v.model === (cfg.default_model ?? null) && v.effort === (cfg.default_effort ?? null))) return;
  try {
    await saveAgentDefaults(cfg, v);
    toast("已保存默认模型设置", cfg.name, "success");
  } catch (e) {
    toastError(e, "保存模型设置失败");
  }
}
