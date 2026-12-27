import { useRef, useState, type ReactNode } from "react";
import { Icon } from "../components/Icon";
import { Menu } from "../components/Menu";

export type OverviewRange = "today" | "week" | "month";

export const OVERVIEW_RANGES: { id: OverviewRange; label: string; days: number }[] = [
  { id: "today", label: "今天", days: 1 },
  { id: "week", label: "7 天", days: 7 },
  { id: "month", label: "30 天", days: 30 },
];

export const SERIES_COLORS = 6;
export const WD = ["日", "一", "二", "三", "四", "五", "六"];

export function localDayStart(d: Date, offsetDays = 0): Date {
  return new Date(d.getFullYear(), d.getMonth(), d.getDate() + offsetDays);
}

export function dayKey(d: Date): string {
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")}`;
}

export function dayKeyMs(ms: number): string {
  return dayKey(new Date(ms));
}

export function dayText(d: Date): string {
  return `${d.getMonth() + 1}月${d.getDate()}日 周${WD[d.getDay()]}`;
}

export function niceTop(raw: number, whole: boolean): number {
  const v = Math.max(1, raw);
  if (whole && v <= 10) return [2, 4, 6, 8, 10].find((n) => n >= v) ?? 10;
  const p = 10 ** Math.floor(Math.log10(v));
  return ([1, 2, 5, 10].find((m) => m * p >= v) ?? 10) * p;
}

export function calcDelta(cur: number, prev: number): number | null {
  return prev > 0 ? Math.round(((cur - prev) / prev) * 100) : null;
}

export function formatRangeDelta(range: OverviewRange, delta: number | null): string {
  if (delta === null) return "";
  const prefix = range === "today" ? "较昨天此时" : range === "week" ? "较前 7 天" : "较前 30 天";
  return `${prefix} ${delta >= 0 ? "↑" : "↓"} ${Math.abs(delta)}%`;
}

export interface ColorPart {
  id: string;
  color: number; // 0..5, or -1 for Other
}

export const partColor = (p: ColorPart) => (p.color < 0 ? "var(--text-tertiary)" : `var(--series-${p.color + 1})`);

export function assignStableColors<T extends { id: string }>(
  head: T[],
  stableOrder: string[],
): Map<string, number> {
  const allInPalette = head.every((p) => {
    const idx = stableOrder.indexOf(p.id);
    return idx >= 0 && idx < SERIES_COLORS;
  });
  const colorById = new Map<string, number>();
  if (allInPalette) {
    for (const p of head) colorById.set(p.id, stableOrder.indexOf(p.id));
  } else {
    const ordered = [...head].sort((a, b) => {
      const ia = stableOrder.indexOf(a.id);
      const ib = stableOrder.indexOf(b.id);
      if (ia >= 0 && ib >= 0) return ia - ib;
      if (ia >= 0) return -1;
      if (ib >= 0) return 1;
      return a.id.localeCompare(b.id);
    });
    ordered.forEach((p, idx) => colorById.set(p.id, idx));
  }
  return colorById;
}

export function PopButton({
  label,
  on,
  onClick,
  children,
}: {
  label: string;
  on?: boolean;
  onClick: (el: HTMLElement) => void;
  children: ReactNode;
}) {
  return (
    <button
      className={`us-pop${on ? " on" : ""}`}
      aria-haspopup="menu"
      aria-label={label}
      onClick={(e) => onClick(e.currentTarget)}
    >
      <span>{children}</span>
      <Icon name="chevUD" size={13} />
    </button>
  );
}

export function RangeMenu({
  anchorEl,
  range,
  onSelect,
  onClose,
}: {
  anchorEl: HTMLElement;
  range: OverviewRange;
  onSelect: (r: OverviewRange) => void;
  onClose: () => void;
}) {
  return (
    <Menu anchor={{ el: anchorEl, minWidth: 136 }} onClose={onClose}>
      {OVERVIEW_RANGES.map((r) => (
        <button
          key={r.id}
          role="menuitemradio"
          aria-checked={range === r.id}
          onClick={() => {
            onSelect(r.id);
            onClose();
          }}
        >
          <Icon name="check" className={range === r.id ? "" : "invisible"} />
          <span>{r.label}</span>
        </button>
      ))}
    </Menu>
  );
}

export function Measure({
  title,
  big,
  bigMuted,
  unit,
  delta,
  facts,
  legend,
  children,
}: {
  title: string;
  big: string;
  bigMuted?: boolean;
  unit: string;
  delta: string;
  facts: [string, string][];
  legend?: ReactNode;
  children: ReactNode;
}) {
  return (
    <div className="ov-card us-m" role="group" aria-label={title}>
      <div className="us-lead">
        <div className="us-ttl">{title}</div>
        <div className="us-big">
          <b className={bigMuted ? "none" : ""}>{big}</b>
          {unit && <span>{unit}</span>}
        </div>
        <div className="us-delta">{delta || "\u00A0"}</div>
        <dl className="us-facts">
          {facts.map(([k, v]) => (
            <div key={k}>
              <dt>{k}</dt>
              <dd>{v}</dd>
            </div>
          ))}
        </dl>
      </div>
      <div className="us-plot">
        {legend}
        {children}
      </div>
    </div>
  );
}

export function Legend<P extends ColorPart>({
  parts,
  name,
  value,
  share,
  whole,
  lit,
  solo,
  onSolo,
}: {
  parts: P[];
  name: (p: P) => string;
  value: (p: P) => string;
  share: (p: P) => number;
  whole: number;
  lit: (id: string | null) => void;
  solo: string | null;
  onSolo: (id: string | null) => void;
}) {
  const isAlone = parts.some((p) => p.id === solo);
  return (
    <div className={`us-legend${isAlone ? " alone" : ""}`}>
      {parts.map((p) => (
        <button
          key={p.id}
          aria-pressed={p.id === solo}
          onMouseEnter={() => lit(p.id)}
          onMouseLeave={() => lit(null)}
          onClick={() => onSolo(p.id === solo ? null : p.id)}
        >
          <i style={{ background: partColor(p) }} />
          {name(p)}
          <em>{value(p)}</em>
          <small>{whole > 0 ? `${Math.round((share(p) / whole) * 100)}%` : ""}</small>
        </button>
      ))}
    </div>
  );
}

export function BarChart<P extends ColorPart & { buckets: readonly any[] }>({
  values,
  now,
  whole,
  label,
  scale,
  tip,
  parts,
}: {
  values: number[];
  now: number;
  whole: boolean;
  label: (i: number) => string;
  scale: (v: number) => string;
  tip: (i: number) => [string, string];
  parts: {
    parts: P[];
    value: (b: P["buckets"][number]) => number;
    name: (p: P) => string;
    text: (v: number) => string;
    lit: string | null;
    alone: P | null;
  } | null;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState<{ i: number; x: number } | null>(null);
  const raw = Math.max(0, ...values);
  const top = niceTop(raw, whole);

  const hover = (i: number, el: HTMLElement) => {
    const b = box.current?.getBoundingClientRect();
    if (!b) return;
    const rawX = el.getBoundingClientRect().left - b.left + el.offsetWidth / 2;
    setAt({ i, x: Math.min(Math.max(rawX, 64), b.width - 64) });
  };

  return (
    <div className="us-chart" ref={box} onMouseLeave={() => setAt(null)}>
      <div className="us-plot-in">
        {[1, 0.5, 0].map((f) => (
          <div key={f} className="us-rule" style={{ bottom: `${f * 100}%` }}>
            <span>{scale(top * f)}</span>
          </div>
        ))}
        <div
          className="us-slots"
          role="img"
          aria-label={values.slice(0, now + 1).map((_, i) => tip(i).join(" ")).join("; ")}
        >
          {values.map((v, i) => {
            if (i > now) return <i key={i} />;
            if (!parts) {
              return (
                <i
                  key={i}
                  className={`in${i === now ? " now" : ""}`}
                  onMouseEnter={(e) => hover(i, e.currentTarget)}
                >
                  {v > 0 && <u style={{ height: `${(v / top) * 100}%` }} />}
                </i>
              );
            }
            const totalForBar = parts.alone ? parts.value(parts.alone.buckets[i]) : v;
            const drawnParts = parts.alone ? [parts.alone] : parts.parts;
            return (
              <i key={i} className="in" onMouseEnter={(e) => hover(i, e.currentTarget)}>
                {totalForBar > 0 && (
                  <span className="us-bar" style={{ height: `${(totalForBar / top) * 100}%` }}>
                    {drawnParts.map((p) => {
                      const n = parts.value(p.buckets[i]);
                      return (
                        n > 0 && (
                          <u
                            key={p.id}
                            className={parts.lit !== null && parts.lit !== p.id ? "dim" : ""}
                            style={{ flexGrow: n, background: partColor(p) }}
                          />
                        )
                      );
                    })}
                  </span>
                )}
              </i>
            );
          })}
        </div>
      </div>

      <div className="us-x" aria-hidden="true">
        {values.map((_, i) => (
          <span key={i} className={i === now ? "now" : ""}>
            {label(i)}
          </span>
        ))}
      </div>

      {at && (
        <div className="u-tip" style={{ left: at.x, top: 0 }}>
          <b>{tip(at.i)[1]}</b>
          <br />
          {parts?.alone ? `${parts.name(parts.alone)} · ${tip(at.i)[0]}` : tip(at.i)[0]}
          {parts && !parts.alone && parts.parts.some((p) => parts.value(p.buckets[at.i]) > 0) && (
            <span className="u-parts">
              {parts.parts
                .filter((p) => parts.value(p.buckets[at.i]) > 0)
                .map((p) => (
                  <span key={p.id}>
                    <span>
                      <i style={{ background: partColor(p) }} />
                      {parts.name(p)}
                    </span>
                    <em>{parts.text(parts.value(p.buckets[at.i]))}</em>
                  </span>
                ))}
            </span>
          )}
        </div>
      )}
    </div>
  );
}
