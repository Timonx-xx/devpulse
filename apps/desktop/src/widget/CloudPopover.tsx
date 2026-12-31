import { useEffect, useState } from "react";
import {
  computePawPips,
  formatCompletedMeta,
  formatElapsedClock,
  type PopoverSide,
  type WidgetPopoverStyle,
  type WidgetTaskItem,
} from "./widgetModel";

const PAW_ROTATIONS = [-14, 11, -9, 13, -11];

function ArrowUpRight() {
  return (
    <svg
      width="12"
      height="12"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
    >
      <path d="M5 11l6-6M6 5h5v5" />
    </svg>
  );
}

export type PopoverTarget =
  | { kind: "task"; task: WidgetTaskItem }
  | { kind: "overflow"; tasks: WidgetTaskItem[] };

interface CloudPopoverProps {
  target: PopoverTarget;
  styleKind: WidgetPopoverStyle;
  side: PopoverSide;
  left: number;
  top: number;
  onMouseEnter: () => void;
  onMouseLeave: () => void;
  onOpenTask: (taskId: string) => void;
}

function toneClassOf(target: PopoverTarget): string {
  const status = target.kind === "task" ? target.task.status : target.tasks[0]?.status;
  if (status === "attention") return "tone-warn";
  if (status === "failed") return "tone-danger";
  if (status === "unread") return "tone-unread";
  return "tone-neutral";
}

/**
 * 方案 A（有机云泡）与方案 B（手作毛线吊牌）：
 * - 纯矢量实色单路径，零矩形卡片框、零顶底栏、零横分隔线
 * - 仅在悬停时挂载，平时零 DOM 与计时器消耗
 */
export function CloudPopover({
  target,
  styleKind,
  side,
  left,
  top,
  onMouseEnter,
  onMouseLeave,
  onOpenTask,
}: CloudPopoverProps) {
  const isRunningTask = target.kind === "task" && target.task.status === "running";
  const [nowMs, setNowMs] = useState(() => Date.now());

  // 仅在悬停运行中毛球时按秒刷新耗时，其余态零定时器
  useEffect(() => {
    setNowMs(Date.now());
    if (!isRunningTask) return;
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(id);
  }, [isRunningTask, target.kind === "task" ? target.task.id : "overflow"]);

  const tone = toneClassOf(target);
  const isRight = side === "right";
  const clickTaskId = target.kind === "task" ? target.task.id : target.tasks[0]?.id;

  let title = "";
  let row1Right: React.ReactNode = null;
  let row2Left = "";
  let row2Right: React.ReactNode = null;

  if (target.kind === "overflow") {
    const first = target.tasks[0];
    const attCount = target.tasks.filter((t) => t.status === "attention").length;
    const failCount = target.tasks.filter((t) => t.status === "failed").length;
    title = `其余 ${target.tasks.length} 个任务`;
    row1Right = attCount > 0 ? (
      <span className="txt-warn">
        <i className="dot dot-att" />
        {attCount} 待审批
      </span>
    ) : failCount > 0 ? (
      <span className="txt-danger">
        <i className="dot dot-fail" />
        {failCount} 失败
      </span>
    ) : (
      <span>并行中</span>
    );
    row2Left = first ? first.title : "点击打开主界面查看";
    row2Right = (
      <span className="txt-run">
        去查看 <ArrowUpRight />
      </span>
    );
  } else {
    const t = target.task;
    title = t.title;
    if (t.status === "running") {
      row1Right = formatElapsedClock(t.started_at, nowMs);
      row2Left = t.step || "正在执行任务…";
      const paws = computePawPips(t.progress_done, t.progress_total);
      row2Right = paws ? (
        <span className="paw-progress" aria-label={`进度 ${paws.label}`}>
          {paws.pips.map((done, i) => (
            <svg
              key={i}
              className={`paw-pip ${done ? "is-done" : "is-todo"}`}
              width="12"
              height="12"
              viewBox="0 0 25 25"
              style={{ transform: `rotate(${PAW_ROTATIONS[i % PAW_ROTATIONS.length]}deg)` }}
              aria-hidden="true"
            >
              <use href="#wgt-miaomo-paw" />
            </svg>
          ))}
          <em className="paw-num">{paws.label}</em>
        </span>
      ) : (
        <span className="txt-run">
          查看 <ArrowUpRight />
        </span>
      );
    } else if (t.status === "attention") {
      row1Right = (
        <span className="txt-warn">
          <i className="dot dot-att" />
          {t.is_bot ? "待回答" : "待审批"}
        </span>
      );
      row2Left = t.step || "等待你确认后继续";
      row2Right = (
        <span className="txt-warn">
          去确认 <ArrowUpRight />
        </span>
      );
    } else if (t.status === "failed") {
      row1Right = (
        <span className="txt-danger">
          <i className="dot dot-fail" />
          {t.exit_code != null ? `退出码 ${t.exit_code}` : "执行失败"}
        </span>
      );
      row2Left = t.step || "进程异常中断";
      row2Right = (
        <span className="txt-danger">
          看报错 <ArrowUpRight />
        </span>
      );
    } else {
      const hasDiff = (t.additions ?? 0) > 0 || (t.deletions ?? 0) > 0;
      row1Right = hasDiff ? (
        <span className="hp-diff">
          <em className="d-add">+{t.additions ?? 0}</em>
          <em className="d-del">-{t.deletions ?? 0}</em>
        </span>
      ) : (
        <span className="txt-run">
          <i className="dot dot-unread" />
          已完成
        </span>
      );
      row2Left = formatCompletedMeta(t, nowMs);
      row2Right = (
        <span className="txt-run">
          看改动 <ArrowUpRight />
        </span>
      );
    }
  }

  const content = (
    <div className={styleKind === "hangtag" ? "tag-content" : "cloud-content"}>
      <div className="cl-row1">
        <b className="cl-title">{title}</b>
        <span className="cl-r1">{row1Right}</span>
      </div>
      <div className="cl-row2">
        <span className="cl-l2">{row2Left}</span>
        <span className="cl-r2">{row2Right}</span>
      </div>
    </div>
  );

  return (
    <div
      className="wgt-pop-wrap"
      style={{ left, top }}
      onMouseEnter={onMouseEnter}
      onMouseLeave={onMouseLeave}
      onClick={() => {
        if (clickTaskId) onOpenTask(clickTaskId);
      }}
      role="button"
      tabIndex={0}
      aria-label={`打开任务 ${title}`}
      onKeyDown={(e) => {
        if ((e.key === "Enter" || e.key === " ") && clickTaskId) {
          e.preventDefault();
          onOpenTask(clickTaskId);
        }
      }}
    >
      {styleKind === "hangtag" ? (
        <div
          className={`tag-pop ${tone}${isRight ? " is-right" : ""}`}
          data-testid="widget-popover-hangtag"
        >
          <svg
            className="tag-bg-svg"
            viewBox="0 0 300 108"
            preserveAspectRatio="none"
            aria-hidden="true"
          >
            <g transform={isRight ? "translate(300 0) scale(-1 1)" : undefined}>
              <use href="#wgt-organic-hangtag" className="tag-shape" />
              <circle cx="268" cy="54" r="9" className="tag-grommet" />
              <circle cx="268" cy="54" r="4.6" className="tag-hole" />
              <g className="cloud-paw-wm" transform="translate(22 68) rotate(-18) scale(0.72)">
                <use href="#wgt-miaomo-paw" />
              </g>
            </g>
          </svg>
          {content}
        </div>
      ) : (
        <div
          className={`cloud-pop ${tone}${isRight ? " is-right" : ""}`}
          data-testid="widget-popover-cloud"
        >
          <svg
            className="cloud-bg-svg"
            viewBox="0 0 300 112"
            preserveAspectRatio="none"
            aria-hidden="true"
          >
            <g transform={isRight ? "translate(300 0) scale(-1 1)" : undefined}>
              <use href="#wgt-organic-cloud" className="cloud-shape" />
              <g className="cloud-paw-wm" transform="translate(242 22) rotate(18) scale(0.76)">
                <use href="#wgt-miaomo-paw" />
              </g>
              <circle cx="277" cy="60" r="5.5" className="cloud-eyelet" />
              <circle cx="277" cy="60" r="2.6" className="cloud-knot" />
            </g>
          </svg>
          {content}
        </div>
      )}
    </div>
  );
}
