import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";
import { agentDisplayName } from "../agent";
import { timeAgo, type TaskHighlight } from "../api";
import { useStore } from "../store";
import { formatQuoteSource, type QuoteReply, type SelectionCapture } from "../threadSelection";
import { Icon } from "./Icon";

/** 会话选字浮动工具条：复刻 Hermesh「回复 / 标记」，支持 Esc 关闭、自动避让视口边缘、深浅色自适应。 */
export function SelectionToolbar({
  selection,
  onReply,
  onHighlight,
  onSideChat,
  onClose,
}: {
  selection: SelectionCapture;
  onReply: (sel: SelectionCapture) => void;
  onHighlight: (sel: SelectionCapture) => void;
  onSideChat?: (sel: SelectionCapture) => void;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const w = el.offsetWidth || 156;
    const h = el.offsetHeight || 34;
    const centerX = selection.rect.left + selection.rect.width / 2;
    const left = Math.max(12, Math.min(centerX - w / 2, window.innerWidth - w - 12));
    // 默认贴在选区上方 8px，若靠近顶栏则自动翻到选区下方
    let top = selection.rect.top - h - 8;
    if (top < 52) {
      top = Math.min(window.innerHeight - h - 12, selection.rect.bottom + 8);
    }
    setPos({ left, top });
  }, [selection]);

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onClose();
      }
    };
    const onDown = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) {
        onClose();
      }
    };
    window.addEventListener("keydown", onKey, true);
    window.addEventListener("mousedown", onDown, true);
    return () => {
      window.removeEventListener("keydown", onKey, true);
      window.removeEventListener("mousedown", onDown, true);
    };
  }, [onClose]);

  return createPortal(
    <div
      ref={ref}
      className="sel-toolbar glass"
      role="toolbar"
      aria-label="选字操作"
      data-testid="selection-toolbar"
      style={pos ? { left: `${pos.left}px`, top: `${pos.top}px` } : { left: 0, top: 0, visibility: "hidden" }}
      onMouseDown={(e) => e.preventDefault()}
    >
      <button
        type="button"
        className="sel-tb-btn"
        data-testid="sel-reply-btn"
        title="引用选中文字回复"
        onClick={() => onReply(selection)}
      >
        <Icon name="reply" size={14} />
        <span>回复</span>
      </button>
      <span className="sel-tb-sep" aria-hidden="true" />
      <button
        type="button"
        className="sel-tb-btn"
        data-testid="sel-highlight-btn"
        title="高亮并持久保存这段文字"
        onClick={() => onHighlight(selection)}
      >
        <Icon name="bookmark" size={14} />
        <span>标记</span>
      </button>
      {onSideChat && (
        <>
          <span className="sel-tb-sep" aria-hidden="true" />
          <button type="button" className="sel-tb-btn" data-testid="sel-sidechat-btn" title="就这段文字在边聊提问，不打断主任务" onClick={() => onSideChat(selection)}>
            <Icon name="chat" size={14} />
            <span>边聊</span>
          </button>
        </>
      )}
    </div>,
    document.body,
  );
}

/** 输入栏上方的引用块列表：展示选字来源（Agent / 轮次），支持点击回跳与单条删除。 */
export function ComposerQuoteStrip({
  quotes,
  onRemove,
  onJump,
}: {
  quotes: QuoteReply[];
  onRemove: (id: string) => void;
  onJump?: (q: QuoteReply) => void;
}) {
  if (quotes.length === 0) return null;
  return (
    <div className="cmp-quotes" data-testid="composer-quote-strip">
      {quotes.map((q) => (
        <div key={q.id} className="cmp-quote" data-testid="composer-quote-item">
          <button
            type="button"
            className="cmp-quote-body"
            title={q.sourceRole === "sidechat" ? "点击打开这条边聊" : "点击定位原文"}
            onClick={() => onJump?.(q)}
          >
            <span className="cmp-quote-src">
              <Icon name="reply" size={12} />
              引用 · {formatQuoteSource(q.sourceRole, q.agentName, q.turnOrdinal)}
            </span>
            <span className="cmp-quote-text">{q.quote}</span>
          </button>
          <button
            type="button"
            className="btn icon mini ghost cmp-quote-del"
            aria-label="移除引用"
            title="移除引用"
            onClick={() => onRemove(q.id)}
          >
            <Icon name="x" size={12} />
          </button>
        </div>
      ))}
    </div>
  );
}

/** 右侧持久化标记面板：按轮次展示全部高亮，支持一键跳转定位、转入回复与取消标记。 */
export function HighlightsPanel({
  highlights,
  activeId,
  onJump,
  onReply,
  onRemove,
  onClose,
}: {
  highlights: TaskHighlight[];
  activeId: string | null;
  onJump: (hl: TaskHighlight) => void;
  onReply: (hl: TaskHighlight) => void;
  onRemove: (hl: TaskHighlight) => void;
  onClose: () => void;
}) {
  const agents = useStore((s) => s.agents);
  return (
    <div className="sidepanel" data-testid="highlights-panel">
      <div className="sp-h">
        <b>标记</b>
        {highlights.length > 0 && <span className="muted small">{highlights.length} 条</span>}
        <div className="spacer" />
        <button className="btn icon ghost" title="关闭" aria-label="关闭标记面板" onClick={onClose}>
          <Icon name="x" />
        </button>
      </div>
      <div className="hl-list">
        {highlights.length === 0 ? (
          <div className="hl-empty">
            <Icon name="bookmark" size={22} className="empty-i" />
            <p>暂无标记</p>
            <p className="muted small">在会话记录中划选任意文字，点击浮动工具条「标记」即可高亮并持久保存。</p>
          </div>
        ) : (
          highlights.map((hl) => {
            const agentName = hl.agent_id ? agentDisplayName(hl.agent_id, agents) : "Agent";
            const src = formatQuoteSource(hl.source_role, agentName, hl.turn_ordinal);
            return (
              <div
                key={hl.id}
                className={"hl-card" + (activeId === hl.id ? " active" : "")}
                data-testid="highlight-card"
              >
                <button
                  type="button"
                  className="hl-card-main"
                  onClick={() => onJump(hl)}
                  title="点击跳转定位到原文"
                >
                  <div className="hl-card-meta">
                    <span className="pill">{src}</span>
                    <time>{timeAgo(hl.created_at)}</time>
                  </div>
                  <div className="hl-card-quote">{hl.quote}</div>
                </button>
                <div className="hl-card-acts">
                  <button
                    type="button"
                    className="btn small ghost"
                    onClick={() => onReply(hl)}
                    title="带入输入框引用回复"
                  >
                    <Icon name="reply" size={12} />
                    回复
                  </button>
                  <button
                    type="button"
                    className="btn small ghost danger"
                    data-testid="highlight-remove-btn"
                    onClick={() => onRemove(hl)}
                    title="取消这段高亮标记"
                  >
                    <Icon name="trash" size={12} />
                    取消标记
                  </button>
                </div>
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
