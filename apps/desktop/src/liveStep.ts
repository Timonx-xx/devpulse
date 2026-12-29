import type { Live } from "./store";

/** 当前步骤的一句话描述（来自实时事件，没有则不显示）。 */
export function runningStep(l: Live | undefined): string | null {
  const it: any = l && Object.values(l.running)[0];
  if (!it) return null;
  if (it.type === "commandExecution") return `运行 ${String(it.command ?? "").replace(/^\S*sh\s+-\w*c\s+/, "").slice(0, 48)}`;
  return it.type === "fileChange" ? "修改文件" : it.type === "webSearch" ? "搜索网页" : null;
}
