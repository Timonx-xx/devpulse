import { useEffect, useRef, useState } from "react";
import { Icon } from "./Icon";

/** 单选筛选的下划线页签；放不下时横向滚动，两端给出箭头。 */
export function FilterTabs<K extends string>({ label, value, items, onChange, hideZero }: {
  label: string; value: K; items: { key: K; label: string; count: number }[]; onChange: (k: K) => void;
  /** 数量为 0 时不显示角标，页签仍可选。 */
  hideZero?: boolean;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [more, setMore] = useState({ left: false, right: false });
  const measure = () => {
    const el = ref.current;
    if (!el) return;
    const left = el.scrollLeft > 1;
    const right = el.scrollLeft + el.clientWidth < el.scrollWidth - 1;
    setMore((m) => (m.left === left && m.right === right ? m : { left, right }));
  };
  const sig = items.map((i) => `${i.label}${i.count}`).join();
  useEffect(measure, [sig]);
  useEffect(() => {
    const ro = new ResizeObserver(measure);
    ro.observe(ref.current!);
    return () => ro.disconnect();
  }, []);
  useEffect(() => {
    // 只横向滚动页签条；scrollIntoView 会连带把整页滚到页签处
    const el = ref.current, on = el?.querySelector<HTMLElement>(".on");
    if (!el || !on) return;
    const box = el.getBoundingClientRect(), r = on.getBoundingClientRect(), pad = 38;
    if (r.left < box.left + pad) el.scrollLeft += r.left - box.left - pad;
    else if (r.right > box.right - pad) el.scrollLeft += r.right - box.right + pad;
  }, [value]);
  const page = (dir: 1 | -1) => ref.current?.scrollBy({ left: dir * ref.current.clientWidth * 0.7, behavior: "smooth" });
  return (
    <div className="ftabs">
      <div ref={ref} className={"ftabs-l" + (more.left ? " ml" : "") + (more.right ? " mr" : "")} role="group" aria-label={label} onScroll={measure}>
        {items.map((i) => (
          <button key={i.key} type="button" className={value === i.key ? "on" : ""} aria-pressed={value === i.key} onClick={() => onChange(i.key)}>{i.label}{(!hideZero || i.count > 0) && <em>{i.count}</em>}</button>
        ))}
      </div>
      {more.left && <button className="ftabs-m prev" tabIndex={-1} aria-label="向前滚动" onClick={() => page(-1)}><Icon name="chevron" size={11} /></button>}
      {more.right && <button className="ftabs-m next" tabIndex={-1} aria-label="向后滚动" onClick={() => page(1)}><Icon name="chevron" size={11} /></button>}
    </div>
  );
}
