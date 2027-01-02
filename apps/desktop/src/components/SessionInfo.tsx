import { acceptanceStatus } from "../acceptance";
import { approvalSummaryText, resolvePendingApprovals, type PendingApprovalItem } from "../approvalDock";
import { useEffect, useRef, useState, type ReactNode } from "react";
import { AgentMark } from "./AgentMark";
import { openUrl } from "@tauri-apps/plugin-opener";
import { api, timeAgo, type TaskDetail, type TaskGlance, type TaskSource } from "../api";
import { plainText, useProgress } from "../progress";
import { CopyButton, deliveryOf } from "./DeliveryCard";
import { agentDisplayName } from "../agent";
import { toast, toastError, useStore } from "../store";
import { deliveryUrl } from "../remoteUrl";
import { useExpertFlags } from "../expertMode";
import { resolveTaskExecutionView } from "../taskState";
import { sourceCaption, sourceLabels, taskSource } from "../taskSource";
import { clock, fmtTok, useNow } from "../time";
import { FeishuLogo } from "./SourceBadge";
import { Icon, type IconName } from "./Icon";
import { Menu, MenuItem } from "./Menu";
import { PushConfirmDialog } from "./CommitDialog";
import { useMergeGate } from "./MergeGate";
import { candidateMergeTargets, resolveDisplayMergeTarget, type MergeTargetOption } from "../mergeTarget";
import { effortLabel } from "./ModelPicker";
import { inferEffortFromModel } from "../modelChoice";
import { computeContextOccupancy, DEFAULT_L3_COMPACT_THRESHOLD_PCT, formatContextTokens, formatContextWindow } from "../contextWindow";
import { normalizePlanPayload, summarizeChecklist } from "../taskChecklist";
import { workspaceModeLabel } from "../workspaceMode";

export function ProjectDot({ id }: { id: string | null }) {
  if (!id) return null;
  const hash = Array.from(id).reduce((h, c) => (31 * h + c.charCodeAt(0)) >>> 0, 0);
  return <i aria-hidden="true" className="project-dot" style={{ background: `var(--series-${1 + hash % 8})` }} />;
}

const icons = { desktop: "device", capsule: "link", requirement: "list", snapshot: "archive" } as const;
export function SourceMark({ source }: { source?: TaskSource | null }) {
  if (!source) return null;
  if (source.kind === "feishu") {
    return (
      <span
        className="source-mark source-mark-feishu"
        data-source="feishu"
        title={sourceCaption(source)}
        role="img"
        aria-label={sourceLabels.feishu}
      >
        <FeishuLogo size={14} title={sourceLabels.feishu} />
      </span>
    );
  }
  if (source.kind === "private_bot") {
    const label = source.name?.trim() ? `来自 ${source.name.trim()}` : sourceLabels.private_bot;
    return (
      <span
        className="source-mark source-mark-bot"
        data-source="private_bot"
        title={label}
        role="img"
        aria-label={label}
      >
        <AgentMark engine="bot:" name={source.name ?? undefined} />
      </span>
    );
  }
  const iconName = icons[source.kind];
  if (!iconName) return null;
  return (
    <span
      className="source-mark"
      data-source={source.kind}
      title={sourceLabels[source.kind]}
      role="img"
      aria-label={sourceLabels[source.kind]}
    >
      <Icon name={iconName} size={13} />
    </span>
  );
}

const MODES = ["worktree", "empty_dir", "in_place", "scratch_dir"];

/** 信息区里能直接去的地方；没传的动作不显示按钮。 */
export interface InfoActions {
  changes?: () => void;
  git?: () => void;
  sync?: () => void;
  openProject?: () => void;
  bill?: () => void;
  /** 定位并聚焦底部吸底审批卡。 */
  focusApproval?: () => void;
  /** 推送、合并或重新检测后刷新工作区状态。 */
  refreshed?: () => void;
}

function Row({ icon, lead, title, action, children }: { icon?: IconName; lead?: ReactNode; title?: string; action?: ReactNode; children: ReactNode }) {
  return <div className="ic-row" title={title}><span className="ic-lead">{lead ?? <Icon name={icon!} size={14} />}</span><div className="ic-main">{children}</div>{action}</div>;
}
const RowBtn = ({ icon, label, onClick }: { icon: IconName; label: string; onClick: () => void }) =>
  <button type="button" className="btn icon ghost mini" title={label} aria-label={label} onClick={onClick}><Icon name={icon} size={13} /></button>;

/** 待审批入口卡：任务暂停等待审批时替代旋转的「正在执行」卡，提供直达审批与快捷放行入口。 */
function ApprovalInfoCard({
  items,
  onFocusApproval,
}: {
  items: PendingApprovalItem[];
  onFocusApproval?: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const latest = items.at(-1);
  if (!latest) return null;
  const isDangerous = Boolean(latest.payload?.dangerous);
  const summary = approvalSummaryText(latest.payload);
  const respond = async (decision: "accept" | "decline") => {
    if (busy) return;
    setBusy(true);
    try {
      await api.respondApproval(latest.approvalId, decision);
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="info-card warn" data-testid="session-info-approval" aria-label="等待审批">
      <div className="ic-head">
        <Icon name="shield" size={14} />
        <span className="ic-label">{isDangerous ? "危险操作 · 等待审批" : "等待你的审批"}</span>
        {items.length > 1 && <span className="tag warn">{items.length} 条</span>}
      </div>
      <div className="ic-text" title={summary}><code>{summary}</code></div>
      <div className="ic-acts">
        <button type="button" className="btn small primary" disabled={busy} onClick={() => void respond("accept")}>允许一次</button>
        <button type="button" className="btn small" disabled={busy} onClick={() => void respond("decline")}>拒绝</button>
        {onFocusApproval && (
          <button type="button" className="btn small ghost" onClick={onFocusApproval}>审批卡</button>
        )}
      </div>
    </section>
  );
}

/** 运行中的当前进展，单独成块；计时与进展同源于实时事件，底部附实时进度条。 */
function RunCard({ taskId, elapsed }: { taskId: string; elapsed: number }) {
  const progress = useProgress(taskId, true, "");
  const live = useStore((x) => x.live?.[taskId]);
  const plan = live?.plan ? normalizePlanPayload(live.plan) : null;
  const planSummary = plan ? summarizeChecklist(plan, true) : null;
  const pct = planSummary ? planSummary.percent : 0;
  const indeterminate = !planSummary || pct === 0;
  return <section className="info-card running" aria-label="当前进展">
    <div className="ic-head"><span className="run-dots" aria-hidden="true"><i /><i /><i /></span><span>正在执行</span><b className="ic-time">{clock(elapsed)}</b></div>
    <div className="ic-progress">{progress ? plainText(progress) : "执行中"}</div>
    <div className="ic-bar" aria-hidden="true">
      <div
        className={"ic-bar-fill" + (indeterminate ? " is-indeterminate" : " is-flowing")}
        style={indeterminate ? undefined : { width: `${pct}%` }}
      />
    </div>
  </section>;
}

/** 隔离工作区建不起来时的降级说明，排在改动卡之上，不替代它。 */
function FallbackCard({ detail, projectName, onDone }: { detail: TaskDetail; projectName: string; onDone?: () => void }) {
  const [busy, setBusy] = useState(false);
  const f = detail.workspace_fallback!;
  const id = detail.task.project_id;
  const branch = f.branch || detail.sessions.at(-1)?.branch;
  const recheck = async () => {
    setBusy(true);
    try {
      const pf = (await api.recheckProjectWorktree(id!)).worktree_preflight;
      if (pf && !pf.supported) toast("独立工作区仍不可用", `${projectName}：${pf.reason ?? "继续默认直接改原目录"}`, "warn");
      else toast("独立工作区可用", `${projectName} 之后的新任务默认使用隔离工作区`, "success");
      onDone?.();
    } catch (e) {
      toastError(e, "重新检测独立工作区失败");
    } finally {
      setBusy(false);
    }
  };
  return <section className="info-card warn" aria-label="工作区降级">
    <div className="ic-head"><span>工作区自动降级</span>{branch && <code className="tag warn">{branch}</code>}</div>
    <div className="ic-text" title={f.branch_protection_notice}>{f.reason}</div>
    {id && <button type="button" className="btn small" disabled={busy} onClick={recheck}>{busy ? "检测中…" : "重新检测工作区"}</button>}
  </section>;
}

/** 改动与分支去向：标题写状态，盒子里写分支与实际合并目标（支持切换），底部只给一个最顺手的下一步。 */
function DeliverySection({ detail, glance, remoteUrl, local, machine, act }: {
  detail: TaskDetail; glance?: TaskGlance | null; remoteUrl?: string | null; local: boolean; machine: string; act: InfoActions;
}) {
  const [pushing, setPushing] = useState(false);
  const [targetMenuOpen, setTargetMenuOpen] = useState(false);
  const [targetOptions, setTargetOptions] = useState<MergeTargetOption[] | null>(null);
  const [targetBusy, setTargetBusy] = useState(false);
  const [pendingTarget, setPendingTarget] = useState<string | null>(null);
  const targetBtnRef = useRef<HTMLButtonElement>(null);
  const s = detail.sessions.at(-1)!;
  const branch = (local && glance?.branch) || s.branch;
  const acceptance = useStore((x) => x.briefs?.[detail.task.id]?.acceptance);
  const d = local && glance ? deliveryOf(glance, acceptance) : null;
  const resolvedTarget = resolveDisplayMergeTarget(glance, glance?.project_branch, branch);
  const target = pendingTarget ?? resolvedTarget;
  useEffect(() => {
    setPendingTarget(null);
  }, [detail.task.id, glance?.target_ref, glance?.project_branch, glance?.target_pinned]);
  const merge = useMergeGate(detail, act.refreshed, target);
  if (!d && !branch) return null;
  const changed = !!glance && (glance.files > 0 || glance.additions + glance.deletions > 0);
  const commit = glance?.last_commit;
  const url = d && branch ? deliveryUrl(remoteUrl ?? null, branch, target, d.tone === "pushed") : null;
  const open = url?.includes("/compare/") ? "在浏览器中对比分支" : "在浏览器中打开仓库";
  const label = d?.label ?? (!local ? "远程设备执行" : glance ? "工作区没有改动" : glance === null ? "当前工作区不可用" : "读取改动…");
  const mergeable = local && s.workspace_mode === "worktree" && !!detail.task.project_id && !!branch;
  const canSwitchTarget = mergeable && !!target;
  const otherMergedNote =
    local && glance?.target_pinned && glance.merged_into && target && glance.merged_into !== target && d?.tone !== "merged"
      ? `已合入 ${glance.merged_into}，尚未合入 ${target}`
      : null;
  const openTargetMenu = () => {
    if (!canSwitchTarget || !detail.task.project_id) return;
    setTargetMenuOpen(true);
    setTargetOptions(null);
    void api.gitOverview(`project:${detail.task.project_id}`, null, 1).then(
      (ov) => {
        setTargetOptions(
          candidateMergeTargets(ov?.branches ?? [], branch, {
            currentBranch: ov?.status?.branch ?? glance?.project_branch ?? null,
            preferredTarget: target,
          }),
        );
      },
      () => {
        setTargetOptions(
          target ? [{ name: target, current: target === glance?.project_branch, isDefault: target === "main" || target === "master", checkedOutElsewhere: false }] : [],
        );
      },
    );
  };
  const selectTarget = async (nextTarget: string | null) => {
    setTargetMenuOpen(false);
    if (nextTarget === target && (nextTarget !== null || !glance?.target_pinned)) return;
    setTargetBusy(true);
    if (nextTarget) setPendingTarget(nextTarget);
    try {
      if (typeof api.taskSetMergeTarget === "function") {
        await api.taskSetMergeTarget(detail.task.id, nextTarget);
      }
      act.refreshed?.();
    } catch (e) {
      setPendingTarget(null);
      toastError(e, "切换合并目标分支失败");
    } finally {
      setTargetBusy(false);
    }
  };
  const next: [string, () => void] | null = !local || !glance ? null
    : d?.tone === "dirty" ? (act.changes ? ["看改动", act.changes] : null)
    : d?.tone === "unpushed" ? ["推送分支…", () => setPushing(true)]
    : d?.tone === "pushed" && mergeable && target ? [`合并到 ${target}…`, () => void merge.open(target)]
    : act.git ? [d?.tone === "merged" ? "查看提交图" : "打开代码与分支", act.git] : null;
  return <section className={"info-card" + (d ? " " + d.tone : "")} aria-label="改动与分支">
    <div className="ic-head"><Icon name={!local ? "device" : d?.icon === "gitDirty" || !d ? "diff" : d.icon} size={14} /><span className="ic-label" title={d?.note || undefined}>{label}</span>
      {local && changed && <span className="ic-diff"><b className="add">+{glance.additions.toLocaleString()}</b> <b className="del">−{glance.deletions.toLocaleString()}</b></span>}</div>
    {branch && <div className="branch-box">
      <div><Icon name="branch" size={13} /><code title={branch}>{branch}</code>
        <CopyButton text={branch} label="复制分支名" />
        {url && <button type="button" className="thc-act" title={open} aria-label={open} onClick={() => { openUrl(url).catch(toastError); }}><Icon name="external" size={13} /></button>}</div>
      <div className="muted">
        {canSwitchTarget ? (
          <button
            ref={targetBtnRef}
            type="button"
            className="branch-target-btn"
            disabled={targetBusy}
            aria-haspopup="menu"
            aria-expanded={targetMenuOpen}
            title="点击切换合并目标分支"
            onClick={openTargetMenu}
          >
            <span>合入目标 → {target}</span>
            <Icon name="chevronDown" size={11} />
          </button>
        ) : (
          <span>{target ? `合入目标 → ${target}` : "当前分支"}</span>
        )}
        {commit && <code title={commit.subject}>{commit.short}</code>}
      </div>
    </div>}
    {otherMergedNote && <div className="ic-note">{otherMergedNote}</div>}
    {!local && <div className="ic-note">改动详情仅在执行设备（{machine}）上可见</div>}
    {next && <button type="button" className="btn small" onClick={next[1]}>{next[0]}</button>}
    {targetMenuOpen && targetBtnRef.current && (
      <Menu anchor={{ el: targetBtnRef.current, align: "left" }} onClose={() => setTargetMenuOpen(false)}>
        <div className="menu-caption">切换合并目标分支</div>
        {targetOptions === null ? (
          <div className="menu-caption">正在读取分支…</div>
        ) : targetOptions.length === 0 ? (
          <div className="menu-caption">暂无可切换的本地分支</div>
        ) : (
          targetOptions.map((opt) => (
            <MenuItem
              key={opt.name}
              icon={opt.name === target ? "check" : "branch"}
              onClick={() => void selectTarget(opt.name)}
            >
              <span>
                {opt.name}
                {opt.current ? " · 当前检出" : opt.checkedOutElsewhere ? " · 其他工作区" : ""}
              </span>
            </MenuItem>
          ))
        )}
        {glance?.target_pinned && (
          <>
            <hr />
            <MenuItem icon="swap" onClick={() => void selectTarget(null)}>跟随项目当前分支</MenuItem>
          </>
        )}
      </Menu>
    )}
    {pushing && <PushConfirmDialog target={`task:${detail.task.id}`} onClose={() => setPushing(false)} onPushed={() => act.refreshed?.()} />}
    {merge.dialog}
  </section>;
}

const STATE_TONE: Record<string, string> = { 已完成: "ok", 执行失败: "bad", 等待审批: "warn", 等待确认: "warn", 待处理: "warn", 终止中: "warn" };

/** 右侧栏：降级与进展 → 改动与分支 → 环境 → 上下文与运行，按卡片分组。 */
export function SessionInfo({ detail, project, glance, remoteUrl, close, act = {} }: {
  detail: TaskDetail; project: string; glance?: TaskGlance | null; remoteUrl?: string | null; close: () => void; act?: InfoActions;
}) {
  const { task, turns, usage, sessions, items } = detail;
  const s = sessions.at(-1)!;
  const devices = useStore(x => x.devices);
  const local = useStore(x => x.deviceId) === s.exec_device;
  const agents = useStore(x => x.agents);
  const live = useStore(x => x.live?.[task.id]);
  const pending = useStore(x => x.pendingApprovals);
  const flags = useExpertFlags();
  const pendingApprovals = local ? resolvePendingApprovals(detail, pending).items : [];
  const sessionTurns = turns.filter((t) => t.session_id === s.id);
  const sessionTurnIds = new Set(sessionTurns.map((t) => t.id));
  const last = sessionTurns.at(-1);
  const bill = usage.find((u) => u.turn_id === last?.id);
  const lastModelUsage = usage.findLast((u) => sessionTurnIds.has(u.turn_id) && !!u.model);
  const lastEffortUsage = usage.findLast((u) => sessionTurnIds.has(u.turn_id) && !!u.effort);
  const forkMatch = detail.fork?.source_engine === s.engine ? detail.fork : null;
  const agentCfg = agents.find((a) => a.id === s.engine);
  const acceptance = useStore((x) => x.briefs?.[task.id]?.acceptance);
  const checked = acceptanceStatus(acceptance, task.status);
  const execView = resolveTaskExecutionView(task, s, last, live, null, acceptance);
  const now = useNow(execView.shouldTick);
  const clockNow = execView.isStopping ? (execView.frozenAt ?? now) : now;
  const active = execView.isActiveOrStopping && (last?.status === "running" || last?.status === "waiting_input");
  const displayModel = (active
    ? live?.progress?.model || bill?.model
    : bill?.model || live?.progress?.model) ||
    lastModelUsage?.model ||
    forkMatch?.model ||
    agentCfg?.default_model ||
    null;
  const displayEffort = (active
    ? live?.progress?.effort || bill?.effort
    : bill?.effort || live?.progress?.effort) ||
    lastEffortUsage?.effort ||
    forkMatch?.effort ||
    agentCfg?.default_effort ||
    inferEffortFromModel(displayModel) ||
    null;
  const elapsed = turns.reduce((sum, t) => {
    const end = t.ended_at ?? (active && t === last ? clockNow : null);
    return sum + (end != null && t.started_at != null ? Math.max(0, end - t.started_at) : 0);
  }, 0);
  const src = taskSource(detail);
  const name = src?.name?.trim();
  const status = execView.statusLabel;
  const machine = devices[s.exec_device] || (local ? "本机" : "其他设备");
  const fallback = detail.workspace_fallback;
  const tokens = usage.reduce((n, u) => n + (u.total ?? 0), 0);
  const lastContextUsage =
    (bill && ((bill.last_context ?? 0) > 0 || (bill.peak_context ?? 0) > 0) ? bill : null) ??
    usage.findLast((u) => sessionTurnIds.has(u.turn_id) && ((u.last_context ?? 0) > 0 || (u.peak_context ?? 0) > 0)) ??
    null;
  const contextOccupancy = computeContextOccupancy(lastContextUsage, displayModel);
  const injected = (flags.tokenBill || flags.injectionDetails) ? items?.findLast(i => i.kind === "notice" && i.payload?.type === "knowledge")?.payload : null;
  const docs = injected ? injected.manifest?.injected_count ?? injected.entries?.length ?? 0 : 0;
  return <aside aria-label="会话信息" className="sidepanel session-info">
    <header className="rp-h"><h3>会话信息</h3>
      <button className="btn icon ghost mini" title="关闭" aria-label="关闭会话信息" onClick={close}><Icon name="x" size={14} /></button>
    </header>
    <div className="rp-scroll">
      {fallback && <FallbackCard detail={detail} projectName={project} onDone={act.refreshed} />}
      {pendingApprovals.length > 0 && <ApprovalInfoCard items={pendingApprovals} onFocusApproval={act.focusApproval} />}
      {pendingApprovals.length === 0 && active && last?.status === "running" && !execView.isStopping && <RunCard taskId={task.id} elapsed={last.started_at ? Math.max(0, clockNow - last.started_at) : 0} />}
      <DeliverySection detail={detail} glance={glance} remoteUrl={remoteUrl} local={local} machine={machine} act={act} />
      <section className="info-card" aria-label="环境">
        <h4>环境</h4>
        <Row icon="device" lead={src && <SourceMark source={src} />} title={src ? `来源：${sourceCaption(src)}` : "来源未记录"} action={task.last_activity_at ? <span className="ic-suf">{timeAgo(task.last_activity_at)}</span> : null}>
          <b>{src && src.kind !== "desktop" ? sourceCaption(src) : "桌面端"}</b>{(!src || src.kind === "desktop" || src.kind === "feishu") && <span className="ic-suf">发起</span>}</Row>
        {name && <Row icon="user"><b>{name}</b><span className="ic-suf">发起人</span></Row>}
        <Row lead={<AgentMark engine={s.engine} name={agentDisplayName(s.engine, agents)} />}><b>{agentDisplayName(s.engine, agents)}</b><span className="ic-suf">执行</span></Row>
        <Row icon="device" title={local ? "本机" : "在其他设备上执行，这里只同步状态"} action={act.sync && <RowBtn icon="gear" label="多设备同步设置" onClick={act.sync} />}>
          <b>{machine}</b>{local ? <i className="ic-dot" title="本机" /> : <span className="ic-suf">同步</span>}</Row>
        <Row icon="folder" action={act.openProject && <RowBtn icon="external" label="打开项目目录" onClick={act.openProject} />}><b>{project}</b></Row>
        {MODES.includes(s.workspace_mode) && <Row icon="shield" title={fallback?.reason ?? undefined}><span className="ic-suf">工作区</span><b>{workspaceModeLabel(s.workspace_mode, !!fallback)}</b></Row>}
      </section>
      <section className="info-card" aria-label="上下文与运行">
        <h4>上下文与运行</h4>
        <Row icon="cpu" title="模型">{displayModel ? <code>{displayModel}</code> : <><span className="ic-suf">模型</span><b>未上报</b></>}</Row>
        <Row icon="gauge"><span className="ic-suf">推理强度</span><b className="strong">{effortLabel(displayEffort) || "未上报"}</b></Row>
        {contextOccupancy && (
          <div className="ic-ctx" data-testid="session-context-usage">
            <Row
              icon="layers"
              title={`当前上下文占用 ${contextOccupancy.percent}%（${contextOccupancy.used.toLocaleString()} / ${contextOccupancy.window.toLocaleString()} tokens）`}
            >
              <span className="ic-suf">上下文</span>
              <b className={"strong" + (contextOccupancy.percent >= DEFAULT_L3_COMPACT_THRESHOLD_PCT ? " warn" : "")}>
                {contextOccupancy.percent}%
              </b>
              <span className="ic-suf">
                {formatContextTokens(contextOccupancy.used)} / {formatContextWindow(contextOccupancy.window)}
              </span>
            </Row>
            <div className="ic-bar" aria-hidden="true">
              <div
                className={"ic-bar-fill" + (contextOccupancy.percent >= DEFAULT_L3_COMPACT_THRESHOLD_PCT ? " is-warn" : "")}
                style={{ width: `${Math.min(100, Math.max(contextOccupancy.percent, 2))}%` }}
              />
            </div>
          </div>
        )}
        <hr />
        <Row icon="clock" title={flags.tokenBill ? "状态 · 累计用时 · Token 用量" : "状态 · 累计用时"}><b className={"strong " + ((status === checked?.label ? { ok: "ok", warn: "warn", run: "run", mute: "" }[checked.tone] : STATE_TONE[status]) ?? (active ? "run" : ""))} data-state={status}>{status}</b>
          <span className="ic-suf" data-testid="info-elapsed">{turns.some(t => t.started_at != null) ? ` · ${clock(elapsed)}` : ""}{flags.tokenBill && tokens > 0 ? ` · ${fmtTok(tokens)} Token` : ""}</span></Row>
        {docs > 0 && <button type="button" className="ic-row ic-link" onClick={act.bill} disabled={!act.bill} title="查看本回合的上下文账单"><span className="ic-lead"><Icon name="file" size={14} /></span>
          <span className="ic-main"><b>已注入 {docs} 篇资料</b><span className="ic-suf">· 账单</span></span><Icon name="chevron" size={12} /></button>}
      </section>
    </div>
  </aside>;
}
