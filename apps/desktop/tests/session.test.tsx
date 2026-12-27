// @vitest-environment happy-dom
import { expect, test, vi } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import type { CapsuleItem, TaskDetail } from "../src/api";
import { capsuleSource, taskSource } from "../src/taskSource";
import { SessionInfo } from "../src/components/SessionInfo";

vi.mock("../src/store", () => ({ useStore: (select: Function) => select({ agents: [], devices: { d: "Mini" }, deviceId: "d" }) }));
const detail = {
  task: { status: "done", title: "修复" }, sessions: [{ id: "s", exec_device: "d", engine: "codex", branch: "fix" }],
  turns: [{ session_id: "s", id: "t", prompt: "[团队飞书群「X」· 来自 未验证]", started_at: 1000, ended_at: 62000 }],
  usage: [{ turn_id: "t", model: "m1", effort: "high" }],
} as TaskDetail;

test("飞书来源只展示结构化姓名，缺失时不从正文补人名", () => {
  const render = (d: TaskDetail) => renderToStaticMarkup(<SessionInfo detail={d} project="项目" close={() => {}} />);
  expect(taskSource(detail)).toEqual({ kind: "feishu" });
  expect(render(detail)).toContain("飞书提单");
  expect(render(detail)).not.toContain("未验证");
  const source = capsuleSource({ source_kind: "feishu_record", source_meta: { reporter_name: "林工", chat_name: "研发组" } } as CapsuleItem);
  const html = render({ ...detail, source });
  for (const label of ["研发组","林工","1:01","Mini","high","m1","fix","Codex"]) expect(html).toContain(label);
  expect(capsuleSource({source_meta:{req_batch_id:"r"},source_kind:"feishu_record"} as CapsuleItem).kind).toBe("requirement");
  expect(capsuleSource({from_name:"小陈"} as CapsuleItem).kind).toBe("capsule");
});

import { ReportFiles, testRuns } from "../src/components/SessionSummary";
import type { TurnItem } from "../src/api";
test("文件统计含二进制，测试命令区分失败与不明结果", () => {
  const html = renderToStaticMarkup(<ReportFiles report={{ branch:"main", commits:[], truncated:false,
    files:[{path:"a.rs", status:"M", additions:12,deletions:2,binary:false},{path:"b.png", status:"A", additions:0,deletions:0,binary:true}] }} />);
  for (const text of ["2 个文件", "+12", "−2", "a.rs", "b.png", "二进制"]) expect(html).toContain(text);
  expect(testRuns(["/bin/zsh -lc 'cargo test'", "cd ui && pnpm test", "echo pytest", "go test ./... | tail"].map((command,i) =>
    ({ kind:"command", payload:{command, exitCode:i} } as TurnItem)))).toBe("通过 1 · 失败 1 · 未知 1");
});

import { linkCounts } from "../src/overview/LinkMap";
test("链路汇总与概览使用同样的终态过滤", () => {
  const tasks = ["done","stopped","active","attention","attention"].map((status,i) => ({id:String(i),status})) as import("../src/api").Task[];
  const briefs = Object.fromEntries(tasks.map(t => [t.id,{turn_status:t.id==="4"?"failed":"waiting_input"}])) as Record<string,import("../src/api").TaskBrief>;
  expect(linkCounts(tasks,briefs)).toMatchObject({running:1, waiting:1});
  expect(linkCounts(tasks.slice(0,2),briefs).label).toBe("空闲");
});

test("历史飞书标题可以识别入口但不推测群成员", () => {
  expect(taskSource({ ...detail, turns: [], task:{...detail.task, title:"[团队飞书] 修复"} })).toEqual({kind:"feishu"});
  const old = taskSource({...detail,source:{kind:"feishu",group:"飞书群",name:"飞书成员"}});
  expect(old?.name).toBeUndefined();
  expect(old?.group).toBeUndefined();
});
