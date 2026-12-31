import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import test from "node:test";
import { fileURLToPath } from "node:url";

const dingtalkEntry = fileURLToPath(
  new URL("./examples/dingtalk-webhook-channel/index.mjs", import.meta.url),
);

test("@miaomo/plugin-sdk 钉钉 Webhook 渠道示例完整 JSON-RPC 2.0 往返测试", async () => {
  const child = spawn(process.execPath, [dingtalkEntry], {
    stdio: ["pipe", "pipe", "pipe"],
    env: {
      PATH: process.env.PATH ?? "",
      DINGTALK_WEBHOOK_TOKEN: "dry-run",
    },
  });

  const rl = createInterface({ input: child.stdout, crlfDelay: Infinity });
  const responses = new Map();
  const waiters = new Map();

  rl.on("line", (line) => {
    if (!line.trim()) return;
    const msg = JSON.parse(line);
    if (msg.id !== undefined) {
      if (waiters.has(msg.id)) {
        const resolve = waiters.get(msg.id);
        waiters.delete(msg.id);
        resolve(msg);
      } else {
        responses.set(msg.id, msg);
      }
    }
  });

  const call = (id, method, params) =>
    new Promise((resolve) => {
      if (responses.has(id)) {
        const m = responses.get(id);
        responses.delete(id);
        resolve(m);
        return;
      }
      waiters.set(id, resolve);
      child.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
    });

  try {
    // 1. miaomo/initialize 握手
    const init = await call(1, "miaomo/initialize", {
      plugin_api_version: "1.0",
      slug: "dingtalk-webhook-channel",
      data_dir: "/tmp/plugin-data",
      config: { default_project_slug: "pay-core", card_prefix: "[Miaomo]" },
    });
    assert.equal(init.result.protocol_version, "1.0");
    assert.deepEqual(init.result.capabilities, ["channel-provider"]);

    // 2. channel/intake 入站归一化（自动解析项目与未绑定外部发送者）
    const intake = await call(2, "channel/intake", {
      msgId: "dt-msg-99",
      senderStaffId: "staff-007",
      senderNick: "张工",
      text: { content: "线上回调超时请排查 #order-api" },
    });
    assert.equal(intake.result.channel_id, "dingtalk");
    assert.equal(intake.result.external_ref, "dt-msg-99");
    assert.equal(intake.result.sender_external_id, "staff-007");
    assert.equal(intake.result.project_hint, "order-api");
    assert.equal(intake.result.auto_dispatch_agent, null);

    // 3. channel/card_action 未绑定发起人取消卡片
    const action = await call(3, "channel/card_action", {
      msgId: "dt-msg-99",
      action: "cancel",
      senderStaffId: "staff-007",
    });
    assert.equal(action.result.action, "cancel");
    assert.equal(action.result.actor_external_id, "staff-007");

    // 4. channel/render_card 出站脱敏卡片渲染
    const card = await call(4, "channel/render_card", {
      channel_id: "dingtalk",
      status: "pool",
      title: "线上回调超时请排查",
      summary: "已进入项目待认领池",
    });
    assert.equal(card.result.dry_run, true);
    assert.match(card.result.markdown, /\[Miaomo\] 线上回调超时请排查/);
  } finally {
    child.stdin.end();
    child.kill();
  }
});
