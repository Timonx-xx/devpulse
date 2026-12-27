import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { formatBytes } from "../api";
import { displayVersion } from "../version";
import { actions, toastError, useStore } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";

const FALLBACK_RELEASES_URL = "https://github.com/Timonx-xx/devpulse/releases";

export function UpdateBanner() {
  return (
    <>
      <BusyDialog />
      <Banner />
    </>
  );
}

const BUSY_LIST_MAX = 5;

function BusyDialog() {
  const tasks = useStore((s) => s.updateBusyTasks);
  if (!tasks) return null;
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

function Banner() {
  const check = useStore((s) => s.updateCheck);
  const installing = useStore((s) => s.updateInstalling);
  const installErr = useStore((s) => s.updateInstallError);
  const manualUrlState = useStore((s) => s.updateManualUrl);
  const progress = useStore((s) => s.updateProgress);
  const rollback = useStore((s) => s.updateRollback);
  const hidden = useStore((s) => s.updateBannerHidden);
  const [notesOpen, setNotesOpen] = useState(false);

  const latest = check?.latest ?? null;
  const visible = Boolean(
    rollback ||
      installing ||
      installErr ||
      (check?.has_update && latest && !check.dismissed && !hidden),
  );
  if (!visible) return null;

  const waiting = installing && progress?.stage === "waiting";
  const pct = progress?.percent != null ? Math.round(progress.percent) : null;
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

  return (
    <>
      <div className={"banner " + (installErr ? "warn" : "update")} role="status">
        <Icon name={installErr ? "alert" : "spark"} />
        <div className="banner-t">
          <div className="update-line">
            {installErr ? (
              <strong>应用内更新失败{latest ? `（${displayVersion(latest.tag_name)}）` : ""}</strong>
            ) : (
              <strong>发现新版本 {displayVersion(latest?.tag_name ?? "")}</strong>
            )}
            {latest?.prerelease && <span className="pill">预发布</span>}
            {!installErr && latest?.asset?.signed && (
              <span className="pill">签名校验 · 静默重启</span>
            )}
            {!installErr && latest?.asset && (
              <span className="muted">
                {displayVersion(latest.asset.name)}
                {latest.asset.size ? ` · ${formatBytes(latest.asset.size)}` : ""}
              </span>
            )}
          </div>
          {installErr && (
            <div className="update-prog-wrap">
              <small className="bad">{displayVersion(installErr)}</small>
            </div>
          )}
          {installing && progress && (
            <div className="update-prog-wrap">
              {!waiting && (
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
                <button className="btn small" disabled={installing} onClick={() => actions.installUpdate()}>
                  重试自动更新
                </button>
              )}
            </>
          ) : latest?.asset ? (
            <button className="btn small primary" disabled={installing} onClick={() => actions.installUpdate()}>
              {installing ? "更新中…" : "一键更新并重启"}
            </button>
          ) : (
            <button className="btn small primary" onClick={openManualDownload}>
              <Icon name="external" size={14} />
              手动下载安装包
            </button>
          )}
          {latest && (
            <button className="btn small" onClick={() => setNotesOpen(true)}>
              更新说明
            </button>
          )}
          {!installing && (
            <button
              className="btn icon ghost"
              title="稍后提醒"
              aria-label="稍后提醒"
              onClick={() => actions.dismissUpdate(false)}
            >
              <Icon name="x" size={14} />
            </button>
          )}
        </div>
      </div>

      {notesOpen && latest && (
        <Dialog
          wide
          title={`新版本 ${displayVersion(latest.tag_name)}`}
          onClose={() => setNotesOpen(false)}
          actions={
            <>
              <button
                className="btn ghost"
                onClick={() => {
                  setNotesOpen(false);
                  actions.dismissUpdate(true);
                }}
              >
                忽略此版本
              </button>
              <button className="btn" onClick={openManualDownload}>
                <Icon name="external" size={14} />
                手动下载 / GitHub Release
              </button>
              {latest.asset && (
                <button
                  className="btn primary"
                  disabled={installing}
                  onClick={() => {
                    setNotesOpen(false);
                    void actions.installUpdate();
                  }}
                >
                  {installing ? "更新中…" : "一键更新并重启"}
                </button>
              )}
            </>
          }
        >
          <div className="update-meta">
            <span>
              当前版本：<code>{displayVersion(check?.current_tag ?? check?.current_version ?? "")}</code>
            </span>
            <span>
              目标版本：<code>{displayVersion(latest.tag_name)}</code>
            </span>
            {latest.asset && (
              <span>
                更新包：<code>{displayVersion(latest.asset.name)}</code>
                {latest.asset.size ? `（${formatBytes(latest.asset.size)} · Ed25519 签名校验）` : "（Ed25519 签名校验）"}
              </span>
            )}
          </div>
          <p className="muted small" style={{ marginBottom: 10 }}>
            自动更新仅替换应用程序本身，静默安装后自动重启，本地数据目录、任务记录与配置保持不变。
          </p>
          {!latest.asset && (
            <p className="muted">
              该 Release 暂未包含当前系统架构的应用内签名更新包，可点击「手动下载 / GitHub Release」获取安装包。
            </p>
          )}
          <div className="update-notes">
            <Markdown text={latest.body?.trim() || "该版本未提供文字更新说明。"} />
          </div>
        </Dialog>
      )}
    </>
  );
}
