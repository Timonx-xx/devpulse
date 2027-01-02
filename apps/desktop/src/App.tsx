import { RoomsPage } from "./pages/RoomsPage";
import { useEffect, useRef, useState, type CSSProperties } from "react";
import { listen } from "@tauri-apps/api/event";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, formatBytes, onEngineEvent, onHubEvent, type AutoArchiveReport, type RollbackNotice, type StorageInfo, type UpdateConfig, type UpdateProgress, type WorktreeQuotaCleanReport } from "./api";
import { startAutoUpdateScheduler } from "./autoUpdate";
import { actions, activeSpaceOf, dismissToast, feishuEntryVisible, getState, subscribeStore, toast, useStore, pulse } from "./store";
import { LOCAL_SNAPSHOTS_ENABLED } from "./localSnapshots";
import { getThemePref, subscribeTheme } from "./theme";
import { startWidgetBridge } from "./widget/widgetBridge";
import { type CanvasView } from "./splitLayout";
import { RaceArena } from "./components/RaceArenaBar";
import { BackToSplit, SplitCanvas, SplitDropLayer } from "./components/SplitCanvas";
import { layout, sideHidden, useLayout } from "./layout";
import { Icon } from "./components/Icon";
import { AgentMark } from "./components/AgentMark";
import { Dialog } from "./components/Dialog";
import { hasVisibleDiff } from "./notifications";
import { Sidebar, SideResizer } from "./components/Sidebar";
import { TaskPage } from "./pages/TaskPage";
import { NewTaskPage } from "./pages/NewTaskPage";
import { OverviewPage } from "./pages/OverviewPage";
import { GitPage } from "./pages/GitPage";
import { DocsPage } from "./pages/DocsPage";
import { CapsulesPage } from "./pages/CapsulesPage";
import { FeishuPage } from "./pages/FeishuPage";
import { TeamPage } from "./pages/TeamPage";
import { BEGINNER_MANUAL_URL, SettingsPage } from "./pages/SettingsPage";
import { ModalHost } from "./components/Modals";
import { FeedbackHost, openFeedbackDialog } from "./components/FeedbackDialog";
import { cacheBootAppMeta, recordClientDiagnosticEvent } from "./diagnostics";
import { ShortcutsDialog } from "./components/ShortcutsDialog";
import { SearchPanel } from "./components/SearchPanel";
import { AgentSetupRequiredModal } from "./components/AgentReadyGuard";
import { OPEN_SEARCH, type SearchSource } from "./search";
import { UpdateBanner } from "./components/UpdateBanner";
import { UpdateDialog } from "./components/UpdateDialog";
import { OnboardingGate, type OnboardingMode } from "./components/OnboardingGate";
import { needsOnboarding, ONBOARDING_REOPEN } from "./onboarding";
import { detectIsMac, isEditableTarget } from "./shortcuts";
import { isMacUi } from "./macos";

/** 首装标记迟迟读不到时放行主界面，不让启动卡在空白页。 */
const ONBOARDING_WAIT_MS = 3000;

export default function App() {
  /** checking 首装标记未读到，先不渲染主界面；null 引导已结束 */
  const [gate, setGate] = useState<"checking" | OnboardingMode | null>("checking");
  const gateRef = useRef(gate);
  gateRef.current = gate;
  const view = useStore((s) => s.view);
  const activeSpace = useStore(activeSpaceOf);
  const toasts = useStore((s) => s.toasts);
  const agentSetupPrompt = useStore((s) => s.agentSetupPrompt);
  const engineMessage = useStore((s) => s.engineMessage);
  const sideW = useLayout((l) => l.width);
  const hidden = useLayout(sideHidden);
  const peek = useLayout((l) => l.peek);
  const [storageWarn, setStorageWarn] = useState<StorageInfo | null>(null);
  const [closePromptOpen, setClosePromptOpen] = useState(false);
  const [closeRemember, setCloseRemember] = useState(true);
  const [closeBusy, setCloseBusy] = useState(false);
  const [shortcutsOpen, setShortcutsOpen] = useState(false);
  const [appOs, setAppOs] = useState<string | null>(null);
  const [search, setSearch] = useState<{ source?: SearchSource } | null>(null);

  useEffect(() => {
    const open = (e: Event) => setSearch({ source: (e as CustomEvent<SearchSource | undefined>).detail ?? undefined });
    window.addEventListener(OPEN_SEARCH, open);
    return () => window.removeEventListener(OPEN_SEARCH, open);
  }, []);

  useEffect(() => layout.endPeek(), [view]);

  useEffect(() => {
    const settle = (first: boolean) => setGate((cur) => (cur === "checking" ? (first ? "first" : null) : cur));
    const timer = setTimeout(() => settle(false), ONBOARDING_WAIT_MS);
    void needsOnboarding().then(settle);
    const reopen = () => {
      setSearch(null);
      setShortcutsOpen(false);
      setGate("reopen");
    };
    window.addEventListener(ONBOARDING_REOPEN, reopen);
    return () => {
      clearTimeout(timer);
      window.removeEventListener(ONBOARDING_REOPEN, reopen);
    };
  }, []);

  useEffect(() => {
    api.appInfo?.().then((info) => {
      setAppOs(info.os);
      cacheBootAppMeta(info);
    }).catch(() => {});
  }, []);

  useEffect(() => {
    const onWinError = (ev: ErrorEvent) => {
      const msg = ev.error instanceof Error ? ev.error.stack || ev.error.message : ev.message;
      // 布局回调推迟到下一帧的浏览器提醒，不是故障
      if (msg && !msg.startsWith("ResizeObserver loop")) recordClientDiagnosticEvent("error", "window", msg);
    };
    const onRejection = (ev: PromiseRejectionEvent) => {
      const r = ev.reason;
      const msg = r instanceof Error ? r.stack || r.message : typeof r === "string" ? r : String(r ?? "");
      if (msg) recordClientDiagnosticEvent("error", "promise", msg);
    };
    window.addEventListener("error", onWinError);
    window.addEventListener("unhandledrejection", onRejection);
    return () => {
      window.removeEventListener("error", onWinError);
      window.removeEventListener("unhandledrejection", onRejection);
    };
  }, []);

  useEffect(() => {
    const onOpenShortcuts = () => setShortcutsOpen(true);
    window.addEventListener("dp-open-shortcuts", onOpenShortcuts);
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.isComposing || gateRef.current) return;   // 引导期间不切换页面
      const isMac = detectIsMac(appOs);
      const mod = isMac ? e.metaKey && !e.ctrlKey : e.ctrlKey && !e.metaKey;
      const key = e.key.toLowerCase();

      const st = getState();
      const onCanvas = st.view.kind === "task" || st.view.kind === "new";
      if (mod && e.altKey && st.split && /^Digit[1-4]$/.test(e.code)) {
        e.preventDefault();
        actions.focusPane(Number(e.code.slice(5)));
        return;
      }
      if (mod && e.altKey && st.split && onCanvas && (e.code === "BracketLeft" || e.code === "BracketRight")) {
        e.preventDefault();
        actions.focusPane(e.code === "BracketLeft" ? "prev" : "next");
        return;
      }
      if (mod && !e.altKey) {
        if (e.code === "Backslash") {
          e.preventDefault();
          if (st.split && !onCanvas) actions.backToSplit();
          else actions.splitOpen({ kind: "picker" }, e.shiftKey ? "down" : "right");
        } else if (st.split && onCanvas && !e.shiftKey && (e.code === "BracketLeft" || e.code === "BracketRight")) {
          e.preventDefault();
          actions.focusPane(e.code === "BracketLeft" ? "prev" : "next");
        } else if (st.split && onCanvas && e.shiftKey && e.key === "Enter") {
          e.preventDefault();
          actions.toggleMaximize(st.split.focusedId);
        } else if (st.split && onCanvas && !e.shiftKey && key === "w") {
          e.preventDefault();   // 分屏时先关窗格，只剩一格后才是系统的关闭窗口
          actions.closeSlot(st.split.focusedId);
        } else if (key === "n") {
          e.preventDefault();
          actions.go({ kind: "new" });
        } else if (key === "k") {
          e.preventDefault();
          setSearch((v) => (v ? null : {}));
        } else if (key === "b") {
          e.preventDefault();
          layout.toggleSide();
        } else if (e.key === ",") {
          e.preventDefault();
          actions.go({ kind: "settings" });
        } else if (e.key === "/" || e.key === "?") {
          e.preventDefault();
          setShortcutsOpen((v) => !v);
        } else if (!e.shiftKey && ["1", "2", "3", "4", "5"].includes(e.key)) {
          e.preventDefault();
          if (e.key === "5" && !LOCAL_SNAPSHOTS_ENABLED && activeSpaceOf(st)?.kind !== "team") {
            return;
          }
          const map = {
            "1": { kind: "overview" as const },
            "2": { kind: "git" as const },
            "3": { kind: "docs" as const },
            "4": feishuEntryVisible(getState()) ? { kind: "feishu" as const } : { kind: "settings" as const, pane: "feishu" },
            "5": { kind: "capsules" as const },
          };
          actions.go(map[e.key as keyof typeof map]);
        }
        return;
      }

      if (!e.ctrlKey && !e.metaKey && !e.altKey && e.key === "?" && !isEditableTarget(e.target)) {
        e.preventDefault();
        setShortcutsOpen((v) => !v);
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => {
      window.removeEventListener("dp-open-shortcuts", onOpenShortcuts);
      window.removeEventListener("keydown", onKeyDown);
    };
  }, [appOs]);

  useEffect(() => {
    const checkStorage = () => {
      api.storageInfo().then((info) => {
        const dismissed = localStorage.getItem("dp.dismissCDrive") === info.data_dir;
        setStorageWarn(info.should_prompt_location && !dismissed ? info : null);
      }).catch(() => {});
    };
    checkStorage();
    window.addEventListener("dp-storage-changed", checkStorage);
    return () => window.removeEventListener("dp-storage-changed", checkStorage);
  }, []);

  useEffect(() => {
    api.desktopFrontendReady().catch(() => {});
    actions.refresh().catch(() => {});
    const un = onEngineEvent(actions.handle);
    const unClose = listen("dp-close-requested", () => {
      setCloseRemember(true);
      setClosePromptOpen(true);
    });
    const unTrayAction = listen<string>("dp-tray-action", (ev) => {
      if (gateRef.current && !["feedback", "manual", "check_update"].includes(ev.payload)) return;
      switch (ev.payload) {
        case "new_task":
          actions.go({ kind: "new" });
          break;
        case "shortcuts":
          setShortcutsOpen(true);
          break;
        case "feedback": {
          const cur = getState();
          const taskId = cur.view.kind === "task" ? cur.view.id : undefined;
          openFeedbackDialog(taskId ? { taskId } : undefined);
          break;
        }
        case "settings":
          actions.go({ kind: "settings" });
          break;
        case "search":
          setSearch((v) => (v ? null : {}));
          break;
        case "toggle_side":
          layout.toggleSide();
          break;
        case "manual":
          openUrl(BEGINNER_MANUAL_URL).catch(() => {});
          break;
        case "check_update":
          actions.checkUpdate(false).catch(() => {});
          break;
      }
    });
    const unWidgetOpen = listen<{ task_id?: string | null; action?: string | null }>("dp-widget-open-task", (ev) => {
      if (gateRef.current) return;
      const { task_id: taskId, action } = ev.payload ?? {};
      if (action === "new_task") {
        actions.go({ kind: "new" });
        return;
      }
      if (taskId) {
        const cur = getState();
        const found = cur.tasks.find((t) => t.id === taskId);
        if (found && found.space_id && found.space_id !== cur.activeSpaceId) {
          actions.selectSpace(found.space_id, { kind: "task", id: taskId });
        } else {
          actions.go({ kind: "task", id: taskId });
        }
      }
    });
    const stopWidgetBridge = startWidgetBridge({
      subscribeStore,
      subscribeTheme,
      getTheme: getThemePref,
    });
    const unSync = listen("dp-sync", () => { pulse({ kind: "sync" }); return actions.onSynced().catch(() => {}); });
    const refreshMentions = () => { void actions.refreshFeishuMentions(); };
    const refreshLinked = () => { void actions.refreshFeishuLinked(); };
    const onWindowFocus = () => {
      refreshMentions();
      void actions.refreshPendingApprovals?.();
    };
    const unFeishu = listen("dp-feishu-updated", () => { refreshMentions(); refreshLinked(); });
    const unFeishuBot = listen("dp-feishu-bot-status", refreshLinked);
    window.addEventListener("focus", onWindowFocus);
    const unFeishuNotify = listen<{ title: string; body?: string }>("dp-feishu-notify", (ev) => {
      actions.recordNotification({
        kind: "feishu",
        statusLabel: "飞书提醒",
        tone: "info",
        title: ev.payload.body?.trim() || ev.payload.title,
        detail: ev.payload.body?.trim() ? ev.payload.title : undefined,
        targetView: { kind: "feishu", mentions: true, at: Date.now() },
      });
      toast(ev.payload.title, ev.payload.body, "info");
    });
    const unUpdateProgress = listen<UpdateProgress>("dp-update-progress", (ev) => {
      actions.setUpdateProgress(ev.payload);
    });
    const unUpdateRollback = listen<RollbackNotice>("dp-update-rollback", (ev) => {
      actions.setUpdateRollback(ev.payload);
    });
    actions.loadUpdateRollback().catch(() => {});
    const unAutoArchive = listen<AutoArchiveReport>("dp-auto-archive", (ev) => {
      const r = ev.payload;
      if (r.archived_count > 0) {
        const detail =
          r.released_worktrees > 0
            ? `已释放 ${r.released_worktrees} 个干净工作区，分支已保留可随时恢复`
            : "可在左侧「已归档」中随时查看或恢复";
        toast(`已自动归档 ${r.archived_count} 个闲置会话`, detail, "info");
        window.dispatchEvent(new CustomEvent("dp-auto-archive-updated"));
      }
    });
    const unWorktreeQuota = listen<WorktreeQuotaCleanReport>("dp-worktree-quota-cleaned", (ev) => {
      const r = ev.payload;
      if (r.cleaned_count > 0) {
        toast(
          `工作区配额自动清理了 ${r.cleaned_count} 个旧工作区`,
          `共释放 ${formatBytes(r.freed_bytes)}，分支已保留可随时恢复`,
          "info",
        );
        window.dispatchEvent(new CustomEvent("dp-worktree-quota-cleaned"));
      }
    });
    // 启动时及每 6 小时自动检查更新，发现新版弹窗提示（可在「设置 → 关于」关闭）；网络/代理瞬时失败时自动退避重试并在联网恢复后补检
    const autoUpdater = startAutoUpdateScheduler({
      loadConfig: () => actions.loadUpdateConfig(),
      checkSilent: async () => (await actions.checkUpdate(true)) !== null,
      isBusy: () => {
        const s = getState();
        return s.updateChecking || s.updateInstalling;
      },
    });
    const onUpdateConfigChanged = (ev: Event) => {
      autoUpdater.applyConfig((ev as CustomEvent<UpdateConfig | null>).detail);
    };
    window.addEventListener("dp-update-config-changed", onUpdateConfigChanged);
    // 订阅 Rust HubPool 实时 SSE 事件流（取代原 8 秒多中心轮询）
    const unHub = onHubEvent((ev) => {
      if (ev.kind === "event") {
        const multiTeam = getState().hubSpaces.filter((h) => h.connected).length > 1;
        // 事件流里的名称是建立连接时的，改名后以当前空间名为准
        const team = getState().hubSpaces.find((h) => h.space_id === ev.space_id)?.name ?? ev.space_name;
        const prefix = multiTeam && team ? `[${team}] ` : "";
        actions.recordNotification({
          kind: "team",
          spaceId: ev.space_id,
          statusLabel: "团队协作",
          tone: "info",
          title: `${prefix}${ev.event.title}`,
          detail: ev.event.body || undefined,
          targetView: { kind: "capsules", at: Date.now() },
        });
        toast(`${prefix}${ev.event.title}`, ev.event.body, "info");
      } else if (ev.kind === "signal" && ev.topic === "projects.updated") {
        actions.refreshSpaces().catch(() => {});   // 含项目与团队名称
      } else if (ev.kind === "stream_status" && (ev.mode === "expired" || ev.mode === "sse")) {
        actions.refreshSpaces().catch(() => {});
      }
    });
    return () => {
      un.then((f) => f());
      unClose.then((f) => f());
      unTrayAction.then((f) => f());
      unWidgetOpen.then((f) => f());
      stopWidgetBridge();
      unSync.then((f) => f());
      unFeishu.then((f) => f());
      unFeishuBot.then((f) => f());
      window.removeEventListener("focus", onWindowFocus);
      unFeishuNotify.then((f) => f());
      unUpdateProgress.then((f) => f());
      unUpdateRollback.then((f) => f());
      unAutoArchive.then((f) => f());
      unWorktreeQuota.then((f) => f());
      unHub.then((f) => f());
      window.removeEventListener("dp-update-config-changed", onUpdateConfigChanged);
      autoUpdater.stop();
    };
  }, []);

  const canvasPage = (view: CanvasView) => {
    if (view.kind === "task") return <TaskPage key={view.id} taskId={view.id} />;
    return <NewTaskPage key={`${view.projectId}-${view.scratch}-${view.baseRef}-${view.fromCapsule?.no}-${view.fromFeishu?.itemId}-${view.prompt?.slice(0, 32)}`} initialPrompt={view.prompt} initialReadOnly={view.readOnly} initialProject={view.projectId} initialScratch={view.scratch} initialBaseRef={view.baseRef} fromCapsule={view.fromCapsule} fromFeishu={view.fromFeishu} />;
  };
  let page;
  switch (view.kind) {
    case "task":
    case "new":
      page = <SplitCanvas view={view} render={canvasPage} header={<RaceArena />} />;
      break;
    case "rooms":
      page = <RoomsPage />;
      break;
    case "overview":
      page = <OverviewPage />;
      break;
    case "git":
      page = <GitPage initialProject={view.projectId} />;
      break;
    case "docs":
      page = <DocsPage key={`${view.projectId}-${view.path}`} initialProject={view.projectId} initialPath={view.path} />;
      break;
    case "capsules":
      page = !LOCAL_SNAPSHOTS_ENABLED && activeSpace?.kind !== "team"
        ? <OverviewPage />
        : <CapsulesPage key={view.at} openHub={view.hubId} openLocal={LOCAL_SNAPSHOTS_ENABLED ? view.localId : undefined} />;
      break;
    case "feishu":
      page = <FeishuPage key={`${view.projectId}-${view.at ?? ""}`} initialProject={view.projectId} mentions={view.mentions} itemId={view.itemId} />;
      break;
    case "team":
      page = <TeamPage key={view.connect ? "connect" : `home-${view.at ?? ""}`} connectMode={view.connect} storeItem={view.storeItem} initialTab={view.tab} />;
      break;
    case "settings":
      page = (
        <SettingsPage
          key={`${view.pane ?? ""}-${view.agentId ?? ""}-${view.projectId ?? ""}-${view.spaceId ?? ""}-${view.agentTab ?? ""}-${view.at ?? ""}`}
          initial={view.pane}
          agentId={view.agentId}
          projectId={view.projectId}
          spaceId={view.spaceId}
          agentTab={view.agentTab}
          focusAt={view.at}
        />
      );
      break;
  }

  return (
    <div className={"mainwrap" + (hidden || gate ? " no-side" : "")} style={{ "--side-w": `${sideW}px` } as CSSProperties}>
      {gate === "checking" ? (
        <div className="ob-gate" data-tauri-drag-region />
      ) : gate ? (
        <OnboardingGate
          mode={gate}
          onExit={(next) => {
            setGate(null);
            if (next) actions.go(next);
            api.widgetOnboardingCompleted?.().catch(() => {});
          }}
        />
      ) : (
      <>
      <Sidebar />
      <section className="content">
        {engineMessage && <div className="banner warn"><Icon name="alert" />{engineMessage}</div>}
        {storageWarn && (
          <div className="banner warn">
            <Icon name="alert" />
            <span className="banner-t">
              当前数据目录位于 C 盘（<code>{storageWarn.data_dir}</code>），建议迁移到其他磁盘以节省系统盘空间。
            </span>
            <button className="btn small primary" onClick={() => actions.go({ kind: "settings", pane: "storage" })}>去设置迁移</button>
            <button className="btn small" onClick={() => { localStorage.setItem("dp.dismissCDrive", storageWarn.data_dir); setStorageWarn(null); }}>暂不提示</button>
          </div>
        )}
        <UpdateBanner />
        {page}
        <BackToSplit />
      </section>
      <SideResizer />
      <SplitDropLayer />
      {hidden && peek && <div className="peek-scrim" onMouseDown={layout.endPeek} />}
      </>
      )}
      <UpdateDialog deferAuto={gate !== null} />
      <ModalHost />
      <FeedbackHost />
      {search && <SearchPanel source={search.source} onClose={() => setSearch(null)} />}
      {shortcutsOpen && <ShortcutsDialog os={appOs} onClose={() => setShortcutsOpen(false)} />}
      {agentSetupPrompt && (
        <AgentSetupRequiredModal
          title={agentSetupPrompt.title}
          reason={agentSetupPrompt.reason}
          installedUnready={agentSetupPrompt.installed_unready}
          onClose={() => actions.dismissAgentSetupPrompt()}
        />
      )}
      {closePromptOpen && (
        <Dialog
          title="关闭 Miaomo"
          onClose={() => { if (!closeBusy) setClosePromptOpen(false); }}
          actions={
            <>
              <button className="btn" disabled={closeBusy} onClick={() => setClosePromptOpen(false)}>取消</button>
              <button
                className="btn"
                disabled={closeBusy}
                onClick={async () => {
                  setCloseBusy(true);
                  try {
                    if (closeRemember) {
                      window.dispatchEvent(new CustomEvent("dp-close-behavior-changed", { detail: "quit" }));
                    }
                    await api.confirmWindowClose("quit", closeRemember);
                  } finally {
                    setCloseBusy(false);
                    setClosePromptOpen(false);
                  }
                }}
              >
                直接退出
              </button>
              <button
                className="btn primary"
                autoFocus
                disabled={closeBusy}
                onClick={async () => {
                  setCloseBusy(true);
                  try {
                    if (closeRemember) {
                      window.dispatchEvent(new CustomEvent("dp-close-behavior-changed", { detail: "minimize" }));
                    }
                    await api.confirmWindowClose("minimize", closeRemember);
                  } finally {
                    setCloseBusy(false);
                    setClosePromptOpen(false);
                  }
                }}
              >
                {isMacUi() ? "保留在菜单栏" : "最小化到托盘"}
              </button>
            </>
          }
        >
          <p>点击关闭按钮时，希望{isMacUi() ? "保留在菜单栏" : "最小化到系统托盘"}继续在后台运行（保持任务、飞书连接与系统通知），还是直接退出程序？</p>
          <label className="small" style={{ display: "flex", alignItems: "center", gap: 8, marginTop: 12, cursor: "pointer" }}>
            <input type="checkbox" checked={closeRemember} onChange={(e) => setCloseRemember(e.target.checked)} />
            记住我的选择，以后不再询问（可随时在「设置 → 外观与常规」中修改）
          </label>
        </Dialog>
      )}
      <div className="toasts" aria-live="polite" aria-atomic="false">
        {toasts.map((t) => {
          const isRichTask = !!t.taskId && (!!t.engine || hasVisibleDiff(t.additions, t.deletions));
          const showDiff = hasVisibleDiff(t.additions, t.deletions);
          const tone = t.level === "success" ? "done" : t.level === "error" ? "failed" : t.level === "warn" ? "attention" : "info";
          return (
            <div
              key={t.id}
              role="status"
              className={"toast glass " + t.level + (isRichTask ? " toast-task" : "")}
              title={t.taskId ? "打开任务" : "点击关闭"}
              onClick={() => {
                dismissToast(t.id);
                if (t.taskId && gate !== "first") {
                  setGate(null);
                  actions.go({ kind: "task", id: t.taskId });
                }
              }}
            >
              {isRichTask ? (
                <span className="notif-avatar" aria-hidden="true">
                  {t.engine ? <AgentMark engine={t.engine} /> : <Icon name={t.level === "success" ? "checkCircle" : "alert"} size={15} />}
                </span>
              ) : (
                <Icon name={t.level === "success" ? "checkCircle" : "alert"} />
              )}
              <div className="toast-main">
                {isRichTask ? (
                  <div className="notif-meta">
                    <span className={"notif-status " + tone}>{t.title}</span>
                    {showDiff && (
                      <span className="notif-diff">
                        <b className="add">+{t.additions ?? 0}</b>
                        <b className="del">-{t.deletions ?? 0}</b>
                      </span>
                    )}
                  </div>
                ) : (
                  <div className="toast-t">{t.title}</div>
                )}
                {t.body && <div className={isRichTask ? "notif-task-title" : "toast-b"}>{t.body}</div>}
              </div>
            </div>
          );
        })}
      </div>
    </div>
  );
}
