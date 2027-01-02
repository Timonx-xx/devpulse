import { Select } from "../components/Select";
import { invoke } from "@tauri-apps/api/core";
import {
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type KeyboardEvent,
  type RefObject,
} from "react";
import { createPortal } from "react-dom";
import { actions, scopedProjectsOf, toast, toastError, useStore } from "../store";
import { AgentMark } from "../components/AgentMark";
import { Dialog } from "../components/Dialog";
import { Icon } from "../components/Icon";
import { Menu, MenuItem } from "../components/Menu";
import {
  applyRoomMention,
  botBrandEngine,
  botMonogramHue,
  filterRoomMentionBots,
  findMentionedRoomBot,
  orderRoomMembers,
  resolveRoomTarget,
  roomMentionAt,
  type RoomBot,
  type RoomMentionOption,
} from "../roomMentions";
import "./rooms.css";

type Bot = RoomBot & { wakeError?: string | null };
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
  archived?: boolean;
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

function BotLogo({ name, size = "md" }: { name: string; size?: "xs" | "sm" | "md" }) {
  const engine = botBrandEngine(name);
  if (engine) {
    return (
      <span className={`room-bot-badge brand size-${size}`} aria-hidden="true">
        <AgentMark engine={engine} />
      </span>
    );
  }
  const initial = [...name.trim()][0]?.toUpperCase() || "B";
  const hue = botMonogramHue(name);
  return (
    <span
      className={`room-bot-badge monogram size-${size}`}
      style={{ "--h": hue } as CSSProperties}
      aria-hidden="true"
    >
      {initial}
    </span>
  );
}

function BotLogoStack({
  members,
  lead,
  label,
  size = "sm",
}: {
  members: string[];
  lead: string;
  label: (id: string) => string;
  size?: "xs" | "sm";
}) {
  const ordered = orderRoomMembers(members, lead);
  if (!ordered.length) return null;
  const names = ordered.map((id) => label(id));
  return (
    <span
      className={`room-logo-stack size-${size}`}
      aria-label={`参与 Bot：${names.join("、")}`}
    >
      {ordered.map((id, i) => {
        const botName = label(id);
        const isLead = id === lead;
        return (
          <span
            key={id}
            className="room-logo-item"
            data-lead={isLead ? "true" : undefined}
            style={{ zIndex: ordered.length - i }}
            title={isLead ? `${botName}（主 Bot）` : botName}
          >
            <BotLogo name={botName} size={size} />
          </span>
        );
      })}
    </span>
  );
}

function caretAnchor(el: HTMLTextAreaElement, at: number) {
  const box = el.getBoundingClientRect();
  if (!box.width && !box.height) {
    return { left: 16, top: 16, bottom: 36 };
  }
  const cs = getComputedStyle(el);
  const mirror = document.createElement("div");
  const mark = document.createElement("span");
  for (const k of [
    "font",
    "letterSpacing",
    "lineHeight",
    "padding",
    "border",
    "boxSizing",
    "wordBreak",
    "overflowWrap",
    "tabSize",
  ] as const) {
    mirror.style[k] = cs[k];
  }
  Object.assign(mirror.style, {
    position: "fixed",
    visibility: "hidden",
    whiteSpace: "pre-wrap",
    left: `${box.left}px`,
    top: `${box.top}px`,
    width: `${box.width}px`,
  });
  mirror.textContent = el.value.slice(0, at);
  mark.textContent = "@";
  mirror.append(mark);
  document.body.append(mirror);
  const rect = mark.getBoundingClientRect();
  mirror.remove();
  return {
    left: rect.left || box.left + 12,
    top: (rect.top || box.top) - el.scrollTop,
    bottom: (rect.bottom || box.bottom) - el.scrollTop,
  };
}

function RoomMentionList({
  input,
  from,
  items,
  index,
  onPick,
  onHover,
}: {
  input: RefObject<HTMLTextAreaElement | null>;
  from: number;
  items: RoomMentionOption[];
  index: number;
  onPick: (opt: RoomMentionOption) => void;
  onHover: (i: number) => void;
}) {
  const box = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  useLayoutEffect(() => {
    const el = input.current;
    const b = box.current;
    if (!el || !b) return;
    const p = caretAnchor(el, from);
    const h = b.offsetHeight || 160;
    const w = b.offsetWidth || 240;
    const above = p.top - h - 6;
    const below = p.bottom + 6;
    const top = above >= 8 ? above : Math.min(below, Math.max(8, innerHeight - h - 8));
    setPos({
      left: Math.max(8, Math.min(p.left, Math.max(8, innerWidth - w - 8))),
      top,
    });
  }, [from, items.length]);
  useEffect(() => {
    box.current?.querySelector("[aria-selected=true]")?.scrollIntoView?.({ block: "nearest" });
  }, [index]);
  return createPortal(
    <div
      ref={box}
      className="menu glass mention-list room-mention-list"
      role="listbox"
      aria-label="选择群内 Bot"
      style={pos ?? { left: 16, top: 16 }}
      onMouseDown={(e) => e.preventDefault()}
    >
      {items.map((opt, i) => (
        <button
          key={opt.id}
          type="button"
          role="option"
          tabIndex={-1}
          aria-selected={i === index}
          onMouseMove={() => onHover(i)}
          onClick={() => onPick(opt)}
        >
          <BotLogo name={opt.name} size="xs" />
          <span className="room-mention-label">
            <span>{opt.name}</span>
            {opt.isLead && <small>主 Bot</small>}
          </span>
        </button>
      ))}
    </div>,
    document.body,
  );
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
  const [showArchived, setShowArchived] = useState(false);
  const [roomMenu, setRoomMenu] = useState<{ roomId: string; x: number; y: number } | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<Entry | null>(null);
  const [name, setName] = useState("");
  const [members, setMembers] = useState<string[]>([]);
  const [lead, setLead] = useState("");
  const [rounds, setRounds] = useState(2);
  const [localProject, setLocalProject] = useState("");
  const [busy, setBusy] = useState(false);
  const [errorInfo, setErrorInfo] = useState<{ message: string; needsHubUpgrade: boolean } | null>(null);
  const [card, setCard] = useState("");
  const [caret, setCaret] = useState(-1);
  const [mentionIdx, setMentionIdx] = useState(0);
  const [mentionClosedAt, setMentionClosedAt] = useState<number | null>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const seq = useRef(0);
  const pausePoll = useRef(false);
  const activeEntries = entries.filter((x) => !x.room.archived);
  const archivedEntries = entries.filter((x) => Boolean(x.room.archived));
  const current = entries.find((x) => x.room.id === selected) ?? activeEntries[0] ?? entries[0];
  const menuEntry = roomMenu ? entries.find((x) => x.room.id === roomMenu.roomId) ?? null : null;
  const r = current?.room;
  const label = (id: string) => bots.find((b) => b.id === id)?.name ?? "已解绑的 Bot";
  const proposal = cloud ? cloudDraft : r?.proposal;
  const pending = r?.pending.filter((t) => t.expires > Date.now()) ?? [];
  const recent = r?.history.slice(-12) ?? [];
  const usage = recent.reduce((n, m) => n + Math.min(450, Array.from(m.text).length), 0);
  const hubNeedsUpgrade = remote && Boolean(errorInfo?.needsHubUpgrade);
  const pendingWakeError = !remote
    ? pending
        .map((t) => {
          const b = bots.find((x) => x.id === t.bot);
          return b?.wakeError ? `${b.name}：${b.wakeError}` : null;
        })
        .find(Boolean) ?? null
    : null;

  const mentionHit = r && caret >= 0 ? roomMentionAt(draft, caret) : null;
  const mentionKey = mentionHit ? `${mentionHit.from}:${mentionHit.query}` : "";
  const mentionItems = useMemo(
    () => (r && mentionHit ? filterRoomMentionBots(r.members, r.lead, bots, mentionHit.query) : []),
    [r?.id, r?.members.join(","), r?.lead, bots, mentionKey],
  );
  const mentionOpen = !!mentionHit && mentionItems.length > 0 && mentionClosedAt !== mentionHit.from;
  const mentionedBotId = useMemo(
    () => (r ? findMentionedRoomBot(draft, r.members, bots) : null),
    [r?.id, r?.members.join(","), bots, draft],
  );

  useEffect(() => setMentionIdx(0), [mentionKey]);
  useEffect(() => {
    if (!mentionHit) setMentionClosedAt(null);
  }, [!mentionHit]);

  const syncCaret = () => {
    const el = inputRef.current;
    if (el && document.activeElement === el) {
      setCaret(el.selectionStart === el.selectionEnd ? el.selectionStart : -1);
    }
  };

  const pickMention = (opt: RoomMentionOption) => {
    if (!mentionHit) return;
    const { next, caret: nextCaret } = applyRoomMention(draft, mentionHit.from, caret, opt.name);
    setMentionClosedAt(mentionHit.from);
    setDraft(next);
    setCaret(nextCaret);
    requestAnimationFrame(() => {
      inputRef.current?.focus();
      inputRef.current?.setSelectionRange(nextCaret, nextCaret);
    });
  };

  async function load() {
    const n = ++seq.current;
    try {
      if (remote) {
        if (!project) return;
        const v = await request<PersonalList>("personal-room", { ...routing, op: "list" });
        if (n !== seq.current) return;
        setEntries(v.rooms);
        select((old) =>
          old && v.rooms.some((x) => x.room.id === old)
            ? old
            : (v.rooms.find((x) => !x.room.archived) ?? v.rooms[0])?.room.id || "",
        );
        setBots(v.bots);
      } else {
        const rooms = await request<Room[]>("rooms");
        if (n !== seq.current) return;
        setEntries(rooms.map((room) => ({ room })));
        select((old) =>
          old && rooms.some((x) => x.id === old)
            ? old
            : (rooms.find((x) => !x.archived) ?? rooms[0])?.id || "",
        );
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
          wake_history?: { intent?: string; ok?: number | boolean; error?: string | null }[];
        }[]
      >("list")
        .then((rows) =>
          setBots(
            rows
              .filter((b) => !b.hosted && b.enabled && b.peer && !b.grant_expired)
              .map((b) => {
                const latestRoomWake = b.wake_history?.find((h) => h.intent === "room.speak");
                const wakeError =
                  latestRoomWake && !latestRoomWake.ok && latestRoomWake.error
                    ? latestRoomWake.error
                    : null;
                return { id: b.id, name: b.profile.name || "Bot", wakeError };
              }),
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
    setCaret(-1);
    setMentionClosedAt(null);
  }, [r?.id]);
  async function act(op: string, body: object = {}, targetEntry?: Entry) {
    if (busy) return;
    setBusy(true);
    try {
      const subject = targetEntry ?? current;
      const targetId = subject?.room.id;
      const data = { id: targetId, ...body };
      if (cloud && cloudDraft && (op === "approve" || op === "stop")) {
        if (op === "approve") actions.go({ kind: "new", prompt: cloudDraft });
        setCloudDraft("");
        return;
      }
      const result = remote
        ? await request<string>("personal-room", { ...data, ...routing, op, keys: subject?.keys })
        : await request<string | { prompt: string; project?: string }>("room/" + op, data);
      if (op === "create" && typeof result === "string") select(result);
      if (op === "delete") {
        if (targetId && targetId === r?.id) select("");
        setDeleteTarget(null);
        if (subject) toast("已删除群聊", subject.room.name, "info");
      }
      if (op === "archive") {
        if (targetId && targetId === r?.id) {
          const nextActive = entries.find((x) => x.room.id !== targetId && !x.room.archived);
          select(nextActive ? nextActive.room.id : "");
        }
        setShowArchived(true);
        if (subject) toast("已归档", subject.room.name, "info");
      }
      if (op === "unarchive" && subject) {
        toast("已取消归档", subject.room.name, "success");
      }
      if (op === "approve" && typeof result === "object")
        actions.go({ kind: "new", prompt: result.prompt, projectId: result.project ?? undefined });
      if (op === "send") {
        setDraft("");
        setTarget("");
        setCaret(-1);
        setMentionClosedAt(null);
      }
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
    const trimmed = draft.trim();
    if (!trimmed || !r) return;
    if (cloud && trimmed.startsWith("/派活 ")) {
      setCloudDraft(trimmed.slice(4).trim());
      setDraft("");
      setCaret(-1);
      return;
    }
    const resolvedTarget = resolveRoomTarget(trimmed, target, r, bots);
    void act("send", { text: trimmed, target: resolvedTarget, roundtable: round });
  };

  const onInputKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionOpen && !e.nativeEvent.isComposing) {
      if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        e.preventDefault();
        setMentionIdx((i) => (i + (e.key === "ArrowDown" ? 1 : -1) + mentionItems.length) % mentionItems.length);
        return;
      }
      if ((e.key === "Enter" && !e.metaKey && !e.ctrlKey && !e.shiftKey) || e.key === "Tab") {
        e.preventDefault();
        pickMention(mentionItems[mentionIdx] ?? mentionItems[0]);
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setMentionClosedAt(mentionHit!.from);
        return;
      }
    }
    if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
      e.preventDefault();
      send();
    }
  };

  const renderRoomRow = (entry: Entry, archived: boolean) => {
    const { room } = entry;
    const isMenuOpen = roomMenu?.roomId === room.id;
    return (
      <button
        type="button"
        className={"room-row" + (archived ? " archived" : "") + (isMenuOpen ? " menu-open" : "")}
        key={room.id}
        aria-pressed={room.id === r?.id}
        onClick={() => select(room.id)}
        onContextMenu={(e) => {
          e.preventDefault();
          setRoomMenu({ roomId: room.id, x: e.clientX, y: e.clientY });
        }}
      >
        <span className="room-row-head">
          <strong>{room.name}</strong>
          <BotLogoStack members={room.members} lead={room.lead} label={label} size="xs" />
        </span>
        <small>{room.history.at(-1)?.text || (archived ? "已归档" : "暂无消息")}</small>
      </button>
    );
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
        {activeEntries.map((entry) => renderRoomRow(entry, false))}
        {archivedEntries.length > 0 && (
          <div className="room-archived-group">
            <button
              type="button"
              className="room-archived-toggle"
              aria-expanded={showArchived}
              onClick={() => setShowArchived((v) => !v)}
            >
              <span>已归档（{archivedEntries.length}）</span>
              <Icon name={showArchived ? "chevronDown" : "chevron"} size={13} />
            </button>
            {showArchived && archivedEntries.map((entry) => renderRoomRow(entry, true))}
          </div>
        )}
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
              <div className="room-title-cluster">
                <strong>{r.name}</strong>
                <BotLogoStack members={r.members} lead={r.lead} label={label} size="sm" />
                <small>
                  {r.members.length} 个 Bot
                  {r.archived ? " · 已归档" : pending.length ? " · 正在讨论" : ""}
                </small>
              </div>
              <div className="room-actions">
                {pending.length > 0 && !r.archived && (
                  <button className="btn small" onClick={() => act("stop")}>
                    停止讨论
                  </button>
                )}
                <button
                  type="button"
                  className="btn ghost small"
                  disabled={busy}
                  onClick={() => act(r.archived ? "unarchive" : "archive")}
                >
                  {r.archived ? "取消归档" : "归档"}
                </button>
                <button
                  type="button"
                  className="btn ghost small room-delete-btn"
                  disabled={busy}
                  onClick={() => current && setDeleteTarget(current)}
                >
                  删除
                </button>
                <button className="btn ghost" onClick={() => settings(false)}>
                  群设置
                </button>
              </div>
            </header>
            <div className="room-feed" ref={scroll}>
              {!r.history.length && (
                <div className="room-empty">默认由 {label(r.lead)} 回复，也可输入 @ 指定其他成员或发起圆桌讨论。</div>
              )}
              {r.history.map((m, i) => {
                const mine = !r.members.includes(m.author);
                const isBot = r.members.includes(m.author);
                const sender = mine ? "我" : label(m.author);
                return (
                  <article key={i} className={mine ? "mine" : ""}>
                    {isBot && (
                      <span className="room-avatar">
                        <BotLogo name={sender} size="md" />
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
              {pending.length > 0 && (
                <div className="room-pending-note">
                  <small>{pending.map((t) => label(t.bot)).join("、")} 正在思考…</small>
                  {pendingWakeError && (
                    <small className="room-wake-warn">
                      最近唤醒异常（{pendingWakeError}），请检查「设置 → Bot」唤醒配置或确认 Bot 处理程序已启动
                    </small>
                  )}
                </div>
              )}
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
              {r.archived ? (
                <div className="room-archived-bar">
                  <span>该群聊已归档，取消归档后可继续发言。</span>
                  <div className="room-actions">
                    <button type="button" className="btn small primary" disabled={busy} onClick={() => act("unarchive")}>
                      取消归档
                    </button>
                    <button
                      type="button"
                      className="btn small ghost room-delete-btn"
                      disabled={busy}
                      onClick={() => current && setDeleteTarget(current)}
                    >
                      删除群聊
                    </button>
                  </div>
                </div>
              ) : (
                <>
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
                      ref={inputRef}
                      value={draft}
                      disabled={busy}
                      onChange={(e) => {
                        setDraft(e.target.value);
                        setCaret(e.target.selectionStart);
                      }}
                      onSelect={syncCaret}
                      onKeyUp={syncCaret}
                      onClick={syncCaret}
                      onBlur={() => setCaret(-1)}
                      onKeyDown={onInputKeyDown}
                      placeholder="发送消息（默认主 Bot 回复），输入 @ 快速选 Bot，输入 /派活 申请任务"
                    />
                    {mentionOpen && (
                      <RoomMentionList
                        input={inputRef}
                        from={mentionHit!.from}
                        items={mentionItems}
                        index={mentionIdx}
                        onPick={pickMention}
                        onHover={setMentionIdx}
                      />
                    )}
                    <div className="room-line">
                      <Select
                        label="指定回复成员"
                        disabled={round}
                        value={mentionedBotId ?? target}
                        onChange={setTarget}
                        options={[
                          { value: "", label: "主 Bot · " + label(r.lead) },
                          ...orderRoomMembers(r.members, r.lead).map((id) => ({ value: id, label: "@" + label(id) })),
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
                </>
              )}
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
            {modal === "configure" && r && (
              <div className="room-manage-zone">
                <button
                  type="button"
                  className="btn small ghost"
                  disabled={busy}
                  onClick={() => act(r.archived ? "unarchive" : "archive")}
                >
                  {r.archived ? "取消归档" : "归档群聊"}
                </button>
                <button
                  type="button"
                  className="btn small ghost room-delete-btn"
                  disabled={busy}
                  onClick={() => {
                    show("");
                    if (current) setDeleteTarget(current);
                  }}
                >
                  删除群聊
                </button>
              </div>
            )}
          </div>
        </Dialog>
      )}
      {roomMenu && menuEntry && (
        <Menu anchor={{ x: roomMenu.x, y: roomMenu.y }} onClose={() => setRoomMenu(null)}>
          <MenuItem
            icon="archive"
            disabled={busy}
            onClick={() => {
              setRoomMenu(null);
              void act(menuEntry.room.archived ? "unarchive" : "archive", {}, menuEntry);
            }}
          >
            {menuEntry.room.archived ? "取消归档" : "归档"}
          </MenuItem>
          <hr />
          <MenuItem
            icon="trash"
            danger
            disabled={busy}
            onClick={() => {
              setRoomMenu(null);
              setDeleteTarget(menuEntry);
            }}
          >
            删除…
          </MenuItem>
        </Menu>
      )}
      {deleteTarget && (
        <Dialog
          title="删除群聊"
          onClose={() => setDeleteTarget(null)}
          actions={
            <>
              <button type="button" className="btn ghost" disabled={busy} onClick={() => setDeleteTarget(null)}>
                取消
              </button>
              <button
                type="button"
                className="btn danger"
                disabled={busy}
                onClick={() => act("delete", {}, deleteTarget)}
              >
                确认删除
              </button>
            </>
          }
        >
          <p className="room-delete-copy">
            {remote
              ? `确定删除跨设备群聊「${deleteTarget.room.name}」吗？团队中心上的群聊记录与加密消息将被永久清除，无法恢复；已绑定的 Bot 不受影响。`
              : `确定删除群聊「${deleteTarget.room.name}」吗？本机保存的群聊记录与待处理讨论将被永久清除，无法恢复；已绑定的 Bot 不受影响。`}
          </p>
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
