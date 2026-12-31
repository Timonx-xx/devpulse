import { relayTrack, type NodeState, type TrackNode } from "../relayTrack";
import type { WidgetTaskItem, WidgetTaskStatus } from "./widgetModel";
import { YarnBallGlyph } from "./CatStage";

/** 三个棒位的圆心；猫尾尖在左下，是第 1 棒的起抛点。 */
const SPOTS = [{ x: 815, y: 330 }, { x: 1000, y: 130 }, { x: 1202, y: 350 }];
const TAIL = { x: 878, y: 690 };
/** 各段抛物线的拱高（弧顶高出两端连线中点的距离）。 */
const HOPS = [195, 225];
const TAIL_HOP = 60;
const R_NOW = 110, R_REST = 84;

const BALL_STATUS: Record<NodeState, WidgetTaskStatus> = { ok: "running", now: "running", idle: "running", wait: "attention", next: "attention", bad: "failed" };

const arcPath = (a: { x: number; y: number }, b: { x: number; y: number }, hop: number) =>
  `M ${a.x} ${a.y} Q ${(a.x + b.x) / 2} ${(a.y + b.y) / 2 - hop * 2} ${b.x} ${b.y}`;

function Yarn({ held }: { held?: boolean }) {
  return (
    <g className={held ? "relay-yarn is-held" : "relay-yarn"}>
      {held && <circle r="68" className="relay-yarn-glow" />}
      <circle r="40" className="relay-yarn-ball" />
      <path d="M -33 -14 Q 0 -36 33 -12 M -33 14 Q 0 36 33 12 M -16 -34 Q -34 0 -15 34 M 16 -34 Q 32 0 15 34" className="relay-yarn-weave" />
    </g>
  );
}

const Bead = ({ x, y, n, done, gradId }: { x: number; y: number; n: number; gradId: string; done?: boolean }) => (
  <g transform={`translate(${x} ${y})`} className={done ? "relay-more is-done" : "relay-more"}>
    <circle r="54" fill={`url(#${gradId})`} /><text y="24" textAnchor="middle" fontSize="68" fontWeight="700">+{n}</text>
  </g>
);

export const legKey = (taskId: string, ordinal: number) => `${taskId}#${ordinal}`;

/** 小组件接力：猫尾发力，毛线球沿抛物线从上一棒飞进当前棒；停下时球定在弧顶，全程只动 transform 与 opacity。 */
export function RelayStage({ task, animate, isDark, sphereGradId, codexGradId, hoveredKey, onHover, onLeave, onClick }: {
  task: WidgetTaskItem; animate: boolean; isDark: boolean; sphereGradId: string; codexGradId: string; hoveredKey: string | null;
  onHover: (key: string, el: SVGGElement) => void; onLeave: () => void; onClick: (taskId: string) => void;
}) {
  const blocked = task.status === "attention";
  const t = relayTrack(task.relay!, blocked);
  const arcs = t.nodes.slice(1).map((n, i) => ({ n, d: arcPath(SPOTS[i], SPOTS[i + 1], HOPS[i]) }));
  const ball = t.ball;
  const from = ball ? (ball.from === null ? TAIL : SPOTS[ball.from]) : null;
  const to = ball ? SPOTS[ball.to] : null;
  const hop = ball?.from == null ? TAIL_HOP : HOPS[ball.from];
  const toneOf = (i: number, n: TrackNode) => (ball?.to === i && ball.from !== null ? (t.phase === "running" ? "now" : "wait") : n.state === "idle" ? "idle" : "ok");
  const last = t.nodes.length - 1;

  return (
    <g className="relay-stage" data-testid="widget-relay" data-phase={t.phase}>
      <path className={`relay-arc ${ball?.from === null && t.phase === "running" ? "now" : "tail"}`} d={arcPath(TAIL, SPOTS[0], TAIL_HOP)} />
      {arcs.map((a, i) => <path key={a.n.ordinal} className={`relay-arc ${toneOf(i + 1, a.n)}`} d={a.d} />)}

      {/* 抛球画在棒位下层，从上一棒身后飞出、落进当前棒 */}
      {ball && from && to && t.phase === "running" && animate && [2, 1, 0].map((g) => (
        <g key={`${t.current}-${g}`} transform={`translate(${from.x} ${from.y})`}>
          <g className={`relay-x g${g}`} style={{ "--dx": `${to.x - from.x}px`, "--dy": `${to.y - from.y}px` } as React.CSSProperties}>
            <g className={`relay-y g${g}`} style={{ "--hop": `${-hop}px` } as React.CSSProperties}>
              {g ? <circle r={22 - g * 4} className="relay-ghost" opacity={g === 1 ? 0.45 : 0.22} /> : <Yarn />}
            </g>
          </g>
        </g>
      ))}
      {/* 系统要求减弱动态效果时，改用箭头指明方向 */}
      {ball && from && to && t.phase === "running" && !animate && (() => {
        const at = ball.from === null ? 0.28 : 0.4, dx = to.x - from.x, dy = to.y - from.y;
        const p = { x: from.x + dx * at, y: from.y + dy * at - 4 * hop * at * (1 - at) };
        const deg = (Math.atan2(dy - 4 * hop * (1 - 2 * at), dx) * 180) / Math.PI;
        return <path data-testid="widget-relay-arrow" className="relay-head" transform={`translate(${p.x} ${p.y}) rotate(${deg.toFixed(1)})`} d="M -22 -26 L 26 0 L -22 26 Z" />;
      })()}

      {t.nodes.map((n, i) => {
        const key = legKey(task.id, n.ordinal), { x, y } = SPOTS[i];
        const radius = n.state === "now" || n.state === "bad" || n.state === "wait" ? R_NOW : R_REST;
        const status = t.phase === "done" && i === last && t.after === 0 && task.status === "unread" ? "unread" : BALL_STATUS[n.state];
        const own = n.state === "now";
        return (
          <g key={n.ordinal} className={`jball-hit relay-leg is-${n.state}`} data-testid={`widget-ball-${key}`} data-status={n.state} transform={`translate(${x} ${y})`}
            onMouseEnter={(e) => onHover(key, e.currentTarget)} onMouseLeave={onLeave} onClick={(e) => { e.stopPropagation(); onClick(task.id); }}>
            {own && animate && <circle r={radius} className="relay-ripple" />}
            <g className={own && animate ? "relay-catch" : undefined}>
              <YarnBallGlyph radius={radius} hovered={hoveredKey === key} isDark={isDark} sphereGradId={sphereGradId} codexGradId={codexGradId} dashed={n.state === "idle" || n.state === "next"}
                task={{ ...task, engine: n.engine, status, progress_done: own ? task.progress_done : null, progress_total: own ? task.progress_total : null }} />
              {n.state === "bad" && <path className="yarn-fail-thread" d="M 96 66 C 150 104 200 60 262 112" fill="none" strokeWidth="15" strokeLinecap="round" opacity="0.88" />}
              {n.state === "ok" && status !== "unread" && (
                <g transform={`translate(${radius * 0.76} ${-radius * 0.76})`}><circle r="36" className="badge-cutout" /><circle r="28" className="relay-check" /><path d="M -12 1 L -4 9 L 12 -8" className="relay-check-mark" /></g>
              )}
            </g>
          </g>
        );
      })}

      {t.phase === "waiting" && ball && to && (ball.from === null
        ? <g transform={`translate(${to.x} ${to.y - R_NOW - 62})`}><Yarn held /></g>
        : <g transform={`translate(${(from!.x + to.x) / 2} ${(from!.y + to.y) / 2 - hop})`}><Yarn held /></g>)}
      {t.before > 0 && <Bead x={742} y={176} n={t.before} gradId={sphereGradId} done />}
      {t.after > 0 && <Bead x={1218} y={544} n={t.after} gradId={sphereGradId} />}
    </g>
  );
}
