import type { ReactNode } from "react";

export type TagTone = "neutral" | "accent" | "success" | "warning" | "danger";

/** 全站统一状态/属性标签：20px 等高、五档语义色调。 */
export function Tag({
  tone = "neutral",
  mono = false,
  className,
  title,
  children,
}: {
  tone?: TagTone;
  mono?: boolean;
  className?: string;
  title?: string;
  children: ReactNode;
}) {
  const cls = [
    "dp-tag",
    tone !== "neutral" ? `dp-tag-${tone}` : "",
    mono ? "mono" : "",
    className ?? "",
  ]
    .filter(Boolean)
    .join(" ");
  return (
    <span className={cls} title={title}>
      {children}
    </span>
  );
}
