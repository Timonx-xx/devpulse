import { Component, type CSSProperties, type ErrorInfo, type ReactNode } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import {
  copyTextToClipboard,
  osDisplayLabel,
  readCachedBootAppMeta,
  recordClientDiagnosticEvent,
  sanitizeDiagnosticText,
} from "../diagnostics";
import { DEFAULT_FEEDBACK_REPO } from "../pilot";

interface ErrorDetails {
  title: string;
  message: string;
  stack: string;
}

function buildSanitizedCrashMarkdown(details: ErrorDetails): string {
  const meta = readCachedBootAppMeta();
  const ver = meta
    ? `\`${meta.build_tag || meta.version}\` / \`${meta.build_commit || "unknown"}\``
    : "`unknown`";
  const os = meta ? osDisplayLabel(meta.os, meta.arch) : (navigator.platform || "未知系统");
  const cleanMsg = sanitizeDiagnosticText(details.message);
  const cleanStack = sanitizeDiagnosticText(details.stack).slice(0, 2000);
  return [
    "## DevPulse 崩溃诊断反馈（已自动脱敏）",
    "",
    `- **App 版本 / 提交号**：${ver}`,
    `- **操作系统**：${os}`,
    `- **触发阶段**：前端启动 / 渲染兜底保护`,
    "",
    "### 错误摘要",
    cleanMsg || "未知渲染异常",
    "",
    "### 脱敏调用栈",
    "```text",
    cleanStack || "（无调用栈）",
    "```",
  ].join("\n");
}

function crashIssueUrl(details: ErrorDetails): string {
  const cleanMsg = sanitizeDiagnosticText(details.message).slice(0, 120);
  const body = buildSanitizedCrashMarkdown(details).slice(0, 2400);
  const params = new URLSearchParams({
    title: `[崩溃反馈] ${cleanMsg || "启动或渲染异常"}`,
    labels: "bug",
    body,
  });
  return `https://github.com/${DEFAULT_FEEDBACK_REPO}/issues/new?${params.toString()}`;
}

async function openExternalIssue(details: ErrorDetails) {
  const url = crashIssueUrl(details);
  try {
    await openUrl(url);
  } catch {
    window.open(url, "_blank", "noopener,noreferrer");
  }
}

const UI_RESET_KEYS = [
  "dp.activeSpaceId",
  "dp.lastProject",
  "dp.docsProject",
  "dp.sideWidth",
  "dp.sideCollapsed",
  "dp.convWidth",
  "dp.infoWidth",
  "dp.changesWidth",
  "dp.gitSideWidth",
  "dp.setNavWidth",
  "dp.kbNavWidth",
  "dp.kbQaWidth",
  "dp.feishuNavWidth",
  "dp.lastAgent",
];

function formatError(err: unknown, componentStack?: string | null): ErrorDetails {
  const title = "DevPulse 启动或界面渲染异常";
  let message = "未知错误";
  let stack = "";
  if (err instanceof Error) {
    message = err.message || err.name || message;
    stack = err.stack || "";
  } else if (typeof err === "string") {
    message = err;
  } else if (err && typeof err === "object") {
    const rec = err as Record<string, unknown>;
    if (typeof rec.message === "string") message = rec.message;
    else {
      try {
        message = JSON.stringify(err);
      } catch {
        message = String(err);
      }
    }
    if (typeof rec.stack === "string") stack = rec.stack;
  }
  const extra = componentStack?.trim() ? `\n\nComponent Stack:${componentStack}` : "";
  return {
    title,
    message,
    stack: `${message}${stack && !stack.includes(message) ? `\n${stack}` : stack ? `\n${stack}` : ""}${extra}`.trim(),
  };
}

function resetUiPreferences() {
  try {
    for (const k of UI_RESET_KEYS) localStorage.removeItem(k);
  } catch {
    /* 忽略受限存储异常 */
  }
}

const STYLES: Record<string, CSSProperties> = {
  wrap: {
    minHeight: "100vh",
    width: "100%",
    display: "flex",
    alignItems: "center",
    justifyContent: "center",
    padding: "28px",
    boxSizing: "border-box",
    background: "var(--bg-canvas, Canvas)",
    color: "var(--text-primary, CanvasText)",
    fontFamily: "var(--font, -apple-system, BlinkMacSystemFont, 'Segoe UI', 'PingFang SC', 'Microsoft YaHei', sans-serif)",
  },
  card: {
    width: "100%",
    maxWidth: "640px",
    background: "var(--bg-surface, Canvas)",
    border: "1px solid var(--border-default, GrayText)",
    borderRadius: "14px",
    padding: "24px 26px",
    boxShadow: "var(--shadow-dialog, none)",
  },
  badge: {
    display: "inline-block",
    fontSize: "12px",
    fontWeight: 600,
    padding: "2px 8px",
    borderRadius: "999px",
    background: "var(--danger-subtle, transparent)",
    border: "1px solid var(--danger-border, currentColor)",
    color: "var(--danger-text, CanvasText)",
    marginBottom: "10px",
  },
  h1: {
    margin: "0 0 8px",
    fontSize: "19px",
    fontWeight: 600,
    lineHeight: 1.35,
  },
  desc: {
    margin: "0 0 16px",
    fontSize: "13.5px",
    lineHeight: 1.6,
    color: "var(--text-secondary, GrayText)",
  },
  msg: {
    margin: "0 0 14px",
    padding: "10px 12px",
    borderRadius: "8px",
    background: "var(--danger-subtle, transparent)",
    border: "1px solid var(--danger-border, currentColor)",
    color: "var(--danger-text, CanvasText)",
    fontSize: "13px",
    wordBreak: "break-word",
  },
  pre: {
    margin: "0 0 18px",
    padding: "12px",
    maxHeight: "220px",
    overflow: "auto",
    borderRadius: "8px",
    background: "var(--bg-editor, Canvas)",
    border: "1px solid var(--border-default, GrayText)",
    fontSize: "11.5px",
    lineHeight: 1.5,
    whiteSpace: "pre-wrap",
    wordBreak: "break-word",
    color: "var(--text-secondary, CanvasText)",
    fontFamily: "var(--mono, ui-monospace, SFMono-Regular, Menlo, Consolas, monospace)",
  },
  actions: {
    display: "flex",
    flexWrap: "wrap",
    gap: "10px",
    alignItems: "center",
  },
  btnPrimary: {
    padding: "8px 14px",
    borderRadius: "8px",
    border: "none",
    background: "var(--accent, Highlight)",
    color: "var(--text-on-solid, HighlightText)",
    fontSize: "13px",
    fontWeight: 500,
    cursor: "pointer",
  },
  btn: {
    padding: "8px 14px",
    borderRadius: "8px",
    border: "1px solid var(--border-default, ButtonBorder)",
    background: "var(--bg-btn, ButtonFace)",
    color: "var(--text-primary, ButtonText)",
    fontSize: "13px",
    fontWeight: 500,
    cursor: "pointer",
  },
  copied: {
    fontSize: "12px",
    color: "var(--success-text, CanvasText)",
  },
};

interface State {
  error: ErrorDetails | null;
  copied: boolean;
}

export class ErrorBoundary extends Component<{ children: ReactNode }, State> {
  state: State = { error: null, copied: false };

  static getDerivedStateFromError(error: unknown): Partial<State> {
    return { error: formatError(error), copied: false };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    console.error("[DevPulse] React render crash:", error, info.componentStack);
    const formatted = formatError(error, info.componentStack);
    recordClientDiagnosticEvent("error", "react_crash", formatted.stack.slice(0, 600));
    this.setState({ error: formatted });
  }

  private copy = () => {
    if (!this.state.error) return;
    const text = buildSanitizedCrashMarkdown(this.state.error);
    void copyTextToClipboard(text).then((ok) => {
      if (ok) {
        this.setState({ copied: true });
        setTimeout(() => this.setState({ copied: false }), 2500);
      }
    });
  };

  render() {
    if (!this.state.error) return this.props.children;
    const { title, message, stack } = this.state.error;
    const cleanMsg = sanitizeDiagnosticText(message);
    const cleanStack = sanitizeDiagnosticText(stack);
    return (
      <div style={STYLES.wrap} role="alert">
        <div style={STYLES.card}>
          <span style={STYLES.badge}>启动兜底保护</span>
          <h1 style={STYLES.h1}>{title}</h1>
          <p style={STYLES.desc}>
            界面渲染发生未捕获异常，已阻止黑屏退出。你的本地数据库与项目代码均完好无损，可尝试重新加载或重置界面缓存状态。
          </p>
          <div style={STYLES.msg}>{cleanMsg}</div>
          {cleanStack && <pre style={STYLES.pre}>{cleanStack}</pre>}
          <div style={STYLES.actions}>
            <button type="button" style={STYLES.btnPrimary} onClick={() => window.location.reload()}>
              重新加载界面
            </button>
            <button
              type="button"
              style={STYLES.btn}
              onClick={() => {
                resetUiPreferences();
                window.location.reload();
              }}
            >
              重置界面状态并重试
            </button>
            <button type="button" style={STYLES.btn} onClick={this.copy}>
              复制脱敏诊断信息
            </button>
            <button
              type="button"
              style={STYLES.btn}
              onClick={() => void openExternalIssue(this.state.error!)}
            >
              提交 GitHub 反馈
            </button>
            {this.state.copied && <span style={STYLES.copied}>已复制脱敏诊断信息到剪贴板</span>}
          </div>
        </div>
      </div>
    );
  }
}

let fatalRendered = false;

/**
 * 在 React 挂载前或根组件完全卸载导致空白/黑屏时，直接渲染静态 DOM 兜底页，确保绝不出现纯黑屏。
 */
export function renderFatalFallback(err: unknown) {
  if (fatalRendered) return;
  fatalRendered = true;
  const root = document.getElementById("root") ?? document.body;
  if (!root) return;
  const details = formatError(err);
  recordClientDiagnosticEvent("error", "fatal_startup", details.stack.slice(0, 600));
  const cleanMsg = sanitizeDiagnosticText(details.message);
  const cleanStack = sanitizeDiagnosticText(details.stack);

  root.innerHTML = "";
  const wrap = document.createElement("div");
  Object.assign(wrap.style, STYLES.wrap);
  wrap.setAttribute("role", "alert");

  const card = document.createElement("div");
  Object.assign(card.style, STYLES.card);

  const badge = document.createElement("span");
  Object.assign(badge.style, STYLES.badge);
  badge.textContent = "启动兜底保护";

  const h1 = document.createElement("h1");
  Object.assign(h1.style, STYLES.h1);
  h1.textContent = details.title;

  const desc = document.createElement("p");
  Object.assign(desc.style, STYLES.desc);
  desc.textContent = "应用启动阶段发生未捕获异常，已阻止黑屏。本地数据库与项目代码不受影响，可点击下方按钮重试或复制脱敏诊断信息反馈排查。";

  const msg = document.createElement("div");
  Object.assign(msg.style, STYLES.msg);
  msg.textContent = cleanMsg;

  const pre = document.createElement("pre");
  Object.assign(pre.style, STYLES.pre);
  pre.textContent = cleanStack;

  const actions = document.createElement("div");
  Object.assign(actions.style, STYLES.actions);

  const reloadBtn = document.createElement("button");
  reloadBtn.type = "button";
  Object.assign(reloadBtn.style, STYLES.btnPrimary);
  reloadBtn.textContent = "重新加载界面";
  reloadBtn.onclick = () => window.location.reload();

  const resetBtn = document.createElement("button");
  resetBtn.type = "button";
  Object.assign(resetBtn.style, STYLES.btn);
  resetBtn.textContent = "重置界面状态并重试";
  resetBtn.onclick = () => {
    resetUiPreferences();
    window.location.reload();
  };

  const copyBtn = document.createElement("button");
  copyBtn.type = "button";
  Object.assign(copyBtn.style, STYLES.btn);
  copyBtn.textContent = "复制脱敏诊断信息";
  copyBtn.onclick = () => {
    void copyTextToClipboard(buildSanitizedCrashMarkdown(details)).then((ok) => {
      if (ok) {
        copyBtn.textContent = "已复制";
        setTimeout(() => { copyBtn.textContent = "复制脱敏诊断信息"; }, 2000);
      }
    });
  };

  const issueBtn = document.createElement("button");
  issueBtn.type = "button";
  Object.assign(issueBtn.style, STYLES.btn);
  issueBtn.textContent = "提交 GitHub 反馈";
  issueBtn.onclick = () => {
    void openExternalIssue(details);
  };

  actions.append(reloadBtn, resetBtn, copyBtn, issueBtn);
  card.append(badge, h1, desc, msg, pre, actions);
  wrap.append(card);
  root.append(wrap);
}

/** 监听全局启动异常：若此时 #root 为空，立即展示启动兜底页。 */
export function installGlobalErrorFallback() {
  const isBlank = () => {
    const root = document.getElementById("root");
    return !root || root.childElementCount === 0;
  };
  window.addEventListener("error", (ev) => {
    if (isBlank()) {
      renderFatalFallback(ev.error ?? ev.message ?? "启动脚本执行错误");
    }
  });
  window.addEventListener("unhandledrejection", (ev) => {
    if (isBlank()) {
      renderFatalFallback(ev.reason ?? "启动异步初始化失败");
    }
  });
}
