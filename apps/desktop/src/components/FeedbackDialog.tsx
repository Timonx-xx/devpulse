import { useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, type AppInfo, type PilotEnvCheck } from "../api";
import {
  buildDiagnosticReport,
  buildGitHubIssueUrl,
  DEFAULT_FEEDBACK_REPO,
  type FeedbackContext,
} from "../pilot";
import { toast, toastError, useStore } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";

interface FeedbackRequest {
  id: number;
  context?: FeedbackContext;
}

let currentReq: FeedbackRequest | null = null;
let reqSeq = 1;
const subs = new Set<() => void>();
const emit = () => subs.forEach((fn) => fn());

export function openFeedbackDialog(context?: FeedbackContext) {
  currentReq = { id: reqSeq++, context };
  emit();
}

export function closeFeedbackDialog() {
  if (!currentReq) return;
  currentReq = null;
  emit();
}

export function FeedbackHost() {
  const req = useSyncExternalStore(
    (cb) => {
      subs.add(cb);
      return () => subs.delete(cb);
    },
    () => currentReq,
  );
  if (!req) return null;
  return <FeedbackDialog key={req.id} context={req.context} onClose={closeFeedbackDialog} />;
}

const CATEGORY_OPTIONS: { value: NonNullable<FeedbackContext["category"]>; label: string }[] = [
  { value: "onboarding", label: "首装引导卡住" },
  { value: "dispatch", label: "派活 / 执行失败" },
  { value: "bug", label: "界面或功能异常" },
  { value: "suggestion", label: "使用建议" },
];

export function FeedbackDialog({
  context,
  onClose,
}: {
  context?: FeedbackContext;
  onClose: () => void;
}) {
  const discoveredAgents = useStore((s) => s.discoveredAgents);
  const hubSpaces = useStore((s) => s.hubSpaces);
  const projects = useStore((s) => s.projects);
  const tasks = useStore((s) => s.tasks);

  const [appInfo, setAppInfo] = useState<AppInfo | null>(null);
  const [env, setEnv] = useState<PilotEnvCheck | null>(null);
  const [loading, setLoading] = useState(true);
  const [category, setCategory] = useState<NonNullable<FeedbackContext["category"]>>(
    context?.category ?? (context?.stage === "git" || context?.stage === "agent" ? "onboarding" : context?.stage === "dispatch" ? "dispatch" : "bug"),
  );
  const [title, setTitle] = useState(context?.title ?? "");
  const [summary, setSummary] = useState(context?.hintSummary ?? "");
  const [showRaw, setShowRaw] = useState(false);
  const [copied, setCopied] = useState(false);

  const refreshEnv = async () => {
    setLoading(true);
    try {
      const [info, check] = await Promise.all([
        api.appInfo().catch(() => null),
        api.pilotEnvCheck().catch(() => null),
      ]);
      setAppInfo(info);
      setEnv(check);
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void refreshEnv();
  }, []);

  const report = useMemo(
    () =>
      buildDiagnosticReport({
        appInfo,
        env,
        discoveredAgents,
        hubSpaces,
        projectCount: projects.length,
        localProjectCount: projects.filter((p) => Boolean(p.local_path)).length,
        taskCount: tasks.length,
        issueCategory: category,
        issueSummary: summary,
        lastErrorRaw: context?.errorRaw ?? null,
        lastErrorStage: context?.stage ?? null,
      }),
    [appInfo, env, discoveredAgents, hubSpaces, projects, tasks.length, category, summary, context?.errorRaw, context?.stage],
  );

  const installedCount = discoveredAgents.filter((a) => a.found).length;
  const enabledCount = discoveredAgents.filter((a) => a.enabled).length;

  const copyDiagnostic = async () => {
    try {
      await navigator.clipboard.writeText(report.markdown);
      setCopied(true);
      toast("已复制脱敏诊断信息", "可直接发给群里排查，或粘贴到 GitHub Issue", "success");
      setTimeout(() => setCopied(false), 2200);
    } catch {
      toast("复制失败", "请展开下方诊断预览后手动选中复制", "warn");
    }
  };

  const openGitHubIssue = async () => {
    const { url, truncated } = buildGitHubIssueUrl(report, {
      repo: DEFAULT_FEEDBACK_REPO,
      title: title.trim() || undefined,
      category,
    });
    if (truncated) {
      await navigator.clipboard?.writeText(report.markdown).catch(() => {});
    }
    try {
      await openUrl(url);
      toast(
        "已打开 GitHub Issue 页面",
        truncated
          ? "已预填基础环境，完整诊断文本也已顺手复制到剪贴板"
          : "已自动预填版本与脱敏环境信息",
        "success",
      );
    } catch (e) {
      await navigator.clipboard?.writeText(report.markdown).catch(() => {});
      toastError(e, "未能自动打开浏览器，已复制诊断信息到剪贴板");
    }
  };

  return (
    <Dialog
      title="反馈与环境诊断"
      onClose={onClose}
      actions={
        <>
          <button type="button" className="btn" onClick={onClose}>关闭</button>
          <button type="button" className="btn" disabled={loading} onClick={copyDiagnostic}>
            <Icon name={copied ? "check" : "copy"} size={14} />
            {copied ? "已复制诊断信息" : "一键复制诊断信息"}
          </button>
          <button type="button" className="btn primary" disabled={loading} onClick={openGitHubIssue}>
            <Icon name="external" size={14} />打开 GitHub Issue
          </button>
        </>
      }
    >
      <div className="fb-body">
        <div className="fb-safe-note">
          <Icon name="shield" size={14} />
          <span>诊断信息已自动脱敏：不含本机路径用户名、项目名、源码、对话、密钥凭据或内网地址。</span>
        </div>

        <div className="fb-chips" aria-label="环境体检摘要">
          <span className="pill">版本 {report.versionLabel}</span>
          <span className="pill">{report.osArchLabel}</span>
          <span className={"pill " + (env?.git.ok ? "s-done" : env ? "s-attention" : "")}>
            {loading && !env
              ? "Git 检测中…"
              : env?.git.ok
                ? `Git ${env.git.version ?? "正常"}`
                : "Git 未就绪"}
          </span>
          <span className="pill">Agent {installedCount} 装 / {enabledCount} 启</span>
          <button
            type="button"
            className="link small"
            disabled={loading}
            onClick={() => void refreshEnv()}
          >
            {loading ? "采集中…" : "重新采集"}
          </button>
        </div>

        <div className="fb-cat">
          <span className="fb-lbl">问题类型</span>
          <div className="seg" role="tablist" aria-label="反馈类型">
            {CATEGORY_OPTIONS.map((opt) => (
              <button
                key={opt.value}
                type="button"
                role="tab"
                aria-selected={category === opt.value}
                className={category === opt.value ? "on" : ""}
                onClick={() => setCategory(opt.value)}
              >
                {opt.label}
              </button>
            ))}
          </div>
        </div>

        <label className="field fb-field">
          <span>一句话标题（选填，打开 Issue 时自动预填）</span>
          <input
            className="input"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="例如：Windows 首装扫描不到已安装的 codex"
          />
        </label>

        <label className="field fb-field">
          <span>现象与操作步骤（选填）</span>
          <textarea
            className="input"
            rows={3}
            value={summary}
            onChange={(e) => setSummary(e.target.value)}
            placeholder="例如：点击哪一步后出现什么提示、期望结果是什么"
          />
        </label>

        <div className="fb-preview-head">
          <span className="muted small">以下内容将随复制或 GitHub Issue 一并附上：</span>
          <button
            type="button"
            className="link small"
            aria-expanded={showRaw}
            onClick={() => setShowRaw((v) => !v)}
          >
            {showRaw ? "收起诊断预览" : "预览完整诊断信息"}
          </button>
        </div>
        {showRaw && <pre className="out fb-pre">{report.markdown}</pre>}
      </div>
    </Dialog>
  );
}
