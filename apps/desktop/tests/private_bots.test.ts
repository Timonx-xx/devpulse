import { expect, it } from "vitest";
import { resolveTaskExecutionView } from "../src/taskState";

it("私人 Bot 等待认领不读秒，认领后开始计时", () => {
  const session = { status: "running", engine: "bot:test" } as const;
  const task = { status: "active", archived_at: null } as const;
  expect(resolveTaskExecutionView(task, session, { status: "queued" }))
    .toMatchObject({ shouldTick: false, statusLabel: "待唤醒" });
  expect(resolveTaskExecutionView(task, session, { status: "running" }).shouldTick).toBe(true);
});

it("Bot 提问和本机审批使用不同提示", () => {
  const view = (engine: string) => resolveTaskExecutionView(
    { status: "attention", archived_at: null },
    { status: "waiting_input", engine }, { status: "waiting_input" },
  );
  expect(view("bot:test").statusLabel).toBe("等待回答");
  expect(view("codex").statusLabel).toBe("等待审批");
});
