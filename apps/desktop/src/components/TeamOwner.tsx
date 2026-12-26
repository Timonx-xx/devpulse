import { useCallback, useEffect, useState } from "react";
import { api, errText, onHubEvent, timeAgo } from "../api";
import { toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Loading } from "./Status";

interface Transfer { id: string; from_user: string; from_name: string | null; to_user: string; to_name: string | null; expires_at: number }

/** 待处理的超级管理员移交，仅发起人与接收人可见。旧 Hub 无此接口，静默不显示。 */
export function OwnerTransferBanner({ spaceId, me, onRelogin }: { spaceId: string; me?: string; onRelogin: () => void }) {
  const [t, setT] = useState<Transfer | null>(null);
  const [busy, setBusy] = useState(false);
  const load = useCallback(() => {
    api.hub("GET", "/api/team/owner/transfer", undefined, spaceId).then((r) => setT(r?.transfer ?? null)).catch(() => setT(null));
  }, [spaceId]);
  useEffect(() => {
    load();
    const un = onHubEvent((ev) => {
      if (ev.space_id === spaceId && (ev.kind === "event" || (ev.kind === "signal" && ev.topic === "contacts.updated"))) load();
    });
    window.addEventListener("dp-owner-transfer", load);
    return () => { un.then((f) => f()); window.removeEventListener("dp-owner-transfer", load); };
  }, [load, spaceId]);
  if (!t) return null;
  const incoming = t.to_user === me;
  const act = async (action: "accept" | "decline" | "cancel") => {
    setBusy(true);
    try {
      await api.hub("POST", "/api/team/owner/transfer", { action, id: t.id }, spaceId);
      if (action === "accept") {
        toast("已接任超级管理员", "请重新登录", "success");
        return onRelogin();
      }
      toast(action === "decline" ? "已拒绝移交" : "已取消移交", undefined, "success");
      load();
    } catch (e) {
      toastError(e);
      load();
    } finally {
      setBusy(false);
    }
  };
  const hours = Math.max(1, Math.ceil((t.expires_at - Date.now()) / 3_600_000));
  return (
    <div className="banner">
      <Icon name="shield" />
      <span className="banner-t">
        {incoming ? `${t.from_name ?? "超级管理员"} 请你接任超级管理员，接受后双方需重新登录` : `等待 ${t.to_name ?? "对方"} 接受超级管理员移交`}
        （{hours} 小时内有效）
      </span>
      {incoming ? (
        <>
          <button className="btn small" disabled={busy} onClick={() => act("decline")}>拒绝</button>
          <button className="btn small primary" disabled={busy} onClick={() => act("accept")}>接受</button>
        </>
      ) : <button className="btn small" disabled={busy} onClick={() => act("cancel")}>取消移交</button>}
    </div>
  );
}

export function TransferDialog({ spaceId, user, onClose }: { spaceId: string; user: { id: string; display_name: string }; onClose: () => void }) {
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const submit = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.hub("POST", "/api/team/owner/transfer", { action: "start", to_user_id: user.id, password }, spaceId);
      toast("已发起移交", `等待 ${user.display_name} 接受`, "success");
      window.dispatchEvent(new Event("dp-owner-transfer"));
      onClose();
    } catch (e) {
      setError(errText(e));
      setBusy(false);
    }
  };
  return (
    <Dialog title={`移交超级管理员给 ${user.display_name}`} onClose={onClose} actions={
      <>
        <button className="btn" onClick={onClose}>取消</button>
        <button className="btn primary" disabled={!password || busy} onClick={submit}>发起移交</button>
      </>
    }>
      <p>对方在 72 小时内接受后生效。你将保留管理员身份，双方需重新登录。</p>
      <label className="field">
        <span>你的登录密码</span>
        <input className="input block" type="password" autoFocus autoComplete="current-password" value={password}
          onChange={(e) => setPassword(e.target.value)} onKeyDown={(e) => { if (e.key === "Enter" && password && !busy) void submit(); }} />
      </label>
      {error && <p className="danger small" role="alert">{error}</p>}
    </Dialog>
  );
}

interface AuditLog { seq: number; target_id: string; at: number; actor_name: string; action: string; target_kind: string; detail: Record<string, any> }

const ROLE: Record<string, string> = { admin: "管理员", member: "成员", maintainer: "维护者", developer: "成员" };

/** 一条审计记录的中文描述；未知动作原样显示，不隐藏。 */
export function auditText({ action, detail: d }: Pick<AuditLog, "action" | "detail">): string {
  const who = d.name ?? "已注销成员";
  const item = `「${d.name ?? "未知条目"}」`;
  const project = `项目「${d.project_name ?? "未知"}」`;
  const why = d.reason ? `，理由：${d.reason}` : "";
  const warned = d.warnings ? `，含 ${d.warnings} 条安全提醒` : "";
  const map: Record<string, string> = {
    "owner.assigned": `${who} 成为超级管理员`,
    "owner.cli_set": `在服务器上将超级管理员设为 ${who}`,
    "owner.transfer_start": `发起移交，接收人 ${who}`,
    "owner.transfer_accept": `${who} 接任超级管理员`,
    "owner.transfer_decline": `${who} 拒绝接任超级管理员`,
    "owner.transfer_cancel": "取消超级管理员移交",
    "owner.transfer_expire": "超级管理员移交已过期",
    "member.join": `${who} 加入团队（${ROLE[d.role] ?? d.role}）`,
    "member.role": `将 ${who} 由${ROLE[d.from] ?? d.from}改为${ROLE[d.to] ?? d.to}`,
    "member.disable": `停用 ${who}`,
    "member.enable": `启用 ${who}`,
    "member.sign_out": `将 ${who} 强制下线`,
    "member.delete": `注销 ${who}`,
    "member.leave": `${who} 退出团队`,
    "member.offboard": "吊销一位成员的全部设备",
    "team.close": "关闭团队",
    "project.member_add": `将 ${who} 加入${project}（${ROLE[d.to] ?? d.to}）`,
    "project.member_role": `将${project}的 ${who} 由${ROLE[d.from] ?? d.from}改为${ROLE[d.to] ?? d.to}`,
    "project.member_remove": `将 ${who} 移出${project}`,
    "store.publish": `上架 ${item}${warned}`,
    "store.version": `发布 ${item} 第 ${d.version} 版${warned}`,
    "store.rollback": `将 ${item} 回滚到第 ${d.from} 版，作为第 ${d.version} 版发布${warned}`,
    "store.edit": `修改 ${item} 的名称或说明`,
    "store.withdraw": `撤回 ${item}`,
    "store.relist": `重新上架 ${item}`,
    "store.remove": `下架 ${item}（${d.author_name}）${why}`,
    "store.security": `将 ${item}（${d.author_name}）标为安全问题并下架${why}`,
    "store.restore": `恢复 ${item}`,
    "store.recommend": `推荐 ${item}`,
    "store.unrecommend": `取消推荐 ${item}`,
    "migration.freeze": `只读冻结团队中心以准备迁移${d.target_hub_url ? `（目标：${d.target_hub_url}）` : ""}`,
    "migration.export": `导出加密整站迁移包（${d.bundle_id ?? ""}）`,
    "migration.imported": `导入整站迁移包并完成校验（${d.bundle_id ?? ""}）`,
    "migration.completed": `完成迁移并封存旧团队中心${d.target_hub_url ? `（新地址：${d.target_hub_url}）` : ""}`,
    "migration.rollback": "回滚解冻旧团队中心并恢复服务",
    "capsule.cancel": `取消/停止协作胶囊${d.no ? ` #H-${d.no}` : ""}${d.role_label ? `（身份：${d.role_label}）` : ""}${why}`,
    "capsule.cancel_denied": `越权尝试取消/停止协作胶囊${d.no ? ` #H-${d.no}` : ""}，已被服务端拒绝${why}`,
    "capsule.release": `将协作胶囊${d.no ? ` #H-${d.no}` : ""} 释放回待认领池`,
    "capsule.release_denied": `越权尝试释放协作胶囊${d.no ? ` #H-${d.no}` : ""}，已被服务端拒绝`,
    "capsule.delete": `删除待认领胶囊${d.no ? ` #H-${d.no}` : ""}`,
    "capsule.delete_denied": `越权尝试删除待认领胶囊${d.no ? ` #H-${d.no}` : ""}，已被服务端拒绝`,
  };
  return map[action] ?? action;
}

/** 单个共享中心条目的操作记录；可见范围由服务端决定。 */
export function ItemAudit({ spaceId, itemId }: { spaceId: string; itemId: string }) {
  const [logs, setLogs] = useState<AuditLog[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    api.hub("GET", `/api/audit?limit=200&target=${encodeURIComponent(itemId)}`, undefined, spaceId).then(
      // 旧版团队中心会忽略 target，这里再过滤一次
      (r) => live && setLogs((r.logs ?? []).filter((l: AuditLog) => l.target_id === itemId)), (e) => live && setError(errText(e)));
    return () => { live = false; };
  }, [spaceId, itemId]);
  if (error) return <p role="alert">{error}</p>;
  if (!logs) return <Loading />;
  if (!logs.length) return <p className="muted">没有你能查看的操作记录。作者、项目成员与管理员可以查看。</p>;
  return (
    <ul className="audit-list">
      {logs.map((l) => (
        <li key={l.seq}><span><b>{l.actor_name}</b> {auditText(l)}</span><time title={new Date(l.at).toLocaleString()}>{timeAgo(l.at)}</time></li>
      ))}
    </ul>
  );
}

export function AuditDialog({ spaceId, isAdmin, onClose }: { spaceId: string; isAdmin: boolean; onClose: () => void }) {
  const [logs, setLogs] = useState<AuditLog[] | null>(null);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const load = async (before?: number) => {
    setBusy(true);
    try {
      const r = await api.hub("GET", `/api/audit?limit=50${before ? `&before=${before}` : ""}`, undefined, spaceId);
      setLogs((old) => [...(before ? old ?? [] : []), ...(r.logs ?? [])]);
      setMore(!!r.has_more);
      setError(null);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  };
  useEffect(() => { void load(); }, [spaceId]);
  return (
    <Dialog title="审计日志" wide onClose={onClose}>
      <p className="muted small">{isAdmin ? "记录成员、项目与共享中心的管理操作，不能修改或删除。未加入项目的专属条目只显示下架记录。" : "这里显示与你和你所在项目相关的管理操作。"}</p>
      {error && <div className="banner warn"><Icon name="alert" /><span className="banner-t">{error}</span><button className="btn small" onClick={() => load()}>重试</button></div>}
      {!logs && !error && <Loading />}
      {logs?.length === 0 && <p className="muted">暂无记录</p>}
      {!!logs?.length && (
        <ul className="audit-list">
          {logs.map((l) => (
            <li key={l.seq}>
              <span><b>{l.actor_name}</b> {auditText(l)}</span>
              <time title={new Date(l.at).toLocaleString()}>{timeAgo(l.at)}</time>
            </li>
          ))}
        </ul>
      )}
      {more && <button className="btn small" disabled={busy} onClick={() => load(logs!.at(-1)!.seq)}>加载更早的记录</button>}
    </Dialog>
  );
}
