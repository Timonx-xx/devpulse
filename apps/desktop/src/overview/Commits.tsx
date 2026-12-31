import { Fragment, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  errText,
  type LocalGitCommitsOverview,
  type LocalProjectCommit,
  type ProjectView,
} from "../api";
import { Icon } from "../components/Icon";
import { Menu } from "../components/Menu";
import { ProjectDot } from "../components/SessionInfo";
import { Loading } from "../components/Status";
import { onPulse, toast } from "../store";
import {
  assignStableColors,
  BarChart,
  calcDelta,
  dayKey,
  dayText,
  formatRangeDelta,
  Legend,
  localDayStart,
  Measure,
  OVERVIEW_RANGES,
  PopButton,
  RangeMenu,
  SERIES_COLORS,
  WD,
  type OverviewRange,
} from "./shared";

export type CommitsRange = OverviewRange;
export type CommitsGroup = "total" | "project";

/** 分支总是属于某个项目：不同项目的同名分支（如 main）互不混淆。 */
export interface BranchRef {
  projectId: string;
  name: string;
}

export interface CommitsFilter {
  projectId: string;
  branch: BranchRef | null;
}

export interface CommitsViewState {
  range: CommitsRange;
  filter: CommitsFilter;
  group: CommitsGroup;
}

export const COMMITS_INITIAL_STATE: CommitsViewState = {
  range: "week",
  filter: { projectId: "", branch: null },
  group: "project",
};

const GROUPS: { id: CommitsGroup; label: string }[] = [
  { id: "total", label: "不分组" },
  { id: "project", label: "项目" },
];

const SESSION_PREFIXES = ["hermesh/", "devpulse/", "codex/", "claude/"];
const PAGE_SIZE = 50;
/** 预取 60 天以覆盖「30 天」及「较前 30 天」环比，切换今天/7天/30天无需重查 Git。 */
const FETCH_DAYS = 60;

function isSessionBranch(name: string): boolean {
  return SESSION_PREFIXES.some((p) => name.startsWith(p));
}

const branchKey = (projectId: string, name: string) => `${projectId}\n${name}`;

function hasBranch(c: LocalProjectCommit, b: BranchRef): boolean {
  return c.project_id === b.projectId && c.branches.includes(b.name);
}

function hhmm(ms: number): string {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
}

function fullTime(ms: number): string {
  const d = new Date(ms);
  return `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, "0")}-${String(d.getDate()).padStart(2, "0")} ${hhmm(ms)}`;
}

function dayGroupLabel(key: string, todayKey: string, yesterdayKey: string, sampleMs: number): string {
  if (key === todayKey) return "今天";
  if (key === yesterdayKey) return "昨天";
  return dayText(new Date(sampleMs));
}

interface CommitPart {
  id: string;
  color: number;
  count: number;
  buckets: number[];
}

interface CommitsProps {
  projects: ProjectView[];
  spaceId: string | null;
  state: CommitsViewState;
  onChange: (next: CommitsViewState) => void;
}

export function Commits({ projects, spaceId, state, onChange }: CommitsProps) {
  const [data, setData] = useState<LocalGitCommitsOverview | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [lit, setLit] = useState<string | null>(null);
  const [solo, setSolo] = useState<string | null>(null);
  const [expandedRows, setExpandedRows] = useState<Set<string>>(() => new Set());
  const [visibleLimit, setVisibleLimit] = useState(PAGE_SIZE);
  const [openMenu, setOpenMenu] = useState<{ kind: "range" | "project" | "branch"; el: HTMLElement } | null>(null);
  const reqIdRef = useRef(0);

  const load = useCallback(() => {
    const reqId = ++reqIdRef.current;
    setBusy(true);
    const since = localDayStart(new Date(), -FETCH_DAYS).getTime();
    api
      .localGitCommits(since, spaceId)
      .then((res) => {
        if (reqId !== reqIdRef.current) return;
        setData(res);
        setError(null);
      })
      .catch((e) => {
        if (reqId !== reqIdRef.current) return;
        setError(errText(e));
      })
      .finally(() => {
        if (reqId === reqIdRef.current) setBusy(false);
      });
  }, [spaceId]);

  const projectFingerprint = useMemo(
    () => projects.map((p) => `${p.id}:${p.local_path ?? ""}`).join("|"),
    [projects],
  );

  useEffect(() => {
    load();
    return onPulse((p) => {
      if (p.kind === "done") load();
    });
  }, [load, projectFingerprint]);

  const { range, filter, group } = state;

  useEffect(() => {
    setVisibleLimit(PAGE_SIZE);
  }, [range, filter.projectId, filter.branch?.projectId, filter.branch?.name, solo, spaceId]);

  const now = new Date();
  const todayStamp = dayKey(now);
  const yesterdayStamp = dayKey(localDayStart(now, -1));
  const currentHour = now.getHours();

  const projectNameOf = useCallback(
    (id: string) =>
      data?.projects.find((p) => p.project_id === id)?.project_name ??
      projects.find((p) => p.id === id)?.name ??
      "已移除的项目",
    [data, projects],
  );

  const computed = useMemo(() => {
    const allCommits = data?.commits ?? [];
    const repoMetas = data?.projects ?? [];
    const nowDate = new Date();
    const today0 = localDayStart(nowDate, 0).getTime();
    const elapsedTodayMs = Math.max(1, nowDate.getTime() - today0);
    const rangeDays = OVERVIEW_RANGES.find((r) => r.id === range)!.days;
    const hourly = range === "today";

    const curStart = hourly ? today0 : localDayStart(nowDate, -(rangeDays - 1)).getTime();
    const prevStart = hourly ? localDayStart(nowDate, -1).getTime() : localDayStart(nowDate, -(rangeDays * 2 - 1)).getTime();
    const prevEnd = hourly ? prevStart + elapsedTodayMs : curStart;

    const inRangeAll = allCommits.filter((c) => c.committed_at >= curStart);

    // 项目筛选选项（保留本机已绑定仓库 + 全部项目状态）
    const projCounts = new Map<string, number>();
    for (const c of inRangeAll) {
      projCounts.set(c.project_id, (projCounts.get(c.project_id) ?? 0) + 1);
    }
    const projectChoices = repoMetas
      .map((m) => ({
        id: m.project_id,
        name: m.project_name,
        count: projCounts.get(m.project_id) ?? 0,
        hasLocalRepo: m.has_local_repo,
        error: m.error,
      }))
      .sort((a, b) => Number(b.hasLocalRepo) - Number(a.hasLocalRepo) || b.count - a.count || a.name.localeCompare(b.name));

    // 分支筛选选项（按当前项目筛选范围汇总，常规分支优先、会话分支归组在后）
    const inRangeByProj = filter.projectId
      ? inRangeAll.filter((c) => c.project_id === filter.projectId)
      : inRangeAll;

    const branches = new Map<string, BranchRef & { count: number; order: number }>();
    const registerBranch = (projectId: string, name: string) => {
      const key = branchKey(projectId, name);
      let b = branches.get(key);
      if (!b) {
        b = { projectId, name, count: 0, order: branches.size };
        branches.set(key, b);
      }
      return b;
    };

    const scopedMetas = filter.projectId
      ? repoMetas.filter((m) => m.project_id === filter.projectId)
      : repoMetas;
    for (const m of scopedMetas) {
      for (const br of m.branches) registerBranch(m.project_id, br);
    }
    for (const c of inRangeByProj) {
      for (const br of c.branches) registerBranch(c.project_id, br).count += 1;
    }

    const branchChoices = [...branches.values()]
      .map((b) => ({ ...b, projectName: projectNameOf(b.projectId), session: isSessionBranch(b.name) }))
      .filter(
        (b) =>
          b.count > 0 ||
          !b.session ||
          (b.projectId === filter.branch?.projectId && b.name === filter.branch.name),
      )
      .sort((a, b) => {
        if (a.session !== b.session) return Number(a.session) - Number(b.session);
        return b.count - a.count || a.order - b.order;
      });

    const regularBranches = branchChoices.filter((b) => !b.session);
    const sessionBranches = branchChoices.filter((b) => b.session);

    const matchesFilter = (c: LocalProjectCommit) => {
      if (filter.projectId && c.project_id !== filter.projectId) return false;
      if (filter.branch && !hasBranch(c, filter.branch)) return false;
      return true;
    };

    const filteredAll = allCommits.filter(matchesFilter);
    const cur = filteredAll.filter((c) => c.committed_at >= curStart);
    const prev = filteredAll.filter((c) => c.committed_at >= prevStart && c.committed_at < prevEnd);

    const bucketCount = hourly ? 24 : rangeDays;
    const nowIdx = hourly ? nowDate.getHours() : bucketCount - 1;
    const bucketIndexOf = (ms: number): number => {
      if (hourly) return new Date(ms).getHours();
      const d = localDayStart(new Date(ms), 0).getTime();
      const idx = Math.round((d - curStart) / 86_400_000);
      return idx >= 0 && idx < bucketCount ? idx : -1;
    };

    const buckets = Array.from({ length: bucketCount }, () => 0);
    const projectSet = new Set<string>();
    const branchSet = new Set<string>();
    const partMap = new Map<string, { count: number; buckets: number[] }>();

    for (const c of cur) {
      projectSet.add(c.project_id);
      for (const br of c.branches) branchSet.add(branchKey(c.project_id, br));
      const bi = bucketIndexOf(c.committed_at);
      if (bi >= 0) buckets[bi] += 1;

      if (group === "project") {
        let p = partMap.get(c.project_id);
        if (!p) {
          p = { count: 0, buckets: Array.from({ length: bucketCount }, () => 0) };
          partMap.set(c.project_id, p);
        }
        p.count += 1;
        if (bi >= 0) p.buckets[bi] += 1;
      }
    }

    let parts: CommitPart[] = [];
    if (group === "project" && !filter.projectId && partMap.size > 0) {
      const sortedRaw = [...partMap.entries()]
        .map(([id, v]) => ({ id, count: v.count, buckets: v.buckets }))
        .sort((a, b) => b.count - a.count || a.id.localeCompare(b.id));
      const head = sortedRaw.slice(0, SERIES_COLORS);
      const tail = sortedRaw.slice(SERIES_COLORS);
      const stableOrder = repoMetas.map((m) => m.project_id);
      const colorById = assignStableColors(head, stableOrder);
      parts = head.map((p) => ({ ...p, color: colorById.get(p.id) ?? 0 }));
      if (tail.length > 0) {
        parts.push({
          id: "__other__",
          color: -1,
          count: tail.reduce((acc, x) => acc + x.count, 0),
          buckets: Array.from({ length: bucketCount }, (_, i) =>
            tail.reduce((acc, x) => acc + x.buckets[i], 0),
          ),
        });
      }
    }

    const activeBuckets = buckets.filter((n) => n > 0).length;
    const localRepoCount = repoMetas.filter((m) => m.has_local_repo && !m.error).length;
    const skippedRepos = repoMetas.filter((m) => !!m.error);
    const noIdentityRepos = repoMetas.filter((m) => m.has_local_repo && !m.error && !m.identity);
    const truncatedRepos = repoMetas.filter((m) => m.truncated);

    return {
      hourly,
      nowIdx,
      buckets,
      cur,
      total: cur.length,
      delta: calcDelta(cur.length, prev.length),
      activeProjects: projectSet.size,
      activeBranches: branchSet.size,
      activeBuckets,
      parts,
      projectChoices,
      regularBranches,
      sessionBranches,
      localRepoCount,
      skippedRepos,
      noIdentityRepos,
      truncatedRepos,
    };
  }, [data, range, filter, group, projectNameOf, todayStamp, currentHour]);

  if (error && !data) {
    return (
      <div className="ov-card ov-empty">
        读取本机 Git 提交失败：{error}
        <br />
        <button className="btn small" disabled={busy} onClick={load}>
          重试
        </button>
      </div>
    );
  }
  if (!data) {
    return (
      <div className="ov-card ov-empty">
        <Loading />
      </div>
    );
  }

  const parts = computed.parts;
  const alone = parts.find((p) => p.id === solo) ?? null;
  const partName = (p: CommitPart) => (p.color < 0 ? "其他" : projectNameOf(p.id));
  const rangeObj = OVERVIEW_RANGES.find((r) => r.id === range)!;

  const dayOfBucket = (i: number) => localDayStart(now, -(computed.buckets.length - 1 - i));
  const xLabel = (i: number) => {
    if (computed.hourly) {
      if (i === computed.nowIdx) return "现在";
      return i % 6 === 0 && Math.abs(i - computed.nowIdx) > 1 ? `${i} 时` : "";
    }
    if (i === computed.nowIdx) return "今天";
    const d = dayOfBucket(i);
    if (range === "week") return `周${WD[d.getDay()]}`;
    return (computed.nowIdx - i) % 7 === 0 ? `${d.getMonth() + 1}/${d.getDate()}` : "";
  };
  const whenOfBucket = (i: number) => (computed.hourly ? `${i} 时` : dayText(dayOfBucket(i)));

  const shownCommits = (() => {
    if (!alone) return computed.cur;
    if (alone.color < 0) {
      const headIds = new Set(parts.filter((p) => p.color >= 0).map((p) => p.id));
      return computed.cur.filter((c) => !headIds.has(c.project_id));
    }
    return computed.cur.filter((c) => c.project_id === alone.id);
  })();

  const visibleCommits = shownCommits.slice(0, visibleLimit);
  const groupedDays: { key: string; label: string; items: LocalProjectCommit[] }[] = [];
  const byDayKey = new Map<string, { key: string; label: string; items: LocalProjectCommit[] }>();
  for (const c of visibleCommits) {
    const k = dayKey(new Date(c.committed_at));
    let g = byDayKey.get(k);
    if (!g) {
      g = { key: k, label: dayGroupLabel(k, todayStamp, yesterdayStamp, c.committed_at), items: [] };
      byDayKey.set(k, g);
      groupedDays.push(g);
    }
    g.items.push(c);
  }

  const setProjectFilter = (projectId: string) => {
    setSolo(null);
    const branch = projectId && filter.branch?.projectId !== projectId ? null : filter.branch;
    onChange({ ...state, filter: { projectId, branch } });
  };

  const setBranchFilter = (branch: BranchRef | null) => {
    setSolo(null);
    onChange({ ...state, filter: { ...filter, branch } });
  };

  const clearFilters = () => {
    setSolo(null);
    onChange({ ...state, filter: { projectId: "", branch: null } });
  };

  const branchItem = (b: (typeof computed.regularBranches)[number]) => {
    const on = filter.branch?.projectId === b.projectId && filter.branch.name === b.name;
    return (
      <button
        key={branchKey(b.projectId, b.name)}
        role="menuitemradio"
        aria-checked={on}
        className="us-mitem"
        title={`${b.projectName} / ${b.name}`}
        onClick={() => {
          setBranchFilter({ projectId: b.projectId, name: b.name });
          setOpenMenu(null);
        }}
      >
        <Icon name="check" className={on ? "" : "invisible"} />
        <Icon name="branch" size={14} />
        <span className="us-mitem-t">
          <b>
            <span className="cm-mitem-proj">{b.projectName} / </span>
            {b.name}
          </b>
          <small>{b.count > 0 ? `${b.count} 次提交` : "本周期无提交"}</small>
        </span>
      </button>
    );
  };

  const toggleExpandRow = (rowKey: string) => {
    setExpandedRows((prev) => {
      const next = new Set(prev);
      if (next.has(rowKey)) next.delete(rowKey);
      else next.add(rowKey);
      return next;
    });
  };

  const copyHash = (hash: string) => {
    if (navigator.clipboard?.writeText) {
      navigator.clipboard.writeText(hash).then(
        () => toast("已复制提交号", hash.slice(0, 8), "info"),
        () => {},
      );
    }
  };

  const hasActiveFilter = !!filter.projectId || !!filter.branch || !!solo;

  if (computed.localRepoCount === 0 && computed.total === 0) {
    return (
      <section className="us" aria-label="提交">
        <div className="ov-card ov-empty">
          当前空间还没有可读取的本机 Git 仓库，绑定本地代码目录后即可在此查看提交次数与 commit 标题。
          {computed.skippedRepos.length > 0 && (
            <div className="cm-empty-sub">
              跳过不可用目录：{computed.skippedRepos.map((r) => `${r.project_name}（${r.error}）`).join("、")}
            </div>
          )}
        </div>
        <div className="us-foot">
          仅统计本人提交，按各仓库的 Git 提交身份认定；仅在本机显示，不保存或上传团队。
        </div>
      </section>
    );
  }

  return (
    <section className="us" aria-label="提交">
      <div className="us-filters">
        <PopButton label="时间范围" onClick={(el) => setOpenMenu({ kind: "range", el })}>
          {/^\d/.test(rangeObj.label) ? `近 ${rangeObj.label}` : rangeObj.label}
        </PopButton>
        <PopButton
          label="项目"
          on={!!filter.projectId}
          onClick={(el) => setOpenMenu({ kind: "project", el })}
        >
          {filter.projectId ? projectNameOf(filter.projectId) : "全部项目"}
        </PopButton>
        <PopButton
          label="分支"
          on={!!filter.branch}
          onClick={(el) => setOpenMenu({ kind: "branch", el })}
        >
          {filter.branch ? `${projectNameOf(filter.branch.projectId)} / ${filter.branch.name}` : "全部分支"}
        </PopButton>
        <span className="us-group">
          <span className="seg" role="radiogroup" aria-label="分组">
            {GROUPS.map((g) => (
              <button
                key={g.id}
                role="radio"
                aria-checked={group === g.id}
                className={group === g.id ? "on" : ""}
                onClick={() => {
                  setSolo(null);
                  onChange({ ...state, group: g.id });
                }}
              >
                {g.label}
              </button>
            ))}
          </span>
          <button
            className="btn icon ghost"
            title="刷新本机提交"
            aria-label="刷新本机提交"
            disabled={busy}
            onClick={load}
          >
            <Icon name="refresh" />
          </button>
        </span>
      </div>

      {openMenu?.kind === "range" && (
        <RangeMenu
          anchorEl={openMenu.el}
          range={range}
          onSelect={(next) => {
            setSolo(null);
            onChange({ ...state, range: next });
          }}
          onClose={() => setOpenMenu(null)}
        />
      )}

      {openMenu?.kind === "project" && (
        <Menu anchor={{ el: openMenu.el, minWidth: 236 }} onClose={() => setOpenMenu(null)}>
          <button
            role="menuitemradio"
            aria-checked={!filter.projectId}
            onClick={() => {
              setProjectFilter("");
              setOpenMenu(null);
            }}
          >
            <Icon name="check" className={!filter.projectId ? "" : "invisible"} />
            <span>全部项目</span>
          </button>
          <div className="menu-sep" />
          {computed.projectChoices.map((p) => (
            <button
              key={p.id}
              role="menuitemradio"
              aria-checked={filter.projectId === p.id}
              className="us-mitem"
              disabled={!p.hasLocalRepo}
              onClick={() => {
                setProjectFilter(p.id);
                setOpenMenu(null);
              }}
            >
              <Icon name="check" className={filter.projectId === p.id ? "" : "invisible"} />
              <ProjectDot id={p.id} />
              <span className="us-mitem-t">
                <b>{p.name}</b>
                <small>
                  {!p.hasLocalRepo
                    ? p.error || "未绑定本机目录"
                    : p.count > 0
                      ? `${p.count} 次提交`
                      : "没有提交"}
                </small>
              </span>
            </button>
          ))}
        </Menu>
      )}

      {openMenu?.kind === "branch" && (
        <Menu anchor={{ el: openMenu.el, minWidth: 248 }} onClose={() => setOpenMenu(null)}>
          <button
            role="menuitemradio"
            aria-checked={!filter.branch}
            onClick={() => {
              setBranchFilter(null);
              setOpenMenu(null);
            }}
          >
            <Icon name="check" className={!filter.branch ? "" : "invisible"} />
            <span>全部分支</span>
          </button>
          {computed.regularBranches.length > 0 && (
            <>
              <div className="menu-sep" />
              {computed.regularBranches.map(branchItem)}
            </>
          )}
          {computed.sessionBranches.length > 0 && (
            <>
              <div className="menu-sep" />
              <div className="cm-menu-cap">会话分支</div>
              {computed.sessionBranches.map(branchItem)}
            </>
          )}
        </Menu>
      )}

      <div className="us-stack">
        <Measure
          title="提交"
          big={String(computed.total)}
          bigMuted={computed.total === 0}
          unit="次提交"
          delta={formatRangeDelta(range, computed.delta)}
          facts={[
            ["涉及项目", `${computed.activeProjects} 个`],
            ["涉及分支", `${computed.activeBranches} 个`],
            [computed.hourly ? "活跃时段" : "活跃天数", `${computed.activeBuckets} ${computed.hourly ? "小时" : "天"}`],
          ]}
          legend={
            parts.length > 0 && (
              <Legend
                parts={parts}
                name={partName}
                value={(p) => String(p.count)}
                share={(p) => p.count}
                whole={computed.total}
                lit={setLit}
                solo={solo}
                onSolo={setSolo}
              />
            )
          }
        >
          <BarChart
            values={computed.buckets}
            now={computed.nowIdx}
            whole
            label={xLabel}
            scale={String}
            tip={(i) => {
              const n = alone ? alone.buckets[i] : computed.buckets[i];
              return [whenOfBucket(i), n ? `${n} 次提交` : "没有提交"];
            }}
            parts={
              parts.length > 0
                ? {
                    parts,
                    value: (b) => b,
                    name: partName,
                    text: String,
                    lit,
                    alone,
                  }
                : null
            }
          />
        </Measure>

        <section className="ov-card cm-card" aria-label="提交记录">
          <header className="cm-head">
            <div className="cm-head-l">
              <h2>我的提交记录 · {shownCommits.length} 条（仅本机统计，不上传团队）</h2>
              {computed.truncatedRepos.length > 0 && (
                <span className="cm-hint">部分仓库提交过多，仅展示较近的部分</span>
              )}
            </div>
            {hasActiveFilter && (
              <button className="link" onClick={clearFilters}>
                清除筛选
              </button>
            )}
            {!hasActiveFilter && <span className="cm-count">涉及 {computed.activeProjects} 项目 · {computed.activeBranches} 分支</span>}
          </header>

          {shownCommits.length === 0 ? (
            <p className="ov-none">
              {hasActiveFilter ? "当前筛选条件下没有本人的提交" : `${rangeObj.label}没有本人的提交`}
            </p>
          ) : (
            <div className="cm-list">
              {groupedDays.map((day) => (
                <Fragment key={day.key}>
                  <div className="cm-day">
                    <span>{day.label}</span>
                    <em>{day.items.length} 次提交</em>
                  </div>
                  {day.items.map((c) => {
                    const rowKey = `${c.project_id}:${c.hash}`;
                    const expanded = expandedRows.has(rowKey);
                    // 当前筛选中的分支始终置顶展示，方便一眼确认命中原因
                    const picked = filter.branch && hasBranch(c, filter.branch) ? filter.branch.name : null;
                    const orderedBranches = picked
                      ? [picked, ...c.branches.filter((b) => b !== picked)]
                      : c.branches;
                    const visibleBranches = expanded ? orderedBranches : orderedBranches.slice(0, 2);
                    const hiddenCount = orderedBranches.length - visibleBranches.length;
                    const multiBranch = orderedBranches.length > 1;
                    return (
                      <div key={rowKey} className={`cm-row${c.is_merge ? " is-merge" : ""}`}>
                        <div className="cm-top">
                          <span className="cm-subj" title={c.subject}>
                            {c.is_merge && <span className="cm-merge-tag">合并</span>}
                            {c.subject || "（无提交标题）"}
                          </span>
                          <span className="cm-right">
                            <button
                              type="button"
                              className="cm-hash mono"
                              title={`点击复制提交号 ${c.hash}`}
                              onClick={() => copyHash(c.hash)}
                            >
                              {c.short}
                            </button>
                            <time title={fullTime(c.committed_at)}>{hhmm(c.committed_at)}</time>
                          </span>
                        </div>
                        <div className="cm-meta">
                          <button
                            type="button"
                            className={`cm-proj${filter.projectId === c.project_id ? " on" : ""}`}
                            title={filter.projectId === c.project_id ? "点击取消项目筛选" : `仅看 ${c.project_name}`}
                            onClick={() =>
                              setProjectFilter(filter.projectId === c.project_id ? "" : c.project_id)
                            }
                          >
                            <ProjectDot id={c.project_id} />
                            <span>{c.project_name}</span>
                          </button>
                          <span className="cm-sep" aria-hidden="true">·</span>
                          <span className="cm-author">{c.author}</span>
                          <span className="cm-branches" aria-label="所属分支">
                            {orderedBranches.length === 0 ? (
                              <span className="cm-br-none">无本地分支</span>
                            ) : (
                              <>
                                {visibleBranches.map((br) => {
                                  const active = picked === br;
                                  return (
                                    <button
                                      key={br}
                                      type="button"
                                      className={`cm-br${active ? " on" : ""}${isSessionBranch(br) ? " is-session" : ""}`}
                                      aria-pressed={active}
                                      title={active ? `取消按分支 ${br} 筛选` : `按分支 ${c.project_name} / ${br} 筛选`}
                                      onClick={() => setBranchFilter(active ? null : { projectId: c.project_id, name: br })}
                                    >
                                      <Icon name="branch" size={11} />
                                      <span>{br}</span>
                                    </button>
                                  );
                                })}
                                {hiddenCount > 0 && (
                                  <button
                                    type="button"
                                    className="cm-br-more"
                                    title={`共 ${orderedBranches.length} 个分支包含此提交：${orderedBranches.join("、")}`}
                                    aria-expanded={false}
                                    onClick={() => toggleExpandRow(rowKey)}
                                  >
                                    +{hiddenCount} 分支
                                  </button>
                                )}
                                {expanded && orderedBranches.length > 2 && (
                                  <button
                                    type="button"
                                    className="cm-br-more"
                                    aria-expanded={true}
                                    onClick={() => toggleExpandRow(rowKey)}
                                  >
                                    收起
                                  </button>
                                )}
                                {multiBranch && !expanded && hiddenCount === 0 && (
                                  <span
                                    className="cm-br-multi"
                                    title={`共 ${orderedBranches.length} 个分支包含此提交：${orderedBranches.join("、")}`}
                                  >
                                    多分支
                                  </span>
                                )}
                              </>
                            )}
                          </span>
                        </div>
                      </div>
                    );
                  })}
                </Fragment>
              ))}
            </div>
          )}

          {shownCommits.length > visibleLimit && (
            <div className="cm-more">
              <button
                type="button"
                className="btn small"
                onClick={() => setVisibleLimit((n) => n + PAGE_SIZE)}
              >
                展开更多（剩余 {shownCommits.length - visibleLimit} 条）
              </button>
            </div>
          )}
        </section>
      </div>

      {computed.skippedRepos.length > 0 && (
        <div className="cm-warn">
          <Icon name="info" size={13} />
          <span>
            已跳过 {computed.skippedRepos.length} 个不可用本地仓库：
            {computed.skippedRepos.map((r) => `${r.project_name}（${r.error}）`).join("、")}
          </span>
        </div>
      )}

      {computed.noIdentityRepos.length > 0 && (
        <div className="cm-warn">
          <Icon name="info" size={13} />
          <span>
            {computed.noIdentityRepos.map((r) => r.project_name).join("、")}{" "}
            未设置 Git 提交身份，无法认出本人提交。请先配置 git user.name 与 user.email，再刷新。
          </span>
        </div>
      )}

      <div className="us-foot">
        仅统计本人提交，按各仓库的 Git 提交身份认定；仅在本机显示，不保存或上传团队。
        {error ? ` 最近一次刷新失败：${error}` : ""}
      </div>
    </section>
  );
}
