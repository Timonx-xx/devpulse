import { useEffect, type ReactNode } from "react";

export function Dialog({ title, children, onClose, actions, wide }: { title: string; children: ReactNode; onClose: () => void; actions?: ReactNode; wide?: boolean }) {
  useEffect(() => {
    const k = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", k);
    return () => window.removeEventListener("keydown", k);
  }, [onClose]);
  return (
    <div className="scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className={"dialog" + (wide ? " wide" : "")} role="dialog" aria-label={title}>
        <div className="dialog-h">{title}</div>
        <div className="dialog-b">{children}</div>
        {actions && <div className="dialog-f">{actions}</div>}
      </div>
    </div>
  );
}
