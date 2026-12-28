import { useEffect, useRef, useState, type ReactNode } from "react";
import { Icon } from "./Icon";

/** 完成后停留多久再滑入下一步，让用户看清绿色反馈。 */
export const DONE_DWELL_MS = 800;
/** 当前步骤多久没有进展时展开自助排查。 */
export const RESCUE_AFTER_MS = 25_000;

export interface WizardStep {
  key: string;
  title: string;
  /** 顶栏一句话目标。 */
  goal: string;
  done: boolean;
  /** 完成后的实测回执，如「已接通「小助手」」。 */
  result?: string;
  body: ReactNode;
  /** 正在等待什么；为空表示当前没有后台监听。 */
  waiting?: string | null;
  /** 超时或用户点「遇到问题？」时展开。 */
  rescue?: ReactNode;
}

/** 目标按钮旁的一句短提示（不超过 12 字）。 */
export function Whisper({ children }: { children: string }) {
  return <span className="fw-whisper">{children}</span>;
}

export function Waiting({ children }: { children: ReactNode }) {
  return (
    <div className="fw-wait" role="status">
      <span className="run-dots" aria-hidden="true"><i /><i /><i /></span>
      <span>{children}</span>
    </div>
  );
}

/**
 * 飞书绑定向导：同一时刻只展开一步，完成后亮绿并自动进入下一步。
 * 是否完成全部由调用方按真实状态传入，本组件不提供「我已完成」。
 */
export function FeishuWizard({ title, steps, finale, onLater, onFinish }: {
  title: string;
  steps: WizardStep[];
  /** 全部完成后的下一步建议。 */
  finale?: ReactNode;
  onLater?: () => void;
  onFinish: () => void;
}) {
  const next = steps.findIndex((s) => !s.done);
  const target = next < 0 ? steps.length : next;
  // 打开时直接停在第一个没完成的步骤；之后的推进才停留展示绿色结果
  const [at, setAt] = useState(target);
  const [review, setReview] = useState<string | null>(null);
  const [rescue, setRescue] = useState(false);
  const card = useRef<HTMLElement>(null);

  useEffect(() => {
    if (target === at) return;
    if (target < at) {
      setAt(target);
      return;
    }
    const t = window.setTimeout(() => setAt(target), DONE_DWELL_MS);
    return () => window.clearTimeout(t);
  }, [target, at]);

  const current = steps[at];
  const hasRescue = Boolean(current?.rescue);
  useEffect(() => {
    setRescue(false);
    setReview(null);
    card.current?.scrollIntoView?.({ block: "nearest" });
    if (!current || current.done) return;
    const t = window.setTimeout(() => setRescue(true), RESCUE_AFTER_MS);
    return () => window.clearTimeout(t);
  }, [current?.key]);

  return (
    <section className="fw" data-testid="feishu-wizard" aria-label={title}>
      <header className="fw-head">
        <b>{title}</b>
        <ol className="fw-track" aria-label="进度">
          {steps.map((s, i) => (
            <li key={s.key}>
              <button
                type="button"
                className={"fw-pill" + (s.done ? " done" : i === at ? " on" : "")}
                aria-current={i === at ? "step" : undefined}
                disabled={!s.done || i === at}
                title={s.done ? "点一下查看结果" : undefined}
                onClick={() => setReview((v) => (v === s.key ? null : s.key))}
              >
                <i>{s.done ? <Icon name="check" size={10} /> : i + 1}</i>{s.title}
              </button>
            </li>
          ))}
        </ol>
        <span className="spacer" />
        {onLater && current && <button type="button" className="link small" onClick={onLater}>稍后再说</button>}
      </header>
      {current && <p className="fw-goal">第 {at + 1} / {steps.length} 步 · {current.goal}</p>}

      {steps.map((s, i) => {
        if (i !== at) {
          return (
            <div key={s.key} className={"fw-row" + (s.done ? " done" : "")} data-testid={`fw-row-${s.key}`}>
              <i>{s.done ? <Icon name="check" size={11} /> : i + 1}</i>
              <span>{s.title}</span>
              {s.done && (at >= steps.length || review === s.key || i < at) && <small>{s.result}</small>}
            </div>
          );
        }
        return (
          <article key={s.key} ref={card} className="fw-card" data-testid={`fw-step-${s.key}`}>
            <h4><i>{i + 1}</i>{s.title}</h4>
            {s.done ? (
              <div className="fw-ok" role="status"><Icon name="checkCircle" size={16} />{s.result ?? "已完成"}</div>
            ) : (
              <>
                {s.body}
                {s.waiting && <Waiting>{s.waiting}</Waiting>}
                {s.rescue && (rescue ? (
                  <div className="fw-rescue" data-testid="fw-rescue">{s.rescue}</div>
                ) : (
                  <button type="button" className="link small" onClick={() => setRescue(true)}>遇到问题？</button>
                ))}
              </>
            )}
          </article>
        );
      })}

      {!current && (
        <div className="fw-finale" data-testid="fw-finale">
          <div className="fw-ok"><Icon name="checkCircle" size={18} /><b>飞书已接通</b></div>
          {finale}
          <div className="fw-acts"><button type="button" className="btn small primary" onClick={onFinish}>完成</button></div>
        </div>
      )}
      {!hasRescue && current && !current.done && rescue && (
        <p className="muted small">等得有点久？可以先点「稍后再说」，回来会从这一步继续。</p>
      )}
    </section>
  );
}
