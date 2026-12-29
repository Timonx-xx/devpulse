import type { CapsuleItem, CollabProgress, CollabSubtask } from "../api";
import { Icon } from "./Icon";

const LABEL: Record<string, string> = { pool: "待认领", open: "待接手", accepted: "处理中", done: "已完成", cancelled: "已取消" };

/** 「1/3 已完成」，有人没接手或已取消时一并说明。 */
export function progressText(p: CollabProgress): string {
  return [
    `${p.done}/${p.total} 已完成`,
    p.unclaimed > 0 && `${p.unclaimed} 项无人负责`,
    p.cancelled > 0 && `已取消 ${p.cancelled} 项`,
  ].filter(Boolean).join(" · ");
}

export function subtaskState(s: CollabSubtask): string {
  return s.reserved ? "待绑定" : LABEL[s.status] ?? s.status;
}

/** 需求单的子任务清单：点开进入对应子任务。 */
export function SubtaskList({ items, onOpen }: { items: CollabSubtask[]; onOpen: (id: string) => void }) {
  return (
    <div className="cap-subtasks">
      {items.map((s) => (
        <button key={s.id} type="button" className="cap-subtask" onClick={(e) => { e.stopPropagation(); onOpen(s.id); }}>
          <span className="cap-no">#H-{s.no}</span>
          <span className="cap-subtask-t" title={s.title}>{s.title}</span>
          <span className="muted small">{s.holder_name ?? "无人负责"}</span>
          <span className={"cap-st " + s.status}>{subtaskState(s)}</span>
        </button>
      ))}
    </div>
  );
}

/** 详情顶部：需求显示进度、提醒与子任务，子任务显示所属需求。 */
export function CollabHeader({ capsule: c, onOpen }: { capsule: CapsuleItem; onOpen: (id: string) => void }) {
  if (c.is_parent) {
    return (
      <>
        {(c.collab_notice ?? []).map((n) => (
          <div key={n} className="banner warn"><Icon name="alert" /><span className="banner-t">{n}</span></div>
        ))}
        <div className="cap-note-box">
          <div className="cap-block-l">子任务{c.progress ? ` · ${progressText(c.progress)}` : ""}</div>
          <SubtaskList items={c.subtasks ?? []} onOpen={onOpen} />
        </div>
      </>
    );
  }
  if (!c.parent) return null;
  const { parent } = c;
  return (
    <>
      <div className="banner info">
        <Icon name="relay" />
        <span className="banner-t">属于需求 #H-{parent.no}「{parent.title}」 · {progressText(parent.progress)}</span>
        <button type="button" className="btn small" onClick={() => onOpen(parent.id)}>查看需求</button>
      </div>
      {c.reserved_for && (
        <div className="banner">
          <Icon name="info" />
          <span className="banner-t">已预留给 {c.reserved_for}，对方绑定飞书后自动转为待接手。急需处理时，提单人可退回待认领池。</span>
        </div>
      )}
    </>
  );
}
