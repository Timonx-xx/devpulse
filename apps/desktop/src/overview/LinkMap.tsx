import { useState, type CSSProperties, type ReactNode } from "react";
import { AgentMark } from "../components/AgentMark";
import { timeAgo, type HubSpaceState, type ProjectView, type Space, type Task, type TaskBrief } from "../api";
import { Icon } from "../components/Icon";
import { SourceMark } from "../components/SessionInfo";
import { agentDisplayName } from "../agent";
import { formatDeviceName } from "../deviceName";
import { buildLinkGraph, type Column, type LinkCounts, type LinkState, type Pick, type ProjectNode, type SpaceNode } from "./linkModel";

export { linkCounts, type Pick } from "./linkModel";

const NODE = 44, GAP = 8, LOGO_H = 104;

/** 一列 n 个节点在高 h 的画布中垂直居中时，各节点的中线。 */
export const midlines = (n: number, h: number) =>
  Array.from({ length: n }, (_, i) => (h - (n * NODE + (n - 1) * GAP)) / 2 + i * (NODE + GAP) + NODE / 2);

export const canvasHeight = (...rows: number[]) => Math.max(LOGO_H, ...rows.map((n) => n * NODE + (n - 1) * GAP));

interface Edge { from: number; to: number; state: LinkState }
const layer = (e: Edge) => (e.state === "waiting" ? 2 : e.state === "running" ? 1 : 0);

/** 连线两端接到节点中线；曲线与圆点轨迹（styles.css 的 route-move）用同一组控制点。 */
function Edges({ edges, height }: { edges: Edge[]; height: number }) {
  const sorted = [...edges].sort((a, b) => layer(a) - layer(b));
  return (
    <div className="route-edges" aria-hidden="true">
      <svg viewBox={`0 0 100 ${height}`} preserveAspectRatio="none">
        {sorted.map((e, i) => <path key={i} className={e.state} d={`M0 ${e.from} C50 ${e.from} 50 ${e.to} 100 ${e.to}`} />)}
      </svg>
      {sorted.filter((e) => e.state).map((e, i) => (
        <i key={i} className={`route-pt ${e.state}`} style={{ "--y0": `${e.from}px`, "--dy": `${e.to - e.from}px` } as CSSProperties} />
      ))}
    </div>
  );
}

function Signal({ counts }: { counts: LinkCounts }) {
  if (counts.waiting) return <i className="route-wait" role="img" aria-label={counts.label} />;
  return counts.running ? <span className="run-dots" role="img" aria-label={counts.label}><i /><i /><i /></span> : null;
}

function Text({ name, caption }: { name: string; caption: string }) {
  return <span className="route-tx"><b>{name}</b><small>{caption}</small></span>;
}

function More<T>({ col, unit, expanded, onToggle }: { col: Column<T>; unit: string; expanded: boolean; onToggle: () => void }) {
  if (!col.expandable) return null;
  return (
    <button type="button" className="route-more" aria-expanded={expanded} onClick={onToggle}>
      {expanded ? "收起" : [`还有 ${col.hidden} 个${unit}`, col.hiddenCounts.label].filter(Boolean).join(" · ")}
    </button>
  );
}

export function LinkMap({
  tasks, briefs, projects, spaces, hubSpaces, activeSpaceId, devices, localId, engines, pick, onPick, onOpenSpace, onAddProject,
}: {
  /** 全部空间的任务与项目：所有任务都在本机执行，不能只画当前空间。 */
  tasks: Task[]; briefs: Record<string, TaskBrief>; projects: ProjectView[];
  spaces: Space[]; hubSpaces: HubSpaceState[]; activeSpaceId: string | null;
  devices: Record<string, string>; localId: string | null; engines: string[];
  pick: Pick; onPick: (p: Pick) => void; onOpenSpace: (id: string) => void; onAddProject: () => void;
}) {
  const [expanded, setExpanded] = useState<{ origins?: boolean; spaces?: boolean; projects?: boolean }>({});
  const toggle = (k: keyof typeof expanded) => setExpanded((e) => ({ ...e, [k]: !e[k] }));
  const g = buildLinkGraph({ tasks, briefs, projects, spaces, hubSpaces, activeSpaceId, devices, localId, pick, expanded });
  const { origins, spaces: sp, projects: pr } = g;
  const slots = (c: Column<unknown>) => c.shown.length + (c.expandable ? 1 : 0);
  const projectSlots = Math.max(1, slots(pr));
  const h = canvasHeight(slots(origins), g.multi ? slots(sp) : 0, projectSlots);
  const mid = h / 2;
  const yo = midlines(slots(origins), h), ys = midlines(slots(sp), h), yp = midlines(projectSlots, h);
  // 所属空间被收起时，连线从「还有 N 个空间」出发。
  const spaceY = (id: string) => { const i = sp.shown.findIndex((s) => s.id === id); return ys[i < 0 ? ys.length - 1 : i]; };
  const projectEdges: Edge[] = pr.shown.length
    ? pr.shown.map((p, i) => ({ from: g.multi ? spaceY(p.spaceId) : mid, to: yp[i], state: p.edge }))
    : [{ from: g.multi && activeSpaceId ? spaceY(activeSpaceId) : mid, to: yp[0], state: "" }];
  const machine = formatDeviceName(localId ? devices[localId] : null, { id: localId, isLocal: true });
  const names = engines.map((e) => agentDisplayName(e));
  const idle = !g.counts.running && !g.counts.waiting;
  const summary = [g.multi && !pick && g.liveSpaces > 1 && `${g.liveSpaces} 个空间`, g.counts.label].filter(Boolean).join(" · ");

  const spaceCaption = (s: SpaceNode) => [
    s.offline && "中心离线",
    (s.counts.running || s.counts.waiting) && s.counts.label,
    !s.current && s.failed && `${s.failed} 异常`,
  ].filter(Boolean).join(" · ") || "空闲";
  const projectCaption = (p: ProjectNode) => [
    p.spaceName, p.counts.running || p.counts.waiting ? p.counts.label : p.lastAt ? timeAgo(p.lastAt) : "暂无任务",
  ].filter(Boolean).join(" · ");
  const spaceName = (id: string) => sp.shown.find((s) => s.id === id)?.name ?? hubSpaces.find((x) => x.space_id === id)?.name ?? "个人空间";
  const spaceBody = (s: SpaceNode): ReactNode => <>
    <span className="route-ic"><Icon name={s.team ? "team" : "user"} size={16} /></span>
    <Text name={s.name} caption={spaceCaption(s)} /><Signal counts={s.counts} />
  </>;

  return (
    <section className="route" aria-label="任务链路">
      <h2 className="ov-sec">任务链路<span className="route-sum">{idle ? "空闲" : summary}</span>
        {pick && <button type="button" className="link route-reset" onClick={() => onPick(null)}>显示全部</button>}
        {engines.length > 0 && <span className="route-engines" role="img" aria-label={`可用 Agent：${names.join("、")}`} title={names.join(" · ")}>
          {engines.slice(0, 5).map((e) => <AgentMark key={e} engine={e} />)}
          {engines.length > 5 && <span>+{engines.length - 5}</span>}
        </span>}
      </h2>
      <div className="route-map">
        <div className={"routes" + (g.multi ? " multi" : "")} style={{ "--route-h": `${h}px` } as CSSProperties}>
          <div className="route-col">
            {origins.shown.map((o) => (
              <div key={o.key} className="route-node origin" title={[o.name, o.caption, o.counts.label].join(" · ")}>
                <span className="route-ic">{o.source ? <SourceMark source={o.source} /> : <Icon name="user" size={16} />}</span>
                <Text name={o.name} caption={o.caption} /><Signal counts={o.counts} />
              </div>
            ))}
            <More col={origins} unit="发起方" expanded={!!expanded.origins} onToggle={() => toggle("origins")} />
          </div>
          <Edges height={h} edges={origins.shown.map((o, i) => ({ from: yo[i], to: mid, state: o.edge }))} />
          <div className="route-hub" title={`本机：${machine}`}>
            <span className="route-logo" aria-hidden="true" />
            <b>{machine}</b>
          </div>
          {g.multi && <>
            <Edges height={h} edges={sp.shown.map((s, i) => ({ from: mid, to: ys[i], state: s.edge }))} />
            <div className="route-col">
              {sp.shown.map((s) => s.current
                ? <div key={s.id} className="route-node space current" aria-current="true" title={`${s.name}（当前空间）· ${spaceCaption(s)}`}>{spaceBody(s)}</div>
                : <button key={s.id} type="button" className="route-node space" title={`切换到「${s.name}」· ${spaceCaption(s)}`} onClick={() => onOpenSpace(s.id)}>{spaceBody(s)}</button>)}
              <More col={sp} unit="空间" expanded={!!expanded.spaces} onToggle={() => toggle("spaces")} />
            </div>
          </>}
          <Edges height={h} edges={projectEdges} />
          <div className="route-col">
            {pr.shown.map((p) => (
              <button key={p.key} type="button" className="route-node project" aria-pressed={p.picked}
                title={[p.name, g.multi && spaceName(p.spaceId), projectCaption(p)].filter(Boolean).join(" · ")}
                onClick={() => onPick(p.picked ? null : { spaceId: p.spaceId, id: p.id })}>
                <span className="route-ic"><Icon name={p.project ? "folder" : "compose"} size={16} /></span>
                <Text name={p.name} caption={projectCaption(p)} />
                {p.engines.length > 0 && <span className="route-agents">{p.engines.map((e) => <AgentMark key={e} engine={e} />)}</span>}
                <Signal counts={p.counts} />
              </button>
            ))}
            {!pr.shown.length && <button type="button" className="route-node project" onClick={onAddProject}>
              <span className="route-ic"><Icon name="plus" size={16} /></span><Text name="添加项目" caption="选择一个本地仓库" />
            </button>}
            <More col={pr} unit="项目" expanded={!!expanded.projects} onToggle={() => toggle("projects")} />
          </div>
        </div>
      </div>
    </section>
  );
}
