import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, timeAgo, type SyncStatus } from "../api";
import { toast, toastError } from "../store";
import { confirmDialog } from "../components/Modals";

/** 设置页：GitHub 私有仓多设备同步。 */
export function SyncSection() {
  const [st, setSt] = useState<SyncStatus | null>(null);
  const [url, setUrl] = useState("");
  const [name, setName] = useState("");
  const [busy, setBusy] = useState(false);

  const load = () => api.syncStatus().then(setSt).catch(toastError);
  useEffect(() => {
    load();
    const un = listen("dp-sync", load);
    return () => { un.then((f) => f()); };
  }, []);

  const run = async (f: () => Promise<unknown>) => {
    setBusy(true);
    try { await f(); } catch (e) { toastError(e, "同步失败"); } finally { setBusy(false); load(); }
  };
  const syncNow = async () => {
    const r = await api.syncNow();
    if (!r) return;
    toast("同步完成", `推送 ${r.pushed} 条，合并 ${r.applied} 条${r.rejected ? `，拒绝 ${r.rejected} 条` : ""}`);
    if (r.warnings.length) toast("部分设备未完全同步", r.warnings.join("\n"), "error");
  };

  return (
    <>
      <h3>多设备同步（GitHub 私有仓）</h3>
      <div className="card">
        {st?.enabled ? (
          <>
            <dl className="kv">
              <dt>仓库</dt><dd><code className="small">{st.target}</code></dd>
              <dt>本机名称</dt><dd>{st.device_name}</dd>
              <dt>上次成功</dt><dd>{st.last_ok_at ? timeAgo(st.last_ok_at) : "尚未同步"}</dd>
              <dt>其他设备</dt>
              <dd>{Object.entries(st.devices).map(([id, d]) => <div key={id}>{d.name || id}<span className="muted small"> · 推送于 {timeAgo(d.last_push_at)}</span></div>)}
                {Object.keys(st.devices).length === 0 && <span className="muted">暂无</span>}</dd>
            </dl>
            {st.last_error && <p className="small bad">最近一次失败：{st.last_error}</p>}
            <button className="btn small" disabled={busy} onClick={() => run(syncNow)}>{busy ? "同步中…" : "立即同步"}</button>{" "}
            <button className="link small danger" disabled={busy} onClick={async () => {
              if (await confirmDialog("停用多设备同步", <p>仅停用本机同步；远端仓库和已同步的任务状态都会保留。</p>, { danger: true, okText: "停用" })) run(api.syncDisable);
            }}>停用</button>
          </>
        ) : (
          <>
            <label className="field">私有仓库地址
              <input className="input" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="git@github.com:<owner>/devpulse-sync.git" />
            </label>
            <label className="field">本机名称（会显示在其他设备上）
              <input className="input" value={name} onChange={(e) => setName(e.target.value)} placeholder="例如：书房主机" />
            </label>
            <button className="btn small primary" disabled={busy || !url.trim()} onClick={() => run(async () => { await api.syncConfigure(url, name); await syncNow(); })}>
              {busy ? "正在验证…" : "启用同步"}
            </button>
          </>
        )}
        <p className="muted small">只同步项目名与任务 / 会话 / 回合的状态；标题、提示词、回复、代码、仓库地址与本机路径都留在本机。登录使用本机 git 已有配置。步骤见 docs/github-sync.md。</p>
      </div>
    </>
  );
}
