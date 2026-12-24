import type { CapsuleItem, TaskDetail, TaskSource } from "./api";

export function capsuleSource(c: CapsuleItem): TaskSource {
  const m = c.source_meta;
  if (m?.req_batch_id || c.source_kind === "requirement_split") return { kind: "requirement", name: c.from_name };
  if (c.source_kind?.startsWith("feishu") || m?.sender_name || m?.reporter_name)
    return { kind: "feishu", name: m?.sender_name || m?.reporter_name, group: m?.chat_name };
  return { kind: "capsule", name: c.from_name };
}

export const sourceLabels = { feishu: "飞书提单", desktop: "桌面手动", capsule: "胶囊认领", requirement: "需求拆解", snapshot: "本机快照" };

// 旧版本只有系统生成的入口标记，不能从可编辑正文推断姓名。
export function taskSource(d: TaskDetail): TaskSource | undefined {
  if (d.source) return d.source;
  const prompt = d.turns[0]?.prompt ?? "";
  if (/^(?:\[(?:团队)?飞书(?:群|单聊)|请处理来自飞书文档的|【飞书提单】)/.test(prompt)) return { kind: "feishu" };
  if (/^#H-\d+ /.test(d.task.title)) return { kind: "capsule" };
  if (/^#L-\d+ /.test(d.task.title)) return { kind: "snapshot" };
}
