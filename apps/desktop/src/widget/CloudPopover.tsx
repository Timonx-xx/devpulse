import { useEffect, useId, useState } from "react";
import { agentDisplayName } from "../agent";
import { ROLE_LABEL } from "../relay";
import { phaseLabel, relayStep } from "../relayTrack";
import { MiaomoPawGlyph, ORGANIC_CLOUD_PATH, ORGANIC_HANGTAG_PATH } from "./CatStage";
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
  | { kind: "task"; task: WidgetTaskItem; /** 指向接力的第几棒 */ leg?: number }
  | { kind: "overflow"; tasks: WidgetTaskItem[] }
  | { kind: "idle" };

interface CloudPopoverProps {
  target: PopoverTarget;
  styleKind: WidgetPopoverStyle;
  side: PopoverSide;
  left: number;
  top: number;
  isDark: boolean;
  onMouseEnter: () => void;
  onMouseLeave: () => void;
  onOpenTask: (taskId: string | null, action?: string | null) => void;
}

function PawPips({ pips, label }: { pips: boolean[]; label: string }) {
  return (
    <span className="paw-progress" aria-label={`进度 ${label}`}>
      {pips.map((done, i) => (
        <svg
          key={i}
          className={`paw-pip ${done ? "is-done" : "is-todo"}`}
          width="12"
          height="12"
          viewBox="0 0 25 25"
          style={{ transform: `rotate(${PAW_ROTATIONS[i % PAW_ROTATIONS.length]}deg)` }}
          aria-hidden="true"
        >
          <MiaomoPawGlyph />
        </svg>
      ))}
      <em className="paw-num">{label}</em>
    </span>
  );
}

function toneClassOf(target: PopoverTarget): string {
  if (target.kind === "idle") return "tone-idle";
  const status = target.kind === "task" ? target.task.status : target.tasks[0]?.status;
  if (status === "attention") return "tone-warn";
  if (status === "failed") return "tone-danger";
  if (status === "unread") return "tone-unread";
  return "tone-neutral";
}

/**
 * 方案 A（有机云泡）与方案 B（手作毛线吊牌）：
 * - 全部 SVG 路径与软阴影内联在当前 SVG 内部（零跨 SVG <use>、零 HTML filter: drop-shadow WebKit 丢层坑）
 * - 纯矢量实色单路径，零矩形卡片框、零顶底栏、零横分隔线
 * - 仅在悬停时挂载，平时零 DOM 与计时器消耗
 */
export function CloudPopover({
  target,
  styleKind,
  side,
  left,
  top,
  isDark,
  onMouseEnter,
  onMouseLeave,
  onOpenTask,
}: CloudPopoverProps) {
  const uid = useId().replace(/[^a-zA-Z0-9_-]/g, "");
  const shadowId = `${uid}-pop-sh`;
  const isRunningTask = target.kind === "task" && target.task.status === "running";
  const [nowMs, setNowMs] = useState(() => Date.now());

  // 仅在悬停运行中毛球时按秒刷新耗时，其余态零定时器
  useEffect(() => {
    setNowMs(Date.now());
    if (!isRunningTask) return;
    const id = setInterval(() => setNowMs(Date.now()), 1000);
    return () => clearInterval(id);
  }, [isRunningTask, target.kind === "task" ? target.task.id : target.kind]);

  const tone = toneClassOf(target);
  const isRight = side === "right";

  const handleActivate = () => {
    if (target.kind === "idle") {
      onOpenTask(null, "new_task");
      return;
    }
    const id = target.kind === "task" ? target.task.id : target.tasks[0]?.id ?? null;
    onOpenTask(id, null);
  };

  let title = "";
  let row1Right: React.ReactNode = null;
  let row2Left = "";
  let row2Right: React.ReactNode = null;

  if (target.kind === "idle") {
    title = "Miaomo 蜷在静处";
    row1Right = (
      <span className="txt-idle">
        <i className="dot dot-idle" />
        空闲中
      </span>
    );
    row2Left = "暂无进行中任务，随时开工";
    row2Right = (
      <span className="txt-run">
        去派活 <ArrowUpRight />
      </span>
    );
  } else if (target.kind === "overflow") {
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
        <PawPips pips={paws.pips} label={paws.label} />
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

  const relay = target.kind === "task" ? target.task.relay : null;
  if (target.kind === "task" && relay) {
    const t = target.task, blocked = t.status === "attention", at = target.leg ?? relay.current;
    const leg = relay.legs[at - 1], name = leg ? agentDisplayName(leg.engine) : "";
    const role = leg ? ROLE_LABEL[leg.role] : "";
    const tone = blocked ? "txt-warn" : t.status === "failed" ? "txt-danger" : "txt-run";
    title = `接力 ${relayStep(relay)} · ${t.title}`;
    if (t.status !== "running" && t.status !== "unread") row1Right = <span className={tone}><i className={`dot ${blocked ? "dot-att" : "dot-fail"}`} />{phaseLabel(relay, blocked)}</span>;
    row2Left = relay.status === "done" ? `${relay.legs.length} 棒全部完成`
      : at < relay.current ? `第 ${at} 棒 ${name} · ${role}已完成`
        : at > relay.current ? `第 ${at} 棒 ${name} · 待${role}`
          : t.status === "running" ? `${name} ${role}中${t.step ? ` · ${t.step}` : ""}` : t.step || phaseLabel(relay, blocked);
    // 爪印数的是棒次，不是当前棒内的步骤
    const paws = computePawPips(relay.status === "done" ? relay.legs.length : relay.current, relay.legs.length);
    if (t.status === "failed") row2Right = <span className={tone}>去处理 <ArrowUpRight /></span>;
    if (paws && t.status !== "attention" && t.status !== "failed") row2Right = <PawPips pips={paws.pips} label={paws.label} />;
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

  // 原生 SVG 柔和阴影（替代 HTML CSS filter: drop-shadow，彻底消除 macOS WKWebView 透明窗丢层隐身问题）
  const shadowFilter = (
    <defs>
      <filter id={shadowId} x="-18%" y="-24%" width="136%" height="160%">
        <feDropShadow
          dx="0"
          dy={isDark ? "9" : "7"}
          stdDeviation={isDark ? "10" : "8"}
          floodOpacity={isDark ? "0.42" : "0.13"}
          className="wgt-pop-shadow-flood"
        />
      </filter>
    </defs>
  );

  return (
    <div
      className="wgt-pop-wrap"
      style={{ left, top }}
      onMouseEnter={onMouseEnter}
      onMouseLeave={onMouseLeave}
      onClick={handleActivate}
      role="button"
      tabIndex={0}
      aria-label={target.kind === "idle" ? "打开 Miaomo 新建任务" : `打开任务 ${title}`}
      onKeyDown={(e) => {
        if (e.key === "Enter" || e.key === " ") {
          e.preventDefault();
          handleActivate();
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
            viewBox="0 0 296 96"
            preserveAspectRatio="xMidYMid meet"
            aria-hidden="true"
          >
            {shadowFilter}
            <g transform={isRight ? "translate(296 0) scale(-1 1)" : undefined}>
              <path d={ORGANIC_HANGTAG_PATH} className="tag-shape" filter={`url(#${shadowId})`} />
              <circle cx="262" cy="48" r="8.5" className="tag-grommet" />
              <circle cx="262" cy="48" r="4.2" className="tag-hole" />
              <g className="cloud-paw-wm" transform="translate(18 62) rotate(-16) scale(0.66)">
                <MiaomoPawGlyph />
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
            viewBox="0 0 296 106"
            preserveAspectRatio="xMidYMid meet"
            aria-hidden="true"
          >
            {shadowFilter}
            <g transform={isRight ? "translate(296 0) scale(-1 1)" : undefined}>
              <path d={ORGANIC_CLOUD_PATH} className="cloud-shape" filter={`url(#${shadowId})`} />
              <g className="cloud-paw-wm" transform="translate(236 24) rotate(16) scale(0.72)">
                <MiaomoPawGlyph />
              </g>
              <circle cx="282" cy="56" r="5.5" className="cloud-eyelet" />
              <circle cx="282" cy="56" r="2.6" className="cloud-knot" />
            </g>
          </svg>
          {content}
        </div>
      )}
    </div>
  );
}
