import { openUrl } from "@tauri-apps/plugin-opener";
import { displayVersion } from "../version";
import { actions, toastError, useStore } from "../store";
import { Icon } from "./Icon";
import { UpdateProgressLine } from "./UpdateDialog";

const FALLBACK_RELEASES_URL = "https://github.com/Timonx-xx/devpulse/releases";

/** 顶部更新条：只承接弹窗收起后的安装进度、安装失败，以及更新失败后的自动回滚说明。 */
export function UpdateBanner() {
  const check = useStore((s) => s.updateCheck);
  const installing = useStore((s) => s.updateInstalling);
  const installErr = useStore((s) => s.updateInstallError);
  const manualUrlState = useStore((s) => s.updateManualUrl);
  const progress = useStore((s) => s.updateProgress);
  const rollback = useStore((s) => s.updateRollback);
  const dialogOpen = useStore((s) => s.updateDialog !== null);

  const latest = check?.latest ?? null;
  if (!rollback && (dialogOpen || (!installing && !installErr))) return null;

  const waiting = installing && progress?.stage === "waiting";
  const manualUrl =
    rollback?.manual_download_url ??
    latest?.html_url ??
    check?.manual_download_url ??
    manualUrlState ??
    FALLBACK_RELEASES_URL;

  const openManualDownload = () => openUrl(manualUrl).catch(toastError);

  if (rollback && !installing) {
    const prevLabel = displayVersion(rollback.from_tag ?? rollback.from_version);
    const targetLabel = displayVersion(rollback.target_tag);
    return (
      <div className="banner warn update-rollback-banner" role="alert">
        <Icon name="alert" />
        <div className="banner-t">
          <div className="update-line">
            <strong>
              {rollback.restored
                ? `更新失败，已自动回滚至上一版本 ${prevLabel}`
                : `更新到 ${targetLabel} 失败`}
            </strong>
            <span className="pill">目标版本 {targetLabel}</span>
          </div>
          <div className="update-prog-wrap">
            <small>{displayVersion(rollback.reason)}</small>
          </div>
        </div>
        <div className="update-actions">
          <button className="btn small primary" onClick={openManualDownload}>
            <Icon name="external" size={14} />
            手动下载安装包
          </button>
          <button
            className="btn small"
            onClick={() => actions.ackUpdateRollback()}
          >
            知道了
          </button>
        </div>
      </div>
    );
  }

  if (dialogOpen || (!installing && !installErr)) return null;

  return (
    <div className={"banner " + (installErr ? "warn" : "update")} role="status">
      <Icon name={installErr ? "alert" : "spark"} />
      <div className="banner-t">
        <div className="update-line">
          <strong>
            {installErr ? "应用内更新失败" : "正在更新"}
            {latest ? `（${displayVersion(latest.tag_name)}）` : ""}
          </strong>
        </div>
        {installErr ? (
          <div className="update-prog-wrap">
            <small className="bad">{displayVersion(installErr)}</small>
          </div>
        ) : (
          <UpdateProgressLine />
        )}
      </div>
      <div className="update-actions">
        {waiting ? (
          <>
            <button className="btn small" onClick={() => actions.resolveUpdateBusy("force")}>
              立即更新
            </button>
            <button className="btn small" onClick={() => actions.resolveUpdateBusy("cancel")}>
              取消
            </button>
          </>
        ) : installErr ? (
          <>
            <button className="btn small primary" onClick={openManualDownload}>
              <Icon name="external" size={14} />
              手动下载安装包
            </button>
            {latest?.asset && (
              <button className="btn small" onClick={() => actions.installUpdate()}>
                重试自动更新
              </button>
            )}
            <button className="btn icon ghost" title="关闭" aria-label="关闭" onClick={() => actions.dismissUpdate(false)}>
              <Icon name="x" size={14} />
            </button>
          </>
        ) : null}
      </div>
    </div>
  );
}
