import { useEffect, useState } from "react";
import { api } from "../api";
import { Icon } from "./Icon";

/** 新任务页就绪行：在哪台电脑、从哪个分支开始、改动写到哪里。目录路径放悬停提示。 */
export function ReadyLine({
  projectId,
  localPath,
  machine,
  inPlace = false,
  scratch,
  agentName,
  ready,
  note,
  onBind,
  onOpenDocs,
}: {
  projectId: string | null;
  localPath: string | null;
  machine: string;
  /** 直接改当前目录，没有隔离 */
  inPlace?: boolean;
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

  return (
    <div className="nt-mach">
      {scratch ? (
        <span className="nt-seg"><Icon name="device" size={14} />{machine} · 临时目录</span>
      ) : localPath ? (
        <>
          <span className="nt-seg" title={localPath}><Icon name="device" size={14} />{machine}</span>
          {branch && <span className="nt-seg nt-branch" title={`当前分支：${branch}`}><Icon name="branch" size={14} /><span>{branch}</span></span>}
          {branch && (inPlace
            ? <span className="nt-seg nt-direct" title={`改动直接写入 ${localPath}`}><Icon name="alert" size={14} />直接改当前目录</span>
            : <span className="nt-seg" title="在单独目录和新分支里修改，不影响当前目录"><Icon name="shield" size={14} />隔离工作区（自动建分支）</span>)}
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
      {/* 选没选 Agent 看输入框左下角即可，这里只在选中后出问题时提示 */}
      {(ready || agentName.startsWith("未选择")) ? null : ready !== null ? (
        <span className="nt-seg">
          <i className={"nt-dot" + (ready ? "" : " off")} />
          {!ready && agentName.startsWith("未选择") ? agentName : `${agentName} ${ready ? "已就绪" : "未就绪"}`}
        </span>
      ) : note && <span className="nt-seg"><i className="nt-dot wait" />{agentName} {note}</span>}
    </div>
  );
}
