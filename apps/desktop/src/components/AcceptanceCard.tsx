import { useEffect, useState } from "react";
import { acceptanceStatus } from "../acceptance";
import { api, type AcceptanceDecision, type AcceptanceItem, type AcceptanceItemKind, type AcceptanceView, type NewAcceptanceItem } from "../api";
import { toast, toastError, useStore } from "../store";
import { Icon, type IconName } from "./Icon";
import { Menu, MenuItem } from "./Menu";
import { confirmDialog, promptDialog } from "./Modals";
import { Select } from "./Select";

const KIND: Record<AcceptanceItemKind, string> = { feature: "功能与修复", ui: "界面与体验", platform: "指定平台", git: "提交与合并", release: "安装包与发布" };
const MARK: Record<AcceptanceItem["standing"], [IconName, string, string]> = {
  pending: ["circle", "mute", "未核验"], gap: ["alert", "warn", "有缺口"], passed: ["checkCircle", "ok", "已核验"], tested: ["checkCircle", "ok", "你已实测"],
  waived: ["minusCircle", "mute", "免验"], deferred: ["flag", "mute", "已挂账"], dropped: ["minusCircle", "mute", "不做了"],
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
  // 有缺口要用户处理时展开一次，其余时候不打扰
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
    if (await confirmDialog("免验这些条目？", <><p>不显示为通过，并留在项目的未闭环列表。</p>{listOf(chosen)}</>, { okText: "免验" })) await decide(chosen, "waived");
  };
  const giveBack = async () => {
    const note = await promptDialog("退回修改", "", { okText: "退回", multiline: true, body: <p>缺口和原因会一并发给执行者，可以补充哪里不对。</p> });
    if (note !== null) await act(async () => { await api.acceptanceReturn(taskId, note); toast("已退回修改", "", "success"); }, "退回失败");
  };
  const accept = async () => {
    if (await confirmDialog("收下并挂账？", <><p>任务会标为完成，{gaps.length ? `以下 ${gaps.length} 条` : "未解决的问题"}留在项目的未闭环列表。</p>{listOf(gaps)}</>, { okText: "收下并挂账" }))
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
                  <button type="button" className="icon-btn small" aria-label={`更多操作：${i.text}`} title="更多操作" disabled={acting} onClick={(e) => setMenu({ item: i, el: e.currentTarget })}><Icon name="more" size={14} /></button>
                </li>
              );
            })}
            {!items.length && !view.drafting && <li className="acpt-none">还没有条目</li>}
          </ul>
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
              {state === "gap" && !chosen.length && <button type="button" className="btn small" disabled={acting} onClick={accept}>收下并挂账</button>}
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
