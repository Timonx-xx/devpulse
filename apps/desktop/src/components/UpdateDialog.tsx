import { openUrl } from "@tauri-apps/plugin-opener";
import { formatBytes } from "../api";
import { actions, toastError, useStore } from "../store";
import { displayVersion, releaseHighlights } from "../version";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";

const RELEASES_URL = "https://github.com/Timonx-xx/miaomo/releases";
const BUSY_LIST_MAX = 5;

/**
 * 更新弹窗：检查中 → 发现新版 / 已是最新 / 检查失败，安装进度与安装失败也在同一弹窗内。
 * deferAuto 为真时（全屏引导期间）后台发现的新版先不弹，引导结束后再出现；手动检查不受影响。
 */
export function UpdateDialog({ deferAuto = false }: { deferAuto?: boolean }) {
  const dialog = useStore((s) => s.updateDialog);
  const busyTasks = useStore((s) => s.updateBusyTasks);
  if (busyTasks) return <BusyDialog tasks={busyTasks} />;
  if (!dialog || (deferAuto && !dialog.manual)) return null;
  switch (dialog.phase) {
    case "checking":
      return (
        <Dialog title="检查更新" onClose={actions.closeUpdateDialog} actions={<button className="btn" onClick={actions.closeUpdateDialog}>取消</button>}>
          <div className="update-state" role="status">
            <span className="spin" />
            <p>正在检查新版本…</p>
          </div>
        </Dialog>
      );
    case "latest":
      return <LatestDialog />;
    case "error":
      return <ErrorDialog />;
    case "available":
      return <AvailableDialog manual={dialog.manual} />;
  }
}

function BusyDialog({ tasks }: { tasks: string[] }) {
  return (
    <Dialog
      title={`${tasks.length} 个任务正在运行`}
      onClose={actions.closeUpdateBusy}
      actions={
        <>
          <button className="btn" onClick={() => actions.installUpdate("force")}>
            仍要更新
          </button>
          <button className="btn primary" autoFocus onClick={() => actions.installUpdate("wait")}>
            等任务结束后更新
          </button>
        </>
      }
    >
      <p>更新会重启应用并中止这些任务：</p>
      <ul>
        {tasks.slice(0, BUSY_LIST_MAX).map((t, i) => (
          <li key={i}>{t}</li>
        ))}
        {tasks.length > BUSY_LIST_MAX && <li>另外 {tasks.length - BUSY_LIST_MAX} 个</li>}
      </ul>
    </Dialog>
  );
}

function LatestDialog() {
  const check = useStore((s) => s.updateCheck);
  const current = displayVersion(check?.current_tag ?? check?.current_version ?? "");
  return (
    <Dialog
      title="检查更新"
      onClose={actions.closeUpdateDialog}
      actions={
        <>
          <button className="btn" onClick={() => openUrl(RELEASES_URL).catch(toastError)}>
            <Icon name="external" size={14} />
            查看更新记录
          </button>
          <button className="btn primary" autoFocus onClick={actions.closeUpdateDialog}>
            好的
          </button>
        </>
      }
    >
      <div className="update-state" role="status">
        <Icon name="checkCircle" size={28} className="ok" />
        <strong>已是最新版本</strong>
        <p className="muted">当前版本 Miaomo {current}</p>
      </div>
    </Dialog>
  );
}

function ErrorDialog() {
  const error = useStore((s) => s.updateError);
  const manualUrl = useStore((s) => s.updateManualUrl) ?? RELEASES_URL;
  return (
    <Dialog
      title="检查更新失败"
      onClose={actions.closeUpdateDialog}
      actions={
        <>
          <button className="btn" onClick={() => openUrl(manualUrl).catch(toastError)}>
            <Icon name="external" size={14} />
            手动下载
          </button>
          <button className="btn primary" autoFocus onClick={() => actions.checkUpdate(false)}>
            重试
          </button>
        </>
      }
    >
      <p role="alert">{displayVersion(error ?? "未能获取版本信息，请稍后重试。")}</p>
    </Dialog>
  );
}

/** 下载与安装进度，弹窗与顶部更新条共用。 */
export function UpdateProgressLine() {
  const progress = useStore((s) => s.updateProgress);
  if (!progress) return null;
  const pct = progress.percent != null ? Math.round(progress.percent) : null;
  return (
    <div className="update-prog-wrap" role="status">
      {progress.stage !== "waiting" && (
        <div className="update-prog">
          <i style={{ width: `${pct ?? 18}%` }} />
        </div>
      )}
      <small className="muted">
        {progress.message}
        {pct != null ? ` ${pct}%` : ""}
        {progress.total ? `（${formatBytes(progress.downloaded)} / ${formatBytes(progress.total)}）` : ""}
      </small>
    </div>
  );
}

function AvailableDialog({ manual }: { manual: boolean }) {
  const check = useStore((s) => s.updateCheck);
  const installing = useStore((s) => s.updateInstalling);
  const installErr = useStore((s) => s.updateInstallError);
  const progress = useStore((s) => s.updateProgress);
  const latest = check?.latest;
  if (!latest) return null;

  const working = installing || progress?.stage === "relaunching";
  const version = displayVersion(latest.tag_name);
  const current = displayVersion(check.current_tag ?? check.current_version);
  const notes = releaseHighlights(latest.body);
  const openRelease = () => openUrl(latest.html_url || check.manual_download_url || RELEASES_URL).catch(toastError);
  // 安装中关闭只是收起，进度转到顶部；其余情况等于「稍后」
  const close = working ? actions.closeUpdateDialog : () => void actions.dismissUpdate(false);

  return (
    <Dialog
      title={installErr ? "更新失败" : working ? `正在更新到 ${version}` : `发现新版本 ${version}`}
      onClose={close}
      actions={
        working ? (
          <button className="btn" onClick={close}>后台更新</button>
        ) : (
          <>
            {!check.dismissed && !installErr && (
              <button className="btn ghost update-skip" onClick={() => actions.dismissUpdate(true)}>
                忽略此版本
              </button>
            )}
            <button className="btn" onClick={close}>稍后</button>
            {installErr && (
              <button className="btn" onClick={openRelease}>
                <Icon name="external" size={14} />
                手动下载安装包
              </button>
            )}
            {latest.asset ? (
              // 后台弹出时不抢焦点，避免正在输入时误触安装
              <button className="btn primary" autoFocus={manual} onClick={() => actions.installUpdate()}>
                {installErr ? "重试" : "安装并重启"}
              </button>
            ) : (
              !installErr && (
                <button className="btn primary" autoFocus={manual} onClick={openRelease}>
                  <Icon name="external" size={14} />
                  手动下载安装包
                </button>
              )
            )}
          </>
        )
      }
    >
      <div className="update-meta">
        <span className="update-ver">
          <code>{current}</code>
          <Icon name="arrowRight" size={12} />
          <code>{version}</code>
        </span>
        {latest.prerelease && <span className="pill">预发布</span>}
        {latest.asset?.size ? <span>{formatBytes(latest.asset.size)}</span> : null}
      </div>
      {installErr && (
        <div className="banner warn" role="alert">
          <Icon name="alert" />
          <span className="banner-t">{displayVersion(installErr)}</span>
        </div>
      )}
      {working && <UpdateProgressLine />}
      <div className="update-notes">
        {notes ? <Markdown text={notes} /> : <p className="muted">此版本没有附带更新说明。</p>}
      </div>
      <p className="muted small update-tail">
        {latest.asset
          ? "安装前会校验签名，完成后自动重启，数据和设置保持不变。"
          : displayVersion(latest.unavailable_reason || "此版本暂未提供当前设备的自动更新包，请手动下载安装包。")}
        <button type="button" className="link small" onClick={openRelease}>完整说明</button>
      </p>
    </Dialog>
  );
}
