/** 全局与页面快捷键清单（单一事实源，自动按 Windows/Linux vs macOS 格式化修饰键）。 */

export interface ShortcutItem {
  id: string;
  label: string;
  desc: string;
  /** 使用 `"Mod"` 表示跨平台主修饰键（Windows/Linux 为 `Ctrl`，macOS 为 `⌘`）。 */
  keys: string[];
}

export interface ShortcutGroup {
  id: string;
  title: string;
  items: ShortcutItem[];
}

export const SHORTCUT_GROUPS: ShortcutGroup[] = [
  {
    id: "global",
    title: "全局导航",
    items: [
      { id: "new_task", label: "新建任务", desc: "跳转到新任务派发页", keys: ["Mod", "N"] },
      { id: "search_tasks", label: "全局搜索", desc: "搜索任务、胶囊、知识库、飞书待处理与共享中心", keys: ["Mod", "K"] },
      { id: "toggle_sidebar", label: "折叠 / 展开侧栏", desc: "切换左侧任务栏显示", keys: ["Mod", "B"] },
      { id: "open_settings", label: "打开设置", desc: "跳转到「设置」页面", keys: ["Mod", ","] },
      { id: "shortcuts_help", label: "快捷键清单", desc: "打开或关闭本快捷键说明弹窗", keys: ["Mod", "/"] },
      { id: "nav_views", label: "快速切换主视图", desc: "1 概览 · 2 代码与分支 · 3 知识库 · 4 飞书 · 5 胶囊/快照", keys: ["Mod", "1~5"] },
    ],
  },
  {
    id: "task",
    title: "任务与编辑",
    items: [
      { id: "start_task", label: "创建并开始任务", desc: "新任务页与知识库问答发送", keys: ["Mod", "Enter"] },
      { id: "send_followup", label: "发送追问 / 运行中纠偏", desc: "任务对话输入框直接发送", keys: ["Enter"] },
      { id: "newline", label: "输入框换行", desc: "任务对话输入框插入换行", keys: ["Shift", "Enter"] },
      { id: "close_dialog", label: "关闭弹窗 / 清空筛选", desc: "关闭当前对话框、菜单或退出搜索", keys: ["Esc"] },
    ],
  },
  {
    id: "desktop",
    title: "桌面与系统托盘",
    items: [
      { id: "tray_restore", label: "唤醒主窗口", desc: "左键单击或双击系统托盘图标", keys: ["托盘左键"] },
      { id: "tray_menu", label: "托盘快捷菜单", desc: "右键托盘快速新建任务、开关自启、查看快捷键与检查更新", keys: ["托盘右键"] },
      { id: "question_help", label: "快速呼出快捷键清单", desc: "非输入焦点时直接按问号键", keys: ["?"] },
    ],
  },
];

export function detectIsMac(osHint?: string | null): boolean {
  if (osHint) {
    const lower = osHint.toLowerCase();
    return lower === "macos" || lower === "darwin";
  }
  if (typeof navigator !== "undefined") {
    const p = `${navigator.platform ?? ""} ${navigator.userAgent ?? ""}`.toLowerCase();
    return p.includes("mac");
  }
  return false;
}

export function formatShortcutKeys(keys: string[], isMac: boolean): string[] {
  return keys.map((k) => {
    if (k === "Mod") return isMac ? "⌘" : "Ctrl";
    if (k === "Alt") return isMac ? "⌥" : "Alt";
    return k;
  });
}

export function isEditableTarget(target: EventTarget | null): boolean {
  if (!target || typeof HTMLElement === "undefined" || !(target instanceof HTMLElement)) {
    return false;
  }
  const tag = target.tagName;
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target.isContentEditable;
}
