import { createRoot } from "react-dom/client";
import App from "./App";
import { ErrorBoundary, installGlobalErrorFallback, renderFatalFallback } from "./components/ErrorBoundary";
import { initAppearance } from "./theme";
import { initMacos } from "./macos";
import { installSegMotion } from "./segMotion";
import "./styles.css";
import "./compact.css";
import "./workbench.css";
import "./macos.css";

installGlobalErrorFallback();

try {
  initAppearance();
  initMacos();
  installSegMotion();
  const rootEl = document.getElementById("root");
  if (!rootEl) throw new Error("未找到根节点 #root");
  createRoot(rootEl).render(
    <ErrorBoundary>
      <App />
    </ErrorBoundary>,
  );
} catch (err) {
  console.error("[DevPulse] Fatal startup error:", err);
  renderFatalFallback(err);
}
