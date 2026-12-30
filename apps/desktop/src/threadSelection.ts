import type { TaskHighlight } from "./api";

export interface MessageAnchor {
  turnId: string;
  itemId: string;
  turnOrdinal: number;
  sourceRole: "user" | "agent";
  agentId: string;
  agentName: string;
}

export interface SelectionRect {
  left: number;
  top: number;
  right: number;
  bottom: number;
  width: number;
  height: number;
}

export interface SelectionCapture {
  anchor: MessageAnchor;
  quote: string;
  prefix: string;
  suffix: string;
  startOffset: number;
  endOffset: number;
  rect: SelectionRect;
}

export interface QuoteReply {
  id: string;
  quote: string;
  turnId: string;
  itemId: string;
  turnOrdinal: number;
  sourceRole: "user" | "agent" | "sidechat";
  agentId: string;
  agentName: string;
}

export function formatQuoteSource(sourceRole: "user" | "agent" | "sidechat", agentName: string, turnOrdinal: number): string {
  if (sourceRole === "sidechat") return `边聊 · ${agentName || "Agent"}`;
  const who = sourceRole === "user" ? "我" : agentName || "Agent";
  return `${who} · 第 ${Math.max(1, turnOrdinal)} 轮`;
}

/** 将用户引用的多段选字拼装为结构化引用上下文，附在消息正文前并标注来源 Agent 与轮次。 */
export function formatQuotedDispatch(quotes: QuoteReply[], body: string): string {
  const cleanBody = body.trim();
  if (quotes.length === 0) return cleanBody;
  const blocks = quotes.map((q) => {
    const header = `> [引用 · ${formatQuoteSource(q.sourceRole, q.agentName, q.turnOrdinal)}]`;
    const lines = q.quote
      .trim()
      .split(/\r?\n/)
      .map((line) => (line.length > 0 ? `> ${line}` : ">"));
    return [header, ...lines].join("\n");
  });
  return cleanBody ? `${blocks.join("\n\n")}\n\n${cleanBody}` : blocks.join("\n\n");
}

/** 主输入框的 `/btw 问题`、`/side 问题`：转去边聊提问，不发给正在运行的主任务。不是这类输入时返回 null。 */
export function parseSideCommand(text: string): string | null {
  const m = /^\/(?:btw|side)(?=\s|$)([\s\S]*)$/i.exec(text.trim());
  return m ? m[1].trim() : null;
}

function collectTextNodes(root: HTMLElement): { nodes: Text[]; totalText: string; starts: number[] } {
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  const nodes: Text[] = [];
  const starts: number[] = [];
  let offset = 0;
  let cur: Node | null;
  while ((cur = walker.nextNode())) {
    const t = cur as Text;
    if (!t.nodeValue) continue;
    // 跳过代码块复制按钮等交互控件里的文字
    const parentEl = t.parentElement;
    if (parentEl?.closest("button, .copy-code, .bubble-x")) continue;
    nodes.push(t);
    starts.push(offset);
    offset += t.nodeValue.length;
  }
  const totalText = nodes.map((n) => n.nodeValue ?? "").join("");
  return { nodes, totalText, starts };
}

function computeOffsetInMessage(msgEl: HTMLElement, container: Node, offset: number): number | null {
  try {
    const pre = document.createRange();
    pre.selectNodeContents(msgEl);
    pre.setEnd(container, offset);
    // 计算与 collectTextNodes 一致的可见文本偏移（排除按钮文本）
    const frag = pre.cloneContents();
    frag.querySelectorAll?.("button, .copy-code, .bubble-x").forEach((b) => b.remove());
    return (frag.textContent ?? "").length;
  } catch {
    return null;
  }
}

function findEnclosingMsg(node: Node | null, threadRoot: HTMLElement): HTMLElement | null {
  let el: HTMLElement | null = node instanceof HTMLElement ? node : node?.parentElement ?? null;
  while (el && el !== threadRoot) {
    if (el.hasAttribute("data-hl-msg")) return el;
    el = el.parentElement;
  }
  return null;
}

/** 从浏览器当前 Selection 提取位于会话消息内的选字片段、偏移与定位矩形。 */
export function extractSelectionInThread(sel: Selection | null, threadRoot: HTMLElement | null): SelectionCapture | null {
  if (!sel || !threadRoot || sel.rangeCount === 0 || sel.isCollapsed) return null;
  const range = sel.getRangeAt(0);
  if (!threadRoot.contains(range.commonAncestorContainer)) return null;

  const startMsg = findEnclosingMsg(range.startContainer, threadRoot);
  const endMsg = findEnclosingMsg(range.endContainer, threadRoot);
  if (!startMsg || startMsg !== endMsg) return null;

  const rawText = sel.toString();
  const quote = rawText.trim();
  if (!quote) return null;

  const leadTrim = rawText.length - rawText.trimStart().length;
  const trailTrim = rawText.length - rawText.trimEnd().length;

  const { totalText } = collectTextNodes(startMsg);
  const rawStart = computeOffsetInMessage(startMsg, range.startContainer, range.startOffset);
  const rawEnd = computeOffsetInMessage(startMsg, range.endContainer, range.endOffset);

  let startOffset = rawStart !== null ? Math.max(0, rawStart + leadTrim) : totalText.indexOf(quote);
  let endOffset = rawEnd !== null ? Math.max(startOffset, rawEnd - trailTrim) : startOffset + quote.length;

  if (startOffset < 0 || endOffset <= startOffset || totalText.slice(startOffset, endOffset) !== quote) {
    const idx = totalText.indexOf(quote);
    if (idx >= 0) {
      startOffset = idx;
      endOffset = idx + quote.length;
    } else {
      startOffset = Math.max(0, startOffset);
      endOffset = startOffset + quote.length;
    }
  }

  const prefix = totalText.slice(Math.max(0, startOffset - 40), startOffset);
  const suffix = totalText.slice(endOffset, Math.min(totalText.length, endOffset + 40));

  const domRect = range.getBoundingClientRect();
  const fallbackRect = domRect.width === 0 && domRect.height === 0 ? range.getClientRects()[0] : domRect;
  if (!fallbackRect) return null;

  const role = startMsg.getAttribute("data-source-role") === "user" ? "user" : "agent";
  const anchor: MessageAnchor = {
    turnId: startMsg.getAttribute("data-turn-id") ?? "",
    itemId: startMsg.getAttribute("data-item-id") ?? "",
    turnOrdinal: Number(startMsg.getAttribute("data-turn-ordinal") ?? "1") || 1,
    sourceRole: role,
    agentId: startMsg.getAttribute("data-agent-id") ?? "",
    agentName: startMsg.getAttribute("data-agent-name") ?? "",
  };
  if (!anchor.turnId || !anchor.itemId) return null;

  return {
    anchor,
    quote,
    prefix,
    suffix,
    startOffset,
    endOffset,
    rect: {
      left: fallbackRect.left,
      top: fallbackRect.top,
      right: fallbackRect.right,
      bottom: fallbackRect.bottom,
      width: fallbackRect.width,
      height: fallbackRect.height,
    },
  };
}

/** 卸载容器内由高亮渲染器生成的 `<mark class="dp-hl">` 并合并相邻文本节点。 */
export function clearHighlightsFromElement(container: HTMLElement): void {
  const marks = container.querySelectorAll("mark.dp-hl");
  if (marks.length === 0) return;
  marks.forEach((mark) => {
    const parent = mark.parentNode;
    if (!parent) return;
    while (mark.firstChild) {
      parent.insertBefore(mark.firstChild, mark);
    }
    parent.removeChild(mark);
  });
  container.normalize();
}

function resolveHighlightRange(totalText: string, hl: TaskHighlight): [number, number] | null {
  const start = Math.max(0, hl.start_offset);
  const end = Math.min(totalText.length, hl.end_offset);
  if (end > start && totalText.slice(start, end) === hl.quote) {
    return [start, end];
  }
  // 回退：在文本中查找所有匹配，用前后上下文与偏移距离打分选最准确的一处
  const candidates: number[] = [];
  let pos = 0;
  while (pos <= totalText.length - hl.quote.length) {
    const idx = totalText.indexOf(hl.quote, pos);
    if (idx < 0) break;
    candidates.push(idx);
    pos = idx + 1;
  }
  if (candidates.length === 0) return null;
  if (candidates.length === 1) return [candidates[0], candidates[0] + hl.quote.length];

  let bestIdx = candidates[0];
  let bestScore = -1;
  for (const idx of candidates) {
    let score = 0;
    if (hl.prefix) {
      const actualPre = totalText.slice(Math.max(0, idx - hl.prefix.length), idx);
      if (actualPre === hl.prefix) score += 100;
      else if (actualPre.endsWith(hl.prefix.slice(-12))) score += 40;
    }
    if (hl.suffix) {
      const actualSuf = totalText.slice(idx + hl.quote.length, idx + hl.quote.length + hl.suffix.length);
      if (actualSuf === hl.suffix) score += 100;
      else if (actualSuf.startsWith(hl.suffix.slice(0, 12))) score += 40;
    }
    const dist = Math.abs(idx - hl.start_offset);
    score += Math.max(0, 20 - Math.min(20, Math.floor(dist / 20)));
    if (score > bestScore) {
      bestScore = score;
      bestIdx = idx;
    }
  }
  return [bestIdx, bestIdx + hl.quote.length];
}

/** 幂等将任务某条消息上的全部持久化高亮渲染为 `<mark class="dp-hl">`（支持跨行内标签）。 */
export function applyHighlightsToElement(container: HTMLElement, highlights: TaskHighlight[]): void {
  clearHighlightsFromElement(container);
  if (highlights.length === 0) return;

  const { nodes, totalText, starts } = collectTextNodes(container);
  if (!totalText) return;

  // 先解析全部范围并去重叠（按起始偏移升序）
  const resolved: { hl: TaskHighlight; start: number; end: number }[] = [];
  for (const hl of highlights) {
    const range = resolveHighlightRange(totalText, hl);
    if (range) resolved.push({ hl, start: range[0], end: range[1] });
  }
  if (resolved.length === 0) return;
  resolved.sort((a, b) => a.start - b.start || b.end - a.end);

  // 为每个文本节点收集需要切分包裹的区间（避免多条重叠破坏 DOM）
  const perNode = new Map<Text, { localStart: number; localEnd: number; hl: TaskHighlight }[]>();
  let cursor = 0;
  for (const item of resolved) {
    const effStart = Math.max(item.start, cursor);
    if (effStart >= item.end) continue;
    cursor = item.end;

    for (let i = 0; i < nodes.length; i++) {
      const node = nodes[i];
      const nStart = starts[i];
      const nLen = node.nodeValue?.length ?? 0;
      const nEnd = nStart + nLen;
      if (nEnd <= effStart) continue;
      if (nStart >= item.end) break;
      const localStart = Math.max(0, effStart - nStart);
      const localEnd = Math.min(nLen, item.end - nStart);
      if (localEnd <= localStart) continue;
      const list = perNode.get(node) ?? [];
      list.push({ localStart, localEnd, hl: item.hl });
      perNode.set(node, list);
    }
  }

  for (const [node, slices] of perNode.entries()) {
    const parent = node.parentNode;
    if (!parent) continue;
    const text = node.nodeValue ?? "";
    const frag = document.createDocumentFragment();
    let pos = 0;
    for (const sl of slices) {
      if (sl.localStart > pos) {
        frag.appendChild(document.createTextNode(text.slice(pos, sl.localStart)));
      }
      const mark = document.createElement("mark");
      mark.className = "dp-hl";
      mark.setAttribute("data-hl-id", sl.hl.id);
      mark.setAttribute("data-hl-color", sl.hl.color || "amber");
      mark.title = "点击查看或管理标记";
      mark.textContent = text.slice(sl.localStart, sl.localEnd);
      frag.appendChild(mark);
      pos = sl.localEnd;
    }
    if (pos < text.length) {
      frag.appendChild(document.createTextNode(text.slice(pos)));
    }
    parent.replaceChild(frag, node);
  }
}
