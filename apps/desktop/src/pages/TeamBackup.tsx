import { useCallback, useEffect, useRef, useState } from "react";
import { api, errText } from "../api";
import { TeamRestore } from "./TeamRestore";

type Status = {
  admin: boolean; initialized: boolean; can_initialize: boolean; current: boolean; managed: boolean; reseal_needed?: boolean;
  health: string; password_set: boolean; created_at: number | null; bytes: number | null;
  members: number; copies: number; holders: { name: string; copies: number; verified_at: number }[];
};
const health: Record<string, string> = {
  empty: "尚未初始化", incomplete: "配置或快照不完整", fenced: "Hub 只读隔离",
  pending: "等待首份回执", limited: "仅一名成员持有", healthy: "多名成员已确认", stale: "快照已超过 24 小时",
};
const done = {
  initialize: "初始化完成，首份快照已在本机解密验证并回执。",
  sync: "本机副本已校验并回执。",
  refresh: "已生成新快照，本机已回执。其他成员将在下次同步后计入。",
  reseal: "已用最新飞书凭据重新封存备份。",
  drill: "演练通过，已验证恢复授权、密钥库和各数据流，未写入线上团队数据。",
};

export function TeamBackup({
  spaceId,
  isOwner = false,
  onOpenMigration,
}: {
  spaceId: string;
  isOwner?: boolean;
  onOpenMigration?: () => void;
}) {
  const [info, setInfo] = useState<Status>();
  const [error, setError] = useState(false);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const [password, setPassword] = useState("");
  const [again, setAgain] = useState("");
  const seq = useRef(0);
  const load = useCallback(async () => {
    const request = ++seq.current;
    try {
      const s = await api.hub<Status>("GET", "/api/replica/status", undefined, spaceId);
      if (!Array.isArray(s.holders) || !s.health) throw new Error();
      if (seq.current === request) { setInfo(s); setError(false); }
    } catch {
      if (seq.current === request) { setInfo(undefined); setError(true); }
    }
  }, [spaceId]);
  useEffect(() => {
    void load();
    const timer = setInterval(load, 60000);
    return () => { clearInterval(timer); seq.current++; };
  }, [load]);
  async function run(action: keyof typeof done) {
    setBusy(true);
    setMessage("");
    setPassword(""); setAgain("");
    try {
      await api.hubBackup(spaceId, action, action === "initialize" || action === "drill" || action === "reseal" ? password : undefined);
      setMessage(done[action]);
    } catch (e) { setMessage(errText(e)); }
    finally { await load(); setBusy(false); }
  }
  const init = info?.can_initialize;
  return <section className="card" style={{ padding: 20, maxWidth: 800, overflow: "auto" }}>
    <div className="team-bar">
      <strong>团队加密备份 · {info ? health[info.health] ?? "状态未知" : error ? "状态不可用" : "正在检查…"}</strong>
      <button className="btn small" disabled={busy} onClick={load}>刷新状态</button>
    </div>
    {error && <p role="alert">无法读取备份状态。请检查登录和网络，并请运维确认 Hub 已升级且支持 replica_backup。</p>}
    {info && <>
      <p><strong>{info.copies} 份副本 · {info.members} 名成员</strong>　恢复主口令{info.password_set ? "已配置" : "未检测到"}</p>
      <p>最近快照　{info.created_at ? new Date(info.created_at).toLocaleString() : "尚未生成"}{info.bytes != null ? " · " + info.bytes.toLocaleString() + " 字节" : info.created_at ? " · 大小未知" : ""}</p>
      {info.holders.map((h, i) => <div className="team-bar" key={i}>
        <span>{h.name} · {h.copies} 份</span><small>最近校验 {new Date(h.verified_at).toLocaleString()}</small>
      </div>)}
      <p className="muted small">只统计最新快照近 24 小时内的客户端校验回执。在线客户端每 15 分钟检查一次，团队数据有变化时，中心每天自动生成新快照，管理员也可随时手动生成。</p>
      {info.current && <div className="team-chips">
        <button className="btn" disabled={busy} onClick={() => run("sync")}>同步到本机</button>
        {info.admin && info.managed && <button className="btn" disabled={busy} onClick={() => run("refresh")}>生成新快照</button>}
      </div>}
      {init && !info.admin && <p>请团队管理员在此初始化备份。</p>}
      {!init && !info.managed && info.admin && <p>已有配置或当前不可写。请按原恢复方案核查，不能覆盖初始化。</p>}
      {info.reseal_needed && <p role="alert"><strong>飞书凭据在上次封存后改过，备份里仍是旧凭据。</strong>{info.admin ? "请在下方输入恢复口令并重新封存。" : "请管理员重新封存备份。"}</p>}
      {info.admin && (init || (info.current && info.managed)) && <>
        <h4>{init ? "初始化团队备份" : "只读恢复演练"}</h4>
        <p className="muted small">{init
          ? "设置至少 12 个字符的口令，再选择新文件保存加密恢复材料。请将文件和口令分开离线保管，丢失任一项都无法通过此方式恢复。"
          : "输入恢复口令，选择本团队的 .dp-recovery 文件。本机验证最新快照，不重建 Hub。"}</p>
        <div style={{ display: "grid", gap: 10, maxWidth: 420 }}>
          <input type="password" autoComplete="off" className="input" aria-label="恢复口令" placeholder="恢复口令" value={password} disabled={busy} onChange={e => setPassword(e.target.value)} />
          {init && <input type="password" autoComplete="off" className="input" aria-label="再次输入口令" placeholder="再次输入口令" value={again} disabled={busy} onChange={e => setAgain(e.target.value)} />}
          <button className="btn primary" disabled={busy || [...password.trim()].length < 12 || (init && password !== again)}
            onClick={() => run(init ? "initialize" : "drill")}>{init ? "保存恢复文件并一键初始化" : "选择恢复文件并演练"}</button>
          {info.reseal_needed && <button className="btn primary" disabled={busy || [...password.trim()].length < 12} onClick={() => run("reseal")}>选择恢复文件并重新封存</button>}
        </div>
      </>}
    </>}
    <TeamRestore spaceId={spaceId} onDone={load} />
    <p role="status">{busy ? "正在处理，请稍候…" : message}</p>
    <hr style={{ margin: "18px 0", border: 0, borderTop: "1px solid var(--border-subtle)" }} />
    <div className="mig-backup-compare">
      <div className="team-bar">
        <strong>换服务器迁移 vs 多端加密备份范围</strong>
        {isOwner && onOpenMigration && (
          <button type="button" className="btn small primary" onClick={onOpenMigration}>
            打开换服务器迁移向导…
          </button>
        )}
      </div>
      <ul className="muted small" style={{ margin: "8px 0 0", paddingLeft: 18, lineHeight: 1.65 }}>
        <li>
          <b>换服务器完整迁移向导（推荐日常搬迁）</b>：由超级管理员冻结旧中心并导出加密 <code>.dpmig</code>，完整覆盖团队/成员（含密码哈希）、项目、知识库、胶囊与<b>全部加密附件对象</b>、共享中心、飞书加密配置/绑定与多端备份密钥材料，自动断开旧中心飞书长连接并在新中心重连。
        </li>
        <li>
          <b>多端加密备份快照（灾备兜底）</b>：覆盖团队元数据、项目、知识库、胶囊、≤256 KiB 小附件、飞书密文与恢复密钥库；<b>不包含</b>成员密码哈希（需设备免密归队或超管 CLI 重设）、共享中心条目与审计日志、&gt;256 KiB 大附件磁盘对象。
        </li>
        <li>
          <b>永不随包迁移项</b>：在线登录令牌（切换新地址后重新登录一次即可）、临时限流/OAuth 状态、以及驻留成员本机的代码仓库与会话全文。
        </li>
      </ul>
    </div>
  </section>;
}
