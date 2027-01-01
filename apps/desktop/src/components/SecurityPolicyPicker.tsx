import type { EngineSettings, TaskSecurityPolicy } from "../api";
import { SECURITY_POLICY_OPTIONS } from "../approvalDock";
import { Select } from "./Select";

/**
 * 对话下方安全策略选择器（对标 Hermesh）：
 * 支持在每个对话下方随时切换「只读 / 每次询问 / 工作区自动 / 全部允许」。
 */
export function SecurityPolicyPicker({
  value,
  globalMode,
  onChange,
  disabled = false,
}: {
  value: TaskSecurityPolicy;
  globalMode?: EngineSettings["mode"];
  onChange: (next: TaskSecurityPolicy) => void;
  disabled?: boolean;
}) {
  const fallback = globalMode ?? "auto";
  const toneClass =
    value === "full_access"
      ? "is-full-access"
      : value === "read_only"
        ? "is-read-only"
        : value === "supervised"
          ? "is-supervised"
          : "is-auto";

  return (
    <Select
      label="安全策略"
      icon="shield"
      className={`policy-select ${toneClass}`}
      value={value}
      disabled={disabled}
      onChange={(v) => onChange(v as TaskSecurityPolicy)}
      options={SECURITY_POLICY_OPTIONS.map((o) => ({
        value: o.value,
        label: o.label,
        hint: o.hint,
        badges: o.value === fallback ? ["默认"] : undefined,
      }))}
    />
  );
}
