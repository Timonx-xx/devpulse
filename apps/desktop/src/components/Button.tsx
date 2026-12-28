import type { ButtonHTMLAttributes, ReactNode } from "react";

export type ButtonVariant = "default" | "primary" | "ghost" | "danger" | "primary-danger";
export type ButtonSize = "sm" | "md" | "lg";

/** 全站统一按钮组件：收敛 24/28/32px 三档高度与五类语义变体。 */
export function Button({
  variant = "default",
  size = "md",
  icon = false,
  loading = false,
  className,
  disabled,
  type = "button",
  children,
  ...rest
}: ButtonHTMLAttributes<HTMLButtonElement> & {
  variant?: ButtonVariant;
  size?: ButtonSize;
  icon?: boolean;
  loading?: boolean;
  children?: ReactNode;
}) {
  const variantCls =
    variant === "primary"
      ? "primary"
      : variant === "ghost"
        ? "ghost"
        : variant === "danger"
          ? "danger"
          : variant === "primary-danger"
            ? "primary danger"
            : "";
  const sizeCls = size === "sm" ? "compact" : size === "lg" ? "lg" : "";
  const cls = [
    "btn",
    variantCls,
    sizeCls,
    icon ? "icon" : "",
    loading ? "busy" : "",
    className ?? "",
  ]
    .filter(Boolean)
    .join(" ");
  return (
    <button type={type} className={cls} disabled={disabled || loading} {...rest}>
      {loading && <span className="spin" aria-hidden="true" />}
      {children}
    </button>
  );
}
