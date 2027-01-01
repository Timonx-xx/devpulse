import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { actions, toast, toastError } from "../store";
import { confirmDialog } from "./Modals";
import { Icon } from "./Icon";

type SetupAction = "install" | "login";

const POLL_MS = 3000;
const WATCH_MS = 10 * 60_000;

/** 终端里安装或登录时，窗口回到前台或每 3 秒静默检测一次，完成后立即刷新，无需手动点「重新检测」。 */
function useAutoRecheck(agentId: string, action: SetupAction, done: () => void) {
  const stop = useRef<() => void>(() => {});
  useEffect(() => () => stop.current(), [agentId, action]);
  const start = () => {
    stop.current();
    let live = true;
    let checking = false;
    const until = Date.now() + WATCH_MS;
    const check = async () => {
      if (!live || checking) return;
      if (Date.now() > until) return end();
      checking = true;
      try {
        const ok = action === "install"
          ? (await actions.scanAgents(true)).some((a) => a.id === agentId && a.found)
          : (await api.agentProbe(agentId)).ok;
        if (ok && live) { end(); done(); }
      } catch { /* 下一轮再试 */ } finally { checking = false; }
    };
    const timer = setInterval(() => void check(), POLL_MS);
    const onFocus = () => void check();
    window.addEventListener("focus", onFocus);
    const end = () => { live = false; clearInterval(timer); window.removeEventListener("focus", onFocus); };
    stop.current = end;
  };
  return { start, stop: () => stop.current() };
}

export function AgentSetup({ agentId, action, hint, onRefresh }: {
  agentId: string; action: SetupAction; hint: string; onRefresh?: () => void | Promise<void>;
}) {
  const label = action === "install" ? "安装" : "登录";
  const [plan, setPlan] = useState<{ id: string; action: SetupAction; command: string } | null>(null);
  const [direct, setDirect] = useState<{ id: string; command: string } | null>(null);
  const [busy, setBusy] = useState<"terminal" | "direct" | null>(null);
  const watch = useAutoRecheck(agentId, action, () => {
    toast(action === "install" ? "已检测到安装完成" : "登录成功，Agent 已就绪", undefined, "success");
    void onRefresh?.();
  });
  useEffect(() => {
    let live = true;
    setPlan(null);
    setDirect(null);
    api.agentSetupCommand(agentId, action).then((command) => {
      if (live && typeof command === "string") setPlan({ id: agentId, action, command });
    }, () => {});
    if (action === "install") {
      void api.agentInstallCommand?.(agentId)?.then((command) => {
        if (live && typeof command === "string") setDirect({ id: agentId, command });
      }, () => {});
    }
    return () => { live = false; };
  }, [agentId, action]);
  const command = plan?.id === agentId && plan.action === action ? plan.command : null;
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(command || hint);
      toast("已复制" + label + "指引", "完成后会自动重新检测", "success");
      watch.start();
    } catch { toast("复制失败", "请手动选中命令复制", "warn"); }
  };
  const settle = async () => {
    watch.stop();
    const list = await actions.scanAgents(true);
    if (onRefresh) await onRefresh();
    else if (list.some((a) => a.id === agentId && a.found)) {
      const result = await api.agentProbe(agentId);
      toast(result.ok ? "Agent 已就绪" : "请检查登录状态", result.error ?? agentId, result.ok ? "success" : "warn");
    }
  };
  const run = async () => {
    if (busy || !command) return;
    setBusy("terminal");
    try {
      const ok = await confirmDialog(`在系统终端中${label} ${agentId}？`, <>
        <p>将以当前用户身份运行以下命令。{action === "install" ? "安装会下载软件并更改本机环境。" : "请在终端或浏览器中完成官方登录。"}</p>
        <pre className="agent-setup-preview">{command}</pre>
        <p className="muted small">完成后会自动重新检测，无需回来手动刷新。</p>
      </>, { okText: "打开终端并执行" });
      if (!ok) return;
      watch.start();
      try { await api.agentSetupRun(agentId, action); }
      catch (e) { toastError(e, "终端执行未完成"); return; }
      await settle();
    } catch (e) { toastError(e, "刷新 Agent 状态失败"); }
    finally { setBusy(null); }
  };
  const install = async () => {
    if (busy || !direct) return;
    setBusy("direct");
    try {
      const ok = await confirmDialog(`安装 ${agentId}？`, <>
        <p>将在后台运行以下命令，不需要打开终端，也不会请求管理员权限。</p>
        <pre className="agent-setup-preview">{direct.command}</pre>
      </>, { okText: "安装" });
      if (!ok) return;
      const res = await api.agentInstall(agentId);
      if (!res.ok) { toast("安装未完成", res.error ?? "可改用「在终端执行」查看详情", "error"); return; }
      toast(`${res.name} 已安装`, res.after_version ? `版本 ${res.after_version}，接下来请登录` : "接下来请登录", "success");
      await settle();
    } catch (e) { toastError(e, "安装失败"); }
    finally { setBusy(null); }
  };
  return (
    <div className="agent-setup">
      <span className="muted">{label}</span>
      <code>{command || hint}</code>
      <button type="button" className="btn small" onClick={copy} aria-label={`复制${label}指引`}><Icon name="copy" size={12} />复制</button>
      {command && <button type="button" className="btn small" disabled={!!busy} onClick={run}><Icon name="terminal" size={13} />{busy === "terminal" ? "等待终端…" : "在终端执行"}</button>}
      {direct?.id === agentId && action === "install" && (
        <button type="button" className="btn small primary" disabled={!!busy} onClick={install}>{busy === "direct" ? <><span className="spin" />安装中…</> : "直接安装"}</button>
      )}
    </div>
  );
}
