import { Select } from "./Select";
import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { api, type TaskDetail } from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { Group, Row } from "./Form";
import { Icon } from "./Icon";
import { confirmDialog } from "./Modals";

export type Binding = {
  id: string;
  space?: string;
  enabled: number;
  endpoint: string;
  sas?: string;
  seen?: number;
  wake_configured?: boolean;
  profile: { name?: string; sub_roles?: string[] };
  projects: { id: string; remote: number }[];
};
type Timing = { task: string; frozen?: number; lease?: number };
type ChannelMode = "local" | "lan" | `relay:${string}`;

const request = <T,>(action: string, data: object = {}) => invoke<T>("private_bot", { action, data });

export function useBotAccess(open: boolean) {
  const [bots, setBots] = useState<Binding[]>([]);
  useEffect(() => {
    if (open) void request<Binding[]>("list").then((list) => setBots(list ?? [])).catch(() => setBots([]));
  }, [open]);
  return bots;
}

export function useBotTimes(active: boolean) {
  const [times, setTimes] = useState<Record<string, Timing>>({});
  useEffect(() => {
    if (!active) return;
    const refresh = () =>
      void request<Timing[]>("times")
        .then((list) => setTimes(Object.fromEntries(list.map((t) => [t.task, t]))))
        .catch(() => {});
    refresh();
    const timer = setInterval(refresh, 1000);
    return () => clearInterval(timer);
  }, [active]);
  return times;
}

function channelBadge(b: Binding, spaces: { id: string; name: string }[]): string | null {
  if (b.space) {
    const name = spaces.find((s) => s.id === b.space)?.name;
    return name ? `${name} · 加密中继` : "加密中继";
  }
  // 默认本机直连不暴露 127.0.0.1
  if (b.endpoint && b.endpoint !== "127.0.0.1") {
    return `局域网 · ${b.endpoint}`;
  }
  return null;
}

export function PrivateBots() {
  const projects = useStore((s) => s.projects) ?? [];
  const spaces = useStore((s) => s.spaces) ?? [];
  const teamSpaces = spaces.filter((s) => s.kind === "team");
  const [bindings, setBindings] = useState<Binding[]>([]);
  const [editing, setEditing] = useState<Binding>();
  const [selected, setSelected] = useState<string[]>([]);
  const [channel, setChannel] = useState<ChannelMode>("local");
  const [lanHost, setLanHost] = useState("");
  const [remote, setRemote] = useState(false);
  const [guide, setGuide] = useState("");
  const [busy, setBusy] = useState(false);
  const [showAdvancedConn, setShowAdvancedConn] = useState(false);
  const [expandedAdv, setExpandedAdv] = useState<Record<string, boolean>>({});

  const refresh = () => request<Binding[]>("list").then((list) => setBindings(list ?? []));

  useEffect(() => {
    void refresh().catch(() => {});
    const timer = setInterval(() => void refresh().catch(() => {}), 3000);
    return () => clearInterval(timer);
  }, []);

  const toggleProject = (projectId: string, checked: boolean) => {
    setSelected((prev) =>
      checked ? (prev.includes(projectId) ? prev : [...prev, projectId]) : prev.filter((id) => id !== projectId),
    );
  };

  const startEditing = (b: Binding) => {
    setEditing(b);
    setSelected(b.projects.map((p) => p.id));
    setRemote(b.projects.some((p) => !!p.remote));
    setGuide("");
  };

  const cancelEditing = () => {
    setEditing(undefined);
    setSelected([]);
    setRemote(false);
  };

  async function reset(b: Binding) {
    if (
      !b.space ||
      !(await confirmDialog(
        "重置加密通道",
        "会清空旧的中继信箱和未读消息，终止未完成任务，并生成新的配对命令。",
      ))
    ) {
      return;
    }
    setBusy(true);
    setGuide("");
    try {
      await request("revoke", { id: b.id });
      setEditing(undefined);
      setGuide(
        await request<string>("invite", {
          space: b.space,
          projects: b.projects.map((p) => p.id),
          remote: b.projects.some((p) => !!p.remote),
        }),
      );
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
      void refresh().catch(toastError);
      void actions.refreshAgents();
    }
  }

  async function run(action: string, b?: Binding) {
    if (
      action === "revoke" &&
      !(await confirmDialog(
        "吊销这个 Bot？",
        "会立即断开连接、停止该 Bot 尚未完成的任务（包含它在本机发起的任务）并删除授权，之后如需使用要重新配对。",
      ))
    ) {
      return;
    }
    const isRelay = channel.startsWith("relay:");
    const space = isRelay ? channel.slice("relay:".length) : null;
    const host = channel === "lan" ? lanHost.trim() : "127.0.0.1";
    if (action === "invite" && channel === "lan" && !host) {
      toast("请填写局域网地址", "输入这台电脑的局域网或 Tailscale IPv4 地址", "warn");
      return;
    }
    setBusy(true);
    try {
      const result = await request<string>(action, {
        id: b?.id,
        sas: b?.sas,
        projects: selected,
        remote,
        host,
        space,
      });
      if (action === "test") toast("唤醒测试已送达", `${String(result)} ms`, "success");
      else if (action === "permissions") {
        toast("权限已更新", "新的项目白名单与本机开任务权限已立即生效", "success");
        setGuide("");
        cancelEditing();
      } else if (action === "confirm") {
        toast("配对已确认", "现在可以向这个 Bot 派活", "success");
      } else if (action === "revoke") {
        toast("已吊销 Bot", "连接已断开，权限已收回", "success");
        if (editing?.id === b?.id) cancelEditing();
        setGuide("");
      } else {
        setGuide(["invite", "wake"].includes(action) ? result : "");
      }
      await refresh();
      await actions.refreshAgents();
    } catch (e) {
      toastError(e);
    } finally {
      setBusy(false);
    }
  }

  const allProjectIds = projects.map((p) => p.id);
  const allSelected = projects.length > 0 && selected.length === projects.length;
  const connOptions = [
    { value: "local", label: "本机直连（默认）" },
    { value: "lan", label: "局域网或 Tailscale" },
    ...teamSpaces.map((s) => ({ value: `relay:${s.id}`, label: `${s.name} · 加密中继` })),
  ];

  return (
    <div className="bot-page">
      <Group
        title="已绑定的 Bot"
        note="仅你本人可用。每个 Bot 只能接触勾选的白名单项目，所有危险操作审批始终留在桌面确认。"
      >
        {bindings.length === 0 ? (
          <Row
            label="还没有绑定 Bot"
            desc="在下方勾选允许访问的项目，点「绑定私人 Bot」即可生成一次性配对命令。"
          />
        ) : (
          bindings.map((b) => {
            const canOpenLocal = b.projects.some((p) => !!p.remote);
            const projNames = b.projects
              .map((p) => projects.find((x) => x.id === p.id)?.name)
              .filter((n): n is string => Boolean(n));
            const extraChannel = channelBadge(b, teamSpaces);
            const advOpen = !!expandedAdv[b.id];
            const isEditingThis = editing?.id === b.id;

            return (
              <div key={b.id} className={"bot-card" + (isEditingThis ? " is-editing" : "")} data-testid={`bot-card-${b.id}`}>
                <div className="bot-card-head">
                  <div className="bot-card-title">
                    <span className="bot-card-name">{b.profile.name || "等待配对"}</span>
                    <span className={"pill " + (b.enabled ? "team-st-ok" : "team-st-warn")}>
                      {b.enabled ? "已连接" : "待确认六位码"}
                    </span>
                    {b.profile.sub_roles?.map((r) => (
                      <span key={r} className="pill">{r}</span>
                    ))}
                    {extraChannel && <span className="pill">{extraChannel}</span>}
                  </div>
                  <div className="bot-card-acts">
                    {!b.enabled && b.sas && (
                      <button type="button" className="btn primary small" disabled={busy} onClick={() => void run("confirm", b)}>
                        核对并确认 {b.sas}
                      </button>
                    )}
                    {!!b.enabled && (
                      <button type="button" className="btn small" disabled={busy} onClick={() => startEditing(b)}>
                        {isEditingThis ? "正在修改" : "修改权限"}
                      </button>
                    )}
                    <button type="button" className="btn small danger" disabled={busy} onClick={() => void run("revoke", b)}>
                      吊销
                    </button>
                  </div>
                </div>

                <div className="bot-perm-meta">
                  <span>
                    项目白名单：{projNames.length > 0 ? projNames.join("、") : "暂无"}
                  </span>
                  <span className="bot-perm-dot" aria-hidden="true">·</span>
                  <span>
                    {canOpenLocal ? "允许在本机开任务 · 审批留桌面" : "仅接收你派发的任务"}
                  </span>
                  {b.seen && (
                    <>
                      <span className="bot-perm-dot" aria-hidden="true">·</span>
                      <span>最近活跃 {new Date(b.seen).toLocaleString()}</span>
                    </>
                  )}
                </div>

                {!!b.enabled && (
                  <div className="bot-card-adv">
                    <button
                      type="button"
                      className="bot-adv-toggle"
                      aria-expanded={advOpen}
                      onClick={() => setExpandedAdv((prev) => ({ ...prev, [b.id]: !prev[b.id] }))}
                    >
                      <Icon name={advOpen ? "chevronDown" : "chevron"} size={12} />
                      <span>高级操作</span>
                    </button>
                    {advOpen && (
                      <div className="bot-card-adv-body">
                        <button type="button" className="btn small" disabled={busy} onClick={() => void run("wake", b)}>
                          配置唤醒
                        </button>
                        <button
                          type="button"
                          className="btn small"
                          disabled={busy || b.wake_configured === false}
                          title={b.wake_configured === false ? "尚未配置唤醒 Webhook，请先点击「配置唤醒」" : "发送一次测试唤醒请求"}
                          onClick={() => void run("test", b)}
                        >
                          测试
                        </button>
                        {b.space && (
                          <button type="button" className="btn small" disabled={busy} onClick={() => void reset(b)}>
                            重置加密通道
                          </button>
                        )}
                      </div>
                    )}
                  </div>
                )}
              </div>
            );
          })
        )}
      </Group>

      <Group
        title={editing ? `修改「${editing.profile.name || "Bot"}」的权限` : "绑定新的私人 Bot"}
        note={
          editing
            ? "调整项目白名单或关闭本机开任务后会立即生效，已收回权限的任务会自动停止。"
            : "默认本机直连，无需额外配置服务器。先选定白名单项目，再生成一次性配对命令。"
        }
      >
        <div className="bot-proj-section">
          <div className="bot-proj-head">
            <div className="bot-proj-title">
              <span>允许访问的项目（白名单）</span>
              <small>只勾选需要交给 Bot 的项目，未勾选的项目对 Bot 完全不可见。</small>
            </div>
            {projects.length > 0 && (
              <div className="bot-proj-head-acts">
                <span className="bot-proj-count">已选 {selected.length} / {projects.length}</span>
                {projects.length > 1 && (
                  <button
                    type="button"
                    className="btn ghost small"
                    onClick={() => setSelected(allSelected ? [] : allProjectIds)}
                  >
                    {allSelected ? "清空" : "全选"}
                  </button>
                )}
              </div>
            )}
          </div>

          {projects.length === 0 ? (
            <div className="bot-proj-empty">还没有登记项目，请先到「设置 → 项目」添加本机代码仓库。</div>
          ) : (
            <div className="bot-proj-list" role="group" aria-label="允许访问的项目白名单">
              {projects.map((p) => {
                const checked = selected.includes(p.id);
                return (
                  <label key={p.id} className={"bot-proj-item" + (checked ? " is-checked" : "")}>
                    <input
                      type="checkbox"
                      checked={checked}
                      onChange={(e) => toggleProject(p.id, e.target.checked)}
                    />
                    <span className="bot-proj-main">
                      <span className="bot-proj-name">{p.name}</span>
                      <span className="bot-proj-path" title={p.local_path ?? undefined}>
                        {p.local_path || "未绑定本机目录（仅可由你派活给 Bot）"}
                      </span>
                    </span>
                    {!p.local_path && remote && checked && (
                      <span className="pill team-st-muted">无本地目录</span>
                    )}
                  </label>
                );
              })}
            </div>
          )}
        </div>

        <Row
          label="允许 Bot 在本机开任务"
          desc="打开后，Bot 可以在上面勾选的项目里调用本机 Agent 干活。任务强制在独立副本运行，涉及命令与改动的审批始终留在桌面由你确认。"
        >
          <input
            className="switch"
            type="checkbox"
            aria-label="允许 Bot 在本机开任务"
            checked={remote}
            onChange={(e) => setRemote(e.target.checked)}
          />
        </Row>

        {!editing && (
          <div className="bot-adv-section">
            <button
              type="button"
              className="bot-adv-toggle"
              aria-expanded={showAdvancedConn}
              onClick={() => setShowAdvancedConn((v) => !v)}
            >
              <Icon name={showAdvancedConn ? "chevronDown" : "chevron"} size={12} />
              <span>高级连接选项</span>
              <span className="bot-adv-summary">
                {channel === "local"
                  ? "本机直连"
                  : channel === "lan"
                    ? "局域网 / Tailscale"
                    : "加密中继"}
              </span>
            </button>
            {showAdvancedConn && (
              <div className="bot-adv-body">
                <Row label="连接方式" desc="同一台电脑保持本机直连即可；跨设备可选局域网地址或团队加密中继。">
                  <Select
                    label="连接方式"
                    value={channel}
                    onChange={(v) => setChannel(v as ChannelMode)}
                    options={connOptions}
                  />
                </Row>
                {channel === "lan" && (
                  <Row label="本机局域网地址" desc="填写这台电脑的局域网或 Tailscale IPv4，仅对可信设备开放。">
                    <input
                      className="input"
                      aria-label="本机网卡 IPv4"
                      placeholder="例如 192.168.1.20 或 100.x.y.z"
                      value={lanHost}
                      onChange={(e) => setLanHost(e.target.value)}
                    />
                  </Row>
                )}
              </div>
            )}
          </div>
        )}

        <div className="bot-form-foot">
          {editing && (
            <button type="button" className="btn small" onClick={cancelEditing}>
              取消
            </button>
          )}
          <button
            type="button"
            className="btn primary small"
            disabled={busy || !selected.length}
            onClick={() => void run(editing ? "permissions" : "invite", editing)}
          >
            {editing ? "保存权限" : "绑定私人 Bot"}
          </button>
        </div>

        {guide && (
          <div className="bot-guide-box" data-testid="bot-guide-box">
            <div className="bot-guide-head">
              <span className="small">
                {guide.includes(" pair ")
                  ? "15 分钟内把命令发给 Bot 运行，然后核对双方显示的六位码"
                  : "30 分钟内运行下面命令完成唤醒地址配置"}
              </span>
              <button
                type="button"
                className="btn small"
                onClick={() =>
                  navigator.clipboard
                    .writeText(guide)
                    .then(() => toast("已复制", "", "success"))
                    .catch(toastError)
                }
              >
                复制命令
              </button>
            </div>
            <textarea
              className="bot-guide-cmd"
              readOnly
              rows={3}
              aria-label="私人 Bot 配对或唤醒命令"
              value={guide}
              onFocus={(e) => e.target.select()}
            />
          </div>
        )}
      </Group>
    </div>
  );
}

export function BotFeedback({ detail, handoff }: { detail: TaskDetail; handoff?: () => void }) {
  const last = detail.turns.at(-1);
  const items = detail.items.filter((i) => i.turn_id === last?.id);
  const q = last?.status === "waiting_input" ? items.filter((i) => i.payload?.type === "bot_question").at(-1)?.payload : null;
  const options: string[] = Array.isArray(q?.options) ? q.options.filter((x: unknown) => typeof x === "string") : [];
  const [picked, setPicked] = useState<string[]>([]);
  const [extra, setExtra] = useState("");
  const [diff, setDiff] = useState("");
  const [busy, setBusy] = useState(false);
  const pointers = items.find((i) => i.payload?.type === "bot_completed")?.payload.code_pointers;
  const pointer = Array.isArray(pointers) ? pointers[0] : pointers;
  function choose(value: string) {
    setPicked((prev) => (q?.multiple ? (prev.includes(value) ? prev.filter((x) => x !== value) : [...prev, value]) : [value]));
  }
  useEffect(() => {
    if (!q) {
      setPicked([]);
      setExtra("");
      return;
    }
    const key = (e: KeyboardEvent) => {
      if (e.target instanceof HTMLInputElement || e.target instanceof HTMLTextAreaElement || e.metaKey || e.ctrlKey || e.altKey) return;
      if (/^[1-4]$/.test(e.key) && options[+e.key - 1]) choose(options[+e.key - 1]);
    };
    window.addEventListener("keydown", key);
    return () => window.removeEventListener("keydown", key);
  }, [q]);
  const text = [...picked, extra.trim()].filter(Boolean).join("，");
  if (q)
    return (
      <div className="banner warn" style={{ display: "grid", gap: 8 }}>
        <strong>{String(q.text || q.question || "等待回答")}</strong>
        {options.map((o, i) => (
          <label key={i}>
            <input type={q.multiple ? "checkbox" : "radio"} checked={picked.includes(o)} onChange={() => choose(o)} /> {i + 1}. {o}
          </label>
        ))}
        <input value={extra} placeholder="补充回答" onChange={(e) => setExtra(e.target.value)} />
        <button
          className="btn primary small"
          disabled={!text || busy}
          onClick={() => {
            setBusy(true);
            void api
              .dispatch(detail.task.id, text, "auto")
              .then(() => {
                setPicked([]);
                setExtra("");
              })
              .catch(toastError)
              .finally(() => setBusy(false));
          }}
        >
          回答
        </button>
      </div>
    );
  if (last?.status !== "completed" || (!handoff && !pointer)) return null;
  return (
    <div>
      {handoff && (
        <button className="btn small" onClick={handoff}>
          审阅并生成交接胶囊
        </button>
      )}
      {pointer && (
        <button
          className="btn small"
          onClick={() =>
            request<string>("diff", { ...pointer, commit_sha: pointer.commit_sha ?? pointer.commit, id: detail.task.id })
              .then(setDiff)
              .catch(toastError)
          }
        >
          拉取远端分支审阅 Diff
        </button>
      )}
      {diff && <pre style={{ maxHeight: 260, overflow: "auto" }}>{diff}</pre>}
    </div>
  );
}
