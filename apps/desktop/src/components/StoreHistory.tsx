import { useState } from "react";
import { api, timeAgo, type StoreItem, type StoreScanReport, type StoreVersion } from "../api";
import { toast, toastError } from "../store";
import type { StorePack } from "../storePkg";
import { confirmDialog } from "./Modals";
import { StoreFiles } from "./StoreFiles";
import { ScanResult, isBlocked } from "./StoreScanResult";

const scanText = (v: StoreVersion) => (!v.scan ? "发布时未扫描" : v.scan.length ? `${v.scan.length} 条安全提醒` : "扫描无命中");

/** 全部历史版本：说明、发布者、内容哈希、扫描结论与逐版改动。 */
export function StoreHistory({ spaceId, item, versions, canRollback, onRolledBack }: {
  spaceId: string; item: StoreItem; versions: StoreVersion[]; canRollback: boolean; onRolledBack: () => void;
}) {
  const [open, setOpen] = useState<{ version: number; pack: StorePack; base: StorePack | null } | null>(null);
  const [busy, setBusy] = useState(false);
  const run = async (f: () => Promise<void>) => { setBusy(true); try { await f(); } catch (e) { toastError(e); } finally { setBusy(false); } };
  const fetchPack = (v: number): Promise<StorePack> => api.hub("GET", `/api/store/items/${item.id}/versions/${v}`, undefined, spaceId);
  const toggle = (v: number) => run(async () => {
    if (open?.version === v) return setOpen(null);
    const [pack, base] = await Promise.all([fetchPack(v), v > 1 ? fetchPack(v - 1) : null]);
    setOpen({ version: v, pack, base });
  });
  const rollback = (v: number) => run(async () => {
    const path = `/api/store/items/${item.id}/rollback`;
    const { report } = await api.hub<{ report: StoreScanReport }>("POST", path + "/scan", { version: v }, spaceId);
    const blocked = isBlocked(report);
    const ok = await confirmDialog(`回滚到第 ${v} 版`, <>
      <p>第 {v} 版的内容将作为新版本发布，历史版本都保留。</p>
      <ScanResult report={report} />
    </>, { okText: blocked ? "知道了" : report.warning_digest ? "已阅读警告，确认回滚" : "确认回滚" });
    if (!ok || blocked) return;
    const r = await api.hub("POST", path, { version: v, ...(report.warning_digest && { warning_digest: report.warning_digest }) }, spaceId);
    toast("已回滚", `${item.name} 第 ${r.version} 版`, "success");
    onRolledBack();
  });
  const latest = versions.find((v) => v.version === item.latest_version);
  return (
    <ul className="store-hist">
      {versions.map((v) => (
        <li key={v.version}>
          <div className="store-hist-h">
            <span><b>第 {v.version} 版</b>{v.version === item.latest_version && "（最新）"} <span className="muted small">{v.published_by ?? item.author_name} · <time title={new Date(v.published_at).toLocaleString()}>{timeAgo(v.published_at)}</time> · {scanText(v)}</span></span>
            <button className="link small" disabled={busy} aria-expanded={open?.version === v.version} onClick={() => toggle(v.version)}>{open?.version === v.version ? "收起" : "查看改动"}</button>
            {canRollback && v.version !== item.latest_version && v.digest !== latest?.digest && <button className="link small" disabled={busy} onClick={() => rollback(v.version)}>回滚到此版</button>}
          </div>
          {v.changelog && <p>{v.changelog}</p>}
          <p className="muted small">内容哈希 <code title={v.digest}>{v.digest.slice(0, 12)}</code></p>
          {open?.version === v.version && <>{!!v.scan?.length && <ScanResult report={{ findings: v.scan, warning_digest: null }} />}<StoreFiles pack={open.pack} base={open.base} /></>}
        </li>
      ))}
    </ul>
  );
}
