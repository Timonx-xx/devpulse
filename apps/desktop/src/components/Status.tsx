import type { TaskStatus } from "../api";
import { Icon } from "./Icon";

export const STATUS_TEXT: Record<TaskStatus, string> = { active: "进行中", attention: "待处理", stopped: "已停止", done: "已完成" };

export function StatusIcon({ status }: { status: TaskStatus }) {
  if (status === "active") return <span className="spin" role="img" aria-label="进行中" />;
  if (status === "stopped") return <Icon name="stop" size={14} className="s-stopped" />;
  return <Icon name={status === "attention" ? "alert" : "checkCircle"} className={"s-" + status} />;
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
