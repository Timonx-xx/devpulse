import { Fragment, useRef, useState } from "react";
import { Icon, type IconName } from "./Icon";
import { Menu } from "./Menu";

export interface Option { value: string; label: string; hint?: string; badges?: string[]; /** 分组标题；相邻同组选项只显示一次 */ group?: string }

/** 与深色主题一致的下拉选择，替代系统原生 select。 */
export function Select({ value, options, onChange, icon, placeholder = "请选择", block, label, disabled, className }: {
  value: string; options: Option[]; onChange: (v: string) => void; icon?: IconName; placeholder?: string; block?: boolean; label: string; disabled?: boolean; className?: string;
}) {
  const ref = useRef<HTMLButtonElement>(null);
  const [open, setOpen] = useState(false);
  const cur = options.find((o) => o.value === value);
  return (
    <>
      <button
        ref={ref} type="button" className={"select" + (block ? " block" : "") + (open ? " open" : "") + (className ? ` ${className}` : "")} disabled={disabled || options.length === 0}
        aria-haspopup="listbox" aria-expanded={open} aria-label={`${label}：${cur?.label ?? placeholder}`} title={label} data-value={value}
        onClick={(e) => { e.preventDefault(); setOpen(true); }}
        onKeyDown={(e) => { if (e.key === "ArrowDown") { e.preventDefault(); setOpen(true); } }}
      >
        {icon && <Icon name={icon} />}
        <span className="select-v">{cur?.label ?? placeholder}</span>
        {cur?.badges?.map((b) => <span key={b} className="opt-badge">{b}</span>)}
        <Icon name="chevronDown" size={12} className="select-c" />
      </button>
      {open && (
        <Menu
          role="listbox"
          anchor={{ el: ref.current!, minWidth: Math.max(ref.current!.offsetWidth, Math.round(ref.current!.getBoundingClientRect().width)) }}
          onClose={() => setOpen(false)}
        >
          {options.map((o, i) => (
            <Fragment key={o.value}>
            {o.group && o.group !== options[i - 1]?.group && <div className="menu-caption" role="presentation">{o.group}</div>}
            <button type="button" role="option" aria-selected={o.value === value} onClick={() => { setOpen(false); onChange(o.value); }}>
              <Icon name="check" className={o.value === value ? "" : "invisible"} />
              <span>{o.label}{o.badges?.map((b) => <span key={b} className="opt-badge">{b}</span>)}{o.hint && <small>{o.hint}</small>}</span>
            </button>
            </Fragment>
          ))}
        </Menu>
      )}
    </>
  );
}
