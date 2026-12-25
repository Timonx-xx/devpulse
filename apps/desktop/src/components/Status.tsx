import type { TaskStatus } from "../api";
import { Icon } from "./Icon";

export const STATUS_TEXT: Record<TaskStatus, string> = { active: "进行中", attention: "待处理", stopped: "已停止", done: "已完成" };

export function StatusIcon({ status }: { status: TaskStatus }) {
  if (status === "active") return <span className="spin" role="img" aria-label="进行中" />;
  if (status === "stopped") return <Icon name="stop" size={14} className="s-stopped" />;
  return <Icon name={status === "attention" ? "alert" : "checkCircle"} className={"s-" + status} />;
}

export type NavTone = "attention" | "unread" | "running";

/** 导航指示灯，全站统一：黄=需注意，蓝=未读，绿=运行。必须带悬停说明；更新提示不用灯。 */
export function NavLight({ tone, label }: { tone: NavTone; label: string }) {
  return <span className={"dot nav-light nl-" + tone} role="img" aria-label={label} title={label} />;
}

/** 加载态：三点波浪加扫光文字，全站统一。 */
export function Loading({ children = "加载中" }: { children?: string }) {
  return <span className="loading" role="status"><span className="run-dots" aria-hidden="true"><i /><i /><i /></span><span className="shimmer">{children}</span></span>;
}

export function Avatar({ name, online }: { name: string; online?: boolean }) {
  let h = 0;
  for (const c of name) h = (h * 31 + c.codePointAt(0)!) % 360;
  return (
    <span className="avatar" style={{ "--h": h } as React.CSSProperties} aria-hidden="true">
      {[...name.trim()][0]?.toUpperCase() ?? "?"}
      {online !== undefined && <i className={online ? "on" : ""} />}
    </span>
  );
}
