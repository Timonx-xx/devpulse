import { createRoot } from "react-dom/client";
import App from "./App";
import { ErrorBoundary, installGlobalErrorFallback, renderFatalFallback } from "./components/ErrorBoundary";
import { initAppearance } from "./theme";
import "./styles.css";

installGlobalErrorFallback();

try {
  initAppearance();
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
