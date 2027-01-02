import type { CapsuleItem, TaskDetail, TaskSource, Task } from "./api";

export function capsuleSource(c: CapsuleItem): TaskSource {
  const m = c.source_meta;
  if (m?.req_batch_id || c.source_kind === "requirement_split") return { kind: "requirement", name: c.from_name };
  if (c.source_kind?.startsWith("feishu") || m?.sender_name || m?.reporter_name) {
    const rawName = (m?.sender_name || m?.reporter_name || "").trim();
    const name = rawName ? (m?.reporter_unbound && !rawName.includes("未绑定") ? `${rawName}（飞书未绑定）` : rawName) : undefined;
    return { kind: "feishu", name, group: m?.chat_name };
  }
  return { kind: "capsule", name: c.from_name };
}

export const sourceLabels = { private_bot: "来自 Bot", feishu: "飞书提单", desktop: "手动发起", capsule: "来自协作胶囊", requirement: "由需求文档拆出", snapshot: "从本机快照继续" };

/** 任务列表副行里跟在设备名后的简短来源文案。 */
export function sourceShortLabel(s: TaskSource): string {
  switch (s.kind) {
    case "private_bot": return s.name?.trim() || "Bot";
    case "feishu": return "飞书";
    case "capsule": return "胶囊";
    case "requirement": return "需求";
    case "snapshot": return "快照";
    case "desktop": return "";
  }
}

/** 来源的一句话说明：飞书群写出群名，其余用日常说法。 */
export const sourceCaption = (s: TaskSource) => s.kind === "feishu" && s.group ? `飞书群「${s.group}」` : sourceLabels[s.kind];

// 旧版本只有系统生成的入口标记，不能从可编辑正文推断姓名。
export function sourceOf(task: Task, source?: TaskSource | null, prompt = ""): TaskSource | undefined {
  if (source) {
    const name = source.name?.trim();
    if (source.kind !== "feishu") return source;
    return { kind: "feishu", name: name && !["飞书提单人", "飞书用户", "飞书成员"].includes(name) ? name : undefined,
      group: source.group === "飞书群" ? undefined : source.group?.trim() };
  }
  if (/^\[(?:团队)?飞书(?:评论|@提及|提单)?\]/.test(task.title) || task.title === "飞书派活任务") return { kind: "feishu" };
  if (/^(?:\[(?:团队)?飞书(?:群|单聊)|请处理来自飞书文档的|【飞书提单】)/.test(prompt)) return { kind: "feishu" };
  if (/^#H-\d+ /.test(task.title)) return { kind: "capsule" };
  if (/^#L-\d+ /.test(task.title)) return { kind: "snapshot" };
}

export function taskSource(d: TaskDetail) {
  return sourceOf(d.task, d.source, d.turns[0]?.prompt);
}
