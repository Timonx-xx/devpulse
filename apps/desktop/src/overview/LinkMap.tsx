import { useLayoutEffect, useRef, useState } from "react";
import type { ProjectView, Task, TaskBrief } from "../api";
import { Icon } from "../components/Icon";
import { Avatar } from "../components/Status";

export type Pick = { kind: "device" | "project"; id: string } | null;
interface Person { id: string; name: string; sub: string; active: boolean }

const W = 820, ROW = 66, MAX = 4;
const COL = { person: 0, device: 424, project: 652 };
const NODE = { person: 164, device: 180, project: 168, h: 46, ph: 36 };
const HUB = { x: 294, r: 35 };
const calm = window.matchMedia("(prefers-reduced-motion: reduce)");

const curve = (x1: number, y1: number, x2: number, y2: number) => {
  const m = (x1 + x2) / 2;
  return `M${x1} ${y1}C${m} ${y1} ${m} ${y2} ${x2} ${y2}`;
};

/**
 * 链路：谁 → DevPulse → 在哪台设备执行 → 改哪个项目。
 * 连线只来自真实会话记录；有任务在跑的路径加深并带流动光点。
 */
export function LinkMap({ tasks, briefs, projects, people, devices, localId, hubNote, pick, onPick, onAddProject }: {
  tasks: Task[]; briefs: Record<string, TaskBrief>; projects: ProjectView[]; people: Person[]; devices: Record<string, string>;
  localId: string | null; hubNote: string; pick: Pick; onPick: (p: Pick) => void; onAddProject: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [scale, setScale] = useState(1);
  useLayoutEffect(() => {
    const ro = new ResizeObserver(([e]) => setScale(Math.min(1.12, e.contentRect.width / W)));
    ro.observe(box.current!);
    return () => ro.disconnect();
  }, []);

  // 会话 → 设备×项目 连线
  const links = new Map<string, { d: string; p: string; n: number; active: number; last: number }>();
  const tally = (m: Map<string, { n: number; active: number; last: number }>, k: string, on: boolean, at: number) => {
    const c = m.get(k) ?? { n: 0, active: 0, last: 0 };
    m.set(k, { n: c.n + 1, active: c.active + (on ? 1 : 0), last: Math.max(c.last, at) });
  };
  const dev = new Map<string, { n: number; active: number; last: number }>();
  const proj = new Map<string, { n: number; active: number; last: number }>();
  if (localId) dev.set(localId, { n: 0, active: 0, last: Infinity });
  for (const id of Object.keys(devices)) if (!dev.has(id)) dev.set(id, { n: 0, active: 0, last: 0 });
  for (const p of projects) proj.set(p.id, { n: 0, active: 0, last: p.created_at });
  for (const t of tasks) {
    const b = briefs[t.id];
    if (!b) continue;
    const on = t.status === "active";
    tally(dev, b.exec_device, on, t.last_activity_at);
    if (!t.project_id || !proj.has(t.project_id)) continue;
    tally(proj, t.project_id, on, t.last_activity_at);
    const k = `${b.exec_device}|${t.project_id}`;
    const l = links.get(k) ?? { d: b.exec_device, p: t.project_id, n: 0, active: 0, last: 0 };
    links.set(k, { ...l, n: l.n + 1, active: l.active + (on ? 1 : 0) });
  }
  const order = (m: typeof dev) => [...m].sort((a, b) => b[1].active - a[1].active || b[1].last - a[1].last);
  const dl = order(dev), pl = order(proj);
  const D = dl.slice(0, MAX), P = pl.slice(0, MAX), who = people.slice(0, MAX);
  const rows = Math.max(who.length, D.length, P.length, 2);
  const H = rows * ROW;
  const y = (i: number, n: number) => H / 2 + (i - (n - 1) / 2) * ROW;
  const yOf = (list: [string, unknown][], id: string) => y(list.findIndex(([k]) => k === id), list.length);
  const pname = (id: string) => projects.find((p) => p.id === id)?.name ?? "";

  const lit = (d?: string, p?: string) =>
    !pick || (pick.kind === "device" ? (d === pick.id || (p !== undefined && links.has(`${pick.id}|${p}`) && d === undefined)) : (p === pick.id || (d !== undefined && links.has(`${d}|${pick.id}`) && p === undefined)));
  const hubL = HUB.x - HUB.r - 2, hubR = HUB.x + HUB.r + 2;
  const edges = [
    ...who.map((w, i) => ({ key: "w" + w.id, d: curve(NODE.person, y(i, who.length), hubL, H / 2), on: w.active, lit: true })),
    ...D.map(([id, c]) => ({ key: "d" + id, d: curve(hubR, H / 2, COL.device, yOf(D, id)), on: c.active > 0, lit: lit(id) })),
    ...[...links.values()].filter((l) => D.some(([k]) => k === l.d) && P.some(([k]) => k === l.p))
      .map((l) => ({ key: `${l.d}|${l.p}`, d: curve(COL.device + NODE.device, yOf(D, l.d), COL.project, yOf(P, l.p)), on: l.active > 0, lit: lit(l.d, l.p) && (!pick || pick.id === l.d || pick.id === l.p) })),
  ];
  const toggle = (kind: "device" | "project", id: string) => onPick(pick?.id === id ? null : { kind, id });
  const note = (c: { n: number; active: number }) => (c.active ? `${c.active} 个进行中` : c.n ? `${c.n} 个任务` : "暂无任务");

  return (
    <section className="lmap" aria-label="链路">
      <div className="lmap-top"><b>链路</b>{pick && <button className="link" onClick={() => onPick(null)}>显示全部</button>}</div>
      <div className="lmap-box" ref={box} style={{ height: H * scale + 44 }}>
        <div className="lmap-stage" style={{ width: W, height: H, transform: `translateX(-50%) scale(${scale})` }}>
          <svg width={W} height={H} aria-hidden="true">
            {edges.map((e) => <path key={e.key} d={e.d} className={"lm-edge" + (e.on ? " on" : "") + (e.lit ? "" : " dim")} />)}
            {!calm.matches && edges.filter((e) => e.on && e.lit).map((e) => (
              <circle key={"c" + e.key} r={2.6} className="lm-dot"><animateMotion dur="2.6s" repeatCount="indefinite" path={e.d} calcMode="spline" keyTimes="0;1" keySplines=".45 0 .55 1" /></circle>
            ))}
          </svg>
          {who.map((w, i) => (
            <div key={w.id} className="lm-node" style={{ left: COL.person, top: y(i, who.length) - NODE.h / 2, width: NODE.person, height: NODE.h }}>
              <Avatar name={w.name} /><span className="lm-t"><b>{w.name}</b><small>{w.sub}</small></span>
            </div>
          ))}
          <div className="lm-hub" style={{ left: HUB.x, top: H / 2 }}>
            <span className="lm-icon"><Pulse /></span>
            <b>DevPulse</b><small>{hubNote}</small>
          </div>
          {D.map(([id, c]) => (
            <button key={id} className={"lm-node" + (pick?.id === id ? " pin" : "") + (lit(id) ? "" : " dim")} aria-pressed={pick?.id === id} title="只看这台设备上的任务"
              style={{ left: COL.device, top: yOf(D, id) - NODE.h / 2, width: NODE.device, height: NODE.h }} onClick={() => toggle("device", id)}>
              <span className="lm-ic"><Icon name="device" size={18} />{id === localId && <i />}</span>
              <span className="lm-t"><b>{devices[id] ?? "其他设备"}</b><small>{note(c)}</small></span>
            </button>
          ))}
          {P.map(([id, c]) => (
            <button key={id} className={"lm-node p" + (pick?.id === id ? " pin" : "") + (lit(undefined, id) ? "" : " dim")} aria-pressed={pick?.id === id} title={`${pname(id)}：${note(c)}`}
              style={{ left: COL.project, top: yOf(P, id) - NODE.ph / 2, width: NODE.project, height: NODE.ph }} onClick={() => toggle("project", id)}>
              <Icon name="folder" size={17} /><span className="lm-t"><b>{pname(id)}</b></span>{c.active > 0 && <small>{c.active}</small>}
            </button>
          ))}
          {P.length === 0 && (
            <button className="lm-node p" style={{ left: COL.project, top: H / 2 - NODE.ph / 2, width: NODE.project, height: NODE.ph }} onClick={onAddProject}>
              <Icon name="plus" /><span className="lm-t"><b>添加项目</b></span>
            </button>
          )}
          {dl.length > MAX && <span className="lm-more" style={{ left: COL.device, width: NODE.device, top: H - 6 }}>还有 {dl.length - MAX} 台设备</span>}
          {pl.length > MAX && <span className="lm-more" style={{ left: COL.project, width: NODE.project, top: H - 6 }}>还有 {pl.length - MAX} 个项目</span>}
        </div>
      </div>
    </section>
  );
}

/** DevPulse 自有脉冲标识。 */
function Pulse() {
  return (
    <svg width="44" height="44" viewBox="0 0 44 44" fill="none" aria-hidden="true">
      <defs><linearGradient id="dp-pulse" x1="4" y1="10" x2="40" y2="34" gradientUnits="userSpaceOnUse"><stop stopColor="#3b6cf6" /><stop offset="1" stopColor="#16a3a0" /></linearGradient></defs>
      <path d="M5 23.5h8.5l3.5-9 5.5 17 4.2-11.5 2.8 3.5H39" stroke="url(#dp-pulse)" strokeWidth="4" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}
