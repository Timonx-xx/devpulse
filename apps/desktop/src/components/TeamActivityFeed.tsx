import { useMemo, useState, type ReactNode } from "react";
import { timeAgo, type TeamActivityItem } from "../api";
import {
  ACTIVITY_KIND_FILTERS,
  activityByline,
  buildActivityFeed,
  type ActivityBatchEntry,
  type ActivityKindFilter,
  type ActivityScope,
  type ActivityUserHint,
} from "../activityFeed";
import { actions } from "../store";
import { FilterTabs } from "./FilterTabs";
import { Icon } from "./Icon";
import { FeishuLogo, isFeishuSourceKind, resolveActivitySourceDisplay } from "./SourceBadge";
import { Avatar, SkeletonList } from "./Status";

/** 首次加载中 / 就绪 / 加载失败 / 团队中心离线。 */
export type ActivityStatus = "loading" | "ready" | "error" | "offline";

const SCOPES: [ActivityScope, string][] = [["mine", "与我相关"], ["all", "全部动态"]];

/** 行首固定 24px：飞书来源用标志，其余用操作者头像，来源只在这里和副行各出现一次。 */
function Lead({ feishu, label, name }: { feishu: boolean; label: string; name: string }) {
  return <span className="act-lead">{feishu ? <FeishuLogo size={18} title={label} /> : <Avatar name={name || "?"} />}</span>;
}

export function TeamActivityRow({ item }: { item: TeamActivityItem }) {
  const src = resolveActivitySourceDisplay(item);
  const sub = [
    activityByline(item.actor_name ?? "", item.summary),
    item.project_name,
    item.badge,
    src.kind === "manual" ? null : src.label,
  ].filter(Boolean).join(" · ");
  return (
    <button type="button" className="lrow" onClick={() => actions.go({ kind: item.kind === "kb" ? "docs" : "capsules" })}>
      <Lead feishu={src.isFeishu} label={src.label} name={item.actor_name} />
      <span className="lrow-t">
        <b>{item.title}</b>
        <small title={sub}>{sub}</small>
      </span>
      <time>{timeAgo(item.at)}</time>
    </button>
  );
}

function TeamActivityBatchRow({ entry, open, onToggle }: { entry: ActivityBatchEntry; open: boolean; onToggle: () => void }) {
  const sub = [activityByline(entry.actorName, entry.summary), entry.projectName].filter(Boolean).join(" · ");
  return (
    <div className={"act-batch" + (open ? " open" : "")}>
      <button type="button" className="lrow act-batch-head" aria-expanded={open} onClick={onToggle}>
        <Lead feishu={isFeishuSourceKind(entry.sourceKind)} label={entry.sourceLabel} name={entry.actorName} />
        <span className="lrow-t">
          <b>{entry.title}</b>
          <small title={sub}>{sub}</small>
        </span>
        <time>{timeAgo(entry.at)}</time>
        <Icon name={open ? "chevronDown" : "chevron"} size={14} className="act-batch-chev" />
      </button>
      {open && (
        <div className="act-batch-children" role="group" aria-label={entry.title}>
          {entry.items.map((child) => (
            <TeamActivityRow key={child.id} item={child} />
          ))}
        </div>
      )}
    </div>
  );
}

function EmptyLine({ text, action, onAction }: { text: string; action?: string; onAction?: () => void }) {
  return (
    <div className="ov-line">
      <span>{text}</span>
      {action && <button type="button" className="link" onClick={onAction}>{action}</button>}
    </div>
  );
}

export function TeamActivityFeed({
  items,
  me,
  scope,
  onScopeChange,
  defaultLimit = 10,
  compact = false,
  status = "ready",
  onRetry,
  lead,
  aside,
}: {
  items: TeamActivityItem[];
  me?: ActivityUserHint | null;
  scope: ActivityScope;
  onScopeChange: (next: ActivityScope) => void;
  defaultLimit?: number;
  /** 概览只看最近几条，完整列表在团队页。 */
  compact?: boolean;
  status?: ActivityStatus;
  onRetry?: () => void;
  /** 标题行左侧（区块标题或项目下拉）与右侧附加操作。 */
  lead?: ReactNode;
  aside?: ReactNode;
}) {
  const [kind, setKind] = useState<ActivityKindFilter>("all");
  const [expandedAll, setExpandedAll] = useState(false);
  const [openBatches, setOpenBatches] = useState<Record<string, boolean>>({});

  const view = useMemo(
    () => buildActivityFeed(items, { scope, kind, me, defaultLimit, expanded: expandedAll }),
    [items, scope, kind, me, defaultLimit, expandedAll],
  );
  const toggleBatch = (id: string) => setOpenBatches((prev) => ({ ...prev, [id]: !prev[id] }));
  const pickKind = (k: ActivityKindFilter) => { setKind(k); setExpandedAll(false); };
  const pickScope = (s: ActivityScope) => { setExpandedAll(false); if (s !== scope) onScopeChange(s); };
  const kindLabel = ACTIVITY_KIND_FILTERS.find((k) => k.key === kind)?.label;
  const empty = view.visibleEntries.length === 0;

  return (
    <div className="act-feed">
      <div className="act-head">
        {lead}
        <span className="spacer" />
        <div className="seg" role="group" aria-label="动态范围">
          {SCOPES.map(([k, label]) => (
            <button key={k} type="button" className={scope === k ? "on" : ""} aria-pressed={scope === k} onClick={() => pickScope(k)}>{label}</button>
          ))}
        </div>
        {aside}
      </div>
      <div className="ov-panel">
        <div className="act-tabs">
          <FilterTabs
            label="按类型筛选协作动态（数量按最近动态统计）"
            value={kind}
            hideZero
            items={ACTIVITY_KIND_FILTERS.map((k) => ({ ...k, count: view.kindCounts[k.key] }))}
            onChange={pickKind}
          />
        </div>
        {status === "error" && <EmptyLine text={empty ? "动态加载失败" : "动态刷新失败，下面是上次的内容"} action={onRetry && "重试"} onAction={onRetry} />}
        {!empty ? (
          <div className="act-list">
            {view.visibleEntries.map((entry) =>
              entry.type === "batch" ? (
                <TeamActivityBatchRow key={entry.id} entry={entry} open={!!openBatches[entry.id]} onToggle={() => toggleBatch(entry.id)} />
              ) : (
                <TeamActivityRow key={entry.id} item={entry.item} />
              ),
            )}
          </div>
        ) : status === "offline" ? (
          <EmptyLine text="团队中心离线，恢复连接后更新" />
        ) : status === "loading" ? (
          <div className="act-skel"><SkeletonList rows={2} label="正在加载协作动态" /></div>
        ) : status === "error" ? null : kind !== "all" ? (
          <EmptyLine text={`${scope === "mine" ? "没有与你相关的" : "没有"}「${kindLabel}」动态`} action="显示全部类型" onAction={() => pickKind("all")} />
        ) : scope === "mine" ? (
          <EmptyLine text="没有与你相关的动态" action="查看全部动态" onAction={() => pickScope("all")} />
        ) : (
          <EmptyLine text="还没有团队动态。认领任务或交接胶囊后会显示在这里。" />
        )}
        {!compact && (view.hiddenCount > 0 || (expandedAll && view.totalEntries > defaultLimit)) && (
          <div className="act-more">
            <button type="button" className="btn small ghost" aria-expanded={expandedAll} onClick={() => setExpandedAll(!expandedAll)}>
              {expandedAll ? `收起至最近 ${defaultLimit} 条` : `展开全部（还有 ${view.hiddenCount} 条，共 ${view.totalEntries} 条）`}
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
