import { useEffect, useRef, useState } from "react";
import { toast, toastError } from "./store";

/** 飞书向导进度：active 进行中；later 用户点了「稍后再说」。没有记录表示已完成或从未开始。 */
export type FeishuFlow = "active" | "later" | null;

const keyOf = (scope: string) => `dp.feishuFlow.${scope}`;

export function getFeishuFlow(scope: string): FeishuFlow {
  try {
    const v = localStorage.getItem(keyOf(scope));
    return v === "active" || v === "later" ? v : null;
  } catch {
    return null;
  }
}

export function setFeishuFlow(scope: string, value: FeishuFlow) {
  try {
    if (value) localStorage.setItem(keyOf(scope), value);
    else localStorage.removeItem(keyOf(scope));
  } catch {
    /* 无法持久化时仅影响下次打开的起始步骤 */
  }
}

/** 向导进度，写入即持久化：关掉窗口回来能接着做。 */
export function useFeishuFlow(scope: string): [FeishuFlow, (v: FeishuFlow) => void] {
  const [flow, set] = useState(() => getFeishuFlow(scope));
  return [flow, (v) => { setFeishuFlow(scope, v); set(v); }];
}

export async function copyFeishuText(text: string, label: string) {
  try {
    await navigator.clipboard.writeText(text);
    toast("已复制", label, "success");
  } catch (e) {
    toastError(e, "复制失败");
  }
}

/** 每秒更新的当前时间，用于倒计时；不需要时不启动计时器。 */
export function useNow(active: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const t = window.setInterval(() => setNow(Date.now()), 1000);
    return () => window.clearInterval(t);
  }, [active]);
  return now;
}

/** 启用期间按间隔执行，窗口重新获得焦点时立即执行一次；上一次没结束时不重复发起。 */
export function useLivePoll(run: () => Promise<unknown>, active: boolean, ms: number) {
  const latest = useRef(run);
  latest.current = run;
  useEffect(() => {
    if (!active) return;
    let busy = false;
    const tick = async () => {
      if (busy) return;
      busy = true;
      try { await latest.current(); } catch { /* 下一轮重试 */ } finally { busy = false; }
    };
    void tick();
    const t = window.setInterval(tick, ms);
    window.addEventListener("focus", tick);
    return () => {
      window.clearInterval(t);
      window.removeEventListener("focus", tick);
    };
  }, [active, ms]);
}
