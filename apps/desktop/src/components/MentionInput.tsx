import { useEffect, useLayoutEffect, useMemo, useRef, useState, type KeyboardEvent, type RefObject } from "react";
import { createPortal } from "react-dom";
import type { ModelInfo } from "../api";
import { mentionAt, mentionTargets, mentionText, searchMentions, usableAgents, type MentionTarget } from "../relay";
import { useStore } from "../store";
import { AgentMark } from "./AgentMark";
import { cachedOrStoredModels, fetchModelsCached } from "./ModelPicker";

/** 全部可 @ 的 Agent 与模型。`on` 为真时才读取模型目录，不为普通输入增加开销。 */
export function useMentionTargets(on: boolean): MentionTarget[] {
  const agents = useStore((s) => s.agents);
  const [models, setModels] = useState<Record<string, ModelInfo[]>>({});
  const ids = usableAgents(agents ?? []).map((a) => a.id).join(",");
  useEffect(() => {
    if (!on || !ids) return;
    let alive = true;
    for (const id of ids.split(",")) {
      const hit = cachedOrStoredModels(id);
      if (hit) setModels((m) => (m[id] === hit ? m : { ...m, [id]: hit }));
      else fetchModelsCached(id).then((list) => { if (alive && Array.isArray(list)) setModels((m) => ({ ...m, [id]: list })); }).catch(() => {});
    }
    return () => { alive = false; };
  }, [on, ids]);
  return useMemo(() => (on ? mentionTargets(agents ?? [], models) : []), [on, agents, models]);
}

/** 光标处的屏幕坐标：用同样式的隐藏层排版一次得到。 */
function caretPoint(el: HTMLTextAreaElement, at: number) {
  const cs = getComputedStyle(el), box = el.getBoundingClientRect(), d = document.createElement("div"), mark = document.createElement("span");
  for (const k of ["font", "letterSpacing", "lineHeight", "padding", "border", "boxSizing", "wordBreak", "overflowWrap", "tabSize"] as const) d.style[k] = cs[k];
  Object.assign(d.style, { position: "fixed", visibility: "hidden", whiteSpace: "pre-wrap", left: `${box.left}px`, top: `${box.top}px`, width: `${box.width}px` });
  d.textContent = el.value.slice(0, at);
  mark.textContent = "@";
  d.append(mark);
  document.body.append(d);
  const r = mark.getBoundingClientRect();
  d.remove();
  return { left: r.left, top: r.top - el.scrollTop, bottom: r.bottom - el.scrollTop };
}

/**
 * 给输入框加上 @ 候选：输入 @ 弹出列表，继续输入按名称模糊筛选，方向键选择、回车或 Tab 填入。
 * `onKeyDown` 返回 true 表示按键已被列表用掉，调用方不应再当作发送。
 */
export function useMention(ref: RefObject<HTMLTextAreaElement | null>, value: string, onChange: (v: string) => void) {
  const targets = useMentionTargets(value.includes("@"));
  const [caret, setCaret] = useState(-1);
  const [index, setIndex] = useState(0);
  const [closed, setClosed] = useState<number | null>(null);
  const hit = caret >= 0 ? mentionAt(value, caret) : null;
  const key = hit ? `${hit.from}:${hit.query}` : "";
  const list = useMemo(() => (hit ? searchMentions(hit.query, targets, hit.query ? 12 : 40) : []), [key, targets]);
  const open = !!hit && list.length > 0 && closed !== hit.from;
  useEffect(() => setIndex(0), [key]);
  useEffect(() => { if (!hit) setClosed(null); }, [!hit]);

  const sync = () => { const el = ref.current; if (el && document.activeElement === el) setCaret(el.selectionStart === el.selectionEnd ? el.selectionStart : -1); };
  const pick = (t: MentionTarget) => {
    if (!hit) return;
    const text = mentionText(t, targets), next = value.slice(0, hit.from) + text + value.slice(caret), at = hit.from + text.length;
    setClosed(hit.from);
    onChange(next);
    setCaret(at);
    requestAnimationFrame(() => { ref.current?.focus(); ref.current?.setSelectionRange(at, at); });
  };
  const onKeyDown = (e: KeyboardEvent): boolean => {
    if (!open || e.nativeEvent.isComposing) return false;
    if (e.key === "ArrowDown" || e.key === "ArrowUp") setIndex((i) => (i + (e.key === "ArrowDown" ? 1 : -1) + list.length) % list.length);
    else if ((e.key === "Enter" && !e.metaKey && !e.ctrlKey && !e.shiftKey) || e.key === "Tab") pick(list[index] ?? list[0]);
    else if (e.key === "Escape") { e.stopPropagation(); setClosed(hit!.from); }
    else return false;
    e.preventDefault();
    return true;
  };
  return {
    targets,
    onKeyDown,
    bind: { onSelect: sync, onKeyUp: sync, onClick: sync, onBlur: () => setCaret(-1) },
    /** 每次内容变化后同步光标 */
    changed: (el: HTMLTextAreaElement) => setCaret(el.selectionStart),
    list: open ? <MentionList input={ref} from={hit!.from} items={list} index={index} onPick={pick} onHover={setIndex} /> : null,
  };
}

function MentionList({ input, from, items, index, onPick, onHover }: {
  input: RefObject<HTMLTextAreaElement | null>; from: number; items: MentionTarget[]; index: number; onPick: (t: MentionTarget) => void; onHover: (i: number) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  useLayoutEffect(() => {
    const el = input.current, b = box.current;
    if (!el || !b) return;
    const p = caretPoint(el, from), h = b.offsetHeight, below = p.bottom + 6;
    setPos({ left: Math.max(8, Math.min(p.left, innerWidth - b.offsetWidth - 8)), top: below + h > innerHeight - 8 && p.top - h - 6 > 8 ? p.top - h - 6 : below });
  }, [from, items.length]);
  useEffect(() => { box.current?.querySelector("[aria-selected=true]")?.scrollIntoView?.({ block: "nearest" }); }, [index]);
  return createPortal(
    <div ref={box} className="menu glass mention-list" role="listbox" aria-label="选择 Agent 或模型" style={pos ?? { left: 0, top: 0, visibility: "hidden" }} onMouseDown={(e) => e.preventDefault()}>
      {items.map((t, i) => (
        <button key={t.key} type="button" role="option" tabIndex={-1} aria-selected={i === index} onMouseMove={() => onHover(i)} onClick={() => onPick(t)}>
          <AgentMark engine={t.engine} />
          <span>{t.label}<small>{t.hint}</small></span>
        </button>
      ))}
      <p className="menu-hint">用 → 或 -&gt; 连接多个，即可多棒接力</p>
    </div>,
    document.body,
  );
}
