import { reopenOnboardingWizard } from "../onboarding";
import {
  countExpertOn,
  EXPERT_FLAG_META,
  isAllExpertOn,
  isAnyExpertOn,
  setAllExpertFlags,
  setExpertFlag,
  useExpertFlags,
} from "../expertMode";
import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { listen } from "@tauri-apps/api/event";
import { open } from "@tauri-apps/plugin-dialog";
import { isMacUi, trayName } from "../macos";
import { openUrl } from "@tauri-apps/plugin-opener";

export const BEGINNER_MANUAL_URL = "https://timonx-xx.github.io/miaomo/";
import { api, errText, formatBytes, timeAgo, type AppInfo, type AutoArchiveCandidate, type AutoArchivePreview, type AutostartState, type CloseBehavior, type DesktopCapabilities, type EngineSettings, type MigrationReport, type ProjectHookStatus, type StorageInfo, type TelemetryConfig, type UpdateConfig, type WorktreeQuotaStatus } from "../api";
import type { WidgetConfig, WidgetConfigPatch, WidgetPopoverStyle, WidgetSize, WidgetStatePayload } from "../widget/widgetModel";
import { displayVersion } from "../version";
import { actions, toast, toastError, useStore } from "../store";
import { groupProjectHooks, normLocalPath } from "../projects";
import { setTheme, useTheme, type ThemePref } from "../theme";
import { Group, Row } from "../components/Form";
import { Icon, type IconName } from "../components/Icon";
import { Markdown } from "../components/Markdown";
import { confirmDialog } from "../components/Modals";
import { openFeedbackDialog } from "../components/FeedbackDialog";
import { buildFullDiagnosticReport, copyTextToClipboard, sanitizeDiagnosticText } from "../diagnostics";
import { buildGitHubIssueUrl, DEFAULT_FEEDBACK_REPO } from "../pilot";
import { Select } from "../components/Select";
import { paneVar, Splitter, usePaneWidth } from "../components/Splitter";
import { NavLight } from "../components/Status";
import { useSideSlot } from "../sideSlot";
import { Toolbar } from "../components/Toolbar";
import { AgentsSection } from "./AgentsSection";
import { BotsSection } from "./BotsSection";
import { ConnectorsSection } from "./ConnectorsSection";
import { PluginsSection } from "./PluginsSection";
import { EnvCheckPage } from "./EnvCheckPage";
import { scanReposFlow } from "../components/RepoScanDialog";
import { addProjectFlow } from "./NewTaskPage";
import { notifyProjectBindResult } from "../workspaceMode";
import { FeishuSection } from "./FeishuSection";
import { HubSection } from "./HubSection";
import { SyncSection } from "./SyncSection";
import { MULTI_DEVICE_SYNC_ENABLED } from "../multiDeviceSync";

type Pane = "general" | "env_check" | "engine" | "bot" | "prompt" | "projects" | "storage" | "feishu" | "connectors" | "plugins" | "hub" | "sync" | "about";
const PANES: [Pane, string, IconName][] = [
  ["general", "外观与常规", "sliders"],
  ["env_check", "环境自检", "shield"],
  ["engine", "Agent", "spark"],
  ["bot", "Bot", "bot"],
  ["prompt", "规范与知识库", "book"],
  ["projects", "项目", "folder"],
  ["storage", "数据目录", "archive"],
  ["feishu", "飞书", "link"],
  ["connectors", "连接器", "tool"],
  ["plugins", "插件", "cpu"],
  ["hub", "Hub", "cloud"],
  ...(MULTI_DEVICE_SYNC_ENABLED ? ([["sync", "多设备同步", "device"]] as [Pane, string, IconName][]) : []),
  ["about", "关于", "info"],
];
/** 导航分组：这些项前留出间隔。 */
const GAP_BEFORE = new Set<Pane>(["prompt", "feishu", "hub", "about"]);
const DEFAULT_PANE: Pane = PANES[0][0];
/** 旧版独立的「飞书文档」已并入「飞书」；兼容 bots / private_bots / hubs 跳转别名。 */
const resolvePane = (initial?: string): Pane =>
  initial === "feishu_docs"
    ? "feishu"
    : initial === "bots" || initial === "private_bots"
      ? "bot"
      : initial === "hubs"
        ? "hub"
        : (PANES.some((p) => p[0] === initial) ? (initial as Pane) : DEFAULT_PANE);

const NAV = { min: 170, max: 360, def: 210 };
/** 与 styles.css 中 --set-nav 的百分比上限一致。 */
const navLimit = (el: HTMLElement) => el.clientWidth * 0.4;

export function SettingsPage({
  initial,
  agentId,
  projectId,
  spaceId,
  agentTab,
  focusAt,
}: {
  initial?: string;
  agentId?: string;
  projectId?: string;
  spaceId?: string;
  agentTab?: "rules" | "skills" | "mcp" | "conflicts";
  focusAt?: number;
}) {
  const [pane, setPane] = useState<Pane>(() => resolvePane(initial));
  const [s, setS] = useState<EngineSettings | null>(null);
  const [syncConflicts, setSyncConflicts] = useState(0);
  const [navW, setNavW] = usePaneWidth("dp.setNavWidth", NAV);
  const saved = useRef("");
  useEffect(() => {
    setPane(resolvePane(initial));
  }, [initial]);
  useEffect(() => {
    api.getSettings().then((v) => { saved.current = JSON.stringify(v); setS(v); }).catch(toastError);
    if (!MULTI_DEVICE_SYNC_ENABLED) return;
    const checkSync = () => api.syncStatus().then((st) => setSyncConflicts(st.conflicts?.length ?? 0)).catch(() => {});
    checkSync();
    const un = listen("dp-sync", checkSync);
    return () => { un.then((f) => f()); };
  }, []);
  /** 只在内容真的变化时写入。 */
  const save = async (next: EngineSettings) => {
    setS(next);
    const key = JSON.stringify(next);
    if (key === saved.current) return;
    try { await actions.saveSettings(next); saved.current = key; toast("设置已保存", undefined, "success"); } catch (e) { toastError(e); }
  };
  const view: Record<Pane, ReactNode> = {
    general: <Look s={s} save={save} onOpenEnvCheck={() => setPane("env_check")} />,
    env_check: <EnvCheckPage onNavigatePane={(next) => setPane(resolvePane(next))} />,
    engine: s && (
      <AgentsSection
        s={s}
        save={save}
        initialAgentId={agentId}
        initialProjectId={projectId}
        initialTab={agentTab}
        focusAt={focusAt}
      />
    ),
    bot: <BotsSection />,
    prompt: s && <Prompt s={s} setS={setS} save={save} />,
    projects: <Projects />,
    storage: <Storage s={s} save={save} onOpenAutoArchive={() => setPane("general")} />,
    feishu: <FeishuSection initialSpaceId={spaceId} />,
    connectors: <ConnectorsSection />,
    plugins: <PluginsSection />,
    hub: <HubSection />,
    sync: <SyncSection onOpenHub={() => setPane("hub")} />,
    about: <About onOpenStorage={() => setPane("storage")} />,
  };
  const slot = useSideSlot();
  const nav = (
        <nav className="set-nav" aria-label="设置分类">
          {PANES.map(([k, label, icon]) => (
            <button key={k} className={"nav" + (pane === k ? " sel" : "") + (GAP_BEFORE.has(k) ? " gap" : "")} aria-current={pane === k ? "page" : undefined} onClick={() => setPane(k)}><Icon name={icon} /><span className="nav-l">{label}</span>{k === "sync" && syncConflicts > 0 && <NavLight tone="attention" label={`${syncConflicts} 项同步冲突需要你选择保留哪一份`} />}</button>
          ))}
        </nav>
  );
  return (
    <div className="page">
      <Toolbar title="设置" />
      <div className={"set" + (slot ? " nav-in-side" : "")} style={paneVar("--set-nav-w", navW, NAV)}>
        {slot ? createPortal(nav, slot) : <>
          <Splitter className="set-split" label="调整设置分类宽度" cssVar="--set-nav-w" size={NAV} width={navW} onCommit={setNavW} limit={navLimit} />
          {nav}
        </>}
        <div className="set-body" key={pane}><div className="set-form"><h2>{PANES.find((p) => p[0] === pane)![1]}</h2>{view[pane]}</div></div>
      </div>
    </div>
  );
}

const closeBehaviorOptions = (): { value: CloseBehavior; label: string; hint: string }[] => [
  { value: "ask", label: "每次询问", hint: isMacUi() ? "关闭时选择退出或保留在菜单栏" : "关闭时选择退出或最小化" },
  { value: "minimize", label: isMacUi() ? "保留在菜单栏" : "最小化到系统托盘", hint: "隐藏窗口，任务和通知继续运行" },
  { value: "quit", label: "直接退出程序", hint: "退出并停止后台服务" },
];

const ARCHIVE_DAY_PRESETS = [3, 7, 14, 30];
const MS_PER_HOUR = 3_600_000;
const MS_PER_DAY = 86_400_000;

/** 将归档倒计时格式化为无术语的大白话。 */
export function formatArchiveWhen(c: Pick<AutoArchiveCandidate, "status" | "remaining_ms">): string {
  if (c.status === "ready" || c.remaining_ms <= 0) return "即将归档";
  if (c.remaining_ms < MS_PER_HOUR) return "1 小时内归档";
  const hours = Math.max(1, Math.round(c.remaining_ms / MS_PER_HOUR));
  if (hours < 24) return `${hours} 小时后归档`;
  const days = Math.max(1, Math.round(c.remaining_ms / MS_PER_DAY));
  return `${days} 天后归档`;
}

function Look({
  s,
  save,
  onOpenEnvCheck,
}: {
  s: EngineSettings | null;
  save: (next: EngineSettings) => Promise<void>;
  onOpenEnvCheck?: () => void;
}) {
  const theme = useTheme();
  const expertFlags = useExpertFlags();
  const allExpertOn = isAllExpertOn(expertFlags);
  const anyExpertOn = isAnyExpertOn(expertFlags);
  const expertOnCount = countExpertOn(expertFlags);
  // 全部关闭时先收起子项，需要时再展开
  const [showExpert, setShowExpert] = useState(anyExpertOn);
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
      <Group title="主题">
        <div className="looks" role="radiogroup" aria-label="主题">
          {([["system", "跟随系统"], ["light", "浅色"], ["dark", "深色"]] as [ThemePref, string][]).map(([v, label]) => (
            <button key={v} role="radio" aria-checked={theme === v} className={"look" + (theme === v ? " on" : "")} onClick={() => setTheme(v)}>
              <span className={"look-s " + v} aria-hidden="true">{(v === "system" ? ["light", "dark"] : [v]).map((t) => <span key={t} className={"look-w " + t}><i /><u /><u /><b /></span>)}</span>
              {label}
            </button>
          ))}
        </div>
      </Group>
      <DesktopExperienceSection>
        <Row label="关闭主窗口时" desc={savingClose ? "正在保存…" : isMacUi() ? "窗口关闭后，点按菜单栏或程序坞的 Miaomo 图标可重新打开" : "最小化后，点击托盘图标可重新打开窗口"}>
          <Select
            label="关闭主窗口行为"
            value={closeBehavior}
            onChange={updateCloseBehavior}
            options={closeBehaviorOptions()}
          />
        </Row>
      </DesktopExperienceSection>
      {s && <AutoArchiveSection s={s} save={save} />}
      <Group
        title="界面显示与专家模式"
      >
        <div className="fr expert-master-row">
          <div className="fr-t">
            专家模式（总开关）
            <small>
              {allExpertOn
                ? `已全部开启（${expertOnCount}/${EXPERT_FLAG_META.length} 项）`
                : anyExpertOn
                  ? `已开启 ${expertOnCount}/${EXPERT_FLAG_META.length} 项（下方可单独微调）`
                  : "默认全关，仅展示简洁界面；可展开单独启用某项"}
            </small>
          </div>
          <div className="expert-master-acts">
            <button type="button" className="btn small ghost" aria-expanded={showExpert} onClick={() => setShowExpert(!showExpert)}>
              {showExpert ? "收起" : `查看 ${EXPERT_FLAG_META.length} 项（${expertOnCount}/${EXPERT_FLAG_META.length}）`}
            </button>
            {anyExpertOn && !allExpertOn && (
              <button
                type="button"
                className="btn small"
                onClick={() => {
                  setAllExpertFlags(false);
                  toast("已全部关闭专家选项", "已切回简洁人话模式", "info");
                }}
              >
                全部关闭
              </button>
            )}
            <input
              type="checkbox"
              className="switch"
              aria-label="专家模式总开关"
              checked={allExpertOn}
              onChange={(e) => {
                const next = e.target.checked;
                setAllExpertFlags(next);
                toast(
                  next ? "已一键开启全部专家选项" : "已一键关闭全部专家选项",
                  next ? "token 账单、注入细目、规则冲突明细与 ACP 超时均已展示" : "已切回简洁人话模式",
                  "info",
                );
              }}
            />
          </div>
        </div>
        {showExpert && <div className="expert-sub-list" data-testid="expert-sub-toggles">
          {EXPERT_FLAG_META.map((item) => (
            <label key={item.key} className="fr expert-sub-row">
              <div className="fr-t">
                {item.label}
                <small>{item.desc}</small>
              </div>
              <input
                type="checkbox"
                className="switch"
                aria-label={item.label}
                checked={expertFlags[item.key]}
                onChange={(e) => setExpertFlag(item.key, e.target.checked)}
              />
            </label>
          ))}
        </div>}
        <Row label="首次使用向导与环境自检" desc="重新走一遍 3 步上手向导（选 Agent → 选项目 → 只读示例），或核对本机环境">
          <button
            type="button"
            className="btn small"
            onClick={reopenOnboardingWizard}
          >
            重新打开首次向导
          </button>
          {onOpenEnvCheck && (
            <button type="button" className="btn small" onClick={onOpenEnvCheck}>
              打开环境自检
            </button>
          )}
        </Row>
      </Group>
    </>
  );
}

function DesktopExperienceSection({ children }: { children: ReactNode }) {
  const [caps, setCaps] = useState<DesktopCapabilities | null>(null);
  const [autostart, setAutostart] = useState<AutostartState | null>(null);
  const [notifyEnabled, setNotifyEnabled] = useState<boolean>(true);
  const [away, setAway] = useState<{ enabled: boolean; ready: boolean } | null>(null);
  const [savingAuto, setSavingAuto] = useState(false);
  const [savingNotify, setSavingNotify] = useState(false);
  const [testingNotify, setTestingNotify] = useState(false);
  const [widgetCfg, setWidgetCfg] = useState<WidgetConfig | null>(null);
  const [savingWidget, setSavingWidget] = useState(false);

  useEffect(() => {
    api.desktopCapabilities?.().then((c) => {
      setCaps(c);
      setAutostart(c.autostart);
      setNotifyEnabled(c.notifications_enabled);
    }).catch(() => {});
    api.getAutostart?.().then((a) => setAutostart((prev) => prev ?? a)).catch(() => {});
    api.getNotificationsEnabled?.().then(setNotifyEnabled).catch(() => {});
    api.getAwayFeishu?.().then(setAway).catch(() => {});
    api.widgetGetState?.().then((st) => setWidgetCfg(st.config)).catch(() => {});
    const un = listen<AutostartState>("dp-autostart-changed", (ev) => {
      setAutostart(ev.payload);
    });
    const unWidget = listen<WidgetStatePayload>("dp-widget-config", (ev) => {
      if (ev.payload?.config) setWidgetCfg(ev.payload.config);
    });
    return () => {
      un.then((f) => f());
      unWidget.then((f) => f());
    };
  }, []);

  const updateWidget = async (patch: WidgetConfigPatch, notice?: string) => {
    if (!api.widgetSaveConfig || savingWidget) return;
    setSavingWidget(true);
    try {
      const next = await api.widgetSaveConfig(patch);
      setWidgetCfg(next.config);
      if (notice) toast(notice, undefined, "success");
    } catch (e) {
      toastError(e, "更新桌面小组件设置失败");
    } finally {
      setSavingWidget(false);
    }
  };

  const resetWidgetPosition = async () => {
    if (!api.widgetResetPosition || savingWidget) return;
    setSavingWidget(true);
    try {
      const next = await api.widgetResetPosition();
      setWidgetCfg(next.config);
      toast("已重置小组件位置", "小组件已回到屏幕右下角", "success");
    } catch (e) {
      toastError(e, "重置小组件位置失败");
    } finally {
      setSavingWidget(false);
    }
  };

  const toggleAutostart = async (nextEnabled: boolean, startMinimized = autostart?.start_minimized ?? true) => {
    if (!api.setAutostart || savingAuto) return;
    setSavingAuto(true);
    try {
      const updated = await api.setAutostart(nextEnabled, startMinimized);
      setAutostart(updated);
      toast(
        updated.enabled ? "已开启开机自启" : "已关闭开机自启",
        updated.enabled ? (updated.start_minimized ? `开机后自动驻留${trayName()}` : "开机后自动启动主窗口") : undefined,
        "success",
      );
    } catch (e) {
      toastError(e, "设置开机自启失败");
    } finally {
      setSavingAuto(false);
    }
  };

  const toggleNotify = async (nextEnabled: boolean) => {
    if (!api.setNotificationsEnabled || savingNotify) return;
    setSavingNotify(true);
    try {
      const saved = await api.setNotificationsEnabled(nextEnabled);
      setNotifyEnabled(saved);
      toast("通知设置已保存", saved ? "窗口不在前台时将弹出系统横幅通知" : "已静默系统横幅通知", "success");
    } catch (e) {
      toastError(e, "保存通知设置失败");
    } finally {
      setSavingNotify(false);
    }
  };

  const toggleAway = async (next: boolean) => {
    try {
      const enabled = await api.setAwayFeishu(next);
      setAway((prev) => (prev ? { ...prev, enabled } : prev));
    } catch (e) {
      toastError(e, "保存通知设置失败");
    }
  };

  const sendTest = async () => {
    if (!api.notifyTest || testingNotify) return;
    setTestingNotify(true);
    try {
      await api.notifyTest();
      toast("已发送测试通知", "如未看到系统横幅，请检查系统通知权限与勿扰模式", "info");
    } catch (e) {
      toastError(e, "发送测试通知失败");
    } finally {
      setTestingNotify(false);
    }
  };

  const scalePct = caps ? Math.round((caps.scale_factor || 1) * 100) : null;
  const dpiLabel = caps ? `${caps.dpi_awareness}${scalePct ? ` · ${scalePct}%` : ""}` : "自适应";
  const isWin = caps?.os === "windows";

  return (
    <Group
      title="窗口与桌面集成"
    >
      {children}
      <label className="fr">
        <div className="fr-t">
          开机自动启动
          <small>
            {autostart?.mechanism ? `${autostart.mechanism} · ` : ""}登录后自动启动 Miaomo（默认静默驻留{isMacUi() ? "菜单栏" : "托盘"}）
          </small>
        </div>
        <input
          type="checkbox"
          className="switch"
          aria-label="开机自动启动"
          disabled={savingAuto || (autostart != null && !autostart.supported)}
          checked={autostart?.enabled ?? false}
          onChange={(e) => toggleAutostart(e.target.checked, autostart?.start_minimized ?? true)}
        />
      </label>
      <label className="fr">
        <div className="fr-t">
          桌面状态小组件
          <small>空闲时小猫趴着看球，悬停抬头。运行时前爪拨动 Agent 毛线球，悬停展开浮云或吊牌</small>
        </div>
        <input
          type="checkbox"
          className="switch"
          aria-label="桌面状态小组件"
          disabled={savingWidget}
          checked={widgetCfg?.enabled ?? true}
          onChange={(e) =>
            updateWidget(
              { enabled: e.target.checked },
              e.target.checked ? "已开启桌面状态小组件" : "已隐藏桌面状态小组件",
            )
          }
        />
      </label>
      {(widgetCfg?.enabled ?? true) && (
        <>
          <Row label="悬停浮窗形态" desc="鼠标悬停毛线球时由同色毛线牵出的缩略浮窗样式，右键猫身也可随时切换">
            <Select
              label="悬停浮窗形态"
              value={widgetCfg?.popover_style ?? "cloud"}
              onChange={(v) => updateWidget({ popover_style: v as WidgetPopoverStyle }, "已切换悬停浮窗形态")}
              options={[
                { value: "cloud", label: "浮云（默认）", hint: "蓬松手绘云轮廓，云点指向毛线球" },
                { value: "hangtag", label: "吊牌", hint: "毛线从球侧垂落，穿过吊牌孔眼" },
              ]}
            />
          </Row>
          <Row label="小组件尺寸与位置" desc="三档纯等比缩放；拖拽猫身可自由摆放，靠屏幕左侧时自动向右展开浮云">
            <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
              <Select
                label="小组件尺寸"
                value={widgetCfg?.size ?? "md"}
                onChange={(v) => updateWidget({ size: v as WidgetSize }, "已调整小组件尺寸")}
                options={[
                  { value: "sm", label: "小（轻巧）" },
                  { value: "md", label: "中（默认）" },
                  { value: "lg", label: "大（醒目）" },
                ]}
              />
              <button
                type="button"
                className="btn small"
                disabled={savingWidget}
                onClick={() => updateWidget({ always_on_top: !(widgetCfg?.always_on_top ?? true) })}
              >
                {(widgetCfg?.always_on_top ?? true) ? "始终置顶：开" : "始终置顶：关"}
              </button>
              <button type="button" className="btn small" disabled={savingWidget} onClick={resetWidgetPosition}>
                重置位置
              </button>
            </div>
          </Row>
        </>
      )}
      <label className="fr">
        <div className="fr-t">
          系统横幅通知
          <small>任务完成、等待审批或收到协作事件且主窗口不在前台时提醒</small>
        </div>
        <input
          type="checkbox"
          className="switch"
          aria-label="系统横幅通知"
          disabled={savingNotify}
          checked={notifyEnabled}
          onChange={(e) => toggleNotify(e.target.checked)}
        />
      </label>
      {away && (
        <label className="fr">
          <div className="fr-t">
            离开时转发到飞书
            <small>
              {away.ready
                ? "键鼠 5 分钟没动后，把没看到的通知汇总发给你的个人飞书机器人，只含通知标题和任务名"
                : "需先绑定个人飞书机器人"}
            </small>
          </div>
          <input
            type="checkbox"
            className="switch"
            aria-label="离开时转发到飞书"
            disabled={!away.ready || !notifyEnabled}
            checked={away.enabled && away.ready}
            onChange={(e) => void toggleAway(e.target.checked)}
          />
        </label>
      )}
      <Row label="通知与高 DPI 状态" desc={isWin ? "Windows PerMonitorV2 多屏高 DPI 与 AUMID 通知已启用" : "点击可立即测试系统通知横幅"}>
        <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
          <span className="pill">{caps?.tray_ready === false ? `${isMacUi() ? "菜单栏图标" : "托盘"}未就绪` : `${isMacUi() ? "菜单栏图标" : "托盘"}已就绪`}</span>
          <span className="pill">高 DPI：{dpiLabel}</span>
          <button type="button" className="btn small" disabled={testingNotify} onClick={sendTest}>
            {testingNotify ? "发送中…" : "发送测试通知"}
          </button>
        </div>
      </Row>
      <Row label="快捷键清单" desc="支持新建任务、搜索、切页与侧栏折叠等全局快捷键">
        <button
          type="button"
          className="btn small"
          onClick={() => window.dispatchEvent(new CustomEvent("dp-open-shortcuts"))}
        >
          查看快捷键清单
        </button>
      </Row>
    </Group>
  );
}

function AutoArchiveSection({ s, save }: { s: EngineSettings; save: (next: EngineSettings) => Promise<void> }) {
  const [daysInput, setDaysInput] = useState(String(s.auto_archive_days || 7));
  const [preview, setPreview] = useState<AutoArchivePreview | null>(null);
  const [loading, setLoading] = useState(false);
  const [running, setRunning] = useState(false);
  const [expanded, setExpanded] = useState(false);

  useEffect(() => {
    setDaysInput(String(s.auto_archive_days || 7));
  }, [s.auto_archive_days]);

  const parsedDays = (() => {
    const n = Number.parseInt(daysInput.trim(), 10);
    if (!Number.isFinite(n) || n < 1 || n > 365) return null;
    return n;
  })();

  const activeDays = parsedDays ?? (s.auto_archive_days || 7);

  const loadPreview = async (daysOverride?: number | null) => {
    setLoading(true);
    try {
      const p = await api.autoArchivePreview(daysOverride ?? parsedDays ?? s.auto_archive_days);
      setPreview(p);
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

  const keepSession = async (c: AutoArchiveCandidate) => {
    try {
      await api.updateTask(c.task_id, { op: "pin", pinned: true });
      toast("已设为保留", `「${c.title}」将不会自动归档`, "success");
      await loadPreview();
    } catch (e) {
      toastError(e, "保留失败");
    }
  };

  const runNow = async () => {
    if (!preview || preview.ready.length === 0 || running) return;
    const ok = await confirmDialog(
      `归档这 ${preview.ready.length} 个会话？`,
      <div>
        <p>代码分支会保留，可从「已归档」恢复会话。</p>
        <p className="muted small">有未提交改动、进行中或已保留的会话不会受影响。</p>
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
          "代码分支均已保留，可在左侧「已归档」随时恢复",
          "success",
        );
      } else {
        toast("未执行归档", r.errors[0] ?? "暂无可归档的会话", "info");
      }
      await loadPreview();
    } catch (e) {
      toastError(e, "执行归档失败");
    } finally {
      setRunning(false);
    }
  };

  const openTask = (taskId: string) => actions.go({ kind: "task", id: taskId });
  const candidates = useMemo(
    () => (preview ? [...preview.ready, ...preview.upcoming] : []),
    [preview],
  );

  return (
    <Group title="会话自动归档">
      <label className="fr">
        <div className="fr-t">
          开启会话自动归档
          <small>
            已完成的会话闲置满 {activeDays} 天后自动归档，保留分支，有未提交改动时跳过。
          </small>
        </div>
        <input
          type="checkbox"
          className="switch"
          checked={s.auto_archive_enabled}
          onChange={(e) => save({ ...s, auto_archive_enabled: e.target.checked })}
        />
      </label>
      <Row label="闲置天数">
        <div className="archive-days">
          <div className="archive-presets" role="group" aria-label="闲置归档天数预设">
            {ARCHIVE_DAY_PRESETS.map((d) => (
              <button
                key={d}
                type="button"
                className={"preset-chip" + (s.auto_archive_days === d ? " on" : "")}
                aria-pressed={s.auto_archive_days === d}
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

      <div className={"fr archive-preview-box" + (expanded && candidates.length > 0 ? " stack" : "")}>
        <div className="archive-summary-row">
          {!preview && loading ? (
            <span className="archive-summary-muted">正在统计即将自动归档的会话…</span>
          ) : candidates.length === 0 ? (
            <span className="archive-summary-muted">暂无即将自动归档的会话</span>
          ) : (
            <button
              type="button"
              className="archive-summary-btn"
              aria-expanded={expanded}
              onClick={() => setExpanded((v) => !v)}
            >
              <span>即将自动归档 {candidates.length} 个</span>
              <span className="archive-summary-sep" aria-hidden="true"> · </span>
              <span className="archive-summary-act">{expanded ? "收起" : "查看"}</span>
            </button>
          )}
          {expanded && preview && preview.ready.length > 0 && (
            <button
              type="button"
              className="btn small"
              disabled={running || loading}
              onClick={runNow}
            >
              {running ? "归档中…" : `立即归档（${preview.ready.length}）`}
            </button>
          )}
        </div>

        {expanded && candidates.length > 0 && (
          <div className="archive-list">
            {candidates.map((c) => (
              <div key={c.task_id} className="archive-item">
                <div className="archive-main">
                  <button type="button" className="archive-link" onClick={() => openTask(c.task_id)}>
                    {c.title}
                  </button>
                  <div className="archive-meta">
                    <span>{c.project_name || "独立会话"}</span>
                    <span className="archive-meta-sep" aria-hidden="true">·</span>
                    <span>{formatArchiveWhen(c)}</span>
                  </div>
                </div>
                <div className="archive-item-ops">
                  <button
                    type="button"
                    className="btn small"
                    title="设为保留后将不会自动归档"
                    onClick={() => keepSession(c)}
                  >
                    保留
                  </button>
                </div>
              </div>
            ))}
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
  const expertFlags = useExpertFlags();
  const [text, setText] = useState("");
  const [show, setShow] = useState(false);
  const [showKbBudget, setShowKbBudget] = useState(false);
  const [showGuardAdvanced, setShowGuardAdvanced] = useState(false);
  const l0Cap = s.kb_l0_max_tokens || 800;
  const l1Cap = s.kb_l1_max_tokens || 400;
  const isCustomBudget = !!s.kb_budget_customized || l0Cap !== 800 || l1Cap !== 400;
  const kbBudgetVisible = showKbBudget || expertFlags.tokenBill || expertFlags.injectionDetails || isCustomBudget;
  const [l0Input, setL0Input] = useState(String(l0Cap));
  const [l1Input, setL1Input] = useState(String(l1Cap));
  useEffect(() => { setL0Input(String(s.kb_l0_max_tokens || 800)); }, [s.kb_l0_max_tokens]);
  useEffect(() => { setL1Input(String(s.kb_l1_max_tokens || 400)); }, [s.kb_l1_max_tokens]);
  useEffect(() => { api.basePrompt().then(setText).catch(() => {}); }, []);

  const commitL0 = (raw?: number) => {
    const n = raw ?? Number.parseInt(l0Input.trim(), 10);
    const maxL0 = s.kb_budget_customized ? 4000 : 1800;
    if (!Number.isFinite(n) || n < 200 || n > maxL0) {
      toast("核心内容上限无效", `请输入 200～${maxL0} 之间的整数`, "warn");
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
      toast("索引上限无效", `请输入 100～${maxL1} 之间的整数`, "warn");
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
    toast("已恢复默认上限", "新任务将使用默认设置", "success");
  };

  return (
    <>
      <Group title="项目知识库" note="根据任务和 Agent 自动调整参考资料的用量。">
        <label className="fr">
          <div className="fr-t">自动引用项目资料<small>先提供相关规范和索引，需要时再读取详情</small></div>
          <input type="checkbox" className="switch" checked={!s.knowledge_off} onChange={(e) => save({ ...s, knowledge_off: !e.target.checked })} />
        </label>
        {!s.knowledge_off && (
          <>
            <Row
              label="资料用量上限"
              desc={isCustomBudget ? `当前自定义：核心 ${l0Cap} / 索引 ${l1Cap} tok` : "默认按任务与 Agent 自动分配，无需手动调整"}
            >
              <button
                type="button"
                className="btn small"
                data-testid="kb-budget-toggle"
                aria-expanded={kbBudgetVisible}
                onClick={() => setShowKbBudget((v) => !v)}
              >
                {kbBudgetVisible ? "收起上限设置" : "自定义上限"}
              </button>
            </Row>
            {kbBudgetVisible && (
              <>
            <Row label="核心内容上限" desc="优先提供项目规范和操作指南">
              <div className="archive-days">
                <div className="archive-presets" role="group" aria-label="核心内容上限预设">
                  {L0_PRESETS.map((v) => (
                    <button
                      key={v}
                      type="button"
                      className={"preset-chip" + (l0Cap === v ? " on" : "")}
                      aria-pressed={l0Cap === v}
                      onClick={() => commitL0(v)}
                    >
                      {v}
                    </button>
                  ))}
                </div>
                <div className="archive-days-input">
                  <input
                    type="number"
                    className="input"
                    aria-label="核心内容 Token 上限"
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
            <Row label="索引上限" desc="包含相关文档目录和问题复盘">
              <div className="archive-days">
                <div className="archive-presets" role="group" aria-label="索引上限预设">
                  {L1_PRESETS.map((v) => (
                    <button
                      key={v}
                      type="button"
                      className={"preset-chip" + (l1Cap === v ? " on" : "")}
                      aria-pressed={l1Cap === v}
                      onClick={() => commitL1(v)}
                    >
                      {v}
                    </button>
                  ))}
                </div>
                <div className="archive-days-input">
                  <input
                    type="number"
                    className="input"
                    aria-label="索引 Token 上限"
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
                    恢复默认上限
                  </button>
                )}
              </div>
            </Row>
              </>
            )}
          </>
        )}
        <label className="fr">
          <div className="fr-t">自动创建项目模板<small>添加或打开项目时，补齐缺少的 .ai 和 docs 模板</small></div>
          <input type="checkbox" className="switch" checked={!!s.auto_scaffold_kb} onChange={(e) => save({ ...s, auto_scaffold_kb: e.target.checked })} />
        </label>
      </Group>
      <CommitHooksSection />
      <Group
        title="需求偏离检查"
        note="提交和合并前检查代码是否符合需求，团队强制规则优先。"
      >
        <Row label="本机默认处理策略" desc="适用于个人项目和未设置强制规则的团队项目">
          <Select
            label="偏离检测处理策略"
            value={s.drift_enforcement === "block" ? "block" : "warn_confirm"}
            onChange={(v) => save({ ...s, drift_enforcement: v === "block" ? "block" : "warn_confirm" })}
            options={[
              { value: "warn_confirm", label: "确认后继续", hint: "发现偏离时需手动确认" },
              { value: "block", label: "强制阻断", hint: "修正代码或更新需求并通过检查后才能继续" },
            ]}
          />
        </Row>
      </Group>
      <Group title="任务运行保护" note="遇到重复错误或运行过久时提醒你。">
        <label className="fr">
          <div className="fr-t">任务无进展时暂停<small>重复报错或反复执行相同操作时，暂停并等待确认</small></div>
          <input
            type="checkbox"
            className="switch"
            checked={s.stall_detection_enabled ?? true}
            onChange={(e) => save({ ...s, stall_detection_enabled: e.target.checked })}
          />
        </label>
        <Row
          label="高级保护参数"
          desc={`只读分析 ${s.readonly_wrap_up_calls ?? 25}/${s.readonly_stop_calls ?? 40} 次 · 超时提醒 ${s.task_timeout_mins ?? 20} 分钟 · 命令无输出 ${s.tool_timeout_mins ?? 60} 分钟`}
        >
          <button
            type="button"
            className="btn small"
            data-testid="guard-advanced-toggle"
            aria-expanded={showGuardAdvanced}
            onClick={() => setShowGuardAdvanced((v) => !v)}
          >
            {showGuardAdvanced ? "收起参数" : "调整阈值"}
          </button>
        </Row>
        {showGuardAdvanced && (
          <>
            <Row label="只读分析调用次数" desc="依次设置开始总结和停止分析的次数，填 0 关闭">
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
            <Row label="任务超时提醒" desc="达到设定时长后只提醒，不停止任务，填 0 关闭">
              <div className="archive-days-input">
                <input
                  type="number"
                  className="input"
                  aria-label="任务超时提醒（分钟）"
                  min={0}
                  max={240}
                  value={s.task_timeout_mins ?? 20}
                  onChange={(e) => setS({ ...s, task_timeout_mins: Math.max(0, Number.parseInt(e.target.value || "0", 10) || 0) })}
                  onBlur={() => save(s)}
                />
                <span className="muted small">分钟</span>
              </div>
            </Row>
            <Row label="命令无输出上限" desc="编译、测试等命令持续没有输出，超过该时长才中止任务，填 0 不限">
              <div className="archive-days-input">
                <input
                  type="number"
                  className="input"
                  aria-label="命令无输出上限（分钟）"
                  min={0}
                  max={720}
                  value={s.tool_timeout_mins ?? 60}
                  onChange={(e) => setS({ ...s, tool_timeout_mins: Math.max(0, Number.parseInt(e.target.value || "0", 10) || 0) })}
                  onBlur={() => save(s)}
                />
                <span className="muted small">分钟</span>
              </div>
            </Row>
          </>
        )}
      </Group>
      <Group title="规范" note="安全红线与只读分析硬约束永不降级；其余规范默认以项目与本机个人规则优先。">
        {(expertFlags.ruleConflicts || (s.rule_arbitration_mode && s.rule_arbitration_mode !== "trust_native")) && (
          <Row label="规则冲突处理方式" desc="可在「设置 → Agent」按项目单独覆盖">
            <Select
              label="规则冲突处理方式"
              value={s.rule_arbitration_mode ?? "trust_native"}
              onChange={(v) =>
                save({
                  ...s,
                  rule_arbitration_mode:
                    v === "devpulse_first" || v === "granular" ? v : "trust_native",
                })
              }
              options={[
                { value: "trust_native", label: "信任本机规则（默认）", hint: "项目与本机个人规则优先，工作台默认约定自动让位" },
                { value: "devpulse_first", label: "Miaomo 优先", hint: "团队规范与工作台受控连接器优先，压制重复扩展" },
                { value: "granular", label: "逐项自定义", hint: "按项目与槽位精细控制 Skills、外部工具与规则优先级" },
              ]}
            />
          </Row>
        )}
        <Row label="内置规范" desc="每次任务都参考 Git 和文档规范"><button className="btn small" aria-expanded={show} onClick={() => setShow(!show)}>{show ? "收起" : "查看"}</button></Row>
        {show && <pre className="out fr-pre">{text}</pre>}
        <Row stack label="补充规范" desc="适用于所有新任务">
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
      title="自动记录 Git 变更"
      note="提交时自动生成变更记录并检测缺失的 Agent 署名（缺署名仅提醒不阻断），保留原有钩子。"
    >
      <Row
        label="已绑定的 Git 仓库"
        desc="团队要求记录变更时无法关闭"
      >
        <button className="btn small" disabled={loading} onClick={load}>
          <Icon name="refresh" size={13} />刷新状态
        </button>
      </Row>
      {loading && rows.length === 0 ? (
        <div className="muted small pad">正在检查各项目钩子状态…</div>
      ) : rows.length === 0 ? (
        <div className="muted small pad">绑定本地 Git 仓库后即可启用</div>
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
                  {st.installed && st.enabled ? null : st.enforced_by_team ? (
                    <span className="kb-badge warn">待安装</span>
                  ) : (
                    <span className="kb-badge l1">未安装</span>
                  )}
                </div>
                <small title={item.local_path}>
                  {`${badges.join("、")} · `}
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
                    {busy ? "安装中…" : "安装钩子"}
                  </button>
                ) : st.enabled && !st.can_disable ? (
                  <span className="hook-locked" title="团队管理员已强制开启，成员不可关闭"><Icon name="shield" size={13} />团队强制</span>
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
                          ? "关闭并恢复原有钩子"
                          : "安装提交钩子"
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

  const [recheckingId, setRecheckingId] = useState<string | null>(null);

  const bindCheckout = async (id: string, name: string) => {
    const dir = await open({ directory: true, multiple: false, title: `为「${name}」选择本地目录` });
    if (!dir || Array.isArray(dir)) return;
    try {
      const bound = await api.bindProjectPath(id, dir);
      await actions.refreshProjects();
      notifyProjectBindResult(bound, { action: "bind" });
    } catch (e) {
      toastError(e, "绑定目录失败");
    }
  };

  const recheckCheckoutWorktree = async (id: string, name: string) => {
    setRecheckingId(id);
    try {
      const updated = await api.recheckProjectWorktree(id);
      await actions.refreshProjects();
      const pf = updated.worktree_preflight;
      if (pf && !pf.supported) {
        toast("独立工作区仍不可用", `${name}：${pf.reason ?? "继续默认直接改原目录"}`, "warn");
      } else {
        toast("独立工作区可用", `${name} 默认已恢复为隔离工作区`, "success");
      }
    } catch (e) {
      toastError(e, "重新检测独立工作区失败");
    } finally {
      setRecheckingId(null);
    }
  };

  const unbindCheckout = async (id: string, name: string) => {
    const ok = await confirmDialog(
      `解绑「${name}」的本地代码目录`,
      <p>解绑后仍可使用团队项目，本地文件和历史任务都会保留。</p>,
      { okText: "解绑本地目录" },
    );
    if (!ok) return;
    try {
      await api.unbindProjectPath(id);
      await actions.refreshProjects();
      toast("已解绑本地目录", name, "info");
    } catch (e) {
      toastError(e, "解绑目录失败");
    }
  };

  return (
    <>
      {teamProjects.length > 0 && (
        <Group
          title="团队项目"
          note="提单和查阅知识库无需本地仓库，修改代码时再绑定目录。"
        >
          {teamProjects.map((p) => (
            <Row
              key={p.id}
              label={`${p.name}${spaceName(p.space_id) ? ` · ${spaceName(p.space_id)}` : ""}`}
              desc={
                <span className="clip" title={p.worktree_preflight?.reason ?? p.local_path ?? p.remote_url ?? undefined}>
                  {p.local_path
                    ? `本地目录：${p.local_path}${p.default_workspace_mode === "in_place" ? " · 默认直接改原目录" : ""}`
                    : "未绑定本地目录"}
                </span>
              }
            >
              {p.local_path && p.default_workspace_mode === "in_place" && (
                <button
                  className="btn small"
                  disabled={recheckingId === p.id}
                  onClick={() => void recheckCheckoutWorktree(p.id, p.name)}
                >
                  {recheckingId === p.id ? "检测中…" : "重检隔离区"}
                </button>
              )}
              <button className="btn small" onClick={() => bindCheckout(p.id, p.name)}>
                {p.local_path ? "更换目录…" : "绑定本地目录…"}
              </button>
              {p.local_path && (
                <button className="link" onClick={() => unbindCheckout(p.id, p.name)}>解绑</button>
              )}
            </Row>
          ))}
        </Group>
      )}
      <Group title={teamProjects.length ? "个人项目" : undefined} note="移除只取消登记，不会删除任何文件。">
        {localProjects.map((p) => (
          <Row
            key={p.id}
            label={p.name}
            desc={
              <span className="clip" title={p.worktree_preflight?.reason ?? p.remote_url ?? undefined}>
                {p.local_path
                  ? `${p.local_path}${p.default_workspace_mode === "in_place" ? " · 默认直接改原目录" : ""}`
                  : "本机没有检出"}
              </span>
            }
          >
            {p.local_path && p.default_workspace_mode === "in_place" && (
              <button
                className="btn small"
                disabled={recheckingId === p.id}
                onClick={() => void recheckCheckoutWorktree(p.id, p.name)}
              >
                {recheckingId === p.id ? "检测中…" : "重检隔离区"}
              </button>
            )}
            <button className="link danger" onClick={async () => {
              if (await confirmDialog(`移除项目 ${p.name}`, <p>只从 Miaomo 移除登记，不删除任何文件。</p>, { danger: true, okText: "移除" })) {
                try { await api.removeProject(p.id); await actions.refreshProjects(); } catch (e) { toastError(e); }
              }
            }}>移除</button>
          </Row>
        ))}
        <Row label={localProjects.length ? "添加本地项目" : "还没有本地项目"} desc="选择本机的 Git 仓库"><button className="btn small" onClick={() => void scanReposFlow()}>扫描本机仓库…</button><button className="btn small" onClick={() => void addProjectFlow()}>选择目录…</button></Row>
      </Group>
    </>
  );
}

const WORKTREE_QUOTA_PRESETS_MB: { mb: number; label: string }[] = [
  { mb: 2048, label: "2 GB" },
  { mb: 5120, label: "5 GB" },
  { mb: 10240, label: "10 GB" },
  { mb: 20480, label: "20 GB" },
  { mb: 0, label: "不限" },
];
const WORKTREE_COUNT_PRESETS = [10, 20, 50, 0];

function WorktreeQuotaSection({
  s,
  save,
  onCleaned,
}: {
  s: EngineSettings;
  save: (next: EngineSettings) => Promise<void>;
  onCleaned: () => void;
}) {
  const curQuotaMb = s.worktree_quota_mb ?? 10240;
  const curMaxCount = s.worktree_max_count ?? 20;
  const curCleanLimit = s.worktree_auto_clean_limit ?? 10;
  const autoCleanEnabled = s.worktree_auto_clean_enabled ?? true;

  const [quotaGbInput, setQuotaGbInput] = useState(curQuotaMb > 0 ? String(Math.round((curQuotaMb / 1024) * 10) / 10) : "0");
  const [maxCountInput, setMaxCountInput] = useState(String(curMaxCount));
  const [status, setStatus] = useState<WorktreeQuotaStatus | null>(null);
  const [loading, setLoading] = useState(false);
  const [cleaning, setCleaning] = useState(false);
  const [showEntries, setShowEntries] = useState(false);

  useEffect(() => {
    setQuotaGbInput(curQuotaMb > 0 ? String(Math.round((curQuotaMb / 1024) * 10) / 10) : "0");
  }, [curQuotaMb]);
  useEffect(() => {
    setMaxCountInput(String(curMaxCount));
  }, [curMaxCount]);

  const loadQuota = async () => {
    if (!api.worktreeQuotaStatus) return;
    setLoading(true);
    try {
      setStatus(await api.worktreeQuotaStatus());
    } catch (e) {
      toastError(e, "读取工作区配额状态失败");
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    loadQuota();
    const onUpdated = () => { loadQuota(); };
    window.addEventListener("dp-worktree-quota-cleaned", onUpdated);
    return () => window.removeEventListener("dp-worktree-quota-cleaned", onUpdated);
  }, [curQuotaMb, curMaxCount, curCleanLimit, autoCleanEnabled]);

  const commitQuotaMb = async (mb: number) => {
    if (mb !== 0 && (mb < 256 || mb > 1048576)) {
      toast("配额无效", "请输入 0（不限）或 0.25～1024 GB 之间的数值", "warn");
      setQuotaGbInput(curQuotaMb > 0 ? String(Math.round((curQuotaMb / 1024) * 10) / 10) : "0");
      return;
    }
    if (mb !== curQuotaMb) {
      await save({ ...s, worktree_quota_mb: mb });
    }
  };

  const commitQuotaGbText = async () => {
    const gb = Number.parseFloat(quotaGbInput.trim());
    if (!Number.isFinite(gb) || gb < 0) {
      toast("配额无效", "请输入 0（不限）或大于 0.25 的 GB 数值", "warn");
      setQuotaGbInput(curQuotaMb > 0 ? String(Math.round((curQuotaMb / 1024) * 10) / 10) : "0");
      return;
    }
    const mb = gb === 0 ? 0 : Math.round(gb * 1024);
    await commitQuotaMb(mb);
  };

  const commitMaxCount = async (raw?: number) => {
    const n = raw ?? Number.parseInt(maxCountInput.trim(), 10);
    if (!Number.isFinite(n) || n < 0 || n > 500) {
      toast("数量上限无效", "请输入 0（不限）到 500 之间的整数", "warn");
      setMaxCountInput(String(curMaxCount));
      return;
    }
    setMaxCountInput(String(n));
    if (n !== curMaxCount) {
      await save({ ...s, worktree_max_count: n });
    }
  };

  const runCleanNow = async () => {
    if (!status || cleaning) return;
    const ok = await confirmDialog(
      "按配额清理隔离工作区？",
      <div>
        <p>将从最久未活跃的干净工作区开始释放，直到回落至配额与数量上限以内（本次最多清理 {curCleanLimit} 个）。</p>
        <p className="muted small">代码分支完整保留，有未提交改动、运行中或已置顶的任务不会被清理。</p>
      </div>,
      { okText: "立即清理" },
    );
    if (!ok) return;
    setCleaning(true);
    try {
      const r = await api.worktreeQuotaClean();
      if (r.cleaned_count > 0) {
        toast(
          `已清理 ${r.cleaned_count} 个工作区`,
          `释放 ${formatBytes(r.freed_bytes)}${r.hit_clean_limit ? "（已达单次清理上限，剩余可再次清理）" : ""}`,
          "success",
        );
      } else {
        toast("无需清理", r.errors[0] ?? "当前未超出配额上限，或剩余工作区均受保护", "info");
      }
      await loadQuota();
      onCleaned();
    } catch (e) {
      toastError(e, "清理工作区失败");
    } finally {
      setCleaning(false);
    }
  };

  const usagePct = status && status.quota_bytes > 0
    ? Math.min(100, Math.round((status.used_bytes / status.quota_bytes) * 100))
    : null;
  const overLimit = Boolean(status?.over_quota || status?.over_count);

  return (
    <Group
      title="工作区磁盘配额与自动清理"
      note="超出磁盘配额或数量上限时，按最久未活跃顺序释放干净的隔离 worktree（分支保留），绝不清理未提交改动、运行中或已置顶任务。"
    >
      <label className="fr">
        <div className="fr-t">
          超限时自动清理旧工作区
          <small>后台巡检发现超出配额或数量上限时自动回收，分支完整保留</small>
        </div>
        <input
          type="checkbox"
          className="switch"
          aria-label="超限时自动清理旧工作区"
          checked={autoCleanEnabled}
          onChange={(e) => save({ ...s, worktree_auto_clean_enabled: e.target.checked })}
        />
      </label>

      <Row label="磁盘配额上限" desc="0 表示不限制，最大 1024 GB">
        <div className="archive-days">
          <div className="archive-presets" role="group" aria-label="磁盘配额上限预设">
            {WORKTREE_QUOTA_PRESETS_MB.map((p) => (
              <button
                key={p.mb}
                type="button"
                className={"preset-chip" + (curQuotaMb === p.mb ? " on" : "")}
                aria-pressed={curQuotaMb === p.mb}
                onClick={() => commitQuotaMb(p.mb)}
              >
                {p.label}
              </button>
            ))}
          </div>
          <div className="archive-days-input">
            <input
              type="number"
              className="input"
              aria-label="worktree 磁盘配额（GB）"
              min={0}
              max={1024}
              step={0.5}
              value={quotaGbInput}
              onChange={(e) => setQuotaGbInput(e.target.value)}
              onBlur={commitQuotaGbText}
              onKeyDown={(e) => { if (e.key === "Enter") commitQuotaGbText(); }}
            />
            <span className="muted small">GB</span>
          </div>
        </div>
      </Row>

      <Row label="工作区数量上限" desc="同时保留的隔离工作区总数上限，0 表示不限制">
        <div className="archive-days">
          <div className="archive-presets" role="group" aria-label="工作区数量上限预设">
            {WORKTREE_COUNT_PRESETS.map((n) => (
              <button
                key={n}
                type="button"
                className={"preset-chip" + (curMaxCount === n ? " on" : "")}
                aria-pressed={curMaxCount === n}
                onClick={() => commitMaxCount(n)}
              >
                {n === 0 ? "不限" : `${n} 个`}
              </button>
            ))}
          </div>
          <div className="archive-days-input">
            <input
              type="number"
              className="input"
              aria-label="worktree 数量上限"
              min={0}
              max={500}
              value={maxCountInput}
              onChange={(e) => setMaxCountInput(e.target.value)}
              onBlur={() => commitMaxCount()}
              onKeyDown={(e) => { if (e.key === "Enter") commitMaxCount(); }}
            />
            <span className="muted small">个</span>
          </div>
        </div>
      </Row>

      <div className={"fr archive-preview-box" + (showEntries && status && status.entries.length > 0 ? " stack" : "")}>
        <div className="archive-summary-row" style={{ width: "100%", flexWrap: "wrap", gap: 8 }}>
          {!status && loading ? (
            <span className="archive-summary-muted">正在统计隔离工作区占用…</span>
          ) : status ? (
            <>
              <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
                <span>
                  当前占用 <b>{formatBytes(status.used_bytes)}</b>
                  {status.quota_bytes > 0 ? ` / ${formatBytes(status.quota_bytes)}${usagePct != null ? `（${usagePct}%）` : ""}` : "（不限配额）"}
                  {" · "}
                  <b>{status.worktree_count}</b>
                  {status.max_count > 0 ? ` / ${status.max_count} 个工作区` : " 个工作区"}
                </span>
                {overLimit && <span className="pill s-attention">已超上限</span>}
                {status.entries.length > 0 && (
                  <button
                    type="button"
                    className="archive-summary-btn"
                    aria-expanded={showEntries}
                    onClick={() => setShowEntries((v) => !v)}
                  >
                    {showEntries ? "收起明细" : `查看明细（可回收 ${status.reclaimable_count} 个 · ${formatBytes(status.reclaimable_bytes)}）`}
                  </button>
                )}
              </div>
              <div style={{ display: "flex", alignItems: "center", gap: 6, marginLeft: "auto" }}>
                <button type="button" className="btn small" disabled={loading} onClick={loadQuota}>
                  <Icon name="refresh" size={13} />刷新
                </button>
                <button
                  type="button"
                  className={"btn small" + (overLimit ? " primary" : "")}
                  disabled={cleaning || loading || !overLimit || status.reclaimable_count === 0}
                  onClick={runCleanNow}
                >
                  {cleaning ? "清理中…" : "立即按配额清理"}
                </button>
              </div>
            </>
          ) : null}
        </div>
        {showEntries && status && status.entries.length > 0 && (
          <div className="archive-list">
            {status.entries.map((e) => (
              <div key={e.path} className="archive-item">
                <div className="archive-main">
                  <div className="hook-title-row">
                    {e.task_id ? (
                      <button type="button" className="archive-link" onClick={() => actions.go({ kind: "task", id: e.task_id! })}>
                        {e.title}
                      </button>
                    ) : (
                      <span>{e.title}</span>
                    )}
                    {e.orphan && <span className="opt-badge">遗留目录</span>}
                    {e.reclaimable ? (
                      <span className="kb-badge manual">可回收</span>
                    ) : (
                      <span className="kb-badge warn">受保护</span>
                    )}
                  </div>
                  <div className="archive-meta">
                    <span>{formatBytes(e.bytes)}</span>
                    <span className="archive-meta-sep" aria-hidden="true">·</span>
                    <span>{e.project_name || "独立工作区"}</span>
                    {e.protected_reason && (
                      <>
                        <span className="archive-meta-sep" aria-hidden="true">·</span>
                        <span>{e.protected_reason}</span>
                      </>
                    )}
                  </div>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>
    </Group>
  );
}

function Storage({ s, save, onOpenAutoArchive }: { s: EngineSettings | null; save: (next: EngineSettings) => Promise<void>; onOpenAutoArchive: () => void }) {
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
            ? `将数据复制到新目录并校验${cleanupOld ? "，通过后删除原目录中的 Miaomo 数据" : "，原目录保留备份"}。`
            : "原数据保留在原目录，目标目录没有数据时将新建数据库。"}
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

  const [execBusy, setExecBusy] = useState(false);
  const setExecDir = async (dir: string | null) => {
    setExecBusy(true);
    try {
      const next = await api.storageSetExecDir(dir);
      setInfo(next);
      toast("执行区目录已更换", `新任务将放在 ${next.exec_dir}，已有任务留在原处`, "success");
    } catch (e) {
      toastError(e, "更换执行区目录失败");
    } finally {
      setExecBusy(false);
    }
  };
  const chooseExecDir = async () => {
    const dir = await open({ directory: true, multiple: false, title: "选择执行区目录" });
    if (dir && !Array.isArray(dir)) await setExecDir(dir);
  };
  const [execNow, ...execOld] = info?.exec_roots ?? [];

  const sourceLabel = !info ? "—" : info.from_env ? "环境变量（MIAOMO_DATA_DIR）" : info.configured_dir ? "自定义目录" : info.legacy_data_dir ? "已承接旧版数据目录" : "默认目录";

  return (
    <>
      {info?.on_c_drive && (
        <div className="banner warn set-banner">
          <Icon name="alert" />
          <span className="banner-t">
            <b>数据保存在 C 盘</b>，建议迁移到其他磁盘以节省系统盘空间
            {info.suggested_dir ? <>（推荐 <code>{info.suggested_dir}</code>）</> : ""}。
          </span>
          {info.suggested_dir && !info.from_env && (
            <button className="btn small primary" onClick={() => setTarget(info.suggested_dir!)}>使用推荐目录</button>
          )}
        </div>
      )}
      <Group title="数据目录" note="保存数据库、附件、知识库副本和加密凭据，不影响项目仓库。更改位置见本页底部。">
        <Row stack label="路径">
          <div className="dir-line"><code title={info?.data_dir}>{info?.data_dir ?? "—"}</code><span className="pill">{sourceLabel}</span></div>
          {info?.from_env && <small className="muted">移除环境变量 <code>MIAOMO_DATA_DIR</code> / <code>DEVPULSE_DATA_DIR</code> 并重启后可更改目录。</small>}
        </Row>
        {info && (
          <Row label="占用" desc={`数据库 ${formatBytes(info.usage.db_bytes)} · 附件 ${formatBytes(info.usage.attachments_bytes)} · 知识库副本与同步 ${formatBytes(Math.max(0, info.data_only_bytes - info.usage.db_bytes - info.usage.attachments_bytes))}`}>
            <b>{formatBytes(info.data_only_bytes)}</b><span className="muted small">{info.data_only_files} 个文件</span>
          </Row>
        )}
      </Group>

      <Group title="执行区目录" note="任务在这里改代码，包括隔离工作区和临时会话文件。更换后只对新任务生效，已有任务留在原处，不会自动搬迁。">
        <Row stack label="路径" desc={info && !info.exec_configured ? "跟随数据目录，可单独放到空间更大的磁盘" : undefined}>
          <div className="dir-line"><code title={info?.exec_dir}>{info?.exec_dir ?? "—"}</code>{info && <span className="pill">{info.exec_configured ? "单独指定" : "跟随数据目录"}</span>}</div>
          {info && !info.from_env && (
            <div className="dir-acts">
              <button className="btn small" disabled={execBusy} onClick={chooseExecDir}><Icon name="folder" size={13} />选择目录…</button>
              {info.suggested_exec_dir && <button className="btn small" disabled={execBusy} onClick={() => setExecDir(info.suggested_exec_dir)}>使用 {info.suggested_exec_dir}</button>}
              {info.exec_configured && <button className="btn small ghost" disabled={execBusy} onClick={() => setExecDir(null)}>跟随数据目录</button>}
            </div>
          )}
        </Row>
        {execNow && (
          <Row label="占用" desc={execNow.available ? `隔离工作区 ${formatBytes(execNow.worktrees_bytes)} · 临时会话与其他 ${formatBytes(execNow.bytes - execNow.worktrees_bytes)}` : <span className="bad">目录无法访问，请确认磁盘已连接</span>}>
            <b>{formatBytes(execNow.bytes)}</b><span className="muted small">{execNow.files} 个文件</span>
            <button className="btn small" onClick={onOpenAutoArchive}>自动归档…</button>
          </Row>
        )}
        {execOld.map((r) => (
          <Row key={r.dir} stack label="旧位置" desc={r.available ? "已有任务仍在这里，归档或删除任务后释放" : "目录无法访问，请确认磁盘已连接"}>
            <div className="dir-line"><code title={r.dir}>{r.dir}</code><b>{formatBytes(r.bytes)}</b><span className="muted small">{r.files} 个文件</span></div>
          </Row>
        ))}
      </Group>

      {s && <WorktreeQuotaSection s={s} save={save} onCleaned={load} />}

      <Group title="更改数据目录" note="请等所有任务结束后再迁移。单独指定的执行区不受影响。">
        <Row stack label="新数据目录" desc={info?.on_c_drive ? "建议选择 D 盘等非系统盘路径" : "可选择空目录（迁移现有数据）或已有的 Miaomo 数据目录（仅切换）"}>
          <div className="dir-line">
            <input
              className="input"
              aria-label="新数据目录"
              disabled={busy || !!info?.from_env}
              value={target}
              onChange={(e) => setTarget(e.target.value)}
              placeholder={info?.suggested_dir ?? "输入或选择绝对路径"}
            />
            <button className="btn" disabled={busy || !!info?.from_env} onClick={chooseDir}>选择目录…</button>
          </div>
        </Row>
        <label className="fr">
          <div className="fr-t">迁移现有数据到新目录<small>复制现有数据，取消勾选则仅切换目录</small></div>
          <input type="checkbox" className="switch" disabled={busy || !!info?.from_env} checked={migrateExisting} onChange={(e) => setMigrateExisting(e.target.checked)} />
        </label>
        {migrateExisting && (
          <label className="fr">
            <div className="fr-t">迁移校验通过后清理原目录<small>只删除 Miaomo 数据，保留其他文件</small></div>
            <input type="checkbox" className="switch" disabled={busy || !!info?.from_env} checked={cleanupOld} onChange={(e) => setCleanupOld(e.target.checked)} />
          </label>
        )}
        <Row label={migrateExisting ? "开始迁移" : "开始切换"} desc={info?.configured_dir && info.default_dir !== info.data_dir ? `默认目录：${info.default_dir}` : undefined}>
          {info?.configured_dir && !info.from_env && (
            <button className="btn small" disabled={busy} onClick={() => setTarget(info.default_dir)}>使用默认目录</button>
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
              ? `已复制 ${formatBytes(report.copied_bytes)}${report.cleaned_old ? "，已清理原目录" : "，原目录已保留备份"}`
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

export function About({ onOpenStorage }: { onOpenStorage: () => void }) {
  const [info, setInfo] = useState<AppInfo | null>(null);
  const [cfg, setCfg] = useState<UpdateConfig | null>(null);
  const [telemetry, setTelemetry] = useState<TelemetryConfig | null>(null);
  const [telemetrySaving, setTelemetrySaving] = useState(false);
  const [showTelemetryPreview, setShowTelemetryPreview] = useState(false);
  const [saving, setSaving] = useState(false);
  const [showNotes, setShowNotes] = useState(false);
  const [diagBusy, setDiagBusy] = useState(false);
  const discoveredAgents = useStore((s) => s.discoveredAgents ?? []);
  const hubSpaces = useStore((s) => s.hubSpaces ?? []);
  const projects = useStore((s) => s.projects ?? []);
  const tasks = useStore((s) => s.tasks ?? []);

  const check = useStore((s) => s.updateCheck);
  const checking = useStore((s) => s.updateChecking);
  const checkErr = useStore((s) => s.updateError);
  const installing = useStore((s) => s.updateInstalling);
  const installErr = useStore((s) => s.updateInstallError);
  const manualUrlState = useStore((s) => s.updateManualUrl);
  const progress = useStore((s) => s.updateProgress);

  useEffect(() => {
    api.appInfo().then(setInfo).catch(toastError);
    api.updateConfig().then(setCfg).catch(toastError);
    api.telemetryGetConfig?.().then(setTelemetry).catch(() => {});
  }, []);

  const toggleTelemetry = async (nextEnabled: boolean) => {
    if (!api.telemetrySetEnabled) return;
    setTelemetrySaving(true);
    try {
      const updated = await api.telemetrySetEnabled(nextEnabled);
      setTelemetry(updated);
      toast(
        "匿名统计设置已保存",
        nextEnabled
          ? "已开启匿名基础统计（仅上报机型、系统版本、应用版本与匿名安装 ID）"
          : "已关闭匿名基础统计，后续不再发送任何统计请求",
        "success",
      );
    } catch (e) {
      toastError(e, "保存匿名统计设置失败");
    } finally {
      setTelemetrySaving(false);
    }
  };

  const saveUpdateCfg = async (req: { include_prerelease?: boolean; auto_check?: boolean }) => {
    if (actions.saveUpdateConfig) {
      return await actions.saveUpdateConfig(req);
    }
    const updated = await api.updateSaveConfig(req);
    window.dispatchEvent(new CustomEvent<UpdateConfig>("dp-update-config-changed", { detail: updated }));
    return updated;
  };

  const toggleAutoCheck = async (nextAuto: boolean) => {
    setSaving(true);
    try {
      const updated = await saveUpdateCfg({ auto_check: nextAuto });
      setCfg(updated);
      const hours = updated.check_interval_hours ?? 6;
      toast(
        "更新设置已保存",
        nextAuto
          ? `已开启自动检查更新（启动时及每 ${hours} 小时后台检查）`
          : "已关闭自动检查更新，仍可随时手动检查",
        "success",
      );
    } catch (e) {
      toastError(e, "保存更新设置失败");
    } finally {
      setSaving(false);
    }
  };

  const togglePrerelease = async (nextPre: boolean) => {
    setSaving(true);
    try {
      const updated = await saveUpdateCfg({
        include_prerelease: nextPre,
      });
      setCfg(updated);
      toast(
        "更新设置已保存",
        nextPre ? "已开启接收预发布版本" : "已切换为仅检查正式版",
        "success",
      );
      await actions.checkUpdate(false);
    } catch (e) {
      toastError(e, "保存更新设置失败");
    } finally {
      setSaving(false);
    }
  };

  const latest = check?.latest ?? null;
  const pct = progress?.percent != null ? Math.round(progress.percent) : null;
  const manualUrl =
    latest?.html_url ??
    check?.manual_download_url ??
    manualUrlState ??
    cfg?.manual_download_url ??
    "https://github.com/Timonx-xx/miaomo/releases/latest";
  const versionLabel = info
    ? `Miaomo ${displayVersion(info.build_tag ?? info.version)}${info.build_commit ? ` (${info.build_commit})` : ""}`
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
          ? <>发现新版本 {displayVersion(latest.tag_name)}</>
          : <><span className="dot dot-ok" />已是最新版本</>;

  const autoCheckEnabled = cfg?.auto_check !== false;
  const checkIntervalHours = cfg?.check_interval_hours ?? 6;
  const statusDesc = check
    ? `上次检查：${timeAgo(check.checked_at)} · ${autoCheckEnabled ? `每 ${checkIntervalHours} 小时自动检查` : "自动检查已关闭"}`
    : cfg
      ? autoCheckEnabled
        ? `启动时及每 ${checkIntervalHours} 小时从 ${cfg.repo} 自动检查`
        : "自动检查已关闭，可手动点击检查更新"
      : undefined;

  const collectReport = async () => {
    const [curInfo, env, snapshot] = await Promise.all([
      info ? Promise.resolve(info) : api.appInfo().catch(() => null),
      api.pilotEnvCheck ? api.pilotEnvCheck().catch(() => null) : Promise.resolve(null),
      api.collectDiagnosticsSnapshot ? api.collectDiagnosticsSnapshot().catch(() => null) : Promise.resolve(null),
    ]);
    return buildFullDiagnosticReport({
      snapshot,
      appInfo: curInfo,
      env,
      discoveredAgents,
      hubSpaces,
      projectCount: projects.length,
      localProjectCount: projects.filter((p) => Boolean(p.local_path)).length,
      taskCount: tasks.length,
      feedback: {
        category: "bug",
        title: "",
        phenomenon: "",
        expected: "",
        reproSteps: "",
      },
    });
  };

  const copyDiagnostic = async () => {
    setDiagBusy(true);
    try {
      const report = await collectReport();
      const ok = await copyTextToClipboard(sanitizeDiagnosticText(report.markdown));
      if (!ok) throw new Error("剪贴板写入失败");
      toast("已复制全部脱敏诊断信息", "含版本、环境、配置自检、Hub、飞书与日志尾部，可直接贴飞书或私聊", "success");
    } catch (e) {
      toastError(e, "复制诊断信息失败");
    } finally {
      setDiagBusy(false);
    }
  };

  const exportDiagnosticFile = async () => {
    setDiagBusy(true);
    try {
      const report = await collectReport();
      if (api.exportDiagnosticsBundle) {
        const res = await api.exportDiagnosticsBundle({
          markdown: report.markdown,
          format: "json",
          save_with_dialog: true,
        });
        toast("诊断包已导出", res.path, "success");
      } else {
        const path = await api.exportDiagnostics();
        toast("诊断包已保存", path, "success");
      }
    } catch (e) {
      if (errText(e).includes("已取消")) return;
      toastError(e, "导出诊断包失败");
    } finally {
      setDiagBusy(false);
    }
  };

  const openIssue = async () => {
    setDiagBusy(true);
    try {
      const report = await collectReport();
      const { url, truncated } = buildGitHubIssueUrl(report, {
        repo: cfg?.repo ?? DEFAULT_FEEDBACK_REPO,
      });
      if (truncated) {
        await copyTextToClipboard(report.markdown);
      }
      await openUrl(url);
      toast("已打开 GitHub Issue", "已自动预填版本与脱敏环境信息", "success");
    } catch (e) {
      toastError(e, "打开 GitHub Issue 失败");
    } finally {
      setDiagBusy(false);
    }
  };

  return (
    <>
      <Group title="版本与更新" note="更新前会验证签名，安装后自动重启并保留数据和设置。">
        <Row label="当前版本" desc={statusDesc}>
          <span>{versionLabel}</span>
          <button className="btn small" disabled={checking || installing} onClick={() => actions.checkUpdate(false)}>
            {checking ? <><span className="spin" />检查中…</> : "检查更新"}
          </button>
        </Row>
        <Row label="更新状态">
          {statusText}
        </Row>
        <Row label="更新源" desc="仅使用官方发布源">
          <code>{cfg?.repo ?? "Timonx-xx/miaomo"}</code>
        </Row>
        <label className="fr">
          <div className="fr-t">
            自动检查更新
            <small>启动时及每 {checkIntervalHours} 小时后台检查，发现新版时弹窗展示更新内容，可安装或稍后再说</small>
          </div>
          <input
            type="checkbox"
            className="switch"
            aria-label="自动检查更新"
            disabled={saving || !cfg}
            checked={autoCheckEnabled}
            onChange={(e) => cfg && toggleAutoCheck(e.target.checked)}
          />
        </label>
        <label className="fr">
          <div className="fr-t">
            接收预发布版本
            <small>开启后可提前试用新功能</small>
          </div>
          <input
            type="checkbox"
            className="switch"
            aria-label="接收预发布版本"
            disabled={saving || !cfg}
            checked={cfg?.include_prerelease ?? false}
            onChange={(e) => cfg && togglePrerelease(e.target.checked)}
          />
        </label>
        {check?.has_update && latest && (
          <div className="fr stack update-card">
            <div className="update-card-h">
              <div className="update-line">
                <strong>{displayVersion(latest.name || latest.tag_name)}</strong>
                <span className="pill">{displayVersion(latest.tag_name)}</span>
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
                    {installing ? "更新中…" : "更新并重启"}
                  </button>
                ) : (
                  <button className="btn small primary" onClick={() => openUrl(manualUrl).catch(toastError)}>
                    <Icon name="external" size={14} />下载安装包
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
                ? `更新包：${displayVersion(latest.asset.name)}${latest.asset.size ? `（${formatBytes(latest.asset.size)}）` : ""}`
                : displayVersion(latest.unavailable_reason || "此版本暂未提供当前设备的自动更新包，请手动下载安装包。")}
            </small>
            {installErr && (
              <div className="banner warn small">
                <span className="banner-t">{displayVersion(installErr)}</span>
                <button className="btn small primary" onClick={() => openUrl(manualUrl).catch(toastError)}>
                  <Icon name="external" size={14} />下载安装包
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

      <Group title="使用帮助" note="图文版在线手册随时可查，涵盖安装向导、连接 Agent、飞书个人/成员/管理员三路径绑定与常见问题。">
        <Row label="新手图文入门手册" desc="在浏览器中一键打开在线图文手册（含真实界面截图与逐步说明）">
          <button
            type="button"
            className="btn small primary"
            onClick={() => openUrl(BEGINNER_MANUAL_URL).catch((e) => toastError(e, "打开新手入门手册失败"))}
          >
            <Icon name="book" size={13} />打开新手入门手册
          </button>
        </Row>
      </Group>

      <Group title="反馈与诊断" note="自动采集版本提交号、OS、Agent 与模型、配置自检、Hub 与飞书连接状态、状态流转与脱敏日志尾部，不含路径用户名、源码、对话或凭据。">
        <Row
          stack
          label="遇到问题或建议"
          desc="推荐点「填写反馈并预览」可编辑后一键复制贴飞书/私聊，或导出脱敏诊断包"
        >
          <div className="about-diag-actions">
            <button type="button" className="btn small primary" onClick={() => openFeedbackDialog()}>
              <Icon name="info" size={13} />填写反馈并预览…
            </button>
            <button type="button" className="btn small" disabled={diagBusy} onClick={copyDiagnostic}>
              <Icon name="copy" size={13} />复制诊断信息
            </button>
            <button type="button" className="btn small" disabled={diagBusy} onClick={exportDiagnosticFile}>
              <Icon name="file" size={13} />导出脱敏诊断包
            </button>
            <button type="button" className="btn small" disabled={diagBusy} onClick={openIssue}>
              <Icon name="external" size={13} />打开 GitHub Issue
            </button>
          </div>
        </Row>
        <Row label="首装就绪检查" desc="重新打开全屏引导，逐步检查 Agent、项目与示例任务">
          <button type="button" className="btn small" onClick={reopenOnboardingWizard}>
            重新检查首装环境
          </button>
        </Row>
      </Group>

      <Group
        title="匿名使用统计"
        note="默认开启、可随时手动关闭。仅用于了解整体安装、在线与机型/系统分布，方便安排后续各平台适配与优化优先级；绝不收集代码、对话、项目、路径或个人数据，服务端不存 IP 明细。"
      >
        <label className="fr">
          <div className="fr-t">
            发送匿名基础统计
            <small>
              {telemetry?.env_disabled
                ? "已由环境变量 MIAOMO_TELEMETRY_DISABLED 禁用，本机不会发送任何统计请求"
                : "仅上报机型、系统版本、应用版本与随机匿名安装 ID（共 4 项）"}
            </small>
          </div>
          <input
            type="checkbox"
            className="switch"
            aria-label="发送匿名基础统计"
            disabled={telemetrySaving || !telemetry || telemetry.env_disabled}
            checked={telemetry ? telemetry.enabled && !telemetry.env_disabled : true}
            onChange={(e) => toggleTelemetry(e.target.checked)}
          />
        </label>
        {telemetry && (
          <Row
            stack={showTelemetryPreview}
            label="本机上报字段预览"
            desc="透明展示当前设备实际会上报的全部 4 项内容（不含主机名、用户名或设备 ID）"
          >
            <div className="about-diag-actions">
              <button
                type="button"
                className="btn small"
                onClick={() => setShowTelemetryPreview((v) => !v)}
              >
                {showTelemetryPreview ? "收起上报内容" : "查看上报内容"}
              </button>
            </div>
            {showTelemetryPreview && (
              <pre className="out fr-pre">
                {JSON.stringify(
                  {
                    device_model: telemetry.preview.device_model,
                    os_version: telemetry.preview.os_version,
                    app_version: telemetry.preview.app_version,
                    install_id: telemetry.preview.install_id,
                  },
                  null,
                  2,
                )}
              </pre>
            )}
          </Row>
        )}
      </Group>

      <Group title="本机信息" note="仅同步任务状态摘要，代码和会话内容保留在执行设备上。">
        <Row label="数据目录">
          <code className="clip" title={info?.data_dir}>{info?.data_dir ?? "—"}</code>
          <button className="btn small" onClick={onOpenStorage}>更改/迁移…</button>
        </Row>
        <Row label="设备 ID"><code className="clip" title={info?.device_id}>{info?.device_id ?? "—"}</code></Row>
      </Group>
    </>
  );
}
