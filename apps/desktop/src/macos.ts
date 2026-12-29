import { invoke } from "@tauri-apps/api/core";
import { getCurrentWindow } from "@tauri-apps/api/window";

/** 仅 macOS（WKWebView）需要的行为校准；其他平台不注册任何监听。 */

export const isMacUi = () => document.documentElement.dataset.os === "mac";

/** 常驻图标所在位置的叫法：macOS 是「菜单栏」，其余平台是「系统托盘」。 */
export const trayName = () => (isMacUi() ? "菜单栏" : "系统托盘");

/**
 * WebKit 在中文输入法按回车上屏时，先发 `compositionend`，再补发一个 `isComposing=false`、`keyCode=229` 的 keydown，
 * 会被误当成「发送」或「确认」。Chromium 此时 `isComposing=true`，不会命中这里。
 */
export function isImeCommitKey(e: Pick<KeyboardEvent, "key" | "keyCode" | "isComposing">): boolean {
  return (e.key === "Enter" || e.key === "Escape") && e.keyCode === 229 && !e.isComposing;
}

/** 右键处保留系统菜单的条件：可编辑区、已选中文字，或本来就允许选字的正文。 */
export function keepsNativeMenu(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  if (target.isContentEditable || target.closest("input, textarea")) return true;
  const sel = window.getSelection();
  if (sel && !sel.isCollapsed && sel.containsNode(target, true)) return true;
  const style = getComputedStyle(target);
  return (style.userSelect || style.getPropertyValue("-webkit-user-select")) === "text";
}

function patchClipboard() {
  const clip = navigator.clipboard;
  if (!clip?.writeText) return;
  const native = clip.writeText.bind(clip);
  // WebKit 只允许在点击的同步阶段写剪贴板；先请求接口再复制会被拒绝，改走原生命令
  clip.writeText = (text: string) => native(text).catch(() => invoke<void>("copy_to_clipboard", { text }));
}

function trackFullscreen() {
  const win = getCurrentWindow();
  const sync = () => {
    win.isFullscreen().then((on) => {
      // 全屏时红绿灯隐藏，标题栏不再需要让位
      document.documentElement.toggleAttribute("data-fullscreen", on === true);
    }).catch(() => {});
  };
  win.onResized(sync).catch(() => {});
  sync();
}

export function initMacos() {
  if (!isMacUi()) return;
  window.addEventListener("keydown", (e) => { if (isImeCommitKey(e)) e.stopImmediatePropagation(); }, true);
  document.addEventListener("contextmenu", (e) => { if (!keepsNativeMenu(e.target)) e.preventDefault(); });
  if (!("__TAURI_INTERNALS__" in window)) return;
  document.documentElement.dataset.material = "sidebar";
  try {
    patchClipboard();
    trackFullscreen();
  } catch {
    /* 非桌面环境 */
  }
}
