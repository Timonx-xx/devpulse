import { useState } from "react";
import { api, errText, type HubRestoreResult } from "../api";

/** 服务器丢失后，用本机快照和恢复文件在空白 Hub 上重建团队。 */
export function TeamRestore({ spaceId, onDone }: { spaceId: string; onDone?: () => void }) {
  const [url, setUrl] = useState("");
  const [setup, setSetup] = useState("");
  const [password, setPassword] = useState("");
  const [open, setOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [result, setResult] = useState<HubRestoreResult>();

  async function run() {
    setBusy(true);
    setError("");
    try {
      setResult(await api.hubRestore(spaceId, url.trim(), password, setup.trim()));
      setPassword("");
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  }

  if (result) {
    const text = result.accounts.map((a) => `${a.display_name}\t${a.username}\t${a.password}`).join("\n");
    return (
      <div role="status">
        <p>
          <strong>团队已重建</strong>，数据截至 {new Date(result.snapshot_at).toLocaleString()}。
          {result.switched ? "本机已连接新中心。" : "请在「更换中心地址」填入新地址，并用下面的新密码登录。"}
        </p>
        <p>原密码不在备份里，每位成员需要用新密码登录。关闭后无法再次查看，请先复制并分别发给本人：</p>
        <table className="small">
          <thead><tr><th>成员</th><th>用户名</th><th>新密码</th></tr></thead>
          <tbody>
            {result.accounts.map((a) => (
              <tr key={a.username}><td>{a.display_name}</td><td>{a.username}</td><td><code>{a.password}</code></td></tr>
            ))}
          </tbody>
        </table>
        <div className="team-chips">
          <button type="button" className="btn" onClick={() => navigator.clipboard.writeText(text)}>复制全部</button>
          <button type="button" className="btn primary" onClick={() => { setResult(undefined); onDone?.(); }}>已保存，关闭</button>
        </div>
      </div>
    );
  }
  if (!open) {
    return <button type="button" className="link" onClick={() => setOpen(true)}>服务器丢失？从备份重建团队中心</button>;
  }
  return (
    <div>
      <strong>从备份重建团队中心</strong>
      <p className="muted small">
        先部署一个全新的空白 Hub，再用本机的备份快照、.dp-recovery 文件和恢复口令重建。
        旧服务器仍能运行时，请改用换服务器迁移，数据更完整。共享中心、审计日志和大附件不在备份中。
      </p>
      <div style={{ display: "grid", gap: 10, maxWidth: 420 }}>
        <input className="input" aria-label="新 Hub 地址" placeholder="新 Hub 地址，如 https://hub.example.com" value={url} disabled={busy} onChange={(e) => setUrl(e.target.value)} />
        <input className="input" type="password" autoComplete="off" aria-label="新 Hub 初始化口令" placeholder="新 Hub 初始化口令（没有设置则留空）" value={setup} disabled={busy} onChange={(e) => setSetup(e.target.value)} />
        <input className="input" type="password" autoComplete="off" aria-label="备份恢复口令" placeholder="备份恢复口令" value={password} disabled={busy} onChange={(e) => setPassword(e.target.value)} />
        <button type="button" className="btn primary" disabled={busy || !url.trim() || !password.trim()} onClick={run}>
          {busy ? "正在重建，请勿关闭…" : "选择恢复文件并重建"}
        </button>
      </div>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}
