import { useEffect, useRef, useState } from "react";
import { api, errText, type ModelInfo } from "../api";
import { Icon } from "./Icon";
import { Menu } from "./Menu";

const EFFORT: Record<string, string> = { none: "不推理", minimal: "极低", low: "低", medium: "中", high: "高", xhigh: "很高", max: "最高", ultra: "极限", persistent: "持续" };
export const effortLabel = (e: string | null | undefined) => (e ? EFFORT[e] ?? e : "");

let cache: ModelInfo[] | null = null;
/** codex 的模型目录；首次使用时拉取，之后共用。 */
export function useModels() {
  const [models, setModels] = useState(cache);
  const [error, setError] = useState<string | null>(null);
  const load = (refresh = false) => { setError(null); api.codexModels(refresh).then((m) => { cache = m; setModels(m); }).catch((e) => setError(errText(e))); };
  useEffect(() => { if (!cache) load(); }, []);
  return { models, error, reload: () => load(true) };
}
export const modelName = (models: ModelInfo[] | null, id: string | null | undefined) => (id ? models?.find((m) => m.id === id)?.name ?? id : null);

export interface ModelChoice { model: string | null; effort: string | null }

/** 模型与推理强度：左列选模型，右列选该模型支持的强度。都为空表示跟随 codex 默认。 */
export function ModelPicker({ value, onChange, block }: { value: ModelChoice; onChange: (v: ModelChoice) => void; block?: boolean }) {
  const ref = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const { models, error, reload } = useModels();
  const def = models?.find((m) => m.is_default);
  const cur = value.model ? models?.find((m) => m.id === value.model) : def;
  const effort = value.model ? value.effort ?? cur?.default_effort : def?.default_effort;
  const name = value.model ? cur?.name ?? value.model : "默认模型";
  return (
    <>
      <button ref={ref} type="button" className={"select model" + (block ? " block" : "") + (open ? " open" : "")} aria-haspopup="dialog" aria-expanded={open} aria-label={`模型：${name}${value.model && effort ? `，推理强度${effortLabel(effort)}` : ""}`} title="模型与推理强度" onClick={() => setOpen(true)}>
        <span className="select-v">{name}{value.model && effort && <em>{effortLabel(effort)}</em>}</span>
        <Icon name="chevronDown" size={12} className="select-c" />
      </button>
      {open && (
        <Menu role="listbox" anchor={{ el: ref.current!, align: "right" }} onClose={() => setOpen(false)}>
          <div className="mp">
            <div className="mp-l">
              <div className="mp-h">模型{models && <button type="button" className="link" onClick={reload}>刷新</button>}</div>
              {error ? <p className="mp-err">读取模型列表失败：{error}<button type="button" className="link" onClick={reload}>重试</button></p> : !models ? <p className="mp-err">正在读取…</p> : (
                <div className="mp-list">
                  <button type="button" role="option" aria-selected={!value.model} onClick={() => { onChange({ model: null, effort: null }); setOpen(false); }}>
                    <Icon name="check" className={value.model ? "invisible" : ""} /><span>跟随 codex 默认<small>{def ? `当前是 ${def.name}` : "由 codex 决定"}</small></span>
                  </button>
                  {value.model && !cur && <button type="button" role="option" aria-selected className="gone"><Icon name="alert" /><span>{value.model}<small>不在当前账号的可用列表里，请改选</small></span></button>}
                  {models.map((m) => (
                    <button key={m.id} type="button" role="option" aria-selected={value.model === m.id} onClick={() => onChange({ model: m.id, effort: m.efforts.some((e) => e.id === value.effort) ? value.effort : m.default_effort })}>
                      <Icon name="check" className={value.model === m.id ? "" : "invisible"} /><span>{m.name}<small>{m.description}</small></span>
                    </button>
                  ))}
                </div>
              )}
            </div>
            {cur && cur.efforts.length > 0 && (
              <div className="mp-r">
                <div className="mp-h">推理强度</div>
                {cur.efforts.map((e) => (
                  <button key={e.id} type="button" role="option" aria-selected={effort === e.id} title={e.description} onClick={() => { onChange({ model: cur.id, effort: e.id }); setOpen(false); }}>
                    <Icon name="check" className={effort === e.id ? "" : "invisible"} /><span>{effortLabel(e.id)}{e.id === cur.default_effort && <i>默认</i>}</span>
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
