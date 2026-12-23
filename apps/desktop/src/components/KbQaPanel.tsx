import { useEffect, useMemo, useRef, useState } from "react";
import {
  api,
  errText,
  onKbQaEvent,
  type KbEntry,
  type KbQaCitation,
  type KbQaContext,
  type KbQaEvent,
  type QaAgentInfo,
} from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";
import { ModelPicker, useModels, modelName, type ModelChoice } from "./ModelPicker";
import { Select } from "./Select";

interface QaMessage {
  localId: string;
  qaId: string | null;
  question: string;
  agent: string;
  model: string | null;
  citations: KbQaCitation[];
  totalEntries: number;
  statusText: string | null;
  reasoning: string;
  answer: string;
  status: "streaming" | "completed" | "interrupted" | "failed";
  error: string | null;
}

const REASON_LABEL: Record<string, string> = {
  focus: "当前阅读",
  search: "检索命中",
  relevant: "相关",
  overview: "概览",
};

const AGENT_LABEL: Record<string, string> = {
  codex: "Codex",
  claude: "Claude Code",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
};

let agentsCache: QaAgentInfo[] | null = null;
const historyByProject = new Map<string, QaMessage[]>();

function loadSavedModel(): ModelChoice {
  try {
    const raw = localStorage.getItem("dp.kbQaModel");
    if (raw) {
      const p = JSON.parse(raw);
      return { model: p.model ?? null, effort: p.effort ?? null };
    }
  } catch {
    /* 忽略异常缓存 */
  }
  return { model: null, effort: null };
}

export function KbQaPanel({
  projectId,
  projectName,
  currentEntry,
  focusTick,
  onSelectDoc,
  onClose,
}: {
  projectId: string;
  projectName: string;
  currentEntry?: KbEntry;
  focusTick?: number;
  onSelectDoc: (path: string) => void;
  onClose: () => void;
}) {
  const settings = useStore((s) => s.settings);
  const { models } = useModels();
  const [agents, setAgents] = useState<QaAgentInfo[]>(agentsCache ?? []);
  const [agent, setAgent] = useState<string>(() => localStorage.getItem("dp.kbQaAgent") ?? "codex");
  const [modelChoice, setModelChoice] = useState<ModelChoice>(() => {
    const saved = loadSavedModel();
    return saved.model ? saved : { model: settings?.model ?? null, effort: settings?.effort ?? null };
  });
  const [includeCurrent, setIncludeCurrent] = useState<boolean>(!!currentEntry);
  const [question, setQuestion] = useState("");
  const [preview, setPreview] = useState<KbQaContext | null>(null);
  const [messages, setMessages] = useState<QaMessage[]>(() => historyByProject.get(projectId) ?? []);
  const [activeQaId, setActiveQaId] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);

  const scroller = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const stick = useRef(true);
  const activeQaRef = useRef<string | null>(null);
  const pendingEvents = useRef<Map<string, KbQaEvent[]>>(new Map());

  useEffect(() => {
    activeQaRef.current = activeQaId;
  }, [activeQaId]);

  useEffect(() => {
    historyByProject.set(projectId, messages);
  }, [projectId, messages]);

  // 切换项目时：停止旧项目未完成的流式问答并切换历史
  useEffect(() => {
    setMessages(historyByProject.get(projectId) ?? []);
    setPreview(null);
    return () => {
      const runningId = activeQaRef.current;
      if (runningId) {
        api.kbQaStop(runningId).catch(() => {});
        activeQaRef.current = null;
      }
    };
  }, [projectId]);

  // 点“问这篇”时勾选附带当前文档并聚焦输入框
  useEffect(() => {
    if (focusTick && currentEntry) {
      setIncludeCurrent(true);
      inputRef.current?.focus();
    }
  }, [focusTick, currentEntry?.path]);

  // 探测本机可用 Agent
  const loadAgents = (force = false) => {
    if (!force && agentsCache) {
      setAgents(agentsCache);
      return;
    }
    api
      .kbQaAgents()
      .then((list) => {
        agentsCache = list;
        setAgents(list);
        setAgent((cur) => {
          const curInfo = list.find((a) => a.id === cur);
          if (curInfo?.available) return cur;
          return list.find((a) => a.available)?.id ?? cur ?? "codex";
        });
      })
      .catch(toastError);
  };
  useEffect(() => {
    loadAgents(false);
  }, []);

  // 应用单个流式事件到消息列表
  const applyEvent = (list: QaMessage[], ev: KbQaEvent): { next: QaMessage[]; matched: boolean } => {
    let idx = list.findIndex((m) => m.qaId === ev.qa_id);
    if (idx < 0) {
      // invoke 返回前事件已到达：绑定到最新的等待中的 streaming 消息
      idx = list.findIndex((m) => m.qaId === null && m.status === "streaming");
    }
    if (idx < 0) return { next: list, matched: false };

    const next = list.slice();
    const cur = { ...next[idx], qaId: ev.qa_id };
    switch (ev.type) {
      case "started":
        cur.agent = ev.agent;
        cur.model = ev.model;
        cur.citations = ev.citations;
        cur.totalEntries = ev.total_entries;
        break;
      case "status":
        cur.statusText = ev.text;
        break;
      case "delta":
        if (ev.kind === "reasoning") {
          cur.reasoning += ev.delta;
        } else {
          cur.answer += ev.delta;
          cur.statusText = null;
        }
        break;
      case "done":
        cur.statusText = null;
        cur.status = ev.status === "interrupted" ? "interrupted" : ev.status === "failed" ? "failed" : "completed";
        cur.error = ev.error;
        break;
    }
    next[idx] = cur;
    return { next, matched: true };
  };

  // 订阅流式事件
  useEffect(() => {
    let disposed = false;
    const un = onKbQaEvent((ev) => {
      if (disposed) return;
      if (ev.type === "started") {
        setActiveQaId((cur) => cur ?? ev.qa_id);
      }
      if (ev.type === "done") {
        setActiveQaId((cur) => (cur === ev.qa_id ? null : cur));
      }
      setMessages((prev) => {
        const res = applyEvent(prev, ev);
        if (!res.matched) {
          const buf = pendingEvents.current.get(ev.qa_id) ?? [];
          buf.push(ev);
          pendingEvents.current.set(ev.qa_id, buf);
          return prev;
        }
        return res.next;
      });
    });
    return () => {
      disposed = true;
      un.then((f) => f());
    };
  }, []);

  // 自动跟随流式输出滚动到底部
  useEffect(() => {
    const el = scroller.current;
    if (el && stick.current) {
      el.scrollTop = el.scrollHeight;
    }
  }, [messages]);

  // 实时预览将附带的知识库条目
  const focusPath = includeCurrent && currentEntry ? currentEntry.path : null;
  useEffect(() => {
    if (!projectId) return;
    let off = false;
    const q = question.trim() || "项目概览";
    const t = setTimeout(() => {
      api
        .kbQaPreview(projectId, q, focusPath)
        .then((ctx) => !off && setPreview(ctx))
        .catch(() => !off && setPreview(null));
    }, question.trim() ? 220 : 80);
    return () => {
      off = true;
      clearTimeout(t);
    };
  }, [projectId, question, focusPath]);

  const currentAgent = useMemo(() => agents.find((a) => a.id === agent), [agents, agent]);
  const isStreaming = starting || activeQaId !== null || messages.some((m) => m.status === "streaming");
  const agentUnavailable = !!currentAgent && !currentAgent.available;

  const presets = useMemo(() => {
    const base = [
      {
        label: "总结项目信息",
        prompt: "请结合项目知识库和仓库结构，总结这个项目的定位、核心架构、主要模块与当前现状。",
      },
      {
        label: "梳理规范与踩坑",
        prompt: "请总结本项目最重要的规则（AGENT_RULES）、SOP 流程和历史踩坑注意事项。",
      },
      {
        label: "排查待更新文档",
        prompt: "请结合知识库目录和可能过期的提示，梳理项目核心文档与代码现状的对应关系及建议核对的点。",
      },
    ];
    if (currentEntry) {
      base.unshift({
        label: `解读《${currentEntry.title.slice(0, 14)}${currentEntry.title.length > 14 ? "…" : ""}》`,
        prompt: `请用简明结构总结当前文档《${currentEntry.title}》（${currentEntry.path}）的核心结论、适用范围与关键约束。`,
      });
    }
    return base;
  }, [currentEntry]);

  const ask = async (rawQuestion?: string, forceFocus?: string | null) => {
    const q = (rawQuestion ?? question).trim();
    if (!q || isStreaming || agentUnavailable) return;

    const history = messages
      .filter((m) => m.status === "completed" && m.answer.trim().length > 0)
      .slice(-4)
      .map((m) => ({ question: m.question, answer: m.answer }));

    const localId = `qa-${Date.now()}-${Math.random().toString(36).slice(2, 7)}`;
    const chosenModel = agent === "codex" ? modelChoice.model : null;
    const chosenEffort = agent === "codex" ? modelChoice.effort : null;
    const effectiveFocus = forceFocus !== undefined ? forceFocus : focusPath;

    setStarting(true);
    stick.current = true;
    if (rawQuestion === undefined) setQuestion("");

    setMessages((prev) => [
      ...prev,
      {
        localId,
        qaId: null,
        question: q,
        agent,
        model: chosenModel,
        citations: preview?.citations ?? [],
        totalEntries: preview?.total_entries ?? 0,
        statusText: "正在检索知识库上下文…",
        reasoning: "",
        answer: "",
        status: "streaming",
        error: null,
      },
    ]);

    try {
      const res = await api.kbQaAsk({
        project_id: projectId,
        agent,
        model: chosenModel,
        effort: chosenEffort,
        question: q,
        focus_path: effectiveFocus,
        history,
      });
      setActiveQaId(res.qa_id);
      setMessages((prev) => {
        let next = prev.map((m) =>
          m.localId === localId
            ? {
                ...m,
                qaId: res.qa_id,
                agent: res.agent,
                model: res.model,
                citations: res.citations,
                totalEntries: res.total_entries,
              }
            : m,
        );
        // 回放在 invoke 返回前到达的早到事件
        const queued = pendingEvents.current.get(res.qa_id);
        if (queued?.length) {
          pendingEvents.current.delete(res.qa_id);
          for (const ev of queued) {
            const applied = applyEvent(next, ev);
            next = applied.next;
            if (ev.type === "done") {
              setActiveQaId((cur) => (cur === res.qa_id ? null : cur));
            }
          }
        }
        return next;
      });
    } catch (e) {
      const msg = errText(e);
      setMessages((prev) =>
        prev.map((m) =>
          m.localId === localId ? { ...m, status: "failed", statusText: null, error: msg } : m,
        ),
      );
      toastError(e, "知识库问答失败");
    } finally {
      setStarting(false);
    }
  };

  const stop = async () => {
    const id = activeQaId ?? messages.find((m) => m.status === "streaming")?.qaId;
    if (!id) return;
    try {
      await api.kbQaStop(id);
    } catch (e) {
      toastError(e, "停止失败");
    }
  };

  const clear = () => {
    if (isStreaming) stop();
    setMessages([]);
    historyByProject.delete(projectId);
  };

  const changeAgent = (next: string) => {
    setAgent(next);
    localStorage.setItem("dp.kbQaAgent", next);
  };

  const changeModel = (next: ModelChoice) => {
    setModelChoice(next);
    localStorage.setItem("dp.kbQaModel", JSON.stringify(next));
  };

  const agentOptions = agents.map((a) => ({
    value: a.id,
    label: a.name + (a.available ? "" : "（未安装）"),
    hint: a.detail,
  }));

  return (
    <aside className="kbqa" aria-label="知识库问答">
      <header className="kbqa-h">
        <div className="kbqa-title">
          <Icon name="spark" size={15} />
          <b>问知识库</b>
          <span className="pill">{projectName}</span>
        </div>
        <div className="kbqa-h-acts">
          {messages.length > 0 && (
            <button className="btn small ghost" title="清空当前项目问答记录" onClick={clear}>
              清空
            </button>
          )}
          <button className="btn icon ghost" title="关闭问答面板" aria-label="关闭问答面板" onClick={onClose}>
            <Icon name="x" />
          </button>
        </div>
      </header>

      <div className="kbqa-agentbar">
        <Select
          label="选择 Agent"
          icon="spark"
          value={agent}
          onChange={changeAgent}
          placeholder="选择 Agent"
          options={
            agentOptions.length
              ? agentOptions
              : [{ value: "codex", label: "Codex", hint: "检测本机 Agent 中…" }]
          }
        />
        {agent === "codex" && <ModelPicker value={modelChoice} onChange={changeModel} />}
        <button
          className="btn icon ghost"
          title="重新探测本机 Agent"
          aria-label="重新探测本机 Agent"
          onClick={() => loadAgents(true)}
        >
          <Icon name="refresh" size={13} />
        </button>
        <span className="spacer" />
        <span className="kbqa-ro" title="问答仅读取知识库与项目文件，不会修改任何代码">
          <Icon name="shield" size={12} />只读
        </span>
      </div>

      {agentUnavailable && currentAgent && (
        <div className="banner warn kbqa-warn">
          <Icon name="alert" />
          <span className="banner-t">{currentAgent.detail}。请改选其他已安装 Agent，或安装后点击刷新。</span>
        </div>
      )}

      <div
        className="kbqa-thread"
        ref={scroller}
        onScroll={(e) => {
          const el = e.currentTarget;
          stick.current = el.scrollHeight - el.scrollTop - el.clientHeight < 64;
        }}
      >
        {messages.length === 0 ? (
          <div className="kbqa-empty">
            <Icon name="spark" size={24} className="empty-i" />
            <p className="kbqa-empty-t">选一个本机 Agent，快速查询项目信息或任意问题</p>
            <p className="muted small">
              自动检索 <code>docs/</code> 与 <code>.ai/</code> 知识库并附带上下文，回答实时流式呈现。
            </p>
            <div className="kbqa-presets">
              {presets.map((p) => (
                <button
                  key={p.label}
                  className="kbqa-preset"
                  disabled={isStreaming || agentUnavailable}
                  onClick={() => ask(p.prompt, p.label.startsWith("解读") ? currentEntry?.path ?? null : focusPath)}
                >
                  <Icon name="spark" size={12} />
                  <span>{p.label}</span>
                </button>
              ))}
            </div>
          </div>
        ) : (
          messages.map((m) => (
            <div key={m.localId} className="kbqa-turn">
              <div className="kbqa-q">
                <div className="bubble">{m.question}</div>
              </div>
              {m.citations.length > 0 && (
                <div className="kb-used kbqa-cites">
                  <Icon name="book" size={13} />
                  <span>附带 {m.citations.length} 篇</span>
                  {m.citations.map((c) => (
                    <button
                      key={c.path}
                      title={`${c.path} · ${REASON_LABEL[c.reason] ?? c.reason}${c.stale ? "（可能过期）" : ""}`}
                      onClick={() => onSelectDoc(c.path)}
                    >
                      {c.stale && <i className="dot dot-w" />}
                      {c.title}
                      <em>{REASON_LABEL[c.reason] ?? c.reason}</em>
                    </button>
                  ))}
                </div>
              )}
              <div className="kbqa-a">
                <div className="kbqa-a-meta">
                  <span className="kbqa-agent-tag">
                    {AGENT_LABEL[m.agent] ?? m.agent}
                    {m.model && <> · {modelName(models, m.model) ?? m.model}</>}
                  </span>
                  {m.status === "streaming" && (
                    <span className="kbqa-live">
                      <span className="spin" />
                      {m.statusText ?? "正在流式生成…"}
                    </span>
                  )}
                  {m.status === "interrupted" && <span className="muted small">已停止</span>}
                </div>
                {m.reasoning && (
                  <details className="kbqa-reason">
                    <summary>思考过程</summary>
                    <div className="think muted">{m.reasoning}</div>
                  </details>
                )}
                {m.answer ? (
                  <div className={"kbqa-md" + (m.status === "streaming" ? " streaming" : "")}>
                    <Markdown text={m.answer} />
                  </div>
                ) : m.status === "streaming" ? (
                  <p className="muted small kbqa-wait">
                    <span className="shimmer">{m.statusText ?? "等待模型首字输出…"}</span>
                  </p>
                ) : null}
                {m.error && (
                  <div className="err-card">
                    <Icon name="alert" />
                    <span>{m.error}</span>
                  </div>
                )}
                {m.status !== "streaming" && (
                  <div className="kbqa-a-acts">
                    {m.answer && (
                      <button
                        className="btn small ghost"
                        onClick={() => {
                          navigator.clipboard.writeText(m.answer).then(() => toast("已复制回答", undefined, "success")).catch(toastError);
                        }}
                      >
                        <Icon name="copy" size={12} />复制
                      </button>
                    )}
                    <button
                      className="btn small ghost"
                      disabled={isStreaming || agentUnavailable}
                      onClick={() => ask(m.question)}
                    >
                      <Icon name="refresh" size={12} />重问
                    </button>
                    {m.answer && (
                      <button
                        className="btn small ghost"
                        title="带此问答背景跳转到新任务继续执行改动"
                        onClick={() =>
                          actions.go({
                            kind: "new",
                            projectId,
                            prompt: `基于以下知识库问答背景继续处理：\n\n问题：${m.question}\n\n关键结论：\n${m.answer.slice(0, 1200)}`,
                          })
                        }
                      >
                        <Icon name="compose" size={12} />转任务…
                      </button>
                    )}
                  </div>
                )}
              </div>
            </div>
          ))
        )}
      </div>

      <div className="kbqa-composer">
        {preview && preview.citations.length > 0 && (
          <div className="kb-used kbqa-preview">
            <Icon name="book" size={13} />
            <span>将附带</span>
            {preview.citations.slice(0, 4).map((c) => (
              <button key={c.path} title={`${c.path} · ${REASON_LABEL[c.reason] ?? c.reason}`} onClick={() => onSelectDoc(c.path)}>
                {c.stale && <i className="dot dot-w" />}
                {c.title}
              </button>
            ))}
            {preview.citations.length > 4 && <span className="muted small">+{preview.citations.length - 4} 篇</span>}
          </div>
        )}
        <div className="kbqa-box">
          <textarea
            ref={inputRef}
            className="kbqa-input"
            rows={2}
            placeholder="问项目概览、架构或任意问题（⌘/Ctrl + Enter 发送）"
            value={question}
            onChange={(e) => setQuestion(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
                e.preventDefault();
                ask();
              }
            }}
          />
          <div className="kbqa-bar">
            {currentEntry && (
              <label className="chip kbqa-focus-chip" title={`将当前阅读的 ${currentEntry.path} 一起附带给 Agent`}>
                <input
                  type="checkbox"
                  className="switch"
                  checked={includeCurrent}
                  onChange={(e) => setIncludeCurrent(e.target.checked)}
                />
                附带当前文档
              </label>
            )}
            <div className="spacer" />
            {isStreaming ? (
              <button className="btn small danger" onClick={stop}>
                <Icon name="stop" size={12} />停止
              </button>
            ) : (
              <button
                className="btn primary send"
                title="发送（⌘/Ctrl + Enter）"
                aria-label="发送问题"
                disabled={!question.trim() || agentUnavailable}
                onClick={() => ask()}
              >
                <Icon name="arrowUp" />
              </button>
            )}
          </div>
        </div>
      </div>
    </aside>
  );
}
