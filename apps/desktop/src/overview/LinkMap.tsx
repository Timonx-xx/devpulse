import { needsConfirmation } from "../taskGroups";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { HubState, ProjectView, SyncStatus, Task, TaskBrief } from "../api";
import { actions, onPulse } from "../store";
import { Icon } from "../components/Icon";
import { Avatar } from "../components/Status";
import { clock } from "../time";
import { LAP, fly } from "./comets";

export type Pick = { kind: "device" | "project"; id: string } | null;
export interface Mate { id: string; name: string; active: number }

/*
 * 上层是执行主线：我 → 本机的 codex（逐个任务） → 项目；代码只在这里流动。
 * 下层是状态支线：团队中心连着同事，同步仓连着我的其他设备；只传状态，用虚线表示，未启用时留出入口。
 */
const W = 820, L = 150, CX = 262, CW = 300, RX = 656, RW = 164;
const HUB = CX + 73, SYNC = CX + CW - 73, NW = 146, ROW = 48, TASKS = 3, SIDE = 4;
const calm = window.matchMedia("(prefers-reduced-motion: reduce)");
const flat = (x1: number, y1: number, x2: number, y2: number) => { const m = (x1 + x2) / 2; return `M${x1} ${y1}C${m} ${y1} ${m} ${y2} ${x2} ${y2}`; };

export function LinkMap({ tasks, briefs, projects, me, mates, devices, localId, hub, sync, agentLabel = "Codex", model, now, pick, onPick, onAddProject }: {
  tasks: Task[]; briefs: Record<string, TaskBrief>; projects: ProjectView[]; me: string; mates: Mate[]; devices: Record<string, string>; localId: string | null;
  hub: HubState | null; sync: SyncStatus | null; agentLabel?: string; model: string; now: number; pick: Pick; onPick: (p: Pick) => void; onAddProject: () => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const layer = useRef<HTMLDivElement>(null);
  const paths = useRef(new Map<string, SVGPathElement>());
  const [scale, setScale] = useState(1);
  useLayoutEffect(() => {
    const ro = new ResizeObserver(([e]) => setScale(Math.min(1.1, e.contentRect.width / W)));
    ro.observe(box.current!);
    return () => ro.disconnect();
  }, []);

  // 一次性的流光只留给三件事：需要确认、回合结束（都回到我这里）、同步完成（流向其他设备）
  useEffect(() => {
    const last = new Map<string, number>();
    const send = (key: string, tone: string, back = false) => {
      const path = paths.current.get(key);
      const t = performance.now();
      if (!path || !layer.current || calm.matches || document.hidden || t - (last.get(key) ?? -LAP) < 1500) return;
      last.set(key, t);
      fly(layer.current, { path, tone, back }, [0, 1], 1100 + path.getTotalLength() * 4, false);
    };
    let later: ReturnType<typeof setTimeout> | undefined;
    const off = onPulse((e) => {
      if (e.kind !== "sync") return send("me", e.kind === "ask" ? "ask" : "", true);
      send("sync", "");
      clearTimeout(later);
      later = setTimeout(() => paths.current.forEach((_, k) => k.startsWith("o:") && send(k, "")), 1300);
    });
    return () => { off(); clearTimeout(later); };
  }, []);

  const devOf = (t: Task) => briefs[t.id]?.exec_device;
  const mine = (t: Task) => (devOf(t) ?? localId) === localId;
  const busy = tasks.filter((t) => mine(t) && (t.status === "active" || needsConfirmation(t, briefs[t.id]))).sort((a, b) => Number(b.status === "attention") - Number(a.status === "attention") || b.last_activity_at - a.last_activity_at);
  const rows = busy.slice(0, TASKS);
  const running = busy.filter((t) => t.status === "active").length;
  const asking = busy.length - running;

  const score = new Map<string, { n: number; active: number; last: number; local: boolean }>();
  for (const p of projects) score.set(p.id, { n: 0, active: 0, last: p.created_at, local: false });
  for (const t of tasks) {
    const s = t.project_id ? score.get(t.project_id) : undefined;
    if (!s) continue;
    s.n++; s.active += t.status === "active" ? 1 : 0; s.last = Math.max(s.last, t.last_activity_at); s.local ||= mine(t);
  }
  const allP = [...projects].sort((a, b) => { const x = score.get(a.id)!, y = score.get(b.id)!; return Number(rows.some((t) => t.project_id === b.id)) - Number(rows.some((t) => t.project_id === a.id)) || y.active - x.active || y.last - x.last; });
  const P = allP.slice(0, SIDE);
  // 与任务行同序，减少交叉
  P.sort((a, b) => { const i = (p: ProjectView) => { const k = rows.findIndex((t) => t.project_id === p.id); return k < 0 ? 9 : k; }; return i(a) - i(b); });
  const others = Object.keys(devices).filter((d) => d !== localId).map((id) => {
    const on = tasks.filter((t) => devOf(t) === id && t.status === "active");
    return { id, name: devices[id], active: on.length, where: projects.find((p) => p.id === on[0]?.project_id)?.name, last: Math.max(0, ...tasks.filter((t) => devOf(t) === id).map((t) => t.last_activity_at)) };
  }).sort((a, b) => b.active - a.active || b.last - a.last);
  const O = others.slice(0, 3), M = mates.slice(0, 3);

  // 布局
  const cardH = 92 + rows.length * 31 + (busy.length > TASKS ? 20 : 0) + 7;
  const topH = Math.max(cardH, Math.max(1, P.length) * ROW, 110);
  const cy = topH / 2, cardY = cy - cardH / 2;
  const rowY = (i: number) => cardY + 92 + i * 31 + 15;
  const pY = (i: number) => cy + (i - (P.length - 1) / 2) * ROW;
  const lowH = Math.max(M.length, O.length, 1) * ROW + 6;
  const ly = topH + 50 + lowH / 2;
  const sideY = (i: number, n: number) => ly + (i - (n - 1) / 2) * ROW;
  const H = topH + 50 + Math.max(lowH, 86);
  const hubOn = !!hub?.connected, syncOn = !!sync?.enabled;

  const litDev = (id: string | null) => !pick || (pick.kind === "device" ? pick.id === id : tasks.some((t) => devOf(t) === id && t.project_id === pick.id));
  const litProj = (id: string) => !pick || (pick.kind === "project" ? pick.id === id : tasks.some((t) => devOf(t) === pick.id && t.project_id === id));
  const litTask = (t: Task) => !pick || (pick.kind === "project" ? t.project_id === pick.id : pick.id === localId);
  type E = { key: string; d: string; cls: string; lit: boolean };
  const edges: E[] = [
    { key: "me", d: flat(L, cy, CX, cy), cls: running ? "on" : asking ? "ask" : "", lit: !pick || litDev(localId) },
    ...P.flatMap((p, i): E[] => (rows.some((t) => t.project_id === p.id) || !score.get(p.id)!.local ? [] : [{ key: "p:" + p.id, d: flat(CX + CW, cardY + 70, RX, pY(i)), cls: "", lit: litProj(p.id) && litDev(localId) }])),
    ...rows.flatMap((t, i): E[] => { const k = P.findIndex((p) => p.id === t.project_id); return k < 0 ? [] : [{ key: "t:" + t.id, d: flat(CX + CW, rowY(i), RX, pY(k)), cls: t.status === "attention" ? "ask" : "on", lit: litTask(t) }]; }),
    { key: "hub", d: `M${HUB} ${cardY + cardH}V${ly - 23}`, cls: "meta" + (hubOn ? "" : " off"), lit: !pick },
    { key: "sync", d: `M${SYNC} ${cardY + cardH}V${ly - 23}`, cls: "meta" + (syncOn ? "" : " off"), lit: !pick || (pick.kind === "device" && pick.id !== localId) },
    ...M.map((m, i) => ({ key: "m:" + m.id, d: flat(HUB - NW / 2, ly, L, sideY(i, M.length)), cls: "meta", lit: !pick })),
    ...O.map((o, i) => ({ key: "o:" + o.id, d: flat(SYNC + NW / 2, ly, RX, sideY(i, O.length)), cls: "meta", lit: litDev(o.id) })),
  ];
  // 执行中的连线循环流光；路径或状态不变时不重建
  const flying = edges.filter((e) => e.cls === "on" && e.lit);
  const flights = flying.map((e) => e.key + e.d).join("|");
  useEffect(() => {
    if (!layer.current || calm.matches) return;
    const out = flying.filter((e) => e.key !== "me");
    const clear = flying.flatMap((e) => {
      const path = paths.current.get(e.key);
      if (!path) return [];
      const at = e.key === "me" ? 0 : 0.44 + out.indexOf(e) * 0.07;
      return [fly(layer.current!, { path, tone: "" }, [at, at + 0.4], LAP, true)];
    });
    return () => clear.forEach((f) => f());
  }, [flights]);
  const toggle = (kind: "device" | "project", id: string) => onPick(pick?.id === id ? null : { kind, id });
  const at = (left: number, y: number, width: number, height: number) => ({ left, top: y - height / 2, width, height });
  const dim = (ok: boolean) => (ok ? "" : " dim");

  return (
    <section className="lmap" aria-label="链路">
      <div className="lmap-top"><b>任务分布</b>{pick ? <button className="link" onClick={() => onPick(null)}>显示全部</button> : <span className="lm-key"><i />执行<i className="meta" />只同步状态</span>}</div>
      <div className="lmap-box" ref={box} style={{ height: H * scale + 21 }}>
        <div className="lmap-stage" style={{ width: W, height: H, transform: `translateX(-50%) scale(${scale})` }}>
          <svg width={W} height={H} aria-hidden="true">
            {edges.map((e) => <path key={e.key} ref={(el) => { if (el) paths.current.set(e.key, el); else paths.current.delete(e.key); }} d={e.d} className={`lm-edge ${e.cls}${dim(e.lit)}`} />)}
          </svg>
          <div className="lm-comets" ref={layer} aria-hidden="true" />

          <div className={"lm-node" + dim(!pick || litDev(localId))} style={at(0, cy, L, 46)}>
            <Avatar name={me} /><span className="lm-t"><b>{me}</b><small className={asking ? "warn" : ""}>{asking ? `${asking} 件等你处理` : running ? "任务进行中" : "可新建任务"}</small></span>
          </div>

          <div className={"lm-card" + (running ? " run" : "") + (pick?.id === localId ? " pin" : "") + dim(litDev(localId))} style={{ left: CX, top: cardY, width: CW, height: cardH }}>
            <button className="lm-dev" aria-pressed={pick?.id === localId} title="只看本机执行的任务" onClick={() => localId && toggle("device", localId)}>
              <span className="lm-ic"><Icon name="device" size={18} /></span><span className="lm-t"><b>{(localId && devices[localId]) || "本机"}</b><small>代码和会话保留在本机</small></span>
            </button>
            <div className="lm-agent"><span className="lm-beat"><Icon name="terminal" size={14} /></span><b>{agentLabel}</b><small>{model}</small><em>{running ? `${running} 个执行中` : asking ? "等待确认" : "空闲"}</em></div>
            {rows.map((t) => {
              const s = briefs[t.id]?.started_at;
              return (
                <button key={t.id} className={"lm-task" + dim(litTask(t))} title={t.title} onClick={() => actions.go({ kind: "task", id: t.id })}>
                  {t.status === "attention" ? <span className="dot dot-w" /> : <span className="lm-live" />}<b>{t.title}</b><small>{t.status === "attention" ? "等你" : s ? clock(now - s) : ""}</small>
                </button>
              );
            })}
            {busy.length > TASKS && <span className="lm-rest">还有 {busy.length - TASKS} 个任务</span>}
          </div>

          {P.map((p, i) => {
            const s = score.get(p.id)!;
            return (
              <button key={p.id} className={"lm-node p" + (pick?.id === p.id ? " pin" : "") + dim(litProj(p.id))} aria-pressed={pick?.id === p.id} title={`只看 ${p.name} 的任务`} style={at(RX, pY(i), RW, 38)} onClick={() => toggle("project", p.id)}>
                <Icon name="folder" size={17} /><span className="lm-t"><b>{p.name}</b></span>{s.active > 0 && <span className="lm-live" />}<small title={`${s.n} 个任务${s.active ? `，${s.active} 个进行中` : ""}`}>{s.active || s.n || ""}</small>
              </button>
            );
          })}
          {P.length === 0 && <button className="lm-node p ghost" style={at(RX, cy, RW, 38)} onClick={onAddProject}><Icon name="plus" /><span className="lm-t"><b>添加项目</b></span></button>}
          {allP.length > P.length && <span className="lm-more" style={{ left: RX, width: RW, top: pY(P.length - 1) + 22 }}>还有 {allP.length - P.length} 个项目</span>}

          <button className={"lm-node" + (hubOn ? "" : " ghost") + dim(!pick)} style={at(HUB - NW / 2, ly, NW, 46)} onClick={() => actions.go({ kind: "team", connect: !hubOn })}>
            <Icon name="team" size={17} /><span className="lm-t"><b>{hubOn && hub?.name ? hub.name : "团队中心"}</b><small>{hubOn ? "已连接" : "创建或加入团队"}</small></span>
          </button>
          <button className={"lm-node" + (syncOn ? "" : " ghost") + (sync?.last_error ? " bad" : "") + dim(!pick || pick.kind === "device")} style={at(SYNC - NW / 2, ly, NW, 46)} onClick={() => actions.go({ kind: "settings", pane: "sync" })}>
            <Icon name="refresh" size={16} /><span className="lm-t"><b>同步仓</b><small>{!syncOn ? "未启用，去设置" : sync?.last_error ? "上次同步失败" : sync?.last_ok_at ? `${new Date(sync.last_ok_at).toTimeString().slice(0, 5)} 已同步` : "等待首次同步"}</small></span>
          </button>
          {hubOn && M.map((m, i) => (
            <div key={m.id} className={"lm-node s" + dim(!pick)} style={at(0, sideY(i, M.length), L, 40)}><Avatar name={m.name} /><span className="lm-t"><b>{m.name}</b><small>{m.active ? `${m.active} 个进行中` : "空闲"}</small></span></div>
          ))}
          {O.map((o, i) => (
            <button key={o.id} className={"lm-node s" + (pick?.id === o.id ? " pin" : "") + dim(litDev(o.id))} aria-pressed={pick?.id === o.id} title="只看这台设备上的任务" style={at(RX, sideY(i, O.length), RW, 40)} onClick={() => toggle("device", o.id)}>
              <Icon name="device" size={17} /><span className="lm-t"><b>{o.name}</b><small>{o.active ? (o.where ? `正在改 ${o.where}` : `${o.active} 个进行中`) : "空闲"}</small></span>
            </button>
          ))}
        </div>
      </div>
    </section>
  );
}
