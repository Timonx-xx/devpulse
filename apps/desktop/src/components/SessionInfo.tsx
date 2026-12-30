import type { ReactNode } from "react";
import { AgentMark } from "./AgentMark";
import { timeAgo, type TaskDetail, type TaskGlance, type TaskSource } from "../api";
import { plainText, useProgress } from "../progress";
import { BranchLine, DeliveryCard, deliveryOf } from "./DeliveryCard";
import { agentDisplayName } from "../agent";
import { useStore } from "../store";
import { resolveTaskExecutionView } from "../taskState";
import { sourceCaption, sourceLabels, taskSource } from "../taskSource";
import { clock, useNow } from "../time";
import { Avatar } from "./Status";
import { FeishuLogo } from "./SourceBadge";
import { Icon } from "./Icon";
import { workspaceModeLabel } from "../workspaceMode";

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

function Row({ label, icon, title, children }: { label: string; icon?: ReactNode; title?: string; children: ReactNode }) {
  return <div className="si-r" title={title}><small>{label}</small> <span>{icon}<span>{children}</span></span></div>;
}

/** 运行中的当前进展，单独成块；计时与进展同源于实时事件。 */
function RunBox({ taskId, elapsed }: { taskId: string; elapsed: number }) {
  const progress = useProgress(taskId, true, "");
  return <div className="thc-box run">
    <div className="thc-st"><span className="run-dots" aria-hidden="true"><i /><i /><i /></span>当前进展<span className="thc-n-t">{clock(elapsed)}</span></div>
    <div className="thc-progress">{progress ? plainText(progress) : "执行中"}</div>
  </div>;
}

/** 改动与分支去向。工作区干净、读取中、已释放或在其他设备上时，也说明分支和原因。 */
function Changes({ glance, branch, remoteUrl, local }: { glance?: TaskGlance | null; branch: string | null; remoteUrl?: string | null; local: boolean }) {
  if (local && glance && deliveryOf(glance)) return <DeliveryCard glance={glance} branch={glance.branch ?? branch} remoteUrl={remoteUrl} />;
  if (!branch) return null;
  const target = glance?.target_ref && glance.target_ref !== branch ? glance.target_ref : null;
  const note = !local ? "改动详情仅在执行设备上可见" : glance ? "工作区没有改动" : glance === null ? "当前工作区不可用" : "读取改动…";
  return <div className="thc-box thc-git"><BranchLine branch={branch} target={target} copy /><div className="thc-note">{note}</div></div>;
}

/** 右侧栏：任务与位置 → 当前进展 → 改动 → 执行参数，全部平铺，不再分三张卡。 */
export function SessionInfo({ detail, project, glance, remoteUrl, close }: {
  detail: TaskDetail; project: string; glance?: TaskGlance | null; remoteUrl?: string | null; close: () => void;
}) {
  const { task, turns, usage, sessions } = detail;
  const s = sessions.at(-1)!;
  const devices = useStore(x => x.devices);
  const local = useStore(x => x.deviceId) === s.exec_device;
  const agents = useStore(x => x.agents);
  const live = useStore(x => x.live?.[task.id]);
  const last = turns.findLast(t => t.session_id === s.id);
  const bill = usage.find(u => u.turn_id === last?.id);
  const execView = resolveTaskExecutionView(task, s, last, live);
  const now = useNow(execView.shouldTick);
  const clockNow = execView.isStopping ? (execView.frozenAt ?? now) : now;
  const active = execView.isActiveOrStopping && (last?.status === "running" || last?.status === "waiting_input");
  const elapsed = turns.reduce((sum, t) => {
    const end = t.ended_at ?? (active && t === last ? clockNow : null);
    return sum + (end != null && t.started_at != null ? Math.max(0, end - t.started_at) : 0);
  }, 0);
  const src = taskSource(detail);
  const name = src?.name?.trim();
  const status = execView.statusLabel;
  const machine = local ? "本机" : devices[s.exec_device] || "其他设备";
  const fallback = detail.workspace_fallback;
  return <aside aria-label="会话信息" className="sidepanel session-info">
    <header className="si-h">
      <div><h3>{task.title}</h3>
        <p><ProjectDot id={task.project_id} /><span title={devices[s.exec_device]}>{[project, machine, task.last_activity_at && timeAgo(task.last_activity_at)].filter(Boolean).join(" · ")}</span></p></div>
      <button className="btn icon ghost mini" title="关闭" aria-label="关闭会话信息" onClick={close}><Icon name="x" size={14} /></button>
    </header>
    {active && last?.status === "running" && !execView.isStopping && <RunBox taskId={task.id} elapsed={last.started_at ? Math.max(0, clockNow - last.started_at) : 0} />}
    <Changes glance={glance} branch={s.branch} remoteUrl={remoteUrl} local={local} />
    <div className="si-rows">
      <Row label="状态"><span data-state={status}>{status}</span></Row>
      <Row label="累计用时">{turns.some(t => t.started_at != null) ? clock(elapsed) : "—"}</Row>
      <Row label="Agent" icon={<AgentMark engine={s.engine} />}>{agentDisplayName(s.engine, agents)}</Row>
      <Row label="模型">{bill?.model || "未上报"}</Row>
      <Row label="推理强度">{bill?.effort || "未上报"}</Row>
      {MODE[s.workspace_mode] && <Row label="工作区" title={fallback?.reason ?? undefined}>{workspaceModeLabel(s.workspace_mode, !!fallback)}</Row>}
      <Row label="设备">{devices[s.exec_device] || machine}</Row>
      <Row label="来源" icon={src && <SourceMark source={src} />}>{src ? sourceCaption(src) : "未记录"}</Row>
      {name && <Row label="发起人" icon={<Avatar name={name} />}>{name}</Row>}
    </div>
    {fallback && <p className="si-note" title={fallback.branch_protection_notice}>{fallback.reason}</p>}
  </aside>;
}
