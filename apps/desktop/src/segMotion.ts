const EASE = "cubic-bezier(.2,0,0,1)";
const SEG_MS = 180;

/** 分段控件切换时，选中底从旧位置滑到新位置；系统「减弱动态效果」开启时直接切换。 */
export function installSegMotion(root: HTMLElement = document.body) {
  const still = window.matchMedia("(prefers-reduced-motion: reduce)");
  const seen = new MutationObserver((records) => {
    if (still.matches) return;
    const left = new Map<Element, HTMLElement>();
    const entered: HTMLElement[] = [];
    for (const r of records) {
      const b = r.target as HTMLElement;
      if (b.tagName !== "BUTTON" || !b.parentElement?.classList.contains("seg")) continue;
      const was = (r.oldValue ?? "").split(/\s+/).includes("on"), is = b.classList.contains("on");
      if (was && !is) left.set(b.parentElement, b);
      else if (!was && is) entered.push(b);
    }
    for (const b of entered) {
      const from = left.get(b.parentElement!);
      // 换行后的分段不做斜向滑动
      if (!from || from.offsetTop !== b.offsetTop) continue;
      b.animate?.([{ left: `${from.offsetLeft - b.offsetLeft}px`, width: `${from.offsetWidth}px` }, { left: "0px", width: `${b.offsetWidth}px` }],
        { duration: SEG_MS, easing: EASE, pseudoElement: "::before" });
    }
  });
  seen.observe(root, { subtree: true, attributes: true, attributeFilter: ["class"], attributeOldValue: true });
  return () => seen.disconnect();
}
