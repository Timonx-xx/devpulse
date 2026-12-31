/** 全局与页面快捷键清单（单一事实源，自动按 Windows/Linux vs macOS 格式化修饰键）。 */

import { LOCAL_SNAPSHOTS_ENABLED } from "./localSnapshots";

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
      { id: "nav_views", label: "快速切换主视图", desc: LOCAL_SNAPSHOTS_ENABLED ? "1 概览 · 2 代码与分支 · 3 知识库 · 4 飞书 · 5 胶囊/快照" : "1 概览 · 2 代码与分支 · 3 知识库 · 4 飞书 · 5 协作胶囊（团队空间）", keys: ["Mod", "1~5"] },
    ],
  },
  {
    id: "task",
    title: "任务与编辑",
    items: [
      { id: "start_task", label: "创建并开始任务", desc: "新任务页与知识库问答发送", keys: ["Mod", "Enter"] },
      { id: "send_followup", label: "发送追问 / 运行中纠偏", desc: "任务对话输入框直接发送", keys: ["Enter"] },
      { id: "side_chat", label: "打开 / 收起边聊", desc: "不打断主任务的只读提问；主输入框用 /btw 开头也会转到边聊", keys: ["Mod", "Shift", ";"] },
      { id: "newline", label: "输入框换行", desc: "任务对话输入框插入换行", keys: ["Shift", "Enter"] },
      { id: "close_dialog", label: "关闭弹窗 / 清空筛选", desc: "关闭当前对话框、菜单或退出搜索", keys: ["Esc"] },
    ],
  },
  {
    id: "split",
    title: "分屏",
    items: [
      { id: "split_right", label: "向右分屏", desc: "新开一格挑选或新建会话，最多 4 格；在其他页面时回到分屏", keys: ["Mod", "\\"] },
      { id: "split_down", label: "向下分屏", desc: "把当前格上下拆开", keys: ["Mod", "Shift", "\\"] },
      { id: "split_focus", label: "切换窗格", desc: "按左栏角标的数字直达；用 [ 或 ] 代替数字可依次切换", keys: ["Mod", "Alt", "1~4"] },
      { id: "split_max", label: "放大 / 还原当前格", desc: "其余窗格保持原样，再按一次还原", keys: ["Mod", "Shift", "Enter"] },
      { id: "split_close", label: "关闭当前格", desc: "只关视图，任务继续运行；仅分屏时有效", keys: ["Mod", "W"] },
      { id: "split_open", label: "并排打开任务", desc: "点击左栏任务，也可用鼠标中键，或直接拖到主区边缘", keys: ["Alt", "点击"] },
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

/** macOS 没有「托盘」，对应的是屏幕顶部菜单栏右侧的图标。 */
const MAC_DESKTOP_GROUP: ShortcutGroup = {
  id: "desktop",
  title: "窗口与菜单栏",
  items: [
    { id: "close_window", label: "关闭窗口", desc: "按「设置 → 外观与常规」里选定的方式处理；分屏时先关闭当前格", keys: ["Mod", "W"] },
    { id: "minimize_window", label: "最小化窗口", desc: "收到程序坞，任务继续运行", keys: ["Mod", "M"] },
    { id: "fullscreen", label: "进入或退出全屏", desc: "也可点窗口左上角绿色按钮", keys: ["⌃", "Mod", "F"] },
    { id: "quit_app", label: "退出 Miaomo", desc: "停止后台任务并退出", keys: ["Mod", "Q"] },
    { id: "tray_restore", label: "唤醒主窗口", desc: "点按菜单栏右侧的 Miaomo 图标或程序坞图标", keys: ["点按图标"] },
    { id: "tray_menu", label: "菜单栏快捷菜单", desc: "快速新建任务、开关自启、查看快捷键与检查更新", keys: ["右键图标"] },
    { id: "question_help", label: "快速呼出快捷键清单", desc: "非输入焦点时直接按问号键", keys: ["?"] },
  ],
};

export function shortcutGroups(isMac: boolean): ShortcutGroup[] {
  return isMac ? SHORTCUT_GROUPS.map((g) => (g.id === "desktop" ? MAC_DESKTOP_GROUP : g)) : SHORTCUT_GROUPS;
}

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
    if (k === "Shift" && isMac) return "⇧";
    if (k === "Enter" && isMac) return "↩";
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
