import { useEffect, useRef, useState } from "react";
import { api, type RelayRole } from "../api";
import { linesOf, MAX_LEGS, newLeg, ROLE_LABEL, usableAgents, type LegDraft, type RelayDraft } from "../relay";
import { useStore } from "../store";
import { Icon } from "./Icon";
import { AgentPicker, ModelPicker } from "./ModelPicker";
import { Select } from "./Select";

export const ROLE_OPTIONS = [
  { value: "plan", label: "规划", hint: "只读，产出定稿" },
  { value: "execute", label: "执行", hint: "按定稿改代码" },
  { value: "review", label: "检查", hint: "只读，核对改动与测试结果" },
];

const MODES = [
  { auto: true, label: "全自动", hint: "自动交棒，越界、额度耗尽或检查没过时停下" },
  { auto: false, label: "半自动", hint: "每棒停下，你看过交接内容再放行" },
];
export const modeHint = (auto: boolean) => MODES.find((m) => m.auto === auto)!.hint;

export function RelayMode({ auto, onChange }: { auto: boolean; onChange: (auto: boolean) => void }) {
  return (
    <div className="seg relay-mode" role="group" aria-label="接力方式">
      {MODES.map((m) => <button key={m.label} type="button" className={m.auto === auto ? "on" : ""} aria-pressed={m.auto === auto} title={m.hint} onClick={() => { if (m.auto !== auto) onChange(m.auto); }}>{m.label}</button>)}
    </div>
  );
}

/** 编排各棒、验收标准、改动范围与验证命令。 */
export function RelayPlanEditor({ draft, onChange, projectId, blocked, onClear }: {
  draft: RelayDraft; onChange: (d: RelayDraft) => void; projectId: string | null; blocked: string | null; onClear?: () => void;
}) {
  const agents = useStore((s) => s.agents) ?? [];
  const [more, setMore] = useState(!!draft.criteria);
  const latest = useRef(draft);
  latest.current = draft;
  // 沿用这个项目上次的验证命令；用户已填写时不覆盖
  useEffect(() => {
    if (!projectId) return;
    let alive = true;
    Promise.resolve(api.relayVerifyDefaults?.(projectId)).then((v) => {
      if (alive && v?.length && !latest.current.verify) onChange({ ...latest.current, verify: v.join("\n") });
    }).catch(() => {});
    return () => { alive = false; };
  }, [projectId]);

  const patch = (i: number, p: Partial<LegDraft>) => onChange({ ...draft, legs: draft.legs.map((l, k) => (k === i ? { ...l, ...p } : l)) });
  const add = () => {
    const last = draft.legs.at(-1);
    const engine = last?.engine || usableAgents(agents)[0]?.id || "";
    onChange({ ...draft, legs: [...draft.legs, newLeg(last?.role === "execute" ? "review" : "execute", engine, last?.choice)] });
  };
  const filled = [linesOf(draft.criteria).length && `验收 ${linesOf(draft.criteria).length} 条`, (draft.allowed || draft.forbidden).trim() && "已限定范围", linesOf(draft.verify).length && `验证命令 ${linesOf(draft.verify).length} 条`].filter(Boolean).join(" · ");
  return (
    <div className="race-roster relay-plan" data-testid="relay-plan" role="group" aria-label="接力编排">
      <div className="race-roster-h">
        <b>接力（{draft.legs.length} 棒）</b>
        <span className={blocked ? "bad" : ""}>{blocked ?? modeHint(draft.auto)}</span>
        <RelayMode auto={draft.auto} onChange={(auto) => onChange({ ...draft, auto })} />
        {onClear && <button type="button" className="link" onClick={onClear}>取消接力</button>}
      </div>
      <div className="race-lanes">
        {draft.legs.map((l, i) => (
          <div key={l.key} className="relay-leg-row">
            <span className="race-lane">
              <i>{i + 1}</i>
              <Select label={`第 ${i + 1} 棒职责`} value={l.role} onChange={(v) => patch(i, { role: v as RelayRole })} options={ROLE_OPTIONS} />
              <AgentPicker localOnly value={l.engine} onChange={(id) => patch(i, { engine: id, choice: { model: null, effort: null }, unknown: undefined })} />
              <ModelPicker agentId={l.engine} value={l.choice} onChange={(choice) => patch(i, { choice })} />
              <input className="input relay-ask" value={l.instruction} placeholder={`对${ROLE_LABEL[l.role]}棒的补充要求（可选）`} aria-label={`第 ${i + 1} 棒补充要求`} onChange={(e) => patch(i, { instruction: e.target.value })} />
              {draft.legs.length > 2 && <button type="button" className="nt-flag-x" aria-label={`移除第 ${i + 1} 棒`} onClick={() => onChange({ ...draft, legs: draft.legs.filter((_, k) => k !== i) })}><Icon name="x" size={12} /></button>}
            </span>
          </div>
        ))}
      </div>
      <div className="relay-plan-f">
        {draft.legs.length < MAX_LEGS && <button type="button" className="link" onClick={add}>加一棒</button>}
        <button type="button" className="link" aria-expanded={more} onClick={() => setMore(!more)}>{more ? "收起验收与范围" : "验收标准、范围与验证命令"}</button>
        {!more && filled && <span>{filled}</span>}
      </div>
      {more && (
        <div className="relay-grid">
          <Lines label="验收标准" note="每行一条；检查棒逐条核对" value={draft.criteria} onChange={(criteria) => onChange({ ...draft, criteria })} />
          <Lines label="验证命令" note="每行一条；由本应用直接运行，不经过 Agent" mono value={draft.verify} onChange={(verify) => onChange({ ...draft, verify })} />
          <Lines label="只允许改动" note="每行一个路径或通配；留空不限" mono value={draft.allowed} onChange={(allowed) => onChange({ ...draft, allowed })} />
          <Lines label="禁止改动" note="每行一个路径或通配" mono value={draft.forbidden} onChange={(forbidden) => onChange({ ...draft, forbidden })} />
        </div>
      )}
    </div>
  );
}

export function Lines({ label, note, value, onChange, mono, action, disabled }: {
  label: string; note?: string; value: string; onChange: (v: string) => void; mono?: boolean; action?: React.ReactNode; disabled?: boolean;
}) {
  return (
    <label className="field relay-field">
      <span>{label}{note && <small>{note}</small>}{action}</span>
      <textarea className={"input" + (mono ? " mono" : "")} disabled={disabled} rows={Math.min(8, Math.max(2, value.split("\n").length))} value={value} onChange={(e) => onChange(e.target.value)} />
    </label>
  );
}
