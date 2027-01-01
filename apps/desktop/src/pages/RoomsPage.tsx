import { Select } from "../components/Select";
import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import { api } from "../api";
import { actions, activeSpaceOf, scopedProjectsOf, toast, toastError, useStore } from "../store";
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
type Entry = { room: Room; self?: string; names?: Record<string, string>; keys?: Record<string, string> };
type TeamList = { rooms: Entry[]; bots: Bot[] };
const request = <T,>(action: string, data: object = {}) => invoke<T>("private_bot", { action, data });

export function TeamBotDialog({ space, project, close }: { space: string; project: string; close: () => void }) {
  const [code, setCode] = useState("");
  const [bots, setBots] = useState<Bot[]>([]);
  const load = () =>
    request<TeamList>("team-room", { space, project, op: "list" })
      .then((v) => setBots(v.bots))
      .catch(toastError);
  useEffect(() => {
    void load();
  }, [space, project]);
  async function bind(remove?: Bot) {
    try {
      const info = remove ?? JSON.parse(code);
      if (!remove && info.project !== project) throw new Error("绑定信息与当前项目不符");
      await api.hub(
        "POST",
        "/api/mesh",
        { project, op: remove ? "unbind" : "bind", key: info.key, name: info.name, digest: info.digest },
        space,
      );
      setCode("");
      await load();
    } catch (e) {
      toastError(e, "更新团队 Bot 失败");
    }
  }
  return (
    <Dialog
      title="项目设置 · 团队 Bot"
      onClose={close}
      actions={
        <button className="btn primary" disabled={!code.trim()} onClick={() => bind()}>
          绑定
        </button>
      }
    >
      {bots.map((b) => (
        <div className="room-line" key={b.id}>
          {b.name}
          <button className="btn small" onClick={() => bind(b)}>
            解除绑定
          </button>
        </div>
      ))}
      <p>在团队 Bot 所在设备运行以下命令，将返回的公开绑定信息粘贴到下方。团队 Bot 只能参与项目群聊。</p>
      <code style={{ overflowWrap: "anywhere" }}>
        miaomo-bot pair --scope project:{project} --hub https://团队中心地址 --name 名称
      </code>
      <textarea className="input" aria-label="公开绑定信息" value={code} onChange={(e) => setCode(e.target.value)} />
    </Dialog>
  );
}
export function RoomsPage() {
  const space = useStore(activeSpaceOf);
  return space ? <Window key={space.id} space={space.id} team={space.kind === "team"} /> : null;
}
function Window({ space, team }: { space: string; team: boolean }) {
  const projects = useStore(scopedProjectsOf);
  const [choices, setChoices] = useState<Bot[]>([]);
  const [project, setProject] = useState("");
  useEffect(() => {
    if (team)
      void api
        .hub("GET", "/api/projects", undefined, space)
        .then((v) => {
          setChoices(v.projects);
          setProject(v.projects[0]?.id ?? "");
        })
        .catch(toastError);
  }, [space, team]);
  return <Chat key={project} {...{ space, team, project, setProject }} projects={team ? choices : projects} />;
}
function Chat({
  space,
  team,
  project,
  setProject,
  projects,
}: {
  space: string;
  team: boolean;
  project: string;
  setProject: (s: string) => void;
  projects: Bot[];
}) {
  const hubs = useStore((s) => s.hubSpaces);
  const cloud = !team && !!project;
  const remote = team || cloud;
  const routing = { space: cloud ? project : space, project: cloud ? "personal" : project };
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
  const [error, setError] = useState("");
  const [card, setCard] = useState("");
  const scroll = useRef<HTMLDivElement>(null);
  const seq = useRef(0);
  const current = entries.find((x) => x.room.id === selected) ?? entries[0];
  const r = current?.room;
  const label = (id: string) => bots.find((b) => b.id === id)?.name ?? "已解绑的 Bot";
  const proposal = cloud ? cloudDraft : r?.proposal;
  const pending = r?.pending.filter((t) => t.expires > Date.now()) ?? [];
  const recent = r?.history.slice(-12) ?? [];
  const usage = recent.reduce((n, m) => n + Math.min(450, Array.from(m.text).length), 0);
  async function load() {
    const n = ++seq.current;
    try {
      if (remote) {
        if (!project) return;
        const v = await request<TeamList>("team-room", { ...routing, op: "list" });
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
      setError("");
    } catch (e) {
      setError(String(e));
    }
  }
  useEffect(() => {
    if (!remote)
      void request<{ id: string; enabled: number; peer: string; grant_expired: boolean; profile: { name?: string } }[]>(
        "list",
      )
        .then((rows) =>
          setBots(
            rows
              .filter((b) => b.enabled && b.peer && !b.grant_expired)
              .map((b) => ({ id: b.id, name: b.profile.name || "Bot" })),
          ),
        )
        .catch(toastError);
    void load();
    const timer = setInterval(
      () => {
        if (!document.hidden) void load();
      },
      remote ? 5000 : 1800,
    );
    return () => clearInterval(timer);
  }, [space, project, team]);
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
        ? await request<string>("team-room", { ...data, ...routing, op, keys: current?.keys })
        : await request<string | { prompt: string; project?: string }>("room/" + op, data);
      if (op === "create" && typeof result === "string") select(result);
      if (op === "approve" && !team && typeof result === "object")
        actions.go({ kind: "new", prompt: result.prompt, projectId: result.project ?? undefined });
      if (op === "send") setDraft("");
      show("");
      await load();
    } catch (e) {
      toastError(e, "群聊操作失败");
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
  async function capsule() {
    setBusy(true);
    try {
      await api.hub(
        "POST",
        "/api/capsules",
        { title: r.name, project_id: project, category: "relay", body: card, to_user: null, context: { version: 2 } },
        space,
      );
      toast("已转为待认领胶囊", r.name, "success");
      show("");
    } catch (e) {
      toastError(e, "创建胶囊失败");
    } finally {
      setBusy(false);
    }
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
          <strong>群聊</strong>
          <button className="btn small" disabled={team && !project} onClick={() => settings(true)}>
            新建群聊
          </button>
        </div>
        {!team && hubs.some((h) => h.connected) && (
          <Select
            block
            label="群聊位置"
            value={project}
            onChange={setProject}
            options={[
              { value: "", label: "本机" },
              ...hubs.filter((h) => h.connected).map((h) => ({ value: h.space_id, label: "跨设备 · " + h.name })),
            ]}
          />
        )}
        {team && (
          <Select
            block
            label="团队项目"
            value={project}
            onChange={setProject}
            options={projects.map((p) => ({ label: p.name, value: p.id }))}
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
        {error && <div role="alert">{error}</div>}
        {!r ? (
          <div className="room-empty">
            <Icon name="chat" size={32} />
            <h2>开始群聊</h2>
            {team
              ? "由管理员在项目设置中绑定团队 Bot，项目成员打开群聊后可加入新群。"
              : "邀请已绑定的 Bot 参与讨论。群聊不会自动创建任务。"}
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
                const mine = !m.author || current.self === m.author;
                const isBot = r.members.includes(m.author);
                const sender = mine ? "我" : isBot ? label(m.author) : current.names?.[m.author] || "项目成员";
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
            {!team && proposal && (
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
                  placeholder={team ? "发送加密消息" : "发送消息，输入 /派活 和任务内容可申请派活"}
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
          title={modal === "create" ? "新建群聊" : "群设置"}
          onClose={() => show("")}
          actions={
            <button
              className="btn primary"
              disabled={busy || !lead || (modal === "create" && !name.trim())}
              onClick={() => act(modal, { name, members, lead, rounds, project: localProject || null })}
            >
              保存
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
                  {team
                    ? "新群仅对已登记的项目成员设备和所选团队 Bot 开放。"
                    : "所选 Bot 将共享群消息，不会自动获得项目文件或私人会话。"}
                </small>
                {!bots.length && (team ? "请管理员先在项目设置绑定团队 Bot。" : "请先在设置中绑定 Bot。")}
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
            {team && (
              <small>
                项目成员 ·{" "}
                {Array.from(new Set(Object.values(current?.names ?? {}))).join("、") || "已登记设备的项目成员"}
              </small>
            )}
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
              {team && (
                <button className="btn" disabled={!card.trim() || busy} onClick={capsule}>
                  转为团队胶囊
                </button>
              )}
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
          {team && <p>转为胶囊后，以上内容将以明文写入团队待认领池。请先核对分享范围。</p>}
        </Dialog>
      )}
    </div>
  );
}
