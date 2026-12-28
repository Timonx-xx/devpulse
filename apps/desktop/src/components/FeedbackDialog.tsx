import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from "react";
import { openPath, openUrl } from "@tauri-apps/plugin-opener";
import {
  api,
  errText,
  type AppInfo,
  type DiagnosticSnapshot,
  type ExportDiagnosticsResult,
  type PilotEnvCheck,
} from "../api";
import {
  buildFullDiagnosticReport,
  copyTextToClipboard,
  hasSensitiveDiagnosticContent,
  sanitizeDiagnosticText,
} from "../diagnostics";
import {
  buildGitHubIssueUrl,
  DEFAULT_FEEDBACK_REPO,
  type FeedbackContext,
} from "../pilot";
import { activeSpaceOf, toast, toastError, useStore } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Select } from "./Select";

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
  { value: "dispatch", label: "派活 / 执行失败" },
  { value: "bug", label: "界面或功能异常" },
  { value: "collab", label: "Hub / 飞书协作" },
  { value: "onboarding", label: "首装引导卡住" },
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
  const view = useStore((s) => s.view);
  const activeSpace = useStore(activeSpaceOf);

  const initialTaskId = context?.taskId ?? (view.kind === "task" ? view.id : "");
  const [selectedTaskId, setSelectedTaskId] = useState<string>(initialTaskId);
  const [appInfo, setAppInfo] = useState<AppInfo | null>(null);
  const [env, setEnv] = useState<PilotEnvCheck | null>(null);
  const [snapshot, setSnapshot] = useState<DiagnosticSnapshot | null>(null);
  const [loading, setLoading] = useState(true);
  const [exporting, setExporting] = useState(false);
  const [exported, setExported] = useState<ExportDiagnosticsResult | null>(null);

  const [category, setCategory] = useState<NonNullable<FeedbackContext["category"]>>(
    context?.category ??
      (context?.stage === "git" || context?.stage === "agent"
        ? "onboarding"
        : context?.stage === "dispatch"
          ? "dispatch"
          : context?.stage === "team"
            ? "collab"
            : "bug"),
  );
  const [title, setTitle] = useState(context?.title ?? "");
  const [phenomenon, setPhenomenon] = useState(context?.phenomenon ?? context?.hintSummary ?? "");
  const [expected, setExpected] = useState(context?.expected ?? "");
  const [reproSteps, setReproSteps] = useState(context?.reproSteps ?? "");

  const [includeRawErrors, setIncludeRawErrors] = useState(true);
  const [includeTransitions, setIncludeTransitions] = useState(true);
  const [includeLogTail, setIncludeLogTail] = useState(true);
  const [showPreview, setShowPreview] = useState(true);
  const [editedText, setEditedText] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  const refreshDiagnostics = useCallback(
    async (taskIdOverride?: string) => {
      const targetTaskId = (taskIdOverride !== undefined ? taskIdOverride : selectedTaskId).trim();
      setLoading(true);
      try {
        const [info, check, snap] = await Promise.all([
          api.appInfo ? api.appInfo().catch(() => null) : Promise.resolve(null),
          api.pilotEnvCheck ? api.pilotEnvCheck().catch(() => null) : Promise.resolve(null),
          api.collectDiagnosticsSnapshot
            ? api
                .collectDiagnosticsSnapshot({
                  task_id: targetTaskId || null,
                  space_id: activeSpace?.id ?? null,
                  error_raw: context?.errorRaw ?? null,
                  stage: context?.stage ?? null,
                })
                .catch(() => null)
            : Promise.resolve(null),
        ]);
        setAppInfo(info);
        setEnv(check);
        setSnapshot(snap);
      } finally {
        setLoading(false);
      }
    },
    [selectedTaskId, activeSpace?.id, context?.errorRaw, context?.stage],
  );

  useEffect(() => {
    void refreshDiagnostics();
  }, [refreshDiagnostics]);

  const effectiveContext = useMemo<FeedbackContext | undefined>(() => {
    if (!context && !selectedTaskId) return undefined;
    if (selectedTaskId && context?.taskId && selectedTaskId !== context.taskId) {
      return { ...context, taskId: selectedTaskId, sessionId: undefined, turnId: undefined };
    }
    return { ...context, taskId: selectedTaskId || context?.taskId };
  }, [context, selectedTaskId]);

  const report = useMemo(
    () =>
      buildFullDiagnosticReport({
        snapshot,
        appInfo,
        env,
        discoveredAgents,
        hubSpaces,
        projectCount: projects.length,
        localProjectCount: projects.filter((p) => Boolean(p.local_path)).length,
        taskCount: tasks.length,
        context: effectiveContext,
        feedback: {
          category,
          title,
          phenomenon,
          expected,
          reproSteps,
        },
        options: {
          includeRawErrors,
          includeTransitions,
          includeLogTail,
        },
      }),
    [
      snapshot,
      appInfo,
      env,
      discoveredAgents,
      hubSpaces,
      projects,
      tasks.length,
      effectiveContext,
      category,
      title,
      phenomenon,
      expected,
      reproSteps,
      includeRawErrors,
      includeTransitions,
      includeLogTail,
    ],
  );

  const previewValue = editedText !== null ? editedText : report.markdown;
  const dirtySensitive = editedText !== null && hasSensitiveDiagnosticContent(editedText);

  const installedCount = snapshot
    ? snapshot.agents.installed_count
    : discoveredAgents.filter((a) => a.found).length;
  const enabledCount = snapshot
    ? snapshot.agents.enabled_count
    : discoveredAgents.filter((a) => a.enabled).length;

  const gitOk = snapshot ? snapshot.config_check.git_ok : env?.git.ok;
  const gitVer = snapshot ? snapshot.config_check.git_version : env?.git.version;
  const codexCfgStatus = snapshot?.config_check.codex_config_status;
  const hubSummary = useMemo(() => {
    if (!snapshot) return hubSpaces.length > 0 ? `Hub ${hubSpaces.length} 个` : "个人空间";
    if (snapshot.hubs.length === 0) return "个人空间";
    const ok = snapshot.hubs.filter((h) => h.reachable).length;
    const first = snapshot.hubs[0];
    if (snapshot.hubs.length === 1 && first.reachable) {
      return `Hub v${first.version ?? "?"}${first.commit ? ` (${first.commit.slice(0, 7)})` : ""}`;
    }
    return `Hub ${ok}/${snapshot.hubs.length} 在线`;
  }, [snapshot, hubSpaces.length]);

  const feishuSummary = useMemo(() => {
    if (!snapshot) return null;
    const hubBots = snapshot.feishu.hub_bots;
    const pb = snapshot.feishu.personal_bot;
    if (hubBots.some((b) => b.state === "failed" || b.probe_error) || pb.state === "failed") {
      return { text: "飞书连接异常", cls: "s-attention" };
    }
    if (hubBots.some((b) => b.state === "connected") || pb.state === "connected") {
      return { text: "飞书已连接", cls: "s-done" };
    }
    if (hubBots.some((b) => b.enabled) || pb.enabled) {
      return { text: "飞书连接中", cls: "" };
    }
    return { text: "飞书未启用", cls: "" };
  }, [snapshot]);

  const getFinalSanitizedMarkdown = () => sanitizeDiagnosticText(previewValue);

  const copyDiagnostic = async () => {
    const finalMd = getFinalSanitizedMarkdown();
    if (dirtySensitive) {
      setEditedText(finalMd);
    }
    const ok = await copyTextToClipboard(finalMd);
    if (ok) {
      setCopied(true);
      toast(
        "已复制全部脱敏调试信息",
        dirtySensitive
          ? "已自动打码编辑区新增的敏感信息，可直接粘贴到飞书或私聊"
          : "格式为结构化 Markdown，可直接粘贴到飞书或私聊排查",
        "success",
      );
      setTimeout(() => setCopied(false), 2200);
    } else {
      toast("复制失败", "请在下方编辑区全选（Ctrl/⌘+A）后手动复制", "warn");
    }
  };

  const exportBundle = async () => {
    if (exporting) return;
    setExporting(true);
    try {
      const finalMd = getFinalSanitizedMarkdown();
      if (dirtySensitive) {
        setEditedText(finalMd);
      }
      if (api.exportDiagnosticsBundle) {
        const res = await api.exportDiagnosticsBundle({
          task_id: selectedTaskId.trim() || null,
          space_id: activeSpace?.id ?? null,
          error_raw: context?.errorRaw ?? null,
          stage: context?.stage ?? null,
          feedback: {
            category,
            title: title.trim() || null,
            phenomenon: phenomenon.trim() || null,
            expected: expected.trim() || null,
            repro_steps: reproSteps.trim() || null,
          },
          markdown: finalMd,
          format: "json",
          save_with_dialog: true,
        });
        setExported(res);
        toast("诊断包已导出", res.path, "success");
      } else if (api.exportDiagnostics) {
        const path = await api.exportDiagnostics();
        setExported({ path, dir: path.replace(/[/\\][^/\\]+$/, ""), bytes: finalMd.length, format: "json" });
        toast("诊断包已导出", path, "success");
      }
    } catch (e) {
      const msg = errText(e);
      if (msg.includes("已取消")) return;
      toastError(e, "导出诊断包失败");
    } finally {
      setExporting(false);
    }
  };

  const openGitHubIssue = async () => {
    const finalMd = getFinalSanitizedMarkdown();
    const issueReport = {
      versionLabel: report.versionLabel,
      osArchLabel: report.osArchLabel,
      markdown: finalMd,
      compactBody: report.compactBody,
    };
    const { url, truncated } = buildGitHubIssueUrl(issueReport, {
      repo: DEFAULT_FEEDBACK_REPO,
      title: title.trim() || undefined,
      category,
    });
    if (truncated) {
      await copyTextToClipboard(finalMd);
    }
    try {
      await openUrl(url);
      toast(
        "已打开 GitHub Issue 页面",
        truncated
          ? "诊断内容较长，已预填摘要并将完整调试信息复制到剪贴板"
          : "已自动预填版本与脱敏调试信息",
        "success",
      );
    } catch (e) {
      await copyTextToClipboard(finalMd);
      toastError(e, "未能自动打开浏览器，已复制全部调试信息到剪贴板");
    }
  };

  const recentTasks = useMemo(
    () => [...tasks].sort((a, b) => b.last_activity_at - a.last_activity_at).slice(0, 15),
    [tasks],
  );

  return (
    <Dialog
      title="反馈与环境诊断"
      wide
      onClose={onClose}
      actions={
        <>
          <button type="button" className="btn" onClick={onClose}>关闭</button>
          <button type="button" className="btn" disabled={loading} onClick={openGitHubIssue}>
            <Icon name="external" size={14} />打开 GitHub Issue
          </button>
          <button type="button" className="btn" disabled={loading || exporting} onClick={exportBundle}>
            <Icon name="file" size={14} />
            {exporting ? "导出中…" : "导出诊断包文件"}
          </button>
          <button type="button" className="btn primary" disabled={loading} onClick={copyDiagnostic}>
            <Icon name={copied ? "check" : "copy"} size={14} />
            {copied ? "已复制诊断信息" : "一键复制诊断信息"}
          </button>
        </>
      }
    >
      <div className="fb-body">
        <div className="fb-safe-note">
          <Icon name="shield" size={14} />
          <span>
            自动脱敏保护：密钥、令牌、JWT、路径用户名、内网 IP/域名、代码与对话内容均已打码；复制或导出前可在下方预览并自由编辑。
          </span>
        </div>

        <div className="fb-chips" aria-label="环境与连接诊断摘要">
          <span className="pill">
            版本 {report.versionLabel}
            {report.commitLabel !== "unknown" && !report.versionLabel.includes(report.commitLabel)
              ? ` (${report.commitLabel})`
              : ""}
          </span>
          <span className="pill">{report.osArchLabel}</span>
          <span className={"pill " + (gitOk ? "s-done" : gitOk === false ? "s-attention" : "")}>
            {loading && gitOk === undefined
              ? "Git 检测中…"
              : gitOk
                ? `Git ${gitVer ?? "正常"}`
                : "Git 未就绪"}
          </span>
          {codexCfgStatus && codexCfgStatus !== "ok" && codexCfgStatus !== "missing" && (
            <span className="pill s-attention">Codex 配置异常</span>
          )}
          <span className="pill">Agent {installedCount} 装 / {enabledCount} 启</span>
          <span className={"pill " + (snapshot?.hubs.some((h) => !h.reachable) ? "s-attention" : "")}>
            {hubSummary}
          </span>
          {feishuSummary && <span className={"pill " + feishuSummary.cls}>{feishuSummary.text}</span>}
          <button
            type="button"
            className="link small"
            disabled={loading}
            onClick={() => void refreshDiagnostics()}
          >
            {loading ? "采集中…" : "重新采集"}
          </button>
        </div>

        <div className="fb-top-row">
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

          {recentTasks.length > 0 && (
            <label className="field fb-task-pick">
              <span>关联任务上下文</span>
              <Select
                label="关联任务上下文"
                block
                className="form-sel"
                value={selectedTaskId}
                onChange={(next) => {
                  setSelectedTaskId(next);
                  void refreshDiagnostics(next);
                }}
                options={[
                  { value: "", label: "自动选取最近活跃任务" },
                  ...recentTasks.map((t) => ({
                    value: t.id,
                    label: `${t.title.slice(0, 32)} (${t.id.slice(0, 8)} · ${t.status})`,
                  })),
                ]}
              />
            </label>
          )}
        </div>

        <label className="field fb-field">
          <span>一句话标题（选填）</span>
          <input
            className="input"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="例如：飞书认领任务后 Codex 启动超时无输出"
          />
        </label>

        <div className="fb-grid-2">
          <label className="field fb-field">
            <span>现象（发生了什么）</span>
            <textarea
              className="input"
              rows={2}
              value={phenomenon}
              onChange={(e) => setPhenomenon(e.target.value)}
              placeholder="例如：点击派活后一直卡在启动中，约 45 秒后提示超时"
            />
          </label>
          <label className="field fb-field">
            <span>期望结果（本来应该怎样）</span>
            <textarea
              className="input"
              rows={2}
              value={expected}
              onChange={(e) => setExpected(e.target.value)}
              placeholder="例如：正常启动 Agent 并开始流式输出分析结果"
            />
          </label>
        </div>

        <label className="field fb-field">
          <span>复现步骤（选填）</span>
          <textarea
            className="input"
            rows={2}
            value={reproSteps}
            onChange={(e) => setReproSteps(e.target.value)}
            placeholder={"1. 进入项目并选择 Codex\n2. 输入问题点击发送\n3. 观察报错提示"}
          />
        </label>

        <div className="fb-preview-head">
          <div className="fb-preview-title">
            <span className="fb-lbl">调试信息预览（可直接编辑，适合贴飞书 / 私聊）</span>
            {editedText !== null && (
              <>
                <span className="pill">已手动编辑</span>
                <button
                  type="button"
                  className="link small"
                  onClick={() => setEditedText(null)}
                >
                  恢复自动生成
                </button>
              </>
            )}
            {dirtySensitive && (
              <>
                <span className="pill s-attention">含疑似敏感信息</span>
                <button
                  type="button"
                  className="link small"
                  onClick={() => setEditedText(sanitizeDiagnosticText(previewValue))}
                >
                  立即脱敏
                </button>
              </>
            )}
          </div>
          <div className="fb-preview-opts">
            <label className="fb-chk">
              <input
                type="checkbox"
                checked={includeRawErrors}
                onChange={(e) => setIncludeRawErrors(e.target.checked)}
              />
              原始报错
            </label>
            <label className="fb-chk">
              <input
                type="checkbox"
                checked={includeTransitions}
                onChange={(e) => setIncludeTransitions(e.target.checked)}
              />
              状态流转
            </label>
            <label className="fb-chk">
              <input
                type="checkbox"
                checked={includeLogTail}
                onChange={(e) => setIncludeLogTail(e.target.checked)}
              />
              日志尾部
            </label>
            <button
              type="button"
              className="link small"
              aria-expanded={showPreview}
              onClick={() => setShowPreview((v) => !v)}
            >
              {showPreview ? "收起预览" : "展开预览"}
            </button>
          </div>
        </div>

        {showPreview && (
          <textarea
            className="input fb-editor"
            rows={12}
            aria-label="诊断信息预览与编辑"
            value={previewValue}
            onChange={(e) => setEditedText(e.target.value)}
          />
        )}

        {exported && (
          <div className="fb-exported" role="status">
            <Icon name="checkCircle" size={14} />
            <span className="fb-exported-path" title={exported.path}>
              已导出诊断包：<code>{exported.path}</code>
            </span>
            {exported.dir && (
              <button
                type="button"
                className="link small"
                onClick={() => openPath(exported.dir).catch((e) => toastError(e, "无法打开目录"))}
              >
                打开所在目录
              </button>
            )}
          </div>
        )}
      </div>
    </Dialog>
  );
}
