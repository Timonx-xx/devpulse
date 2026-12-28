import { useEffect, useState, type ReactNode } from "react";
import type { TaskStatus } from "../api";
import { Icon, type IconName } from "./Icon";

export const STATUS_TEXT: Record<TaskStatus, string> = { active: "进行中", attention: "待处理", stopped: "已停止", done: "已完成" };

export type NavTone = "attention" | "unread" | "running";

/** 导航指示灯，全站统一：黄点=需注意，蓝点=未读，蓝三点=运行。必须带悬停说明；更新提示不用灯。 */
export function NavLight({ tone, label }: { tone: NavTone; label: string }) {
  return <span className={"dot nav-light nl-" + tone} role="img" aria-label={label} title={label}>{tone === "running" && <><i /><i /><i /></>}</span>;
}

/** 延迟显影守卫：等待不足 200ms 不显示加载骨架，避免闪烁。 */
export function useDelayedShow(active: boolean, delayMs = 200): boolean {
  const [show, setShow] = useState(false);
  useEffect(() => {
    if (!active) { setShow(false); return; }
    const timer = window.setTimeout(() => setShow(true), delayMs);
    return () => window.clearTimeout(timer);
  }, [active, delayMs]);
  return active && show;
}

/** 加载态：三点波浪加扫光文字，全站统一。 */
export function Loading({ children = "加载中" }: { children?: string }) {
  return <span className="loading" role="status"><span className="run-dots" aria-hidden="true"><i /><i /><i /></span><span className="shimmer">{children}</span></span>;
}

/** 区域首次加载骨架屏（默认延迟 200ms 出现，防闪屏）。 */
export function SkeletonList({ rows = 4, delayMs = 200, label = "加载中" }: { rows?: number; delayMs?: number; label?: string }) {
  const show = useDelayedShow(true, delayMs);
  if (!show) return <div className="skel-list skel-placeholder" aria-busy="true" aria-label={label} />;
  return (
    <div className="skel-list" role="status" aria-busy="true" aria-label={label}>
      {Array.from({ length: rows }, (_, i) => (
        <div key={i} className="skel-card" aria-hidden="true">
          <div className="skel skel-title" />
          <div className="skel skel-line" />
        </div>
      ))}
    </div>
  );
}

/** 全站统一空态：图标、标题、一句说明、最多一个动作。 */
export function EmptyState({
  icon,
  title,
  description,
  action,
  className,
}: {
  icon: IconName;
  title: string;
  description?: string;
  action?: ReactNode;
  className?: string;
}) {
  return (
    <div className={"empty-state" + (className ? ` ${className}` : "")}>
      <Icon name={icon} size={22} />
      <b>{title}</b>
      {description && <p>{description}</p>}
      {action && <div className="empty-state-act">{action}</div>}
    </div>
  );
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
