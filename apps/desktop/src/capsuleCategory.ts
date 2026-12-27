/** 胶囊固定类别，与 `devpulse_core::capsule_category` 保持一致。 */
export const CAPSULE_CATEGORIES = [
  { key: "relay", label: "接力" },
  { key: "requirement", label: "需求" },
  { key: "bug", label: "缺陷" },
  { key: "ops", label: "运维" },
  { key: "decision", label: "决策" },
  { key: "retro", label: "复盘" },
] as const;

export type CapsuleCategory = (typeof CAPSULE_CATEGORIES)[number]["key"];

export function categoryLabel(key?: string | null): string | null {
  return CAPSULE_CATEGORIES.find((c) => c.key === key)?.label ?? null;
}

/** 拆出标题的类别前缀（`缺陷：`、`缺陷:`、`【缺陷】`、`[缺陷]`）。 */
export function splitCapsuleTitle(title: string): { category: CapsuleCategory | null; content: string } {
  const t = title.trim();
  for (const { key, label } of CAPSULE_CATEGORIES) {
    const m = t.match(new RegExp(`^(?:${label}\\s*[：:]|[【[]${label}[】\\]]\\s*[：:]*)\\s*([\\s\\S]*)$`));
    if (m) return { category: key, content: m[1].trim() };
  }
  return { category: null, content: t };
}

/** 拼出「类别：内容」；内容为空时返回空串。 */
export function composeCapsuleTitle(category: CapsuleCategory, content: string): string {
  const parsed = splitCapsuleTitle(content);
  const text = parsed.category === category ? parsed.content : content.trim();
  return text ? `${categoryLabel(category)}：${text}` : "";
}

/** 结构化类别优先；旧团队中心或旧快照没有该字段时按标题前缀识别。 */
export function capsuleCategoryOf(c: { title: string; category?: string | null }): CapsuleCategory | null {
  return CAPSULE_CATEGORIES.find((x) => x.key === c.category)?.key ?? splitCapsuleTitle(c.title).category;
}
