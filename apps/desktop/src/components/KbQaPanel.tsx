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
  type QaUsage,
} from "../api";
import { actions, toast, toastError, useStore } from "../store";
import { ATTR_LABEL, CAT_LABEL } from "../kbLabels";
import { Icon } from "./Icon";
import { Markdown } from "./Markdown";
import { MethodTag } from "./MethodTag";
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
  usage?: QaUsage | null;
}

const REASON_LABEL: Record<string, string> = {
  manual: "手动",
  focus: "当前阅读",
  search: "检索命中",
  relevant: "相关",
  selected: "已选",
  overview: "概览",
};

const AGENT_LABEL: Record<string, string> = {
  codex: "Codex",
  claude: "Claude Code",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
};

const MAX_ATTACHMENTS = 20;

let agentsCache: QaAgentInfo[] | null = null;
const historyByProject = new Map<string, QaMessage[]>();
const threadByProject = new Map<string, string>();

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
  extraProjectIds = [],
  envKey = null,
  entries = [],
  currentEntry,
  focusTick,
  onSelectDoc,
  onClose,
}: {
  projectId: string;
  projectName: string;
  extraProjectIds?: string[];
  envKey?: string | null;
  entries?: KbEntry[];
  currentEntry?: KbEntry;
  focusTick?: number;
  onSelectDoc: (path: string) => void;
  onClose: () => void;
}) {
  const scopeKey = envKey ? `${projectId}@${envKey}` : projectId;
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
  const [excludedPaths, setExcludedPaths] = useState<Set<string>>(() => new Set());
  const [pinnedPaths, setPinnedPaths] = useState<string[]>([]);
  const [suppressAuto, setSuppressAuto] = useState(false);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [pickerQuery, setPickerQuery] = useState("");
  const [messages, setMessages] = useState<QaMessage[]>(() => historyByProject.get(scopeKey) ?? []);
  const [activeQaId, setActiveQaId] = useState<string | null>(null);
  const [starting, setStarting] = useState(false);

  const scroller = useRef<HTMLDivElement>(null);
  const inputRef = useRef<HTMLTextAreaElement>(null);
  const pickerRef = useRef<HTMLDivElement>(null);
  const stick = useRef(true);
  const activeQaRef = useRef<string | null>(null);
  const previewQueryRef = useRef<string>("");
  const pendingEvents = useRef<Map<string, KbQaEvent[]>>(new Map());

  useEffect(() => {
    activeQaRef.current = activeQaId;
  }, [activeQaId]);

  useEffect(() => {
    historyByProject.set(scopeKey, messages);
  }, [scopeKey, messages]);

  // 切换项目或环境时：停止旧上下文未完成的流式问答，重置附带编辑状态并切换历史
  useEffect(() => {
    setMessages(historyByProject.get(scopeKey) ?? []);
    setPreview(null);
    previewQueryRef.current = "";
    setExcludedPaths(new Set());
    setPinnedPaths([]);
    setSuppressAuto(false);
    setPickerOpen(false);
    setPickerQuery("");
    return () => {
      const runningId = activeQaRef.current;
      if (runningId) {
        api.kbQaStop(runningId).catch(() => {});
        activeQaRef.current = null;
      }
    };
  }, [scopeKey]);

  // 点击外部或按 Escape 关闭文档选择器
  useEffect(() => {
    if (!pickerOpen) return;
    const onDown = (e: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(e.target as Node)) {
        setPickerOpen(false);
      }
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.stopPropagation();
        setPickerOpen(false);
      }
    };
    document.addEventListener("mousedown", onDown);
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("mousedown", onDown);
      document.removeEventListener("keydown", onKey);
    };
  }, [pickerOpen]);

  // 点“问这篇”时确保当前文档已纳入附带清单并聚焦输入框
  useEffect(() => {
    if (focusTick && currentEntry) {
      setIncludeCurrent(true);
      setExcludedPaths((prev) => {
        if (!prev.has(currentEntry.path)) return prev;
        const next = new Set(prev);
        next.delete(currentEntry.path);
        return next;
      });
      if (suppressAuto) {
        setPinnedPaths((prev) => (prev.includes(currentEntry.path) ? prev : [...prev, currentEntry.path]));
      }
      inputRef.current?.focus();
    }
  }, [focusTick, currentEntry?.path, suppressAuto]);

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
        if (ev.thread_id) threadByProject.set(scopeKey, ev.thread_id);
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
        cur.usage = ev.usage ?? null;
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

  // 实时预览默认推荐附带的知识库条目
  const extraKey = extraProjectIds.join(",");
  const focusPath = includeCurrent && currentEntry ? currentEntry.path : null;
  useEffect(() => {
    if (!projectId) return;
    let off = false;
    const q = question.trim() || "项目概览";
    const t = setTimeout(() => {
      api
        .kbQaPreview(projectId, q, focusPath, extraProjectIds.length ? extraProjectIds : undefined, envKey)
        .then((ctx) => {
          if (off) return;
          previewQueryRef.current = question.trim();
          setPreview(ctx);
        })
        .catch(() => !off && setPreview(null));
    }, question.trim() ? 220 : 80);
    return () => {
      off = true;
      clearTimeout(t);
    };
  }, [projectId, question, focusPath, entries.length, extraKey, envKey]);

  // 发送前可编辑的最终附带文档清单（默认推荐 - 用户删除 + 用户手动勾选）
  const entryByPath = useMemo(() => new Map(entries.map((e) => [e.path, e])), [entries]);
  const autoCitations = useMemo(() => (suppressAuto ? [] : preview?.citations ?? []), [suppressAuto, preview]);
  const autoSet = useMemo(() => new Set(autoCitations.map((c) => c.path)), [autoCitations]);
  const pinnedSet = useMemo(() => new Set(pinnedPaths), [pinnedPaths]);

  const attachedDocs = useMemo<KbQaCitation[]>(() => {
    const out: KbQaCitation[] = [];
    const seen = new Set<string>();
    for (const c of autoCitations) {
      if (excludedPaths.has(c.path) || seen.has(c.path)) continue;
      seen.add(c.path);
      out.push(pinnedSet.has(c.path) ? { ...c, reason: "manual" } : c);
    }
    for (const path of pinnedPaths) {
      if (seen.has(path)) continue;
      const e = entryByPath.get(path);
      if (!e) continue;
      seen.add(path);
      out.push({
        path: e.path,
        title: e.title,
        category: e.category,
        policy: e.policy,
        stale: e.freshness.state === "stale",
        reason: "manual",
      });
    }
    return out;
  }, [autoCitations, excludedPaths, pinnedPaths, pinnedSet, entryByPath]);

  const attachedSet = useMemo(() => new Set(attachedDocs.map((d) => d.path)), [attachedDocs]);
  const isAttachmentEdited = suppressAuto || excludedPaths.size > 0 || pinnedPaths.length > 0;

  // 文档选择器搜索过滤
  const filteredEntries = useMemo(() => {
    const terms = pickerQuery.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (!terms.length) return entries;
    return entries.filter((e) => {
      const hay = `${e.title} ${e.path} ${e.tags.join(" ")} ${e.category} ${CAT_LABEL[e.category] ?? ""} ${e.scope} ${e.summary}`.toLowerCase();
      return terms.every((t) => hay.includes(t));
    });
  }, [entries, pickerQuery]);

  const removeAttachment = (path: string) => {
    setPinnedPaths((prev) => prev.filter((p) => p !== path));
    setExcludedPaths((prev) => {
      if (prev.has(path)) return prev;
      const next = new Set(prev);
      next.add(path);
      return next;
    });
    if (currentEntry?.path === path) {
      setIncludeCurrent(false);
    }
  };

  const addAttachment = (path: string) => {
    if (attachedSet.has(path)) return;
    if (attachedDocs.length >= MAX_ATTACHMENTS) {
      toast("附带文档已达上限", `单次最多附带 ${MAX_ATTACHMENTS} 篇文档，请先移除部分条目`, "warn");
      return;
    }
    setExcludedPaths((prev) => {
      if (!prev.has(path)) return prev;
      const next = new Set(prev);
      next.delete(path);
      return next;
    });
    setPinnedPaths((prev) => (prev.includes(path) ? prev : [...prev, path]));
  };

  const toggleAttachment = (path: string) => {
    if (attachedSet.has(path)) removeAttachment(path);
    else addAttachment(path);
  };

  const selectFilteredAttachments = () => {
    const toAdd = filteredEntries.map((e) => e.path).filter((p) => !attachedSet.has(p));
    if (!toAdd.length) return;
    const room = Math.max(0, MAX_ATTACHMENTS - attachedDocs.length);
    if (room === 0) {
      toast("附带文档已达上限", `单次最多附带 ${MAX_ATTACHMENTS} 篇文档`, "warn");
      return;
    }
    const chosen = toAdd.slice(0, room);
    setExcludedPaths((prev) => {
      const next = new Set(prev);
      for (const p of chosen) next.delete(p);
      return next;
    });
    setPinnedPaths((prev) => {
      const next = prev.slice();
      for (const p of chosen) if (!next.includes(p)) next.push(p);
      return next;
    });
    if (toAdd.length > room) {
      toast("已按上限勾选", `仅新增前 ${room} 篇（单次上限 ${MAX_ATTACHMENTS} 篇）`, "info");
    }
  };

  const clearAttachments = () => {
    setSuppressAuto(true);
    setPinnedPaths([]);
    setExcludedPaths(new Set());
    setIncludeCurrent(false);
  };

  const resetAttachments = () => {
    setSuppressAuto(false);
    setExcludedPaths(new Set());
    setPinnedPaths([]);
  };

  const toggleIncludeCurrent = (checked: boolean) => {
    setIncludeCurrent(checked);
    if (!currentEntry) return;
    if (checked) {
      setExcludedPaths((prev) => {
        if (!prev.has(currentEntry.path)) return prev;
        const next = new Set(prev);
        next.delete(currentEntry.path);
        return next;
      });
      if (suppressAuto) {
        addAttachment(currentEntry.path);
      }
    } else {
      removeAttachment(currentEntry.path);
    }
  };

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
        label: "梳理规范与故障复盘",
        prompt: "请总结本项目最重要的规范（AGENT_RULES）、操作规程和历史故障复盘要点。",
      },
      {
        label: "排查需复核文档",
        prompt: "请结合知识库目录和标注「需复核」的条目，梳理项目核心文档与代码现状的对应关系及建议核对的点。",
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

    // 是否把当前编辑器里的清单作为最终附带清单发送：
    // - 用户手动增删/清空过：始终严格按编辑后的清单发送（含清空为 []）
    // - 未编辑且来自输入框且预览已对齐当前问题：按预览所见即所得发送
    // - 未编辑且为快捷预设或输入防抖尚未完成：传 null 让后端针对该问题做实时检索
    const isManualSend = rawQuestion === undefined;
    const previewAligned = isManualSend && preview !== null && previewQueryRef.current === q;
    let selectedPaths: string[] | null = null;
    let manualPaths: string[] = [];
    if (isAttachmentEdited || previewAligned) {
      const list = attachedDocs.map((d) => d.path);
      if (forceFocus && !list.includes(forceFocus)) {
        list.unshift(forceFocus);
      }
      selectedPaths = list;
      manualPaths = pinnedPaths.filter((p) => list.includes(p));
    }

    setPickerOpen(false);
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
        citations: selectedPaths !== null ? attachedDocs : preview?.citations ?? [],
        totalEntries: preview?.total_entries ?? entries.length,
        statusText: "正在准备知识库上下文…",
        reasoning: "",
        answer: "",
        status: "streaming",
        error: null,
      },
    ]);

    try {
      const res = await api.kbQaAsk({
        project_id: projectId,
        extra_project_ids: extraProjectIds.length ? extraProjectIds : undefined,
        env_key: envKey,
        agent,
        model: chosenModel,
        effort: chosenEffort,
        question: q,
        focus_path: effectiveFocus,
        selected_paths: selectedPaths,
        manual_paths: manualPaths,
        history,
        thread_id: agent === "codex" && !isAttachmentEdited ? (threadByProject.get(scopeKey) ?? null) : null,
      });
      if (res.thread_id) {
        threadByProject.set(scopeKey, res.thread_id);
      }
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
    historyByProject.delete(scopeKey);
    threadByProject.delete(scopeKey);
  };

  const changeAgent = (next: string) => {
    setAgent(next);
    localStorage.setItem("dp.kbQaAgent", next);
    threadByProject.delete(scopeKey);
  };

  const changeModel = (next: ModelChoice) => {
    setModelChoice(next);
    localStorage.setItem("dp.kbQaModel", JSON.stringify(next));
    threadByProject.delete(scopeKey);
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
              自动检索 <code>docs/</code> 与 <code>.ai/</code> 知识库并附带上下文，发送前可自由增删文档。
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
              {m.citations.length > 0 ? (
                <div className="kb-used kbqa-cites">
                  <Icon name="book" size={13} />
                  <span>附带 {m.citations.length} 篇</span>
                  {m.citations.map((c) => (
                    <button
                      key={c.path}
                      title={`${c.path} · ${REASON_LABEL[c.reason] ?? c.reason}${c.stale ? `（${ATTR_LABEL.stale}）` : ""}`}
                      onClick={() => onSelectDoc(c.path)}
                    >
                      {c.stale && <i className="dot dot-w" />}
                      {c.title}
                      <em>{REASON_LABEL[c.reason] ?? c.reason}</em>
                    </button>
                  ))}
                </div>
              ) : (
                m.status !== "streaming" && (
                  <div className="kbqa-nocite muted small">未附带具体知识库文档正文</div>
                )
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
                    {m.usage && m.usage.total > 0 && (
                      <span
                        className="muted small"
                        title={`调用 ${m.usage.calls} 次 · 输入 ${m.usage.input.toLocaleString()}（缓存 ${m.usage.cached.toLocaleString()}，非缓存 ${Math.max(0, m.usage.input - m.usage.cached).toLocaleString()}）· 输出 ${m.usage.output.toLocaleString()}`}
                      >
                        {m.usage.calls} 次 · 非缓存 {Math.max(0, m.usage.input - m.usage.cached).toLocaleString()} / 共 {m.usage.total.toLocaleString()} tok
                      </span>
                    )}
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
        <div className="kbqa-att" ref={pickerRef}>
          <div className="kbqa-att-h">
            <span className="kbqa-att-label">
              <Icon name="book" size={13} />
              {attachedDocs.length > 0 ? `将附带 ${attachedDocs.length} 篇` : "未附带文档"}
              {isAttachmentEdited && <em className="kbqa-att-edited">已自定义</em>}
            </span>
            <div className="kbqa-att-acts">
              {entries.length > 0 && (
                <button
                  type="button"
                  className={"kbqa-att-btn" + (pickerOpen ? " on" : "")}
                  aria-expanded={pickerOpen}
                  onClick={() => setPickerOpen((v) => !v)}
                >
                  <Icon name="plus" size={11} />添加文档
                </button>
              )}
              {isAttachmentEdited && (
                <button type="button" className="kbqa-att-link" onClick={resetAttachments}>
                  恢复默认
                </button>
              )}
              {attachedDocs.length > 0 && (
                <button type="button" className="kbqa-att-link" onClick={clearAttachments}>
                  清空
                </button>
              )}
            </div>
          </div>

          {attachedDocs.length > 0 && (
            <div className="kbqa-att-list" role="list" aria-label="本次附带文档清单">
              {attachedDocs.map((c) => (
                <span
                  key={c.path}
                  role="listitem"
                  className={"kbqa-att-chip" + (c.reason === "manual" ? " manual" : "")}
                  title={`${c.path} · ${REASON_LABEL[c.reason] ?? c.reason}${c.stale ? `（${ATTR_LABEL.stale}）` : ""}`}
                >
                  <button type="button" className="kbqa-att-open" onClick={() => onSelectDoc(c.path)}>
                    {c.stale && <i className="dot dot-w" />}
                    <span className="kbqa-att-t">{c.title}</span>
                    <em>{REASON_LABEL[c.reason] ?? c.reason}</em>
                  </button>
                  <button
                    type="button"
                    className="kbqa-att-del"
                    aria-label={`移除 ${c.title}`}
                    title={`移除 ${c.path}`}
                    onClick={() => removeAttachment(c.path)}
                  >
                    <Icon name="x" size={10} />
                  </button>
                </span>
              ))}
            </div>
          )}

          {pickerOpen && (
            <div className="kbqa-picker glass" role="dialog" aria-label="选择附带文档">
              <div className="kbqa-picker-top">
                <label className="side-filter kbqa-picker-search">
                  <Icon name="search" size={13} />
                  <input
                    autoFocus
                    placeholder="搜索标题、路径、标签或分类…"
                    aria-label="搜索知识库文档"
                    value={pickerQuery}
                    onChange={(e) => setPickerQuery(e.target.value)}
                  />
                  {pickerQuery && (
                    <button type="button" aria-label="清空搜索" onClick={() => setPickerQuery("")}>
                      <Icon name="x" size={11} />
                    </button>
                  )}
                </label>
                <div className="kbqa-picker-meta">
                  <span>已选 {attachedDocs.length} / 共 {entries.length} 篇</span>
                  <div className="kbqa-picker-acts">
                    {filteredEntries.some((e) => !attachedSet.has(e.path)) && (
                      <button type="button" className="kbqa-att-link" onClick={selectFilteredAttachments}>
                        全选当前
                      </button>
                    )}
                    {isAttachmentEdited && (
                      <button type="button" className="kbqa-att-link" onClick={resetAttachments}>
                        恢复默认
                      </button>
                    )}
                    <button type="button" className="kbqa-att-link" onClick={() => setPickerOpen(false)}>
                      完成
                    </button>
                  </div>
                </div>
              </div>
              <div className="kbqa-picker-list">
                {filteredEntries.length === 0 ? (
                  <p className="sec-empty">没有匹配“{pickerQuery}”的文档</p>
                ) : (
                  filteredEntries.map((e) => {
                    const checked = attachedSet.has(e.path);
                    const isAuto = autoSet.has(e.path) && !excludedPaths.has(e.path);
                    const isManual = pinnedSet.has(e.path);
                    return (
                      <button
                        key={e.path}
                        type="button"
                        role="checkbox"
                        aria-checked={checked}
                        className={"kbqa-picker-row" + (checked ? " on" : "")}
                        onClick={() => toggleAttachment(e.path)}
                      >
                        <span className={"kbqa-chk" + (checked ? " on" : "")}>
                          {checked && <Icon name="check" size={11} />}
                        </span>
                        <span className="kbqa-picker-info">
                          <span className="kbqa-picker-t">
                            {e.api && <MethodTag method={e.api.method} />}
                            <b>{e.api ? `${e.api.name} ${e.api.path}`.trim() : e.title}</b>
                            <i className="kbqa-picker-cat">{CAT_LABEL[e.category] ?? e.category}</i>
                            {isManual ? (
                              <i className="kbqa-picker-tag manual">手动</i>
                            ) : isAuto ? (
                              <i className="kbqa-picker-tag">默认</i>
                            ) : null}
                            {e.freshness.state === "stale" && <i className="dot dot-w" title={ATTR_LABEL.stale} />}
                          </span>
                          <small>
                            {e.path}
                            {e.tags.length > 0 && ` · #${e.tags.slice(0, 3).join(" #")}`}
                          </small>
                        </span>
                      </button>
                    );
                  })
                )}
              </div>
            </div>
          )}
        </div>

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
                  onChange={(e) => toggleIncludeCurrent(e.target.checked)}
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
