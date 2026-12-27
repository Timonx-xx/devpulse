import { useEffect, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Icon } from "./Icon";

export function Dialog({ title, children, onClose, actions, wide }: { title: string; children: ReactNode; onClose: () => void; actions?: ReactNode; wide?: boolean }) {
  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [onClose]);
  return createPortal(
    <div className="scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className={"dialog glass" + (wide ? " wide" : "")} role="dialog" aria-modal="true" aria-label={title}>
        <div className="dialog-h"><span>{title}</span><button className="btn icon ghost" aria-label="关闭" onClick={onClose}><Icon name="x" /></button></div>
        <div className="dialog-b">{children}</div>
        {actions && <div className="dialog-f">{actions}</div>}
      </div>
    </div>,
    document.body,
  );
}
