import { createHmac } from "node:crypto";
import { runStdioPlugin } from "../../index.mjs";

function signDingTalkUrl(webhookToken, signSecret) {
  const endpoint = new URL("https://oapi.dingtalk.com/robot/send");
  endpoint.searchParams.set("access_token", webhookToken);
  if (signSecret) {
    const timestamp = String(Date.now());
    const stringToSign = `${timestamp}\n${signSecret}`;
    const sign = createHmac("sha256", signSecret).update(stringToSign).digest("base64");
    endpoint.searchParams.set("timestamp", timestamp);
    endpoint.searchParams.set("sign", sign);
  }
  return endpoint.toString();
}

runStdioPlugin({
  slug: "dingtalk-webhook-channel",
  channel: {
    // 1. 将钉钉群 @机器人 回调归一化为标准 channel/intake（团队模式未指定负责人时宿主自动进 pool 待认领）
    normalizeIntake(raw, host) {
      const content = String(raw?.text?.content ?? raw?.title ?? "").trim();
      const firstLine = content.split(/\r?\n/)[0] || "钉钉群提单";
      const projMatch = content.match(/#([a-z0-9][a-z0-9-_]{1,32})/i);
      const defaultProj = String(host.config.default_project_slug ?? "").trim();
      return {
        channel_id: "dingtalk",
        external_ref: String(raw?.msgId ?? raw?.external_ref ?? `dt-${Date.now()}`),
        title: firstLine.slice(0, 120),
        body: content,
        sender_external_id: raw?.senderStaffId ?? raw?.senderId ?? null,
        sender_name: raw?.senderNick ?? "钉钉同事",
        project_hint: projMatch?.[1] ?? (defaultProj || null),
        assignee_hint: null,
        // 第三方渠道默认只创建胶囊，不直接远程唤醒执行人本机 Agent
        auto_dispatch_agent: null,
      };
    },

    // 2. 处理卡片按钮回调（支持未绑定 Hub 账号的钉钉发起人凭同一 senderStaffId 取消/停止自己的单）
    onCardAction(raw) {
      return {
        channel_id: "dingtalk",
        capsule_id: raw?.capsule_id ?? null,
        external_ref: raw?.external_ref ?? raw?.msgId ?? null,
        action: raw?.action === "stop" ? "stop" : "cancel",
        actor_external_id: raw?.actor_external_id ?? raw?.senderStaffId ?? null,
      };
    },

    // 3. 接收宿主已双重脱敏的卡片状态并回推钉钉群（未配真实 token 时返回 dry_run 报文供本地联调）
    async renderCard(card, host) {
      const prefix = String(host.config.card_prefix ?? "[研发工作台]").trim();
      const markdown = `### ${prefix} ${card.title}\n\n- 状态：**${card.status}**\n- 摘要：${card.summary}`;
      const cred = host.getSecret("DINGTALK_WEBHOOK_TOKEN");
      if (!cred || cred === "dry-run") {
        return {
          card_id: card.card_id ?? `dt-card-${Date.now()}`,
          dry_run: true,
          markdown,
        };
      }
      const url = signDingTalkUrl(cred, host.getSecret("DINGTALK_SIGN_SECRET"));
      const resp = await fetch(url, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({
          msgtype: "markdown",
          markdown: { title: `${prefix} ${card.title}`, text: markdown },
        }),
      });
      const data = await resp.json().catch(() => ({}));
      return {
        card_id: card.card_id ?? `dt-card-${Date.now()}`,
        ok: resp.ok && data.errcode === 0,
      };
    },
  },
});
