import type { TaskDetail, TaskSource } from "../api";
import { agentDisplayName } from "../agent";
import { useStore } from "../store";
import { sourceLabels, taskSource } from "../taskSource";
import { clock, useNow } from "../time";
import { Avatar, STATUS_TEXT } from "./Status";
import { Icon } from "./Icon";

export function AgentMark({ engine }: { engine?: string }) {
  if (!engine) return null;
  const glyph: Record<string, string> = { codex: "Cx", claude: "Cl", antigravity: "A", grok: "G", opencode: "Oc" };
  return <span aria-hidden="true" className="agent-mark" data-engine={engine}>{glyph[engine] ?? engine.slice(0, 1).toUpperCase()}</span>;
}

export function ProjectDot({ id }: { id: string | null }) {
  if (!id) return null;
  const hash = Array.from(id).reduce((h, c) => (31 * h + c.charCodeAt(0)) >>> 0, 0);
  return <i aria-hidden="true" className="project-dot" style={{ background: `var(--g${1 + hash % 8})` }} />;
}

const icons = { feishu: "relay", desktop: "device", capsule: "link", requirement: "list", snapshot: "archive" } as const;
export function SourceMark({ source }: { source?: TaskSource | null }) {
  if (!source || !icons[source.kind]) return null;
  return <span className="source-mark" data-source={source.kind} title={sourceLabels[source.kind]} role="img" aria-label={sourceLabels[source.kind]}>
    <Icon name={icons[source.kind]} size={13} />
  </span>;
}

export function SessionInfo({ detail, project, close }: { detail: TaskDetail; project: string; close: () => void }) {
  const { task, turns, usage, sessions } = detail;
  const s = sessions.at(-1)!;
  const devices = useStore(x => x.devices);
  const local = useStore(x => x.deviceId) === s.exec_device;
  const agents = useStore(x => x.agents);
  const last = turns.findLast(t => t.session_id === s.id);
  const bill = usage.find(u => u.turn_id === last?.id);
  const active = !task.archived_at && (task.status === "active" || task.status === "attention") &&
    (last?.status === "running" || last?.status === "waiting_input");
  const now = useNow(active);
  const elapsed = turns.reduce((sum, t) => {
    const end = t.ended_at ?? (active && t === last ? now : null);
    return sum + (end != null && t.started_at != null ? Math.max(0, end - t.started_at) : 0);
  }, 0);
  const src = taskSource(detail);
  const name = src?.name?.trim();

  const status = task.archived_at ? "已归档" : task.status === "done" || task.status === "stopped" ? STATUS_TEXT[task.status]
    : last?.status === "failed" ? "执行失败" : last?.status === "waiting_input" || s.status === "waiting_input" ? "等待审批" : STATUS_TEXT[task.status];
  return <aside aria-label="会话信息" className="sidepanel session-info">
    <div className="sp-h"><b>会话信息</b><div className="spacer" /><button className="btn icon ghost" aria-label="关闭会话信息" onClick={close}><Icon name="x" /></button></div>
    <section><h3>环境</h3><dl>
      <dt>发起人</dt><dd><SourceMark source={src} />{src ? sourceLabels[src.kind] : "来源未记录"}
        {src?.group && <div>{src.group}</div>}
        {name && <div className="source-person"><Avatar name={name} />{name}</div>}
      </dd>
      <dt>Agent 执行</dt><dd><AgentMark engine={s.engine} />{agentDisplayName(s.engine, agents)}</dd>
      <dt>机器</dt><dd>{devices[s.exec_device] || (local ? "本机" : "其他设备")}</dd>
      <dt>项目</dt><dd><ProjectDot id={task.project_id} />{project}</dd>
      <dt>分支</dt><dd><code>{s.branch ?? "—"}</code></dd>
    </dl></section>
    <section><h3>上下文</h3><dl>
      <dt>模型</dt><dd>{bill?.model || "未上报"}</dd>
      <dt>推理强度</dt><dd>{bill?.effort || "未上报"}</dd>
    </dl></section>
    <section><h3>任务</h3><dl>
      <dt>状态</dt><dd data-state={status}>{status}</dd>
      <dt>累计用时</dt><dd>{turns.some(t => t.started_at != null) ? clock(elapsed) : "—"}</dd>
    </dl></section>
  </aside>;
}
