import { useCallback, useEffect, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { toast, toastError, useStore } from "../store";
import { TTL_OPTIONS } from "../botConnect";
import { Dialog } from "./Dialog";
import { Group, Row } from "./Form";
import { Icon } from "./Icon";
import { confirmDialog, promptDialog } from "./Modals";
import { Select } from "./Select";
import type { AccountBot } from "./PrivateBots";

type Device = { id: string; name: string; os: string; online: boolean; last_seen_at: number; self: boolean; fingerprint: string; allowed: boolean; last_used_at?: number | null; changed: boolean };
type Phone = { id: string; name: string; created_at: number; last_used_at?: number | null };
type Connector = { bot: string; name: string; bot_pub_key: string; enabled: boolean; last_used_at?: number | null; clients?: string | null };
type RemoteAgent = { id: string; name: string; found: boolean; enabled: boolean; version?: string | null; installable: boolean; queued: boolean };
type RemoteStatus = { name: string; app: string; agents: RemoteAgent[]; projects: { id: string; name: string }[] };
type RemoteVersion = { id: string; latest?: string | null; has_update: boolean; can_upgrade: boolean };

const call = <T,>(action: string, data: object) => invoke<T>("remote_access", { action, data });
const when = (t?: number | null) => (t ? new Date(t).toLocaleString() : "从未");

/** 设置 → Bot：我的其他电脑、手机签批与远程 MCP。都依赖团队 Hub 中转密文。 */
export function RemoteAccess({ accountBots, onAuthorize }: { accountBots: AccountBot[]; onAuthorize: (bot: AccountBot) => void }) {
  const spaces = (useStore((s) => s.spaces) ?? []).filter((s) => s.kind === "team");
  const [picked, setPicked] = useState("");
  const space = spaces.find((s) => s.id === picked)?.id ?? spaces[0]?.id;
  if (!space) {
    return (
      <Group title="远程使用">
        <Row label="管理其他电脑、手机签批、远程 MCP" desc="这些功能通过团队 Hub 传递加密消息，登录团队后可用" />
      </Group>
    );
  }
  return (
    <div data-testid="remote-access">
      {spaces.length > 1 && (
        <Group title="远程使用">
          <Row label="使用哪个团队 Hub"><Select label="团队 Hub" value={space} options={spaces.map((s) => ({ value: s.id, label: s.name }))} onChange={setPicked} /></Row>
        </Group>
      )}
      <Devices key={`d${space}`} space={space} accountBots={accountBots.filter((b) => b.space === space)} />
      <Phones key={`p${space}`} space={space} />
      <Connectors key={`m${space}`} space={space} onAuthorize={onAuthorize} />
    </div>
  );
}

function useList<T>(action: string, space: string) {
  const [list, setList] = useState<T[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const alive = useRef(true);
  const load = useCallback(async () => {
    try {
      const v = await call<T[]>(action, { space });
      if (alive.current) { setList(Array.isArray(v) ? v : []); setError(null); }
    } catch (e) { if (alive.current) setError(String(e)); }
  }, [action, space]);
  useEffect(() => { alive.current = true; void load(); return () => { alive.current = false; }; }, [load]);
  return { list, error, load };
}

function Devices({ space, accountBots }: { space: string; accountBots: AccountBot[] }) {
  const { list, error, load } = useList<Device>("devices", space);
  const [open, setOpen] = useState<Device | null>(null);
  const me = list?.find((d) => d.self);
  const others = list?.filter((d) => !d.self) ?? [];
  const allow = async (d: Device, on: boolean) => {
    if (on && !(await confirmDialog(`允许「${d.name}」管理这台电脑的 Agent？`, <>
      <p>请在那台电脑的同一页面核对「本机指纹」是否为 <code>{d.fingerprint}</code>。</p>
      <p>允许后它可以查看、安装、升级和启停这里的 Agent，并给 Bot 授权项目；不能派活、读取文件或改代理。</p>
    </>, { okText: "指纹一致，允许" }))) return;
    try { await call("allow", { space, id: d.id, on, fingerprint: d.fingerprint }); await load(); } catch (e) { toastError(e); }
  };
  const repin = async (d: Device) => {
    if (!(await confirmDialog(`重新信任「${d.name}」？`, <p>它的身份和上次不同，通常是重装过 Miaomo。请确认指纹为 <code>{d.fingerprint}</code>。</p>, { okText: "确认是我的电脑" }))) return;
    try { await call("repin", { space, id: d.id }); await load(); } catch (e) { toastError(e); }
  };
  return (
    <Group title="我的其他电脑" note={me ? <>本机指纹 <code>{me.fingerprint}</code>。默认不接受其他电脑管理，需逐台允许。</> : undefined}>
      {error ? <Row label="暂时无法读取" desc={error}><button type="button" className="btn small" onClick={() => void load()}>重试</button></Row>
        : !list ? <Row label={<span className="muted">正在读取…</span>} />
        : others.length === 0 ? <Row label="还没有其他电脑" desc="在另一台电脑上登录同一个团队账号后会出现在这里" />
        : others.map((d) => (
          <Row key={d.id} label={<>{d.name} <span className={"pill " + (d.online ? "team-st-ok" : "team-st-muted")}>{d.online ? "在线" : "离线"}</span></>}
            desc={d.changed ? "身份已变化，请重新核对" : <>指纹 {d.fingerprint}{d.allowed && d.last_used_at ? ` · 上次管理本机 ${when(d.last_used_at)}` : ""}</>}>
            <div className="agent-detail-val">
              {d.changed ? <button type="button" className="btn small" onClick={() => void repin(d)}>重新信任</button>
                : <button type="button" className="btn small" disabled={!d.online} onClick={() => setOpen(d)}>管理 Agent</button>}
              <label className="ra-allow">允许它管理本机<input type="checkbox" className="switch" aria-label={`允许 ${d.name} 管理本机`} checked={d.allowed} onChange={(e) => void allow(d, e.target.checked)} /></label>
            </div>
          </Row>
        ))}
      {open && <DeviceDialog space={space} device={open} accountBots={accountBots} onClose={() => setOpen(null)} />}
    </Group>
  );
}

function DeviceDialog({ space, device, accountBots, onClose }: { space: string; device: Device; accountBots: AccountBot[]; onClose: () => void }) {
  const [status, setStatus] = useState<RemoteStatus | null>(null);
  const [versions, setVersions] = useState<Record<string, RemoteVersion>>({});
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [all, setAll] = useState(false);
  const [bot, setBot] = useState("");
  const [projects, setProjects] = useState<string[]>([]);
  const [allProjects, setAllProjects] = useState(false);
  const [remote, setRemote] = useState(false);
  const [ttl, setTtl] = useState("30");
  const alive = useRef(true);
  const rpc = useCallback(<T,>(body: object) => call<T>("call", { space, id: device.id, body }), [space, device.id]);
  const load = useCallback(async (refresh = false) => {
    try {
      const s = await rpc<RemoteStatus>({ action: "status", refresh });
      if (alive.current) { setStatus(s); setError(null); }
    } catch (e) { if (alive.current) setError(String(e)); }
  }, [rpc]);
  useEffect(() => {
    alive.current = true;
    void load().then(() => rpc<RemoteVersion[]>({ action: "agent/versions" })).then((v) => {
      if (alive.current && Array.isArray(v)) setVersions(Object.fromEntries(v.map((x) => [x.id, x])));
    }, () => {});
    return () => { alive.current = false; };
  }, [load, rpc]);
  const act = async (key: string, body: object, done: (r: { ok?: boolean; error?: string; queued?: boolean }) => [string, string?, ("success" | "warn")?]) => {
    setBusy(key);
    try {
      const r = await rpc<{ ok?: boolean; error?: string; queued?: boolean }>(body);
      const [t, d, level] = done(r);
      toast(t, d, level ?? "success");
      await load();
    } catch (e) { toastError(e, `${device.name} 未完成操作`); } finally { if (alive.current) setBusy(null); }
  };
  const shown = status?.agents.filter((a) => a.found || (all && a.installable)) ?? [];
  const target = accountBots.find((b) => b.id === bot);
  const grant = () => act("grant", {
    action: "bot/grant", bot, bot_pub_key: target?.bot_pub_key, bot_name: target?.bot_name || "Bot", hosted: target?.hosted === true,
    projects: allProjects ? [] : projects, all_projects: allProjects, remote, max_runtime_mode: "supervised", ttl_days: Number(ttl),
  }, () => ["已授权", `「${target?.bot_name || "Bot"}」可访问 ${device.name} 上的${allProjects ? "所有项目" : ` ${projects.length} 个项目`}`]);
  return (
    <Dialog title={`管理「${device.name}」`} wide onClose={onClose} actions={<button type="button" className="btn primary" onClick={onClose}>完成</button>}>
      {error && <p className="banner warn" role="alert">{error}</p>}
      {!status ? !error && <p className="muted" role="status"><span className="spin" />正在连接…</p> : (
        <div className="ra-dialog">
          <Group title={`Agent · Miaomo ${status.app}`}>
            {shown.map((a) => {
              const v = versions[a.id];
              return (
                <Row key={a.id} label={a.name} desc={!a.found ? "未安装" : a.queued ? "空闲后自动升级" : `${a.version ?? "已安装"}${v?.has_update && v.latest ? ` · 可升级到 ${v.latest}` : ""}`}>
                  <div className="agent-detail-val">
                    {!a.found ? <button type="button" className="btn small" disabled={!!busy} onClick={() => void act(a.id, { action: "agent/install", agent: a.id }, (r) => r.ok ? ["已安装", "请在那台电脑上完成登录"] : ["安装未完成", r.error, "warn"])}>{busy === a.id ? "安装中…" : "安装"}</button> : <>
                      {v?.has_update && v.can_upgrade && !a.queued && <button type="button" className="btn small" disabled={!!busy} onClick={() => void act(a.id, { action: "agent/upgrade", agent: a.id }, (r) => r.queued ? ["等任务结束后升级"] : ["正在升级"])}>空闲时升级</button>}
                      <button type="button" className="btn small" disabled={!!busy} onClick={() => void act(a.id, { action: "agent/probe", agent: a.id }, (r) => r.ok ? [`${a.name} 已就绪`] : [`${a.name} 未就绪`, r.error, "warn"])}>{busy === a.id ? "检测中…" : "检测"}</button>
                      <input type="checkbox" className="switch" aria-label={`在 ${device.name} 启用 ${a.name}`} disabled={!!busy} checked={a.enabled} onChange={(e) => void act(a.id, { action: "agent/toggle", agent: a.id, enabled: e.target.checked }, () => ["已更新"])} />
                    </>}
                  </div>
                </Row>
              );
            })}
            {!all && status.agents.some((a) => a.installable && !a.found) && <Row label=""><button type="button" className="btn ghost small" onClick={() => setAll(true)}>显示可安装的 Agent</button></Row>}
          </Group>
          {accountBots.length > 0 && (
            <Group title="给 Bot 授权" note="只在那台电脑上生效，到期自动收回；每步操作仍需你审批。">
              <Row label="Bot"><Select label="Bot" value={bot} options={accountBots.map((b) => ({ value: b.id, label: b.bot_name || "Bot", hint: b.fingerprint ?? undefined }))} onChange={setBot} /></Row>
              <Row label="授权所有项目" desc="包括那台电脑以后新增的项目"><input type="checkbox" className="switch" aria-label="授权那台电脑的所有项目" checked={allProjects} onChange={(e) => setAllProjects(e.target.checked)} /></Row>
              {!allProjects && <Row label="项目" stack>
                <div className="ra-projects">
                  {status.projects.length === 0 ? <span className="muted">那台电脑还没有项目</span> : status.projects.map((p) => (
                    <label key={p.id}><input type="checkbox" checked={projects.includes(p.id)} onChange={(e) => setProjects((l) => e.target.checked ? [...l, p.id] : l.filter((x) => x !== p.id))} />{p.name}</label>
                  ))}
                </div>
              </Row>}
              <Row label="允许它在那台电脑开任务"><input type="checkbox" className="switch" aria-label="允许它在那台电脑开任务" checked={remote} onChange={(e) => setRemote(e.target.checked)} /></Row>
              <Row label="有效期">
                <div className="agent-detail-val">
                  <Select label="有效期" value={ttl} options={TTL_OPTIONS} onChange={setTtl} />
                  <button type="button" className="btn small primary" disabled={!!busy || !target?.bot_pub_key || (!allProjects && projects.length === 0)} onClick={() => void grant()}>{busy === "grant" ? "授权中…" : "授权"}</button>
                </div>
              </Row>
            </Group>
          )}
        </div>
      )}
    </Dialog>
  );
}

function Phones({ space }: { space: string }) {
  const { list, error, load } = useList<Phone>("phones", space);
  const [pair, setPair] = useState<{ pair: string; qr_svg: string; expires_at: number } | null>(null);
  const [state, setState] = useState("");
  useEffect(() => {
    if (!pair) return;
    const t = setInterval(() => {
      void call<{ state: string; name?: string; error?: string }>("phone_pair_status", { pair: pair.pair }).then((r) => {
        if (r.state === "done") { setPair(null); toast("手机已配对", r.name, "success"); void load(); }
        else if (r.state === "failed") setState(r.error ?? "配对失败");
        else if (r.state === "expired") setState("二维码已过期，请关闭后重新生成");
      }, () => {});
    }, 1500);
    return () => clearInterval(t);
  }, [pair, load]);
  const start = async () => {
    setState("");
    try { setPair(await call("phone_pair", { space })); } catch (e) { toastError(e, "无法生成二维码"); }
  };
  const close = () => { setPair(null); void call("phone_pair_cancel", {}).catch(() => {}); };
  const remove = async (p: Phone) => {
    if (!(await confirmDialog(`移除「${p.name}」？`, "移除后它不能再查看或批准任何请求。", { danger: true, okText: "移除" }))) return;
    try { await call("phone_remove", { space, id: p.id }); await load(); } catch (e) { toastError(e); }
  };
  return (
    <Group title="手机签批" note="待审批的操作会加密发到手机网页，每次批准都由手机私钥签名，电脑核对后才执行。电脑需保持开机；手机不会收到推送，请打开网页查看。">
      {error && <Row label="暂时无法读取" desc={error} />}
      {list?.map((p) => (
        <Row key={p.id} label={p.name} desc={`配对于 ${when(p.created_at)} · 上次签批 ${when(p.last_used_at)}`}>
          <button type="button" className="btn small danger" onClick={() => void remove(p)}>移除</button>
        </Row>
      ))}
      <Row label="用手机批准或拒绝任务请求" desc="手机扫码即可，不用装应用">
        <button type="button" className="btn small" onClick={() => void start()}>{list?.length ? "再配对一部" : "配对手机"}</button>
      </Row>
      {pair && (
        <Dialog title="用手机扫码配对" onClose={close} actions={<button type="button" className="btn" onClick={close}>取消</button>}>
          <div className="ra-qr">
            <div className="feishu-qr-svg" role="img" aria-label="手机配对二维码" dangerouslySetInnerHTML={{ __html: pair.qr_svg }} />
            <p role="status">{state || "等待扫码…用手机相机扫描，10 分钟内有效"}</p>
            <p className="muted small">二维码含配对密钥，请勿截图发给别人。建议扫码后把网页添加到主屏幕。</p>
          </div>
        </Dialog>
      )}
    </Group>
  );
}

function Connectors({ space, onAuthorize }: { space: string; onAuthorize: (bot: AccountBot) => void }) {
  const [list, setList] = useState<Connector[] | null>(null);
  const [url, setUrl] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [code, setCode] = useState<{ bot: string; code: string; expires_at: number } | null>(null);
  const load = useCallback(async () => {
    try {
      const v = await call<{ connectors: Connector[]; url?: string }>("mcp_list", { space });
      setList(v?.connectors ?? []); setUrl(v?.url ?? ""); setError(null);
    } catch (e) { setError(String(e)); }
  }, [space]);
  useEffect(() => { void load(); }, [load]);
  const copy = (text: string, what: string) => navigator.clipboard.writeText(text).then(() => toast(`已复制${what}`, undefined, "success"), toastError);
  const create = async () => {
    const ok = await confirmDialog("创建远程 MCP 连接器？", <>
      <p>claude.ai 等网页和手机客户端可以通过它给你的电脑派活。</p>
      <p>与普通 Bot 不同，<strong>它的密钥由团队 Hub 保管</strong>，Hub 管理员在技术上能看到经过它的任务内容。介意的话请使用普通 Bot。</p>
      <p>它只能访问你随后勾选的项目，也不能替你审批操作。</p>
    </>, { okText: "我了解，继续" });
    if (!ok) return;
    const name = await promptDialog("给连接器起个名字", "Claude", { okText: "创建" });
    if (!name?.trim()) return;
    try {
      const c = await call<{ bot: string; bot_pub_key: string; name: string }>("mcp_create", { space, name: name.trim() });
      await load();
      onAuthorize({ id: c.bot, space, bot_pub_key: c.bot_pub_key, bot_name: c.name, confirmed: true, authorized_locally: false, devices: [], hosted: true });
    } catch (e) { toastError(e, "创建失败"); }
  };
  const connect = async (c: Connector) => {
    try { setCode({ bot: c.bot, ...(await call<{ code: string; expires_at: number }>("mcp_code", { space, id: c.bot })) }); } catch (e) { toastError(e); }
  };
  const enable = async (c: Connector, enabled: boolean) => {
    try { await call("mcp_enable", { space, id: c.bot, enabled }); await load(); if (!enabled) toast("已停用", "已连接的客户端需重新授权", "info"); } catch (e) { toastError(e); }
  };
  return (
    <Group title="远程 MCP" note="让 claude.ai 等只支持远程连接器的客户端给你的电脑派活。删除连接器请在上方「已绑定的 Bot」里吊销。">
      {error && <Row label="暂时无法读取" desc={error}><button type="button" className="btn small" onClick={() => void load()}>重试</button></Row>}
      {list?.map((c) => (
        <Row key={c.bot} label={c.name} desc={`${c.clients ? `已连接 ${c.clients}` : "尚未连接客户端"} · 上次使用 ${when(c.last_used_at)}`}>
          <div className="agent-detail-val">
            <button type="button" className="btn small" disabled={!c.enabled} onClick={() => void connect(c)}>连接客户端</button>
            <input type="checkbox" className="switch" aria-label={`启用 ${c.name}`} checked={c.enabled} onChange={(e) => void enable(c, e.target.checked)} />
          </div>
        </Row>
      ))}
      <Row label="新建连接器" desc="密钥由团队 Hub 保管，只能访问你勾选的项目">
        <button type="button" className="btn small" onClick={() => void create()}>新建</button>
      </Row>
      {code && (
        <Dialog title="连接客户端" onClose={() => { setCode(null); void load(); }} actions={<button type="button" className="btn primary" onClick={() => { setCode(null); void load(); }}>完成</button>}>
          <ol className="ra-steps">
            <li>在客户端的「连接器」里添加自定义连接器，地址填：<div className="ra-copy"><code>{url}</code><button type="button" className="btn small" onClick={() => void copy(url, "地址")}><Icon name="copy" size={12} />复制</button></div></li>
            <li>在打开的授权页填入连接码，{new Date(code.expires_at).toLocaleTimeString()} 前有效，只能用一次：<div className="ra-copy"><code>{code.code}</code><button type="button" className="btn small" onClick={() => void copy(code.code, "连接码")}><Icon name="copy" size={12} />复制</button></div></li>
          </ol>
        </Dialog>
      )}
    </Group>
  );
}
