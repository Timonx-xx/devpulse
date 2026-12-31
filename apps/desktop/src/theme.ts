import { useSyncExternalStore } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";

export type ThemePref = "system" | "light" | "dark";
const KEY = "dp.theme";
const mq = window.matchMedia("(prefers-color-scheme: dark)");
const read = (): ThemePref => {
  try {
    const v = localStorage.getItem(KEY);
    return v === "light" || v === "dark" ? v : "system";
  } catch {
    return "system";
  }
};
let pref = read();
const subs = new Set<() => void>();

function paint() {
  document.documentElement.dataset.theme = pref === "system" ? (mq.matches ? "dark" : "light") : pref;
}

/** 渲染前调用：定下平台与主题，避免首帧闪色。 */
export function initAppearance() {
  const ua = navigator.userAgent;
  document.documentElement.dataset.os = ua.includes("Windows") ? "windows" : ua.includes("Mac") ? "mac" : "linux";
  paint();
  mq.addEventListener("change", paint);
  if (pref !== "system") syncWindow();
}

/** 原生标题栏跟随（null = 交还系统）。 */
function syncWindow() {
  try {
    getCurrentWindow().setTheme(pref === "system" ? null : pref).catch(() => {});
  } catch {
    /* 非 Tauri 环境 */
  }
}

export function setTheme(p: ThemePref) {
  pref = p;
  try { localStorage.setItem(KEY, p); } catch { /* 忽略 */ }
  syncWindow();
  paint();
  subs.forEach((f) => f());
}

export function getThemePref(): ThemePref {
  return pref;
}

export function subscribeTheme(cb: () => void): () => void {
  subs.add(cb);
  return () => {
    subs.delete(cb);
  };
}

export function useTheme(): ThemePref {
  return useSyncExternalStore((cb) => (subs.add(cb), () => subs.delete(cb)), () => pref);
}
