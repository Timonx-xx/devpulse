import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, timeAgo, type SyncStatus } from "../api";
import { toast, toastError } from "../store";
import { Group, Row } from "../components/Form";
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

  const note = "只同步项目名与任务、会话、回合的状态；标题、提示词、回复、代码、仓库地址和本机路径都留在本机。使用本机 git 已有的登录，步骤见 docs/github-sync.md。";
  if (!st) return null;
  if (!st.enabled) return (
    <Group title="GitHub 私有仓" note={note}>
      <Row stack label="私有仓库地址"><input className="input" aria-label="私有仓库地址" value={url} onChange={(e) => setUrl(e.target.value)} placeholder="git@github.com:<owner>/devpulse-sync.git" /></Row>
      <Row stack label="本机名称" desc="会显示在其他设备上"><input className="input" aria-label="本机名称" value={name} onChange={(e) => setName(e.target.value)} placeholder="例如：书房主机" /></Row>
      <Row label="同步状态" desc="当前未启用"><button className="btn small primary" disabled={busy || !url.trim()} onClick={() => run(async () => { await api.syncConfigure(url, name); await syncNow(); })}>{busy ? "正在验证…" : "启用同步"}</button></Row>
    </Group>
  );
  const others = Object.entries(st.devices);
  return (
    <>
      <Group title="GitHub 私有仓" note={note}>
        <Row label="上次同步" desc={st.last_error && <span className="bad">最近一次失败：{st.last_error}</span>}>{st.last_ok_at ? timeAgo(st.last_ok_at) : "尚未同步"}<button className="btn small" disabled={busy} onClick={() => run(syncNow)}>{busy ? "同步中…" : "立即同步"}</button></Row>
        <Row label="仓库"><code className="clip" title={st.target ?? ""}>{st.target}</code></Row>
        <Row label="本机名称">{st.device_name}</Row>
        <Row label="停用同步" desc="只影响本机，远端仓库和已同步的状态都保留"><button className="link danger" disabled={busy} onClick={async () => {
          if (await confirmDialog("停用多设备同步", <p>仅停用本机同步；远端仓库和已同步的任务状态都会保留。</p>, { danger: true, okText: "停用" })) run(api.syncDisable);
        }}>停用</button></Row>
      </Group>
      <Group title="其他设备">{others.length === 0 ? <Row label={<span className="muted">还没有其他设备</span>} /> : others.map(([id, d]) => <Row key={id} label={d.name || id}>{timeAgo(d.last_push_at)}</Row>)}</Group>
    </>
  );
}
