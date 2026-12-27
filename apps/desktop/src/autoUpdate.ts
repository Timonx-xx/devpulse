import type { UpdateConfig } from "./api";

export const STARTUP_UPDATE_CHECK_DELAY_MS = 1_500;
export const DEFAULT_AUTO_CHECK_INTERVAL_HOURS = 6;
export const DEFAULT_AUTO_CHECK_INTERVAL_MS = DEFAULT_AUTO_CHECK_INTERVAL_HOURS * 60 * 60 * 1000;
export const RETRY_BACKOFF_MS = [60_000, 5 * 60_000, 15 * 60_000] as const;
const MIN_RECOVERY_RETRY_GAP_MS = 15_000;

export function resolveAutoCheckEnabled(cfg: UpdateConfig | null | undefined): boolean {
  return cfg?.auto_check !== false;
}

export function resolveAutoCheckIntervalMs(cfg: UpdateConfig | null | undefined): number {
  const hours = cfg?.check_interval_hours;
  if (typeof hours === "number" && Number.isFinite(hours) && hours >= 1) {
    return Math.round(hours * 60 * 60 * 1000);
  }
  return DEFAULT_AUTO_CHECK_INTERVAL_MS;
}

export interface AutoUpdateSchedulerDeps {
  loadConfig: () => Promise<UpdateConfig | null>;
  checkSilent: () => Promise<unknown>;
  isBusy?: () => boolean;
  startupDelayMs?: number;
  now?: () => number;
  targetWindow?: Pick<Window, "addEventListener" | "removeEventListener">;
  targetDocument?: Pick<Document, "addEventListener" | "removeEventListener" | "visibilityState">;
}

export interface AutoUpdateScheduler {
  applyConfig: (cfg: UpdateConfig | null | undefined) => void;
  stop: () => void;
}

/**
 * 应用内更新后台定时自检调度器：
 * - 默认开启：启动后延迟片刻静默检查一次，随后每 6 小时自动静默检查一次；
 * - 休眠/锁屏恢复（窗口聚焦、页面恢复可见或网络重连）时，若距离上次尝试已满 6 小时立即补检；
 * - 用户在「设置 → 关于」关闭自动检查时，立即清除全部定时器并停止后台检查；重新开启后自动恢复。
 */
export function startAutoUpdateScheduler(deps: AutoUpdateSchedulerDeps): AutoUpdateScheduler {
  const now = deps.now ?? (() => Date.now());
  const startupDelayMs = deps.startupDelayMs ?? STARTUP_UPDATE_CHECK_DELAY_MS;
  const win = deps.targetWindow ?? (typeof window !== "undefined" ? window : undefined);
  const doc = deps.targetDocument ?? (typeof document !== "undefined" ? document : undefined);

  let stopped = false;
  let enabled = false;
  let intervalMs = DEFAULT_AUTO_CHECK_INTERVAL_MS;
  let lastAttemptAt = 0;
  let lastCheckFailed = false;
  let consecutiveFailures = 0;
  let inFlight = false;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const clearTimer = () => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  };

  const scheduleNext = (delayMs: number) => {
    clearTimer();
    if (stopped || !enabled) return;
    timer = setTimeout(() => {
      timer = null;
      runSilentCheck();
    }, Math.max(0, delayMs));
  };

  const runSilentCheck = () => {
    if (stopped || !enabled || inFlight) return;
    if (deps.isBusy?.()) {
      // 当前正在检查或安装更新，顺延到下一个周期再检查，避免干扰升级流程
      scheduleNext(intervalMs);
      return;
    }
    inFlight = true;
    lastAttemptAt = now();
    scheduleNext(intervalMs);
    const onFailed = () => {
      inFlight = false;
      if (stopped || !enabled) return;
      lastCheckFailed = true;
      const idx = Math.min(consecutiveFailures, RETRY_BACKOFF_MS.length - 1);
      consecutiveFailures += 1;
      scheduleNext(Math.min(intervalMs, RETRY_BACKOFF_MS[idx]));
    };
    let raw: unknown;
    try {
      raw = deps.checkSilent();
    } catch {
      onFailed();
      return;
    }
    void Promise.resolve(raw)
      .then((res) => {
        inFlight = false;
        if (stopped || !enabled) return;
        if (res === false) {
          lastCheckFailed = true;
          const idx = Math.min(consecutiveFailures, RETRY_BACKOFF_MS.length - 1);
          consecutiveFailures += 1;
          scheduleNext(Math.min(intervalMs, RETRY_BACKOFF_MS[idx]));
        } else {
          lastCheckFailed = false;
          consecutiveFailures = 0;
        }
      })
      .catch(onFailed);
  };

  const catchUpIfDue = (isOnlineEvent = false) => {
    if (stopped || !enabled || inFlight) return;
    if (lastAttemptAt === 0) return;
    const elapsed = now() - lastAttemptAt;
    if (lastCheckFailed && (isOnlineEvent || elapsed >= MIN_RECOVERY_RETRY_GAP_MS)) {
      runSilentCheck();
      return;
    }
    if (elapsed >= intervalMs) {
      runSilentCheck();
    }
  };

  const onVisibilityChange = () => {
    if (doc?.visibilityState === "visible") {
      catchUpIfDue(false);
    }
  };

  const onFocus = () => {
    catchUpIfDue(false);
  };

  const onOnline = () => {
    catchUpIfDue(true);
  };

  const applyConfig = (cfg: UpdateConfig | null | undefined, isInitial = false) => {
    if (stopped) return;
    const prevEnabled = enabled;
    const nextEnabled = resolveAutoCheckEnabled(cfg);
    const nextIntervalMs = resolveAutoCheckIntervalMs(cfg);

    enabled = nextEnabled;
    intervalMs = nextIntervalMs;

    if (!enabled) {
      clearTimer();
      return;
    }

    if (isInitial) {
      scheduleNext(startupDelayMs);
      return;
    }

    if (!prevEnabled) {
      // 从关闭切回开启：若尚未检查或已超过周期则立即安排一次轻量延迟静默检查，否则按剩余周期继续
      const elapsed = lastAttemptAt > 0 ? now() - lastAttemptAt : intervalMs;
      const remaining = Math.max(0, intervalMs - elapsed);
      scheduleNext(remaining === 0 ? startupDelayMs : remaining);
      return;
    }

    // 已开启且仅调整周期：按已过时间重排下一次
    if (lastAttemptAt > 0) {
      const remaining = Math.max(0, intervalMs - (now() - lastAttemptAt));
      scheduleNext(remaining);
    }
  };

  win?.addEventListener("focus", onFocus);
  win?.addEventListener("online", onOnline);
  doc?.addEventListener("visibilitychange", onVisibilityChange);

  let configAppliedExternally = false;

  void Promise.resolve(deps.loadConfig())
    .then((cfg) => {
      if (stopped || configAppliedExternally) return;
      applyConfig(cfg, true);
    })
    .catch(() => {
      if (stopped || configAppliedExternally) return;
      // 配置读取异常时遵循默认开启策略，避免静默失效
      applyConfig(null, true);
    });

  return {
    applyConfig(cfg) {
      configAppliedExternally = true;
      applyConfig(cfg, false);
    },
    stop() {
      if (stopped) return;
      stopped = true;
      clearTimer();
      win?.removeEventListener("focus", onFocus);
      win?.removeEventListener("online", onOnline);
      doc?.removeEventListener("visibilitychange", onVisibilityChange);
    },
  };
}
