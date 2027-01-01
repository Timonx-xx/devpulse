import { useEffect, useMemo, useState } from "react";
import { api, type NativeSessionGroup } from "../api";
import { actions, toast, toastError } from "../store";
import { AgentMark } from "./AgentMark";
import { Dialog } from "./Dialog";
import { Group, Row } from "./Form";
import { Select } from "./Select";

const RANGES = [{ value: "30", label: "最近 30 天" }, { value: "90", label: "最近 90 天" }, { value: "365", label: "最近一年" }];
const MAX = 200;
const keyOf = (s: { engine: string; id: string }) => `${s.engine}:${s.id}`;

/** 设置 → Agent：把终端里已有的 Claude Code / Codex 会话导入为任务，可接着聊。 */
export function ImportSessionsGroup() {
  const [open, setOpen] = useState(false);
  return (
    <Group title="历史会话">
      <Row label="导入终端里的会话" desc="把 Claude Code、Codex 以前的对话导入为任务，可查看记录并接着聊。内容只保存在本机">
        <button type="button" className="btn small" onClick={() => setOpen(true)}>选择会话…</button>
      </Row>
      {open && <ImportSessionsDialog onClose={() => setOpen(false)} />}
    </Group>
  );
}

export function ImportSessionsDialog({ onClose }: { onClose: () => void }) {
  const [days, setDays] = useState("30");
  const [groups, setGroups] = useState<NativeSessionGroup[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [automated, setAutomated] = useState(false);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let live = true;
    setGroups(null); setError(null); setPicked(new Set());
    api.nativeSessionsScan(Number(days)).then(
      (g) => { if (live) setGroups(g ?? []); },
      (e) => { if (live) setError(String(e)); },
    );
    return () => { live = false; };
  }, [days]);

  const shown = useMemo(
    () => (groups ?? [])
      .map((g) => ({ ...g, sessions: g.sessions.filter((s) => automated || !s.automated) }))
      .filter((g) => g.sessions.length > 0),
    [groups, automated],
  );
  const hidden = (groups ?? []).reduce((n, g) => n + g.sessions.filter((s) => s.automated).length, 0);
  const all = shown.filter((g) => g.exists).flatMap((g) => g.sessions.filter((s) => !s.task_id));
  const chosen = all.filter((s) => picked.has(keyOf(s)));
  const toggle = (list: { engine: string; id: string }[], on: boolean) =>
    setPicked((prev) => {
      const next = new Set(prev);
      for (const s of list) { if (on) next.add(keyOf(s)); else next.delete(keyOf(s)); }
      return next;
    });

  const run = async () => {
    setBusy(true);
    try {
      const r = await api.nativeSessionsImport(chosen.map(({ engine, id }) => ({ engine, id })));
      await actions.refresh();
      if (r.failed.length > 0) toast(`已导入 ${r.imported} 条，${r.failed.length} 条未导入`, r.failed[0], "warn");
      else toast(`已导入 ${r.imported} 条会话`, r.skipped ? `${r.skipped} 条之前已导入` : "可在任务列表中查看并接着聊", "success");
      onClose();
    } catch (e) { toastError(e, "导入失败"); } finally { setBusy(false); }
  };

  return (
    <Dialog
      title="导入终端里的会话" wide onClose={onClose}
      actions={<>
        <button type="button" className="btn" onClick={onClose}>取消</button>
        <button type="button" className="btn primary" disabled={busy || chosen.length === 0 || chosen.length > MAX} onClick={() => void run()}>
          {busy ? "导入中…" : chosen.length > MAX ? `一次最多 ${MAX} 条` : chosen.length ? `导入 ${chosen.length} 条` : "导入"}
        </button>
      </>}
    >
      <div className="imp-bar">
        <Select label="时间范围" value={days} options={RANGES} onChange={setDays} />
        {hidden > 0 && <label className="imp-check"><input type="checkbox" checked={automated} onChange={(e) => setAutomated(e.target.checked)} />显示其他程序调用产生的 {hidden} 条</label>}
      </div>
      {error ? <p className="banner warn" role="alert">{error}</p>
        : !groups ? <p className="muted" role="status"><span className="spin" />正在读取本机会话…</p>
        : shown.length === 0 ? <p className="muted">这段时间没有找到会话</p>
        : <div className="imp-list">
            {shown.map((g) => {
              const free = g.exists ? g.sessions.filter((s) => !s.task_id) : [];
              const on = free.length > 0 && free.every((s) => picked.has(keyOf(s)));
              return (
                <section key={g.dir} className="imp-group">
                  <label className="imp-dir">
                    <input type="checkbox" checked={on} disabled={free.length === 0} aria-label={`全选 ${g.display}`} onChange={(e) => toggle(free, e.target.checked)} />
                    <span>{g.project_name ?? g.display.split(/[\\/]/).filter(Boolean).pop()}</span>
                    <small title={g.display}>{g.exists ? (g.project_name ? g.display : `${g.display} · 导入时会添加为项目`) : "目录已不存在，无法导入"}</small>
                  </label>
                  {g.sessions.map((s) => (
                    <label key={keyOf(s)} className="imp-row">
                      <input type="checkbox" disabled={!g.exists || !!s.task_id} checked={picked.has(keyOf(s))} onChange={(e) => toggle([s], e.target.checked)} />
                      <AgentMark engine={s.engine} />
                      <span className="imp-title">{s.title}</span>
                      <small>{s.task_id ? "已在任务列表" : `${s.turns} 轮 · ${new Date(s.last_at).toLocaleDateString()}`}</small>
                    </label>
                  ))}
                </section>
              );
            })}
          </div>}
    </Dialog>
  );
}
