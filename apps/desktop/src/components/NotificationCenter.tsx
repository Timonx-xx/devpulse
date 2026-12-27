import { useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  buildNotificationItems,
  defaultExpandedTimeGroups,
  formatNotificationTime,
  groupNotificationsByTime,
  hasVisibleDiff,
  type NotificationItem,
  type TimeGroupKey,
} from "../notifications";
import { actions, activeSpaceOf, scopedProjectsOf, scopedTasksOf, useStore } from "../store";
import { AgentMark } from "./AgentMark";
import { Icon } from "./Icon";
import { FeishuLogo } from "./SourceBadge";

const GROUP_PAGE_LIMIT = 8;
const BACKFILL_LIMIT = 30;
const EMPTY_OBJ: Record<string, any> = {};
const EMPTY_ARR: any[] = [];

function useNotificationsData() {
  const tasks = useStore((s) => (s.tasks ? scopedTasksOf(s) : EMPTY_ARR));
  const projects = useStore((s) => (s.projects ? scopedProjectsOf(s) : EMPTY_ARR));
  const activeSpace = useStore((s) => (s.spaces ? activeSpaceOf(s) : undefined));
  const briefs = useStore((s) => s.briefs ?? EMPTY_OBJ);
  const diffTotals = useStore((s) => s.diffTotals ?? EMPTY_OBJ);
  const unread = useStore((s) => s.unread ?? EMPTY_OBJ);
  const liveRecords = useStore((s) => s.notificationRecords ?? EMPTY_ARR);
  const readWatermarkAt = useStore((s) => s.notifReadWatermarkAt ?? 0);
  const readIdList = useStore((s) => s.notifReadIds ?? EMPTY_ARR);
  const deviceId = useStore((s) => s.deviceId ?? null);

  const readIds = useMemo(() => new Set<string>(readIdList), [readIdList]);
  const items = useMemo(
    () =>
      buildNotificationItems({
        tasks,
        briefs,
        diffTotals,
        projects,
        unreadTasks: unread,
        liveRecords,
        readWatermarkAt,
        readIds,
        activeSpaceId: activeSpace?.id ?? null,
      }),
    [tasks, briefs, diffTotals, projects, unread, liveRecords, readWatermarkAt, readIds, activeSpace?.id],
  );
  const unreadCount = useMemo(() => items.reduce((n, it) => n + (it.unread ? 1 : 0), 0), [items]);
  const missingDiffTaskIds = useMemo(
    () =>
      items
        .filter((it) => {
          if (it.kind !== "task" || !it.taskId) return false;
          if (it.additions !== null || it.deletions !== null) return false;
          const b = briefs[it.taskId];
          return !deviceId || !b?.exec_device || b.exec_device === deviceId;
        })
        .slice(0, BACKFILL_LIMIT)
        .map((it) => it.taskId!),
    [items, briefs, deviceId],
  );

  return { items, unreadCount, missingDiffTaskIds };
}

export function NotificationBell() {
  const [open, setOpen] = useState(false);
  const btnRef = useRef<HTMLButtonElement>(null);
  const { unreadCount } = useNotificationsData();
  const label = unreadCount > 0 ? `通知（${unreadCount} 条未读）` : "通知";

  return (
    <>
      <button
        ref={btnRef}
        type="button"
        className={"btn icon ghost notif-bell" + (open ? " on" : "")}
        title={label}
        aria-label={label}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen((v) => !v)}
      >
        <Icon name="bell" />
        {unreadCount > 0 && <span className="notif-bell-dot" aria-hidden="true" />}
      </button>
      {open && btnRef.current && (
        <NotificationPopover anchor={btnRef.current} onClose={() => setOpen(false)} />
      )}
    </>
  );
}

function NotificationPopover({ anchor, onClose }: { anchor: HTMLElement; onClose: () => void }) {
  const popRef = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    const el = popRef.current;
    if (!el) return;
    const r = anchor.getBoundingClientRect();
    const w = el.offsetWidth || 380;
    const h = el.offsetHeight || 420;
    const preferredLeft = r.left < window.innerWidth / 2 ? r.left : r.right - w;
    const left = Math.max(8, Math.min(preferredLeft, window.innerWidth - w - 8));
    const top = Math.max(8, Math.min(r.bottom + 6, window.innerHeight - h - 8));
    setPos((prev) => (prev && prev.left === left && prev.top === top ? prev : { left, top }));
  });

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") onClose();
    };
    const onDown = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (!target) return;
      if (popRef.current?.contains(target) || anchor.contains(target)) return;
      onClose();
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("mousedown", onDown);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("mousedown", onDown);
    };
  }, [anchor, onClose]);

  return createPortal(
    <div
      ref={popRef}
      className="notif-pop glass"
      role="dialog"
      aria-label="通知"
      style={pos ?? { left: 8, top: 48, visibility: "hidden" }}
    >
      <NotificationPanel onClose={onClose} />
    </div>,
    document.body,
  );
}

export function NotificationPanel({ onClose, nowOverride }: { onClose?: () => void; nowOverride?: number }) {
  const { items, unreadCount, missingDiffTaskIds } = useNotificationsData();
  const [filter, setFilter] = useState<"all" | "unread">("all");
  const [toggledGroups, setToggledGroups] = useState<Partial<Record<TimeGroupKey, boolean>>>({});
  const [expandedAllInGroup, setExpandedAllInGroup] = useState<Partial<Record<TimeGroupKey, boolean>>>({});
  const requestedRef = useRef<Set<string>>(new Set());

  const now = nowOverride ?? Date.now();

  useEffect(() => {
    const toFetch = missingDiffTaskIds.filter((id) => !requestedRef.current.has(id));
    if (!toFetch.length) return;
    for (const id of toFetch) requestedRef.current.add(id);
    actions.fetchDiffTotals?.(toFetch);
  }, [missingDiffTaskIds]);

  const filtered = useMemo(
    () => (filter === "unread" ? items.filter((it) => it.unread) : items),
    [items, filter],
  );
  const groups = useMemo(() => groupNotificationsByTime(filtered, now), [filtered, now]);
  const defaultOpen = useMemo(() => defaultExpandedTimeGroups(groups), [groups]);

  const isGroupOpen = (key: TimeGroupKey) => {
    const explicit = toggledGroups[key];
    if (explicit !== undefined) return explicit;
    return filter === "unread" || defaultOpen.has(key);
  };

  const toggleGroup = (key: TimeGroupKey) => {
    const cur = isGroupOpen(key);
    setToggledGroups((prev) => ({ ...prev, [key]: !cur }));
  };

  const allGroupsOpen = groups.length > 0 && groups.every((g) => isGroupOpen(g.key));
  const toggleAllGroups = () => {
    const next = !allGroupsOpen;
    const patch: Partial<Record<TimeGroupKey, boolean>> = {};
    for (const g of groups) patch[g.key] = next;
    setToggledGroups(patch);
  };

  const handleSelect = (item: NotificationItem) => {
    actions.markNotificationRead?.({ id: item.id, taskId: item.taskId, at: item.at });
    if (item.targetView) {
      actions.go(item.targetView);
    } else if (item.taskId) {
      actions.go({ kind: "task", id: item.taskId });
    }
    onClose?.();
  };

  const handleMarkAllRead = () => {
    const taskIds = items.filter((it) => it.taskId).map((it) => it.taskId!);
    actions.markAllNotificationsRead?.(taskIds);
  };

  return (
    <div className="notif-panel">
      <div className="notif-head">
        <div className="notif-head-l">
          <span className="notif-title">通知</span>
          {unreadCount > 0 && (
            <span className="notif-unread-pill" aria-label={`${unreadCount} 条未读`}>
              {unreadCount > 99 ? "99+" : unreadCount}
            </span>
          )}
        </div>
        <div className="notif-head-r">
          <div className="notif-tabs" role="group" aria-label="通知筛选">
            <button
              type="button"
              className={"notif-tab" + (filter === "all" ? " on" : "")}
              aria-pressed={filter === "all"}
              onClick={() => setFilter("all")}
            >
              全部
            </button>
            <button
              type="button"
              className={"notif-tab" + (filter === "unread" ? " on" : "")}
              aria-pressed={filter === "unread"}
              onClick={() => setFilter("unread")}
            >
              未读
            </button>
          </div>
          {groups.length > 1 && (
            <button
              type="button"
              className="notif-act"
              onClick={toggleAllGroups}
              title={allGroupsOpen ? "折叠全部时间分组" : "展开全部时间分组"}
            >
              {allGroupsOpen ? "折叠" : "展开全部"}
            </button>
          )}
          <button
            type="button"
            className="notif-act"
            disabled={unreadCount === 0}
            onClick={handleMarkAllRead}
          >
            全部已读
          </button>
          <button
            type="button"
            className="btn icon ghost notif-gear"
            title="通知设置"
            aria-label="通知设置"
            onClick={() => {
              actions.go({ kind: "settings", pane: "general" });
              onClose?.();
            }}
          >
            <Icon name="gear" size={14} />
          </button>
        </div>
      </div>

      <div className="notif-body">
        {groups.length === 0 ? (
          <div className="notif-empty">
            <Icon name="bell" size={22} className="notif-empty-ic" />
            <span>{filter === "unread" ? "暂无未读通知" : "暂无通知"}</span>
            <small>任务完成、等待审批或收到协作提醒时会按时间分组展示在这里。</small>
          </div>
        ) : (
          groups.map((group) => {
            const open = isGroupOpen(group.key);
            const showAll = !!expandedAllInGroup[group.key];
            const visible = showAll ? group.items : group.items.slice(0, GROUP_PAGE_LIMIT);
            const hiddenCount = group.items.length - visible.length;
            return (
              <section key={group.key} className="notif-group">
                <button
                  type="button"
                  className="notif-group-h"
                  aria-expanded={open}
                  onClick={() => toggleGroup(group.key)}
                >
                  <Icon name="chevron" size={12} className="notif-chev" />
                  <span className="notif-group-label">{group.label}</span>
                  <span className="notif-group-meta">
                    {!open && group.unreadCount > 0 && (
                      <span
                        className="dot dot-u"
                        role="img"
                        aria-label={`${group.unreadCount} 条未读`}
                        title={`${group.unreadCount} 条未读`}
                      />
                    )}
                    <span className="notif-group-count">{group.items.length}</span>
                  </span>
                </button>
                {open && (
                  <div className="notif-group-list" role="list" aria-label={group.label}>
                    {visible.map((item) => (
                      <NotificationRow key={item.id} item={item} now={now} onSelect={handleSelect} />
                    ))}
                    {(hiddenCount > 0 || (showAll && group.items.length > GROUP_PAGE_LIMIT)) && (
                      <button
                        type="button"
                        className="notif-group-more"
                        onClick={() =>
                          setExpandedAllInGroup((prev) => ({ ...prev, [group.key]: !showAll }))
                        }
                      >
                        {showAll ? "收起" : `展开剩余 ${hiddenCount} 条`}
                      </button>
                    )}
                  </div>
                )}
              </section>
            );
          })
        )}
      </div>
    </div>
  );
}

function NotificationRow({
  item,
  now,
  onSelect,
}: {
  item: NotificationItem;
  now: number;
  onSelect: (item: NotificationItem) => void;
}) {
  const showDiff = hasVisibleDiff(item.additions, item.deletions);
  return (
    <button
      type="button"
      role="listitem"
      className={"notif-row" + (item.unread ? " unread" : "")}
      title={item.title}
      onClick={() => onSelect(item)}
    >
      <span className="notif-avatar" aria-hidden="true">
        {item.kind === "task" ? (
          item.engine ? <AgentMark engine={item.engine} /> : <Icon name="terminal" size={15} />
        ) : item.kind === "feishu" ? (
          <FeishuLogo size={16} />
        ) : item.kind === "team" ? (
          <Icon name="relay" size={15} />
        ) : (
          <Icon name="bell" size={15} />
        )}
      </span>
      <span className="notif-main">
        <span className="notif-meta">
          <span className={"notif-status " + item.tone}>{item.statusLabel}</span>
          {showDiff && (
            <span
              className="notif-diff"
              aria-label={`新增 ${item.additions ?? 0} 行，删除 ${item.deletions ?? 0} 行`}
            >
              <b className="add">+{item.additions ?? 0}</b>
              <b className="del">-{item.deletions ?? 0}</b>
            </span>
          )}
          <time className="notif-time" title={new Date(item.at).toLocaleString()}>
            {formatNotificationTime(item.at, now)}
          </time>
          {item.unread && <span className="notif-unread-dot" role="img" aria-label="未读" />}
        </span>
        <span className="notif-task-title">{item.title}</span>
        {(item.detail || item.projectName) && (
          <span className="notif-sub">{item.detail ?? item.projectName}</span>
        )}
      </span>
    </button>
  );
}
