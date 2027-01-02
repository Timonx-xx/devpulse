import { Select } from "../components/Select";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { actions, scopedProjectsOf, toastError, useStore } from "../store";
import { AgentMark } from "../components/AgentMark";
import { marks } from "../components/agentAssets";
import { Dialog } from "../components/Dialog";
import { Icon } from "../components/Icon";
import "./rooms.css";

type Bot = { id: string; name: string; key?: string };
type Message = { text: string; author: string; conclusion: boolean; at: number };
type Room = {
  id: string;
  name: string;
  members: string[];
  lead: string;
  project?: string;
  rounds: number;
  topic: string;
  pending: { bot: string; expires: number }[];
  history: Message[];
  proposal?: string;
  conclusion: string;
};
type Entry = { room: Room; keys?: Record<string, string> };
type PersonalList = { rooms: Entry[]; bots: Bot[] };
const request = <T,>(action: string, data: object = {}) => invoke<T>("private_bot", { action, data });

const HUB_ROOM_UPGRADE_MSG =
  "当前团队中心版本较旧，暂不支持跨设备群聊。请管理员升级团队中心到最新版（Schema 15）后再试；本机群聊不受影响。";

export function humanizeRoomError(raw: unknown): { message: string; needsHubUpgrade: boolean } {
  const text = (raw instanceof Error ? raw.message : String(raw ?? "")).trim();
  const low = text.toLowerCase();
  if (
    text.includes("暂不支持跨设备群聊") ||
    text.includes("请升级团队中心") ||
    text.includes("请管理员升级") ||
    low.includes("404") ||
    low.includes("405") ||
    low.includes("not found") ||
    text.includes("房间或成员不可用")
  ) {
    return { message: HUB_ROOM_UPGRADE_MSG, needsHubUpgrade: true };
  }
  return { message: text || "加载群聊失败，请稍后重试。", needsHubUpgrade: false };
}

export function RoomsPage() {
  const projects = useStore(scopedProjectsOf);
  const hubs = useStore((s) => s.hubSpaces);
  const [source, setSource] = useState("");
  const hub = hubs.find((h) => h.space_id === source && h.connected && h.user);
  return (
    <Chat
      key={JSON.stringify([hub?.space_id, hub?.user?.id])}
      project={hub?.space_id ?? ""}
      setProject={setSource}
      projects={projects}
    />
  );
}
function Chat({
  project,
  setProject,
  projects,
}: {
  project: string;
  setProject: (s: string) => void;
  projects: Bot[];
}) {
  const hubs = useStore((s) => s.hubSpaces);
  const cloud = !!project;
  const remote = cloud;
  const routing = { space: project };
  const [cloudDraft, setCloudDraft] = useState("");
  const [bots, setBots] = useState<Bot[]>([]);
  const [entries, setEntries] = useState<Entry[]>([]);
  const [selected, select] = useState("");
  const [draft, setDraft] = useState("");
  const [target, setTarget] = useState("");
  const [round, setRound] = useState(false);
  const [modal, show] = useState("");
  const [name, setName] = useState("");
  const [members, setMembers] = useState<string[]>([]);
  const [lead, setLead] = useState("");
  const [rounds, setRounds] = useState(2);
  const [localProject, setLocalProject] = useState("");
  const [busy, setBusy] = useState(false);
  const [errorInfo, setErrorInfo] = useState<{ message: string; needsHubUpgrade: boolean } | null>(null);
  const [card, setCard] = useState("");
  const scroll = useRef<HTMLDivElement>(null);
  const seq = useRef(0);
  const pausePoll = useRef(false);
  const current = entries.find((x) => x.room.id === selected) ?? entries[0];
  const r = current?.room;
  const label = (id: string) => bots.find((b) => b.id === id)?.name ?? "已解绑的 Bot";
  const proposal = cloud ? cloudDraft : r?.proposal;
  const pending = r?.pending.filter((t) => t.expires > Date.now()) ?? [];
  const recent = r?.history.slice(-12) ?? [];
  const usage = recent.reduce((n, m) => n + Math.min(450, Array.from(m.text).length), 0);
  const hubNeedsUpgrade = remote && Boolean(errorInfo?.needsHubUpgrade);
  async function load() {
    const n = ++seq.current;
    try {
      if (remote) {
        if (!project) return;
        const v = await request<PersonalList>("personal-room", { ...routing, op: "list" });
        if (n !== seq.current) return;
        setEntries(v.rooms);
        select((old) => old || v.rooms[0]?.room.id || "");
        setBots(v.bots);
      } else {
        const rooms = await request<Room[]>("rooms");
        if (n !== seq.current) return;
        setEntries(rooms.map((room) => ({ room })));
        select((old) => old || rooms[0]?.id || "");
      }
      pausePoll.current = false;
      setErrorInfo(null);
    } catch (e) {
      if (n !== seq.current) return;
      const parsed = remote ? humanizeRoomError(e) : { message: String(e), needsHubUpgrade: false };
      pausePoll.current = parsed.needsHubUpgrade;
      setErrorInfo(parsed);
    }
  }
  useEffect(() => {
    pausePoll.current = false;
    if (!remote)
      void request<
        {
          id: string;
          enabled: number;
          peer: string;
          hosted?: boolean;
          grant_expired: boolean;
          profile: { name?: string };
        }[]
      >("list")
        .then((rows) =>
          setBots(
            rows
              .filter((b) => !b.hosted && b.enabled && b.peer && !b.grant_expired)
              .map((b) => ({ id: b.id, name: b.profile.name || "Bot" })),
          ),
        )
        .catch(toastError);
    void load();
    const timer = setInterval(
      () => {
        if (!document.hidden && !pausePoll.current) void load();
      },
      remote ? 5000 : 1800,
    );
    return () => clearInterval(timer);
  }, [project]);
  useEffect(() => {
    if (scroll.current) scroll.current.scrollTop = scroll.current.scrollHeight;
  }, [r?.id, r?.history.at(-1)?.at]);
  useEffect(() => {
    setCloudDraft("");
    setDraft("");
    setTarget("");
    setRound(false);
  }, [r?.id]);
  async function act(op: string, body: object = {}) {
    if (busy) return;
    setBusy(true);
    try {
      const data = { id: r?.id, ...body };
      if (cloud && cloudDraft && (op === "approve" || op === "stop")) {
        if (op === "approve") actions.go({ kind: "new", prompt: cloudDraft });
        setCloudDraft("");
        return;
      }
      const result = remote
        ? await request<string>("personal-room", { ...data, ...routing, op, keys: current?.keys })
        : await request<string | { prompt: string; project?: string }>("room/" + op, data);
      if (op === "create" && typeof result === "string") select(result);
      if (op === "approve" && typeof result === "object")
        actions.go({ kind: "new", prompt: result.prompt, projectId: result.project ?? undefined });
      if (op === "send") setDraft("");
      show("");
      await load();
    } catch (e) {
      toastError(remote ? humanizeRoomError(e).message : e, "群聊操作失败");
    } finally {
      setBusy(false);
    }
  }
  function settings(create: boolean) {
    setName("");
    setMembers(create ? [] : r.members);
    setLead(create ? "" : r.lead);
    setRounds(create ? 2 : r.rounds);
    setLocalProject("");
    show(create ? "create" : "configure");
  }
  const send = () => {
    if (cloud && draft.trim().startsWith("/派活 ")) {
      setCloudDraft(draft.trim().slice(4).trim());
      setDraft("");
      return;
    }
    if (draft.trim()) void act("send", { text: draft.trim(), target: target || r.lead, roundtable: round });
  };
  return (
    <div className="room-layout">
      <aside>
        <div className="room-line">
          <strong>我的群聊</strong>
          <button
            className="btn small"
            disabled={hubNeedsUpgrade}
            title={hubNeedsUpgrade ? "请先将团队中心升级到最新版（Schema 15）" : undefined}
            onClick={() => settings(true)}
          >
            {remote ? "新建跨设备群聊" : "新建群聊"}
          </button>
        </div>
        {hubs.some((h) => h.connected && h.user) && (
          <Select
            block
            label="群聊位置"
            value={project}
            onChange={setProject}
            options={[
              { value: "", label: "本机" },
              ...hubs
                .filter((h) => h.connected && h.user)
                .map((h) => ({ value: h.space_id, label: "跨设备 · " + h.name })),
            ]}
          />
        )}
        {entries.map(({ room }) => (
          <button className="room-row" key={room.id} aria-pressed={room.id === r?.id} onClick={() => select(room.id)}>
            <strong>{room.name}</strong>
            <small>{room.history.at(-1)?.text || "暂无消息"}</small>
          </button>
        ))}
      </aside>
      <section>
        {errorInfo && (
          <div className="banner warn room-alert" role="alert">
            <Icon name="alert" size={14} />
            <span className="banner-t">{errorInfo.message}</span>
            {hubNeedsUpgrade && (
              <button type="button" className="btn small primary" onClick={() => setProject("")}>
                切回本机群聊
              </button>
            )}
            <button type="button" className="btn small" onClick={() => void load()}>
              重试
            </button>
          </div>
        )}
        {!r ? (
          <div className="room-empty">
            <Icon name="chat" size={32} />
            <h2>{remote ? "开始跨设备群聊" : "开始群聊"}</h2>
            {hubNeedsUpgrade
              ? "当前团队中心暂不支持跨设备群聊，可先切回本机群聊，或联系管理员升级团队中心后再试。"
              : "仅你和你邀请的 Bot 可参与。团队成员和管理员看不到讨论。"}
          </div>
        ) : (
          <>
            <header className="room-line">
              <strong>{r.name}</strong>
              <small>
                {r.members.length} 个 Bot{pending.length ? " · 正在讨论" : ""}
              </small>
              {pending.length > 0 && (
                <button className="btn small" onClick={() => act("stop")}>
                  停止讨论
                </button>
              )}
              <button className="btn ghost" onClick={() => settings(false)}>
                群设置
              </button>
            </header>
            <div className="room-feed" ref={scroll}>
              {!r.history.length && (
                <div className="room-empty">默认由 {label(r.lead)} 回复，也可指定其他成员或发起圆桌讨论。</div>
              )}
              {r.history.map((m, i) => {
                const mine = !r.members.includes(m.author);
                const isBot = r.members.includes(m.author);
                const sender = mine ? "我" : label(m.author);
                const engine = sender.toLowerCase().split(/[ ._-]/)[0];
                return (
                  <article key={i} className={mine ? "mine" : ""}>
                    {isBot && (
                      <span className="room-avatar">
                        {marks.has(engine) ? <AgentMark engine={engine} /> : <Icon name="chat" />}
                      </span>
                    )}
                    <div>
                      <small>
                        {sender} · {new Date(m.at).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}
                      </small>
                      <div className={"room-bubble" + (m.conclusion ? " conclusion" : "")}>
                        {m.conclusion && <strong>讨论结论</strong>}
                        {m.text}
                      </div>
                    </div>
                  </article>
                );
              })}
              {pending.length > 0 && <small>{pending.map((t) => label(t.bot)).join("、")} 正在思考…</small>}
            </div>
            {proposal && (
              <div className="room-grant">
                <strong>派活授权</strong>
                <span>{proposal}</span>
                <button className="btn small ghost" onClick={() => act("stop")}>
                  取消
                </button>
                <button
                  className="btn small primary"
                  disabled={busy}
                  onClick={() => act("approve", { topic: r.topic })}
                >
                  授权并填写任务
                </button>
              </div>
            )}
            <footer>
              <div className="room-line">
                <small title="最近 12 条消息，每条最多 450 个字符，另附历史摘要与结论">
                  上下文用量 · 近期消息 {usage.toLocaleString()} / 5,400 字
                </small>
                <button
                  className="btn small ghost"
                  onClick={() => {
                    setCard(r.conclusion || r.history.at(-1)?.text || "");
                    show("card");
                  }}
                >
                  整理结论
                </button>
              </div>
              <div className="room-input">
                <textarea
                  value={draft}
                  disabled={busy}
                  onChange={(e) => setDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                      e.preventDefault();
                      send();
                    }
                  }}
                  placeholder="发送消息，输入 /派活 和任务内容可申请派活"
                />
                <div className="room-line">
                  <Select
                    label="指定回复成员"
                    disabled={round}
                    value={target}
                    onChange={setTarget}
                    options={[
                      { value: "", label: "主 Bot · " + label(r.lead) },
                      ...r.members.map((id) => ({ value: id, label: "@" + label(id) })),
                    ]}
                  />
                  <button
                    className={"btn small " + (round ? "primary" : "ghost")}
                    aria-pressed={round}
                    onClick={() => setRound(!round)}
                  >
                    圆桌讨论
                  </button>
                  <button className="btn primary small" disabled={!draft.trim() || busy} onClick={send}>
                    发送
                  </button>
                </div>
              </div>
            </footer>
          </>
        )}
      </section>
      {(modal === "create" || modal === "configure") && (
        <Dialog
          title={modal === "create" ? (remote ? "新建跨设备群聊" : "新建群聊") : "群设置"}
          onClose={() => show("")}
          actions={
            <button
              className="btn primary"
              disabled={busy || !lead || (modal === "create" && !name.trim())}
              onClick={() => act(modal, { name, members, lead, rounds, project: localProject || null })}
            >
              {modal === "create" ? "创建" : "保存"}
            </button>
          }
        >
          <div className="room-fields">
            {modal === "create" && (
              <>
                <input
                  className="input"
                  placeholder="群名称"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  maxLength={48}
                />
                {!remote && (
                  <Select
                    block
                    label="关联项目"
                    value={localProject}
                    onChange={setLocalProject}
                    options={[
                      { value: "", label: "不关联项目" },
                      ...projects.map((p) => ({ label: p.name, value: p.id })),
                    ]}
                  />
                )}
                <small>
                  {remote
                    ? "仅所选 Bot 可接收跨设备群消息，正文端到端加密，团队成员和管理员看不到讨论。请勿在群名中填写敏感信息。"
                    : "仅所选 Bot 可接收群消息。关联项目不会将讨论分享给团队。"}
                </small>
                {!bots.length &&
                  (remote
                    ? "请先在「设置 → Bot」通过当前团队中心绑定自己的 Bot。"
                    : "请先在「设置 → Bot」绑定自己的 Bot。")}
                {bots.map((b) => (
                  <label key={b.id}>
                    <input
                      type="checkbox"
                      checked={members.includes(b.id)}
                      disabled={members.length >= 6 && !members.includes(b.id)}
                      onChange={(e) => {
                        const next = e.target.checked ? [...members, b.id] : members.filter((x) => x !== b.id);
                        setMembers(next);
                        if (!next.includes(lead)) setLead(next[0] || "");
                      }}
                    />
                    {b.name}
                  </label>
                ))}
              </>
            )}
            <label>
              主 Bot{" "}
              <Select
                label="主 Bot"
                value={lead}
                onChange={setLead}
                options={members.map((id) => ({ value: id, label: label(id) }))}
              />
            </label>
            <label>
              互相点名轮次{" "}
              <Select
                label="互相点名轮次"
                value={String(rounds)}
                onChange={(v) => setRounds(Number(v))}
                options={[0, 1, 2, 3, 4, 5, 6].map((n) => ({ value: String(n), label: n + " 轮" }))}
              />
            </label>
            <small>每次讨论最多发言 6 次，含圆桌总结。修改设置前请先停止讨论。</small>
          </div>
        </Dialog>
      )}
      {modal === "card" && (
        <Dialog
          title="讨论结论"
          onClose={() => show("")}
          actions={
            <>
              <button
                className="btn primary"
                disabled={!card.trim() || busy}
                onClick={() => act("conclude", { text: card })}
              >
                发送结论
              </button>
            </>
          }
        >
          <textarea className="input" rows={7} value={card} onChange={(e) => setCard(e.target.value)} />
        </Dialog>
      )}
    </div>
  );
}
