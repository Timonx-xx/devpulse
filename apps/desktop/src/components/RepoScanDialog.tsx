import { useEffect, useRef, useState } from "react";
import { open as pickDirectory } from "@tauri-apps/plugin-dialog";
import { api, errText, timeAgo, type FoundRepo, type RepoScanReport } from "../api";
import { actions, activeSpaceOf, getState, toast, useStore } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { customDialog } from "./Modals";

/** 打开扫描弹窗；返回最近使用的那个新增项目，没有新增时为 null。 */
export function scanReposFlow(): Promise<string | null> {
  return customDialog<string | null>((done) => <RepoScanDialog onDone={done} />);
}

/** 路径只显示上级目录，完整路径放悬停提示。 */
const parentOf = (path: string) => path.replace(/[\\/][^\\/]*$/, "") || path;

export function RepoScanDialog({ onDone }: { onDone: (projectId: string | null) => void }) {
  const [scanning, setScanning] = useState(false);
  const [report, setReport] = useState<RepoScanReport | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [picked, setPicked] = useState<ReadonlySet<string>>(new Set());
  const [query, setQuery] = useState("");
  const [adding, setAdding] = useState<string | null>(null);
  const scaffold = useStore((s) => s.settings?.auto_scaffold_kb);
  const run = useRef(0);
  useEffect(() => () => { run.current++; void api.cancelRepoScan().catch(() => {}); }, []);

  const scan = async (root?: string) => {
    const mine = ++run.current;
    setScanning(true); setError(null); setReport(null); setQuery("");
    try {
      const r = await api.scanLocalRepos(root);
      if (mine !== run.current) return;
      setReport(r);
      // 只预选最近使用的一个，其余由用户决定
      const first = r.repos.find((x) => !x.added);
      setPicked(new Set(first ? [first.path] : []));
    } catch (e) {
      if (mine === run.current) setError(errText(e));
    } finally {
      if (mine === run.current) setScanning(false);
    }
  };
  const stop = () => { run.current++; setScanning(false); void api.cancelRepoScan().catch(() => {}); };
  const scanFolder = async () => {
    const dir = await pickDirectory({ directory: true, multiple: false, title: "选择要扫描的文件夹" });
    if (dir && !Array.isArray(dir)) await scan(dir);
  };
  const toggle = (path: string) => setPicked((s) => { const n = new Set(s); if (!n.delete(path)) n.add(path); return n; });

  const add = async () => {
    const todo = (report?.repos ?? []).filter((r) => picked.has(r.path) && !r.added);
    const space = activeSpaceOf(getState())?.id ?? null;
    const ok = new Map<string, string>();
    const failed: string[] = [];
    for (const r of todo) {
      setAdding(r.name);
      try { ok.set(r.path, (await api.addProject(r.path, space)).id); } catch (e) { failed.push(`${r.name}：${errText(e)}`); }
    }
    setAdding(null);
    if (ok.size) {
      await actions.refreshProjects();
      toast(`已添加 ${ok.size} 个项目`, todo.filter((r) => ok.has(r.path)).map((r) => r.name).join("、"), "success");
    }
    if (failed.length) {
      // 失败的留在列表里，成功的标为已添加
      setError(failed.join("\n"));
      setReport((r) => r && { ...r, repos: r.repos.map((x) => (ok.has(x.path) ? { ...x, added: true } : x)) });
      setPicked((s) => new Set([...s].filter((p) => !ok.has(p))));
    } else onDone([...ok.values()][0] ?? null);
  };

  const q = query.trim().toLowerCase();
  const shown = (report?.repos ?? []).filter((r) => !q || `${r.name} ${r.path}`.toLowerCase().includes(q));
  const n = (report?.repos ?? []).filter((r) => picked.has(r.path) && !r.added).length;
  const notes = report && [
    report.truncated && "到达时间或数量上限，结果可能不完整，可以选文件夹单独扫描",
    report.denied > 0 && `${report.denied} 个目录没有读取权限，已跳过`,
  ].filter(Boolean).join("；");
  const busy = scanning || !!adding;

  return (
    <Dialog title="扫描本机 Git 仓库" onClose={() => { if (!adding) onDone(null); }} actions={<>
      <button type="button" className="btn" disabled={busy} onClick={() => void scanFolder()}>选文件夹扫描…</button>
      <div className="spacer" />
      <button type="button" className="btn" disabled={!!adding} onClick={() => (scanning ? stop() : onDone(null))}>{scanning ? "停止扫描" : "取消"}</button>
      {report?.repos.length
        ? <button type="button" className="btn primary" disabled={!n || busy} onClick={() => void add()}>{adding ? `正在添加 ${adding}…` : n ? `添加 ${n} 个` : "添加"}</button>
        : <button type="button" className="btn primary" disabled={busy} onClick={() => void scan()}>{report ? "重新扫描" : "开始扫描"}</button>}
    </>}>
      {error && <div className="banner bad scan-err" role="alert">{error}</div>}
      {scanning ? <div className="scan-state" role="status"><span className="run-dots" aria-hidden="true"><i /><i /><i /></span>正在查找仓库，最多 8 秒…</div>
        : !report ? <p className="scan-lead">在个人目录和已添加项目的同级目录里查找 Git 仓库。只读取目录名与 <code>.git</code> 里的分支信息，不读代码，结果不会上传。
            「文稿」「桌面」「下载」不在范围内，可以选文件夹单独扫描。</p>
        : !report.repos.length ? <div className="scan-state"><b>没有找到 Git 仓库</b><span>换一个文件夹再扫描，或直接选择仓库目录添加。</span></div>
        : <>
          {report.repos.length > 8 && <input className="input scan-q" placeholder={`筛选 ${report.repos.length} 个仓库`} aria-label="筛选仓库" value={query} onChange={(e) => setQuery(e.target.value)} />}
          <div className="scan-list" role="group" aria-label="找到的仓库">
            {shown.map((r) => <RepoRow key={r.path} r={r} on={picked.has(r.path)} disabled={busy} onToggle={() => toggle(r.path)} />)}
            {!shown.length && <div className="scan-state">没有匹配的仓库</div>}
          </div>
          {scaffold && <p className="scan-note">按当前设置，添加后会在没有规范文档的仓库里创建 <code>.ai/</code> 与 <code>docs/</code> 模板。</p>}
        </>}
      {!scanning && notes && <p className="scan-note">{notes}。</p>}
    </Dialog>
  );
}

function RepoRow({ r, on, disabled, onToggle }: { r: FoundRepo; on: boolean; disabled: boolean; onToggle: () => void }) {
  return (
    <label className={"scan-row" + (r.added ? " added" : "")} title={r.path}>
      <input type="checkbox" checked={r.added || on} disabled={r.added || disabled} onChange={onToggle} />
      <span className="scan-tx"><b>{r.name}</b><small>{parentOf(r.path)}</small></span>
      {r.branch && <code><Icon name="branch" size={12} />{r.branch}</code>}
      <time>{r.added ? "已添加" : r.last_used_at ? timeAgo(r.last_used_at) : ""}</time>
    </label>
  );
}
