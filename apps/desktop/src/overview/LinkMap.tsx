import { useEffect, useLayoutEffect, useRef, useState, type CSSProperties, type ReactNode } from "react";
import { timeAgo, type HubSpaceState, type ProjectView, type Space, type Task, type TaskBrief } from "../api";
import { Icon } from "../components/Icon";
import { SourceMark } from "../components/SessionInfo";
import { agentDisplayName } from "../agent";
import { relayAria } from "../relayTrack";
import { PAW_PATH, RelayStrip } from "./RelayTrack";
import { buildLinkGraph, MORE, nodeKey, type Column, type DeviceNode, type LinkCounts, type Pick, type ProjectNode, type SpaceNode, type Wire } from "./linkModel";

export { linkCounts, type Pick } from "./linkModel";

const OPEN_KEY = "dp.linkMap";
const layer = (w: Wire) => (w.lit ? 4 : 0) + (w.state === "waiting" ? 2 : w.state === "running" ? 1 : 0);

export interface Box { left: number; right: number; mid: number }
/** 从左节点右边缘中点到右节点左边缘中点的平滑曲线。 */
export const wirePath = (a: Box, b: Box) => {
  const h = (a.right + b.left) / 2;
  return `M${a.right} ${a.mid} C${h} ${a.mid} ${h} ${b.mid} ${b.left} ${b.mid}`;
};

/** 曲线上的点；控制点与 `wirePath` 相同。 */
export const wirePoint = (a: Box, b: Box, t: number) => {
  const h = (a.right + b.left) / 2, u = 1 - t, m = 3 * u * t;
  return { x: u ** 3 * a.right + m * h + t ** 3 * b.left, y: a.mid * (u ** 3 + m * u) + b.mid * (t ** 3 + m * t) };
};

/** 接力在连线上的样子：空间到项目走三枚爪印，其余一颗毛线点；停下后点停在中间。 */
function RelayPulse({ w, a, b, d }: { w: Wire; a: Box; b: Box; d: string }) {
  if (w.relay === "waiting") { const p = wirePoint(a, b, .5); return <circle className="wire-stop" cx={p.x} cy={p.y} r="4" />; }
  if (!w.to.startsWith("p:")) return <path className="wire-bead" d={d} pathLength={100} />;
  return <g className="wire-paws">{[.26, .52, .78].map((t) => {
    const p = wirePoint(a, b, t);
    return <path key={t} d={PAW_PATH} transform={`translate(${p.x} ${p.y}) rotate(90) scale(.36) translate(-12.5 -12.5)`} />;
  })}</g>;
}

/** 连线画在节点下层，位置量自真实节点，因此节点高度随内容变化时仍能对准。 */
function Wires({ wires }: { wires: Wire[] }) {
  const ref = useRef<SVGSVGElement>(null);
  const [boxes, setBoxes] = useState<Record<string, Box>>({});
  const measure = useRef(() => {});
  measure.current = () => {
    const map = ref.current?.parentElement;
    if (!map) return;
    const o = map.getBoundingClientRect();
    const next: Record<string, Box> = {};
    const r = (n: number) => Math.round(n * 2) / 2;
    for (const n of map.querySelectorAll<HTMLElement>("[data-node]")) {
      const b = n.getBoundingClientRect();
      next[n.dataset.node!] = { left: r(b.left - o.left), right: r(b.right - o.left), mid: r(b.top + b.height / 2 - o.top) };
    }
    setBoxes((old) => (JSON.stringify(old) === JSON.stringify(next) ? old : next));
  };
  useLayoutEffect(() => measure.current());
  useLayoutEffect(() => {
    const map = ref.current?.parentElement;
    if (!map || typeof ResizeObserver === "undefined") return;
    const ro = new ResizeObserver(() => measure.current());
    ro.observe(map);
    return () => ro.disconnect();
  }, []);
  return (
    <svg ref={ref} className="map-wires" aria-hidden="true">
      {[...wires].sort((a, b) => layer(a) - layer(b)).map((w) => {
        const a = boxes[w.from], b = boxes[w.to];
        const d = a && b ? wirePath(a, b) : undefined;
        return (
          <g key={`${w.from}|${w.to}`} data-from={w.from} data-to={w.to} className={["wire", w.state, w.off && "off", !w.lit && "dim", w.relay && `relay-${w.relay}`].filter(Boolean).join(" ")}>
            <path d={d} />
            {w.state && w.lit && !w.relay && <path className="wire-flow" d={d} />}
            {w.relay && w.lit && a && b && <RelayPulse w={w} a={a} b={b} d={d!} />}
            {b && <circle cx={b.left} cy={b.mid} r="3" />}
          </g>
        );
      })}
    </svg>
  );
}

function More<T>({ col, kind, unit, expanded, onToggle }: { col: Column<T>; kind: "o" | "d" | "s"; unit: string; expanded: boolean; onToggle: () => void }) {
  if (!col.expandable) return null;
  return (
    <button type="button" className="map-more" data-node={nodeKey(kind, MORE)} aria-expanded={expanded} onClick={onToggle}>
      {expanded ? "收起" : [`还有 ${col.hidden} 个${unit}`, col.hiddenCounts.label].filter(Boolean).join(" · ")}
    </button>
  );
}

const liveCount = (c: LinkCounts) => c.running + c.waiting;

export function LinkMap({
  tasks, briefs, projects, spaces, hubSpaces, activeSpaceId, devices, syncDevices, localId, engines, pick, onPick, scope = null, onScope, onAddProject, children,
}: {
  /** 全部空间的任务与项目：一台设备会同时服务多个空间，不能只画当前空间。 */
  tasks: Task[]; briefs: Record<string, TaskBrief>; projects: ProjectView[];
  spaces: Space[]; hubSpaces: HubSpaceState[]; activeSpaceId: string | null;
  devices: Record<string, string>; syncDevices?: Record<string, { name: string; last_push_at: number }>; localId: string | null; engines: string[];
  pick: Pick; onPick: (p: Pick) => void;
  /** 只看某台设备。 */
  scope?: string | null; onScope?: (id: string | null) => void; onAddProject: () => void;
  /** 与链路图同一块面板的运行中任务；收起链路图后仍保留。 */
  children?: ReactNode;
}) {
  const [expanded, setExpanded] = useState<Record<string, boolean | undefined>>({});
  const [open, setOpen] = useState(() => { try { return localStorage.getItem(OPEN_KEY) !== "false"; } catch { return true; } });
  const fold = () => { try { localStorage.setItem(OPEN_KEY, String(!open)); } catch { /* 存储受限时只在本次生效 */ } setOpen(!open); };
  const [hidden, setHidden] = useState(() => document.visibilityState === "hidden");
  useEffect(() => {
    const on = () => setHidden(document.visibilityState === "hidden");
    document.addEventListener("visibilitychange", on);
    return () => document.removeEventListener("visibilitychange", on);
  }, []);
  const toggle = (k: string) => setExpanded((e) => ({ ...e, [k]: !e[k] }));
  const { origins, devices: dv, spaces: sp, wires, counts, totals } = buildLinkGraph({ tasks, briefs, projects, spaces, hubSpaces, activeSpaceId, devices, syncDevices, localId, pick, scope, expanded });
  const names = engines.map((e) => agentDisplayName(e));
  const summary = [
    `${totals.devices} 台设备`, `${totals.spaces} 个空间`, `${totals.projects} 个项目`,
    counts.running && `${counts.running} 个任务运行中`, counts.waiting && `${counts.waiting} 个待确认`, !liveCount(counts) && "空闲",
  ].filter(Boolean).join(" · ");
  const rows = Math.max(1, sp.shown.length + (sp.expandable ? 1 : 0));
  // 设备与空间一样多时逐行对齐，连线走直线；否则设备列整体居中均分。
  const aligned = dv.shown.length === sp.shown.length && !dv.expandable && !sp.expandable;

  const deviceState = (d: DeviceNode) => d.local ? [d.name !== "本机" && "本机", "在线"].filter(Boolean).join(" · ") : d.syncedAt ? `${timeAgo(d.syncedAt)}同步` : "尚未同步";
  const deviceLoad = (d: DeviceNode) => liveCount(d.counts) ? [`${d.spaces} 空间`, `${liveCount(d.counts)} 任务`, d.counts.waiting && `${d.counts.waiting} 待确认`].filter(Boolean).join(" · ") : "空闲";
  const spaceNote = (s: SpaceNode) => [s.offline && "中心离线", s.counts.waiting && `${s.counts.waiting} 待确认`, s.failed && `${s.failed} 异常`].filter(Boolean).join(" · ");
  const projectState = (p: ProjectNode) => liveCount(p.counts) ? p.counts.label : p.lastAt ? timeAgo(p.lastAt) : "暂无任务";
  const project = (s: SpaceNode, p: ProjectNode) => (
    <button key={p.id} type="button" className="map-proj" data-relay={p.relay ? (p.relay.blocked ? "wait" : "run") : undefined} aria-pressed={p.picked}
      title={[p.name, s.name, projectState(p), p.relay && relayAria(p.relay.brief, p.relay.blocked), p.engines.map((e) => agentDisplayName(e)).join("、")].filter(Boolean).join(" · ")}
      onClick={() => onPick(p.picked ? null : { spaceId: s.id, id: p.id })}>
      <Icon name={p.project ? "folder" : "compose"} size={14} />
      <b>{p.name}</b>
      {p.relay && <RelayStrip relay={p.relay.brief} blocked={p.relay.blocked} />}
      {p.relay && liveCount(p.counts) < 2 ? null : liveCount(p.counts) ? <span className={"map-qty" + (p.counts.waiting ? " wait" : "")} role="img" aria-label={p.counts.label}>{liveCount(p.counts)}</span> : <small>{projectState(p)}</small>}
    </button>
  );

  return (
    <section className="chain" aria-label="任务链路" data-still={hidden || undefined}>
      <div className="chain-h">
        <h2><button type="button" className="chain-fold" aria-expanded={open} title={open ? "收起链路图" : "展开链路图"} onClick={fold}>任务链路<Icon name="chevron" size={14} /></button></h2>
        <span className="chain-sum">{summary}</span>
        {scope && <button type="button" className="link" onClick={() => onScope?.(null)}>查看全部设备</button>}
      </div>
      {(open || children) && <div className="chain-board">
        {open && <div className="chain-map" style={{ "--rows": rows } as CSSProperties}>
          <Wires wires={wires} />
          <div className="map-col">
            {origins.shown.map((o) => (
              <div key={o.key} className="map-node origin" data-node={nodeKey("o", o.key)} title={[o.name, o.caption, o.counts.label].join(" · ")}>
                {o.source ? <SourceMark source={o.source} /> : <Icon name="user" size={18} />}
                <span className="map-tx"><b>{o.name}</b><small>{o.caption}</small></span>
              </div>
            ))}
            <More col={origins} kind="o" unit="发起方" expanded={!!expanded.origins} onToggle={() => toggle("origins")} />
          </div>
          <div className={"map-col devices" + (aligned ? " aligned" : "")}>
            {dv.shown.map((d) => (
              <button key={d.id} type="button" className="map-node device" data-node={nodeKey("d", d.id)} data-local={d.local || undefined} aria-pressed={scope === d.id}
                title={[d.name, deviceState(d), deviceLoad(d), !d.local && "在线状态未知", d.local && names.length > 0 && `可用 Agent：${names.join("、")}`].filter(Boolean).join(" · ")}
                onClick={() => onScope?.(scope === d.id ? null : d.id)}>
                <Icon name="device" size={17} />
                <span className="map-tx">
                  <b>{d.name}</b>
                  <small>{d.local && <i className="dot dot-ok" aria-hidden="true" />}{deviceState(d)}</small>
                  <small className={d.counts.waiting ? "wait" : liveCount(d.counts) ? "load" : ""}>{deviceLoad(d)}</small>
                </span>
              </button>
            ))}
            <More col={dv} kind="d" unit="设备" expanded={!!expanded.devices} onToggle={() => toggle("devices")} />
          </div>
          {sp.shown.map((s, i) => {
            const note = spaceNote(s);
            return [
              <button key={s.id} type="button" className={"map-node space" + (s.offline ? " off" : "")} style={{ gridRow: i + 1 }} data-node={nodeKey("s", s.id)}
                aria-pressed={s.picked} aria-current={s.current || undefined}
                title={[s.current ? `${s.name}（当前空间）` : `切换到「${s.name}」`, s.counts.label, note].filter(Boolean).join(" · ")}
                onClick={() => onPick(s.picked ? null : { spaceId: s.id, id: null })}>
                <Icon name="layers" size={17} />
                <span className="map-tx"><b>{s.name}</b><small>{s.total} 项目 · {liveCount(s.counts)} 任务</small>{note && <small className="wait">{note}</small>}</span>
              </button>,
              <div key={`p/${s.id}`} className="map-bucket" role="group" aria-label={`${s.name}的项目`} data-node={nodeKey("p", s.id)} data-tone={s.tone % 6} style={{ gridRow: i + 1 }}>
                {s.projects.shown.map((p) => project(s, p))}
                {!s.total && (s.current ? <button type="button" className="map-proj" onClick={onAddProject}><Icon name="plus" size={14} /><b>添加项目</b></button> : <p>暂无项目</p>)}
                {s.projects.expandable && <button type="button" className="map-rest" aria-expanded={!!expanded[s.id]} onClick={() => toggle(s.id)}>
                  {expanded[s.id] ? "收起项目" : <><Icon name="plus" size={10} />{[`其余 ${s.projects.hidden} 个项目`, s.projects.hiddenCounts.label].filter(Boolean).join(" · ")}</>}
                </button>}
              </div>,
            ];
          })}
          {sp.expandable && <div className="map-spaces-more" style={{ gridRow: rows }}><More col={sp} kind="s" unit="空间" expanded={!!expanded.spaces} onToggle={() => toggle("spaces")} /></div>}
        </div>}
        {children}
      </div>}
    </section>
  );
}
