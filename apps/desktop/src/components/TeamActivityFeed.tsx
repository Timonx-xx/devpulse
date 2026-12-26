import { useMemo, useState } from "react";
import { timeAgo, type TeamActivityItem } from "../api";
import {
  ACTIVITY_KIND_FILTERS,
  buildActivityFeed,
  type ActivityBatchEntry,
  type ActivityKindFilter,
  type ActivityScope,
  type ActivityUserHint,
} from "../activityFeed";
import { actions } from "../store";
import { Icon } from "./Icon";
import { FeishuLogo, SourceBadge, isFeishuSourceKind, resolveActivitySourceDisplay } from "./SourceBadge";
import { Avatar } from "./Status";

export function TeamActivityRow({ item }: { item: TeamActivityItem }) {
  const src = resolveActivitySourceDisplay(item);
  const onClick = () => {
    if (item.kind === "kb") actions.go({ kind: "docs" });
    else actions.go({ kind: "capsules" });
  };
  return (
    <button type="button" className="lrow" onClick={onClick}>
      {src.isFeishu ? <FeishuLogo size={20} title={src.label} /> : <Avatar name={item.actor_name || "?"} />}
      <span className="lrow-t">
        <b>{item.title}</b>
        <small>
          {item.actor_name} · {item.summary}
          {item.project_name ? ` · ${item.project_name}` : ""}
        </small>
      </span>
      <SourceBadge kind={src.kind} label={src.label} size={12} />
      <span className="pill">{item.badge}</span>
      <time>{timeAgo(item.at)}</time>
    </button>
  );
}

function TeamActivityBatchRow({
  entry,
  open,
  onToggle,
}: {
  entry: ActivityBatchEntry;
  open: boolean;
  onToggle: () => void;
}) {
  const isFeishu = isFeishuSourceKind(entry.sourceKind);
  return (
    <div className={"act-batch" + (open ? " open" : "")}>
      <button
        type="button"
        className="lrow act-batch-head"
        aria-expanded={open}
        onClick={onToggle}
      >
        <span className="act-batch-ico" aria-hidden="true">
          <Icon name={open ? "chevronDown" : "chevron"} size={14} />
        </span>
        {isFeishu && <FeishuLogo size={16} title={entry.sourceLabel} />}
        <span className="lrow-t">
          <b>{entry.title}</b>
          <small>
            {entry.actorName} · {entry.summary}
            {entry.projectName ? ` · ${entry.projectName}` : ""}
          </small>
        </span>
        <SourceBadge kind={entry.sourceKind} label={entry.sourceLabel} size={12} />
        <span className="pill act-batch-pill">{entry.badge}</span>
        <time>{timeAgo(entry.at)}</time>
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

export function TeamActivityFeed({
  items,
  me,
  scope,
  onScopeChange,
  defaultLimit = 10,
  compact = false,
  emptyHint = "这里显示胶囊交接、任务认领、飞书提单和知识库更新。",
}: {
  items: TeamActivityItem[];
  me?: ActivityUserHint | null;
  scope: ActivityScope;
  onScopeChange: (next: ActivityScope) => void;
  defaultLimit?: number;
  compact?: boolean;
  emptyHint?: string;
}) {
  const [kind, setKind] = useState<ActivityKindFilter>("all");
  const [expandedAll, setExpandedAll] = useState(false);
  const [openBatches, setOpenBatches] = useState<Record<string, boolean>>({});

  const view = useMemo(
    () =>
      buildActivityFeed(items, {
        scope,
        kind,
        me,
        defaultLimit,
        expanded: expandedAll,
      }),
    [items, scope, kind, me, defaultLimit, expandedAll],
  );

  const toggleBatch = (id: string) => {
    setOpenBatches((prev) => ({ ...prev, [id]: !prev[id] }));
  };

  return (
    <div className={"act-feed" + (compact ? " compact" : "")}>
      <div className="act-controls">
        <div className="team-chips act-scope" role="group" aria-label="动态范围">
          <button
            type="button"
            className={"team-chip" + (scope === "mine" ? " on" : "")}
            aria-pressed={scope === "mine"}
            onClick={() => {
              setExpandedAll(false);
              onScopeChange("mine");
            }}
          >
            与我相关
          </button>
          <button
            type="button"
            className={"team-chip" + (scope === "all" ? " on" : "")}
            aria-pressed={scope === "all"}
            onClick={() => {
              setExpandedAll(false);
              onScopeChange("all");
            }}
          >
            全部动态
          </button>
        </div>

        <div className="team-chips act-kinds" role="group" aria-label="按类型筛选协作动态">
          {ACTIVITY_KIND_FILTERS.map((opt) => {
            const count = view.kindCounts[opt.key];
            return (
              <button
                key={opt.key}
                type="button"
                className={"team-chip" + (kind === opt.key ? " on" : "")}
                aria-pressed={kind === opt.key}
                onClick={() => {
                  setKind(opt.key);
                  setExpandedAll(false);
                }}
              >
                {opt.label}
                {opt.key !== "all" && count > 0 ? ` ${count}` : ""}
              </button>
            );
          })}
        </div>
      </div>

      {view.visibleEntries.length === 0 ? (
        compact ? (
          <div className="act-empty-inline">
            <p className="ov-none">
              {scope === "mine"
                ? kind === "all"
                  ? "暂无与你相关的协作动态。"
                  : "当前筛选类型下暂无与你相关的协作动态。"
                : kind === "all"
                  ? "暂无协作动态，团队认领任务或交接胶囊后会显示在这里。"
                  : "当前类型下暂无协作动态。"}
            </p>
            {scope === "mine" && (
              <button type="button" className="link small" onClick={() => onScopeChange("all")}>
                查看全部动态
              </button>
            )}
          </div>
        ) : (
          <div className="empty">
            <Icon name="relay" size={26} className="empty-i" />
            <span>
              {scope === "mine"
                ? kind === "all"
                  ? "暂无与你相关的协作动态"
                  : "当前类型下暂无与你相关的协作动态"
                : kind === "all"
                  ? "当前项目暂无协作动态"
                  : "当前筛选类型下暂无协作动态"}
            </span>
            <span className="muted small">{emptyHint}</span>
            {scope === "mine" && (
              <button type="button" className="btn small" onClick={() => onScopeChange("all")}>
                查看全部动态
              </button>
            )}
          </div>
        )
      ) : (
        <>
          <div className="list act-list">
            {view.visibleEntries.map((entry) =>
              entry.type === "batch" ? (
                <TeamActivityBatchRow
                  key={entry.id}
                  entry={entry}
                  open={!!openBatches[entry.id]}
                  onToggle={() => toggleBatch(entry.id)}
                />
              ) : (
                <TeamActivityRow key={entry.id} item={entry.item} />
              ),
            )}
          </div>

          {(view.hiddenCount > 0 || (expandedAll && view.totalEntries > defaultLimit)) && (
            <div className="act-more">
              {!expandedAll ? (
                <button
                  type="button"
                  className="btn small ghost"
                  aria-expanded="false"
                  onClick={() => setExpandedAll(true)}
                >
                  展开全部（还有 {view.hiddenCount} 条，共 {view.totalEntries} 条）
                </button>
              ) : (
                <button
                  type="button"
                  className="btn small ghost"
                  aria-expanded="true"
                  onClick={() => setExpandedAll(false)}
                >
                  收起至最近 {defaultLimit} 条
                </button>
              )}
            </div>
          )}
        </>
      )}
    </div>
  );
}
