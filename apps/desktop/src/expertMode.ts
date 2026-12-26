import { useSyncExternalStore } from "react";

const STORAGE_KEY = "dp.expertMode";

function readStored(): boolean {
  try {
    return localStorage.getItem(STORAGE_KEY) === "1";
  } catch {
    return false;
  }
}

let enabled = readStored();
const subs = new Set<() => void>();

function notify() {
  subs.forEach((fn) => fn());
}

/** 读取当前是否开启专家模式（默认关闭；测试清理 localStorage 后会自动同步）。 */
export function getExpertMode(): boolean {
  const stored = readStored();
  if (stored !== enabled) enabled = stored;
  return enabled;
}

/** 切换专家模式并持久化到本机偏好。 */
export function setExpertMode(next: boolean) {
  enabled = !!next;
  try {
    if (enabled) localStorage.setItem(STORAGE_KEY, "1");
    else localStorage.removeItem(STORAGE_KEY);
  } catch {
    /* 忽略无存储环境 */
  }
  notify();
}

export function useExpertMode(): boolean {
  return useSyncExternalStore(
    (cb) => {
      subs.add(cb);
      return () => subs.delete(cb);
    },
    getExpertMode,
    () => false,
  );
}
