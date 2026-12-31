import { Icon } from "./Icon";

/** 方案 D 蜷猫主视觉轮廓（单色 currentColor，适配深浅双主题）。 */
export function MiaomoCurlMark({ size = 60 }: { size?: number }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 64 64"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      aria-hidden="true"
    >
      <path
        fill="currentColor"
        d="M10 33 Q10 29 12 26 L12 19 Q12 16.6 14 18 L21 23 Q24 22 27 23 L34 18 Q36 16.6 36 19 V27 C38 29 40 32 40 35 Q40 40 35 40 H19 Q10 40 10 33 Z M12 42 Q15 44 21 44 H34 C41 44 44 40 44 35 Q44 29 40 25 V18 Q40 11 33 14 L23 18 C20 19.2 19.5 18 22 15.5 C26 11.5 31 10 36 10 C47 10 55 19 55 32 C55 45 46 53 32 53 Q16 53 10 44 Q8 40 12 42 Z"
      />
    </svg>
  );
}

/** 将常见用户主目录前缀收敛为 ~，完整路径放悬停提示。 */
export function formatDisplayPath(raw: string): string {
  const m = raw.match(/^(?:\/Users\/[^/]+|\/home\/[^/]+|[A-Za-z]:\\Users\\[^\\]+)/);
  if (!m) return raw;
  const rest = raw.slice(m[0].length).replace(/\\/g, "/");
  return rest ? `~${rest}` : "~";
}

/** 顶栏右侧本机与执行 Agent 就绪摘要（安静状态点 + 单行文字）。 */
export function HomeTopStatus({
  machine,
  agentId,
  agentName,
  ready,
  note,
}: {
  machine: string;
  agentId: string;
  agentName: string;
  ready: boolean | null;
  note?: string;
}) {
  let dotCls = "nt-status-dot";
  let text: string;
  if (!agentId) {
    dotCls += " idle";
    text = `${machine} · 未选择 Agent`;
  } else if (ready === true) {
    dotCls += " ok";
    text = `${machine} · ${agentName} 已就绪`;
  } else if (note) {
    dotCls += " wait";
    text = `${machine} · ${agentName} ${note}`;
  } else if (ready === false) {
    dotCls += " warn";
    text = `${machine} · ${agentName} 未就绪`;
  } else {
    dotCls += " idle";
    text = machine;
  }

  return (
    <div className="nt-home-status" data-testid="nt-home-status">
      <i className={dotCls} aria-hidden="true" />
      <span>{text}</span>
    </div>
  );
}

/** 方案 D 上方静谧主视觉：同心细线 + 蜷猫勋章 + 标题 + 项目路径/工作区摘要。 */
export function HomeCenterpiece({
  externalBot,
  scratch,
  inTeam,
  hasProjects,
  projectId,
  localPath,
  machine,
  inPlace,
  worktreeDegraded,
  onAddProject,
  onScanRepos,
  onOpenTeam,
  onStartScratch,
  onBind,
  onOpenDocs,
}: {
  externalBot?: boolean;
  scratch: boolean;
  inTeam: boolean;
  hasProjects: boolean;
  projectId: string | null;
  localPath: string | null;
  machine: string;
  inPlace: boolean;
  worktreeDegraded: boolean;
  onAddProject: () => void;
  onScanRepos: () => void;
  onOpenTeam: () => void;
  onStartScratch: () => void;
  onBind: () => void;
  onOpenDocs?: () => void;
}) {
  const title = scratch
    ? "随手一记，不惊动代码库"
    : !hasProjects
      ? (inTeam ? "暂无可用的团队项目" : "先添加一个项目")
      : "蜷在静处，随时开工";

  return (
    <div className="nt-home-upper" data-tauri-drag-region>
      <div className="nt-home-centerpiece" data-testid="nt-home-centerpiece">
        <div className="nt-home-orbit" aria-hidden="true">
          <span className="nt-home-axis" />
          <div className="nt-home-medal" title="Miaomo · DevPulse">
            <MiaomoCurlMark size={60} />
          </div>
        </div>
        <span className="nt-home-kicker">MIAOMO</span>
        <h1 className="nt-home-title">{title}</h1>

        {!scratch && !hasProjects ? (
          <>
            <div className="nt-home-empty-acts">
              {inTeam ? (
                <>
                  <button type="button" className="btn primary" onClick={onOpenTeam}>
                    <Icon name="team" size={14} />前往团队项目
                  </button>
                  <button type="button" className="btn" onClick={onStartScratch}>
                    开始临时会话
                  </button>
                </>
              ) : (
                <>
                  <button type="button" className="btn primary" onClick={onAddProject}>
                    <Icon name="folder" size={14} />添加项目…
                  </button>
                  <button type="button" className="btn" onClick={onScanRepos}>
                    <Icon name="search" size={14} />扫描本机仓库…
                  </button>
                </>
              )}
            </div>
            {inTeam && <p className="nt-home-empty-note">请联系管理员授予项目访问权限，或先开始临时会话。</p>}
          </>
        ) : (
          <div className="nt-home-meta">
            {externalBot ? <span>私人 Bot · 外部执行，不占本机工作区</span> : scratch ? (
              <>
                <span>{machine}</span>
                <span className="nt-home-sep" aria-hidden="true">·</span>
                <span>临时会话 · 关闭自动清理</span>
              </>
            ) : localPath ? (
              <>
                <span className="nt-home-path" title={localPath}>{formatDisplayPath(localPath)}</span>
                <span className="nt-home-sep" aria-hidden="true">·</span>
                <span className={inPlace ? "nt-home-mode-warn" : undefined}>
                  {inPlace
                    ? (worktreeDegraded ? "直接改原目录（已自动降级）" : "直接改原目录（分支保护）")
                    : "隔离工作区自动建分支"}
                </span>
              </>
            ) : projectId ? (
              <span className="nt-home-unbound" data-testid="nt-unbound-inline">
                <Icon name="folder" size={14} />
                <span>未绑定本地目录（仅分析与问答）</span>
                <button type="button" className="link" title="修改代码或查看差异时需要" onClick={onBind}>
                  绑定目录…
                </button>
                {onOpenDocs && (
                  <>
                    <span className="nt-home-sep" aria-hidden="true">·</span>
                    <button type="button" className="link" onClick={onOpenDocs}>
                      共享知识库
                    </button>
                  </>
                )}
              </span>
            ) : (
              <span>{machine}</span>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
