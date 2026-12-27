import { Loading } from "./Status";
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { createPortal } from "react-dom";
import {
  api,
  errText,
  onHistorySummaryEvent,
  timeAgo,
  type BranchInfo,
  type HistoryAuthor,
  type HistoryCommit,
  type HistoryEnd,
  type HistoryEndsConfig,
  type HistoryMilestoneRule,
  type HistoryTag,
  type KbQaEvent,
  type KbRoot,
  type QaAgentInfo,
} from "../api";
import { toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { DiffView } from "./DiffView";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";
import { ModelPicker, useAgentModel } from "./ModelPicker";
import { Select } from "./Select";

const PAGE_SIZE = 60;

const ROLE_OPTIONS: { value: string; label: string }[] = [
  { value: "frontend_user", label: "用户端 / 前台" },
  { value: "frontend_admin", label: "管理端 / 后台" },
  { value: "frontend", label: "前端 / Web" },
  { value: "backend", label: "后端 / 服务端" },
  { value: "mobile", label: "移动端 / 小程序" },
  { value: "desktop", label: "桌面端" },
  { value: "shared", label: "共享 / 核心库" },
  { value: "other", label: "其他" },
];

const KIND_LABEL: Record<string, string> = {
  feat: "feat",
  fix: "fix",
  refactor: "refactor",
  docs: "docs",
  perf: "perf",
  test: "test",
  style: "style",
  chore: "chore",
  merge: "merge",
};

function roleClass(role?: string): string {
  switch (role) {
    case "frontend_user": return "role-user";
    case "frontend_admin": return "role-admin";
    case "frontend": return "role-fe";
    case "backend": return "role-be";
    case "mobile": return "role-mob";
    case "desktop": return "role-desk";
    case "shared": return "role-shared";
    default: return "role-other";
  }
}

function fmtDate(ms: number): string {
  const d = new Date(ms);
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  const day = String(d.getDate()).padStart(2, "0");
  return `${y}-${m}-${day}`;
}

function fmtDateTime(ms: number): string {
  const d = new Date(ms);
  const hh = String(d.getHours()).padStart(2, "0");
  const mm = String(d.getMinutes()).padStart(2, "0");
  return `${fmtDate(ms)} ${hh}:${mm}`;
}

function groupKeyOf(ms: number, mode: "month" | "day"): { key: string; label: string } {
  const d = new Date(ms);
  const y = d.getFullYear();
  const m = String(d.getMonth() + 1).padStart(2, "0");
  if (mode === "day") {
    const day = String(d.getDate()).padStart(2, "0");
    return { key: `${y}-${m}-${day}`, label: `${y} 年 ${m} 月 ${day} 日` };
  }
  return { key: `${y}-${m}`, label: `${y} 年 ${m} 月` };
}

const FALLBACK_MILESTONE_RULES: HistoryMilestoneRule[] = [
  {
    id: "tag",
    label: "版本标签",
    level: "tag",
    condition: "提交关联任意 Git Tag（refs/tags/*）",
    detail: "最高优先级：只要提交上打有 Git 版本标签（如 v1.0.0），即标记为版本标签并在顶部速览条展示。",
  },
  {
    id: "init",
    label: "仓库初始化",
    level: "milestone",
    condition: "无父提交（parents = 0）",
    detail: "仓库首个根提交，用于标示项目演进起点。",
  },
  {
    id: "breaking",
    label: "破坏性变更",
    level: "milestone",
    condition: "标题含 !:（如 feat!:/refactor(api)!:）或 BREAKING CHANGE",
    detail: "Conventional Commits 破坏性变更标记，提示可能影响接口兼容、数据结构或部署方式。",
  },
  {
    id: "phase_keyword",
    label: "阶段/版本里程碑",
    level: "milestone",
    condition: "标题命中 release / milestone / phase N / M1~M9 / vX.Y(.Z) / 发版 / 正式发布 / 里程碑 / 阶段N",
    detail: "当提交信息明确包含版本号或阶段交付关键词时自动归入里程碑。",
  },
  {
    id: "merge",
    label: "分支合并",
    level: "milestone",
    condition: "Merge Commit（父提交数 ≥ 2）",
    detail: "通过 --diff-merges=first-parent 统计合入改动文件并归属到对应端。",
  },
  {
    id: "cross_end_feat",
    label: "跨端重要特性",
    level: "milestone",
    condition: "提交类型为 feat 或 refactor，且同时改动 ≥ 2 个已配置端",
    detail: "提交标题以 feat:/refactor:（可带作用域）开头，且改动文件按最长路径前缀命中至少 2 个端（可在「端映射」中调整各端目录）。",
  },
  {
    id: "large_change",
    label: "大型功能/重构",
    level: "milestone",
    condition: "提交类型为 feat 或 refactor，且单次改动文件数 ≥ 10",
    detail: "即使只涉及单个端，只要类型为 feat/refactor 且变动文件达到 10 个及以上，即视为重要功能或重构里程碑。",
  },
];

function authorFilterValue(name: string, email?: string): string {
  const n = name.trim();
  const em = (email ?? "").trim();
  if (n && em) return `${n} <${em}>`;
  return em || n;
}

function fallbackImportanceDetail(c: HistoryCommit, endMap: Map<string, HistoryEnd>): string {
  const reason = c.importance_reason ?? "";
  const endNames = c.ends.map((eid) => endMap.get(eid)?.name ?? eid);
  switch (reason) {
    case "版本标签":
      return `命中规则「版本标签」：关联 Git 标签 ${c.tags.join("、")}。`;
    case "仓库初始化":
      return "命中规则「仓库初始化」：此提交无父提交（parents = 0），为仓库首个根提交。";
    case "破坏性变更":
      return "命中规则「破坏性变更」：提交标题含 !: 破坏性前缀或 BREAKING CHANGE。";
    case "阶段/版本里程碑":
      return "命中规则「阶段/版本里程碑」：提交标题命中版本/阶段关键词（release / milestone / phase / M1~M9 / vX.Y / 发版 / 里程碑 / 阶段等）。";
    case "分支合并":
      return `命中规则「分支合并」：此提交有 ${c.parents.length} 个父提交（Merge Commit），涉及 ${c.file_count} 个文件。`;
    case "跨端重要特性":
      return `命中规则「跨端重要特性」：提交类型为 ${c.commit_kind}（规则：feat / refactor）且同时改动了 ${endNames.length} 个端（${endNames.join("、")}），共 ${c.file_count} 个文件。`;
    case "大型功能/重构":
      return `命中规则「大型功能/重构」：提交类型为 ${c.commit_kind}（规则：feat / refactor）且单次改动 ${c.file_count} 个文件（达到 ≥ 10 个文件阈值）。`;
    default:
      return reason ? `命中规则「${reason}」。` : "";
  }
}

interface TipPayload {
  el: HTMLElement;
  title: string;
  body: string;
  mono?: string;
  footer?: string;
}

/** 轻量悬浮提示（Portal 到 body，避免被 .hist-item 的 content-visibility 裁剪）。 */
function HistFloatingTip({ tip }: { tip: TipPayload | null }) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    if (!tip || !ref.current) {
      setPos(null);
      return;
    }
    const anchor = tip.el.getBoundingClientRect();
    const box = ref.current.getBoundingClientRect();
    const pad = 10;
    let left = anchor.left;
    if (left + box.width > window.innerWidth - pad) {
      left = Math.max(pad, window.innerWidth - pad - box.width);
    }
    let top = anchor.top - box.height - 8;
    if (top < pad) {
      top = Math.min(window.innerHeight - pad - box.height, anchor.bottom + 8);
    }
    setPos({ left, top });
  }, [tip]);

  if (!tip) return null;
  return createPortal(
    <div
      ref={ref}
      role="tooltip"
      className="hist-tip glass"
      style={pos ? { left: pos.left, top: pos.top } : { left: 0, top: 0, visibility: "hidden" }}
    >
      <div className="hist-tip-title">{tip.title}</div>
      {tip.mono && <div className="hist-tip-mono">{tip.mono}</div>}
      {tip.body && <div className="hist-tip-body">{tip.body}</div>}
      {tip.footer && <div className="hist-tip-foot">{tip.footer}</div>}
    </div>,
    document.body,
  );
}

export function ProjectHistoryPanel({
  projectId,
  projectName,
  kbRoots,
  onDocWritten,
}: {
  projectId: string;
  projectName: string;
  kbRoots: KbRoot[];
  onDocWritten: (path: string) => void;
}) {
  const [endsCfg, setEndsCfg] = useState<HistoryEndsConfig | null>(null);
  const [branches, setBranches] = useState<BranchInfo[]>([]);
  const [rev, setRev] = useState<string>("");
  const [endFilter, setEndFilter] = useState<string>("all");
  const [authorFilter, setAuthorFilter] = useState<string>("");
  const [onlyImportant, setOnlyImportant] = useState<boolean>(false);
  const [groupMode, setGroupMode] = useState<"month" | "day">("month");
  const [queryInput, setQueryInput] = useState<string>("");
  const [query, setQuery] = useState<string>("");

  const [items, setItems] = useState<HistoryCommit[]>([]);
  const [tags, setTags] = useState<HistoryTag[]>([]);
  const [authors, setAuthors] = useState<HistoryAuthor[]>([]);
  const [nextCursor, setNextCursor] = useState<number | null>(null);
  const [hasMore, setHasMore] = useState<boolean>(false);
  const [scannedTotal, setScannedTotal] = useState<number>(0);
  const [totalCommits, setTotalCommits] = useState<number | null>(null);
  const [loading, setLoading] = useState<boolean>(false);
  const [loadingMore, setLoadingMore] = useState<boolean>(false);
  const [error, setError] = useState<string | null>(null);

  const [expanded, setExpanded] = useState<string | null>(null);
  const [diffModal, setDiffModal] = useState<{ commit: HistoryCommit; diff: string | null; error?: string } | null>(null);
  const [mappingOpen, setMappingOpen] = useState<boolean>(false);
  const [rulesOpen, setRulesOpen] = useState<boolean>(false);
  const [summaryOpen, setSummaryOpen] = useState<boolean>(false);
  const [reloadTick, setReloadTick] = useState<number>(0);
  const [tip, setTip] = useState<TipPayload | null>(null);

  const reqSeq = useRef(0);
  const tipTimer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const tipOpenRef = useRef(false);
  tipOpenRef.current = !!tip;

  const showTip = useCallback((el: HTMLElement, title: string, body: string, opts?: { mono?: string; footer?: string }) => {
    clearTimeout(tipTimer.current);
    const payload: TipPayload = { el, title, body, mono: opts?.mono, footer: opts?.footer };
    if (tipOpenRef.current) setTip(payload);
    else tipTimer.current = setTimeout(() => setTip(payload), 120);
  }, []);

  const hideTip = useCallback(() => {
    clearTimeout(tipTimer.current);
    setTip(null);
  }, []);

  useEffect(() => () => clearTimeout(tipTimer.current), []);

  // 搜索输入防抖，避免大仓库频繁触发 git 扫描
  useEffect(() => {
    const t = setTimeout(() => setQuery(queryInput.trim()), 240);
    return () => clearTimeout(t);
  }, [queryInput]);

  // 切换项目时重置筛选并加载端配置与分支列表
  useEffect(() => {
    let off = false;
    setEndsCfg(null);
    setBranches([]);
    setRev("");
    setEndFilter("all");
    setAuthorFilter("");
    setOnlyImportant(false);
    setQueryInput("");
    setQuery("");
    setItems([]);
    setTags([]);
    setAuthors([]);
    setExpanded(null);
    setError(null);
    hideTip();

    Promise.all([
      api.projectHistoryEnds(projectId),
      api.projectHistoryBranches(projectId).catch(() => [] as BranchInfo[]),
    ])
      .then(([cfg, brs]) => {
        if (off) return;
        setEndsCfg(cfg);
        setBranches(brs);
      })
      .catch((e) => {
        if (!off) setError(errText(e));
      });
    return () => { off = true; };
  }, [projectId, hideTip]);

  // 首屏/筛选条件变化时加载第一页
  useEffect(() => {
    if (!endsCfg) return;
    const seq = ++reqSeq.current;
    setLoading(true);
    setError(null);
    api
      .projectHistoryPage(projectId, {
        rev: rev || null,
        end_id: endFilter,
        only_important: onlyImportant,
        author: authorFilter || null,
        query: query || null,
        cursor: 0,
        limit: PAGE_SIZE,
      })
      .then((page) => {
        if (seq !== reqSeq.current) return;
        setItems(page.items);
        setTags(page.tags);
        if (page.authors) setAuthors(page.authors);
        setNextCursor(page.next_cursor);
        setHasMore(page.has_more);
        setScannedTotal(page.scanned);
        setTotalCommits(page.total_commits);
      })
      .catch((e) => {
        if (seq !== reqSeq.current) return;
        setItems([]);
        setHasMore(false);
        setNextCursor(null);
        setError(errText(e));
      })
      .finally(() => {
        if (seq === reqSeq.current) setLoading(false);
      });
  }, [projectId, endsCfg, rev, endFilter, authorFilter, onlyImportant, query, reloadTick]);

  // 增量分页加载下一页
  const loadMore = async () => {
    if (!hasMore || nextCursor === null || loadingMore || loading) return;
    const seq = reqSeq.current;
    setLoadingMore(true);
    try {
      const page = await api.projectHistoryPage(projectId, {
        rev: rev || null,
        end_id: endFilter,
        only_important: onlyImportant,
        author: authorFilter || null,
        query: query || null,
        cursor: nextCursor,
        limit: PAGE_SIZE,
      });
      if (seq !== reqSeq.current) return;
      setItems((prev) => {
        const seen = new Set(prev.map((c) => c.hash));
        const merged = [...prev];
        for (const item of page.items) {
          if (!seen.has(item.hash)) merged.push(item);
        }
        return merged;
      });
      setNextCursor(page.next_cursor);
      setHasMore(page.has_more);
      setScannedTotal((s) => s + page.scanned);
    } catch (e) {
      toastError(e, "加载更多历史失败");
    } finally {
      if (seq === reqSeq.current) setLoadingMore(false);
    }
  };

  const endMap = useMemo(() => {
    const m = new Map<string, HistoryEnd>();
    for (const e of endsCfg?.ends ?? []) m.set(e.id, e);
    return m;
  }, [endsCfg]);

  const milestoneRules = useMemo(
    () => (endsCfg?.milestone_rules?.length ? endsCfg.milestone_rules : FALLBACK_MILESTONE_RULES),
    [endsCfg],
  );

  // 按月或按天分组时间线
  const groups = useMemo(() => {
    const out: {
      key: string;
      label: string;
      commits: HistoryCommit[];
      tagCount: number;
      milestoneCount: number;
      crossCount: number;
    }[] = [];
    const idx = new Map<string, number>();
    for (const c of items) {
      const g = groupKeyOf(c.committed_at, groupMode);
      let pos = idx.get(g.key);
      if (pos === undefined) {
        pos = out.length;
        idx.set(g.key, pos);
        out.push({ key: g.key, label: g.label, commits: [], tagCount: 0, milestoneCount: 0, crossCount: 0 });
      }
      const bucket = out[pos];
      bucket.commits.push(c);
      if (c.importance === "tag") bucket.tagCount++;
      else if (c.importance === "milestone") bucket.milestoneCount++;
      if (c.cross_end) bucket.crossCount++;
    }
    return out;
  }, [items, groupMode]);

  const openDiff = async (commit: HistoryCommit) => {
    setDiffModal({ commit, diff: null });
    try {
      const diff = await api.gitCommitDiff(`project:${projectId}`, commit.hash);
      setDiffModal({ commit, diff });
    } catch (e) {
      setDiffModal({ commit, diff: null, error: errText(e) });
    }
  };

  const authorOptions = useMemo(() => {
    const opts = [
      { value: "", label: "全部提交人" },
      ...authors.map((a) => ({
        value: authorFilterValue(a.name, a.email),
        label: a.name || a.email,
        hint: a.email ? `${a.email} · ${a.count}` : `${a.count} 次`,
      })),
    ];
    if (authorFilter && !opts.some((o) => o.value === authorFilter)) {
      opts.push({ value: authorFilter, label: authorFilter.replace(/\s*<[^>]*>$/, ""), hint: "当前筛选" });
    }
    return opts;
  }, [authors, authorFilter]);

  const localBranches = useMemo(() => branches.filter((b) => !b.remote), [branches]);
  const currentBranch = useMemo(() => localBranches.find((b) => b.current)?.name ?? "HEAD", [localBranches]);
  const ends = endsCfg?.ends ?? [];
  const multiEnd = ends.length > 1;

  return (
    <div className="hist-wrap">
      <div className="hist-bar">
        <div className="hist-bar-row">
          <div className="hist-ends" role="group" aria-label="按端筛选">
            <button
              className={"hist-chip" + (endFilter === "all" ? " on" : "")}
              aria-pressed={endFilter === "all"}
              onClick={() => setEndFilter("all")}
            >
              全部
            </button>
            {ends.map((e) => (
              <button
                key={e.id}
                className={"hist-chip" + (endFilter === e.id ? " on" : "")}
                aria-pressed={endFilter === e.id}
                title={`路径映射：${e.paths.join("、")}`}
                onClick={() => setEndFilter(e.id)}
              >
                <i className={"hist-dot " + roleClass(e.role)} />
                {e.name}
              </button>
            ))}
            {multiEnd && (
              <>
                <button
                  className={"hist-chip" + (endFilter === "__cross__" ? " on" : "")}
                  aria-pressed={endFilter === "__cross__"}
                  title="仅显示同时改动 ≥2 个端的跨端提交"
                  onClick={() => setEndFilter("__cross__")}
                >
                  <Icon name="swap" size={11} />
                  跨端
                </button>
                <button
                  className={"hist-chip" + (endFilter === "__root__" ? " on" : "")}
                  aria-pressed={endFilter === "__root__"}
                  title="仅显示改动路径不属于任何已配置端的提交（如根目录文档/CI 配置）"
                  onClick={() => setEndFilter("__root__")}
                >
                  仓库公共
                </button>
              </>
            )}
          </div>
          <div className="hist-acts">
            <button
              className="btn small"
              title="查看或手动调整各端名称与路径映射"
              onClick={() => setMappingOpen(true)}
            >
              <Icon name="gear" size={12} />
              端映射{endsCfg?.custom ? " · 已自定义" : ""}
            </button>
            <button
              className="btn small"
              title="查看版本标签、里程碑与跨端归属的判定规则"
              onClick={() => setRulesOpen(true)}
            >
              <Icon name="info" size={12} />
              判定规则
            </button>
            <button
              className="btn small primary"
              title="由本机 Agent 或直接整理当前范围的提交为演进记录并写入知识库（参考文档分类）"
              onClick={() => setSummaryOpen(true)}
            >
              <Icon name="spark" size={12} />
              AI 总结写入知识库
            </button>
          </div>
        </div>

        <div className="hist-bar-row secondary">
          <div className="seg" role="group" aria-label="提交级别筛选">
            <button className={!onlyImportant ? "on" : ""} aria-pressed={!onlyImportant} onClick={() => setOnlyImportant(false)}>
              全部提交
            </button>
            <button className={onlyImportant ? "on" : ""} aria-pressed={onlyImportant} onClick={() => setOnlyImportant(true)}>
              版本与里程碑
            </button>
          </div>

          <div className="seg" role="group" aria-label="时间分组粒度">
            <button className={groupMode === "month" ? "on" : ""} aria-pressed={groupMode === "month"} onClick={() => setGroupMode("month")}>
              按月
            </button>
            <button className={groupMode === "day" ? "on" : ""} aria-pressed={groupMode === "day"} onClick={() => setGroupMode("day")}>
              按天
            </button>
          </div>

          {localBranches.length > 0 && (
            <Select
              label="分支"
              icon="branch"
              value={rev}
              onChange={setRev}
              options={[
                { value: "", label: `当前分支 (${currentBranch})` },
                ...localBranches.map((b) => ({
                  value: b.name,
                  label: b.name,
                  hint: b.current ? "HEAD" : b.head,
                })),
              ]}
            />
          )}

          {authors.length > 0 && (
            <Select
              label="提交人"
              icon="user"
              value={authorFilter}
              onChange={setAuthorFilter}
              options={authorOptions}
            />
          )}

          <label className="side-filter hist-search">
            <Icon name="search" size={13} />
            <input
              placeholder="搜索提交、作者、邮箱、标签或路径"
              aria-label="搜索项目历史"
              value={queryInput}
              onChange={(e) => setQueryInput(e.target.value)}
              onKeyDown={(e) => e.key === "Escape" && setQueryInput("")}
            />
            {queryInput && (
              <button aria-label="清空搜索" onClick={() => setQueryInput("")}>
                <Icon name="x" size={12} />
              </button>
            )}
          </label>

          <span className="spacer" />
          <span className="hist-meta">
            已加载 {items.length} 条
            {scannedTotal > items.length ? ` · 已扫描 ${scannedTotal} 条` : ""}
            {totalCommits !== null ? ` / 共 ${totalCommits} 条` : ""}
          </span>
          <button
            className="btn icon ghost"
            title="重新读取 Git 历史"
            aria-label="刷新历史"
            onClick={() => setReloadTick((n) => n + 1)}
          >
            <Icon name="refresh" size={14} />
          </button>
        </div>

        {tags.length > 0 && (
          <div className="hist-tags-strip" aria-label="版本标签速览">
            <span className="hist-tags-label">
              <Icon name="tag" size={11} />
              版本标签
            </span>
            <div className="hist-tags-list">
              {tags.slice(0, 16).map((t) => (
                <button
                  key={t.name}
                  type="button"
                  className={"hist-tag-pill" + (queryInput === t.name ? " on" : "")}
                  aria-pressed={queryInput === t.name}
                  title={`${t.name} · ${fmtDate(t.committed_at)} · ${t.short}\n${t.subject}`}
                  onClick={() => setQueryInput((cur) => (cur === t.name ? "" : t.name))}
                >
                  <b>{t.name}</b>
                  <span>{fmtDate(t.committed_at)}</span>
                </button>
              ))}
            </div>
          </div>
        )}
      </div>

      <div className="hist-scroll" onScroll={hideTip}>
        {error ? (
          <div className="center muted">{error}</div>
        ) : loading && items.length === 0 ? (
          <div className="center"><Loading>正在读取 Git 提交历史</Loading></div>
        ) : items.length === 0 ? (
          <div className="center">
            <Icon name="clock" size={26} className="empty-i" />
            <p className="muted">
              {query || onlyImportant || endFilter !== "all" || authorFilter
                ? "当前筛选窗口内没有匹配的提交"
                : "这个仓库还没有提交记录"}
            </p>
            {hasMore && (
              <button className="btn primary" disabled={loadingMore} onClick={loadMore}>
                {loadingMore ? "继续扫描中…" : `继续向更早历史扫描（已扫描 ${scannedTotal} 条）`}
              </button>
            )}
          </div>
        ) : (
          <div className="hist-timeline">
            {groups.map((g) => (
              <section key={g.key} className="hist-group">
                <header className="hist-group-h">
                  <h3>{g.label}</h3>
                  <span className="hist-group-stat">
                    {g.commits.length} 条提交
                    {g.tagCount > 0 ? ` · ${g.tagCount} 个版本` : ""}
                    {g.milestoneCount > 0 ? ` · ${g.milestoneCount} 个里程碑` : ""}
                    {g.crossCount > 0 ? ` · ${g.crossCount} 次跨端` : ""}
                  </span>
                </header>

                <div className="hist-list">
                  {g.commits.map((c) => {
                    const isOpen = expanded === c.hash;
                    const kind = KIND_LABEL[c.commit_kind];
                    const impDetail = c.importance_detail || fallbackImportanceDetail(c, endMap);
                    const authorVal = authorFilterValue(c.author, c.author_email);
                    const isAuthorActive = !!authorFilter && authorFilter === authorVal;
                    return (
                      <div key={c.hash} className={`hist-item imp-${c.importance}${isOpen ? " open" : ""}`}>
                        <span className="hist-node" aria-hidden="true" />
                        <div className="hist-card">
                          <button
                            type="button"
                            className="hist-row"
                            aria-expanded={isOpen}
                            onClick={() => setExpanded(isOpen ? null : c.hash)}
                          >
                            <div className="hist-row-main">
                              <div className="hist-row-head">
                                {c.tags.map((t) => (
                                  <span
                                    key={t}
                                    className="hist-badge tag has-tip"
                                    aria-label={`版本标签 ${t}：${impDetail}`}
                                    onMouseEnter={(e) =>
                                      showTip(e.currentTarget, `版本标签 · ${t}`, impDetail, {
                                        footer: "点击右上角「判定规则」可查看全部判定标准",
                                      })
                                    }
                                    onMouseLeave={hideTip}
                                  >
                                    <Icon name="tag" size={10} />
                                    {t}
                                  </span>
                                ))}
                                {c.importance === "milestone" && c.importance_reason && (
                                  <span
                                    className="hist-badge milestone has-tip"
                                    aria-label={`里程碑 ${c.importance_reason}：${impDetail}`}
                                    onMouseEnter={(e) =>
                                      showTip(e.currentTarget, `里程碑 · ${c.importance_reason}`, impDetail, {
                                        footer: "点击右上角「判定规则」可查看全部 7 条判定标准",
                                      })
                                    }
                                    onMouseLeave={hideTip}
                                  >
                                    {c.importance_reason}
                                  </span>
                                )}
                                {c.importance === "normal" && kind && (
                                  <span className={"hist-kind kind-" + kind}>{kind}</span>
                                )}
                                <span className="hist-subject">{c.subject}</span>
                              </div>

                              <div className="hist-row-sub">
                                {c.ends.length > 0 ? (
                                  c.ends.map((eid) => {
                                    const e = endMap.get(eid);
                                    return (
                                      <span
                                        key={eid}
                                        className={"hist-end-tag " + roleClass(e?.role)}
                                        title={`${e?.name ?? eid}：改动 ${c.end_file_counts[eid] ?? 0} 个文件`}
                                      >
                                        <i className={"hist-dot " + roleClass(e?.role)} />
                                        {e?.name ?? eid}
                                      </span>
                                    );
                                  })
                                ) : (
                                  <span className="hist-end-tag role-other">仓库公共</span>
                                )}
                                {c.cross_end && (
                                  <span
                                    className="hist-badge cross has-tip"
                                    onMouseEnter={(e) => {
                                      const names = c.ends.map((eid) => endMap.get(eid)?.name ?? eid).join("、");
                                      showTip(
                                        e.currentTarget,
                                        "跨端改动",
                                        `本次提交同时改动了 ${c.ends.length} 个端（${names}），共 ${c.file_count} 个文件；在涉及的各端筛选下都会显示。`,
                                      );
                                    }}
                                    onMouseLeave={hideTip}
                                  >
                                    <Icon name="swap" size={10} />
                                    跨端
                                  </span>
                                )}
                                <span className="hist-sub-sep" />
                                <code className="hist-sha">{c.short}</code>
                                <span
                                  className={"hist-author has-tip" + (isAuthorActive ? " active" : "")}
                                  aria-label={`提交人：${c.author}${c.author_email ? ` <${c.author_email}>` : ""}`}
                                  onMouseEnter={(e) =>
                                    showTip(e.currentTarget, c.author, "", {
                                      mono: c.author_email ? c.author_email : "未记录提交邮箱",
                                      footer: "展开提交或使用上方「提交人」下拉框可按此人筛选",
                                    })
                                  }
                                  onMouseLeave={hideTip}
                                >
                                  <Icon name="user" size={10} />
                                  {c.author}
                                </span>
                                <span className="hist-time" title={fmtDateTime(c.committed_at)}>
                                  {timeAgo(c.committed_at)}
                                </span>
                                {c.file_count > 0 && <span className="hist-files-n">{c.file_count} 文件</span>}
                              </div>
                            </div>
                            <Icon name="chevron" size={12} className={"hist-chev" + (isOpen ? " rot" : "")} />
                          </button>

                          {isOpen && (
                            <div className="hist-detail">
                              <div className="hist-detail-bar">
                                <span className="muted small">
                                  提交 <code>{c.hash}</code> · {c.author}
                                  {c.author_email ? <> <code>&lt;{c.author_email}&gt;</code></> : null} · {fmtDateTime(c.committed_at)}
                                </span>
                                <span className="spacer" />
                                <button
                                  className={"btn small" + (isAuthorActive ? " primary" : "")}
                                  onClick={() => setAuthorFilter(isAuthorActive ? "" : authorVal)}
                                >
                                  <Icon name="user" size={11} />
                                  {isAuthorActive ? "取消按此人筛选" : "只看此提交人"}
                                </button>
                                <button
                                  className="btn small"
                                  onClick={() => {
                                    navigator.clipboard?.writeText(c.hash);
                                    toast("已复制提交哈希", c.short, "success");
                                  }}
                                >
                                  <Icon name="copy" size={11} />
                                  复制哈希
                                </button>
                                <button className="btn small" onClick={() => openDiff(c)}>
                                  <Icon name="diff" size={11} />
                                  查看 Diff
                                </button>
                              </div>

                              {c.importance !== "normal" && impDetail && (
                                <div className="hist-detail-basis">
                                  <Icon name="info" size={12} />
                                  <span>{impDetail}</span>
                                </div>
                              )}

                              {Object.keys(c.end_file_counts).length > 0 && (
                                <div className="hist-detail-counts">
                                  {c.ends.map((eid) => {
                                    const e = endMap.get(eid);
                                    return (
                                      <span key={eid} className="pill">
                                        {e?.name ?? eid}：{c.end_file_counts[eid] ?? 0} 个文件
                                      </span>
                                    );
                                  })}
                                  {c.unmatched_files > 0 && <span className="pill">仓库公共：{c.unmatched_files} 个文件</span>}
                                </div>
                              )}

                              {c.sample_files.length > 0 && (
                                <ul className="hist-file-list">
                                  {c.sample_files.map((f) => (
                                    <li key={f}>
                                      <code>{f}</code>
                                    </li>
                                  ))}
                                  {c.file_count > c.sample_files.length && (
                                    <li className="muted small">……其余 {c.file_count - c.sample_files.length} 个文件未展开</li>
                                  )}
                                </ul>
                              )}
                            </div>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              </section>
            ))}

            <div className="hist-footer">
              {hasMore ? (
                <button className="btn" disabled={loadingMore} onClick={loadMore}>
                  {loadingMore
                    ? "正在增量读取更早历史…"
                    : `加载更多历史（已加载 ${items.length} 条${totalCommits !== null ? ` / 分支共 ${totalCommits} 条` : ""}）`}
                </button>
              ) : (
                <span className="muted small">已显示全部匹配记录（共 {items.length} 条）</span>
              )}
            </div>
          </div>
        )}
      </div>

      {diffModal && (
        <Dialog
          title={`提交差异 · ${diffModal.commit.short}`}
          wide
          onClose={() => setDiffModal(null)}
          actions={
            <>
              {diffModal.error && (
                <button className="btn" onClick={() => openDiff(diffModal.commit)}>
                  <Icon name="refresh" size={12} />
                  重试
                </button>
              )}
              <button className="btn" onClick={() => setDiffModal(null)}>
                关闭
              </button>
            </>
          }
        >
          <p className="muted small" style={{ marginBottom: 10 }}>
            {diffModal.commit.subject} — {diffModal.commit.author}
            {diffModal.commit.author_email ? ` <${diffModal.commit.author_email}>` : ""} · {fmtDateTime(diffModal.commit.committed_at)}
          </p>
          {diffModal.error ? (
            <div className="banner warn">
              <Icon name="alert" size={14} />
              <span>{diffModal.error}</span>
            </div>
          ) : diffModal.diff === null ? (
            <div className="muted pad">正在加载 Diff…</div>
          ) : (
            <div className="hist-diff-box">
              <DiffView diff={diffModal.diff} />
            </div>
          )}
        </Dialog>
      )}

      {mappingOpen && endsCfg && (
        <EndMappingDialog
          projectId={projectId}
          config={endsCfg}
          onClose={() => setMappingOpen(false)}
          onOpenRules={() => {
            setMappingOpen(false);
            setRulesOpen(true);
          }}
          onSaved={(nextCfg) => {
            setEndsCfg(nextCfg);
            if (endFilter !== "all" && endFilter !== "__cross__" && endFilter !== "__root__" && !nextCfg.ends.some((e) => e.id === endFilter)) {
              setEndFilter("all");
            }
            setMappingOpen(false);
          }}
        />
      )}

      {rulesOpen && (
        <MilestoneRulesDialog
          rules={milestoneRules}
          ends={ends}
          onClose={() => setRulesOpen(false)}
          onOpenMapping={
            endsCfg
              ? () => {
                  setRulesOpen(false);
                  setMappingOpen(true);
                }
              : undefined
          }
        />
      )}

      {summaryOpen && endsCfg && (
        <HistorySummaryDialog
          projectId={projectId}
          projectName={projectName}
          ends={endsCfg.ends}
          kbRoots={kbRoots}
          initialEndId={endFilter}
          initialRev={rev}
          initialOnlyImportant={onlyImportant}
          onClose={() => setSummaryOpen(false)}
          onWritten={(path) => {
            setSummaryOpen(false);
            onDocWritten(path);
          }}
        />
      )}

      <HistFloatingTip tip={tip} />
    </div>
  );
}

// ---------------------------------------------------------------- 里程碑与跨端判定规则弹窗

function MilestoneRulesDialog({
  rules,
  ends,
  onClose,
  onOpenMapping,
}: {
  rules: HistoryMilestoneRule[];
  ends: HistoryEnd[];
  onClose: () => void;
  onOpenMapping?: () => void;
}) {
  return (
    <Dialog
      title="里程碑与跨端判定规则"
      wide
      onClose={onClose}
      actions={
        <>
          {onOpenMapping && (
            <button className="btn" onClick={onOpenMapping}>
              <Icon name="gear" size={12} />
              调整端映射
            </button>
          )}
          <span className="spacer" />
          <button className="btn primary" onClick={onClose}>
            知道了
          </button>
        </>
      }
    >
      <p className="muted small" style={{ marginBottom: 12 }}>
        每条提交按以下<strong>优先级从上到下</strong>判定一次，命中首条规则即赋予对应标签（其余为普通提交，在「版本与里程碑」模式下隐藏）。
        将鼠标悬停在时间线上的任意里程碑标签上，也可查看该提交具体命中的条件与数值。
      </p>

      <div className="hist-rules-list">
        {rules.map((r, idx) => (
          <div key={r.id} className="hist-rule-row">
            <div className="hist-rule-head">
              <span className="hist-rule-ord">#{idx + 1}</span>
              <span className={"hist-badge " + (r.level === "tag" ? "tag" : "milestone")}>
                {r.level === "tag" && <Icon name="tag" size={10} />}
                {r.label}
              </span>
              <span className="hist-rule-cond">{r.condition}</span>
            </div>
            <p className="hist-rule-desc">{r.detail}</p>
          </div>
        ))}
      </div>

      <div className="hist-rules-extra">
        <h4>端归属与跨端规则</h4>
        <ul>
          <li>
            <strong>最长路径前缀归端</strong>：每条提交改动的每个文件按最长匹配前缀归属到端（避免嵌套目录重复计数）；未命中任何配置端的文件归入「仓库公共」。
          </li>
          <li>
            <strong>跨端标记</strong>：单次提交同时命中 <strong>≥ 2 个已配置端</strong> 时自动标记「跨端」，并在涉及的每个端筛选下都会显示。
            {ends.length > 0 && (
              <> 当前项目已配置 {ends.length} 个端：{ends.map((e) => e.name).join("、")}。</>
            )}
          </li>
        </ul>
      </div>
    </Dialog>
  );
}

// ---------------------------------------------------------------- 端与路径映射编辑弹窗

interface EditableEnd {
  key: string;
  id: string;
  name: string;
  role: string;
  pathsText: string;
}

function EndMappingDialog({
  projectId,
  config,
  onClose,
  onOpenRules,
  onSaved,
}: {
  projectId: string;
  config: HistoryEndsConfig;
  onClose: () => void;
  onOpenRules: () => void;
  onSaved: (cfg: HistoryEndsConfig) => void;
}) {
  const [rows, setRows] = useState<EditableEnd[]>(() =>
    config.ends.map((e, i) => ({
      key: `${e.id}-${i}`,
      id: e.id,
      name: e.name,
      role: e.role || "other",
      pathsText: e.paths.join("\n"),
    })),
  );
  const [busy, setBusy] = useState(false);

  const updateRow = (idx: number, patch: Partial<EditableEnd>) => {
    setRows((cur) => cur.map((r, i) => (i === idx ? { ...r, ...patch } : r)));
  };

  const addRow = () => {
    setRows((cur) => [
      ...cur,
      { key: `new-${Date.now()}-${cur.length}`, id: "", name: "", role: "other", pathsText: "" },
    ]);
  };

  const appendDir = (idx: number, dir: string) => {
    setRows((cur) =>
      cur.map((r, i) => {
        if (i !== idx) return r;
        const list = r.pathsText
          .split(/[\n,，]/)
          .map((s) => s.trim())
          .filter(Boolean);
        if (!list.includes(dir)) list.push(dir);
        return { ...r, pathsText: list.join("\n") };
      }),
    );
  };

  const save = async () => {
    if (busy) return;
    const payload: HistoryEnd[] = rows.map((r) => ({
      id: r.id.trim(),
      name: r.name.trim(),
      role: r.role,
      paths: r.pathsText
        .split(/[\n,，]/)
        .map((s) => s.trim())
        .filter(Boolean),
      auto: false,
    }));
    setBusy(true);
    try {
      const next = await api.projectHistorySaveEnds(projectId, payload);
      toast("已保存端与路径映射", `共 ${next.ends.length} 个端，时间线已重新归端`, "success");
      onSaved(next);
    } catch (e) {
      toastError(e, "保存端映射失败");
    } finally {
      setBusy(false);
    }
  };

  const resetAuto = async () => {
    if (busy) return;
    setBusy(true);
    try {
      const next = await api.projectHistorySaveEnds(projectId, null);
      toast("已恢复自动探测", `识别到 ${next.ends.length} 个端`, "success");
      onSaved(next);
    } catch (e) {
      toastError(e, "恢复自动探测失败");
    } finally {
      setBusy(false);
    }
  };

  return (
    <Dialog
      title="端与路径映射"
      wide
      onClose={() => { if (!busy) onClose(); }}
      actions={
        <>
          {config.custom && (
            <button className="btn" disabled={busy} onClick={resetAuto}>
              恢复自动探测
            </button>
          )}
          <button className="btn" disabled={busy} onClick={onOpenRules}>
            <Icon name="info" size={12} />
            判定规则
          </button>
          <span className="spacer" />
          <button className="btn" disabled={busy} onClick={onClose}>
            取消
          </button>
          <button className="btn primary" disabled={busy || rows.length === 0} onClick={save}>
            {busy ? "保存中…" : "保存并重新归端"}
          </button>
        </>
      }
    >
      <p className="muted small" style={{ marginBottom: 12 }}>
        每个端可绑定一个或多个仓库相对目录前缀（每行一个，如 <code>code/frontend-user</code>、<code>backend</code>）。
        提交会按最长路径前缀归端；同时改动多个端时自动标记「跨端」并在涉及各端都显示。
      </p>

      <div className="hist-map-list">
        {rows.map((r, idx) => (
          <div key={r.key} className="hist-map-row">
            <div className="hist-map-head">
              <input
                className="input"
                placeholder="端名称，如：用户端 / 管理端 / 后端"
                value={r.name}
                onChange={(e) => updateRow(idx, { name: e.target.value })}
              />
              <Select
                label="角色"
                value={r.role}
                onChange={(v) => updateRow(idx, { role: v })}
                options={ROLE_OPTIONS}
              />
              <button
                className="btn icon ghost"
                title="删除此端"
                aria-label="删除此端"
                disabled={rows.length <= 1}
                onClick={() => setRows((cur) => cur.filter((_, i) => i !== idx))}
              >
                <Icon name="trash" size={13} />
              </button>
            </div>
            <textarea
              className="input mono"
              rows={2}
              placeholder={"路径前缀（每行一个），如：\ncode/frontend-user"}
              value={r.pathsText}
              onChange={(e) => updateRow(idx, { pathsText: e.target.value })}
            />
            {config.dirs.length > 0 && (
              <div className="hist-dir-picks">
                <span>快速填入目录：</span>
                {config.dirs.slice(0, 14).map((d) => (
                  <button key={d} type="button" onClick={() => appendDir(idx, d)}>
                    + {d}
                  </button>
                ))}
              </div>
            )}
          </div>
        ))}
      </div>

      <div style={{ marginTop: 10 }}>
        <button className="btn small" disabled={busy} onClick={addRow}>
          <Icon name="plus" size={12} />
          添加端
        </button>
      </div>
    </Dialog>
  );
}

// ---------------------------------------------------------------- 一键让 Agent 总结演进记录写入知识库

function pickDefaultKbRoot(ends: HistoryEnd[], endId: string, kbRoots: KbRoot[]): string {
  const end = ends.find((e) => e.id === endId);
  if (end) {
    for (const p of end.paths) {
      const hit = kbRoots.find((kr) => kr.scope === p && kr.kind === "docs") ?? kbRoots.find((kr) => kr.scope === p);
      if (hit) return hit.path;
    }
  }
  const rootDocs = kbRoots.find((kr) => kr.path === "docs");
  return rootDocs?.path ?? "docs";
}

function defaultTitleFor(projectName: string, ends: HistoryEnd[], endId: string): string {
  if (endId === "all") return `${projectName} 项目演进记录（全端）`;
  if (endId === "__cross__") return `${projectName} 跨端协同演进记录`;
  if (endId === "__root__") return `${projectName} 仓库公共演进记录`;
  const end = ends.find((e) => e.id === endId);
  return `${projectName} 项目演进记录（${end?.name ?? endId}）`;
}

function defaultSlugFor(endId: string): string {
  if (endId === "all") return "evolution-all";
  if (endId === "__cross__") return "evolution-cross-end";
  if (endId === "__root__") return "evolution-root";
  return `evolution-${endId}`;
}

function HistorySummaryDialog({
  projectId,
  projectName,
  ends,
  kbRoots,
  initialEndId,
  initialRev,
  initialOnlyImportant,
  onClose,
  onWritten,
}: {
  projectId: string;
  projectName: string;
  ends: HistoryEnd[];
  kbRoots: KbRoot[];
  initialEndId: string;
  initialRev: string;
  initialOnlyImportant: boolean;
  onClose: () => void;
  onWritten: (path: string) => void;
}) {
  const [agents, setAgents] = useState<QaAgentInfo[]>([]);
  const [agent, setAgent] = useState<string>(() => localStorage.getItem("dp.kbQaAgent") ?? "codex");
  const { choice: modelChoice, setChoice: setModelChoice, prepare: prepareModel } = useAgentModel("codex", "dp.historyModel");

  const [endId, setEndId] = useState<string>(initialEndId);
  const [onlyImportant, setOnlyImportant] = useState<boolean>(initialOnlyImportant);
  const [maxCommits, setMaxCommits] = useState<string>("180");
  const [targetRoot, setTargetRoot] = useState<string>(() => pickDefaultKbRoot(ends, initialEndId, kbRoots));
  const [title, setTitle] = useState<string>(() => defaultTitleFor(projectName, ends, initialEndId));
  const [slug, setSlug] = useState<string>(() => defaultSlugFor(initialEndId));
  const [overwrite, setOverwrite] = useState<boolean>(true);
  const [autoWrite, setAutoWrite] = useState<boolean>(true);

  const [runningId, setRunningId] = useState<string | null>(null);
  const [statusText, setStatusText] = useState<string | null>(null);
  const [reasoning, setReasoning] = useState<string>("");
  const [output, setOutput] = useState<string>("");
  const [streamErr, setStreamErr] = useState<string | null>(null);
  const [saving, setSaving] = useState<boolean>(false);
  const [writtenPath, setWrittenPath] = useState<string | null>(null);

  const runningIdRef = useRef<string | null>(null);
  const outputRef = useRef<string>("");
  const writeOptsRef = useRef({ targetRoot, endId, title, slug, overwrite, autoWrite });
  writeOptsRef.current = { targetRoot, endId, title, slug, overwrite, autoWrite };

  useEffect(() => {
    runningIdRef.current = runningId;
  }, [runningId]);

  useEffect(() => {
    outputRef.current = output;
  }, [output]);

  useEffect(() => {
    api
      .kbQaAgents()
      .then((list) => {
        setAgents(list);
        setAgent((cur) => {
          if (list.some((a) => a.id === cur && a.available)) return cur;
          return list.find((a) => a.available)?.id ?? cur ?? "codex";
        });
      })
      .catch(() => {});
  }, []);

  // 卸载时停止未完成的总结任务
  useEffect(() => {
    return () => {
      if (runningIdRef.current) {
        api.projectHistorySummarizeStop(runningIdRef.current).catch(() => {});
      }
    };
  }, []);

  const writeToKb = async (markdown: string) => {
    const opts = writeOptsRef.current;
    setSaving(true);
    try {
      const res = await api.projectHistoryWriteDoc({
        project_id: projectId,
        target_root: opts.targetRoot || "docs",
        end_id: opts.endId,
        rev: initialRev || null,
        title: opts.title,
        slug: opts.slug,
        content: markdown,
        overwrite: opts.overwrite,
      });
      setWrittenPath(res.path);
      toast("演进记录已写入知识库（参考文档）", res.path, "success");
    } catch (e) {
      toastError(e, "写入知识库失败");
    } finally {
      setSaving(false);
    }
  };

  useEffect(() => {
    let disposed = false;
    const un = onHistorySummaryEvent((ev: KbQaEvent) => {
      if (disposed) return;
      if (ev.type === "started") {
        if (!runningIdRef.current) {
          runningIdRef.current = ev.qa_id;
          setRunningId(ev.qa_id);
        }
        return;
      }
      if (runningIdRef.current && ev.qa_id !== runningIdRef.current) return;
      if (ev.type === "status") {
        setStatusText(ev.text);
      } else if (ev.type === "delta") {
        if (ev.kind === "reasoning") {
          setReasoning((r) => r + ev.delta);
        } else {
          setStatusText(null);
          setOutput((prev) => {
            const next = prev + ev.delta;
            outputRef.current = next;
            return next;
          });
        }
      } else if (ev.type === "done") {
        setStatusText(null);
        setRunningId(null);
        runningIdRef.current = null;
        if (ev.status === "failed") {
          setStreamErr(ev.error ?? "Agent 生成失败");
        } else if (ev.status === "completed") {
          const text = outputRef.current.trim();
          if (text && writeOptsRef.current.autoWrite) {
            writeToKb(text);
          }
        }
      }
    });
    return () => {
      disposed = true;
      un.then((f) => f());
    };
  }, [projectId, initialRev]);

  const onChangeEnd = (nextEnd: string) => {
    setEndId(nextEnd);
    setTargetRoot(pickDefaultKbRoot(ends, nextEnd, kbRoots));
    setTitle(defaultTitleFor(projectName, ends, nextEnd));
    setSlug(defaultSlugFor(nextEnd));
  };

  const startAgent = async () => {
    if (runningId || saving) return;
    setOutput("");
    outputRef.current = "";
    setReasoning("");
    setStreamErr(null);
    setWrittenPath(null);
    setStatusText("正在收集 Git 提交摘要…");
    try {
      const mc = agent === "codex" ? await prepareModel() : null;
      const res = await api.projectHistorySummarizeStart({
        project_id: projectId,
        agent,
        model: mc?.model ?? null,
        effort: mc?.effort ?? null,
        rev: initialRev || null,
        end_id: endId,
        only_important: onlyImportant,
        max_commits: Number(maxCommits) || 180,
        title,
      });
      setRunningId(res.summary_id);
      runningIdRef.current = res.summary_id;
      setStatusText(`已提取 ${res.commit_count} 条提交，正在由 ${agent} 总结演进记录…`);
    } catch (e) {
      setStatusText(null);
      setStreamErr(errText(e));
    }
  };

  const generateDeterministic = async () => {
    if (runningId || saving) return;
    setSaving(true);
    setStreamErr(null);
    setWrittenPath(null);
    try {
      const res = await api.projectHistoryWriteDoc({
        project_id: projectId,
        target_root: targetRoot || "docs",
        end_id: endId,
        rev: initialRev || null,
        only_important: onlyImportant,
        max_commits: Number(maxCommits) || 180,
        title,
        slug,
        content: null,
        overwrite,
      });
      setWrittenPath(res.path);
      toast("已生成演进记录并写入知识库（参考文档）", `${res.path}（汇总 ${res.commit_count ?? 0} 条提交）`, "success");
    } catch (e) {
      setStreamErr(errText(e));
    } finally {
      setSaving(false);
    }
  };

  const stopAgent = async () => {
    if (!runningId) return;
    await api.projectHistorySummarizeStop(runningId).catch(() => {});
    setRunningId(null);
    runningIdRef.current = null;
    setStatusText(null);
  };

  const rootOptions = useMemo(() => {
    const opts = kbRoots.map((kr) => ({
      value: kr.path,
      label: `${kr.path}/guides/`,
      hint: kr.scope ? `子项目 ${kr.scope}` : "项目根",
    }));
    if (!opts.some((o) => o.value === "docs")) {
      opts.unshift({ value: "docs", label: "docs/guides/", hint: "自动创建" });
    }
    return opts;
  }, [kbRoots]);

  const curAgentInfo = agents.find((a) => a.id === agent);
  const anyAgentReady = agents.some((a) => a.available);

  return (
    <Dialog
      title="总结项目演进记录写入知识库"
      wide
      onClose={() => {
        if (runningId) stopAgent();
        onClose();
      }}
      actions={
        <>
          <button className="btn" disabled={!!runningId || saving} onClick={generateDeterministic}>
            免 Agent 直接生成
          </button>
          <span className="spacer" />
          {runningId ? (
            <button className="btn" onClick={stopAgent}>
              <Icon name="stop" size={12} />
              停止生成
            </button>
          ) : (
            <>
              <button className="btn" onClick={onClose}>
                关闭
              </button>
              {output.trim() && !writtenPath && (
                <button className="btn" disabled={saving} onClick={() => writeToKb(output)}>
                  {saving ? "写入中…" : "写入知识库"}
                </button>
              )}
              {writtenPath ? (
                <button className="btn primary" onClick={() => onWritten(writtenPath)}>
                  打开知识库文档
                </button>
              ) : (
                <button
                  className="btn primary"
                  disabled={saving || !anyAgentReady || (curAgentInfo && !curAgentInfo.available)}
                  onClick={startAgent}
                >
                  <Icon name="spark" size={12} />
                  {autoWrite ? "一键 Agent 总结并写入" : "开始 Agent 总结"}
                </button>
              )}
            </>
          )}
        </>
      }
    >
      <div className="hist-sum-grid">
        <label className="field">
          <span>端范围</span>
          <Select
            block
            label="端范围"
            value={endId}
            onChange={onChangeEnd}
            options={[
              { value: "all", label: "全项目（按端汇总）" },
              ...ends.map((e) => ({ value: e.id, label: e.name, hint: e.paths.join(", ") })),
              ...(ends.length > 1
                ? [
                    { value: "__cross__", label: "仅跨端协同提交" },
                    { value: "__root__", label: "仅仓库公共提交" },
                  ]
                : []),
            ]}
          />
        </label>

        <label className="field">
          <span>提交范围</span>
          <Select
            block
            label="提交数量"
            value={maxCommits}
            onChange={setMaxCommits}
            options={[
              { value: "80", label: "最近 80 条提交" },
              { value: "180", label: "最近 180 条提交（推荐）" },
              { value: "360", label: "最近 360 条提交" },
              { value: "500", label: "最近 500 条提交" },
            ]}
          />
        </label>

        <label className="field">
          <span>目标知识库目录（分类：参考文档）</span>
          <Select block label="保存目录" value={targetRoot} onChange={setTargetRoot} options={rootOptions} />
        </label>

        <label className="field">
          <span>执行 Agent（复用本机登录，只读生成）</span>
          <div className="hist-agent-row">
            <Select
              label="Agent"
              value={agent}
              onChange={(v) => {
                setAgent(v);
                localStorage.setItem("dp.kbQaAgent", v);
              }}
              options={(agents.length ? agents : [{ id: "codex", name: "Codex", available: false } as QaAgentInfo]).map((a) => ({
                value: a.id,
                label: a.available ? a.name : `${a.name}（未安装）`,
              }))}
            />
            {agent === "codex" && (
              <ModelPicker
                agentId="codex"
                value={modelChoice}
                onChange={setModelChoice}
              />
            )}
          </div>
        </label>
      </div>

      <div className="hist-sum-grid" style={{ marginTop: 8 }}>
        <label className="field">
          <span>文档标题</span>
          <input className="input" value={title} onChange={(e) => setTitle(e.target.value)} />
        </label>
        <label className="field">
          <span>文件名（自动归入参考文档分类）</span>
          <input className="input mono" value={slug} onChange={(e) => setSlug(e.target.value)} placeholder="evolution-frontend-user" />
        </label>
      </div>

      <div className="hist-sum-opts">
        <label>
          <input type="checkbox" checked={onlyImportant} onChange={(e) => setOnlyImportant(e.target.checked)} />
          仅汇总版本标签与里程碑提交
        </label>
        <label>
          <input type="checkbox" checked={autoWrite} onChange={(e) => setAutoWrite(e.target.checked)} />
          生成完成后自动写入知识库（参考文档）
        </label>
        <label>
          <input type="checkbox" checked={overwrite} onChange={(e) => setOverwrite(e.target.checked)} />
          同名演进文档存在时直接更新
        </label>
      </div>

      {statusText && (
        <div className="inline-advice" role="status">
          <Icon name="spark" size={14} />
          <span>{statusText}</span>
        </div>
      )}
      {streamErr && (
        <div className="banner warn" style={{ marginTop: 10 }}>
          <Icon name="alert" size={14} />
          <span>{streamErr}</span>
        </div>
      )}
      {writtenPath && (
        <div className="banner ok" style={{ marginTop: 10 }}>
          <Icon name="checkCircle" size={14} />
          <span>
            已写入知识库（分类：参考文档）：<code>{writtenPath}</code>
          </span>
        </div>
      )}

      {(output || reasoning) && (
        <div className="hist-sum-preview">
          {reasoning && (
            <details className="hist-sum-reason">
              <summary>Agent 思考过程</summary>
              <pre>{reasoning}</pre>
            </details>
          )}
          {output && <Markdown text={output} />}
        </div>
      )}
    </Dialog>
  );
}
