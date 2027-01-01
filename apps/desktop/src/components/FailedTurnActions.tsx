import { useRef, useState } from "react";
import { api, type Turn, type TurnItem, type TurnUsage } from "../api";
import { retryTurn, turnWasReadOnly } from "../retryTurn";
import { toast, toastError, useStore } from "../store";
import { useModels } from "./ModelPicker";
import { Icon } from "./Icon";
import { Menu, MenuItem } from "./Menu";

/** 换模型菜单：当前 Agent 的其他模型，以及其他已启用的 Agent。打开时才读取模型列表。 */
function SwitchMenu({ anchor, agentId, current, onPick, onClose }: {
  anchor: HTMLElement;
  agentId: string;
  current: string | null;
  onPick: (v: { agent?: string; model?: string }) => void;
  onClose: () => void;
}) {
  const agents = useStore((s) => s.agents) ?? [];
  const { models, loading } = useModels(agentId);
  const others = agents.filter((a) => a.enabled && a.id !== agentId && !a.id.startsWith("bot:"));
  const choices = (models ?? []).filter((m) => m.id !== current);
  return (
    <Menu anchor={{ el: anchor }} onClose={onClose}>
      {loading && !models && <MenuItem disabled onClick={() => {}}>正在读取模型…</MenuItem>}
      {choices.map((m) => <MenuItem key={m.id} onClick={() => onPick({ model: m.id })}>{m.name || m.id}</MenuItem>)}
      {others.map((a) => <MenuItem key={a.id} icon="refresh" onClick={() => onPick({ agent: a.id })}>改用 {a.name || a.id}</MenuItem>)}
      {!loading && choices.length === 0 && others.length === 0 && <MenuItem disabled onClick={() => {}}>没有其他可用的模型或 Agent</MenuItem>}
    </Menu>
  );
}

/** 失败卡上的处理操作：重试、换模型重试、归档。只用于最新一轮。 */
export function FailedTurnActions({ taskId, turn, items, agentId, usage, primary }: {
  taskId: string;
  turn: Turn;
  items: TurnItem[];
  agentId: string;
  usage?: TurnUsage;
  primary: boolean;
}) {
  const [busy, setBusy] = useState<"retry" | "archive" | null>(null);
  const [menu, setMenu] = useState(false);
  const switchBtn = useRef<HTMLButtonElement>(null);

  const retry = async (to: { agent?: string; model?: string } = {}) => {
    setMenu(false);
    if (busy) return;
    setBusy("retry");
    try {
      const switched = !!(to.agent || to.model);
      await retryTurn(taskId, turn, items, switched
        ? { agent: to.agent ?? null, model: to.model ?? null, effort: null }
        : { model: usage?.model ?? null, effort: usage?.effort ?? null });
      toast("已重新发送本回合", turnWasReadOnly(items) ? "仍为只读，不会修改文件" : undefined, "info");
    } catch (e) {
      toastError(e, "重试失败");
    } finally {
      setBusy(null);
    }
  };
  const archive = async () => {
    if (busy) return;
    setBusy("archive");
    try {
      const res = await api.taskArchive(taskId);
      toast("已归档", res.note ?? res.task.title, "info");
    } catch (e) {
      toastError(e, "归档失败");
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      <button type="button" className={"btn small" + (primary ? " primary" : "")} disabled={busy !== null} onClick={() => void retry()}>
        <Icon name="refresh" size={12} />{busy === "retry" ? "重试中…" : "重试"}
      </button>
      {!agentId.startsWith("bot:") && (
        <button ref={switchBtn} type="button" className="btn small" aria-haspopup="menu" aria-expanded={menu} disabled={busy !== null} onClick={() => setMenu(true)}>
          换模型重试<Icon name="chevronDown" size={12} />
        </button>
      )}
      <button type="button" className="btn small" disabled={busy !== null} onClick={() => void archive()}>
        <Icon name="archive" size={12} />{busy === "archive" ? "归档中…" : "归档"}
      </button>
      {menu && switchBtn.current && (
        <SwitchMenu anchor={switchBtn.current} agentId={agentId} current={usage?.model ?? null} onPick={(v) => void retry(v)} onClose={() => setMenu(false)} />
      )}
    </>
  );
}
