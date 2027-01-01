import { useCallback, useEffect, useRef, useState } from "react";
import { api, errText, onHubEvent, timeAgo } from "../api";
import { toast, toastError } from "../store";
import { Dialog } from "./Dialog";
import { Icon } from "./Icon";
import { Select, type Option } from "./Select";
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

export interface ResetPasswordResult {
  username: string;
  display_name: string;
  temporary_password: string;
}

/** 管理员重置成员密码后的一次性临时密码展示弹窗（关闭后无法再看）。 */
export function ResetPasswordResultDialog({ result, onClose }: { result: ResetPasswordResult; onClose: () => void }) {
  const [copied, setCopied] = useState<"pw" | "all" | null>(null);
  const copy = async (kind: "pw" | "all") => {
    const text =
      kind === "pw"
        ? result.temporary_password
        : `Miaomo 团队账号已重置\n用户名：${result.username}\n临时密码：${result.temporary_password}\n请登录后在「团队 → 通讯录」点击本人行「改密码」及时修改为个人密码。`;
    try {
      await navigator.clipboard.writeText(text);
      setCopied(kind);
      toast(kind === "pw" ? "已复制临时密码" : "已复制登录信息", `${result.display_name}（@${result.username}）`, "success");
    } catch {
      toast("复制失败，请手动选中复制", undefined, "warn");
    }
  };
  return (
    <Dialog
      title={`已重置 ${result.display_name} 的登录密码`}
      onClose={onClose}
      actions={
        <>
          <button type="button" className="btn" onClick={() => void copy("pw")}>
            <Icon name="copy" size={13} />{copied === "pw" ? "已复制密码" : "复制临时密码"}
          </button>
          <button type="button" className="btn primary" onClick={() => void copy("all")}>
            <Icon name="copy" size={13} />{copied === "all" ? "已复制全部" : "复制发给同事"}
          </button>
          <button type="button" className="btn" onClick={onClose}>关闭</button>
        </>
      }
    >
      <p>该成员原有设备已全部下线，登录锁定已解除。请通过私聊将下方临时密码发给本人，并提醒对方登录后及时修改密码。</p>
      <div className="banner warn small">
        <Icon name="alert" />
        <span className="banner-t">临时密码仅显示这一次，关闭弹窗后无法再次查看。</span>
      </div>
      <div className="field">
        <span>用户名</span>
        <input className="input block mono" type="text" readOnly value={result.username} aria-label="重置账号用户名" />
      </div>
      <div className="field">
        <span>一次性临时密码</span>
        <input className="input block mono" type="text" readOnly value={result.temporary_password} aria-label="一次性临时密码" />
      </div>
    </Dialog>
  );
}

/** 当前成员修改本人登录密码弹窗。 */
export function ChangePasswordDialog({ spaceId, onClose }: { spaceId: string; onClose: () => void }) {
  const [currentPassword, setCurrentPassword] = useState("");
  const [newPassword, setNewPassword] = useState("");
  const [confirmPassword, setConfirmPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const submit = async () => {
    if (!currentPassword) {
      setError("请输入当前密码");
      return;
    }
    if (newPassword.length < 6) {
      setError("新密码至少 6 位");
      return;
    }
    if (newPassword !== confirmPassword) {
      setError("两次输入的新密码不一致");
      return;
    }
    if (newPassword === currentPassword) {
      setError("新密码不能与当前密码相同");
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await api.hub("POST", "/api/auth/change-password", { current_password: currentPassword, new_password: newPassword }, spaceId);
      toast("登录密码已修改", "其他设备需使用新密码重新登录", "success");
      onClose();
    } catch (e) {
      const msg = errText(e);
      setError(msg.includes("404") ? "当前团队中心版本过旧，暂不支持在线修改密码，请先升级 Hub。" : msg);
      setBusy(false);
    }
  };

  return (
    <Dialog
      title="修改本人登录密码"
      onClose={onClose}
      actions={
        <>
          <button type="button" className="btn" onClick={onClose}>取消</button>
          <button type="button" className="btn primary" disabled={busy || !currentPassword || !newPassword || !confirmPassword} onClick={() => void submit()}>
            {busy ? "保存中…" : "确认修改"}
          </button>
        </>
      }
    >
      <p className="muted small">修改成功后当前设备保持登录，你的其他在线设备将自动下线并使用新密码重新登录。</p>
      <label className="field">
        <span>当前密码</span>
        <input
          className="input block"
          type="password"
          autoFocus
          autoComplete="current-password"
          aria-label="当前密码"
          value={currentPassword}
          onChange={(e) => setCurrentPassword(e.target.value)}
        />
      </label>
      <label className="field">
        <span>新密码（至少 6 位）</span>
        <input
          className="input block"
          type="password"
          autoComplete="new-password"
          aria-label="新密码"
          value={newPassword}
          onChange={(e) => setNewPassword(e.target.value)}
        />
      </label>
      <label className="field">
        <span>确认新密码</span>
        <input
          className="input block"
          type="password"
          autoComplete="new-password"
          aria-label="确认新密码"
          value={confirmPassword}
          onChange={(e) => setConfirmPassword(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !busy && currentPassword && newPassword && confirmPassword) void submit();
          }}
        />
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
  const cap = d.no ? ` #H-${d.no}` : "";
  const by = d.role_label ? `（身份：${d.role_label}）` : "";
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
    "member.reset_password": `重置了 ${who} 的登录密码`,
    "member.cli_reset_password": `在服务器上重置了 ${who} 的登录密码`,
    "member.change_password": `${who} 修改了自己的登录密码`,
    "member.delete": `注销 ${who}`,
    "member.leave": `${who} 退出团队`,
    "member.feishu_unbind": `解绑 ${who} 的飞书账号${d.feishu_name ? `「${d.feishu_name}」` : ""}`,
    "member.offboard": "吊销一位成员的全部设备",
    "team.close": "关闭团队",
    "project.bot_bind": `为${project}绑定团队 Bot`,
    "project.bot_unbind": `解除${project}的团队 Bot 绑定`,
    "project.member_add": `将 ${who} 加入${project}（${ROLE[d.to] ?? d.to}）`,
    "project.member_role": `将${project}的 ${who} 由${ROLE[d.from] ?? d.from}改为${ROLE[d.to] ?? d.to}`,
    "project.member_remove": `将 ${who} 移出${project}`,
    "kb.prune": `从${project}的共享知识库清理 ${d.count} 篇仓库文档`,
    "kb.prune_skipped": `同步时要清理${project}的 ${d.count} 篇文档，因不是维护者而保留`,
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
    "capsule.cancel": `取消/停止协作胶囊${cap}${by}${why}`,
    "capsule.collab_cancel": `取消协作需求${cap} 及其未完成的子任务${by}`,
    "capsule.agent_stop": `停止子任务${cap} 的本机任务，子任务仍归负责人`,
    "capsule.cancel_denied": `越权尝试取消/停止协作胶囊${cap}，已被服务端拒绝${why}`,
    "capsule.release": `将协作胶囊${cap} 释放回待认领池${by}`,
    "capsule.release_denied": `越权尝试释放协作胶囊${cap}，已被服务端拒绝${why}`,
    "capsule.claim_denied": `越权尝试认领协作胶囊${cap}，已被服务端拒绝${why}`,
    "capsule.accept_denied": `越权尝试接手协作胶囊${cap}，已被服务端拒绝${why}`,
    "capsule.analyze_denied": `越权尝试启动协作胶囊${cap} 的只读分析，已被服务端拒绝${why}`,
    "capsule.execute_denied": `越权尝试确认执行协作胶囊${cap}，已被服务端拒绝${why}`,
    "capsule.delete": `删除待认领胶囊${cap}`,
    "capsule_storage.delete_attachment": `删除胶囊附件${d.filename ? `「${d.filename}」` : ""}`,
    "capsule_storage.policy_updated": "修改胶囊附件的配额与保留策略",
    "capsule_storage.gc": `清理过期与无主附件（${d.removed_attachments ?? 0} 个）`,
    "capsule_storage.purge_capsule": `清空一个胶囊的附件（${d.removed_attachments ?? 0} 个）`,
    "capsule.delete_denied": `越权尝试删除待认领胶囊${cap}，已被服务端拒绝`,
  };
  return map[action] ?? action;
}

/** 可筛选的审计动作，与 Hub 写入的动作一一对应（由测试守护）。 */
const AUDIT_ACTIONS: [group: string, items: [action: string, label: string][]][] = [
  ["协作胶囊", [
    ["capsule.cancel", "取消或停止"],
    ["capsule.collab_cancel", "取消协作需求"],
    ["capsule.agent_stop", "停止本机任务"],
    ["capsule.release", "释放回池"],
    ["capsule.delete", "删除待认领胶囊"],
  ]],
  ["越权被拒", [
    ["capsule.claim_denied", "认领被拒"],
    ["capsule.accept_denied", "接手被拒"],
    ["capsule.analyze_denied", "只读分析被拒"],
    ["capsule.execute_denied", "确认执行被拒"],
    ["capsule.release_denied", "释放被拒"],
    ["capsule.cancel_denied", "取消或停止被拒"],
    ["capsule.delete_denied", "删除被拒"],
  ]],
  ["成员", [
    ["member.join", "加入团队"],
    ["member.role", "修改角色"],
    ["member.disable", "停用"],
    ["member.enable", "启用"],
    ["member.sign_out", "强制下线"],
    ["member.reset_password", "重置密码"],
    ["member.cli_reset_password", "服务器重置密码"],
    ["member.change_password", "修改本人密码"],
    ["member.offboard", "吊销全部设备"],
    ["member.delete", "注销"],
    ["member.leave", "退出团队"],
    ["member.feishu_unbind", "解绑飞书"],
  ]],
  ["超级管理员与团队", [
    ["owner.assigned", "成为超级管理员"],
    ["owner.cli_set", "在服务器上指定"],
    ["owner.transfer_start", "发起移交"],
    ["owner.transfer_accept", "接受移交"],
    ["owner.transfer_decline", "拒绝移交"],
    ["owner.transfer_cancel", "取消移交"],
    ["owner.transfer_expire", "移交过期"],
    ["team.close", "关闭团队"],
  ]],
  ["项目与知识库", [
    ["project.bot_bind", "绑定团队 Bot"],
    ["project.bot_unbind", "解除团队 Bot 绑定"],
    ["project.member_add", "加入项目"],
    ["project.member_role", "修改项目角色"],
    ["project.member_remove", "移出项目"],
    ["kb.prune", "清理共享文档"],
    ["kb.prune_skipped", "清理被保留"],
  ]],
  ["共享中心", [
    ["store.publish", "上架"],
    ["store.version", "发布新版本"],
    ["store.rollback", "回滚版本"],
    ["store.edit", "修改名称或说明"],
    ["store.withdraw", "撤回"],
    ["store.relist", "重新上架"],
    ["store.remove", "下架"],
    ["store.security", "因安全问题下架"],
    ["store.restore", "恢复"],
    ["store.recommend", "推荐"],
    ["store.unrecommend", "取消推荐"],
  ]],
  ["胶囊附件", [
    ["capsule_storage.delete_attachment", "删除附件"],
    ["capsule_storage.purge_capsule", "清空胶囊附件"],
    ["capsule_storage.gc", "清理过期附件"],
    ["capsule_storage.policy_updated", "修改保留策略"],
  ]],
  ["迁移", [
    ["migration.freeze", "冻结旧中心"],
    ["migration.export", "导出迁移包"],
    ["migration.imported", "导入迁移包"],
    ["migration.completed", "完成迁移"],
    ["migration.rollback", "回滚迁移"],
  ]],
];

export const AUDIT_FILTER_OPTIONS: Option[] = [
  { value: "", label: "全部动作" },
  ...AUDIT_ACTIONS.flatMap(([group, items]) => items.map(([value, label]) => ({ value, label, group }))),
];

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
  const [action, setAction] = useState("");
  const [logs, setLogs] = useState<AuditLog[] | null>(null);
  const [more, setMore] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<{ text: string; before?: number; retry: boolean } | null>(null);
  // 切换筛选后，先前请求的迟到结果一律丢弃
  const seq = useRef(0);
  const load = async (before?: number) => {
    const id = ++seq.current;
    setBusy(true);
    setError(null);
    if (!before) {
      setLogs(null);
      setMore(false);
    }
    try {
      const r = await api.hub("GET", `/api/audit?limit=50${action ? `&action=${encodeURIComponent(action)}` : ""}${before ? `&before=${before}` : ""}`, undefined, spaceId);
      if (id !== seq.current) return;
      const page: AuditLog[] = r.logs ?? [];
      // 旧版团队中心会忽略 action 并返回全部记录，不能当成筛选结果展示
      if (action && page.some((l) => l.action !== action)) {
        setError({ text: "团队中心版本过旧，不支持按动作筛选。请先升级团队中心。", retry: false });
        return;
      }
      setLogs((old) => [...(before ? old ?? [] : []), ...page]);
      setMore(!!r.has_more);
    } catch (e) {
      if (id === seq.current) setError({ text: `加载失败：${errText(e)}`, before, retry: true });
    } finally {
      if (id === seq.current) setBusy(false);
    }
  };
  useEffect(() => {
    void load();
    return () => { seq.current++; };
  }, [spaceId, action]);
  const label = AUDIT_FILTER_OPTIONS.find((o) => o.value === action)?.label;
  return (
    <Dialog title="审计日志" wide onClose={onClose}>
      <p className="muted small">{isAdmin ? "记录成员、项目、胶囊与共享中心的操作，不能修改或删除。未加入项目的专属条目只显示下架记录。" : "这里显示与你和你所在项目相关的操作。"}</p>
      <div className="audit-filter">
        <Select label="动作" value={action} onChange={setAction} options={AUDIT_FILTER_OPTIONS} />
        {action && <button className="link small" onClick={() => setAction("")}>清除筛选</button>}
      </div>
      {!logs && !error && <Loading />}
      {logs?.length === 0 && <p className="muted audit-none" role="status">{action ? `没有「${label}」记录` : "暂无记录"}</p>}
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
      {error && <div className="banner warn" role="alert"><Icon name="alert" /><span className="banner-t">{error.text}</span>{error.retry && <button className="btn small" onClick={() => load(error.before)}>重试</button>}</div>}
      {more && !error && <button className="btn small" disabled={busy} onClick={() => load(logs!.at(-1)!.seq)}>{busy ? "加载中…" : "加载更早的记录"}</button>}
    </Dialog>
  );
}
