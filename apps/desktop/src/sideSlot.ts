import { useSyncExternalStore } from "react";

/** macOS：设置分类接管侧栏位置。Sidebar 提供挂载点，SettingsPage 把导航渲染进去；侧栏收起时没有挂载点，导航回到页内。 */
let slot: HTMLElement | null = null;
const subs = new Set<() => void>();

export const setSideSlot = (el: HTMLElement | null) => {
  if (slot === el) return;
  slot = el;
  subs.forEach((f) => f());
};

export const useSideSlot = () => useSyncExternalStore((cb) => (subs.add(cb), () => subs.delete(cb)), () => slot);

