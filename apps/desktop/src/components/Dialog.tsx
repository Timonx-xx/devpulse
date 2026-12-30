import { useEffect, useLayoutEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Icon } from "./Icon";

const LEAVE_MS = 160;

/** 弹窗已经关闭并交还焦点，只留一份静态副本淡出；系统开启「减弱动态效果」时直接消失。 */
function fadeOut(el: HTMLElement) {
  if (!window.matchMedia?.("(prefers-reduced-motion: no-preference)").matches) return;
  const ghost = el.cloneNode(true) as HTMLElement;
  ghost.classList.add("leaving", "from");
  ghost.inert = true;
  ghost.setAttribute("aria-hidden", "true");
  for (const n of [ghost, ...ghost.querySelectorAll("[id], [role]")]) { n.removeAttribute("id"); n.removeAttribute("role"); }
  document.body.append(ghost);
  void ghost.offsetWidth;   // 先按起始状态排版一次，过渡才会生效
  ghost.classList.remove("from");
  setTimeout(() => ghost.remove(), LEAVE_MS);
}

export function Dialog({ title, children, onClose, actions, wide }: { title: string; children: ReactNode; onClose: () => void; actions?: ReactNode; wide?: boolean }) {
  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [onClose]);
  const scrim = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => { const el = scrim.current!; return () => fadeOut(el); }, []);
  return createPortal(
    <div ref={scrim} className="scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className={"dialog glass" + (wide ? " wide" : "")} role="dialog" aria-modal="true" aria-label={title}>
        <div className="dialog-h"><span>{title}</span><button className="btn icon ghost" aria-label="关闭" onClick={onClose}><Icon name="x" /></button></div>
        <div className="dialog-b">{children}</div>
        {actions && <div className="dialog-f">{actions}</div>}
      </div>
    </div>,
    document.body,
  );
}
