import { useEffect, useRef, useState } from "react";
import { agentDisplayName } from "../agent";
import { api, onSideChatEvent, timeAgo, type SideChat, type SideChatEvent, type SideContext, type SideMessage } from "../api";
import { toast, toastError, useStore } from "../store";
import { fmtTok } from "../time";
import { confirmDialog } from "./Modals";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";
import { Menu, MenuItem } from "./Menu";
import { AgentPicker, ModelPicker, useAgentModel } from "./ModelPicker";

/** 从会话选字、改动文件或主输入框带来的提问；`seq` 变化表示一次新的带入。 */
export interface SideSeed { seq: number; context?: SideContext; question?: string; chatId?: string }

const AGENT_KEY = "dp.sideChatAgent";
/** 带回主对话的长度上限，避免把整篇回答塞进主会话。 */
const MAX_BRING_BACK = 2000;
const savedAgent = () => { try { return localStorage.getItem(AGENT_KEY); } catch { return null; } };

/** 按偏移拼接增量。返回 null 表示中间缺了一段，需要重新读取。 */
export function applySideDelta(m: SideMessage, e: Extract<SideChatEvent, { type: "delta" }>): SideMessage | null {
  const key = e.kind === "reasoning" ? "reasoning" : "content";
  const cur = m[key] ?? "";
  if (e.offset > cur.length) return null;
  return e.offset + e.delta.length <= cur.length ? m : { ...m, [key]: cur.slice(0, e.offset) + e.delta };
}

export function SideChatPanel({ taskId, engine, branch, seed, canBringBack, onBringBack, onSpinOff, onClose }: {
  taskId: string;
  /** 主任务的 Agent，第一次边聊时沿用 */
  engine: string;
  branch?: string | null;
  seed: SideSeed;
  canBringBack: boolean;
  onBringBack: (q: { quote: string; chatId: string; messageId: string; agentId: string; agentName: string }) => void;
  /** 转为独立任务；`base` 为起始分支，null 表示项目当前版本 */
  onSpinOff: (q: { prompt: string; base: string | null }) => void;
  onClose: () => void;
}) {
  const agents = useStore((s) => s.agents) ?? [];
  const [chats, setChats] = useState<SideChat[]>([]);
  const [chatId, setChatId] = useState<string | null>(null);
  const [messages, setMessages] = useState<SideMessage[]>([]);
  const [status, setStatus] = useState("");
  const [context, setContext] = useState<SideContext | null>(null);
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [menu, setMenu] = useState(false);
  const [spin, setSpin] = useState<{ el: HTMLElement; id: string } | null>(null);
  const [agentId, setAgentId] = useState(() => {
    const last = savedAgent();
    return last && agents.some((a) => a.id === last && a.enabled) ? last : engine;
  });
  const model = useAgentModel(agentId, `dp.sideChatModel.${agentId}`);
  const input = useRef<HTMLTextAreaElement>(null);
  const titleBtn = useRef<HTMLButtonElement>(null);
  const scroller = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const openId = useRef<string | null>(null);
  const loadSeq = useRef(0);
  const chat = chats.find((c) => c.id === chatId) ?? null;
  const streaming = messages.some((m) => m.status === "streaming");

  const refreshList = () => api.sidechatList(taskId).then((l) => { setChats(l); return l; });

  const open = async (id: string | null) => {
    const n = ++loadSeq.current;
    openId.current = id;
    setChatId(id);
    setStatus("");
    stick.current = true;
    if (!id) { setMessages([]); return; }
    const d = await api.sidechatDetail(id);
    if (loadSeq.current !== n) return;
    setMessages(d.messages);
    if (agents.some((a) => a.id === d.chat.agent && a.enabled)) setAgentId(d.chat.agent);
  };

  // 首次打开：没有带入内容时接着最近一条边聊
  useEffect(() => {
    let live = true;
    refreshList().then((l) => {
      if (live && openId.current === null && loadSeq.current === 0 && l[0]) return open(l[0].id);
    }).catch((e) => toastError(e, "读取边聊失败"));
    return () => { live = false; };
  }, [taskId]);

  // 增量先攒着，每帧合并一次，避免逐字重新排版
  useEffect(() => {
    const queue: SideChatEvent[] = [];
    let frame = 0;
    const flush = () => {
      frame = 0;
      const batch = queue.splice(0);
      let gap = false;
      setMessages((prev) => {
        let next = prev;
        for (const e of batch) {
          const id = e.type === "done" ? e.message.id : e.message_id;
          const i = next.findIndex((m) => m.id === id);
          if (i < 0) continue;
          const got = e.type === "done" ? e.message : e.type === "delta" && next[i].status === "streaming" ? applySideDelta(next[i], e) : next[i];
          if (!got) { gap = true; continue; }
          if (got !== next[i]) next = next.map((m, k) => (k === i ? got : m));
        }
        if (gap) queueMicrotask(() => { if (openId.current) open(openId.current).catch(() => {}); });
        return next;
      });
    };
    let dead = false;
    let off: (() => void) | undefined;
    onSideChatEvent((e) => {
      if (e.chat_id !== openId.current) {
        if (e.type === "done" && e.task_id === taskId) refreshList().catch(() => {});
        return;
      }
      if (e.type === "status") { setStatus(e.text); return; }
      if (e.type === "done") { setStatus(""); refreshList().catch(() => {}); }
      queue.push(e);
      if (!frame) frame = requestAnimationFrame(flush);
    }).then((f) => { if (dead) f(); else off = f; }).catch(() => {});
    return () => { dead = true; off?.(); cancelAnimationFrame(frame); };
  }, [taskId]);

  useEffect(() => {
    const el = scroller.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  }, [messages, status]);

  const ask = async (question: string, ctx: SideContext | null, into: string | null) => {
    if (!question.trim() || busy) return;
    setBusy(true);
    try {
      const mc = await model.prepare();
      const d = await api.sidechatAsk({ task_id: taskId, chat_id: into, agent: agentId, model: mc.model, effort: mc.effort, question, context: ctx });
      ++loadSeq.current;
      openId.current = d.chat.id;
      setChatId(d.chat.id);
      setMessages(d.messages);
      setText("");
      setContext(null);
      stick.current = true;
      refreshList().catch(() => {});
    } catch (e) {
      setText((t) => t || question);
      toastError(e, "边聊提问失败");
    } finally {
      setBusy(false);
    }
  };

  // 带入的引用放到输入框上方；带问题时直接提问，当前话题还在回答就另开一条
  useEffect(() => {
    if (!seed.seq) return;
    if (seed.chatId) { open(seed.chatId).catch((e) => toastError(e, "打开边聊失败")); return; }
    if (seed.context) setContext(seed.context);
    if (seed.question) void ask(seed.question, seed.context ?? null, streaming ? null : chatId);
    input.current?.focus();
  }, [seed.seq]);
  useEffect(() => { input.current?.focus(); }, []);

  const pickAgent = (id: string) => {
    setAgentId(id);
    try { localStorage.setItem(AGENT_KEY, id); } catch { /* 忽略 */ }
  };
  const send = () => { if (!streaming) void ask(text.trim(), context, chatId); };
  const remove = async () => {
    setMenu(false);
    if (!chat || !(await confirmDialog("删除这条边聊？", `「${chat.title}」的问答会从本机删除，主任务不受影响。`, { okText: "删除", danger: true }))) return;
    try {
      await api.sidechatDelete(chat.id);
      const rest = await refreshList();
      await open(rest[0]?.id ?? null);
    } catch (e) { toastError(e, "删除失败"); }
  };

  /** 在回答里选了文字就只带选中的部分 */
  const pickedText = (m: SideMessage) => {
    const sel = window.getSelection();
    const box = scroller.current?.querySelector(`[data-side-msg="${m.id}"]`);
    const picked = sel && !sel.isCollapsed && box?.contains(sel.anchorNode) && box.contains(sel.focusNode) ? sel.toString().trim() : "";
    return picked || m.content.trim();
  };
  const bringBack = (m: SideMessage) => {
    const full = pickedText(m);
    const quote = full.length > MAX_BRING_BACK ? `${full.slice(0, MAX_BRING_BACK)}…` : full;
    const agent = chat?.agent ?? agentId;
    onBringBack({ quote, chatId: m.chat_id, messageId: m.id, agentId: agent, agentName: agentDisplayName(agent, agents) });
    if (full.length > MAX_BRING_BACK) toast("只带回了前 2000 字", "可以先选中需要的段落，再点「带回主对话」", "info");
  };
  const spinOff = (m: SideMessage, base: string | null) => {
    setSpin(null);
    const q = messages.find((x) => x.ordinal === m.ordinal - 1)?.content ?? "";
    onSpinOff({ prompt: `## 背景\n${q}\n\n## 边聊结论\n${pickedText(m)}\n\n## 要做的事\n`, base });
  };

  return (
    <div className="sidepanel sidechat" data-testid="sidechat-panel" onKeyDown={(e) => { if (e.key === "Escape" && !e.nativeEvent.isComposing) { e.preventDefault(); onClose(); } }}>
      <div className="sp-h">
        <button ref={titleBtn} className="sc-title" disabled={!chats.length} aria-haspopup="menu" aria-expanded={menu} title={chats.length ? "切换边聊" : undefined} onClick={() => setMenu(true)}>
          <b>{chat?.title ?? "边聊"}</b>{chats.length > 0 && <Icon name="chevronDown" size={14} />}
        </button>
        <div className="spacer" />
        <span className="tag" title="边聊只能查看代码，不会改文件">只读</span>
        {chatId && <button className="btn icon ghost" title="新建边聊" aria-label="新建边聊" onClick={() => { void open(null); input.current?.focus(); }}><Icon name="plus" /></button>}
        <button className="btn icon ghost" title="关闭" aria-label="关闭边聊" onClick={onClose}><Icon name="x" /></button>
      </div>
      <div className="sc-list" ref={scroller} onScroll={(e) => { const el = e.currentTarget; stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 60; }}>
        {messages.length === 0 && (
          <div className="hl-empty">
            <Icon name="chat" size={22} className="empty-i" />
            <p>不打断主任务，顺手问一句</p>
            <p className="muted small">边聊能查看任务当前的代码，不会改文件，也不会进入主会话。</p>
          </div>
        )}
        {messages.map((m) => m.role === "user" ? (
          <div key={m.id} className="msg user"><div className="bubble">{m.content}</div></div>
        ) : (
          <div key={m.id} className="sc-answer" data-side-msg={m.id}>
            {m.reasoning && <details className="sc-think"><summary>思考过程</summary><p>{m.reasoning}</p></details>}
            {m.content && <Markdown text={m.content} inThread />}
            {m.status === "streaming" && <p className="sc-status" role="status"><span className="spin" />{status || "正在回答…"}</p>}
            {m.error && <p className={"sc-note" + (m.status === "failed" ? " err" : "")}>{m.error}</p>}
            {m.status === "interrupted" && !m.error && <p className="sc-note">已停止</p>}
            {m.citations.length > 0 && (
              <div className="sc-cites">
                {m.citations.map((c) => (
                  <button key={c} className="sc-cite" title={`复制路径 ${c}`} onClick={() => navigator.clipboard.writeText(c).then(() => toast("已复制路径", c, "success"), toastError)}>
                    <Icon name="file" size={12} /><span>{c.split("/").at(-1)}</span>
                  </button>
                ))}
              </div>
            )}
            {m.status !== "streaming" && m.content && (
              <div className="sc-acts" onMouseDown={(e) => e.preventDefault()}>
                {canBringBack && <button className="btn small" title="作为引用放进主输入框，不会自动发送；选中文字时只带选中部分" onClick={() => bringBack(m)}><Icon name="reply" size={14} />带回主对话</button>}
                <button className="btn small" aria-haspopup={branch ? "menu" : undefined} title="带着问题和结论新建一个任务" onClick={(e) => (branch ? setSpin({ el: e.currentTarget, id: m.id }) : spinOff(m, null))}><Icon name="external" size={14} />转独立任务</button>
                {!!m.usage?.total && <span className="muted small" title="这次提问的用量">{fmtTok(m.usage.total)} Token</span>}
              </div>
            )}
          </div>
        ))}
      </div>
      <div className="sc-dock">
        <div className="cmp glass">
          {context && (
            <div className="cmp-quotes">
              <div className="cmp-quote">
                <div className="cmp-quote-body">
                  <span className="cmp-quote-src"><Icon name={context.file_path ? "file" : "reply"} size={12} />{context.file_path ?? context.source_label ?? "引用"}</span>
                  {context.quote && <span className="cmp-quote-text">{context.quote}</span>}
                </div>
                <button className="btn icon mini ghost cmp-quote-del" aria-label="移除引用" title="移除引用" onClick={() => setContext(null)}><Icon name="x" size={12} /></button>
              </div>
            </div>
          )}
          <textarea ref={input} value={text} rows={Math.min(6, Math.max(2, text.split("\n").length))} placeholder="问代码、问原因，只查看不改动" aria-label="边聊提问"
            onChange={(e) => setText(e.target.value)}
            onKeyDown={(e) => { if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) { e.preventDefault(); send(); } }} />
          <div className="cmp-bar">
            <div className="bar-start">
              <AgentPicker value={agentId} onChange={pickAgent} disabled={streaming} />
              <ModelPicker agentId={agentId} value={model.choice} onChange={model.setChoice} />
            </div>
            <div className="bar-end">
              {streaming ? (
                <button className="btn send stop" title="停止边聊，主任务不受影响" aria-label="停止边聊" onClick={() => api.sidechatStop(chatId!).catch((e) => toastError(e, "停止失败"))}><Icon name="stop" size={12} /></button>
              ) : (
                <button className="btn primary send" title="提问" aria-label="提问" disabled={!text.trim() || busy} onClick={send}>{busy ? <span className="spin" /> : <Icon name="arrowUp" />}</button>
              )}
            </div>
          </div>
        </div>
      </div>
      {menu && (
        <Menu anchor={{ el: titleBtn.current! }} onClose={() => setMenu(false)}>
          {chats.map((c) => <MenuItem key={c.id} checked={c.id === chatId} kbd={c.streaming ? "回答中" : timeAgo(c.updated_at)} onClick={() => { setMenu(false); open(c.id).catch((e) => toastError(e, "打开边聊失败")); }}>{c.title}</MenuItem>)}
          {chat && <><hr /><MenuItem icon="trash" danger onClick={remove}>删除当前边聊</MenuItem></>}
        </Menu>
      )}
      {spin && (
        <Menu anchor={{ el: spin.el }} onClose={() => setSpin(null)}>
          <MenuItem icon="folder" onClick={() => spinOff(messages.find((m) => m.id === spin.id)!, null)}>从项目当前版本开始</MenuItem>
          <MenuItem icon="branch" onClick={() => spinOff(messages.find((m) => m.id === spin.id)!, branch!)}>从本任务分支开始（只含已提交的改动）</MenuItem>
        </Menu>
      )}
    </div>
  );
}
