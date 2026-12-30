import { useEffect, useState } from "react";
import { api, errText, type TaskDetail, type TaskReport } from "../api";
import { copyTextToClipboard } from "../diagnostics";
import { buildMarkdown, EXPORT_DEFAULT, type ExportParts } from "../exportTask";
import { getState, toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { customDialog } from "./Modals";

const PARTS: [keyof ExportParts, string][] = [["conclusion", "需求与结论"], ["changes", "改动"], ["tests", "测试"], ["commands", "命令日志"]];

/** 从任务页「更多」菜单与 ⌘K 打开。 */
export async function exportTaskFlow(taskId: string) {
  try {
    const detail = await api.taskDetail(taskId);
    const report = await api.taskReport(taskId).catch(() => null);
    const project = getState().projects.find((p) => p.id === detail.task.project_id || p.merged_ids?.includes(detail.task.project_id ?? ""));
    await customDialog<void>((done) => <ExportDialog detail={detail} report={report} projectName={project?.name ?? (detail.task.scratch ? "临时会话" : "独立任务")} projectPath={project?.local_path ?? null} onClose={() => done()} />);
  } catch (e) {
    toastError(e, "无法导出会话");
  }
}

/** 预览就是最终内容：复制与保存用的是同一段已脱敏文本。 */
export function ExportDialog({ detail, report, projectName, projectPath, onClose }: {
  detail: TaskDetail; report: TaskReport | null; projectName: string; projectPath: string | null; onClose: () => void;
}) {
  const [parts, setParts] = useState(EXPORT_DEFAULT);
  const [out, setOut] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const none = !Object.values(parts).some(Boolean);
  useEffect(() => {
    setOut(null); setError(null);
    if (none) return;
    let on = true;
    api.exportPreview(buildMarkdown(detail, report, projectName, parts), detail.sessions.at(-1)?.cwd ?? null, projectPath)
      .then((t) => { if (on) setOut(t); }, (e) => { if (on) setError(errText(e)); });
    return () => { on = false; };
  }, [detail, report, projectName, projectPath, parts, none]);

  const copy = async () => {
    if (await copyTextToClipboard(out!)) { toast("已复制 Markdown", undefined, "success"); onClose(); } else toastError("复制失败");
  };
  const save = async () => {
    setBusy(true);
    try {
      const file = await api.exportSave(detail.task.title, out!);
      if (file) { toast("已保存", file, "success"); onClose(); }
    } catch (e) { toastError(e, "保存失败"); } finally { setBusy(false); }
  };
  return (
    <Dialog title="导出为 Markdown" onClose={onClose} actions={<>
      <button type="button" className="btn" disabled={!out || busy} onClick={() => void copy()}>复制</button>
      <button type="button" className="btn primary" disabled={!out || busy} onClick={() => void save()}>保存…</button>
    </>}>
      <div className="ex-parts" role="group" aria-label="导出内容">
        {PARTS.map(([k, label]) => <label key={k}><input type="checkbox" checked={parts[k]} onChange={(e) => setParts({ ...parts, [k]: e.target.checked })} />{label}</label>)}
      </div>
      {error ? <div className="banner bad" role="alert">{error}</div>
        : <pre className="ex-preview" tabIndex={0} aria-label="导出预览" aria-busy={!none && out === null}>{none ? "至少选择一项内容" : out ?? "正在生成…"}</pre>}
      <p className="scan-note">预览就是导出的全部内容。已去掉可识别的凭据与本机路径，分享前仍请自行检查一遍。</p>
    </Dialog>
  );
}
