import { useEffect, useState } from "react";
import { api, type OpenAcceptanceItem } from "../api";
import { toastError, useStore } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";

/** 项目的未完成项；只读本机数据。 */
export function useOpenItems(projectId: string | null, on: boolean): [OpenAcceptanceItem[], () => void] {
  const tick = useStore((s) => Object.values(s.acceptanceTick ?? {}).reduce((a, b) => a + b, 0));
  const [got, setGot] = useState<{ id: string; list: OpenAcceptanceItem[] }>();
  const [rev, setRev] = useState(0);
  useEffect(() => {
    if (!on || !projectId || !api.acceptanceOpen) return;
    let alive = true;
    Promise.resolve(api.acceptanceOpen(projectId)).then((l) => { if (alive) setGot({ id: projectId, list: Array.isArray(l) ? l : [] }); }).catch(() => {});
    return () => { alive = false; };
  }, [projectId, on, tick, rev]);
  return [on && got?.id === projectId ? got.list : [], () => setRev((n) => n + 1)];
}

/** 新任务页的一行提示：把之前的未完成项带进这次任务。 */
export function OpenItemsRow({ items, carry, onCarry, onChanged }: { items: OpenAcceptanceItem[]; carry: string[]; onCarry: (ids: string[]) => void; onChanged: () => void }) {
  const [open, setOpen] = useState(false);
  const [picked, setPicked] = useState<string[]>([]);
  if (!items.length) return null;
  const n = items.filter((i) => carry.includes(i.id)).length;
  const close = async (i: OpenAcceptanceItem) => {
    if (!(await confirmDialog("关闭这条未完成项？", <p>{i.text}</p>, { okText: "关闭" }))) return;
    try { await api.acceptanceClose(i.id); onCarry(carry.filter((x) => x !== i.id)); setPicked((p) => p.filter((x) => x !== i.id)); onChanged(); } catch (e) { toastError(e, "关闭失败"); }
  };
  return (
    <p className="nt-verify" data-testid="open-items">
      {n ? `已带入 ${n} 项未完成` : `本项目有 ${items.length} 项未完成`}
      <button type="button" className="link" onClick={() => { setPicked(carry.length ? carry : items.map((i) => i.id)); setOpen(true); }}>{n ? "修改" : "带入新任务"}</button>
      {open && (
        <Dialog title="带入未完成项" onClose={() => setOpen(false)} actions={<><button type="button" className="btn" onClick={() => setOpen(false)}>取消</button>
            <button type="button" className="btn primary" onClick={() => { onCarry(items.filter((i) => picked.includes(i.id)).map((i) => i.id)); setOpen(false); }}>带入{picked.length > 0 && ` ${picked.length} 条`}</button></>}>
          <ul className="acpt-open">
            {items.map((i) => (
              <li key={i.id}>
                <label><input type="checkbox" checked={picked.includes(i.id)} onChange={(e) => setPicked(e.target.checked ? [...picked, i.id] : picked.filter((x) => x !== i.id))} /><span>{i.text}<small>{i.task_title}</small></span></label>
                <button type="button" className="btn small icon ghost" aria-label={`关闭：${i.text}`} title="关闭，不再提醒" onClick={() => void close(i)}><Icon name="x" size={13} /></button>
              </li>
            ))}
          </ul>
        </Dialog>
      )}
    </p>
  );
}
