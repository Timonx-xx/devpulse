import { useEffect, useState, type CSSProperties } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, onEngineEvent, type StorageInfo, type UpdateProgress } from "./api";
import { actions, dismissToast, toast, useStore, pulse } from "./store";
import { layout, sideHidden, useLayout } from "./layout";
import { Icon } from "./components/Icon";
import { Sidebar, SideResizer } from "./components/Sidebar";
import { TaskPage } from "./pages/TaskPage";
import { NewTaskPage } from "./pages/NewTaskPage";
import { OverviewPage } from "./pages/OverviewPage";
import { GitPage } from "./pages/GitPage";
import { DocsPage } from "./pages/DocsPage";
import { CapsulesPage } from "./pages/CapsulesPage";
import { FeishuPage } from "./pages/FeishuPage";
import { TeamPage } from "./pages/TeamPage";
import { SettingsPage } from "./pages/SettingsPage";
import { ModalHost } from "./components/Modals";
import { UpdateBanner } from "./components/UpdateBanner";

export default function App() {
  const view = useStore((s) => s.view);
  const toasts = useStore((s) => s.toasts);
  const engineMessage = useStore((s) => s.engineMessage);
  const sideW = useLayout((l) => l.width);
  const hidden = useLayout(sideHidden);
  const peek = useLayout((l) => l.peek);
  const [storageWarn, setStorageWarn] = useState<StorageInfo | null>(null);

  useEffect(() => layout.endPeek(), [view]);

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
    actions.refresh().catch(() => {});
    const un = onEngineEvent(actions.handle);
    const unSync = listen("dp-sync", () => { pulse({ kind: "sync" }); return actions.onSynced().catch(() => {}); });
    const unFeishu = listen("dp-feishu-updated", () => actions.refreshFeishuMentions());
    const unFeishuNotify = listen<{ title: string; body?: string }>("dp-feishu-notify", (ev) => {
      toast(ev.payload.title, ev.payload.body, "info");
    });
    const unUpdateProgress = listen<UpdateProgress>("dp-update-progress", (ev) => {
      actions.setUpdateProgress(ev.payload);
    });
    // 启动后异步检查一次 GitHub Release 更新，网络不可达时静默忽略
    const updateTimer = setTimeout(() => {
      actions.checkUpdate(true).catch(() => {});
    }, 1500);
    // 多团队中心事件轮询：独立按 space_id 维护游标，互不串流
    const poll = async () => {
      try {
        const list = await api.hubSpaces();
        const connected = list.filter((h) => h.connected);
        for (const sp of connected) {
          try {
            const key = `dp.hubCursor.${sp.space_id}`;
            const cursor = Number(localStorage.getItem(key) ?? "-1");
            const r = await api.hub("GET", `/api/events?after=${cursor}`, undefined, sp.space_id);
            for (const e of r.events ?? []) {
              if (cursor >= 0) {
                const prefix = connected.length > 1 ? `[${sp.name}] ` : "";
                toast(`${prefix}${e.title}`, e.body, "info");
              }
            }
            if (typeof r.last === "number") {
              localStorage.setItem(key, String(r.last));
            }
          } catch {
            /* 单个中心不可达时不影响其他中心 */
          }
        }
      } catch {
        /* 中心不可达时静默 */
      }
    };
    poll();
    const timer = setInterval(poll, 8000);
    return () => {
      un.then((f) => f());
      unSync.then((f) => f());
      unFeishu.then((f) => f());
      unFeishuNotify.then((f) => f());
      unUpdateProgress.then((f) => f());
      clearTimeout(updateTimer);
      clearInterval(timer);
    };
  }, []);

  let page;
  switch (view.kind) {
    case "task":
      page = <TaskPage key={view.id} taskId={view.id} />;
      break;
    case "new":
      page = <NewTaskPage key={`${view.projectId}-${view.scratch}-${view.baseRef}-${view.fromCapsule?.no}-${view.fromFeishu?.itemId}-${view.prompt?.slice(0, 32)}`} initialPrompt={view.prompt} initialProject={view.projectId} initialScratch={view.scratch} initialBaseRef={view.baseRef} fromCapsule={view.fromCapsule} fromFeishu={view.fromFeishu} />;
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
      page = <CapsulesPage />;
      break;
    case "feishu":
      page = <FeishuPage key={view.projectId} initialProject={view.projectId} />;
      break;
    case "team":
      page = <TeamPage key={view.connect ? "connect" : "home"} connectMode={view.connect} />;
      break;
    case "settings":
      page = <SettingsPage key={view.pane} initial={view.pane} />;
      break;
  }

  return (
    <div className={"mainwrap" + (hidden ? " no-side" : "")} style={{ "--side-w": `${sideW}px` } as CSSProperties}>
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
      </section>
      <SideResizer />
      {hidden && peek && <div className="peek-scrim" onMouseDown={layout.endPeek} />}
      <ModalHost />
      <div className="toasts">
        {toasts.map((t) => (
          <div key={t.id} role="status" className={"toast glass " + t.level} title={t.taskId ? "打开任务" : "点击关闭"} onClick={() => { dismissToast(t.id); if (t.taskId) actions.go({ kind: "task", id: t.taskId }); }}>
            <Icon name={t.level === "success" ? "checkCircle" : "alert"} />
            <div>
              <div className="toast-t">{t.title}</div>
              {t.body && <div className="toast-b">{t.body}</div>}
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}
