import type { ReactNode } from "react";

/** 设置表单：分组标题 + 卡片，卡片内每行左侧说明、右侧控件，行间发丝线。 */
export function Group({ title, note, children }: { title?: string; note?: ReactNode; children: ReactNode }) {
  return (
    <section className="fg">
      {title && <h3>{title}</h3>}
      <div className="fg-card">{children}</div>
      {note && <p className="fg-note">{note}</p>}
    </section>
  );
}

export function Row({ label, desc, stack, children }: { label: ReactNode; desc?: ReactNode; stack?: boolean; children?: ReactNode }) {
  return (
    <div className={"fr" + (stack ? " stack" : "")}>
      <div className="fr-t">{label}{desc && <small>{desc}</small>}</div>
      {children && <div className="fr-v">{children}</div>}
    </div>
  );
}
