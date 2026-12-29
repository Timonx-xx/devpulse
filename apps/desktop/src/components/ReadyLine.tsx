import { useEffect, useState } from "react";
import { api } from "../api";
import { isMacUi } from "../macos";
import { Icon } from "./Icon";

/** 新任务页就绪行：在哪个目录、哪个分支、Agent 能不能用。任务总在本机执行，不写设备名。 */
export function ReadyLine({
  projectId,
  localPath,
  scratch,
  agentName,
  ready,
  note,
  onBind,
  onOpenDocs,
}: {
  projectId: string | null;
  localPath: string | null;
  scratch: boolean;
  agentName: string;
  /** null 表示还没有结论，此时显示 note */
  ready: boolean | null;
  note?: string;
  onBind: () => void;
  onOpenDocs?: () => void;
}) {
  const [branch, setBranch] = useState<string | null>(null);
  useEffect(() => {
    setBranch(null);
    if (scratch || !projectId || !localPath) return;
    let live = true;
    const load = () =>
      void api.gitCurrentBranch(`project:${projectId}`).then(
        (b) => { if (live) setBranch(b); },
        () => { if (live) setBranch(null); },
      );
    load();
    window.addEventListener("focus", load);   // 在外部切换分支后回到窗口即更新
    return () => {
      live = false;
      window.removeEventListener("focus", load);
    };
  }, [projectId, localPath, scratch]);

  // 路径过长时截断前段，末级目录名始终可见
  const cut = localPath ? Math.max(localPath.replace(/[\\/]+$/, "").lastIndexOf("/"), localPath.replace(/[\\/]+$/, "").lastIndexOf("\\")) : -1;
  return (
    <div className="nt-mach">
      {scratch ? (
        <span className="nt-seg"><Icon name="folder" size={14} />临时目录</span>
      ) : localPath ? (
        <>
          <span className="nt-seg nt-path" title={localPath}>
            <Icon name="folder" size={14} />
            <span className="nt-path-h">{localPath.slice(0, Math.max(cut, 0))}</span>
            <span className="nt-path-t">{localPath.slice(Math.max(cut, 0))}</span>
          </span>
          {branch && <span className="nt-seg nt-branch" title={`当前分支：${branch}`}><Icon name="branch" size={14} /><span>{branch}</span></span>}
        </>
      ) : projectId ? (
        <span className="nt-seg nt-unbound" data-testid="nt-unbound-inline">
          <Icon name="folder" size={14} />
          <span>未绑定本地目录（仅分析与问答）</span>
          <button type="button" className="link" title="修改代码或查看差异时需要" onClick={onBind}>绑定目录…</button>
          {onOpenDocs && (
            <>
              <span className="nt-sep" aria-hidden="true">·</span>
              <button type="button" className="link" onClick={onOpenDocs}>共享知识库</button>
            </>
          )}
        </span>
      ) : null}
      {/* macOS：选没选 Agent 看输入框左下角即可，这里只在选中后出问题时提示 */}
      {isMacUi() && (ready || agentName.startsWith("未选择")) ? null : ready !== null ? (
        <span className="nt-seg">
          <i className={"nt-dot" + (ready ? "" : " off")} />
          {!ready && agentName.startsWith("未选择") ? agentName : `${agentName} ${ready ? "已就绪" : "未就绪"}`}
        </span>
      ) : note && <span className="nt-seg"><i className="nt-dot wait" />{agentName} {note}</span>}
    </div>
  );
}
