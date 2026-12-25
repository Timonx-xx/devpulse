import type { FeishuMentionSource, ProjectView } from "./api";

/** 当前空间内待处理的飞书事项来源，与飞书页可见范围一致。 */
export function mentionSourcesOf(all: FeishuMentionSource[], projects: ProjectView[]): FeishuMentionSource[] {
  const ids = new Set(projects.map((p) => p.id));
  return all.filter((m) => ids.has(m.project_id));
}

/** 灯的悬停说明：总数与来源文档。 */
export function mentionLabel(list: FeishuMentionSource[]): string {
  const total = list.reduce((n, m) => n + m.count, 0);
  const lines = list.slice(0, 5).map((m) => `${m.project_name} · ${m.title}：${m.count} 条`);
  if (list.length > 5) lines.push(`另有 ${list.length - 5} 篇文档`);
  return [`${total} 条飞书事项 @你 或指派给你，待处理`, ...lines].join("\n");
}
