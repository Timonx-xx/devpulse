import { acceptanceStatus } from "./acceptance";
import { getState } from "./store";
import { stripHandoff } from "./relay";
import type { TaskDetail, TaskReport, TurnItem } from "./api";
import { testRuns } from "./components/SessionSummary";
import { STATUS_TEXT } from "./components/Status";

export interface ExportParts { conclusion: boolean; changes: boolean; tests: boolean; commands: boolean }
export const EXPORT_DEFAULT: ExportParts = { conclusion: true, changes: true, tests: true, commands: false };

/** 单条命令输出最多保留的字符数，超出部分只留末尾。 */
const OUTPUT_MAX = 4000;

/** 围栏比正文里最长的反引号更长，日志不会提前结束代码块。 */
function fence(text: string, lang = "") {
  const longest = Math.max(0, ...[...text.matchAll(/`+/g)].map((m) => m[0].length));
  const bar = "`".repeat(Math.max(3, longest + 1));
  return `${bar}${lang}\n${text.replace(/\s+$/, "")}\n${bar}`;
}
const quote = (text: string) => text.trim().split("\n").map((l) => (l ? "> " + l : ">")).join("\n");
const textOf = (i: TurnItem): string => {
  const p = i.payload;
  if (typeof p?.text === "string") return p.text;
  return Array.isArray(p?.content) ? p.content.map((c: any) => c?.text).filter((t: unknown) => typeof t === "string").join("\n") : "";
};
const day = (ms: number) => new Date(ms).toLocaleString("zh-CN", { hour12: false });
const MISSING = "_当前工作区不可用，没有改动明细。_";

/** 拼出未脱敏的 Markdown；必须经 `export_preview` 处理后才能展示、复制或保存。 */
export function buildMarkdown(d: TaskDetail, report: TaskReport | null, project: string, parts: ExportParts): string {
  const s = d.sessions.at(-1);
  const out: string[] = [`# ${d.task.title}`,
    [`项目：${project}`, s?.branch && `分支：${s.branch}`, `状态：${acceptanceStatus(getState().briefs?.[d.task.id]?.acceptance, d.task.status)?.label ?? STATUS_TEXT[d.task.status]}`, `创建：${day(d.task.created_at)}`, `回合：${d.turns.length}`].filter(Boolean).map((x) => "- " + x).join("\n")];

  if (parts.conclusion) {
    out.push("## 需求与结论");
    let n = 0;
    for (const t of d.turns) {
      const items = d.items.filter((i) => i.turn_id === t.id);
      const ask = items.filter((i) => i.kind === "user_message").map(textOf).filter(Boolean).join("\n\n") || t.prompt || "";
      const reply = items.findLast((i) => i.kind === "agent_message" && textOf(i));
      if (!ask && !reply) continue;
      out.push(`### 第 ${++n} 轮`);
      if (ask) out.push(quote(ask));
      out.push(reply ? stripHandoff(textOf(reply)).trim() : "_本轮没有结论。_");
    }
    if (!n) out.push("_还没有对话内容。_");
  }
  if (parts.changes) {
    out.push("## 改动");
    if (!report) out.push(MISSING);
    else if (!report.files.length && !report.commits.length) out.push("没有代码改动。");
    else {
      const sum = (k: "additions" | "deletions") => report.files.reduce((n, f) => n + f[k], 0);
      out.push(`${report.files.length} 个文件，+${sum("additions")} −${sum("deletions")}`);
      if (report.files.length) out.push(report.files.map((f) => `- \`${f.path}\` ${f.binary ? "二进制" : `+${f.additions} −${f.deletions}`}`).join("\n"));
      if (report.commits.length) out.push("提交：\n\n" + report.commits.map((c) => `- \`${c.short}\` ${c.subject}`).join("\n") + (report.truncated ? "\n- 仅列出最近的提交" : ""));
    }
  }
  if (parts.tests) out.push("## 测试", testRuns(d.items));
  if (parts.commands) {
    out.push("## 命令日志");
    const cmds = d.items.filter((i) => i.kind === "command" && typeof i.payload?.command === "string");
    if (!cmds.length) out.push("没有运行命令。");
    for (const { payload: p } of cmds) {
      out.push(fence(p.command, "sh"), Number.isInteger(p.exitCode) ? `退出码 ${p.exitCode}` : "退出码未知");
      const log = typeof p.aggregatedOutput === "string" ? p.aggregatedOutput : "";
      if (log.trim()) out.push(fence(log.length > OUTPUT_MAX ? `…已省略前 ${log.length - OUTPUT_MAX} 个字符\n${log.slice(-OUTPUT_MAX)}` : log));
    }
  }
  return out.join("\n\n") + "\n";
}
