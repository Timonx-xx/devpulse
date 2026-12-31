import { useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { agentDisplayName } from "../agent";
import { api, errText, type RaceEntryScorecard, type RaceFileRow, type RaceGroupDetail } from "../api";
import { entryState, raceOpen } from "../race";
import { toast, toastError, useStore } from "../store";
import { DiffView } from "./DiffView";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";
import { LaneFacts, laneLabel } from "./RaceArenaBar";
import { Select } from "./Select";

/** 改动对比：左列是各路改动文件的并集，右侧并排看任意两路相对同一基线的改动。 */
export function RaceDiffDrawer({ detail, onPick, onChanged, onClose }: { detail: RaceGroupDetail; onPick: (e: RaceEntryScorecard) => void; onChanged: () => void; onClose: () => void }) {
  const { group, entries } = detail;
  const agents = useStore((s) => s.agents);
  const [rows, setRows] = useState<RaceFileRow[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [path, setPath] = useState<string | null>(null);
  const [pair, setPair] = useState<[number, number]>([entries[0]?.ordinal ?? 1, entries[1]?.ordinal ?? 2]);
  const [rev, setRev] = useState(0);
  const open = raceOpen(group.status);
  useEffect(() => {
    let alive = true;
    api.raceCompareFiles(group.id).then((r) => { if (alive) { setRows(r); setPath((p) => (p && r.some((x) => x.path === p) ? p : r[0]?.path ?? null)); } }, (e) => alive && setError(errText(e)));
    return () => { alive = false; };
  }, [group.id, rev]);
  useEffect(() => {
    // 上层的确认框先响应 Esc
    const k = (e: KeyboardEvent) => { if (e.key === "Escape" && !document.querySelector(".scrim:not(.race-scrim):not(.leaving), .menu")) onClose(); };
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [onClose]);
  const at = (n: number) => entries.find((e) => e.ordinal === n);
  const name = (e: RaceEntryScorecard) => agentDisplayName(e.engine, agents);
  const row = rows?.find((r) => r.path === path) ?? null;
  const set = (side: 0 | 1, n: number) => setPair((p) => {
    const next: [number, number] = [...p];
    // 选到另一侧已展示的那路时左右互换
    if (p[1 - side] === n) next[1 - side] = p[side];
    next[side] = n;
    return next;
  });
  const take = async (from: RaceEntryScorecard, to: RaceEntryScorecard) => {
    if (!path) return;
    const ok = await confirmDialog(`把这个文件带入 #${to.ordinal}？`, <p><code>{path}</code> 会以 #{from.ordinal} 的版本覆盖 #{to.ordinal} 的版本，留作未提交的改动，可以再调整或放弃。</p>, { okText: "带入" });
    if (!ok) return;
    try {
      await api.raceTakeFile(group.id, from.task_id, to.task_id, path);
      toast(`已带入 #${to.ordinal}`, path, "success");
      setRev((v) => v + 1);
      onChanged();
    } catch (e) {
      toastError(e, "带入文件失败");
    }
  };
  return createPortal(
    <div className="scrim race-scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="race-drawer" role="dialog" aria-modal="true" aria-label="改动对比">
        <div className="race-drawer-h">
          <b>改动对比</b>
          <span className="muted small">均相对基线 {group.base_ref ? `${group.base_ref}@` : ""}{group.base_commit?.slice(0, 8)}</span>
          <button type="button" className="btn icon ghost" aria-label="关闭" onClick={onClose}><Icon name="x" /></button>
        </div>
        <div className="race-drawer-b">
          <div className="race-files" role="listbox" aria-label="改动文件">
            {!!rows?.length && <h4>改动文件（{rows.length}）</h4>}
            {error ? <p className="muted small pad">读取改动失败：{error}</p> : !rows ? <p className="muted small pad"><span className="spin" /> 正在读取…</p> : !rows.length ? <p className="muted small pad">各路都没有文件改动</p> : rows.map((r) => (
              <button key={r.path} type="button" role="option" aria-selected={r.path === path} className="race-file" title={r.path} onClick={() => setPath(r.path)}>
                <span className="race-file-p"><bdi>{r.path}</bdi></span>
                <span className="race-file-n">{r.cells.map((c) => <i key={c.ordinal} title={`#${c.ordinal}：+${c.additions} −${c.deletions}`}>{c.ordinal}</i>)}</span>
              </button>
            ))}
          </div>
          <div className="race-pair">
            {([0, 1] as const).map((side) => {
              const e = at(pair[side]);
              const other = at(pair[1 - side]);
              if (!e) return null;
              const cell = row?.cells.find((c) => c.ordinal === e.ordinal);
              const mark = `${e.additions}/${e.deletions}/${e.changed_files}/${rev}`;
              return (
                <section key={side} className="race-side" aria-label={laneLabel(e, name(e))}>
                  <header>
                    <Select label={side ? "右侧方案" : "左侧方案"} value={String(e.ordinal)} onChange={(v) => set(side, Number(v))} options={entries.map((x) => ({ value: String(x.ordinal), label: laneLabel(x, name(x)) }))} />
                    <LaneFacts e={e} now={0} />
                    {open && <button type="button" className="btn small" disabled={e.busy} title={e.busy ? "运行中，停下后可选" : undefined} onClick={() => onPick(e)}>选定 #{e.ordinal}…</button>}
                    {!open && <span className="muted small">{entryState(e).text}</span>}
                  </header>
                  <div className="race-diff">
                    {cell?.binary ? <p className="muted pad">二进制文件，无法逐行对比</p> : cell && path ? <LaneDiff raceId={group.id} taskId={e.task_id} path={path} mark={mark} /> : <p className="muted pad">{path ? "这路没有改动此文件" : ""}</p>}
                  </div>
                  {open && cell && other?.cwd_exists && !other.busy && <footer><button type="button" className="btn small" onClick={() => void take(e, other)}>带入 #{other.ordinal}…</button></footer>}
                </section>
              );
            })}
          </div>
        </div>
      </div>
    </div>,
    document.body,
  );
}

function LaneDiff({ raceId, taskId, path, mark }: { raceId: string; taskId: string; path: string; mark: string }) {
  const key = `${taskId}|${path}`;
  const [got, setGot] = useState<{ key: string; diff?: string; error?: string }>();
  useEffect(() => {
    let alive = true;
    api.raceFileDiff(raceId, taskId, path).then((diff) => alive && setGot({ key, diff }), (e) => alive && setGot({ key, error: errText(e) }));
    return () => { alive = false; };
  }, [raceId, key, mark]);
  const view = useMemo(() => (got?.diff !== undefined ? <DiffView diff={got.diff} /> : null), [got]);
  if (got?.key !== key) return <p className="muted small pad"><span className="spin" /> 正在读取…</p>;
  return got.error ? <p className="muted small pad">读取失败：{got.error}</p> : view;
}
