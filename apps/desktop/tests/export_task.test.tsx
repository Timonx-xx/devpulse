// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import type { TaskDetail, TaskReport } from "../src/api";

const m = vi.hoisted(() => ({ preview: vi.fn(async (t: string) => "[已脱敏]\n" + t), save: vi.fn(async () => "a.md" as string | null), copy: vi.fn(async () => true) }));
vi.mock("../src/diagnostics", async (o) => ({ ...(await o<object>()), copyTextToClipboard: m.copy }));
vi.mock("../src/api", async (orig) => ({ ...(await orig<object>()), api: new Proxy({ exportPreview: m.preview, exportSave: m.save } as any, { get: (t, k) => t[k] ?? (async () => null) }) }));
import { ExportDialog } from "../src/components/ExportDialog";
import { buildMarkdown, EXPORT_DEFAULT } from "../src/exportTask";

vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
const item = (turn_id: string, kind: string, payload: unknown) => ({ turn_id, kind, payload });
const detail = {
  task: { id: "t", title: "补齐幂等键", status: "done", created_at: 0 }, usage: [],
  sessions: [{ branch: "fix/pay", cwd: "/wt/1" }],
  turns: [{ id: "a", prompt: "修一下" }, { id: "b", prompt: "再补测试" }],
  items: [item("a", "agent_message", { text: "中间说明" }), item("a", "agent_message", { text: "根因是缺少去重" }),
    item("b", "command", { command: "cargo test", exitCode: 0, aggregatedOutput: "```\nok" })],
} as unknown as TaskDetail;
const report = { branch: "fix/pay", truncated: false, files: [{ path: "a.rs", additions: 3, deletions: 1, binary: false }], commits: [{ hash: "abc", short: "abc", subject: "fix: 去重" }] } as unknown as TaskReport;

test("默认含结论、改动与测试，不含命令日志；每轮只取最后一段回复", () => {
  const md = buildMarkdown(detail, report, "支付网关", EXPORT_DEFAULT);
  for (const x of ["# 补齐幂等键", "- 项目：支付网关", "> 修一下", "根因是缺少去重", "_本轮没有结论。_", "1 个文件，+3 −1", "- `a.rs` +3 −1", "- `abc` fix: 去重", "通过 1"]) expect(md).toContain(x);
  expect(md).not.toContain("中间说明");
  expect(md).not.toContain("命令日志");
});

test("命令日志的围栏不会被输出里的反引号截断；工作区不可用时写明", () => {
  const md = buildMarkdown(detail, null, "支付网关", { conclusion: false, changes: true, tests: false, commands: true });
  expect(md).toContain("````\n```\nok\n````");
  expect(md).toContain("当前工作区不可用");
  expect(md).not.toContain("需求与结论");
});

let el: HTMLDivElement, root: ReturnType<typeof createRoot>;
beforeEach(() => { vi.clearAllMocks(); el = document.body.appendChild(document.createElement("div")); root = createRoot(el); });
afterEach(async () => { await act(async () => root.unmount()); el.remove(); });

test("预览、复制、保存是同一段已脱敏文本；全不选时不能导出", async () => {
  const onClose = vi.fn();
  await act(async () => root.render(<ExportDialog detail={detail} report={report} projectName="支付网关" projectPath="/dev/pay" onClose={onClose} />));
  expect(m.preview).toHaveBeenCalledWith(expect.any(String), "/wt/1", "/dev/pay");
  const text = document.querySelector(".ex-preview")!.textContent!;
  expect(text.startsWith("[已脱敏]")).toBe(true);
  const btn = (t: string) => [...document.querySelectorAll<HTMLButtonElement>(".dialog-f button")].find((b) => b.textContent === t)!;
  await act(async () => btn("复制").click());
  expect(m.copy).toHaveBeenCalledWith(text);
  m.save.mockResolvedValueOnce(null);
  onClose.mockClear();
  await act(async () => btn("保存…").click());
  expect(m.save).toHaveBeenCalledWith("补齐幂等键", text);
  expect(onClose).not.toHaveBeenCalled();
  for (const c of [...document.querySelectorAll<HTMLInputElement>(".ex-parts input")]) if (c.checked) await act(async () => c.click());
  expect(btn("复制").disabled).toBe(true);
});
