import { Loading } from "../components/Status";
import { AgentMark } from "../components/AgentMark";
import { useEffect, useMemo, useRef, useState } from "react";
import { agentDisplayName } from "../agent";
import { api, errText, type AgentConfig, type ProjectView, type TurnActivity } from "../api";
import { Icon } from "../components/Icon";
import { Menu } from "../components/Menu";
import { modelName, useModels } from "../components/ModelPicker";
import { onPulse } from "../store";
import { fmtTok } from "../time";
import {
  assignStableColors,
  BarChart,
  calcDelta,
  dayKey,
  dayKeyMs,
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
import { SHARE_INITIAL_STATE, type UsageShareState } from "./UsageShare";

export type UsageRange = OverviewRange;
export type UsageGroup = "total" | "agent" | "place";
export interface UsageFilter {
  agent: string;
  deviceId: string;
  projectId: string;
}
export interface UsageViewState {
  range: UsageRange;
  filter: UsageFilter;
  group: UsageGroup;
}

export const USAGE_INITIAL_STATE: UsageViewState = {
  range: "week",
  filter: { agent: "", deviceId: "", projectId: "" },
  group: "agent",
};

const GROUPS: { id: UsageGroup; label: string }[] = [
  { id: "total", label: "不分组" },
  { id: "agent", label: "Agent" },
  { id: "place", label: "项目" },
];
const WEEKS = 53;
const SHARE_RANGE = { today: "1", week: "7", month: "30" } as const;

function hasRealTokens(t: TurnActivity): boolean {
  const u = t.usage;
  return !!u && (u.total > 0 || u.input > 0 || u.output > 0);
}
function tokOf(t: TurnActivity): number {
  if (!hasRealTokens(t)) return 0;
  const u = t.usage!;
  return u.total > 0 ? u.total : u.input + u.output;
}
/** 知识库问答、边聊等辅助调用只计 Token，不算任务与回合。 */
const isTurn = (t: TurnActivity) => t.purpose === "turn";
function addTask(set: Set<string>, t: TurnActivity) {
  if (isTurn(t)) set.add(t.task_id);
}
function workedMs(t: TurnActivity): number {
  return t.started_at && t.ended_at ? Math.max(0, t.ended_at - t.started_at) : 0;
}
function durationText(ms: number): string {
  if (ms <= 0) return "—";
  const m = Math.round(ms / 60_000);
  if (m < 1) return "不到 1 分";
  if (m < 60) return `${m} 分`;
  const h = Math.floor(m / 60);
  const rem = m % 60;
  return rem ? `${h} 小时 ${rem} 分` : `${h} 小时`;
}

interface BucketVal {
  tasks: number;
  tokens: number;
}
interface PartSeries {
  id: string;
  color: number; // 0..5, or -1 for Other
  tasks: number;
  tokens: number;
  buckets: BucketVal[];
}

interface UsageProps {
  projects: ProjectView[];
  agents: AgentConfig[];
  devices: Record<string, string>;
  localId: string | null;
  state: UsageViewState;
  onChange: (next: UsageViewState) => void;
  /** 打开分享页，带上当前的时间范围与筛选。 */
  onShare: (from: UsageShareState) => void;
}

export function Usage({ projects, agents, devices, localId, state, onChange, onShare }: UsageProps) {
  const [turns, setTurns] = useState<TurnActivity[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [lit, setLit] = useState<string | null>(null);
  const [solo, setSolo] = useState<string | null>(null);
  const [openMenu, setOpenMenu] = useState<{ kind: "range" | "agent" | "place"; el: HTMLElement } | null>(null);
  const { models } = useModels();

  const load = () => {
    const since = localDayStart(new Date(), -(WEEKS * 7 + 7)).getTime();
    api.turnActivity(since).then((rows) => { setTurns(rows); setError(null); }).catch((e) => setError(errText(e)));
  };

  useEffect(() => {
    load();
    return onPulse((p) => { if (p.kind === "done" || p.kind === "sync") load(); });
  }, []);

  const { range, filter, group } = state;
  const now = new Date();
  const todayStamp = dayKey(now);
  const currentHour = now.getHours();

  const deviceLabel = (id: string) => (id && id === localId ? "本机" : devices[id] || "本机");
  const projectLabel = (id: string) => (id === "__scratch__" ? "独立 / 临时任务" : projects.find((p) => p.id === id)?.name ?? "已移除的项目");

  const computed = useMemo(() => {
    const all = turns ?? [];
    const nowDate = new Date();
    const today0 = localDayStart(nowDate, 0).getTime();
    const elapsedTodayMs = Math.max(1, nowDate.getTime() - today0);
    const rangeDays = OVERVIEW_RANGES.find((r) => r.id === range)!.days;
    const hourly = range === "today";

    // 当前周期起止与上一对比周期起止
    const curStart = hourly ? today0 : localDayStart(nowDate, -(rangeDays - 1)).getTime();
    const prevStart = hourly ? localDayStart(nowDate, -1).getTime() : localDayStart(nowDate, -(rangeDays * 2 - 1)).getTime();
    const prevEnd = hourly ? prevStart + elapsedTodayMs : curStart;

    const inRangeAll = all.filter((t) => t.created_at >= curStart);

    // 筛选菜单选项（基于当前时间范围内的真实数据统计）
    const agentMap = new Map<string, { tasks: Set<string>; tokens: number }>();
    const devMap = new Map<string, { tasks: Set<string>; tokens: number; projects: Map<string, { tasks: Set<string>; tokens: number }> }>();
    for (const t of inRangeAll) {
      const eng = t.engine || "codex";
      const aEntry = agentMap.get(eng) ?? { tasks: new Set(), tokens: 0 };
      addTask(aEntry.tasks, t);
      aEntry.tokens += tokOf(t);
      agentMap.set(eng, aEntry);

      const dev = t.exec_device || localId || "local";
      const dEntry = devMap.get(dev) ?? { tasks: new Set(), tokens: 0, projects: new Map() };
      addTask(dEntry.tasks, t);
      dEntry.tokens += tokOf(t);
      const pid = t.project_id ?? "__scratch__";
      const pEntry = dEntry.projects.get(pid) ?? { tasks: new Set(), tokens: 0 };
      addTask(pEntry.tasks, t);
      pEntry.tokens += tokOf(t);
      dEntry.projects.set(pid, pEntry);
      devMap.set(dev, dEntry);
    }
    // 补齐已启用 Agent 与已知项目，即便本周期无记录也可切换查看
    for (const a of agents) {
      if (a.enabled && !agentMap.has(a.id)) agentMap.set(a.id, { tasks: new Set(), tokens: 0 });
    }
    const agentChoices = [...agentMap.entries()]
      .map(([id, v]) => ({ id, tasks: v.tasks.size, tokens: v.tokens }))
      .sort((a, b) => b.tokens - a.tokens || b.tasks - a.tasks || a.id.localeCompare(b.id));

    const projectMap = new Map<string, { tasks: Set<string>; tokens: number }>();
    for (const t of inRangeAll) {
      if (filter.deviceId && (t.exec_device || localId || "local") !== filter.deviceId) continue;
      const pid = t.project_id ?? "__scratch__";
      const pEntry = projectMap.get(pid) ?? { tasks: new Set(), tokens: 0 };
      addTask(pEntry.tasks, t);
      pEntry.tokens += tokOf(t);
      projectMap.set(pid, pEntry);
    }
    for (const p of projects) {
      if (!projectMap.has(p.id)) projectMap.set(p.id, { tasks: new Set(), tokens: 0 });
    }
    const projectChoices = [...projectMap.entries()]
      .map(([id, v]) => ({ id, tasks: v.tasks.size, tokens: v.tokens }))
      .sort((a, b) => b.tokens - a.tokens || b.tasks - a.tasks || a.id.localeCompare(b.id));

    const deviceChoices = [...devMap.entries()]
      .map(([id, v]) => ({
        id,
        tasks: v.tasks.size,
        tokens: v.tokens,
        projects: [...v.projects.entries()]
          .map(([pid, pv]) => ({ id: pid, tasks: pv.tasks.size, tokens: pv.tokens }))
          .sort((a, b) => b.tokens - a.tokens || b.tasks - a.tasks),
      }))
      .sort((a, b) => (a.id === localId ? -1 : b.id === localId ? 1 : b.tasks - a.tasks));

    // 应用顶部筛选器（作用于大数字、柱状图和全年热力图）
    const matchesFilter = (t: TurnActivity) => {
      if (filter.agent && (t.engine || "codex") !== filter.agent) return false;
      if (filter.deviceId && (t.exec_device || localId || "local") !== filter.deviceId) return false;
      if (filter.projectId) {
        const pid = t.project_id ?? "__scratch__";
        if (pid !== filter.projectId) return false;
      }
      return true;
    };

    const filteredAll = all.filter(matchesFilter);
    const cur = filteredAll.filter((t) => t.created_at >= curStart);
    const prev = filteredAll.filter((t) => t.created_at >= prevStart && t.created_at < prevEnd);

    const bucketCount = hourly ? 24 : rangeDays;
    const nowIdx = hourly ? nowDate.getHours() : bucketCount - 1;
    const bucketIndexOf = (ms: number): number => {
      if (hourly) return new Date(ms).getHours();
      const d = localDayStart(new Date(ms), 0).getTime();
      const idx = Math.round((d - curStart) / 86_400_000);
      return idx >= 0 && idx < bucketCount ? idx : -1;
    };

    const bucketTaskSets = Array.from({ length: bucketCount }, () => new Set<string>());
    const buckets: BucketVal[] = Array.from({ length: bucketCount }, () => ({ tasks: 0, tokens: 0 }));
    const curTaskSet = new Set<string>();
    const doneTaskSet = new Set<string>();
    let failedTurns = 0;
    let busyMs = 0;
    let inputTok = 0;
    let cachedTok = 0;
    let outputTok = 0;
    let reasoningTok = 0;
    let totalTok = 0;
    let tokenRecTurns = 0;
    let turnsCount = 0;
    let recordedTurns = 0;

    for (const t of cur) {
      if (isTurn(t)) {
        turnsCount += 1;
        curTaskSet.add(t.task_id);
        if (t.task_status === "done") doneTaskSet.add(t.task_id);
        if (t.status === "failed") failedTurns += 1;
        busyMs += workedMs(t);
        if (hasRealTokens(t)) recordedTurns += 1;
      }
      const bi = bucketIndexOf(t.created_at);
      if (bi >= 0) addTask(bucketTaskSets[bi], t);
      if (hasRealTokens(t)) {
        tokenRecTurns += 1;
        const u = t.usage!;
        const tot = tokOf(t);
        inputTok += u.input;
        cachedTok += u.cached;
        outputTok += u.output;
        reasoningTok += u.reasoning;
        totalTok += tot;
        if (bi >= 0) buckets[bi].tokens += tot;
      }
    }
    for (let i = 0; i < bucketCount; i++) buckets[i].tasks = bucketTaskSets[i].size;

    const prevTaskSet = new Set(prev.filter(isTurn).map((t) => t.task_id));
    const prevRecTurns = prev.filter(hasRealTokens);
    const prevTotalTok = prevRecTurns.reduce((a, t) => a + tokOf(t), 0);

    // 模型明细（仅含真实 Token 记录）
    const byModel = new Map<string, { n: number; input: number; cached: number; output: number; total: number }>();
    for (const t of cur) {
      if (!hasRealTokens(t)) continue;
      const u = t.usage!;
      const mid = u.model || "";
      const row = byModel.get(mid) ?? { n: 0, input: 0, cached: 0, output: 0, total: 0 };
      if (isTurn(t)) row.n += 1;
      row.input += u.input;
      row.cached += u.cached;
      row.output += u.output;
      row.total += tokOf(t);
      byModel.set(mid, row);
    }
    const modelRows = [...byModel.entries()]
      .map(([id, r]) => ({ id, ...r }))
      .sort((a, b) => b.total - a.total);

    // 分组拆解（参考 Hermesh usageParts：按 Agent / 环境或项目拆分，最多 6 色 + 其他，颜色稳定）
    let split: { by: "agent" | "device" | "project"; parts: PartSeries[] } | null = null;
    if (group !== "total") {
      const distinctDevices = new Set(cur.map((t) => t.exec_device || localId || "local"));
      const by: "agent" | "device" | "project" =
        group === "agent"
          ? "agent"
          : !filter.deviceId && distinctDevices.size > 1
            ? "device"
            : "project";

      const keyOf = (t: TurnActivity) =>
        by === "agent"
          ? t.engine || "codex"
          : by === "device"
            ? t.exec_device || localId || "local"
            : t.project_id ?? "__scratch__";

      const partMap = new Map<string, { taskSet: Set<string>; tokens: number; bucketSets: Set<string>[]; bucketTok: number[] }>();
      for (const t of cur) {
        const k = keyOf(t);
        let p = partMap.get(k);
        if (!p) {
          p = {
            taskSet: new Set(),
            tokens: 0,
            bucketSets: Array.from({ length: bucketCount }, () => new Set()),
            bucketTok: Array.from({ length: bucketCount }, () => 0),
          };
          partMap.set(k, p);
        }
        addTask(p.taskSet, t);
        const bi = bucketIndexOf(t.created_at);
        if (bi >= 0) addTask(p.bucketSets[bi], t);
        if (hasRealTokens(t)) {
          const tot = tokOf(t);
          p.tokens += tot;
          if (bi >= 0) p.bucketTok[bi] += tot;
        }
      }

      const sortedRaw = [...partMap.entries()]
        .map(([id, p]) => ({
          id,
          tasks: p.taskSet.size,
          tokens: p.tokens,
          buckets: Array.from({ length: bucketCount }, (_, i) => ({
            tasks: p.bucketSets[i].size,
            tokens: p.bucketTok[i],
          })),
        }))
        .filter((p) => p.tasks > 0 || p.tokens > 0)
        .sort((a, b) => b.tokens - a.tokens || b.tasks - a.tasks || a.id.localeCompare(b.id));

      // 稳定色序：优先按 Agent 注册序 / 设备序 / 名称序分配颜色
      const stableOrder =
        by === "agent"
          ? agents.map((a) => a.id)
          : by === "device"
            ? deviceChoices.map((d) => d.id)
            : [...projects.map((p) => p.id), "__scratch__"];

      const head = sortedRaw.slice(0, SERIES_COLORS);
      const tail = sortedRaw.slice(SERIES_COLORS);
      const colorById = assignStableColors(head, stableOrder);

      const parts: PartSeries[] = head.map((p) => ({
        ...p,
        color: colorById.get(p.id) ?? 0,
      }));
      if (tail.length > 0) {
        const other: PartSeries = {
          id: "__other__",
          color: -1,
          tasks: tail.reduce((a, x) => a + x.tasks, 0),
          tokens: tail.reduce((a, x) => a + x.tokens, 0),
          buckets: Array.from({ length: bucketCount }, (_, i) => ({
            tasks: tail.reduce((a, x) => a + x.buckets[i].tasks, 0),
            tokens: tail.reduce((a, x) => a + x.buckets[i].tokens, 0),
          })),
        };
        parts.push(other);
      }
      if (parts.length > 0) split = { by, parts };
    }

    // 近一年热力图（遵守筛选器，不受时间范围切换影响；分位点 4 档色阶）
    const yearTokens = new Map<string, number>();
    const yearTasks = new Map<string, Set<string>>();
    let everTokens = false;
    for (const t of filteredAll) {
      const k = dayKeyMs(t.created_at);
      const ts = yearTasks.get(k) ?? new Set<string>();
      addTask(ts, t);
      yearTasks.set(k, ts);
      if (hasRealTokens(t)) {
        everTokens = true;
        yearTokens.set(k, (yearTokens.get(k) ?? 0) + tokOf(t));
      }
    }

    const todayDate = localDayStart(nowDate, 0);
    const totalCells = WEEKS * 7;
    const startOffset = (WEEKS - 1) * 7 + todayDate.getDay();
    const startDay = localDayStart(todayDate, -startOffset);
    const cells: ({ date: Date; key: string; tokens: number; tasks: number; value: number; level: number } | null)[] = [];
    for (let i = 0; i < totalCells; i++) {
      const d = localDayStart(startDay, i);
      if (d.getTime() > todayDate.getTime()) {
        cells.push(null);
      } else {
        const key = dayKey(d);
        const tokens = yearTokens.get(key) ?? 0;
        const tasks = yearTasks.get(key)?.size ?? 0;
        cells.push({ date: d, key, tokens, tasks, value: everTokens ? tokens : tasks, level: 0 });
      }
    }
    const shownCells = cells.filter((c): c is NonNullable<typeof c> => c !== null);
    const positive = shownCells.map((c) => c.value).filter((n) => n > 0).sort((a, b) => a - b);
    const quantile = (p: number) => positive[Math.min(positive.length - 1, Math.floor(p * positive.length))];
    const cuts = positive.length > 0 ? [quantile(0.25), quantile(0.5), quantile(0.75)] : [];
    for (const c of shownCells) {
      c.level = c.value === 0 ? 0 : Math.min(4, 1 + cuts.filter((x) => c.value >= x).length);
    }
    let streak = 0;
    // 从最近一次使用的那天往前数，隔了几天没用也不归零
    for (let i = shownCells.findLastIndex((c) => c.value > 0); i >= 0 && shownCells[i].value > 0; i--) streak++;
    const yearTotalTok = shownCells.reduce((a, c) => a + c.tokens, 0);
    const yearTotalTasks = shownCells.reduce((a, c) => a + c.tasks, 0);

    return {
      hourly,
      rangeDays,
      nowIdx,
      buckets,
      tasks: curTaskSet.size,
      doneTasks: doneTaskSet.size,
      failedTurns,
      busyMs,
      turnsCount,
      recordedTurns,
      tokenRecTurns,
      inputTok,
      cachedTok,
      outputTok,
      reasoningTok,
      totalTok,
      tasksDelta: calcDelta(curTaskSet.size, prevTaskSet.size),
      tokensDelta: prevRecTurns.length > 0 && tokenRecTurns > 0 ? calcDelta(totalTok, prevTotalTok) : null,
      modelRows,
      split,
      agentChoices,
      projectChoices,
      deviceChoices,
      year: {
        cells,
        active: positive.length,
        streak,
        everTokens,
        totalTok: yearTotalTok,
        totalTasks: yearTotalTasks,
      },
    };
  }, [turns, range, filter, group, agents, projects, localId, todayStamp, currentHour]);

  if (error) return <div className="ov-card ov-empty">读取活动记录失败：{error}</div>;
  if (!turns) return <div className="ov-card ov-empty"><Loading /></div>;

  const parts = computed.split?.parts ?? [];
  const alone = parts.find((p) => p.id === solo) ?? null;

  const partName = (p: PartSeries) => {
    if (p.color < 0) return "其他";
    if (!computed.split) return p.id;
    if (computed.split.by === "agent") return agentDisplayName(p.id, agents);
    if (computed.split.by === "device") return deviceLabel(p.id);
    return projectLabel(p.id);
  };

  const rangeObj = OVERVIEW_RANGES.find((r) => r.id === range)!;
  const formatDelta = (d: number | null) => formatRangeDelta(range, d);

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

  const hasMultiDevice = computed.deviceChoices.length > 1;
  const placeChipLabel = filter.projectId
    ? `${filter.deviceId && hasMultiDevice ? `${deviceLabel(filter.deviceId)} / ` : ""}${projectLabel(filter.projectId)}`
    : filter.deviceId
      ? deviceLabel(filter.deviceId)
      : hasMultiDevice
        ? "环境 / 项目"
        : "全部项目";

  const setFilter = (patch: Partial<UsageFilter>) => {
    setSolo(null);
    onChange({ ...state, filter: { ...filter, ...patch } });
  };

  const share = () => {
    const project = !filter.projectId ? null
      : filter.projectId === "__scratch__" ? ""
        : turns.find((t) => t.project_id === filter.projectId)?.project_key ?? filter.projectId;
    onShare({
      ...SHARE_INITIAL_STATE,
      range: SHARE_RANGE[range],
      filter: { ...SHARE_INITIAL_STATE.filter, engine: filter.agent || null, project },
    });
  };

  const countHint = (tasks: number, tokens: number) =>
    tasks || tokens ? `${tasks} 个任务${tokens ? ` · ${fmtTok(tokens)} token` : ""}` : "没有任务";

  const cacheHit = computed.inputTok > 0 ? `${Math.round((computed.cachedTok / computed.inputTok) * 100)}%` : "—";

  return (
    <section className="us" aria-label="用量">
      <div className="us-filters">
        <PopButton
          label="时间范围"
          onClick={(el) => setOpenMenu({ kind: "range", el })}
        >
          {/^\d/.test(rangeObj.label) ? `近 ${rangeObj.label}` : rangeObj.label}
        </PopButton>
        <PopButton
          label="Agent"
          on={!!filter.agent}
          onClick={(el) => setOpenMenu({ kind: "agent", el })}
        >
          {filter.agent ? agentDisplayName(filter.agent, agents) : "全部 Agent"}
        </PopButton>
        <PopButton
          label={hasMultiDevice ? "环境 / 项目" : "项目"}
          on={!!filter.deviceId || !!filter.projectId}
          onClick={(el) => setOpenMenu({ kind: "place", el })}
        >
          {placeChipLabel}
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
          <button type="button" className="btn" onClick={share}><Icon name="share" />分享</button>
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

      {openMenu?.kind === "agent" && (
        <Menu anchor={{ el: openMenu.el, minWidth: 230 }} onClose={() => setOpenMenu(null)}>
          <button
            role="menuitemradio"
            aria-checked={!filter.agent}
            onClick={() => { setFilter({ agent: "" }); setOpenMenu(null); }}
          >
            <Icon name="check" className={!filter.agent ? "" : "invisible"} />
            <span>全部 Agent</span>
          </button>
          <div className="menu-sep" />
          {computed.agentChoices.map((c) => (
            <button
              key={c.id}
              role="menuitemradio"
              aria-checked={filter.agent === c.id}
              className="us-mitem"
              onClick={() => { setFilter({ agent: c.id }); setOpenMenu(null); }}
            >
              <Icon name="check" className={filter.agent === c.id ? "" : "invisible"} />
              <AgentMark engine={c.id} />
              <span className="us-mitem-t">
                <b>{agentDisplayName(c.id, agents)}</b>
                <small>{countHint(c.tasks, c.tokens)}</small>
              </span>
            </button>
          ))}
        </Menu>
      )}

      {openMenu?.kind === "place" && (
        <Menu anchor={{ el: openMenu.el, minWidth: 248 }} onClose={() => setOpenMenu(null)}>
          <button
            role="menuitemradio"
            aria-checked={!filter.deviceId && !filter.projectId}
            onClick={() => { setFilter({ deviceId: "", projectId: "" }); setOpenMenu(null); }}
          >
            <Icon name="check" className={!filter.deviceId && !filter.projectId ? "" : "invisible"} />
            <span>全部项目</span>
          </button>
          {hasMultiDevice && (
            <>
              <div className="menu-sep" />
              {computed.deviceChoices.map((d) => (
                <button
                  key={`dev-${d.id}`}
                  role="menuitemradio"
                  aria-checked={filter.deviceId === d.id && !filter.projectId}
                  className="us-mitem"
                  onClick={() => { setFilter({ deviceId: d.id, projectId: "" }); setOpenMenu(null); }}
                >
                  <Icon name="check" className={filter.deviceId === d.id && !filter.projectId ? "" : "invisible"} />
                  <span className="us-mitem-t">
                    <b>{deviceLabel(d.id)}</b>
                    <small>{countHint(d.tasks, d.tokens)}</small>
                  </span>
                </button>
              ))}
            </>
          )}
          <div className="menu-sep" />
          {computed.projectChoices.map((p) => (
            <button
              key={`proj-${p.id}`}
              role="menuitemradio"
              aria-checked={filter.projectId === p.id}
              className="us-mitem"
              onClick={() => { setFilter({ projectId: p.id }); setOpenMenu(null); }}
            >
              <Icon name="check" className={filter.projectId === p.id ? "" : "invisible"} />
              <span className="us-mitem-t">
                <b>{projectLabel(p.id)}</b>
                <small>{countHint(p.tasks, p.tokens)}</small>
              </span>
            </button>
          ))}
        </Menu>
      )}

      <div className="us-stack">
        <Measure
          title="任务"
          big={String(computed.tasks)}
          unit="个任务运行过"
          delta={formatDelta(computed.tasksDelta)}
          facts={[
            ["已完成", String(computed.doneTasks)],
            ["出错", `${computed.failedTurns} 轮`],
            ["工作时长", durationText(computed.busyMs)],
          ]}
          legend={
            computed.split && parts.length > 0 && (
              <Legend
                parts={parts}
                name={partName}
                value={(p) => String(p.tasks)}
                share={(p) => p.tasks}
                whole={computed.tasks}
                lit={setLit}
                solo={solo}
                onSolo={setSolo}
              />
            )
          }
        >
          <BarChart
            values={computed.buckets.map((b) => b.tasks)}
            now={computed.nowIdx}
            whole
            label={xLabel}
            scale={String}
            tip={(i) => {
              const n = (alone ? alone.buckets[i] : computed.buckets[i]).tasks;
              return [whenOfBucket(i), n ? `${n} 个任务运行过` : "没有任务"];
            }}
            parts={
              computed.split && parts.length > 0
                ? {
                    parts,
                    value: (b) => b.tasks,
                    name: partName,
                    text: String,
                    lit,
                    alone,
                  }
                : null
            }
          />
        </Measure>

        <Measure
          title="Token"
          big={computed.tokenRecTurns > 0 ? fmtTok(computed.totalTok) : "—"}
          bigMuted={computed.tokenRecTurns === 0}
          unit={computed.tokenRecTurns > 0 ? "token" : ""}
          delta={
            computed.tokenRecTurns === 0
              ? "暂无 Token 用量记录"
              : computed.recordedTurns < computed.turnsCount
                ? `${computed.turnsCount} 轮中有 ${computed.recordedTurns} 轮有记录`
                : formatDelta(computed.tokensDelta)
          }
          facts={[
            ["输入", computed.tokenRecTurns > 0 ? fmtTok(computed.inputTok) : "—"],
            ["输出", computed.tokenRecTurns > 0 ? fmtTok(computed.outputTok) : "—"],
            ["缓存命中", computed.tokenRecTurns > 0 ? cacheHit : "—"],
          ]}
          legend={
            computed.split && computed.tokenRecTurns > 0 && parts.some((p) => p.tokens > 0) && (
              <Legend
                parts={parts.filter((p) => p.tokens > 0)}
                name={partName}
                value={(p) => fmtTok(p.tokens)}
                share={(p) => p.tokens}
                whole={computed.totalTok}
                lit={setLit}
                solo={solo}
                onSolo={setSolo}
              />
            )
          }
        >
          <BarChart
            values={computed.buckets.map((b) => b.tokens)}
            now={computed.nowIdx}
            whole={false}
            label={xLabel}
            scale={fmtTok}
            tip={(i) => {
              const n = (alone ? alone.buckets[i] : computed.buckets[i]).tokens;
              return [whenOfBucket(i), n ? `${fmtTok(n)} token` : "没有用量"];
            }}
            parts={
              computed.split && computed.tokenRecTurns > 0 && parts.some((p) => p.tokens > 0)
                ? {
                    parts: parts.filter((p) => p.tokens > 0),
                    value: (b) => b.tokens,
                    name: partName,
                    text: fmtTok,
                    lit,
                    alone: alone && alone.tokens > 0 ? alone : null,
                  }
                : null
            }
          />
        </Measure>

        {computed.modelRows.length > 0 && (
          <section className="ov-card us-models" aria-label="模型明细">
            <table>
              <thead>
                <tr>
                  <th>模型</th>
                  <th>回合</th>
                  <th>输入</th>
                  <th>缓存命中</th>
                  <th>输出</th>
                  <th>合计</th>
                </tr>
              </thead>
              <tbody>
                {computed.modelRows.map((m) => (
                  <tr key={m.id || "unknown"}>
                    <th>
                      {modelName(models, m.id) || m.id || "未知模型"}
                      <i>
                        <u style={{ width: `${(m.total / computed.modelRows[0].total) * 100}%` }} />
                      </i>
                    </th>
                    <td>{m.n}</td>
                    <td>{fmtTok(m.input)}</td>
                    <td>{m.input ? `${Math.round((m.cached / m.input) * 100)}%` : "—"}</td>
                    <td>{fmtTok(m.output)}</td>
                    <td><b>{fmtTok(m.total)}</b></td>
                  </tr>
                ))}
              </tbody>
            </table>
          </section>
        )}

        <YearHeatmap
          cells={computed.year.cells}
          active={computed.year.active}
          streak={computed.year.streak}
          everTokens={computed.year.everTokens}
          totalTok={computed.year.totalTok}
          totalTasks={computed.year.totalTasks}
        />
      </div>

      <div className="us-foot">
        仅统计本机记录，输入包括缓存读写。
      </div>
    </section>
  );
}

function YearHeatmap({
  cells,
  active,
  streak,
  everTokens,
  totalTok,
  totalTasks,
}: {
  cells: ({ date: Date; key: string; tokens: number; tasks: number; value: number; level: number } | null)[];
  active: number;
  streak: number;
  everTokens: boolean;
  totalTok: number;
  totalTasks: number;
}) {
  const card = useRef<HTMLDivElement>(null);
  const [tip, setTip] = useState<{ i: number; x: number; y: number } | null>(null);

  const hover = (i: number, el: HTMLElement) => {
    const r = el.getBoundingClientRect();
    const b = card.current?.getBoundingClientRect();
    if (!b) return;
    setTip({
      i,
      x: Math.min(Math.max(r.left - b.left + r.width / 2, 72), b.width - 72),
      y: r.top - b.top,
    });
  };

  let lastMonth = -1;
  const months = Array.from({ length: WEEKS }, (_, w) => {
    const c = cells[w * 7];
    const m = c ? c.date.getMonth() : lastMonth;
    const text = c && m !== lastMonth ? `${m + 1}月` : "";
    lastMonth = m;
    return text;
  });

  const at = tip ? cells[tip.i] : null;
  const ariaSummary = everTokens
    ? `近一年 ${fmtTok(totalTok)} token，${active} 天有用量`
    : `近一年 ${totalTasks} 个任务，${active} 天有活动`;

  return (
    <div className="ov-card us-year" ref={card} role="group" aria-label="近一年">
      <div className="us-year-h">
        <b>近一年</b>
        <span>活跃天数 {active} · 连续使用 {streak} 天</span>
      </div>
      <div className="us-heat" style={{ ["--weeks" as string]: WEEKS }}>
        <div
          className="us-cells"
          role="img"
          aria-label={ariaSummary}
          onMouseLeave={() => setTip(null)}
        >
          {cells.map((c, i) =>
            c ? (
              <div
                key={i}
                className={`l${c.level}`}
                onMouseEnter={(e) => hover(i, e.currentTarget)}
              />
            ) : (
              <div key={i} className="none" />
            ),
          )}
        </div>
        <div className="us-months" aria-hidden="true">
          {months.map((m, i) => (
            <span key={i}>{m}</span>
          ))}
        </div>
      </div>
      <div className="us-scale" aria-hidden="true">
        少
        {[0, 1, 2, 3, 4].map((l) => (
          <div key={l} className={`l${l}`} />
        ))}
        多
      </div>
      {tip && at && (
        <div className="u-tip" style={{ left: tip.x, top: tip.y }}>
          <b>
            {everTokens
              ? at.tokens > 0
                ? `${fmtTok(at.tokens)} token`
                : at.tasks > 0
                  ? `${at.tasks} 个任务（无 Token 记录）`
                  : "没有用量"
              : at.tasks > 0
                ? `${at.tasks} 个任务运行过`
                : "没有用量"}
          </b>
          <br />
          {dayText(at.date)}
        </div>
      )}
    </div>
  );
}
