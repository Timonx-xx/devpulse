import type { KbCategory } from "./api";

/** 知识库显示名的唯一来源；数据键（category / policy）保持不变。Rust 侧对应 knowledge.rs 的 category_label / policy_label。 */
export const CAT_LABEL: Record<KbCategory, string> = {
  rule: "规范",
  sop: "操作规程",
  contract: "接口",
  guide: "参考文档",
  pitfall: "故障复盘",
  decision: "决策",
  architecture: "架构",
};
export const ATTR_LABEL = { priority: "派活必读", stale: "需复核", search_only: "仅供检索" } as const;
