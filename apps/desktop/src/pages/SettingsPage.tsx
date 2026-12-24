import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, formatBytes, timeAgo, type AppInfo, type AutoArchiveCandidate, type AutoArchivePreview, type CloseBehavior, type EngineSettings, type MigrationReport, type ProjectHookStatus, type StorageInfo, type UpdateConfig } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { groupProjectHooks, normLocalPath } from "../projects";
import { setTheme, useTheme, type ThemePref } from "../theme";
import { Group, Row } from "../components/Form";
import { Icon, type IconName } from "../components/Icon";
import { Markdown } from "../components/Markdown";
import { confirmDialog } from "../components/Modals";
import { Select } from "../components/Select";
import { Toolbar } from "../components/Toolbar";
import { AgentsSection } from "./AgentsSection";
import { ConnectorsSection } from "./ConnectorsSection";
import { addProjectFlow } from "./NewTaskPage";
import { FeishuDocsSettings, FeishuSection } from "./FeishuSection";
import { SyncSection } from "./SyncSection";

type Pane = "general" | "engine" | "prompt" | "projects" | "storage" | "feishu" | "feishu_docs" | "connectors" | "sync" | "about";
const PANES: [Pane, string, IconName][] = [
  ["general", "外观与常规", "overview"],
  ["engine", "Agent", "spark"],
  ["prompt", "规范与知识库", "book"],
  ["projects", "项目", "folder"],
  ["storage", "数据目录", "archive"],
  ["feishu", "飞书绑定", "link"],
  ["feishu_docs", "飞书文档", "file"],
  ["connectors", "连接器", "tool"],
  ["sync", "多设备同步", "device"],
  ["about", "关于", "alert"],
];
const DEFAULT_PANE: Pane = PANES[0][0];
const resolvePane = (initial?: string): Pane => (PANES.some((p) => p[0] === initial) ? (initial as Pane) : DEFAULT_PANE);

export function SettingsPage({ initial }: { initial?: string }) {
  const [pane, setPane] = useState<Pane>(() => resolvePane(initial));
  const [s, setS] = useState<EngineSettings | null>(null);
  const hasUpdate = useStore((st) => Boolean(st.updateCheck?.has_update));
  const hasAgentUpdate = useStore((st) => Object.values(st.agentVersions).some((v) => v.has_update));
  const [hasSyncConflict, setHasSyncConflict] = useState(false);
  const saved = useRef("");
  useEffect(() => {
    setPane(resolvePane(initial));
  }, [initial]);
  useEffect(() => {
    api.getSettings().then((v) => { saved.current = JSON.stringify(v); setS(v); }).catch(toastError);
    const checkSync = () => api.syncStatus().then((st) => setHasSyncConflict((st.conflicts?.length ?? 0) > 0)).catch(() => {});
    checkSync();
    const un = listen("dp-sync", checkSync);
    return () => { un.then((f) => f()); };
  }, []);
  /** 只在内容真的变化时写入。 */
  const save = async (next: EngineSettings) => {
    setS(next);
    const key = JSON.stringify(next);
    if (key === saved.current) return;
    try { await actions.saveSettings(next); saved.current = key; toast("已保存", "配置已更新并生效", "success"); } catch (e) { toastError(e); }
  };
  const view: Record<Pane, ReactNode> = {
    general: <Look s={s} save={save} />,
    engine: s && <AgentsSection s={s} save={save} />,
    prompt: s && <Prompt s={s} setS={setS} save={save} />,
    projects: <Projects />,
    storage: <Storage onOpenAutoArchive={() => setPane("general")} />,
    feishu: <FeishuSection />,
    feishu_docs: <FeishuDocsSettings />,
    connectors: <ConnectorsSection />,
    sync: <SyncSection />,
    about: <About onOpenStorage={() => setPane("storage")} />,
  };
  return (
    <div className="page">
      <Toolbar title="设置" />
      <div className="set">
        <nav className="set-nav" aria-label="设置分类">
          {PANES.map(([k, label, icon]) => (
            <button key={k} className={"nav" + (pane === k ? " sel" : "")} aria-current={pane === k ? "page" : undefined} onClick={() => setPane(k)}><Icon name={icon} /><span className="nav-l">{label}</span>{((k === "about" && hasUpdate) || (k === "engine" && hasAgentUpdate) || (k === "sync" && hasSyncConflict)) && <span className="dot dot-w" />}</button>
          ))}
        </nav>
        <div className="set-body" key={pane}><div className="set-form"><h2>{PANES.find((p) => p[0] === pane)![1]}</h2>{view[pane]}</div></div>
      </div>
    </div>
  );
}

const CLOSE_BEHAVIOR_OPTIONS: { value: CloseBehavior; label: string; hint: string }[] = [
  { value: "ask", label: "每次询问（默认首次询问）", hint: "点击右上角关闭按钮时弹窗选择" },
  { value: "minimize", label: "最小化到系统托盘", hint: "隐藏到托盘，后台继续执行任务并接收通知" },
  { value: "quit", label: "直接退出程序", hint: "关闭主窗口时立即停止后台服务并退出" },
];

const ARCHIVE_DAY_PRESETS = [3, 7, 14, 30];

function Look({ s, save }: { s: EngineSettings | null; save: (next: EngineSettings) => Promise<void> }) {
  const theme = useTheme();
  const [closeBehavior, setCloseBehavior] = useState<CloseBehavior>("ask");
  const [savingClose, setSavingClose] = useState(false);

  useEffect(() => {
    api.getCloseBehavior().then(setCloseBehavior).catch(() => {});
    const onChanged = (ev: Event) => {
      const val = (ev as CustomEvent<CloseBehavior>).detail;
      if (val === "ask" || val === "minimize" || val === "quit") setCloseBehavior(val);
    };
    window.addEventListener("dp-close-behavior-changed", onChanged);
    return () => window.removeEventListener("dp-close-behavior-changed", onChanged);
  }, []);

  const updateCloseBehavior = async (next: string) => {
    const val = next as CloseBehavior;
    setCloseBehavior(val);
    setSavingClose(true);
    try {
      const saved = await api.setCloseBehavior(val);
      setCloseBehavior(saved);
      toast("已保存", "关闭主窗口行为已更新", "success");
    } catch (e) {
      toastError(e, "保存关闭行为失败");
      api.getCloseBehavior().then(setCloseBehavior).catch(() => {});
    } finally {
      setSavingClose(false);
    }
  };

  return (
    <>
      <Group title="主题" note="选“跟随系统”时，会随系统的深浅色自动切换。">
        <div className="looks" role="radiogroup" aria-label="主题">
          {([["system", "跟随系统"], ["light", "浅色"], ["dark", "深色"]] as [ThemePref, string][]).map(([v, label]) => (
            <button key={v} role="radio" aria-checked={theme === v} className={"look" + (theme === v ? " on" : "")} onClick={() => setTheme(v)}>
              <span className={"look-s " + v} aria-hidden="true">{(v === "system" ? ["light", "dark"] : [v]).map((t) => <span key={t} className={"look-w " + t}><i /><u /><u /><b /></span>)}</span>
              {label}
            </button>
          ))}
        </div>
      </Group>
      <Group
        title="关闭主窗口"
        note="选择“最小化到系统托盘”后，任务执行、团队实时通知与飞书长连接会在后台保持运行；点击系统托盘图标或右键菜单可随时恢复窗口或彻底退出。"
      >
        <Row label="点击右上角关闭按钮时" desc={savingClose ? "正在保存…" : "可随时在此切换默认关闭动作"}>
          <Select
            label="关闭主窗口行为"
            value={closeBehavior}
            onChange={updateCloseBehavior}
            options={CLOSE_BEHAVIOR_OPTIONS}
          />
        </Row>
      </Group>
      {s && <AutoArchiveSection s={s} save={save} />}
    </>
  );
}

function AutoArchiveSection({ s, save }: { s: EngineSettings; save: (next: EngineSettings) => Promise<void> }) {
  const [daysInput, setDaysInput] = useState(String(s.auto_archive_days || 7));
  const [preview, setPreview] = useState<AutoArchivePreview | null>(null);
  const [loading, setLoading] = useState(false);
  const [running, setRunning] = useState(false);
  const [showAllUpcoming, setShowAllUpcoming] = useState(false);
  const [showProtected, setShowProtected] = useState(false);

  useEffect(() => {
    setDaysInput(String(s.auto_archive_days || 7));
  }, [s.auto_archive_days]);

  const parsedDays = (() => {
    const n = Number.parseInt(daysInput.trim(), 10);
    if (!Number.isFinite(n) || n < 1 || n > 365) return null;
    return n;
  })();

  const loadPreview = async (daysOverride?: number | null) => {
    setLoading(true);
    try {
      const p = await api.autoArchivePreview(daysOverride ?? parsedDays ?? s.auto_archive_days);
      setPreview(p);
      if (p.protected.some((c) => c.remaining_ms === 0)) {
        setShowProtected(true);
      }
    } catch (e) {
      toastError(e, "读取归档前列表失败");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadPreview(s.auto_archive_days);
    const onUpdated = () => { loadPreview(); };
    window.addEventListener("dp-auto-archive-updated", onUpdated);
    return () => window.removeEventListener("dp-auto-archive-updated", onUpdated);
  }, [s.auto_archive_enabled, s.auto_archive_days]);

  const commitDays = async (rawDays?: number) => {
    const n = rawDays ?? parsedDays;
    if (n == null) {
      toast("天数无效", "请输入 1 到 365 之间的整数", "warn");
      setDaysInput(String(s.auto_archive_days || 7));
      return;
    }
    setDaysInput(String(n));
    if (n !== s.auto_archive_days) {
      await save({ ...s, auto_archive_days: n });
    }
    await loadPreview(n);
  };

  const pinProtect = async (c: AutoArchiveCandidate) => {
    try {
      await api.updateTask(c.task_id, { op: "pin", pinned: true });
      toast("已置顶保护", `「${c.title}」将永不自动归档`, "success");
      await loadPreview();
    } catch (e) {
      toastError(e, "置顶失败");
    }
  };

  const runNow = async () => {
    if (!preview || preview.ready.length === 0 || running) return;
    const wtCount = preview.ready.filter((c) => c.worktree_exists).length;
    const ok = await confirmDialog(
      `立即归档 ${preview.ready.length} 个满期会话？`,
      <div>
        <p>
          将归档列表中的 {preview.ready.length} 个已满期且工作区干净的会话
          {wtCount > 0 ? `，并释放 ${wtCount} 个隔离 worktree 目录（Git 分支完整保留，可随时恢复）` : ""}。
        </p>
        <p className="muted small">有未提交改动、运行中或已置顶的会话不会受影响。</p>
      </div>,
      { okText: "立即归档" },
    );
    if (!ok) return;
    setRunning(true);
    try {
      const r = await api.autoArchiveRun();
      if (r.archived_count > 0) {
        toast(
          `已归档 ${r.archived_count} 个会话`,
          r.released_worktrees > 0 ? `释放了 ${r.released_worktrees} 个 worktree，分支均已保留` : "可在左侧「已归档」随时恢复",
          "success",
        );
      } else {
        toast("未执行归档", r.errors[0] ?? "当前没有满足条件的满期会话", "info");
      }
      await loadPreview();
    } catch (e) {
      toastError(e, "执行归档失败");
    } finally {
      setRunning(false);
    }
  };

  const openTask = (taskId: string) => actions.go({ kind: "task", id: taskId });
  const upcomingShown = preview ? (showAllUpcoming ? preview.upcoming : preview.upcoming.slice(0, 6)) : [];
  const totalEvaluated = preview ? preview.ready.length + preview.upcoming.length + preview.protected.length : 0;

  const badgeOf = (c: AutoArchiveCandidate) => {
    switch (c.reason_code) {
      case "pinned": return <span className="pill">已置顶</span>;
      case "running": return <span className="pill s-attention">运行中</span>;
      case "dirty": return <span className="pill s-attention">未提交改动 {c.dirty_count || ""}</span>;
      case "detached_head": return <span className="pill s-attention">游离 HEAD</span>;
      default: return c.status === "ready" ? <span className="pill s-done">待归档</span> : <span className="pill">即将到期</span>;
    }
  };

  return (
    <Group
      title="会话自动归档"
      note="已完成或闲置满设定天数且工作区干净的本地会话会自动归档并释放 worktree，Git 分支始终保留，取消归档或继续派活时自动重建工作区；有未提交改动、运行中（含等待审批）或已置顶的会话永不自动归档。"
    >
      <label className="fr">
        <div className="fr-t">
          开启会话自动归档
          <small>后台每 30 分钟巡检一次，仅处理本机执行且工作区干净的会话</small>
        </div>
        <input
          type="checkbox"
          className="switch"
          checked={s.auto_archive_enabled}
          onChange={(e) => save({ ...s, auto_archive_enabled: e.target.checked })}
        />
      </label>
      <Row label="闲置归档天数" desc="默认 7 天（范围 1～365 天），修改后下方归档前列表实时预览">
        <div className="archive-days">
          <div className="archive-presets">
            {ARCHIVE_DAY_PRESETS.map((d) => (
              <button
                key={d}
                type="button"
                className={"btn small" + (s.auto_archive_days === d ? " primary" : "")}
                onClick={() => commitDays(d)}
              >
                {d} 天
              </button>
            ))}
          </div>
          <div className="archive-days-input">
            <input
              type="number"
              className="input"
              aria-label="闲置归档天数"
              min={1}
              max={365}
              value={daysInput}
              onChange={(e) => {
                setDaysInput(e.target.value);
                const n = Number.parseInt(e.target.value.trim(), 10);
                if (Number.isFinite(n) && n >= 1 && n <= 365) {
                  loadPreview(n);
                }
              }}
              onBlur={() => commitDays()}
              onKeyDown={(e) => {
                if (e.key === "Enter") commitDays();
              }}
            />
            <span className="muted small">天</span>
          </div>
        </div>
      </Row>

      <div className="fr stack archive-preview-box">
        <div className="archive-head">
          <div className="fr-t">
            归档前列表
            <small>
              {preview
                ? `当前阈值 ${preview.days} 天 · 待归档 ${preview.ready.length} · 即将到期 ${preview.upcoming.length} · 受保护 ${preview.protected.length}`
                : "正在扫描本机会话与工作区状态…"}
            </small>
          </div>
          <div className="archive-actions">
            <button className="btn small" disabled={loading || running} onClick={() => loadPreview()}>
              {loading ? "扫描中…" : "刷新列表"}
            </button>
            <button
              className="btn small primary"
              disabled={running || loading || !preview || preview.ready.length === 0}
              onClick={runNow}
            >
              {running ? "归档中…" : `立即归档（${preview?.ready.length ?? 0}）`}
            </button>
          </div>
        </div>

        {preview && totalEvaluated === 0 && (
          <div className="archive-empty muted small">当前没有未归档的本地会话。</div>
        )}

        {preview && preview.ready.length > 0 && (
          <div className="archive-sec">
            <div className="archive-sec-h">待归档（已满 {preview.days} 天且工作区干净，{preview.ready.length} 个）</div>
            <div className="archive-list">
              {preview.ready.map((c) => (
                <div key={c.task_id} className="archive-item">
                  <div className="archive-main">
                    <div className="archive-title-row">
                      <button type="button" className="archive-link" onClick={() => openTask(c.task_id)}>{c.title}</button>
                      {badgeOf(c)}
                      {c.worktree_exists && <span className="pill">释放 worktree</span>}
                    </div>
                    <div className="archive-meta">
                      <span>{c.project_name ?? "临时/独立会话"}</span>
                      {c.branch && <code>{c.branch}</code>}
                      <span>{c.reason}</span>
                    </div>
                  </div>
                  <div className="archive-item-ops">
                    <button className="btn small" title="置顶后将永不自动归档" onClick={() => pinProtect(c)}>
                      <Icon name="pin" size={12} />置顶保护
                    </button>
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        {preview && preview.upcoming.length > 0 && (
          <div className="archive-sec">
            <div className="archive-sec-h">即将到期（工作区干净，{preview.upcoming.length} 个）</div>
            <div className="archive-list">
              {upcomingShown.map((c) => (
                <div key={c.task_id} className="archive-item">
                  <div className="archive-main">
                    <div className="archive-title-row">
                      <button type="button" className="archive-link" onClick={() => openTask(c.task_id)}>{c.title}</button>
                      {c.worktree_exists && <span className="pill">含 worktree</span>}
                    </div>
                    <div className="archive-meta">
                      <span>{c.project_name ?? "临时/独立会话"}</span>
                      {c.branch && <code>{c.branch}</code>}
                      <span>{c.reason}</span>
                    </div>
                  </div>
                  <div className="archive-item-ops">
                    <button className="btn small" title="置顶后将永不自动归档" onClick={() => pinProtect(c)}>
                      <Icon name="pin" size={12} />置顶保护
                    </button>
                  </div>
                </div>
              ))}
            </div>
            {preview.upcoming.length > 6 && (
              <button type="button" className="link archive-more" onClick={() => setShowAllUpcoming((v) => !v)}>
                {showAllUpcoming ? "收起即将到期列表" : `展开其余 ${preview.upcoming.length - 6} 个会话`}
              </button>
            )}
          </div>
        )}

        {preview && preview.protected.length > 0 && (
          <div className="archive-sec">
            <button type="button" className="archive-toggle" onClick={() => setShowProtected((v) => !v)}>
              <Icon name="chevron" size={12} className={showProtected ? "rot" : ""} />
              受保护会话（永不自动归档，{preview.protected.length} 个）
            </button>
            {showProtected && (
              <div className="archive-list">
                {preview.protected.map((c) => (
                  <div key={c.task_id} className="archive-item muted-item">
                    <div className="archive-main">
                      <div className="archive-title-row">
                        <button type="button" className="archive-link" onClick={() => openTask(c.task_id)}>{c.title}</button>
                        {badgeOf(c)}
                      </div>
                      <div className="archive-meta">
                        <span>{c.project_name ?? "临时/独立会话"}</span>
                        {c.branch && <code>{c.branch}</code>}
                        <span>{c.reason}</span>
                      </div>
                    </div>
                  </div>
                ))}
              </div>
            )}
          </div>
        )}
      </div>
    </Group>
  );
}

interface Edit { s: EngineSettings; setS: (s: EngineSettings) => void; save: (s: EngineSettings) => void }

const L0_PRESETS = [400, 800, 1800];
const L1_PRESETS = [200, 400, 1000];

function Prompt({ s, setS, save }: Edit) {
  const [text, setText] = useState("");
  const [show, setShow] = useState(false);
  const l0Cap = s.kb_l0_max_tokens || 800;
  const l1Cap = s.kb_l1_max_tokens || 400;
  const isCustomBudget = !!s.kb_budget_customized || l0Cap !== 800 || l1Cap !== 400;
  const [l0Input, setL0Input] = useState(String(l0Cap));
  const [l1Input, setL1Input] = useState(String(l1Cap));
  useEffect(() => { setL0Input(String(s.kb_l0_max_tokens || 800)); }, [s.kb_l0_max_tokens]);
  useEffect(() => { setL1Input(String(s.kb_l1_max_tokens || 400)); }, [s.kb_l1_max_tokens]);
  useEffect(() => { api.basePrompt().then(setText).catch(() => {}); }, []);

  const commitL0 = (raw?: number) => {
    const n = raw ?? Number.parseInt(l0Input.trim(), 10);
    const maxL0 = s.kb_budget_customized ? 4000 : 1800;
    if (!Number.isFinite(n) || n < 200 || n > maxL0) {
      toast("L0 上限无效", `请输入 200～${maxL0} 之间的整数`, "warn");
      setL0Input(String(l0Cap));
      return;
    }
    setL0Input(String(n));
    if (n !== s.kb_l0_max_tokens) {
      save({
        ...s,
        kb_l0_max_tokens: n,
        kb_budget_customized: n !== 800 || l1Cap !== 400,
        kb_budget_version: 2,
      });
    }
  };

  const commitL1 = (raw?: number) => {
    const n = raw ?? Number.parseInt(l1Input.trim(), 10);
    const maxL1 = s.kb_budget_customized ? 2500 : 1000;
    if (!Number.isFinite(n) || n < 100 || n > maxL1) {
      toast("L1 上限无效", `请输入 100～${maxL1} 之间的整数`, "warn");
      setL1Input(String(l1Cap));
      return;
    }
    setL1Input(String(n));
    if (n !== s.kb_l1_max_tokens) {
      save({
        ...s,
        kb_l1_max_tokens: n,
        kb_budget_customized: l0Cap !== 800 || n !== 400,
        kb_budget_version: 2,
      });
    }
  };

  const resetTierDefaults = () => {
    setL0Input("800");
    setL1Input("400");
    save({
      ...s,
      kb_l0_max_tokens: 800,
      kb_l1_max_tokens: 400,
      kb_budget_customized: false,
      kb_budget_version: 2,
    });
    toast("已恢复分级默认预算", "L0 800 / L1 400（按 Agent 分级 × 任务档位动态缩放）", "success");
  };

  return (
    <>
      <Group title="知识库（Agent 三级 × 任务五档分级注入）" note="按 Agent 探索能力与任务档位动态缩放：Tier-A 本地纯仓默认不挂 devpulse_kb MCP，只读定位 L0 归零、小改去重原生 AGENTS.md/CLAUDE.md、红黑榜纳入预算且按相关性过滤。">
        <label className="fr">
          <div className="fr-t">派活时按分级预算注入知识库<small>常规改码默认 L0 800 / L1 400（首轮总顶 1,200 tok）；只读定位与明确小改自动极简降噪，需要详情时由 Agent 按需直读本地或 L2 工具</small></div>
          <input type="checkbox" className="switch" checked={!s.knowledge_off} onChange={(e) => save({ ...s, knowledge_off: !e.target.checked })} />
        </label>
        {!s.knowledge_off && (
          <>
            <Row label="L0 必读核心上限" desc="分级默认 800 tokens（硬顶 1,800；定位 0 / 小改 250 按档缩放，超出自动降级指针）">
              <div className="archive-days">
                <div className="archive-presets">
                  {L0_PRESETS.map((v) => (
                    <button key={v} type="button" className={"btn small" + (l0Cap === v ? " primary" : "")} onClick={() => commitL0(v)}>
                      {v}
                    </button>
                  ))}
                </div>
                <div className="archive-days-input">
                  <input
                    type="number"
                    className="input"
                    aria-label="L0 必读核心 Token 上限"
                    min={200}
                    max={s.kb_budget_customized ? 4000 : 1800}
                    step={100}
                    value={l0Input}
                    onChange={(e) => setL0Input(e.target.value)}
                    onBlur={() => commitL0()}
                    onKeyDown={(e) => { if (e.key === "Enter") commitL0(); }}
                  />
                  <span className="muted small">tok</span>
                </div>
              </div>
            </Row>
            <Row label="L1 索引目录上限" desc="分级默认 400 tokens（硬顶 1,000；故障复盘与红黑榜按相关性过滤并封顶 250 tok）">
              <div className="archive-days">
                <div className="archive-presets">
                  {L1_PRESETS.map((v) => (
                    <button key={v} type="button" className={"btn small" + (l1Cap === v ? " primary" : "")} onClick={() => commitL1(v)}>
                      {v}
                    </button>
                  ))}
                </div>
                <div className="archive-days-input">
                  <input
                    type="number"
                    className="input"
                    aria-label="L1 索引目录 Token 上限"
                    min={100}
                    max={s.kb_budget_customized ? 2500 : 1000}
                    step={100}
                    value={l1Input}
                    onChange={(e) => setL1Input(e.target.value)}
                    onBlur={() => commitL1()}
                    onKeyDown={(e) => { if (e.key === "Enter") commitL1(); }}
                  />
                  <span className="muted small">tok</span>
                </div>
                {isCustomBudget && (
                  <button type="button" className="btn small ghost" onClick={resetTierDefaults}>
                    恢复分级默认
                  </button>
                )}
              </div>
            </Row>
          </>
        )}
        <label className="fr">
          <div className="fr-t">新项目或无目录时自动创建 .ai 与 docs 骨架<small>开启后，添加项目或打开缺少 .ai/、docs/ 的项目时自动补齐规范入口（AGENT_RULES.md）、操作规程模板与文档骨架</small></div>
          <input type="checkbox" className="switch" checked={!!s.auto_scaffold_kb} onChange={(e) => save({ ...s, auto_scaffold_kb: e.target.checked })} />
        </label>
      </Group>
      <CommitHooksSection />
      <Group
        title="需求偏离检测策略"
        note="提交前与合并前执行确定性检查（需求单号、改动路径越界、基线哈希变化）与 AI 只读 Diff 审计。默认偏离时提示走需求变更流程更新基线，需人工确认留痕（不静默放行也不硬阻断）；若团队管理员在团队项目设置了强制阻断，则以管理员策略为准。"
      >
        <Row label="本机默认处理策略" desc="个人空间项目与未设强制的团队项目生效">
          <Select
            label="偏离检测处理策略"
            value={s.drift_enforcement === "block" ? "block" : "warn_confirm"}
            onChange={(v) => save({ ...s, drift_enforcement: v === "block" ? "block" : "warn_confirm" })}
            options={[
              { value: "warn_confirm", label: "提示确认（推荐默认）", hint: "偏离时提示走需求变更流程，需勾选确认后才可继续，不静默放行也不硬阻断" },
              { value: "block", label: "强制阻断", hint: "存在偏离时禁止直接提交或合并，需修复实现或更新基线后复测通过" },
            ]}
          />
        </Row>
      </Group>
      <Group title="行为熔断与运行保护" note="用行为熔断替代 Token 预算闸门：Token 仅用于账单与上下文占用展示，不做限额拦截；默认策略只按阶段降低推理强度，不自动换小模型。">
        <label className="fr">
          <div className="fr-t">无进展检测（自动暂停并询问）<small>连续多轮修改同一文件仍报错、连续出现相同报错或工具调用打转时暂停并等待你确认</small></div>
          <input
            type="checkbox"
            className="switch"
            checked={s.stall_detection_enabled ?? true}
            onChange={(e) => save({ ...s, stall_detection_enabled: e.target.checked })}
          />
        </label>
        <Row label="只读分析收尾 / 停止上限" desc="默认调用 25 次要求收尾、40 次停止并保留已有分析线索（填 0 关闭）">
          <div className="archive-days-input">
            <input
              type="number"
              className="input"
              aria-label="只读分析收尾调用次数"
              min={0}
              max={200}
              value={s.readonly_wrap_up_calls ?? 25}
              onChange={(e) => setS({ ...s, readonly_wrap_up_calls: Math.max(0, Number.parseInt(e.target.value || "0", 10) || 0) })}
              onBlur={() => save(s)}
            />
            <span className="muted small">/</span>
            <input
              type="number"
              className="input"
              aria-label="只读分析停止调用次数"
              min={0}
              max={200}
              value={s.readonly_stop_calls ?? 40}
              onChange={(e) => setS({ ...s, readonly_stop_calls: Math.max(0, Number.parseInt(e.target.value || "0", 10) || 0) })}
              onBlur={() => save(s)}
            />
            <span className="muted small">次</span>
          </div>
        </Row>
        <Row label="单任务时长上限（超时提醒）" desc="任务累计运行超过设定分钟数时发出超时提醒，不强杀任务（默认 20 分钟，0 表示关闭）">
          <div className="archive-days-input">
            <input
              type="number"
              className="input"
              aria-label="单任务时长上限（分钟）"
              min={0}
              max={240}
              value={s.task_timeout_mins ?? 20}
              onChange={(e) => setS({ ...s, task_timeout_mins: Math.max(0, Number.parseInt(e.target.value || "0", 10) || 0) })}
              onBlur={() => save(s)}
            />
            <span className="muted small">分钟</span>
          </div>
        </Row>
      </Group>
      <Group title="规范" note="项目自己的 AGENTS.md 由 codex 自动读取，优先于这里的内容。">
        <Row label="内置规范" desc="Git、文档与工作方式，每次派活自动带上"><button className="btn small" aria-expanded={show} onClick={() => setShow(!show)}>{show ? "收起" : "查看"}</button></Row>
        {show && <pre className="out fr-pre">{text}</pre>}
        <Row stack label="补充规范" desc="接在内置规范之后">
          <textarea className="input" aria-label="补充规范" rows={5} value={s.extra_instructions ?? ""} onChange={(e) => setS({ ...s, extra_instructions: e.target.value || null })} onBlur={() => save(s)} placeholder="例如：接口变更要同步 docs/contracts；测试用 pnpm test" />
        </Row>
      </Group>
    </>
  );
}

export function CommitHooksSection() {
  const projects = useStore((st) => st.projects);
  const [items, setItems] = useState<ProjectHookStatus[]>([]);
  const [loading, setLoading] = useState(true);
  const [busyId, setBusyId] = useState<string | null>(null);
  const rows = useMemo(() => groupProjectHooks(items, projects), [items, projects]);

  const load = async () => {
    setLoading(true);
    try {
      setItems(await api.gitHookListAll());
    } catch (e) {
      toastError(e, "读取 Git 钩子状态失败");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    load();
  }, []);

  const toggle = async (item: ProjectHookStatus, nextEnabled: boolean) => {
    if (busyId) return;
    if (!nextEnabled && item.status.enforced_by_team) {
      toast("不可关闭", "团队管理员已强制开启提交记录钩子，成员不可关闭", "warn");
      return;
    }
    setBusyId(item.project_id);
    try {
      const next = await api.gitHookSet(item.project_id, nextEnabled);
      const memberSet = new Set(item.member_project_ids?.length ? item.member_project_ids : [item.project_id]);
      const norm = normLocalPath(item.local_path);
      setItems((prev) =>
        prev.map((x) =>
          memberSet.has(x.project_id) || (norm && normLocalPath(x.local_path) === norm)
            ? { ...x, status: next }
            : x,
        ),
      );
      toast(
        nextEnabled ? "已安装 pre-commit 钩子" : "已关闭并还原原钩子",
        `${item.project_name}：${next.message}`,
        "success",
      );
    } catch (e) {
      toastError(e, nextEnabled ? "安装钩子失败" : "关闭钩子失败");
    } finally {
      setBusyId(null);
    }
  };

  return (
    <Group
      title="双轨 Git 提交钩子（pre-commit 自动变更记录）"
      note="一键安装 .githooks/pre-commit 并设置 core.hooksPath，兼容 macOS / Linux / Windows Git Bash；绝不覆盖用户已有钩子（自动链式调用）；生成失败只报警不阻断提交；纯格式/合并/仅记录文件自动跳过；与一键提交共用逻辑防重复。"
    >
      <Row
        label="本地已绑定 Git 仓库"
        desc="个人项目可自由开关；若团队管理员开启强制策略，成员侧不可关闭"
      >
        <button className="btn small" disabled={loading} onClick={load}>
          <Icon name="refresh" size={13} />刷新状态
        </button>
      </Row>
      {loading && rows.length === 0 ? (
        <div className="muted small pad">正在检查各项目钩子状态…</div>
      ) : rows.length === 0 ? (
        <div className="muted small pad">暂无已绑定本地 Git 仓库的项目</div>
      ) : (
        rows.map((item) => {
          const st = item.status;
          const busy = busyId === item.project_id;
          const badges = item.badges?.length ? item.badges : item.is_team ? ["本地", "团队"] : ["本地"];
          return (
            <div key={item.project_id} className="fr hook-row">
              <div className="fr-t">
                <div className="hook-title-row">
                  <span>{item.project_name}</span>
                  {badges.map((b) => (
                    <span key={b} className="opt-badge">{b}</span>
                  ))}
                  {st.enforced_by_team && (
                    <span className="kb-badge guard">团队强制</span>
                  )}
                  {st.installed && st.enabled ? (
                    <span className="kb-badge manual">已启用</span>
                  ) : st.enforced_by_team ? (
                    <span className="kb-badge warn">待安装</span>
                  ) : (
                    <span className="kb-badge l1">未安装</span>
                  )}
                </div>
                <small title={item.local_path}>
                  {item.local_path} · {st.message}
                  {st.hooks_path ? ` · core.hooksPath=${st.hooks_path}` : ""}
                </small>
              </div>
              <div className="hook-ctrl">
                {!st.enabled && st.enforced_by_team ? (
                  <button
                    className="btn small primary"
                    disabled={busy}
                    onClick={() => toggle(item, true)}
                  >
                    {busy ? "安装中…" : "一键安装"}
                  </button>
                ) : (
                  <input
                    type="checkbox"
                    className="switch"
                    aria-label={`${item.project_name} pre-commit 钩子`}
                    checked={st.enabled}
                    disabled={busy || (st.enabled && !st.can_disable)}
                    title={
                      st.enabled && !st.can_disable
                        ? "团队管理员已强制开启，成员不可关闭"
                        : st.enabled
                          ? "点击关闭并无损还原原有钩子"
                          : "点击一键安装 .githooks/pre-commit"
                    }
                    onChange={(e) => toggle(item, e.target.checked)}
                  />
                )}
              </div>
            </div>
          );
        })
      )}
    </Group>
  );
}

function Projects() {
  const projects = useStore((s) => s.projects);
  const spaces = useStore((s) => s.spaces);
  const spaceName = (sid: string) => spaces.find((x) => x.id === sid)?.name;
  const teamProjects = projects.filter((p) => !!p.hub_project_id);
  const localProjects = projects.filter((p) => !p.hub_project_id);

  const bindCheckout = async (id: string, name: string) => {
    const dir = await open({ directory: true, multiple: false, title: `为「${name}」绑定本地代码目录（开发可选）` });
    if (!dir || Array.isArray(dir)) return;
    try {
      await api.bindProjectPath(id, dir);
      await actions.refreshProjects();
      toast("已绑定本地代码目录", `${name} → ${dir}`, "success");
    } catch (e) {
      toastError(e, "绑定目录失败");
    }
  };

  const unbindCheckout = async (id: string, name: string) => {
    const ok = await confirmDialog(
      `解绑「${name}」的本地代码目录`,
      <p>仅解除本机目录映射，不会删除本地文件、中心团队项目或历史任务；解绑后恢复免仓库模式。</p>,
      { okText: "解绑本地目录" },
    );
    if (!ok) return;
    try {
      await api.unbindProjectPath(id);
      await actions.refreshProjects();
      toast("已切回免仓库模式", name, "info");
    } catch (e) {
      toastError(e, "解绑目录失败");
    }
  };

  return (
    <>
      {teamProjects.length > 0 && (
        <Group
          title="团队项目（来自团队中心 · 免仓库可用）"
          note="非开发成员无需绑定本地 Git 仓库，直接选项目即可提单、看认领池与查共享知识库；开发人员可按需绑定本地代码目录。"
        >
          {teamProjects.map((p) => (
            <Row
              key={p.id}
              label={`${p.name}${spaceName(p.space_id) ? ` · ${spaceName(p.space_id)}` : ""}`}
              desc={
                <span className="clip" title={p.local_path ?? p.remote_url ?? undefined}>
                  {p.local_path ? `已绑本地代码（开发模式）：${p.local_path}` : "免仓库模式（未绑定本地代码目录）"}
                </span>
              }
            >
              <button className="btn small" onClick={() => bindCheckout(p.id, p.name)}>
                {p.local_path ? "改绑本地目录…" : "绑定本地目录（开发可选）…"}
              </button>
              {p.local_path && (
                <button className="link" onClick={() => unbindCheckout(p.id, p.name)}>解绑</button>
              )}
            </Row>
          ))}
        </Group>
      )}
      <Group title={teamProjects.length ? "个人空间本地项目" : undefined} note="移除只取消登记，不会删除任何文件。">
        {localProjects.map((p) => (
          <Row key={p.id} label={p.name} desc={<span className="clip" title={p.remote_url ?? undefined}>{p.local_path ?? "本机没有检出"}</span>}>
            <button className="link danger" onClick={async () => {
              if (await confirmDialog(`移除项目 ${p.name}`, <p>只从 DevPulse 移除登记，不删除任何文件。</p>, { danger: true, okText: "移除" })) {
                try { await api.removeProject(p.id); await actions.refreshProjects(); } catch (e) { toastError(e); }
              }
            }}>移除</button>
          </Row>
        ))}
        <Row label={localProjects.length ? "添加本地仓库项目" : "还没有本地项目"} desc="选择本机的 git 仓库目录（用于个人空间）"><button className="btn small" onClick={addProjectFlow}>选择目录…</button></Row>
      </Group>
    </>
  );
}

function Storage({ onOpenAutoArchive }: { onOpenAutoArchive: () => void }) {
  const [info, setInfo] = useState<StorageInfo | null>(null);
  const [target, setTarget] = useState("");
  const [migrateExisting, setMigrateExisting] = useState(true);
  const [cleanupOld, setCleanupOld] = useState(false);
  const [busy, setBusy] = useState(false);
  const [report, setReport] = useState<MigrationReport | null>(null);

  const load = () => api.storageInfo().then(setInfo).catch(toastError);
  useEffect(() => { load(); }, []);

  const chooseDir = async () => {
    const dir = await open({ directory: true, multiple: false, title: "选择新的数据保存目录" });
    if (dir && !Array.isArray(dir)) setTarget(dir);
  };

  const apply = async () => {
    const dest = target.trim();
    if (!dest || !info || busy) return;
    const ok = await confirmDialog(
      migrateExisting ? "确认迁移数据目录？" : "确认切换数据目录？",
      <div>
        <p>目标位置：<code>{dest}</code></p>
        <p className="muted small">
          {migrateExisting
            ? `将安全备份本地 SQLite 数据库、隔离工作区、附件与加密凭据库到新目录并校验完整性${cleanupOld ? "；校验通过后清理原目录中的 DevPulse 数据" : "；原目录文件将保留作为备份"}。`
            : "不搬移现有数据，直接切换到目标目录的本地库（如不存在将初始化新库）。"}
        </p>
      </div>,
      { okText: migrateExisting ? "开始迁移" : "切换目录" },
    );
    if (!ok) return;
    setBusy(true);
    try {
      const r = await api.storageMigrate(dest, migrateExisting, migrateExisting && cleanupOld);
      setReport(r);
      setTarget("");
      await load();
      await actions.refresh();
      window.dispatchEvent(new CustomEvent("dp-storage-changed"));
      toast(
        r.migrated ? "数据目录已迁移并生效" : "已切换数据目录",
        r.migrated ? `共迁移 ${r.copied_files} 个文件（${formatBytes(r.copied_bytes)}）` : r.new_dir,
        "success",
      );
    } catch (e) {
      toastError(e, "数据目录操作失败");
    } finally {
      setBusy(false);
    }
  };

  const sourceLabel = !info ? "—" : info.from_env ? "环境变量（DEVPULSE_DATA_DIR）" : info.configured_dir ? "自定义目录" : "默认目录";

  return (
    <>
      {info?.on_c_drive && (
        <div className="banner warn set-banner">
          <Icon name="alert" />
          <span className="banner-t">
            <b>当前数据目录位于 Windows C 盘</b>：隔离工作区（worktrees）、附件与本地数据库会持续占用系统盘空间，建议迁移到其他磁盘
            {info.suggested_dir ? <>（推荐 <code>{info.suggested_dir}</code>）</> : ""}。
          </span>
          {info.suggested_dir && !info.from_env && (
            <button className="btn small primary" onClick={() => setTarget(info.suggested_dir!)}>填入推荐目录</button>
          )}
        </div>
      )}
      {info?.from_env && (
        <div className="banner set-banner">
          <Icon name="alert" />
          <span className="banner-t">当前由环境变量 <code>DEVPULSE_DATA_DIR</code> 指定保存位置，如需在设置页切换，请先移除该环境变量并重启应用。</span>
        </div>
      )}
      <Group title="当前保存位置" note="本地数据库、隔离工作区、任务附件与加密凭据保险箱均存放在数据目录内；代码仓库主检出不受影响。">
        <Row label="生效目录"><code className="clip" title={info?.data_dir}>{info?.data_dir ?? "—"}</code></Row>
        <Row label="配置来源"><span className="pill">{sourceLabel}</span></Row>
        {info && (
          <Row label="空间占用" desc={`数据库 ${formatBytes(info.usage.db_bytes)} · 工作区 ${formatBytes(info.usage.worktrees_bytes)} · 附件 ${formatBytes(info.usage.attachments_bytes)} · 其余 ${formatBytes(info.usage.other_bytes)}`}>
            <b>{formatBytes(info.usage.total_bytes)}</b>
            <span className="muted small">（{info.usage.total_files} 个文件）</span>
            <button className="btn small" onClick={onOpenAutoArchive}>自动归档释放…</button>
          </Row>
        )}
      </Group>

      <Group title="修改与迁移" note="迁移前会校验无正在运行的任务，使用 SQLite VACUUM INTO 一致备份并自动修正库内路径与 git worktree 关联。">
        <Row stack label="新数据目录" desc={info?.on_c_drive ? "建议选择 D 盘等非系统盘路径" : "可选择空目录（迁移现有数据）或已有的 DevPulse 数据目录（仅切换）"}>
          <div className="row gap">
            <input
              className="input"
              style={{ flex: 1 }}
              disabled={busy || !!info?.from_env}
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              placeholder={info?.suggested_dir ?? "输入或选择绝对路径"}
            />
            <button className="btn" disabled={busy || !!info?.from_env} onClick={chooseDir}>选择目录…</button>
          </div>
        </Row>
        <label className="fr">
          <div className="fr-t">迁移现有数据到新目录<small>拷贝数据库、工作区、附件与飞书加密凭据并自动修正路径；取消勾选则仅切换目录</small></div>
          <input type="checkbox" className="switch" disabled={busy || !!info?.from_env} checked={migrateExisting} onChange={(e) => setMigrateExisting(e.target.checked)} />
        </label>
        {migrateExisting && (
          <label className="fr">
            <div className="fr-t">迁移校验通过后清理原目录<small>仅删除原目录中 DevPulse 自身的库与缓存，绝不删除目录内其他无关文件</small></div>
            <input type="checkbox" className="switch" disabled={busy || !!info?.from_env} checked={cleanupOld} onChange={(e) => setCleanupOld(e.target.checked)} />
          </label>
        )}
        <Row label="执行" desc={info?.configured_dir && info.default_dir !== info.data_dir ? `默认目录：${info.default_dir}` : undefined}>
          {info?.configured_dir && !info.from_env && (
            <button className="btn small" disabled={busy} onClick={() => setTarget(info.default_dir)}>填入默认目录</button>
          )}
          <button className="btn primary" disabled={busy || !!info?.from_env || !target.trim()} onClick={apply}>
            {busy ? "正在处理…" : migrateExisting ? "迁移并切换" : "切换目录"}
          </button>
        </Row>
      </Group>

      {report && (
        <Group title="最近一次迁移结果">
          <Row label="新目录"><code className="clip" title={report.new_dir}>{report.new_dir}</code></Row>
          <Row label="迁移明细">
            {report.migrated
              ? `复制 ${report.copied_files} 个文件（${formatBytes(report.copied_bytes)}），修正 ${report.rewritten_sessions} 个会话路径${report.repaired_worktrees ? `，修复 ${report.repaired_worktrees} 个 worktree` : ""}${report.cleaned_old ? "，已清理原目录" : "，原目录已保留备份"}`
              : "已直接切换到目标目录"}
          </Row>
          {report.warnings.length > 0 && (
            <Row stack label="提示">
              <pre className="out fr-pre">{report.warnings.join("\n")}</pre>
            </Row>
          )}
        </Group>
      )}
    </>
  );
}

function About({ onOpenStorage }: { onOpenStorage: () => void }) {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [cfg, setCfg] = useState<UpdateConfig | null>(null);
  const [repoInput, setRepoInput] = useState("");
  const [savingRepo, setSavingRepo] = useState(false);
  const [showNotes, setShowNotes] = useState(false);

  const check = useStore((s) => s.updateCheck);
  const checking = useStore((s) => s.updateChecking);
  const checkErr = useStore((s) => s.updateError);
  const installing = useStore((s) => s.updateInstalling);
  const installErr = useStore((s) => s.updateInstallError);
  const manualUrlState = useStore((s) => s.updateManualUrl);
  const progress = useStore((s) => s.updateProgress);

  useEffect(() => {
    api.appInfo().then(setInfo).catch(toastError);
    api.updateConfig().then((c) => {
      setCfg(c);
      setRepoInput(c.repo);
    }).catch(toastError);
  }, []);

  const saveConfig = async (nextRepo: string, nextPre?: boolean) => {
    setSavingRepo(true);
    try {
      const updated = await api.updateSaveConfig({
        repo: nextRepo,
        include_prerelease: nextPre ?? cfg?.include_prerelease,
      });
      setCfg(updated);
      setRepoInput(updated.repo);
      toast("更新源已保存", updated.repo, "success");
      await actions.checkUpdate(false);
    } catch (e) {
      toastError(e, "保存更新源失败");
    } finally {
      setSavingRepo(false);
    }
  };

  const latest = check?.latest ?? null;
  const pct = progress?.percent != null ? Math.round(progress.percent) : null;
  const manualUrl =
    latest?.html_url ??
    check?.manual_download_url ??
    manualUrlState ??
    cfg?.manual_download_url ??
    "https://github.com/Timonx-xx/devpulse/releases";
  const versionLabel = info
    ? `DevPulse ${info.build_tag ?? info.version}${!info.build_tag && info.build_commit ? ` (${info.build_commit})` : ""}`
    : "—";

  const statusText = checking
    ? "正在检查 GitHub Release（latest.json）…"
    : checkErr
      ? (
        <span className="update-line">
          <span className="bad">{checkErr}</span>
          <button className="btn small" onClick={() => openUrl(manualUrl).catch(toastError)}>
            <Icon name="external" size={14} />手动下载
          </button>
        </span>
      )
      : !check
        ? "尚未检查"
        : check.has_update && latest
          ? <><span className="dot dot-w" />发现新版本 {latest.tag_name}</>
          : <><span className="dot dot-ok" />已是最新版本</>;

  const statusDesc = check
    ? `上次检查：${timeAgo(check.checked_at)} · 仓库 ${check.repo}`
    : cfg
      ? `将从 GitHub Release（${cfg.repo}）的 latest.json 检查签名更新`
      : undefined;

  const repoDirty = cfg != null && repoInput.trim() !== cfg.repo;
  const isCustomRepo = cfg != null && cfg.repo !== cfg.default_repo;

  return (
    <>
      <Group title="版本与更新" note="应用内更新通过 Tauri Updater 校验 Ed25519 数字签名，静默替换程序并自动重启；本地数据目录与配置保持不变。">
        <Row label="当前版本" desc={statusDesc}>
          <span>{versionLabel}</span>
          <button className="btn small" disabled={checking || installing} onClick={() => actions.checkUpdate(false)}>
            {checking ? <><span className="spin" />检查中…</> : "检查更新"}
          </button>
        </Row>
        <Row label="更新状态">
          {statusText}
        </Row>
        {check?.has_update && latest && (
          <div className="fr stack update-card">
            <div className="update-card-h">
              <div className="update-line">
                <strong>{latest.name || latest.tag_name}</strong>
                <span className="pill">{latest.tag_name}</span>
                {latest.prerelease && <span className="pill s-attention">预发布</span>}
                {latest.asset?.signed && <span className="pill">Ed25519 签名校验</span>}
              </div>
              <div className="update-actions">
                {latest.asset ? (
                  <button
                    className="btn small primary"
                    disabled={installing}
                    onClick={() => actions.installUpdate()}
                  >
                    {installing ? "更新中…" : "一键更新并重启"}
                  </button>
                ) : (
                  <button className="btn small primary" onClick={() => openUrl(manualUrl).catch(toastError)}>
                    <Icon name="external" size={14} />手动下载安装包
                  </button>
                )}
                <button className="btn small" onClick={() => setShowNotes((v) => !v)}>
                  {showNotes ? "收起说明" : "更新说明"}
                </button>
                <button className="link" onClick={() => openUrl(manualUrl).catch(toastError)}>
                  手动下载 / Release
                </button>
              </div>
            </div>
            <small className="muted">
              {latest.asset
                ? `更新包：${latest.asset.name}${latest.asset.size ? `（${formatBytes(latest.asset.size)}）` : ""} · 校验签名后静默安装并自动重启（数据目录不动）`
                : "该版本暂未附带当前系统架构的应用内签名更新包，请点击「手动下载安装包」。"}
            </small>
            {installErr && (
              <div className="banner warn small">
                <span className="banner-t">{installErr}</span>
                <button className="btn small primary" onClick={() => openUrl(manualUrl).catch(toastError)}>
                  <Icon name="external" size={14} />前往手动下载
                </button>
              </div>
            )}
            {installing && progress && (
              <div className="update-prog-wrap">
                <div className="update-prog">
                  <i style={{ width: `${pct ?? 18}%` }} />
                </div>
                <small className="muted">
                  {progress.message}
                  {pct != null ? ` ${pct}%` : ""}
                  {progress.total ? `（${formatBytes(progress.downloaded)} / ${formatBytes(progress.total)}）` : ""}
                </small>
              </div>
            )}
            {showNotes && (
              <div className="update-notes compact">
                <Markdown text={latest.body?.trim() || "该版本未提供文字更新说明。"} />
              </div>
            )}
          </div>
        )}
      </Group>

      <Group title="更新源" note={`默认仓库为 ${cfg?.default_repo ?? "Timonx-xx/devpulse"}，支持填写 owner/repo 或 GitHub 仓库链接。`}>
        <Row stack label="GitHub Release 仓库">
          <div className="update-repo-row">
            <input
              className="input"
              aria-label="GitHub Release 仓库"
              value={repoInput}
              placeholder={cfg?.default_repo ?? "Timonx-xx/devpulse"}
              onChange={(e) => setRepoInput(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !savingRepo && repoDirty) saveConfig(repoInput);
              }}
            />
            <button className="btn small primary" disabled={savingRepo || !repoDirty} onClick={() => saveConfig(repoInput)}>
              {savingRepo ? "保存中…" : "保存"}
            </button>
            {isCustomRepo && (
              <button className="btn small" disabled={savingRepo} onClick={() => saveConfig(cfg.default_repo)}>
                恢复默认
              </button>
            )}
          </div>
        </Row>
        <label className="fr">
          <div className="fr-t">
            接收预发布版本（Pre-release）
            <small>当前 v2-rust 测试包以预发布形式发布，关闭后仅检查正式版</small>
          </div>
          <input
            type="checkbox"
            className="switch"
            disabled={savingRepo || !cfg}
            checked={cfg?.include_prerelease ?? true}
            onChange={(e) => cfg && saveConfig(cfg.repo, e.target.checked)}
          />
        </label>
      </Group>

      <Group title="本机信息" note="数据保存在本机。连接团队中心后只同步任务状态摘要，代码与会话内容留在执行设备上。">
        <Row label="数据目录">
          <code className="clip" title={info?.data_dir}>{info?.data_dir ?? "—"}</code>
          <button className="btn small" onClick={onOpenStorage}>更改/迁移…</button>
        </Row>
        <Row label="设备 ID"><code className="clip" title={info?.device_id}>{info?.device_id ?? "—"}</code></Row>
      </Group>
    </>
  );
}
