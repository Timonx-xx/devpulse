import { useEffect, useRef, useState, type ReactNode } from "react";
import { agentDisplayName } from "../agent";
import { api, type HandoffPacket, type NewRelayLeg, type RelayDecision, type RelayLeg, type RelayRole, type RelayView } from "../api";
import { syncCompletedTurnToCapsule } from "../capsuleAutoSync";
import type { ModelChoice } from "../modelChoice";
import { AC_LABEL, emptyPacket, legStatus, linesOf, parseRelay, draftOf, draftProblem, planOf, READ_LABEL, relayOpen, ROLE_LABEL, type RelayDraft } from "../relay";
import { getState, toast, toastError, useStore } from "../store";
import { AgentMark } from "./AgentMark";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";
import { useMention } from "./MentionInput";
import { confirmDialog } from "./Modals";
import { AgentPicker, ModelPicker } from "./ModelPicker";
import { Lines, RelayPlanEditor } from "./RelayPlanEditor";

/** 任务的接力状态；没有接力时为 null。`stamp` 变化（改动、回合结束）时重新读取。 */
export function useRelay(taskId: string, on: boolean, stamp: string): [RelayView | null, (v: RelayView) => void] {
  const tick = useStore((s) => s.relayTick?.[taskId] ?? 0);
  const [got, setGot] = useState<{ id: string; view: RelayView | null }>();
  useEffect(() => {
    if (!on || !api.relayView) return;
    let alive = true;
    Promise.resolve(api.relayView(taskId)).then((view) => { if (alive) setGot({ id: taskId, view: view?.chain ? view : null }); }).catch(() => {});
    return () => { alive = false; };
  }, [taskId, on, tick, stamp]);
  return [got?.id === taskId ? got.view : null, (view) => setGot({ id: taskId, view })];
}

export function RelayChip({ view, onClick }: { view: RelayView | null; onClick: () => void }) {
  const leg = view && relayOpen(view.chain.status) ? view.chain.legs.find((l) => l.ordinal === view.chain.current) : null;
  if (!view || !leg) return null;
  return (
    <button type="button" className="btn small ghost race-chip" title="查看接力进度与确认卡" onClick={onClick}>
      <Icon name="swap" size={13} />接力 {leg.ordinal}/{view.chain.legs.length}<span className="race-chip-t">{view.busy ? "处理中" : legStatus(leg).text}</span>
    </button>
  );
}

export function RelayCard({ taskId, view, onView, onShowChanges }: { taskId: string; view: RelayView; onView: (v: RelayView) => void; onShowChanges: () => void }) {
  const { chain } = view;
  const agents = useStore((s) => s.agents);
  const [picked, setPicked] = useState<number | null>(null);
  useEffect(() => setPicked(null), [chain.id, chain.current, chain.status]);
  const open = relayOpen(chain.status);
  const current = chain.legs.find((l) => l.ordinal === chain.current)!;
  const shown = chain.legs.find((l) => l.ordinal === (picked ?? chain.current)) ?? current;
  if (!current) return null;
  const last = chain.rollbacks.findLast((r) => !r.undone);
  return (
    <section className="relay-card" data-testid="relay-card" aria-label="接力">
      <div className="relay-h">
        <b>接力</b>
        <ol>
          {chain.legs.map((l) => (
            <li key={l.ordinal}>
              <button type="button" aria-pressed={l.ordinal === shown.ordinal} className={l.ordinal === shown.ordinal ? "on" : ""} onClick={() => setPicked(l.ordinal)}
                title={`第 ${l.ordinal} 棒 · ${ROLE_LABEL[l.role]} · ${legStatus(l).text}`}>
                <span className={`race-dot ${legStatus(l).tone}`} /><AgentMark engine={l.engine} />{ROLE_LABEL[l.role]}<small>{agentDisplayName(l.engine, agents)}</small>
              </button>
            </li>
          ))}
        </ol>
        <span className="relay-st">{chain.status === "done" ? "已完成" : chain.status === "ended" ? "已结束" : view.verifying ? "正在验证" : view.busy ? "处理中" : legStatus(current).text}</span>
      </div>
      {shown !== current ? <div className="relay-b"><Handoff leg={shown} chain={chain} /></div>
        : !open ? (picked ? <div className="relay-b"><Handoff leg={shown} chain={chain} /></div> : null)
          : <Confirm key={`${chain.id}:${current.ordinal}:${current.attempt}:${current.status}:${current.ended_at}`} {...{ taskId, view, onView, onShowChanges, leg: current }} undo={last} />}
    </section>
  );
}

function Block({ title, children, extra }: { title: string; children: ReactNode; extra?: ReactNode }) {
  return <div className="relay-sec"><h4>{title}{extra}</h4>{children}</div>;
}
const Items = ({ list }: { list: ReactNode[] }) => <ul>{list.map((x, i) => <li key={i}>{x}</li>)}</ul>;

/** 前棒交接内容与核对结果（只读）。 */
function Handoff({ leg, chain, bare }: { leg: RelayLeg; chain: RelayView["chain"]; bare?: boolean }) {
  const p = leg.packet, c = leg.checks;
  const ref = (path: string, source: string) => c?.refs.find((r) => r.source === source && (r.path === path || path.startsWith(`${r.path}:`) || path.endsWith(`/${r.path}`)));
  const tag = (path: string | null, source: string) => {
    const r = path ? ref(path, source) : undefined;
    return r && <em className={r.exists ? "" : "bad"}>{r.exists ? (source === "evidence" ? (r.changed ? "本次改动" : "未改动的代码") : READ_LABEL[r.read]) : "文件不存在"}</em>;
  };
  if (!p && !leg.output && leg.status === "pending") return <p className="muted">这一棒还没有开始。</p>;
  return (
    <>
      {leg.instruction && <Block title="对本棒的要求"><p>{leg.instruction}</p></Block>}
      {!bare && p && <Block title="结论"><p>{p.summary}</p></Block>}
      {!bare && !!p?.steps.length && <Block title={leg.role === "review" ? "需要返工" : "步骤"}><Items list={p.steps} /></Block>}
      {!!p?.acceptance.length && <Block title={leg.role === "review" ? "逐条核对" : "验收自评"}>
        <Items list={p.acceptance.map((a) => <><b className={a.status === "met" ? "ok" : a.status === "not_met" ? "bad" : ""}>{AC_LABEL[a.status] ?? AC_LABEL.unknown}</b> {chain.spec.criteria.find((x) => x.id === a.id)?.text ?? a.id} {a.evidence && <code>{a.evidence}</code>} {tag(a.evidence, "evidence")}</>)} />
      </Block>}
      {!!c?.missing_criteria.length && <p className="bad">没有交代的验收标准：{c.missing_criteria.map((id) => chain.spec.criteria.find((x) => x.id === id)?.text ?? id).join("；")}</p>}
      {!!p?.questions.length && <Block title="需要你决定"><Items list={p.questions} /></Block>}
      {!!p?.must_read.length && <Block title="必读代码（内容直接附给下一棒）">
        <Items list={p.must_read.map((f) => <><code>{f.path}{f.lines ? `:${f.lines}` : ""}</code> {f.why} {tag(f.path, "must_read")}</>)} />
      </Block>}
      {!!p?.inferences.length && <Block title="未完全核实的判断"><Items list={p.inferences.map((f) => <>{f.claim} {f.path && <code>{f.path}</code>} {tag(f.path, "inference")}</>)} /></Block>}
      {!!p?.ruled_out.length && <Block title="已排除的做法"><Items list={p.ruled_out.map((r) => `${r.what}：${r.why}`)} /></Block>}
      {!!p?.risks.length && <Block title="风险"><Items list={p.risks} /></Block>}
      {!!leg.note && <Block title="你确认时的补充"><p>{leg.note}</p></Block>}
      {!p && leg.output && <Block title="答复原文"><div className="relay-out"><Markdown text={leg.output} /></div></Block>}
    </>
  );
}

function Verify({ view, act, commands }: { view: RelayView; act: (f: () => Promise<RelayView>, fail: string) => void; commands: string[] }) {
  const run = view.chain.verify, id = view.chain.task_id;
  if (!run && !commands.length) return null;
  const failed = run?.results.filter((r) => r.exit_code !== 0) ?? [];
  return (
    <Block title="验证" extra={view.verifying
      ? <button type="button" className="link" onClick={() => void api.relayStopVerify(id).catch(toastError)}>停止</button>
      : <button type="button" className="link" disabled={view.busy || !commands.length} onClick={() => act(() => api.relayVerify(id, commands), "运行验证失败")}>{run ? "重新运行" : "现在运行"}</button>}>
      {view.verifying ? <p><span className="spin" />正在运行验证命令…</p> : !run ? <p className="muted">交给检查棒之前会自动运行。</p> : (
        <>
          <p className={view.verify_fresh ? (failed.length ? "bad" : "ok") : "muted"}>
            {view.verify_fresh ? (failed.length ? `${failed.length} 条未通过` : "全部通过，结果对应当前内容") : "结果已过期：运行之后内容又有变化"}
          </p>
          <Items list={run.results.map((r) => <><code>{r.command}</code> {r.exit_code === null ? r.note ?? "没有结果" : r.exit_code === 0 ? "通过" : `退出码 ${r.exit_code}`}{r.exit_code !== 0 && r.output && <details><summary>输出</summary><pre>{r.output}</pre></details>}</>)} />
          {!!run.mutated.length && <p className="bad">验证命令改动了文件：{run.mutated.join("、")}</p>}
        </>
      )}
    </Block>
  );
}

const short = (list: string[]) => list.slice(0, 5).join("、") + (list.length > 5 ? ` 等 ${list.length} 个文件` : "");

function Confirm({ taskId, view, onView, onShowChanges, leg, undo }: {
  taskId: string; view: RelayView; onView: (v: RelayView) => void; onShowChanges: () => void; leg: RelayLeg; undo?: RelayView["chain"]["rollbacks"][number];
}) {
  const { chain, busy } = view;
  const agents = useStore((s) => s.agents);
  const next = chain.legs.find((l) => l.ordinal === leg.ordinal + 1);
  const p = leg.packet, c = leg.checks;
  const start = { summary: p?.summary ?? "", steps: p?.steps.join("\n") ?? "", criteria: chain.spec.criteria.map((x) => x.text).join("\n"), verify: chain.spec.verify_commands.join("\n") };
  const [form, setForm] = useState(start);
  const [note, setNote] = useState("");
  const [accept, setAccept] = useState(false);
  const [more, setMore] = useState(false);
  const [sending, setSending] = useState(false);
  const target = leg.status === "awaiting" ? next : leg;
  const [who, setWho] = useState<{ engine: string; choice: ModelChoice }>({ engine: target?.engine ?? "", choice: { model: target?.model ?? null, effort: target?.effort ?? null } });
  const off = busy || sending;
  const name = (l: { role: RelayRole; engine: string }) => `${ROLE_LABEL[l.role]} · ${agentDisplayName(l.engine, agents)}`;

  const act = async (f: () => Promise<RelayView>, fail: string) => {
    setSending(true);
    try { const v = await f(); onView(v); return v; }
    catch (e) { toastError(e, fail); return null; }
    finally { setSending(false); }
  };
  const run = (mode: "start" | "continue" | "redo") => act(() => api.relayRun(taskId, mode, { engine: who.engine, ...{ model: who.choice.model, effort: who.choice.effort } }), "启动失败");
  const picker = (label: string) => (
    <span className="relay-who">{label}
      <AgentPicker localOnly value={who.engine} onChange={(engine) => setWho({ engine, choice: { model: null, effort: null } })} />
      <ModelPicker agentId={who.engine} value={who.choice} onChange={(choice) => setWho({ ...who, choice })} />
    </span>
  );
  const rollback = async (ordinal: number, onlyViolations = false) => {
    if (!onlyViolations) {
      const ok = await confirmDialog(`回到第 ${ordinal} 棒开始前？`, <>
        <p>第 {ordinal} 棒开始以来的改动会撤下，包括未提交与新建的文件。动手前先保存当前内容，可以撤销。</p>
        {view.in_place && <p>这个任务直接修改原目录，你在此期间自己做的改动也会一起撤下。</p>}
        <p className="muted">被 Git 忽略的文件（如依赖、构建产物、.env）不在快照里，保持不动。</p>
      </>, { okText: "回退" });
      if (!ok) return;
    }
    await act(() => api.relayRollback(taskId, ordinal, onlyViolations), "回退失败");
  };
  const redo = async () => {
    if (await confirmDialog("重做这一棒？", <p>先保存当前内容，再回到本棒开始前重新运行，并告诉它上次为什么作废。</p>, { okText: "重做" })) await run("redo");
  };
  const end = async () => {
    if (!(await confirmDialog("结束接力？", <p>剩余各棒不再运行，文件保持现状，任务可以照常继续对话。</p>, { okText: "结束接力" }))) return;
    await act(() => api.relayEnd(taskId), "结束接力失败");
  };
  const confirm = async (append: NewRelayLeg[] = []) => {
    const d: RelayDecision = { ordinal: leg.ordinal, note, accept_violations: accept };
    if (form.summary !== start.summary || form.steps !== start.steps) d.packet = { ...(p ?? emptyPacket), summary: form.summary.trim(), steps: linesOf(form.steps) } satisfies HandoffPacket;
    if (form.criteria !== start.criteria) d.criteria = linesOf(form.criteria);
    if (form.verify !== start.verify) d.verify_commands = linesOf(form.verify);
    if (append.length) d.append = append;
    else if (next && (who.engine !== next.engine || who.choice.model !== next.model || who.choice.effort !== next.effort)) d.next = { role: next.role, engine: who.engine, model: who.choice.model, effort: who.choice.effort, instruction: next.instruction };
    const v = await act(() => api.relayConfirm(taskId, d), "确认失败");
    if (v?.chain.status !== "done") return;
    toast("接力已完成", undefined, "success", taskId);
    // 中途各棒不回写胶囊，全部完成后写最后一次
    const detail = await api.taskDetail(taskId).catch(() => null), turn = detail?.turns.filter((t) => t.status === "completed").at(-1);
    if (detail && turn) void syncCompletedTurnToCapsule(taskId, { ...turn }, relayAsResult(detail, turn.id), { onToast: (t, b, l) => toast(t, b, l, taskId) });
  };
  const undoBar = undo && (
    <p className="relay-undo">{undo.partial ? "已还原越界文件" : `已回退到第 ${undo.ordinal} 棒开始前`}。
      <button type="button" className="link" disabled={off} onClick={() => void act(() => api.relayUndoRollback(taskId), "撤销回退失败")}>撤销回退</button>
    </p>
  );

  if (view.busy || leg.status === "running") {
    return (
      <div className="relay-b">
        {view.verifying ? <Verify view={view} act={act} commands={chain.spec.verify_commands} />
          : <p className="muted"><span className="spin" />{leg.status === "running" ? `第 ${leg.ordinal} 棒正在运行，结束后在这里确认。` : "正在准备：保存快照并整理交接内容…"}</p>}
      </div>
    );
  }
  if (leg.status === "pending" || !leg.before) {
    return (
      <div className="relay-b">
        {leg.failure && <p className="bad">没能启动：{leg.failure}</p>}
        {undoBar}
        <Verify view={view} act={act} commands={chain.spec.verify_commands} />
        <div className="relay-acts">
          {picker(`第 ${leg.ordinal} 棒 · ${ROLE_LABEL[leg.role]}`)}
          <button type="button" className="btn small ghost" disabled={off} onClick={() => void end()}>结束接力</button>
          <button type="button" className="btn small primary" disabled={off || !who.engine} onClick={() => void run("start")}>开始第 {leg.ordinal} 棒</button>
        </div>
      </div>
    );
  }

  const bad = !!c?.violations.length || !!c?.snapshot_error;
  const violated = c?.violations.filter((v) => v.path) ?? [];
  const problems = (
    <>
      {bad && (
        <div className="relay-warn" role="alert">
          <b>{c!.snapshot_error ? "未能核对本棒的改动" : `有 ${c!.violations.length} 处越界改动`}</b>
          {c!.snapshot_error ? <p>{c!.snapshot_error}</p> : <Items list={c!.violations.slice(0, 20).map((v) => <>{v.path && <code>{v.path}</code>} {v.reason}</>)} />}
          <div className="relay-acts">
            {leg.status === "awaiting" && <label><input type="checkbox" checked={accept} onChange={(e) => setAccept(e.target.checked)} />接受并继续</label>}
            {!!violated.length && <button type="button" className="btn small" disabled={off} onClick={() => void rollback(leg.ordinal, true)}>还原这些文件</button>}
          </div>
        </div>
      )}
      {undoBar}
      {!!view.drifted.length && <p className="muted">本棒结束后又有改动：{short(view.drifted)}。下一棒会得知这些文件被改过。</p>}
      {!!c?.changed.length && <p>本棒改动了 {c.changed.length} 个文件：{short(c.changed.map((f) => f.path))} <button type="button" className="link" onClick={onShowChanges}>查看改动</button></p>}
    </>
  );

  if (leg.status === "interrupted") {
    return (
      <div className="relay-b">
        <div className="relay-warn"><b>{leg.failure_kind === "quota_exhausted" ? "额度耗尽，现场已保留" : "本棒中断，现场已保留"}</b><p>{leg.failure}</p></div>
        {problems}
        <div className="relay-acts">
          {picker("由谁继续")}
          <button type="button" className="btn small ghost" disabled={off} onClick={() => void end()}>结束接力</button>
          <button type="button" className="btn small" disabled={off || !who.engine} onClick={() => void redo()}>回到棒前重做</button>
          <button type="button" className="btn small primary" disabled={off || !who.engine} onClick={() => void run("continue")}>接着做</button>
        </div>
      </div>
    );
  }

  const rework = p?.verdict === "rework";
  const lastOf = (role: RelayRole) => chain.legs.findLast((l) => l.role === role && l.ordinal <= leg.ordinal);
  const fix = lastOf("execute");
  const again = (l: RelayLeg): NewRelayLeg => ({ role: l.role, engine: l.engine, model: l.model, effort: l.effort, instruction: "" });
  const empty = !form.summary.trim() && !leg.output.trim() && !note.trim();
  const blocked = off || (bad && !accept) || empty;
  const adopt = (key: "criteria" | "verify", list: string[] | undefined) => {
    const fresh = (list ?? []).filter((x) => !linesOf(form[key]).includes(x));
    return fresh.length > 0 && <button type="button" className="link" onClick={(e) => { e.preventDefault(); setForm({ ...form, [key]: [...linesOf(form[key]), ...fresh].join("\n") }); }}>采用建议的 {fresh.length} 条</button>;
  };
  return (
    <div className="relay-b">
      {p?.blocked && <div className="relay-warn" role="alert"><b>执行棒停下了：方案与源码不符</b><p>{p.blocked}</p></div>}
      {rework && <div className="relay-warn"><b>检查未通过，建议返工</b></div>}
      {!p && <div className="relay-warn"><b>{leg.output ? "没有给出合格的交接内容" : "本棒没有任何产出"}</b><p>{leg.output ? `${leg.packet_error ?? ""}。下一棒会直接收到答复原文；也可以在下方输入框让它补上。` : "请重做或换 Agent，也可以写明补充说明后继续。"}</p></div>}
      {problems}
      {p && <Lines label={leg.role === "review" ? "检查结论" : "结论"} value={form.summary} onChange={(summary) => setForm({ ...form, summary })} />}
      {(p?.steps.length || form.steps) ? <Lines label={leg.role === "review" ? "需要返工" : "步骤"} note="每行一条，可直接修改" value={form.steps} onChange={(steps) => setForm({ ...form, steps })} /> : null}
      <Handoff leg={leg} chain={chain} bare />
      <Verify view={view} act={act} commands={linesOf(form.verify)} />
      {(next || rework) && (
        <>
          <button type="button" className="link relay-more" aria-expanded={more} onClick={() => setMore(!more)}>
            {more ? "收起验收标准与验证命令" : `验收标准 ${linesOf(form.criteria).length} 条 · 验证命令 ${linesOf(form.verify).length} 条${(p?.proposed_criteria.length || p?.proposed_verify.length) ? " · 有建议" : ""}`}
          </button>
          {more && <div className="relay-grid">
            <Lines label="验收标准" value={form.criteria} action={adopt("criteria", p?.proposed_criteria)} onChange={(criteria) => setForm({ ...form, criteria })} />
            <Lines label="验证命令" mono value={form.verify} action={adopt("verify", p?.proposed_verify)} onChange={(verify) => setForm({ ...form, verify })} />
          </div>}
          <Lines label="给下一棒的补充" note="优先级高于前棒的内容" value={note} onChange={setNote} />
        </>
      )}
      <div className="relay-acts">
        {next && !rework && picker("下一棒")}
        <button type="button" className="btn small ghost" disabled={off} onClick={() => void end()}>结束接力</button>
        {!leg.role.startsWith("review") && <button type="button" className="btn small ghost" disabled={off} onClick={() => void rollback(leg.ordinal)}>回退</button>}
        <button type="button" className="btn small" disabled={off} onClick={() => void redo()}>重做本棒</button>
        {rework && fix && <button type="button" className="btn small" disabled={blocked} onClick={() => void confirm()}>{next ? "不返工，继续" : "不返工，完成"}</button>}
        {rework && fix
          ? <button type="button" className="btn small primary" disabled={blocked} title={`追加 ${name(fix)} 与 ${name(leg)}`} onClick={() => void confirm([again(fix), again(leg)])}>返工并复查</button>
          : <button type="button" className="btn small primary" disabled={blocked || (!!next && !who.engine)} onClick={() => void confirm()}>{next ? `确认，交给第 ${next.ordinal} 棒` : "确认并完成"}</button>}
      </div>
    </div>
  );
}

/** 最后一棒多为只读检查；整条接力完成时按正式结果回写，而不是分析评论。 */
function relayAsResult(detail: NonNullable<Awaited<ReturnType<typeof api.taskDetail>>>, turnId: string) {
  return { ...detail, items: detail.items.filter((i) => !(i.turn_id === turnId && i.kind === "notice" && i.payload?.type === "phase")) };
}

/** 在已有任务上发起接力。 */
export function RelayStartDialog({ taskId, projectId, engine, choice, text, attachments, onClose, onStarted }: {
  taskId: string; projectId: string | null; engine: string; choice: ModelChoice; text: string; attachments: string[]; onClose: () => void; onStarted: (v: RelayView) => void;
}) {
  const ref = useRef<HTMLTextAreaElement>(null);
  const [goal, setGoal] = useState(text);
  const [busy, setBusy] = useState(false);
  const mention = useMention(ref, goal, setGoal);
  const [draft, setDraft] = useState<RelayDraft>(() => draftOf(null, getState().agents ?? [], { engine, choice }));
  const parsed = parseRelay(goal, mention.targets);
  const seeded = useRef(false);
  useEffect(() => {
    // 带着写好的接力打开时立即套用；之后在输入框里改写，离开输入框再套用，不打断输入
    if (!parsed || !mention.targets.length || (seeded.current && document.activeElement === ref.current)) return;
    seeded.current = true;
    setDraft((d) => ({ ...draftOf(parsed, getState().agents ?? [], { engine, choice }), criteria: d.criteria, allowed: d.allowed, forbidden: d.forbidden, verify: d.verify }));
    setGoal(parsed.goal);
  });
  const problem = draftProblem(draft);
  const go = async () => {
    setBusy(true);
    try { onStarted(await api.relayStart(taskId, { text: goal.trim(), attachments }, planOf(draft))); onClose(); }
    catch (e) { toastError(e, "发起接力失败"); }
    finally { setBusy(false); }
  };
  return (
    <Dialog wide title="发起接力" onClose={onClose} actions={<>
      <button type="button" className="btn" onClick={onClose}>取消</button>
      <button type="button" className="btn primary" disabled={busy || !!problem || !goal.trim()} onClick={() => void go()}>{busy ? "启动中…" : "开始第 1 棒"}</button>
    </>}>
      <label className="field"><span>这次要完成什么</span>
        <textarea ref={ref} className="input" rows={3} autoFocus value={goal} placeholder="此前的对话要点会一并带给各棒"
          {...mention.bind} onChange={(e) => { setGoal(e.target.value); mention.changed(e.target); }} onKeyDown={(e) => { mention.onKeyDown(e); }} />
      </label>
      {mention.list}
      <RelayPlanEditor draft={draft} onChange={setDraft} projectId={projectId} blocked={problem} />
    </Dialog>
  );
}
