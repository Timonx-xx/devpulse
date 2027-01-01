import { useEffect, useRef, useState } from "react";
import { agentDisplayName } from "../agent";
import { api, errText, type RaceEntryScorecard, type RaceGroupDetail, type TaskDetail } from "../api";
import { cleanupLosers, entryState, raceOpen, settleRace, showLane } from "../race";
import { taskIdsOf } from "../splitLayout";
import { actions, toast, toastError, useStore } from "../store";
import { clock, useNow } from "../time";
import { AgentMark } from "./AgentMark";
import { CommitDialog } from "./CommitDialog";
import { Icon } from "./Icon";
import { formatTokenBrief } from "./KbContextBill";
import { Menu, MenuItem } from "./Menu";
import { useMergeGate } from "./MergeGate";
import { confirmDialog, promptDialog } from "./Modals";
import { RaceDiffDrawer } from "./RaceDiffDrawer";

/** 一场赛马的实时成绩：参赛任务有变化时刷新，运行中定期补一次。 */
export function useRace(raceId: string) {
  const [detail, setDetail] = useState<RaceGroupDetail | null>(null);
  const tick = useStore((s) => s.raceTick?.[raceId] ?? 0);
  const stamp = useStore((s) => s.tasks.filter((t) => s.races?.[t.id]?.race_id === raceId).map((t) => `${t.status}${t.updated_at}`).join());
  const running = !!detail?.entries.some((e) => e.busy);
  const load = useRef(async () => {});
  load.current = async () => {
    const d = await api.raceDetail(raceId).catch(() => null);
    if (d && d.group.id === raceId) setDetail(d);
  };
  useEffect(() => {
    const t = setTimeout(() => void load.current(), 200);
    return () => clearTimeout(t);
  }, [raceId, tick, stamp]);
  useEffect(() => {
    if (!running) return;
    const t = setInterval(() => void load.current(), 8000);
    return () => clearInterval(t);
  }, [raceId, running]);
  return { detail: detail?.group.id === raceId ? detail : null, reload: () => load.current() };
}

/** 分屏顶部的赛马栏；屏上已没有参赛任务时不显示。 */
export function RaceArena() {
  const raceId = useStore((s) => (s.split?.raceId && taskIdsOf(s.split).some((id) => s.races?.[id]?.race_id === s.split!.raceId && s.races[id].status !== "abandoned") ? s.split.raceId : null));
  return raceId ? <RaceArenaBar key={raceId} raceId={raceId} /> : null;
}

export const laneLabel = (e: RaceEntryScorecard, name: string) => `#${e.ordinal} ${name}`;

/** 每路的可核对事实，不打分、不推荐。 */
export function LaneFacts({ e, now }: { e: RaceEntryScorecard; now: number }) {
  const ms = e.elapsed_ms + (e.running_since ? Math.max(0, now - e.running_since) : 0);
  const tests = e.test_passed + e.test_failed;
  return (
    <span className="race-facts">
      {ms > 0 && <time>{clock(ms)}</time>}
      {e.total_tokens > 0 && <span className="race-tok" title={`${e.total_tokens.toLocaleString()} Token`}>{formatTokenBrief(e.total_tokens)}</span>}
      {e.changed_files > 0 && <span className="race-diffn" title={`${e.changed_files} 个文件`}><b className="add">+{e.additions}</b> <b className="del">−{e.deletions}</b></span>}
      {tests > 0 && <span className={e.test_failed ? "bad" : "ok"} title="按测试命令最近一次的退出结果统计">{e.test_passed}/{tests} 通过</span>}
      {e.drift_status === "drifted" && <span className="bad">偏离需求</span>}
    </span>
  );
}

export function RaceArenaBar({ raceId }: { raceId: string }) {
  const { detail, reload } = useRace(raceId);
  const agents = useStore((s) => s.agents);
  const shown = useStore((s) => taskIdsOf(s.split).join());
  const focused = useStore((s) => (s.view.kind === "task" ? s.view.id : null));
  const now = useNow(!!detail?.entries.some((e) => e.busy));
  const [menu, setMenu] = useState<"pick" | "more" | null>(null);
  const [diff, setDiff] = useState(false);
  const [picking, setPicking] = useState<RaceEntryScorecard | null>(null);
  const [acting, setActing] = useState(false);
  const pickRef = useRef<HTMLButtonElement>(null);
  const moreRef = useRef<HTMLButtonElement>(null);
  if (!detail) return <div className="race-bar" aria-busy="true"><Icon name="flag" size={14} /><span className="muted small">读取赛马…</span></div>;
  const { group, entries } = detail;
  const open = raceOpen(group.status);
  const name = (e: RaceEntryScorecard) => agentDisplayName(e.engine, agents);
  const losers = entries.filter((e) => e.disposition === "discarded" && !e.archived).length;
  const run = async (what: string, f: () => Promise<unknown>) => {
    setMenu(null);
    setActing(true);
    try { await f(); } catch (e) { toastError(e, what); } finally { setActing(false); }
    await actions.refreshRaces();
    void reload();
  };
  const broadcast = async () => {
    setMenu(null);
    const text = (await promptDialog("向全部参赛方案补充说明", "", { okText: "发送", multiline: true, body: <p>空闲的方案会继续执行；运行中的 Codex 会即时收到，其他 Agent 需要等本轮结束。</p> }))?.trim();
    if (!text) return;
    const res = await Promise.all(entries.map((e) => api.dispatch(e.task_id, text).then(() => null, (err) => `#${e.ordinal} ${errText(err)}`)));
    const bad = res.filter(Boolean);
    if (bad.length) toast(`${bad.length} 路未收到`, bad.join("；"), "warn");
    else toast(`已发送给 ${entries.length} 路`, undefined, "success");
    void reload();
  };
  const undo = async () => {
    const merged = group.status === "merged";
    const ok = await confirmDialog(
      merged ? "撤销合并并重新选优？" : "重新选优？",
      <p>{merged ? <>{group.target_branch ?? "目标分支"} 会回到合并前，</> : null}已归档的方案会从各自分支恢复工作区。</p>,
      { okText: merged ? "撤销合并" : "重新选优", danger: merged },
    );
    if (!ok) return;
    await run("撤销失败", async () => {
      const r = await api.raceUndoMerge(raceId);
      toast("已重新开放选优", r.warnings.length ? r.warnings.join("；") : r.message, r.warnings.length ? "warn" : "success");
    });
  };
  const abandon = async () => {
    setMenu(null);
    if (await confirmDialog("结束赛马但不选优？", <p>所有方案都会保留，恢复为各自独立的普通任务。</p>, { okText: "结束赛马" })) await run("结束赛马失败", () => api.raceAbandon(raceId));
  };
  return (
    <div className="race-bar" role="group" aria-label={`同题赛马：${group.title}`} data-testid="race-bar">
      <div className="race-main">
      <div className="race-title" title={group.prompt}>
        <b>赛马：{group.title}</b><small>{group.status === "all_failed" && <span className="race-failed">全部失败，可在各路点「重试」 · </span>}{group.base_commit ? `基线 ${group.base_ref ? `${group.base_ref}@` : ""}${group.base_commit.slice(0, 8)} · ${entries.length} 路隔离 worktree` : `${entries.length} 路各自作答`}</small>
      </div>
      <div className="race-cards">
        {entries.map((e) => {
          const st = entryState(e);
          return (
            <button key={e.task_id} type="button" className={"race-card" + (focused === e.task_id ? " cur" : "") + (shown.includes(e.task_id) ? " on" : " off") + (e.disposition === "discarded" ? " out" : "")}
              aria-pressed={focused === e.task_id} aria-label={`${laneLabel(e, name(e))}，${st.text}`} title={[laneLabel(e, name(e)), e.model, st.text, e.total_tokens > 0 && `${e.total_tokens.toLocaleString()} Token`, shown.includes(e.task_id) ? "点击聚焦此格" : "点击切入当前格"].filter(Boolean).join(" · ")} onClick={() => showLane(e.task_id)}>
              {st.tone === "ok" ? <Icon name="check" size={12} className="race-ok" /> : st.tone === "run" ? <span className="run-dots" aria-hidden="true"><i /><i /><i /></span> : <i className={"race-dot " + st.tone} />}
              <AgentMark engine={e.engine} />
              <b className="race-card-n">#{e.ordinal}</b>
              {(st.tone === "bad" || e.disposition === "winner") && <em className={st.tone}>{st.text}</em>}
              <LaneFacts e={e} now={now} />
            </button>
          );
        })}
      </div>
      </div>
      <div className="race-acts">
        {group.base_commit && <button type="button" className="btn small" onClick={() => setDiff(true)}>改动对比</button>}
        {open && <button ref={pickRef} type="button" className={"btn small" + (group.status === "all_failed" ? "" : " primary")} disabled={acting} aria-haspopup="menu" aria-expanded={menu === "pick"} onClick={() => setMenu("pick")}>选定方案…<Icon name="chevronDown" size={12} /></button>}
        {!open && losers > 0 && <button type="button" className="btn small" disabled={acting} onClick={() => void run("清理失败", () => cleanupLosers(raceId, losers))}>清理落选方案…</button>}
        {!open && <button type="button" className="btn small" disabled={acting} onClick={() => void undo()}>{group.status === "merged" ? "撤销合并…" : "重新选优…"}</button>}
        {open && <button ref={moreRef} type="button" className="btn icon ghost" title="更多赛马操作" aria-label="更多赛马操作" aria-haspopup="menu" aria-expanded={menu === "more"} onClick={() => setMenu("more")}><Icon name="more" size={15} /></button>}
      </div>
      {menu === "pick" && (
        <Menu anchor={{ el: pickRef.current!, align: "right" }} onClose={() => setMenu(null)}>
          <div className="menu-caption">选定后可清理其余方案</div>
          {entries.map((e) => (
            <button key={e.task_id} type="button" role="menuitem" disabled={e.busy} onClick={() => { setMenu(null); setPicking(e); }}>
              <AgentMark engine={e.engine} /><span>{laneLabel(e, name(e))}<small>{e.busy ? "运行中，停下后可选" : e.changed_files ? `合并 ${e.changed_files} 个文件的改动` : "没有文件改动，仅选定"}</small></span>
            </button>
          ))}
        </Menu>
      )}
      {menu === "more" && (
        <Menu anchor={{ el: moreRef.current!, align: "right" }} onClose={() => setMenu(null)}>
          <MenuItem icon="chat" onClick={() => void broadcast()}>向全部方案补充说明…</MenuItem>
          <MenuItem icon="x" onClick={() => void abandon()}>结束赛马，不选优…</MenuItem>
        </Menu>
      )}
      {diff && <RaceDiffDrawer detail={detail} onPick={(e) => { setDiff(false); setPicking(e); }} onChanged={() => void reload()} onClose={() => setDiff(false)} />}
      {picking && <RacePick raceId={raceId} entry={picking} onDone={() => { setPicking(null); void reload(); }} />}
    </div>
  );
}

/** 选定胜者：先提交未提交的改动，再走合并前检查与合并；没有改动时只记录结果。 */
function RacePick({ raceId, entry, onDone }: { raceId: string; entry: RaceEntryScorecard; onDone: () => void }) {
  const [step, setStep] = useState<"commit" | "merge" | null>(null);
  const [task, setTask] = useState<TaskDetail | null>(null);
  const begun = useRef(false);
  useEffect(() => {
    if (begun.current) return;
    begun.current = true;
    void (async () => {
      try {
        // 展示的成绩可能已过时，动手前重新核对
        const now = (await api.raceDetail(raceId)).entries.find((e) => e.task_id === entry.task_id);
        if (!now || now.busy) { toast("这路还在运行", "等它停下后再选定", "warn"); return onDone(); }
        const d = await api.taskDetail(entry.task_id);
        if (now.branch && d.task.project_id && now.changed_files > 0) {
          setTask(d);
          return setStep(now.dirty_count > 0 ? "commit" : "merge");
        }
        if (await confirmDialog(`选定 #${entry.ordinal}？`, <p>这路没有可合并的改动，只记录选择结果。</p>, { okText: "选定" })) await settleRace(raceId, entry.task_id, { target: null, undoRef: null });
        onDone();
      } catch (e) {
        toastError(e, "选定方案失败");
        onDone();
      }
    })();
  }, []);
  if (!task || !step) return null;
  if (step === "merge") return <AutoMerge detail={task} onDone={onDone} />;
  return (
    <CommitDialog
      target={`task:${task.task.id}`}
      taskTitle={task.task.title}
      onClose={async () => {
        const left = await api.raceDetail(raceId).then((d) => d.entries.find((e) => e.task_id === entry.task_id)?.dirty_count ?? 1, () => 1);
        if (left > 0) onDone();
        else setStep("merge");
      }}
    />
  );
}

function AutoMerge({ detail, onDone }: { detail: TaskDetail; onDone: () => void }) {
  const gate = useMergeGate(detail);
  const [asked, setAsked] = useState(false);
  const begun = useRef(false);
  useEffect(() => {
    if (begun.current) return;
    begun.current = true;
    void gate.open().finally(() => setAsked(true));
  }, []);
  const idle = asked && !gate.dialog;
  useEffect(() => { if (idle) onDone(); }, [idle]);
  return <>{gate.dialog}</>;
}
