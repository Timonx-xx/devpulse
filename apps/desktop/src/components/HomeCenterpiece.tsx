import { Icon } from "./Icon";
import { KITTEN_PATHS } from "../widget/WidgetCat";

/** 延续桌面小组件线条小猫与蓝色毛线球形象的新任务首页主视觉插画。 */
export function HomeKittenPlayArt() {
  return (
    <svg
      className="nt-home-kitten-svg"
      viewBox="185 275 1175 495"
      fill="none"
      xmlns="http://www.w3.org/2000/svg"
      role="img"
      aria-label="Miaomo 小猫玩毛线球"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      {/* 柔和地面投影，区分伏地猫身与轻跃的毛线球 */}
      <ellipse className="nt-kitten-shadow" cx="600" cy="738" rx="318" ry="15" />
      <ellipse className="nt-kitten-ball-shadow" cx="1212" cy="738" rx="64" ry="11" />

      {/* 与桌面小组件同源的线条小猫，微扬前爪与抬眼注视毛线球 */}
      <g className="nt-kitten-cat">
        <path className="nt-kitten-tail" d={KITTEN_PATHS.tail} fill="none" />
        <path className="nt-kitten-coat" stroke="none" d={KITTEN_PATHS.coatFill} />
        <path className="nt-kitten-coat" d={KITTEN_PATHS.body} />
        <g className="nt-kitten-head">
          <path className="nt-kitten-coat" d={KITTEN_PATHS.head} />
          <circle className="nt-kitten-eye" cx="856" cy="594" r="10.5" stroke="none" />
        </g>
        <g className="nt-kitten-paw">
          <path className="nt-kitten-coat" d={KITTEN_PATHS.paws} />
        </g>
      </g>

      {/* 品牌蓝毛线与轻弹毛线球（悬停时随猫爪轻弹，静态态 0 FPS） */}
      <g className="nt-kitten-yarn" fill="none">
        <path
          className="nt-kitten-thread"
          d="M947 666C1016 724 1084 712 1126 672C1154 646 1170 638 1190 633"
        />
        <g className="nt-kitten-ball">
          <g transform="translate(-33 -86)">
            <circle className="nt-kitten-ball-fill" cx="1245" cy="647" r="74" />
            <path d={KITTEN_PATHS.ballWeave} />
          </g>
          <path className="nt-kitten-spark" d="M1292 495Q1315 516 1317 546" />
          <path className="nt-kitten-spark" d="M1269 467Q1288 474 1298 488" />
        </g>
      </g>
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

/** 新任务首页上方主视觉：小猫玩毛线球插画 + 品牌字标 + 项目路径/工作区摘要（仅空态或临时会话显示提示标题）。 */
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
      : null;

  return (
    <div className="nt-home-upper" data-tauri-drag-region>
      <div className="nt-home-centerpiece" data-testid="nt-home-centerpiece">
        <div className="nt-home-stage" data-testid="nt-home-kitten">
          <span className="nt-home-axis" aria-hidden="true" />
          <div className="nt-home-kitten-frame" title="Miaomo">
            <HomeKittenPlayArt />
          </div>
        </div>
        <span className="nt-home-kicker">MIAOMO</span>
        {title && <h1 className="nt-home-title">{title}</h1>}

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
