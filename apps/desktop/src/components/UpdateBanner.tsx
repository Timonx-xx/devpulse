import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { formatBytes } from "../api";
import { actions, toastError, useStore } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";

export function UpdateBanner() {
  const check = useStore((s) => s.updateCheck);
  const installing = useStore((s) => s.updateInstalling);
  const progress = useStore((s) => s.updateProgress);
  const hidden = useStore((s) => s.updateBannerHidden);
  const [notesOpen, setNotesOpen] = useState(false);

  const latest = check?.latest;
  const visible = Boolean(installing || (check?.has_update && latest && !check.dismissed && !hidden));
  if (!visible || !latest) return null;

  const pct = progress?.percent != null ? Math.round(progress.percent) : null;

  return (
    <>
      <div className="banner update" role="status">
        <Icon name="spark" />
        <div className="banner-t">
          <div className="update-line">
            <strong>发现新版本 {latest.tag_name}</strong>
            {latest.prerelease && <span className="pill">预发布</span>}
            {latest.asset && <span className="muted">{latest.asset.name} · {formatBytes(latest.asset.size)}</span>}
          </div>
          {installing && progress && (
            <div className="update-prog-wrap">
              <div className="update-prog">
                <i style={{ width: `${pct ?? 18}%` }} />
              </div>
              <small className="muted">
                {progress.message}
                {pct != null ? ` ${pct}%` : ""}
              </small>
            </div>
          )}
        </div>
        <div className="update-actions">
          {latest.asset ? (
            <button className="btn small primary" disabled={installing} onClick={() => actions.installUpdate()}>
              {installing ? "更新中…" : "一键下载并安装"}
            </button>
          ) : (
            <button className="btn small primary" onClick={() => openUrl(latest.html_url).catch(toastError)}>
              打开发布页
            </button>
          )}
          <button className="btn small" onClick={() => setNotesOpen(true)}>更新说明</button>
          {!installing && (
            <button className="btn icon ghost" title="稍后提醒" aria-label="稍后提醒" onClick={() => actions.dismissUpdate(false)}>
              <Icon name="x" size={14} />
            </button>
          )}
        </div>
      </div>

      {notesOpen && (
        <Dialog
          wide
          title={`新版本 ${latest.tag_name}`}
          onClose={() => setNotesOpen(false)}
          actions={
            <>
              <button className="btn ghost" onClick={() => { setNotesOpen(false); actions.dismissUpdate(true); }}>
                忽略此版本
              </button>
              <button className="btn" onClick={() => openUrl(latest.html_url).catch(toastError)}>
                <Icon name="external" size={14} />
                在 GitHub 查看
              </button>
              {latest.asset && (
                <button
                  className="btn primary"
                  disabled={installing}
                  onClick={() => {
                    setNotesOpen(false);
                    actions.installUpdate();
                  }}
                >
                  {installing ? "更新中…" : "一键下载并安装"}
                </button>
              )}
            </>
          }
        >
          <div className="update-meta">
            <span>当前版本：<code>{check?.current_tag ?? check?.current_version}</code></span>
            <span>目标版本：<code>{latest.tag_name}</code></span>
            {latest.asset && (
              <span>
                安装包：<code>{latest.asset.name}</code>（{formatBytes(latest.asset.size)}
                {latest.asset.sha256 ? " · 含 SHA-256 校验" : ""}）
              </span>
            )}
          </div>
          {!latest.asset && (
            <p className="muted">该 Release 暂未包含当前系统架构的自动安装包，可前往 GitHub Release 页面手动下载。</p>
          )}
          <div className="update-notes">
            <Markdown text={latest.body?.trim() || "该版本未提供文字更新说明。"} />
          </div>
        </Dialog>
      )}
    </>
  );
}
