import feishuLogoSrc from "../assets/sources/feishu-color.svg?inline";
import type { CapsuleItem, TeamActivityItem } from "../api";
import { activitySourceKind } from "../activityFeed";
import { Icon, type IconName } from "./Icon";

export interface SourceDisplay {
  kind: string;
  label: string;
  isFeishu: boolean;
}

export function isFeishuSourceKind(kind?: string | null): boolean {
  if (!kind) return false;
  const k = kind.trim().toLowerCase();
  return k === "feishu" || k.startsWith("feishu_") || k.startsWith("feishu-") || k === "lark" || k.startsWith("lark_");
}

/** 官方飞书品牌 Logo 图标（深浅主题通用）。 */
export function FeishuLogo({
  size = 14,
  title = "飞书",
  className = "",
}: {
  size?: number;
  title?: string;
  className?: string;
}) {
  return (
    <span
      className={"feishu-logo" + (className ? ` ${className}` : "")}
      data-source="feishu"
      title={title}
      role="img"
      aria-label={title}
      style={{ width: size, height: size }}
    >
      <img src={feishuLogoSrc} alt="" width={size} height={size} />
    </span>
  );
}

const SOURCE_ICON_MAP: Record<string, IconName> = {
  desktop: "device",
  manual: "device",
  capsule: "relay",
  requirement: "list",
  requirement_split: "list",
  snapshot: "archive",
  local: "archive",
  repo_sync: "branch",
  docs: "book",
  ai: "book",
  apifox: "layers",
  team: "team",
  hub: "relay",
};

const SOURCE_LABEL_MAP: Record<string, string> = {
  feishu: "飞书",
  feishu_record: "飞书多维表",
  feishu_mention: "飞书评论",
  feishu_bot: "飞书群聊",
  feishu_card: "飞书群聊",
  feishu_group: "飞书群聊",
  feishu_dm: "飞书单聊",
  feishu_doc: "飞书文档",
  feishu_intake: "飞书提单",
  desktop: "桌面端",
  manual: "手动发起",
  capsule: "协作胶囊",
  requirement: "需求拆解",
  requirement_split: "需求拆解",
  snapshot: "本机快照",
  local: "本机快照",
  repo_sync: "仓库同步",
  docs: "本地文档",
  ai: "本地文档",
  apifox: "Apifox",
  team: "团队公共层",
  hub: "云端共享",
};

export function resolveCapsuleSourceDisplay(
  c: Pick<CapsuleItem, "source_kind" | "source_meta" | "source_url" | "status">,
): SourceDisplay {
  const kind = c.source_kind?.trim() ?? "";
  const meta = c.source_meta;
  if (kind === "requirement_split" || meta?.req_batch_id) {
    return { kind: "requirement_split", label: "需求拆解", isFeishu: false };
  }
  if (
    isFeishuSourceKind(kind) ||
    meta?.chat_name ||
    meta?.record_id ||
    meta?.app_token ||
    meta?.feishu_status ||
    (c.source_url && /feishu\.cn|larksuite\.com|larkoffice\.com/i.test(c.source_url))
  ) {
    const k = kind || "feishu_intake";
    const label =
      k === "feishu_record"
        ? "飞书多维表"
        : k === "feishu_mention"
          ? "飞书评论"
          : k === "feishu_bot" || k === "feishu_card" || k === "feishu_group"
            ? "飞书群聊"
            : k === "feishu_dm"
              ? "飞书单聊"
              : "飞书提单";
    return { kind: k, label, isFeishu: true };
  }
  if (!kind || kind === "manual") {
    return {
      kind: "manual",
      label: c.status === "pool" ? "手动提单" : "桌面胶囊",
      isFeishu: false,
    };
  }
  return {
    kind,
    label: SOURCE_LABEL_MAP[kind] ?? kind,
    isFeishu: false,
  };
}

export function resolveActivitySourceDisplay(item: TeamActivityItem): SourceDisplay {
  const src = activitySourceKind(item);
  if (isFeishuSourceKind(src)) {
    const label =
      src === "feishu_record"
        ? "飞书多维表"
        : src === "feishu_mention"
          ? "飞书评论"
          : item.kind === "kb"
            ? "飞书文档"
            : "飞书提单";
    return { kind: src, label, isFeishu: true };
  }
  if (src === "repo_sync") return { kind: "repo_sync", label: "仓库同步", isFeishu: false };
  if (src === "apifox") return { kind: "apifox", label: "Apifox", isFeishu: false };
  if (src === "capsule") return { kind: "capsule", label: item.kind === "kb" ? "胶囊沉淀" : "协作胶囊", isFeishu: false };
  if (src === "requirement_split" || src === "requirement") return { kind: "requirement", label: "需求拆解", isFeishu: false };
  if (item.kind === "kb") return { kind: "manual", label: "手动编辑", isFeishu: false };
  return { kind: "manual", label: "桌面端", isFeishu: false };
}

export function resolveKbSourceDisplay(sourceKind?: string | null): SourceDisplay | null {
  const k = sourceKind?.trim() ?? "";
  if (!k) return null;
  if (isFeishuSourceKind(k)) return { kind: "feishu", label: "飞书沉淀", isFeishu: true };
  const known: Record<string, string> = {
    team: "团队公共层",
    capsule: "胶囊沉淀",
    hub: "云端共享",
    apifox: "Apifox",
    repo_sync: "仓库同步",
  };
  if (!known[k]) return null;
  return { kind: k, label: known[k], isFeishu: false };
}

/** 统一来源标识徽标：飞书来源展示飞书官方 Logo，其他来源展示对应来源图标与文字标识。 */
export function SourceBadge({
  kind,
  label,
  compact = false,
  size = 13,
  className = "",
}: {
  kind: string;
  label?: string;
  compact?: boolean;
  size?: number;
  className?: string;
}) {
  const feishu = isFeishuSourceKind(kind);
  const text = label ?? SOURCE_LABEL_MAP[kind] ?? kind;
  const iconName = SOURCE_ICON_MAP[kind] ?? "tag";
  return (
    <span
      className={
        "pill source-badge" +
        (feishu ? " source-badge-feishu" : "") +
        (compact ? " compact" : "") +
        (className ? ` ${className}` : "")
      }
      data-source={feishu ? "feishu" : kind}
      title={`来源：${text}`}
    >
      {feishu ? (
        <FeishuLogo size={size} title={text} />
      ) : (
        <Icon name={iconName} size={Math.max(11, size - 1)} />
      )}
      {!compact && <span>{text}</span>}
    </span>
  );
}
