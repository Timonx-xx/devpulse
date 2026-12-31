import { createInterface } from "node:readline";

export const PLUGIN_API_VERSION = "1.0";

/**
 * 启动基于标准输入输出（stdio JSON-RPC 2.0，按行分隔）的轻量进程外插件运行时。
 *
 * 零外部依赖：仅使用 Node.js 内置 `node:readline` 与 `process.stdin/stdout`。
 * 注意：业务调试日志请一律写往 `console.error`（`stderr` 会由宿主自动脱敏采样），切勿向 `stdout` 打印非协议文本。
 *
 * @param {import('./index.js').PluginHandlers} handlers
 * @returns {import('./index.js').PluginHostContext}
 */
export function runStdioPlugin(handlers = {}) {
  let nextReqId = 1;
  /** @type {Map<string | number, { resolve: (v: any) => void, reject: (e: Error) => void }>} */
  const pending = new Map();
  let initContext = {
    api_version: PLUGIN_API_VERSION,
    plugin_api_version: PLUGIN_API_VERSION,
    slug: handlers.slug ?? "miaomo-plugin",
    data_dir: process.cwd(),
    config: {},
  };

  function writeFrame(frame) {
    process.stdout.write(`${JSON.stringify(frame)}\n`);
  }

  /** @type {import('./index.js').PluginHostContext} */
  const host = {
    get config() {
      return initContext.config ?? {};
    },
    get dataDir() {
      return initContext.plugin_data_dir ?? initContext.data_dir;
    },
    get slug() {
      return initContext.plugin_slug ?? initContext.slug;
    },
    getSecret(key) {
      return process.env[key] || undefined;
    },
    notify(method, params = {}) {
      writeFrame({ jsonrpc: "2.0", method, params });
    },
    request(method, params = {}) {
      const id = `p-${nextReqId++}`;
      return new Promise((resolve, reject) => {
        pending.set(id, { resolve, reject });
        writeFrame({ jsonrpc: "2.0", id, method, params });
      });
    },
    emitChannelIntake(payload) {
      return host.request("channel/intake", payload);
    },
  };

  async function dispatchRequest(method, params) {
    switch (method) {
      case "miaomo/initialize":
      case "devpulse/initialize": {
        initContext = { ...initContext, ...(params ?? {}) };
        if (handlers.onInitialize) {
          await handlers.onInitialize(initContext, host);
        }
        return {
          api_version: PLUGIN_API_VERSION,
          protocol_version: PLUGIN_API_VERSION,
          capabilities: handlers.capabilities ?? inferCapabilities(handlers),
        };
      }
      case "kb/sync": {
        if (!handlers.kb?.sync) {
          throw rpcError(-32601, "插件未实现 kb/sync");
        }
        const docs = await handlers.kb.sync(params ?? {}, host);
        return Array.isArray(docs) ? { docs } : docs;
      }
      case "hook/invoke": {
        if (!handlers.hook?.invoke) {
          throw rpcError(-32601, "插件未实现 hook/invoke");
        }
        return (await handlers.hook.invoke(params ?? {}, host)) ?? { status: "pass", action: "pass" };
      }
      case "channel/intake": {
        if (!handlers.channel?.normalizeIntake) {
          return params;
        }
        return await handlers.channel.normalizeIntake(params ?? {}, host);
      }
      case "channel/card_action": {
        if (!handlers.channel?.onCardAction) {
          return params;
        }
        return await handlers.channel.onCardAction(params ?? {}, host);
      }
      case "channel/render_card": {
        if (!handlers.channel?.renderCard) {
          throw rpcError(-32601, "插件未实现 channel/render_card");
        }
        return await handlers.channel.renderCard(params ?? {}, host);
      }
      case "channel/update_card": {
        if (handlers.channel?.updateCard) {
          return await handlers.channel.updateCard(params ?? {}, host);
        }
        if (handlers.channel?.renderCard) {
          return await handlers.channel.renderCard(params ?? {}, host);
        }
        throw rpcError(-32601, "插件未实现 channel/update_card");
      }
      case "command/execute": {
        if (!handlers.commands) {
          throw rpcError(-32601, "插件未注册任何命令处理器");
        }
        const cmdId = params?.command_id;
        const fn = typeof handlers.commands === "function"
          ? handlers.commands
          : handlers.commands[cmdId];
        if (typeof fn !== "function") {
          throw rpcError(-32601, `未知命令: ${cmdId}`);
        }
        return (await fn(params ?? {}, host)) ?? { ok: true };
      }
      default: {
        if (handlers.customMethods && typeof handlers.customMethods[method] === "function") {
          return await handlers.customMethods[method](params ?? {}, host);
        }
        throw rpcError(-32601, `不支持的协议方法: ${method}`);
      }
    }
  }

  const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
  rl.on("line", async (rawLine) => {
    const line = rawLine.trim();
    if (!line) return;
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      writeFrame({
        jsonrpc: "2.0",
        id: null,
        error: { code: -32700, message: "无效的 JSON 帧" },
      });
      return;
    }

    // 处理宿主对插件反向请求的响应帧
    if (msg.id !== undefined && msg.method === undefined) {
      const waiter = pending.get(msg.id);
      if (waiter) {
        pending.delete(msg.id);
        if (msg.error) {
          waiter.reject(new Error(msg.error.message || "宿主返回错误"));
        } else {
          waiter.resolve(msg.result);
        }
      }
      return;
    }

    if (typeof msg.method !== "string") return;

    try {
      const result = await dispatchRequest(msg.method, msg.params);
      if (msg.id !== undefined && msg.id !== null) {
        writeFrame({ jsonrpc: "2.0", id: msg.id, result: result ?? null });
      }
    } catch (err) {
      if (msg.id !== undefined && msg.id !== null) {
        const code = typeof err?.code === "number" ? err.code : -32000;
        const message = err instanceof Error ? err.message : String(err);
        writeFrame({ jsonrpc: "2.0", id: msg.id, error: { code, message } });
      }
    }
  });

  rl.on("close", () => {
    for (const [, waiter] of pending) {
      waiter.reject(new Error("stdio 通道已关闭"));
    }
    pending.clear();
  });

  return host;
}

/**
 * 极简单次任务钩子辅助器（对应 `protocol = "oneshot"`）：
 * 从 `stdin` 读取单行事件 JSON，输出决策 JSON；若返回 `{ block: true }` 或 `status === "block"` 则以退出码 `2` 确定性拦截。
 *
 * @param {(payload: any) => Promise<any> | any} fn
 */
export async function runOneshotHook(fn) {
  const chunks = [];
  for await (const chunk of process.stdin) {
    chunks.push(Buffer.from(chunk));
  }
  const raw = Buffer.concat(chunks).toString("utf8").trim();
  const payload = raw ? JSON.parse(raw) : {};
  const out = (await fn(payload)) ?? { status: "pass", action: "pass" };
  process.stdout.write(`${JSON.stringify(out)}\n`);
  const blocked = out.block === true || out.status === "block" || out.action === "deny";
  process.exit(blocked ? 2 : 0);
}

function inferCapabilities(handlers) {
  const caps = [];
  if (handlers.channel) caps.push("channel-provider");
  if (handlers.kb) caps.push("kb-source");
  if (handlers.hook) caps.push("task-hook");
  if (handlers.commands) caps.push("command");
  return caps;
}

function rpcError(code, message) {
  const err = new Error(message);
  // @ts-ignore
  err.code = code;
  return err;
}
