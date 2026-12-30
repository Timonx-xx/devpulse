import { useRef, useState, type ReactNode } from "react";
import { contentWidth, layout, sideHidden, useLayout } from "../layout";
import { Icon, type IconName } from "./Icon";
import { usePane } from "../pane";
import { actions } from "../store";
import { Menu, MenuItem } from "./Menu";
import { NotificationBell } from "./NotificationCenter";
import { Select } from "./Select";

/** 页面顶栏：毛玻璃底，左栏收起时在此提供展开按钮。 */
export function Toolbar({ title, children }: { title?: ReactNode; children?: ReactNode }) {
  const pane = usePane();
  const hidden = useLayout(sideHidden) && pane.primary;
  return (
    <div className={"ctool" + (hidden ? " side-hidden" : "")} data-tauri-drag-region>
      {hidden && <SideToggle />}
      {hidden && <NotificationBell />}
      {title && <div className="ctool-title" data-tauri-drag-region>{title}</div>}
      {children}
      {pane.count > 1 && <PaneControls />}
    </div>
  );
}

/** 分屏时每格顶栏右端的放大与关闭。关闭只关视图，任务继续运行。 */
function PaneControls() {
  const { slotId, maximized } = usePane();
  const label = maximized ? "还原分屏" : "放大此格";
  return (
    <span className="pane-ctl">
      <button type="button" className="btn icon ghost" title={label} aria-label={label} onClick={() => actions.toggleMaximize(slotId!)}><Icon name={maximized ? "minimize" : "maximize"} size={14} /></button>
      <button type="button" className="btn icon ghost" title="关闭此格（任务继续运行）" aria-label="关闭此格" onClick={() => actions.closeSlot(slotId!)}><Icon name="x" size={14} /></button>
    </span>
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

/** 内容区窄于 `width` 时为真。 */
export const useNarrow = (width: number) => useLayout((l) => contentWidth(l) < width);

export interface ViewItem<K extends string> { key: K; label: string; count?: number; title?: string; disabled?: boolean }

/** 页面视图切换：宽窗为分段按钮，内容区窄于 `foldBelow` 时折叠为下拉，不截断。 */
export function ViewTabs<K extends string>({ label, value, items, onChange, foldBelow }: {
  label: string; value: K; items: ViewItem<K>[]; onChange: (k: K) => void; foldBelow: number;
}) {
  if (useNarrow(foldBelow)) {
    return <Select label={label} value={value} onChange={(k) => onChange(k as K)}
      options={items.filter((i) => !i.disabled || i.key === value).map((i) => ({ value: i.key, label: i.count ? `${i.label}（${i.count}）` : i.label }))} />;
  }
  return (
    <div className="seg" role="group" aria-label={label}>
      {items.map((i) => (
        <button key={i.key} className={value === i.key ? "on" : ""} aria-pressed={value === i.key} disabled={i.disabled} title={i.title} onClick={() => onChange(i.key)}>
          {i.label}{!!i.count && <span className="seg-n">{i.count}</span>}
        </button>
      ))}
    </div>
  );
}

export interface OverflowItem { icon: IconName; label: string; hint?: string; disabled?: boolean; danger?: boolean; onClick: () => void }

/** 工具栏溢出菜单：次要操作统一收在这里；没有可用项时不显示。 */
export function Overflow({ caption, items }: { caption?: string; items: (OverflowItem | false | null | undefined)[] }) {
  const btn = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const shown = items.filter((i): i is OverflowItem => !!i);
  if (!shown.length) return null;
  return (
    <>
      <button ref={btn} className="btn icon ghost" title="更多操作" aria-label="更多操作" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(true)}><Icon name="more" /></button>
      {open && (
        <Menu anchor={{ el: btn.current!, align: "right", minWidth: 208 }} onClose={() => setOpen(false)}>
          {caption && <div className="menu-caption">{caption}</div>}
          {shown.map((i) => (
            <MenuItem key={i.label} icon={i.icon} disabled={i.disabled} danger={i.danger} onClick={() => { setOpen(false); i.onClick(); }}>
              {i.label}{i.hint && <small>{i.hint}</small>}
            </MenuItem>
          ))}
        </Menu>
      )}
    </>
  );
}
