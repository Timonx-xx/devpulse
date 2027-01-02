import { useEffect, useState } from "react";
import { acceptanceStatus } from "../acceptance";
import { agentDisplayName } from "../agent";
import { api, type AcceptanceDecision, type AcceptanceItem, type AcceptanceItemKind, type AcceptanceView, type NewAcceptanceItem } from "../api";
import { toast, toastError, useStore } from "../store";
import { Icon, type IconName } from "./Icon";
import { Menu, MenuItem } from "./Menu";
import { confirmDialog, promptDialog } from "./Modals";
import { Select } from "./Select";

const KIND: Record<AcceptanceItemKind, string> = { feature: "功能与修复", ui: "界面与体验", platform: "指定平台", git: "提交与合并", release: "安装包与发布", scope: "范围与约束" };
const MARK: Record<AcceptanceItem["standing"], [IconName, string, string]> = {
  pending: ["circle", "mute", "未核验"], gap: ["alert", "warn", "未通过核验"], passed: ["checkCircle", "ok", "已核验"], tested: ["checkCircle", "ok", "你已实测"],
  waived: ["minusCircle", "mute", "免验"], deferred: ["flag", "mute", "已保留为未完成项"], dropped: ["minusCircle", "mute", "不做了"],
};
const isGap = (i: AcceptanceItem) => i.required && (i.standing === "gap" || i.standing === "pending");

/** 任务的核验清单；没有开核验时为 null。 */
export function useAcceptance(taskId: string, on: boolean): [AcceptanceView | null, (v: AcceptanceView) => void] {
  const tick = useStore((s) => s.acceptanceTick?.[taskId] ?? 0);
  const brief = useStore((s) => s.briefs?.[taskId]?.acceptance);
  const [got, setGot] = useState<{ id: string; view: AcceptanceView | null }>();
  const stamp = brief ? `${brief.headline}:${brief.ok}:${brief.stale}` : "";
  useEffect(() => {
    if (!on || !api.acceptanceView) return;
    let alive = true;
    Promise.resolve(api.acceptanceView(taskId)).then((view) => { if (alive) setGot({ id: taskId, view: view?.items ? view : null }); }).catch(() => {});
    return () => { alive = false; };
  }, [taskId, on, tick, stamp]);
  return [got?.id === taskId ? got.view : null, (view) => setGot({ id: taskId, view })];
}

/** 任务页唯一的核验卡：默认折叠成一行，命令与依据点开才看。 */
export function AcceptanceCard({ taskId, view, busy, onView }: { taskId: string; view: AcceptanceView; busy: boolean; onView: (v: AcceptanceView) => void }) {
  const [open, setOpen] = useState(false);
  const [picked, setPicked] = useState<string[]>([]);
  const [shown, setShown] = useState<string | null>(null);
  const [editing, setEditing] = useState<string | null>(null);
  const [adding, setAdding] = useState("");
  const [menu, setMenu] = useState<{ item: AcceptanceItem; el: HTMLElement } | null>(null);
  const [acting, setActing] = useState(false);
  const { items, tally, state } = view;
  useEffect(() => { setPicked([]); setEditing(null); setShown(null); setAdding(""); }, [taskId]);
  // 有未通过项要用户处理时展开一次，其余时候不打扰
  useEffect(() => { if (state === "gap") setOpen(true); else if (state === "passed" || state === "accepted") setOpen(false); }, [taskId, state]);

  const gaps = items.filter(isGap);
  const chosen = gaps.filter((i) => picked.includes(i.id));
  const settled = !busy && state !== "running" && state !== "verifying";
  const tone = state === "gap" || view.stale ? "warn" : acceptanceStatus({ state, stale: view.stale, headline: "", total: 0, ok: 0, gaps: 0 })?.tone ?? "run";
  const act = async (f: () => Promise<AcceptanceView | void>, failed: string) => {
    setActing(true);
    try {
      const v = await f();
      if (v) onView(v);
      setPicked([]);
    } catch (e) {
      toastError(e, failed);
    } finally {
      setActing(false);
    }
  };
  const decide = (list: AcceptanceItem[], d: AcceptanceDecision | null) => act(() => api.acceptanceDecide(taskId, list.map((i) => i.id), d), "保存失败");
  const save = (item: NewAcceptanceItem, id?: string) => act(() => (id ? api.acceptanceEdit(taskId, id, item) : api.acceptanceAdd(taskId, item)), "保存失败").then(() => { setEditing(null); setAdding(""); });
  const listOf = (l: AcceptanceItem[]) => <ul className="acpt-confirm">{l.map((i) => <li key={i.id}>{i.text}</li>)}</ul>;

  const tested = async () => {
    const list = chosen.length ? chosen : gaps;
    if (await confirmDialog("确认已亲自实测？", <><p>以下 {list.length} 条按当前内容记为通过，内容再变需要重新确认。</p>{listOf(list)}</>, { okText: "我已实测" })) await decide(list, "tested");
  };
  const waive = async () => {
    if (await confirmDialog("免验这些条目？", <><p>不显示为通过，并保留在项目的未完成项列表里。</p>{listOf(chosen)}</>, { okText: "免验" })) await decide(chosen, "waived");
  };
  const giveBack = async () => {
    const note = await promptDialog("退回修改", "", { okText: "退回", multiline: true, body: <p>未通过项和原因会一并发给执行者，可以补充哪里不对。</p> });
    if (note !== null) await act(async () => { await api.acceptanceReturn(taskId, note); toast("已退回修改", "", "success"); }, "退回失败");
  };
  const accept = async () => {
    if (await confirmDialog("先收下，保留未完成项？", <><p>任务标为完成，{gaps.length ? `以下 ${gaps.length} 条` : ""}未完成项保留在项目列表里，下次开新任务可带入继续做。</p>{listOf(gaps)}</>, { okText: "先收下，保留未完成项" }))
      await act(() => api.acceptanceAccept(taskId), "操作失败");
  };

  return (
    <section className={`tcheck tcheck-dock acpt${open ? " is-open" : ""}`} data-testid="acceptance-card" data-state={state} aria-label="核验清单">
      <button type="button" className="tcheck-head" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        <span className="tcheck-head-main">
          <Icon name={tone === "ok" ? "checkCircle" : tone === "warn" ? "alert" : "shield"} size={15} className={"acpt-i " + tone} />
          <span className="tcheck-title">核验</span>
          <span className="tcheck-preview">{state === "running" && view.drafting ? "正在整理清单…" : view.headline}</span>
        </span>
        <span className="tcheck-head-meta">
          {tally.total > 0 && <span className="tcheck-count" aria-label={`通过 ${tally.ok} 条，共 ${tally.total} 条`}>{tally.ok}/{tally.total}</span>}
          <Icon name="chevronDown" size={13} className="tcheck-chev" />
        </span>
      </button>
      {open && (
        <div className="tcheck-body acpt-b">
          <ul className="acpt-list">
            {items.map((i) => {
              const [icon, t, label] = MARK[i.standing];
              if (editing === i.id) return <li key={i.id}><ItemForm init={i} busy={acting} onSave={(n) => save(n, i.id)} onCancel={() => setEditing(null)} /></li>;
              return (
                <li key={i.id} className={"acpt-row " + i.standing}>
                  <span title={label} className={"acpt-i " + t}><Icon name={icon} size={14} /></span>
                  <div className="acpt-t">
                    <button type="button" className="acpt-text" aria-expanded={shown === i.id} title="查看依据" onClick={() => setShown(shown === i.id ? null : i.id)}>{i.text}{!i.required && <small>可选</small>}</button>
                    {isGap(i) && i.reason && <p>{i.reason}</p>}
                    {!isGap(i) && i.standing !== "passed" && <p>{label}</p>}
                    {shown === i.id && <Proof item={i} />}
                  </div>
                  {settled && isGap(i) && <input type="checkbox" aria-label={`选择：${i.text}`} checked={picked.includes(i.id)} onChange={(e) => setPicked(e.target.checked ? [...picked, i.id] : picked.filter((x) => x !== i.id))} />}
                  <button type="button" className="btn small icon ghost" aria-label={`更多操作：${i.text}`} title="更多操作" disabled={acting} onClick={(e) => setMenu({ item: i, el: e.currentTarget })}><Icon name="more" size={14} /></button>
                </li>
              );
            })}
            {!items.length && !view.drafting && <li className="acpt-none">还没有条目</li>}
          </ul>
          <Tests taskId={taskId} view={view} settled={settled} acting={acting} act={act} />
          {view.missing.length > 0 && (
            <div className="acpt-miss">
              <b>可能遗漏</b>
              {view.missing.map((m) => <div key={m}><span>{m}</span><button type="button" className="btn small ghost" disabled={acting} onClick={() => save({ text: m, kind: "feature", required: true })}>加入清单</button></div>)}
            </div>
          )}
          {editing === "new"
            ? <ItemForm init={{ text: adding, kind: "feature", platform: null, required: true }} busy={acting} onSave={(n) => save(n)} onCancel={() => setEditing(null)} />
            : <button type="button" className="btn small ghost acpt-add" onClick={() => setEditing("new")}><Icon name="plus" size={13} />添加条目</button>}
          {settled && (state === "gap" || view.stale) && (
            <div className="acpt-acts">
              <button type="button" className="btn small ghost" disabled={acting} onClick={() => act(() => api.acceptanceRerun(taskId), "核验没有启动")}>重新核验</button>
              <span />
              {chosen.length > 0 && <button type="button" className="btn small" disabled={acting} onClick={waive}>免验</button>}
              {chosen.length > 0 && <button type="button" className="btn small" disabled={acting} onClick={() => decide(chosen, "dropped")}>不做了</button>}
              {state === "gap" && !chosen.length && <button type="button" className="btn small" disabled={acting} onClick={accept}>先收下，保留未完成项</button>}
              {gaps.length > 0 && <button type="button" className="btn small" disabled={acting} onClick={tested}>我已实测{chosen.length > 0 && ` ${chosen.length} 条`}</button>}
              {state === "gap" && !chosen.length && <button type="button" className="btn small primary" disabled={acting} onClick={giveBack}>退回修改</button>}
            </div>
          )}
          {state === "verifying" && <div className="acpt-acts"><span /><button type="button" className="btn small" onClick={() => void api.acceptanceStop(taskId)}>停止核验</button></div>}
        </div>
      )}
      {menu && (
        <Menu anchor={{ el: menu.el, align: "right" }} onClose={() => setMenu(null)}>
          {menuOf(menu.item, settled).map(([icon, label, d]) => (
            <MenuItem key={label} icon={icon} onClick={() => { const it = menu.item; setMenu(null); void (d === "edit" ? setEditing(it.id) : decide([it], d)); }}>{label}</MenuItem>
          ))}
        </Menu>
      )}
    </section>
  );
}

type Act = (f: () => Promise<AcceptanceView | void>, failed: string) => Promise<void>;

/** 测试部分：要用户确认时直接给出按钮，其余收在「测试详情」里。 */
function Tests({ taskId, view, settled, acting, act }: { taskId: string; view: AcceptanceView; settled: boolean; acting: boolean; act: Act }) {
  const r = view.report;
  const agents = useStore((s) => s.agents);
  const [editing, setEditing] = useState(false);
  const [open, setOpen] = useState(false);
  useEffect(() => { setEditing(false); setOpen(false); }, [taskId, r.at]);
  const bad = r.commands.filter((c) => c.exit_code !== 0).length;
  const problems = [...r.skips.map((s) => `新增了跳过标记 · ${s}`), ...(r.mutated.length ? [`测试命令改动了源码 · ${r.mutated.join("、")}`] : [])];
  if (!settled) return null;
  return (
    <div className="acpt-tests">
      {(r.waiting === "commands" || editing) && <CommandForm taskId={taskId} acting={acting} act={act} onCancel={editing ? () => setEditing(false) : undefined} />}
      {r.waiting === "scripts" && <div className="acpt-ask"><p>这次改动涉及测试脚本或配置，看过再运行：</p><ul>{r.scripts.map((s) => <li key={s}><code>{s}</code></li>)}</ul>
        <button type="button" className="btn small" disabled={acting} onClick={() => act(() => api.acceptanceApprove(taskId), "测试没有启动")}>已查看，运行测试</button></div>}
      {r.waiting === "approval" && <div className="acpt-ask"><p>逐次审批模式下，测试要你点一下才运行。</p>
        <button type="button" className="btn small" disabled={acting} onClick={() => act(() => api.acceptanceApprove(taskId), "测试没有启动")}>运行测试</button></div>}
      {problems.map((p) => <p key={p} className="acpt-bad"><Icon name="alert" size={13} />{p}</p>)}
      {r.commands.length > 0 && (
        <button type="button" className="acpt-fold" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
          <Icon name="chevronDown" size={12} className={open ? "" : "shut"} />
          {bad ? `测试没有通过 · ${bad} 条命令失败` : r.cases === null ? "测试通过 · 用例数量未知" : r.cases === 0 ? "没有运行到任何用例" : `测试通过 · ${r.cases} 个用例`}
        </button>
      )}
      {(r.review === "failed" || r.review === "unavailable") && <p className="acpt-bad"><Icon name="alert" size={13} />{r.review === "failed" ? "独立审查没有完成" : "没有可用的审查 Agent"}{r.review_note && ` · ${r.review_note}`}</p>}
      {open && r.review === "done" && r.reviewer && <p className="acpt-note">独立审查：{agentDisplayName(r.reviewer, agents)}{r.truncated.length > 0 && `；${r.truncated.length} 个文件没有看全`}</p>}
      {open && r.commands.map((c) => (
        <div key={c.command} className="acpt-cmd"><div><code>{c.command}</code><span>{c.note ?? (c.exit_code === 0 ? "通过" : `退出码 ${c.exit_code}`)} · {Math.max(1, Math.round(c.duration_ms / 1000))} 秒</span></div>
          {c.output.trim() && <pre tabIndex={0}>{c.output.trim().split("\n").slice(-60).join("\n")}</pre>}</div>
      ))}
      {open && !editing && <button type="button" className="btn small ghost acpt-add" onClick={() => setEditing(true)}>修改测试命令</button>}
    </div>
  );
}

function CommandForm({ taskId, acting, act, onCancel }: { taskId: string; acting: boolean; act: Act; onCancel?: () => void }) {
  const [text, setText] = useState("");
  useEffect(() => {
    let alive = true;
    void Promise.resolve(api.acceptanceCommands(taskId)).then((c) => { if (alive && c) setText((t) => t || c.commands.join("\n")); }).catch(() => {});
    return () => { alive = false; };
  }, [taskId]);
  const list = text.split("\n").map((l) => l.trim()).filter(Boolean);
  return (
    <div className="acpt-ask">
      <p>确认这个项目的测试命令，每行一条，以后的任务直接使用。</p>
      <textarea className="input" aria-label="测试命令" rows={Math.min(5, Math.max(2, list.length + 1))} spellCheck={false} placeholder="如 pnpm test" value={text} onChange={(e) => setText(e.target.value)} />
      <div><button type="button" className="btn small" disabled={acting || !list.length} onClick={() => act(() => api.acceptanceSetCommands(taskId, list), "命令没有保存")}>确认并运行</button>
        {onCancel && <button type="button" className="btn small ghost" onClick={onCancel}>取消</button>}</div>
    </div>
  );
}

function menuOf(i: AcceptanceItem, settled: boolean): [IconName, string, AcceptanceDecision | null | "edit"][] {
  const undo = i.decision ? ([["reply", "撤销", null]] as [IconName, string, null][]) : [];
  if (i.decision === "dropped") return undo;
  const open = isGap(i);
  return [
    ...(open && settled ? ([["check", "我已实测", "tested"]] as [IconName, string, AcceptanceDecision][]) : []),
    ...(open ? ([["minusCircle", "免验", "waived"]] as [IconName, string, AcceptanceDecision][]) : []),
    ["pencil", "编辑", "edit"],
    ["x", "不做了", "dropped"],
    ...undo,
  ];
}

function Proof({ item }: { item: AcceptanceItem }) {
  const { code, tests, note } = item.evidence;
  const rows: [string, string[]][] = [["原话", item.quote ? [item.quote] : []], ["代码", code], ["测试", tests], ["说明", note ? [note] : []]];
  return (
    <dl className="acpt-proof">
      <dt>类型</dt><dd>{KIND[item.kind]}{item.platform && ` · ${item.platform}`}</dd>
      {rows.filter(([, v]) => v.length).map(([k, v]) => <div key={k}><dt>{k}</dt><dd>{v.map((x) => <div key={x}>{x}</div>)}</dd></div>)}
    </dl>
  );
}

function ItemForm({ init, busy, onSave, onCancel }: { init: Pick<AcceptanceItem, "text" | "kind" | "platform" | "required">; busy: boolean; onSave: (i: NewAcceptanceItem) => void; onCancel: () => void }) {
  const [text, setText] = useState(init.text);
  const [kind, setKind] = useState(init.kind);
  const [platform, setPlatform] = useState(init.platform ?? "");
  const submit = () => { if (text.trim() && !busy) onSave({ text: text.trim(), kind, platform: kind === "platform" ? platform.trim() || null : null, required: init.required }); };
  return (
    <div className="acpt-form">
      <input className="input" autoFocus aria-label="要核对什么" placeholder="要核对什么" value={text} maxLength={500} onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => { if (e.nativeEvent.isComposing) return; if (e.key === "Enter") submit(); else if (e.key === "Escape") { e.stopPropagation(); onCancel(); } }} />
      <Select label="类型" value={kind} options={Object.entries(KIND).map(([value, label]) => ({ value, label }))} onChange={(k) => setKind(k as AcceptanceItemKind)} />
      {kind === "platform" && <input className="input" aria-label="平台" placeholder="如 Windows" value={platform} maxLength={40} onChange={(e) => setPlatform(e.target.value)} />}
      <button type="button" className="btn small primary" disabled={!text.trim() || busy} onClick={submit}>保存</button>
      <button type="button" className="btn small ghost" onClick={onCancel}>取消</button>
    </div>
  );
}
