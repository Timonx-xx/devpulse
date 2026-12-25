// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TaskHighlight } from "../src/api";
import {
  applyHighlightsToElement,
  clearHighlightsFromElement,
  formatQuotedDispatch,
  formatQuoteSource,
  type QuoteReply,
  type SelectionCapture,
} from "../src/threadSelection";
import { ComposerQuoteStrip, HighlightsPanel, SelectionToolbar } from "../src/components/ThreadAnnotations";

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeHighlight(partial: Partial<TaskHighlight> = {}): TaskHighlight {
  return {
    id: partial.id ?? "hl-1",
    task_id: partial.task_id ?? "t-1",
    turn_id: partial.turn_id ?? "turn-1",
    item_id: partial.item_id ?? "item-1",
    turn_ordinal: partial.turn_ordinal ?? 2,
    source_role: partial.source_role ?? "agent",
    agent_id: partial.agent_id ?? "codex",
    quote: partial.quote ?? "需要补齐重试回退",
    prefix: partial.prefix ?? "结论：",
    suffix: partial.suffix ?? "并写单测",
    start_offset: partial.start_offset ?? 3,
    end_offset: partial.end_offset ?? 11,
    color: partial.color ?? "amber",
    created_at: partial.created_at ?? Date.now() - 60_000,
  };
}

describe("threadSelection quote formatting & DOM highlight renderer", () => {
  it("formats quote dispatch with Agent/Turn headers and multiline quotes", () => {
    const quotes: QuoteReply[] = [
      {
        id: "q1",
        quote: "第一行结论\n第二行细节",
        turnId: "turn-2",
        itemId: "item-5",
        turnOrdinal: 2,
        sourceRole: "agent",
        agentId: "codex",
        agentName: "Codex",
      },
      {
        id: "q2",
        quote: "我的原始诉求",
        turnId: "turn-1",
        itemId: "prompt",
        turnOrdinal: 1,
        sourceRole: "user",
        agentId: "codex",
        agentName: "Codex",
      },
    ];
    expect(formatQuoteSource("agent", "Codex", 2)).toBe("Codex · 第 2 轮");
    expect(formatQuoteSource("user", "Codex", 1)).toBe("我 · 第 1 轮");

    const out = formatQuotedDispatch(quotes, "请按这两点一起修");
    expect(out).toContain("> [引用 · Codex · 第 2 轮]\n> 第一行结论\n> 第二行细节");
    expect(out).toContain("> [引用 · 我 · 第 1 轮]\n> 我的原始诉求");
    expect(out.endsWith("\n\n请按这两点一起修")).toBe(true);
  });

  it("applies highlights across inline elements idempotently and falls back via prefix/suffix", () => {
    const box = document.createElement("div");
    box.innerHTML = "<p>结论：<strong>需要补齐</strong><code>重试回退</code>并写单测，重复段：需要补齐重试回退。</p>";

    const hl = makeHighlight({
      start_offset: 999, // 故意给错偏移以测试前后上下文回退匹配
      end_offset: 1007,
      quote: "需要补齐重试回退",
      prefix: "结论：",
      suffix: "并写单测",
    });

    applyHighlightsToElement(box, [hl]);
    const marks = box.querySelectorAll('mark.dp-hl[data-hl-id="hl-1"]');
    expect(marks.length).toBe(2); // 跨 <strong> 与 <code> 分别包裹
    expect(Array.from(marks).map((m) => m.textContent).join("")).toBe("需要补齐重试回退");
    expect(box.textContent).toBe("结论：需要补齐重试回退并写单测，重复段：需要补齐重试回退。");

    // 幂等重复渲染不会嵌套 mark
    applyHighlightsToElement(box, [hl]);
    expect(box.querySelectorAll("mark.dp-hl mark.dp-hl").length).toBe(0);
    expect(box.querySelectorAll('mark.dp-hl[data-hl-id="hl-1"]').length).toBe(2);

    // 清理后恢复干净文本节点
    clearHighlightsFromElement(box);
    expect(box.querySelectorAll("mark.dp-hl").length).toBe(0);
    expect(box.textContent).toBe("结论：需要补齐重试回退并写单测，重复段：需要补齐重试回退。");
  });
});

describe("ThreadAnnotations UI components", () => {
  let host: HTMLDivElement;

  beforeEach(() => {
    host = document.createElement("div");
    document.body.appendChild(host);
  });

  afterEach(() => {
    host.remove();
    vi.restoreAllMocks();
  });

  it("SelectionToolbar triggers reply/highlight and closes on Escape", async () => {
    const onReply = vi.fn();
    const onHighlight = vi.fn();
    const onClose = vi.fn();
    const sel: SelectionCapture = {
      anchor: {
        turnId: "t1",
        itemId: "i1",
        turnOrdinal: 1,
        sourceRole: "agent",
        agentId: "codex",
        agentName: "Codex",
      },
      quote: "关键结论片段",
      prefix: "",
      suffix: "",
      startOffset: 0,
      endOffset: 6,
      rect: { left: 200, top: 180, right: 320, bottom: 200, width: 120, height: 20 },
    };

    const root = createRoot(host);
    await act(async () => {
      root.render(
        <SelectionToolbar
          selection={sel}
          onReply={onReply}
          onHighlight={onHighlight}
          onClose={onClose}
        />,
      );
    });

    const replyBtn = document.body.querySelector<HTMLButtonElement>('[data-testid="sel-reply-btn"]');
    const hlBtn = document.body.querySelector<HTMLButtonElement>('[data-testid="sel-highlight-btn"]');
    expect(replyBtn).not.toBeNull();
    expect(hlBtn).not.toBeNull();

    await act(async () => {
      replyBtn!.click();
      hlBtn!.click();
    });
    expect(onReply).toHaveBeenCalledTimes(1);
    expect(onHighlight).toHaveBeenCalledTimes(1);

    await act(async () => {
      window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
    });
    expect(onClose).toHaveBeenCalledTimes(1);

    await act(async () => {
      root.unmount();
    });
  });

  it("ComposerQuoteStrip renders quotes and supports deletion", async () => {
    const onRemove = vi.fn();
    const quotes: QuoteReply[] = [
      {
        id: "q-1",
        quote: "请核对迁移版本号",
        turnId: "t-1",
        itemId: "i-1",
        turnOrdinal: 3,
        sourceRole: "agent",
        agentId: "codex",
        agentName: "Codex",
      },
    ];
    const root = createRoot(host);
    await act(async () => {
      root.render(<ComposerQuoteStrip quotes={quotes} onRemove={onRemove} />);
    });

    expect(host.textContent).toContain("引用 · Codex · 第 3 轮");
    expect(host.textContent).toContain("请核对迁移版本号");
    const delBtn = host.querySelector<HTMLButtonElement>('button[aria-label="移除引用"]');
    expect(delBtn).not.toBeNull();
    await act(async () => {
      delBtn!.click();
    });
    expect(onRemove).toHaveBeenCalledWith("q-1");

    await act(async () => {
      root.unmount();
    });
  });

  it("HighlightsPanel lists persisted highlights, jumps, replies, and removes", async () => {
    const onJump = vi.fn();
    const onReply = vi.fn();
    const onRemove = vi.fn();
    const hl = makeHighlight();

    const root = createRoot(host);
    await act(async () => {
      root.render(
        <HighlightsPanel
          highlights={[hl]}
          activeId={hl.id}
          onJump={onJump}
          onReply={onReply}
          onRemove={onRemove}
          onClose={() => {}}
        />,
      );
    });

    expect(host.textContent).toContain("需要补齐重试回退");
    expect(host.textContent).toContain("第 2 轮");

    const mainBtn = host.querySelector<HTMLButtonElement>(".hl-card-main");
    const removeBtn = host.querySelector<HTMLButtonElement>('[data-testid="highlight-remove-btn"]');
    await act(async () => {
      mainBtn!.click();
      removeBtn!.click();
    });
    expect(onJump).toHaveBeenCalledWith(hl);
    expect(onRemove).toHaveBeenCalledWith(hl);

    await act(async () => {
      root.unmount();
    });
  });
});
