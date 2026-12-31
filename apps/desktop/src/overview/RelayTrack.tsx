import type { ReactNode } from "react";
import type { RelayBrief } from "../api";
import { AgentMark } from "../components/AgentMark";
import { nodeLabel, relayAria, relayStep, phaseLabel, relayTrack } from "../relayTrack";

/** 25×25 的爪印，单条路径。 */
export const PAW_PATH = "M1.64 11.1A2.6 3.7 -25 1 0 6.36 8.9A2.6 3.7 -25 1 0 1.64 11.1ZM6.53 5.82A2.7 3.9 -9 1 0 11.87 4.98A2.7 3.9 -9 1 0 6.53 5.82ZM13.03 4.98A2.7 3.9 9 1 0 18.37 5.82A2.7 3.9 9 1 0 13.03 4.98ZM18.64 8.9A2.6 3.7 25 1 0 23.36 11.1A2.6 3.7 25 1 0 18.64 8.9ZM5 19C5 16 9 11 12.5 11S20 16 20 19C20 25 15 22 12.5 22S5 25 5 19Z";

const Paws = ({ tone }: { tone: "step" | "wait" | "idle" | "ok" }) => (
  <svg className={`rl-paws ${tone}`} viewBox="0 0 75 25" aria-hidden="true">
    {[0, 1, 2].map((i) => <path key={i} d={PAW_PATH} transform={`translate(${i * 25} 0) rotate(90 12.5 12.5)`} />)}
  </svg>
);

const Badge = ({ engine, state, children }: { engine: string; state: string; children?: ReactNode }) => (
  <span className={`rl-badge ${state}`}><AgentMark engine={engine} />{children}</span>
);

/** 项目行右侧：官方 Agent 微章，棒与棒之间三枚爪印逐格走向当前棒。 */
export function RelayStrip({ relay, blocked = false }: { relay: RelayBrief; blocked?: boolean }) {
  const t = relayTrack(relay, blocked);
  const at = t.nodes.findIndex((n) => n.ordinal === t.current);
  const hot = t.phase === "waiting" || t.phase === "approval" ? "wait" : t.phase === "broken" ? "bad" : "";
  return (
    <span className="rl-strip" data-phase={t.phase} role="img" aria-label={relayAria(relay, blocked)}>
      {t.before > 0 && <i className="rl-more far">+{t.before}</i>}
      {t.nodes.map((n, i) => [
        i > 0 && <Paws key={`p${n.ordinal}`} tone={t.ball?.to === i && t.ball.from !== null ? (t.phase === "running" ? "step" : "wait") : i <= at ? "ok" : "idle"} />,
        <Badge key={n.ordinal} engine={n.engine} state={n.state} />,
      ])}
      {t.after > 0 && <i className="rl-more far">+{t.after}</i>}
      <b className={`rl-n ${hot}`}>{hot ? phaseLabel(relay, blocked) : relayStep(relay)}</b>
    </span>
  );
}

const Yarn = () => (
  <svg className="rl-yarn" viewBox="0 0 20 20" aria-hidden="true">
    <circle cx="10" cy="10" r="9" />
    <path d="M3.4 7.4Q10 3.4 16.6 7.8M3.6 13Q10 16.8 16.4 12.6M7 3.6Q4.2 10 7.2 16.4" />
  </svg>
);

/** 一段抛物弧。球的水平与竖直位移分两层，只动 transform 与 opacity。 */
function Arc({ tone, ball }: { tone: "ok" | "now" | "wait" | "idle"; ball: "toss" | "hold" | null }) {
  return (
    <span className={`rl-arc ${tone}`} aria-hidden="true">
      <svg viewBox="0 0 100 24" preserveAspectRatio="none"><path d="M0 22Q50 -16 100 22" vectorEffect="non-scaling-stroke" /></svg>
      {ball === "toss" && <>
        {[2, 1, 0].map((g) => <span key={g} className={`rl-x g${g}`}><span className="rl-y">{g ? <i /> : <Yarn />}</span></span>)}
        <svg className="rl-head" viewBox="0 0 8 8"><path d="M1 1L7 4 1 7Z" /></svg>
      </>}
      {ball === "hold" && <span className="rl-hold"><Yarn /></span>}
    </span>
  );
}

/** 运行卡里的接力：毛线球从上一棒抛给当前棒；等人处理时停在弧顶，不再有动画。 */
export function RelayToss({ relay, blocked = false }: { relay: RelayBrief; blocked?: boolean }) {
  const t = relayTrack(relay, blocked);
  return (
    <span className="rl-toss" data-phase={t.phase} role="img" aria-label={relayAria(relay, blocked)}>
      {t.before > 0 && <i className="rl-more ok">+{t.before}</i>}
      {t.nodes.map((n, i) => {
        const mine = t.ball?.to === i, solo = mine && t.ball!.from === null;
        const arc = mine ? (t.phase === "running" ? "now" : "wait") : n.state === "idle" ? "idle" : "ok";
        return [
          i > 0 && <Arc key={`a${n.ordinal}`} tone={arc} ball={mine && !solo ? (t.phase === "running" ? "toss" : "hold") : null} />,
          <span key={n.ordinal} className={`rl-node ${n.state}`} data-leg={n.ordinal}>
            {solo && <span className={t.phase === "running" ? "rl-hop" : "rl-hop still"} aria-hidden="true"><Yarn /></span>}
            <Badge engine={n.engine} state={n.state}>
              {n.state === "now" && !solo && <i className="rl-ripple" aria-hidden="true" />}
              {n.state === "bad" && <svg className="rl-loose" viewBox="0 0 80 20" aria-hidden="true"><path d="M26 9C18 12 12 6 2 13M54 9C62 6 66 17 78 14" /></svg>}
            </Badge>
            <small>{nodeLabel(n, relay)}</small>
          </span>,
        ];
      })}
      {t.after > 0 && <i className="rl-more">+{t.after}</i>}
    </span>
  );
}
