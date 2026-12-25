import { useEffect, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Icon, type IconName } from "./Icon";

export type Anchor = { x: number; y: number } | { el: HTMLElement; align?: "left" | "right"; minWidth?: number };

/** 毛玻璃浮层菜单。挂到 body，避免被带 backdrop-filter 的祖先裁剪定位；支持方向键与 Esc。 */
export function Menu({ anchor, onClose, children, role = "menu" }: { anchor: Anchor; onClose: () => void; children: ReactNode; role?: "menu" | "listbox" }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const close = useRef(onClose);
  close.current = onClose;

  useLayoutEffect(() => {
    const m = ref.current!;
    const { offsetWidth: w, offsetHeight: h } = m;
    let left: number, top: number;
    if ("el" in anchor) {
      const r = anchor.el.getBoundingClientRect();
      left = anchor.align === "right" ? r.right - w : r.left;
      top = r.bottom + 6;
      if (top + h > innerHeight - 8 && r.top - h - 6 > 8) top = r.top - h - 6;
    } else {
      left = anchor.x;
      top = anchor.y;
    }
    setPos({ left: Math.max(8, Math.min(left, innerWidth - w - 8)), top: Math.max(8, Math.min(top, innerHeight - h - 8)) });
  }, []);

  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    const items = () => [...(ref.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? [])];
    const key = (e: KeyboardEvent) => {
      if (e.key === "Escape" || e.key === "Tab") {
        e.preventDefault();
        e.stopImmediatePropagation();
        close.current();
      } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        const l = items();
        const i = l.indexOf(document.activeElement as HTMLButtonElement);
        l[(i + (e.key === "ArrowDown" ? 1 : -1) + l.length) % l.length]?.focus();
      }
    };
    const resize = () => close.current();
    window.addEventListener("keydown", key, true);
    window.addEventListener("resize", resize);
    return () => {
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("resize", resize);
      // 仅当焦点仍在菜单内（或已丢失）时归还，不抢走菜单动作打开的弹窗焦点
      if (!document.activeElement || document.activeElement === document.body) prev?.focus({ preventScroll: true });
    };
  }, []);

  // 定位完成、菜单可见后才能聚焦
  useEffect(() => {
    if (pos) (ref.current?.querySelector<HTMLButtonElement>("[aria-selected=true], [role=menuitemradio][aria-checked=true]") ?? ref.current?.querySelector<HTMLButtonElement>("button:not(:disabled)"))?.focus();
  }, [pos]);

  return createPortal(
    <div className="menu-scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()} onContextMenu={(e) => { e.preventDefault(); onClose(); }}>
      <div ref={ref} className="menu glass" role={role} style={{ ...(pos ?? { left: 0, top: 0, visibility: "hidden" }), minWidth: "el" in anchor ? anchor.minWidth : undefined }}>
        {children}
      </div>
    </div>,
    document.body,
  );
}

/** `checked` 表示单选项：当前项有选中底色并在右侧打勾，`kbd` 为快捷键提示。 */
export function MenuItem({ icon, children, danger, disabled, checked, kbd, onClick }: {
  icon?: IconName; children: ReactNode; danger?: boolean; disabled?: boolean; checked?: boolean; kbd?: string; onClick: () => void;
}) {
  return (
    <button role={checked === undefined ? "menuitem" : "menuitemradio"} aria-checked={checked} className={danger ? "danger" : ""} disabled={disabled} onClick={onClick}>
      {icon && <Icon name={icon} />}
      <span>{children}</span>
      {kbd && <kbd>{kbd}</kbd>}
      {checked && <Icon name="check" size={14} className="tick" />}
    </button>
  );
}
