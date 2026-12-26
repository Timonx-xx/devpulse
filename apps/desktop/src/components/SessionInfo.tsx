import type { ReactNode } from "react";
import { AgentMark } from "./AgentMark";
import type { TaskDetail, TaskSource } from "../api";
import { agentDisplayName } from "../agent";
import { useStore } from "../store";
import { sourceCaption, sourceLabels, taskSource } from "../taskSource";
import { clock, useNow } from "../time";
import { Avatar, STATUS_TEXT } from "./Status";
import { FeishuLogo } from "./SourceBadge";
import { Icon } from "./Icon";

export function ProjectDot({ id }: { id: string | null }) {
  if (!id) return null;
  const hash = Array.from(id).reduce((h, c) => (31 * h + c.charCodeAt(0)) >>> 0, 0);
  return <i aria-hidden="true" className="project-dot" style={{ background: `var(--series-${1 + hash % 8})` }} />;
}

const icons = { desktop: "device", capsule: "link", requirement: "list", snapshot: "archive" } as const;
export function SourceMark({ source }: { source?: TaskSource | null }) {
  if (!source) return null;
  if (source.kind === "feishu") {
    return (
      <span
        className="source-mark source-mark-feishu"
        data-source="feishu"
        title={sourceCaption(source)}
        role="img"
        aria-label={sourceLabels.feishu}
      >
        <FeishuLogo size={14} title={sourceLabels.feishu} />
      </span>
    );
  }
  const iconName = icons[source.kind];
  if (!iconName) return null;
  return (
    <span
      className="source-mark"
      data-source={source.kind}
      title={sourceLabels[source.kind]}
      role="img"
      aria-label={sourceLabels[source.kind]}
    >
      <Icon name={iconName} size={13} />
    </span>
  );
}

const MODE: Record<string, string> = { worktree: "隔离工作区", empty_dir: "空工作区（免仓库）", in_place: "直接改项目目录", scratch_dir: "临时目录" };

function Line({ icon, title, children }: { icon: ReactNode; title?: string; children: ReactNode }) {
  return <div className="si-r" title={title}>{icon}<span>{children}</span></div>;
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
    <section><h3>环境<button className="btn icon ghost mini" title="关闭" aria-label="关闭会话信息" onClick={close}><Icon name="x" size={14} /></button></h3>
      <Line icon={src ? <SourceMark source={src} /> : <Icon name="user" />}>{src ? sourceCaption(src) : "来源未记录"}</Line>
      {name && <Line icon={<Avatar name={name} />}>{name} <small>发起</small></Line>}
      <Line icon={<AgentMark engine={s.engine} />}>{agentDisplayName(s.engine, agents)} <small>执行</small></Line>
      <Line icon={<Icon name="device" />}>{devices[s.exec_device] || (local ? "本机" : "其他设备")}</Line>
      <Line icon={task.project_id ? <span className="si-d"><ProjectDot id={task.project_id} /></span> : <Icon name="circle" />}>{project}</Line>
      <Line icon={<Icon name="branch" />} title={s.branch ?? undefined}>{s.branch ?? "无分支"}</Line>
      {MODE[s.workspace_mode] && <Line icon={<Icon name="folder" />}>{MODE[s.workspace_mode]}</Line>}
    </section>
    <section><h3>上下文</h3>
      <Line icon={<Icon name="cpu" />}>{bill?.model || <small>模型未上报</small>}</Line>
      <Line icon={<Icon name="gauge" />}><small>推理强度</small> {bill?.effort || "未上报"}</Line>
    </section>
    <section><h3>任务</h3>
      <Line icon={<Icon name="circle" />}><span data-state={status}>{status}</span></Line>
      <Line icon={<Icon name="clock" />}><small>累计用时</small> {turns.some(t => t.started_at != null) ? clock(elapsed) : "—"}</Line>
    </section>
  </aside>;
}
