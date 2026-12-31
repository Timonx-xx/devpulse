import { createRoot } from "react-dom/client";

const isWidgetWindow =
  typeof window !== "undefined" &&
  new URLSearchParams(window.location.search).get("window") === "widget";

if (isWidgetWindow) {
  // 桌面小组件独立轻量入口：跳过主工作台巨型样式与业务逻辑，零闪烁透明启动
  document.documentElement.classList.add("widget-window");
  document.documentElement.style.background = "transparent";
  document.body.style.background = "transparent";
  void import("./widget/WidgetApp").then(({ WidgetApp }) => {
    const rootEl = document.getElementById("root");
    if (!rootEl) return;
    createRoot(rootEl).render(<WidgetApp />);
  });
} else {
  void Promise.all([
    import("./App"),
    import("./components/ErrorBoundary"),
    import("./theme"),
    import("./macos"),
    import("./segMotion"),
    import("./styles.css"),
    import("./compact.css"),
    import("./workbench.css"),
    import("./macos.css"),
  ])
    .then(([appMod, errMod, themeMod, macosMod, segMod]) => {
      errMod.installGlobalErrorFallback();
      try {
        themeMod.initAppearance();
        macosMod.initMacos();
        segMod.installSegMotion();
        const rootEl = document.getElementById("root");
        if (!rootEl) throw new Error("未找到根节点 #root");
        const App = appMod.default;
        const ErrorBoundary = errMod.ErrorBoundary;
        createRoot(rootEl).render(
          <ErrorBoundary>
            <App />
          </ErrorBoundary>,
        );
      } catch (err) {
        console.error("[Miaomo] Fatal startup error:", err);
        errMod.renderFatalFallback(err);
      }
    })
    .catch((err) => {
      console.error("[Miaomo] Fatal bootstrap error:", err);
    });
}
