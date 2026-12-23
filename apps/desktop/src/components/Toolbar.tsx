import type { ReactNode } from "react";
import { layout, sideHidden, useLayout } from "../layout";
import { Icon } from "./Icon";

/** 页面顶栏：毛玻璃底，左栏收起时在此提供展开按钮。 */
export function Toolbar({ title, children }: { title?: ReactNode; children?: ReactNode }) {
  const hidden = useLayout(sideHidden);
  return (
    <div className={"ctool" + (hidden ? " side-hidden" : "")} data-tauri-drag-region>
      {hidden && <SideToggle />}
      {title && <div className="ctool-title" data-tauri-drag-region>{title}</div>}
      {children}
    </div>
  );
}

export function SideToggle() {
  const hidden = useLayout(sideHidden);
  const label = hidden ? "展开侧栏" : "收起侧栏";
  return (
    <button className="btn icon ghost" onClick={layout.toggleSide} title={label} aria-label={label}>
      <Icon name="sidebar" />
    </button>
  );
}
