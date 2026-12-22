import { useEffect } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, onEngineEvent } from "./api";
import { actions, toast, useStore } from "./store";
import { Sidebar } from "./components/Sidebar";
import { TaskPage } from "./pages/TaskPage";
import { NewTaskPage } from "./pages/NewTaskPage";
import { OverviewPage } from "./pages/OverviewPage";
import { GitPage } from "./pages/GitPage";
import { DocsPage } from "./pages/DocsPage";
import { TeamPage } from "./pages/TeamPage";
import { SettingsPage } from "./pages/SettingsPage";
import { ModalHost } from "./components/Modals";

export default function App() {
  const view = useStore((s) => s.view);
  const toasts = useStore((s) => s.toasts);
  const engineMessage = useStore((s) => s.engineMessage);

  useEffect(() => {
    document.documentElement.dataset.os = navigator.userAgent.includes("Windows") ? "windows" : navigator.userAgent.includes("Mac") ? "mac" : "linux";
    actions.refresh().catch(() => {});
    const un = onEngineEvent(actions.handle);
    const unSync = listen("dp-sync", () => actions.onSynced().catch(() => {}));
    // 团队中心事件轮询：新胶囊 / 回复 / 状态变化提醒

    const poll = async () => {
      try {
        const h = await api.hubState();
        if (!h.connected) return;
        const cursor = Number(localStorage.getItem("dp.hubCursor") ?? "-1");
        const r = await api.hub("GET", `/api/events?after=${cursor}`);
        for (const e of r.events ?? []) if (cursor >= 0) toast(e.title, e.body, "info");
        if (typeof r.last === "number") {
          localStorage.setItem("dp.hubCursor", String(r.last));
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
      clearInterval(timer);
    };
  }, []);

  let page;
  switch (view.kind) {
    case "task":
      page = <TaskPage key={view.id} taskId={view.id} />;
      break;
    case "new":
      page = <NewTaskPage key={`${view.projectId}-${view.scratch}`} initialProject={view.projectId} initialScratch={view.scratch} />;
      break;
    case "overview":
      page = <OverviewPage />;
      break;
    case "git":
      page = <GitPage initialProject={view.projectId} />;
      break;
    case "docs":
      page = <DocsPage initialProject={view.projectId} />;
      break;
    case "team":
      page = <TeamPage />;
      break;
    case "settings":
      page = <SettingsPage />;
      break;
  }

  return (
    <div className="mainwrap">
      <Sidebar />
      <section className="content">
        {engineMessage && <div className="banner warn">{engineMessage}</div>}
        {page}
      </section>
      <ModalHost />
      <div className="toasts">
        {toasts.map((t) => (
          <div key={t.id} className={"toast " + t.level} onClick={() => t.taskId && actions.go({ kind: "task", id: t.taskId })}>
            <div className="toast-t">{t.title}</div>
            {t.body && <div className="toast-b">{t.body}</div>}
          </div>
        ))}
      </div>
    </div>
  );
}
