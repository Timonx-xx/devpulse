import { useEffect, useMemo, useRef, useState } from "react";
import {
  checklistHeadline,
  normalizePlanPayload,
  stepStatusLabel,
  summarizeChecklist,
  type ChecklistStep,
  type ChecklistSummary,
  type TaskChecklistData,
} from "../taskChecklist";
import { isMacUi } from "../macos";
import { Icon } from "./Icon";

const RING_RADIUS = 5.6;
const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

/** 16×16 矢量进度环：进行中呈品牌蓝弧，全完成呈成功对勾，失败呈危险叉圆。 */
function ChecklistRing({ summary }: { summary: ChecklistSummary }) {
  if (summary.state === "completed") {
    return (
      <span className="tcheck-ring is-completed" aria-hidden="true">
        <Icon name="checkCircle" size={15} />
      </span>
    );
  }
  if (summary.state === "failed") {
    return (
      <span className="tcheck-ring is-failed" aria-hidden="true">
        <Icon name="xCircle" size={15} />
      </span>
    );
  }

  const ratio = summary.percent / 100;
  // 进行中且尚未完成第 1 步时给一段最小可见弧，避免进度环看起来完全静止空白
  const visualRatio = summary.state === "running" && ratio === 0 ? 0.16 : ratio;
  const dashOffset = RING_CIRCUMFERENCE * (1 - Math.max(0, Math.min(1, visualRatio)));

  return (
    <span className={"tcheck-ring is-" + summary.state} aria-hidden="true">
      <svg width="16" height="16" viewBox="0 0 16 16" fill="none">
        <circle className="tcheck-ring-track" cx="8" cy="8" r={RING_RADIUS} strokeWidth="1.75" />
        <circle
          className="tcheck-ring-arc"
          cx="8"
          cy="8"
          r={RING_RADIUS}
          strokeWidth="1.75"
          strokeLinecap="round"
          strokeDasharray={RING_CIRCUMFERENCE}
          strokeDashoffset={dashOffset}
          transform="rotate(-90 8 8)"
        />
        {summary.state === "running" && <circle className="tcheck-ring-core" cx="8" cy="8" r="2.1" />}
      </svg>
    </span>
  );
}

function StepIcon({ status }: { status: ChecklistStep["status"] }) {
  switch (status) {
    case "completed":
      return (
        <span className="tcheck-ico is-completed" aria-hidden="true">
          <Icon name="checkCircle" size={14} />
        </span>
      );
    case "in_progress":
      return (
        <span className="tcheck-ico is-in_progress" aria-hidden="true">
          <span className="tcheck-dot-active" />
        </span>
      );
    case "failed":
      return (
        <span className="tcheck-ico is-failed" aria-hidden="true">
          <Icon name="xCircle" size={14} />
        </span>
      );
    case "skipped":
      return (
        <span className="tcheck-ico is-skipped" aria-hidden="true">
          <Icon name="minusCircle" size={14} />
        </span>
      );
    default:
      return (
        <span className="tcheck-ico is-pending" aria-hidden="true">
          <Icon name="circle" size={14} />
        </span>
      );
  }
}

export interface TaskChecklistProps {
  /** 已归一化的清单数据，或原始 plan 载荷 */
  data: TaskChecklistData | unknown;
  /** `dock`：底部停靠在输入框上方（复刻 Hermesh 常驻清单）；`inline`：会话流内历史快照卡 */
  variant?: "dock" | "inline";
  /** 是否处于实时执行回合 */
  isLive?: boolean;
  /** 切换任务/回合时用于重置展开状态的键 */
  scopeKey?: string;
  /** `inline` 模式下默认是否展开（历史旧回合默认折叠） */
  defaultExpanded?: boolean;
  /** 正在等待审批：停用运行指示，摘要写明在等什么（仅 macOS） */
  waiting?: boolean;
}

/**
 * 复刻 Hermesh 任务进度清单 UI：
 * - 顶部紧凑折叠条：进度环 + 标题/当前步骤预览 + `已完成/总计` 等宽计数 + 展开箭头 + 底部细进度轨；
 * - 展开清单：按序号呈现已完成 / 进行中 / 待执行 / 已跳过 / 失败五态，进行中项自动高亮并平滑滚入视口；
 * - 全完成时底部停靠态自动折叠为一行摘要，仍可随时点击展开回看。
 */
export function TaskChecklist({
  data,
  variant = "inline",
  isLive = false,
  scopeKey = "",
  defaultExpanded,
  waiting = false,
}: TaskChecklistProps) {
  const mac = isMacUi();
  const normalized = useMemo<TaskChecklistData | null>(() => {
    if (
      data &&
      typeof data === "object" &&
      Array.isArray((data as TaskChecklistData).steps)
    ) {
      const d = data as TaskChecklistData;
      return d.steps.length > 0 ? d : null;
    }
    return normalizePlanPayload(data);
  }, [data]);

  const summary = useMemo(
    () => (normalized ? summarizeChecklist(normalized, isLive) : null),
    [normalized, isLive],
  );

  const initialOpen =
    defaultExpanded !== undefined
      ? defaultExpanded
      : variant === "dock"
        ? !mac && summary?.state !== "completed"   // macOS 停靠态默认一行，把高度留给正文
        : false;

  const [open, setOpen] = useState<boolean>(initialOpen);
  const manualOverrideRef = useRef<boolean>(false);
  const prevScopeRef = useRef<string>(scopeKey);
  const prevStateRef = useRef<ChecklistSummary["state"] | null>(summary?.state ?? null);
  const activeRowRef = useRef<HTMLLIElement | null>(null);

  // 切换任务或新回合时重置用户手动折叠记忆
  useEffect(() => {
    if (prevScopeRef.current !== scopeKey) {
      prevScopeRef.current = scopeKey;
      manualOverrideRef.current = false;
      const nextDefault =
        defaultExpanded !== undefined
          ? defaultExpanded
          : variant === "dock"
            ? !mac && summary?.state !== "completed"
            : false;
      setOpen(nextDefault);
    }
  }, [scopeKey, defaultExpanded, variant, mac, summary?.state]);

  // 底部停靠态：当任务从进行中转为全部完成时自动折叠为精简一行（尊重之后用户的手动展开）
  useEffect(() => {
    if (!summary) return;
    const prev = prevStateRef.current;
    prevStateRef.current = summary.state;
    if (variant !== "dock") return;

    if (prev !== "completed" && summary.state === "completed" && !manualOverrideRef.current) {
      setOpen(false);
    } else if (prev === "completed" && summary.state === "running" && !manualOverrideRef.current) {
      setOpen(!mac);
    }
  }, [summary?.state, variant, mac]);

  const activeStepId = summary?.activeStep?.id ?? null;
  useEffect(() => {
    if (!open || !activeStepId) return;
    const el = activeRowRef.current;
    if (el && typeof el.scrollIntoView === "function") {
      el.scrollIntoView({ block: "nearest" });
    }
  }, [open, activeStepId]);

  if (!normalized || !summary) return null;

  const paused = mac && waiting && summary.state === "running";
  const headline = checklistHeadline(summary, isLive) + (paused ? " · 等待审批" : "");
  const doneCount = summary.completed;
  const counterText = `${doneCount}/${summary.total}`;

  const stateCaption =
    summary.state === "completed"
      ? "已完成"
      : summary.state === "failed"
        ? "步骤失败"
        : summary.state === "running"
          ? (paused ? "等待审批" : "进行中")
          : `结束时完成 ${doneCount}/${summary.total}`;

  const toggle = () => {
    manualOverrideRef.current = true;
    setOpen((v) => !v);
  };

  return (
    <section
      className={
        "tcheck" +
        (variant === "dock" ? " tcheck-dock" : " tcheck-inline") +
        (open ? " is-open" : " is-collapsed") +
        " st-" +
        summary.state +
        (paused ? " is-waiting" : "")
      }
      data-testid={variant === "dock" ? "task-checklist-dock" : "task-checklist-inline"}
      data-state={summary.state}
      aria-label="任务进度清单"
    >
      <button
        type="button"
        className="tcheck-head"
        aria-expanded={open}
        onClick={toggle}
        title={open ? "收起任务进度清单" : "展开任务进度清单"}
      >
        <span className="tcheck-head-main">
          <ChecklistRing summary={summary} />
          <span className="tcheck-title">任务进度</span>
          {open ? (
            <span className={"tcheck-state-tag st-" + summary.state}>{stateCaption}</span>
          ) : (
            <>
              <span className="tcheck-sep" aria-hidden="true">·</span>
              <span
                className={
                  "tcheck-preview" +
                  (summary.state === "running" && summary.activeStep ? " is-live" : "") +
                  (summary.state === "failed" ? " is-failed" : "")
                }
              >
                {headline}
              </span>
            </>
          )}
        </span>
        <span className="tcheck-head-meta">
          <span
            className={"tcheck-count st-" + summary.state}
            aria-label={`已完成 ${doneCount} 项，共 ${summary.total} 项`}
          >
            {counterText}
          </span>
          <Icon name="chevronDown" size={13} className="tcheck-chev" />
        </span>
      </button>

      <div className="tcheck-bar" aria-hidden="true">
        <div className={"tcheck-bar-fill st-" + summary.state} style={{ width: `${summary.percent}%` }} />
      </div>

      {open && (
        <div className="tcheck-body">
          {normalized.explanation && <div className="tcheck-note">{normalized.explanation}</div>}
          <ol className="tcheck-list">
            {normalized.steps.map((step, idx) => {
              const effectiveStatus = !isLive && step.status === "in_progress" ? "pending" : step.status;
              const isActive = effectiveStatus === "in_progress";
              const tag = stepStatusLabel(effectiveStatus);
              const labelText = isActive && step.activeForm ? step.activeForm : step.title;
              return (
                <li
                  key={`${step.id}-${idx}`}
                  ref={isActive ? activeRowRef : undefined}
                  className={"tcheck-row is-" + effectiveStatus}
                  data-step-status={effectiveStatus}
                >
                  <StepIcon status={effectiveStatus} />
                  <span className="tcheck-step-text" title={step.title}>
                    {labelText}
                  </span>
                  {tag && <span className={"tcheck-step-badge is-" + effectiveStatus}>{tag}</span>}
                </li>
              );
            })}
          </ol>
        </div>
      )}
    </section>
  );
}
