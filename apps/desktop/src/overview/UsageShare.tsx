import { useEffect, useMemo, useRef, useState } from "react";
import { agentDisplayName } from "../agent";
import { api, errText, type AgentConfig, type UsageCommitCount, type UsageFilter, type UsageStats } from "../api";
import { AgentMark } from "../components/AgentMark";
import { Icon } from "../components/Icon";
import { Menu } from "../components/Menu";
import { Loading } from "../components/Status";
import { actions, onPulse, toast, toastError, useStore } from "../store";
import { dayKey, localDayStart, PopButton } from "./shared";
import { UsageCard } from "./UsageCard";
import { buildUsageCard, type UsageCardData } from "./usageCardData";
import { imageName, paintUsageImage, usageImagePng } from "./usageImage";
import { maskedText, maskProjects, spanError, USAGE_RANGES, usagePlan, type DaySpan, type UsageRange } from "./usageRange";

export interface UsageShareState {
  range: UsageRange;
  /** 自定义范围；从未用过时为空。 */
  custom: DaySpan | null;
  filter: UsageFilter;
  showNames: boolean;
}

export const SHARE_INITIAL_STATE: UsageShareState = {
  range: "30",
  custom: null,
  filter: { engine: null, project: null, space: null, purpose: null },
  showNames: false,
};

const PURPOSES: Record<string, string> = { turn: "任务", kb_qa: "知识库问答", side_chat: "任务边聊", drift_audit: "需求偏离检测", acceptance: "核验", other: "其他辅助调用" };

/** 跨过零点后让「今天」自动前进。 */
function useToday(): string {
  const [day, setDay] = useState(() => dayKey(new Date()));
  useEffect(() => {
    const t = setInterval(() => setDay(dayKey(new Date())), 60_000);
    return () => clearInterval(t);
  }, []);
  return day;
}

/** 当前生效的主题；切换后预览要按新颜色重画。 */
function useAppliedTheme(): string {
  const read = () => document.documentElement.dataset.theme ?? "light";
  const [theme, setTheme] = useState(read);
  useEffect(() => {
    const ob = new MutationObserver(() => setTheme(read()));
    ob.observe(document.documentElement, { attributes: true, attributeFilter: ["data-theme"] });
    return () => ob.disconnect();
  }, []);
  return theme;
}

type Loaded = { key: string; stats: UsageStats; plan: ReturnType<typeof usagePlan> };
type Commits = { key: string; value: UsageCommitCount | null };

/** 用量分享页：从用量页的「分享」进入，只负责生成和导出数据卡。 */
export function UsageShare({ agents, state, onChange, onBack }: { agents: AgentConfig[]; state: UsageShareState; onChange: (next: UsageShareState) => void; onBack: () => void }) {
  const { range, custom, filter, showNames } = state;
  const spaces = useStore((s) => s.spaces);
  const today = useToday();
  const span = custom ?? { from: dayKey(localDayStart(new Date(), -29)), to: today };
  const [draft, setDraft] = useState<DaySpan | null>(null);
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [commits, setCommits] = useState<Commits | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [menu, setMenu] = useState<{ kind: keyof UsageFilter; el: HTMLElement } | null>(null);
  const [preview, setPreview] = useState(false);
  const [busy, setBusy] = useState<"copy" | "save" | null>(null);
  const turn = useRef(0);

  const key = JSON.stringify([range, range === "custom" ? span : null, filter, today]);
  // 提交与 Agent、用途没有对应关系，带这两种筛选时不统计
  const commitsApply = filter.engine === null && filter.purpose === null;

  const load = () => {
    const id = ++turn.current;
    const plan = usagePlan(range, span, new Date());
    api.usageStats({ edges: plan.edges, previous: plan.previous, filter })
      .then((stats) => { if (id === turn.current) { setLoaded({ key, stats, plan }); setError(null); } })
      .catch((e) => { if (id === turn.current) setError(errText(e)); });
    if (!commitsApply) return;
    api.usageCommitCount(plan.edges[0], plan.edges.at(-1)!, filter.space, filter.project)
      .then((value) => { if (id === turn.current) setCommits({ key, value }); })
      .catch(() => { if (id === turn.current) setCommits({ key, value: null }); });
  };
  const latest = useRef(load);
  latest.current = load;
  useEffect(() => { latest.current(); }, [key]);
  useEffect(() => {
    const off = onPulse((p) => { if (p.kind === "done" || p.kind === "sync") latest.current(); });
    return () => { turn.current++; off(); };
  }, []);

  const set = (patch: Partial<UsageShareState>) => onChange({ ...state, ...patch });
  const setFilter = (patch: Partial<UsageFilter>) => { set({ filter: { ...filter, ...patch } }); setMenu(null); };

  const stats = loaded?.stats;
  const spaceName = (id: string) => spaces.find((s) => s.id === id)?.name ?? "已移除的空间";
  const projectName = (k: string) => stats?.directory.find((p) => p.key === k)?.name ?? "独立 / 临时任务";
  const commitsReady = !commitsApply || commits?.key === key;
  const ready = loaded?.key === key && commitsReady;

  const card = useMemo<UsageCardData | null>(() => {
    if (!loaded) return null;
    const masks = maskProjects(loaded.stats.directory);
    const project = filter.project;
    const filters = [
      filter.engine !== null && agentDisplayName(filter.engine, agents),
      project !== null && (project && !showNames ? masks.has(project) ? maskedText(masks.get(project)!) : "一个项目" : projectName(project)),
      filter.purpose !== null && (PURPOSES[filter.purpose] ?? filter.purpose),
      filter.space !== null && (showNames ? spaceName(filter.space) : "一个空间"),
    ].filter((x): x is string => !!x);
    return buildUsageCard({ ...loaded, commits: commitsApply && commits?.key === loaded.key ? commits.value : null, showNames, filters });
  }, [loaded, commits, showNames, agents, spaces]);

  const exportImage = async (kind: "copy" | "save") => {
    if (!card || busy) return;
    setBusy(kind);
    try {
      const png = await usageImagePng(card);
      if (kind === "copy") {
        await api.copyUsageImage(png);
        toast("完整长图已复制", undefined, "success");
      } else if (await api.saveUsageImage(png, imageName(card))) toast("完整长图已保存", undefined, "success");
    } catch (e) {
      toastError(e, kind === "copy" ? "复制图片失败" : "保存图片失败");
    } finally {
      setBusy(null);
    }
  };

  const head = (
    <div className="us-share">
      <button type="button" className="btn" onClick={onBack}><Icon name="chevron" className="flip" />返回用量</button>
      <h2>分享用量卡</h2>
    </div>
  );
  if (error && !loaded) return <section className="us" aria-label="分享用量卡">{head}<div className="ov-card ov-empty">读取用量失败：{error}<br /><button className="btn" onClick={() => load()}>重试</button></div></section>;
  if (!loaded || !stats || !card) return <section className="us" aria-label="分享用量卡">{head}<div className="ov-card ov-empty"><Loading /></div></section>;
  if (stats.first_at === null) {
    return (
      <section className="us" aria-label="分享用量卡">{head}<div className="ov-card ov-empty">
        还没有用量记录。通过 Miaomo 发起任务、边聊或知识库问答后，会自动记到这里。<br />
        <button className="btn" onClick={() => actions.go({ kind: "new" })}>新建任务</button>
      </div></section>
    );
  }

  const chosen = (k: keyof UsageFilter) => filter[k] !== null;
  const chips: { kind: keyof UsageFilter; label: string; text: string }[] = [
    { kind: "engine", label: "Agent", text: filter.engine !== null ? agentDisplayName(filter.engine, agents) : "全部 Agent" },
    { kind: "project", label: "项目", text: filter.project !== null ? projectName(filter.project) : "全部项目" },
    { kind: "purpose", label: "用途", text: filter.purpose !== null ? PURPOSES[filter.purpose] ?? filter.purpose : "全部用途" },
    ...(stats.spaces.length > 1 || chosen("space") ? [{ kind: "space" as const, label: "空间", text: filter.space !== null ? spaceName(filter.space) : "全部空间" }] : []),
  ];
  const engines = [...new Set([...stats.engines.map((e) => e.key), ...agents.filter((a) => a.enabled).map((a) => a.id)])];
  const options: Record<keyof UsageFilter, { id: string; name: string }[]> = {
    engine: engines.map((id) => ({ id, name: agentDisplayName(id, agents) })),
    project: [...stats.directory, ...(stats.directory.some((p) => !p.key) ? [] : [{ key: "", name: "独立 / 临时任务" }])].map((p) => ({ id: p.key, name: p.name })),
    purpose: Object.entries(PURPOSES).map(([id, name]) => ({ id, name })),
    space: stats.spaces.map((id) => ({ id, name: spaceName(id) })),
  };
  const draftError = draft && spanError(draft, new Date());

  return (
    <section className="us" aria-label="分享用量卡">
      {head}
      <div className="us-filters">
        {chips.map((c) => <PopButton key={c.kind} label={c.label} on={chosen(c.kind)} onClick={(el) => setMenu({ kind: c.kind, el })}>{c.text}</PopButton>)}
        {chips.some((c) => chosen(c.kind)) && <button type="button" className="link" onClick={() => set({ filter: SHARE_INITIAL_STATE.filter })}>清除筛选</button>}
        {error && <span className="bad small">刷新失败：{error}</span>}
      </div>
      {menu && (
        <Menu anchor={{ el: menu.el, minWidth: 220 }} onClose={() => setMenu(null)}>
          <button role="menuitemradio" aria-checked={!chosen(menu.kind)} onClick={() => setFilter({ [menu.kind]: null })}>
            <Icon name="check" className={chosen(menu.kind) ? "invisible" : ""} /><span>全部{chips.find((c) => c.kind === menu.kind)?.label}</span>
          </button>
          <div className="menu-sep" />
          {options[menu.kind].map((o) => (
            <button key={o.id} role="menuitemradio" aria-checked={filter[menu.kind] === o.id} onClick={() => setFilter({ [menu.kind]: o.id })}>
              <Icon name="check" className={filter[menu.kind] === o.id ? "" : "invisible"} />
              {menu.kind === "engine" && <AgentMark engine={o.id} />}<span>{o.name}</span>
            </button>
          ))}
        </Menu>
      )}

      <div className="mm" aria-busy={!ready}>
        <div className="mm-bar">
          <div className="mm-ranges" role="radiogroup" aria-label="时间范围">
            {USAGE_RANGES.map((r) => (
              <button key={r.id} type="button" role="radio" aria-checked={range === r.id}
                onClick={() => { if (r.id === "custom") setDraft(draft ? null : span); else { setDraft(null); set({ range: r.id }); } }}>{r.label}</button>
            ))}
          </div>
          <button type="button" disabled={!ready || !!busy} onClick={() => exportImage("copy")}><Icon name="copy" />{busy === "copy" ? "正在复制" : "复制图片"}</button>
          <button type="button" className="primary" disabled={!ready || !!busy} onClick={() => exportImage("save")}><Icon name="arrowDown" />{busy === "save" ? "正在保存" : "保存图片"}</button>
        </div>
        {draft && (
          <form className="mm-bar mm-dates" onSubmit={(e) => { e.preventDefault(); if (!draftError) { set({ range: "custom", custom: draft }); setDraft(null); } }}>
            {draftError && <span className="err" role="alert">{draftError}</span>}
            <label>从 <input type="date" required max={today} value={draft.from} onChange={(e) => setDraft({ ...draft, from: e.target.value })} /></label>
            <label>至 <input type="date" required max={today} value={draft.to} onChange={(e) => setDraft({ ...draft, to: e.target.value })} /></label>
            <button type="submit" disabled={!!draftError}>应用</button>
          </form>
        )}
        <div className="mm-bar sub">
          <span className="mm-note">长图包含全部 {card.models.length} 组模型和 {card.projectCount} 个项目</span>
          <label className="mm-switch">显示完整项目名<input type="checkbox" role="switch" className="switch" checked={showNames} onChange={(e) => set({ showNames: e.target.checked })} /></label>
          <button type="button" aria-pressed={preview} onClick={() => setPreview(!preview)}>{preview ? "返回分页视图" : "预览长图"}</button>
        </div>
        {preview ? <LongImage data={card} onFail={() => setPreview(false)} /> : <UsageCard data={card} />}
      </div>
    </section>
  );
}

/** 与导出完全相同的长图；画布直接上屏，不经过图片地址。 */
function LongImage({ data, onFail }: { data: UsageCardData; onFail: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  const [ready, setReady] = useState(false);
  const theme = useAppliedTheme();
  useEffect(() => {
    let off = false;
    let mounted: HTMLCanvasElement | null = null;
    paintUsageImage(data).then((canvas) => {
      if (off || !box.current) {
        canvas.width = canvas.height = 0;
        return;
      }
      mounted = canvas;
      canvas.className = "mm-long";
      canvas.setAttribute("role", "img");
      canvas.setAttribute("aria-label", "全部模型组合和项目的完整导出长图");
      box.current.replaceChildren(canvas);
      setReady(true);
    }).catch((e) => { if (!off) { toastError(e, "长图生成失败"); onFail(); } });
    return () => {
      off = true;
      if (mounted) {
        mounted.width = mounted.height = 0;
        mounted = null;
      }
    };
  }, [data, theme]);
  return <>{!ready && <Loading />}<div ref={box} /></>;
}
