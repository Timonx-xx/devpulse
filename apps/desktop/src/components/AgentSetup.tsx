import { useEffect, useState } from "react";
import { api } from "../api";
import { actions, toast, toastError } from "../store";
import { confirmDialog } from "./Modals";
import { Icon } from "./Icon";

type SetupAction = "install" | "login";

export function AgentSetup({ agentId, action, hint, onRefresh }: {
  agentId: string; action: SetupAction; hint: string; onRefresh?: () => void | Promise<void>;
}) {
  const label = action === "install" ? "安装" : "登录";
  const [plan, setPlan] = useState<{ id: string; action: SetupAction; command: string } | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let live = true;
    setPlan(null);
    api.agentSetupCommand(agentId, action).then((command) => {
      if (live && typeof command === "string") setPlan({ id: agentId, action, command });
    }, () => {});
    return () => { live = false; };
  }, [agentId, action]);
  const command = plan?.id === agentId && plan.action === action ? plan.command : null;
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(command || hint);
      toast("已复制" + label + "指引", undefined, "success");
    } catch { toast("复制失败", "请手动选中命令复制", "warn"); }
  };
  const run = async () => {
    if (busy || !command) return;
    setBusy(true);
    try {
      const ok = await confirmDialog(`在系统终端中${label} ${agentId}？`, <>
        <p>将以当前用户身份运行以下命令。{action === "install" ? "安装会下载软件并更改本机环境。" : "请在终端或浏览器中完成官方登录。"}</p>
        <pre className="agent-setup-preview">{command}</pre>
        <p className="muted small">命令结束后自动重新检测。交互式程序请在操作完成后退出。</p>
      </>, { okText: "打开终端并执行" });
      if (!ok) return;
      try { await api.agentSetupRun(agentId, action); }
      catch (e) { toastError(e, "终端执行未完成"); }
      const list = await actions.scanAgents(true);
      if (onRefresh) await onRefresh();
      else if (list.some((a) => a.id === agentId && a.found)) {
        const result = await api.agentProbe(agentId);
        toast(result.ok ? "Agent 已就绪" : "请检查登录状态", result.error ?? agentId, result.ok ? "success" : "warn");
      }
    } catch (e) { toastError(e, "刷新 Agent 状态失败"); }
    finally { setBusy(false); }
  };
  return (
    <div className="agent-setup">
      <span className="muted">{label}</span>
      <code>{command || hint}</code>
      <button type="button" className="btn small" onClick={copy} aria-label={`复制${label}指引`}><Icon name="copy" size={12} />复制</button>
      {command && <button type="button" className="btn small" disabled={busy} onClick={run}><Icon name="terminal" size={13} />{busy ? "等待终端…" : "在终端执行"}</button>}
    </div>
  );
}
