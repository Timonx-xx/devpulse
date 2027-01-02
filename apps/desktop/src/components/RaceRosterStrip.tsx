import { useRef, useState } from "react";
import { agentDisplayName } from "../agent";
import { loadChoice, choiceKey, type ModelChoice } from "../modelChoice";
import { MAX_LANES, newLane, type RaceLane } from "../race";
import { useStore } from "../store";
import { AgentMark } from "./AgentMark";
import { Icon } from "./Icon";
import { Menu } from "./Menu";
import { AgentPicker, ModelPicker } from "./ModelPicker";

/** 添加一路对比：同模型再抽样，或换另一家 Agent（沿用它上次选的模型）。 */
export function RaceAddButton({ engine, choice, count, onAdd }: { engine: string; choice: ModelChoice; count: number; onAdd: (lane: RaceLane) => void }) {
  const ref = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const agents = useStore((s) => s.agents) ?? [];
  if (!engine || count >= MAX_LANES) return null;
  const pick = (lane: RaceLane) => { setOpen(false); onAdd(lane); };
  return (
    <>
      <button ref={ref} type="button" className="btn small ghost race-add" title={count > 1 ? "同题赛马：再加一路对比模型" : "同题赛马：添加对比模型（多个 Agent 或模型同时做同一题，逐文件对比选优）"} aria-label="添加对比模型（同题赛马）" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(true)}>
        <Icon name="flag" size={13} /><span>{count > 1 ? "加一路" : "同题赛马"}</span>
      </button>
      {open && (
        <Menu anchor={{ el: ref.current! }} onClose={() => setOpen(false)}>
          <div className="menu-caption">再加一路，同题对比</div>
          <button type="button" role="menuitem" onClick={() => pick(newLane(engine, choice))}>
            <AgentMark engine={engine} /><span>{agentDisplayName(engine, agents)}<small>同模型再来一次（抽样）</small></span>
          </button>
          {agents.filter((a) => a.enabled && a.id !== engine).map((a) => (
            <button key={a.id} type="button" role="menuitem" onClick={() => pick(newLane(a.id, loadChoice(choiceKey(a.id)) ?? { model: null, effort: null }))}>
              <AgentMark engine={a.id} /><span>{a.name}<small>{a.vendor || "自定义"}</small></span>
            </button>
          ))}
        </Menu>
      )}
    </>
  );
}

/** 参赛名单。第一路就是下方选择器的当前选择，其余在此调整。 */
export function RaceRosterStrip({ lanes, blocked, isolated, onEngine, onModel, onRemove, onClear }: {
  lanes: RaceLane[];
  /** 不能开赛的原因 */
  blocked: string | null;
  /** 在项目仓库中运行，各路使用独立工作区 */
  isolated: boolean;
  onEngine: (index: number, engine: string) => void;
  onModel: (index: number, choice: ModelChoice) => void;
  onRemove: (index: number) => void;
  onClear: () => void;
}) {
  return (
    <div className="race-roster" data-testid="race-roster" role="group" aria-label="同题赛马参赛名单">
      <div className="race-roster-h">
        <b>同题赛马参赛名单（{lanes.length}/{MAX_LANES} 路）</b>
        <span className={blocked ? "bad" : ""}>{blocked ?? (isolated ? "同一基线，各用独立工作区；额度按路数消耗" : "各自独立作答；额度按路数消耗")}</span>
        <button type="button" className="link" onClick={onClear}>清空恢复单路</button>
      </div>
      <div className="race-lanes">
        {lanes.map((l, i) => (
          <span key={l.key} className="race-lane">
            <i>#{i + 1}</i>
            <AgentPicker value={l.engine} onChange={(id) => onEngine(i, id)} />
            <ModelPicker agentId={l.engine} value={l.choice} onChange={(c) => onModel(i, c)} />
            <button type="button" className="nt-flag-x" aria-label={`移除第 ${i + 1} 路`} onClick={() => onRemove(i)}><Icon name="x" size={12} /></button>
          </span>
        ))}
      </div>
    </div>
  );
}
