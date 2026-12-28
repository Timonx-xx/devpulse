import { useEffect, useState } from "react";
import type { BotConnectionState, BotStatusSnapshot, FeishuBrand, FeishuDiagCheck, FeishuDocDiagItem } from "./api";

/**
 * 飞书界面的人话文案层：后端返回的原因、体检结果与错误文本统一在这里翻译。
 * 默认界面只显示翻译后的文案；原始报错仅供管理员 / 本机用户点「查看原因」时排查。
 */

export const FEISHU_CONNECTING_TEXT = "正在接通飞书…";
export const FEISHU_SLOW_TEXT = "网络较慢，正在重试接通…";
export const FEISHU_NOT_READY_TEXT = "还差一步：去飞书后台点一下「发布」即可接通";
export const FEISHU_BAD_SECRET_TEXT = "机器人密钥已失效，请重新扫码或核对密钥";
export const FEISHU_NOT_VISIBLE_TEXT = "飞书群或同事还看不到这个机器人";
export const FEISHU_NOT_VISIBLE_FIX = "去飞书后台把「可用范围」改成全部成员或所在部门，并点「发布」即可。";
export const FEISHU_REMIND_ADMIN_TEXT =
  "你好，我想在 DevPulse 绑定团队飞书，麻烦在「设置 → 飞书」里扫码启用并发布一下团队机器人～";

export const BOT_STATE_META: Record<BotConnectionState, { text: string; dot: string }> = {
  connected: { text: "已连接", dot: "dot-ok" },
  connecting: { text: FEISHU_CONNECTING_TEXT, dot: "dot-warn" },
  reconnecting: { text: FEISHU_CONNECTING_TEXT, dot: "dot-warn" },
  not_ready: { text: "等待发布", dot: "dot-warn" },
  unauthorized: { text: "密钥已失效", dot: "dot-bad" },
  failed: { text: "连接失败", dot: "dot-bad" },
  disconnected: { text: "未启动", dot: "dot-n" },
};

const REPLACEMENTS: [RegExp, string][] = [
  [/[（(]?https?:\/\/[^\s）)，。；、]+[）)]?/g, ""],
  [/长连接已握手但等待飞书首帧确认超时/g, "已连上飞书但迟迟没有收到回应"],
  [/等待飞书首帧确认超时(（[^）]*）)?/g, "飞书迟迟没有回应"],
  [/等待首帧|首帧确认|首帧/g, "飞书回应"],
  [/WebSocket\s*长连接|本地长连接|中心长连接|长连接|WebSocket/gi, "实时连接"],
  [/飞书\s*tenant_access_token|(tenant|user)_access_token/gi, "访问凭证"],
  [/OAuth\s*重定向\s*URL|重定向\s*URL|redirect_uri/gi, "浏览器授权地址"],
  [/OAuth\s*/gi, "浏览器"],
  [/open_id/gi, "飞书账号"],
  [/(6\s*位)?(团队)?(绑定码|认领码)/g, "绑定口令"],
  [/实时通道/g, "实时连接"],
  [/Outbox/gi, "待发送队列"],
  [/错误\s*20029|20029/g, "浏览器授权未开启"],
  [/飞书开放平台|开放平台/g, "飞书后台"],
  [/文档协作者|协作者/g, "文档成员"],
];

/** 把后端文本里的内部机制词替换成用户能懂的说法，并去掉内嵌网址（界面另有直达按钮）。 */
export function humanizeFeishuText(raw?: string | null): string {
  let out = (raw ?? "").trim();
  for (const [re, to] of REPLACEMENTS) out = out.replace(re, to);
  return out.trim();
}

/** 飞书暂未返回真实昵称（空串、占位名、原始账号 ID）时返回空串，由调用方回退到已有名字。 */
export function realFeishuName(raw?: string | null): string {
  const s = (raw ?? "").trim();
  return s === "飞书个人用户" || s.startsWith("ou_") || s.startsWith("飞书用户(ou_") ? "" : s;
}

/** 未接通时的一句话说明；已接通、接通中与未启动返回 null。 */
export function botProblemText(status?: BotStatusSnapshot | null): string | null {
  switch (status?.state) {
    case "not_ready":
      return FEISHU_NOT_READY_TEXT;
    case "unauthorized":
      return FEISHU_BAD_SECRET_TEXT;
    case "failed":
      return humanizeFeishuText(status.last_error || status.reason) || "暂时连不上飞书，请检查网络后重试";
    default:
      return null;
  }
}

/** 供「查看原因」展开的原始报错（含错误码），去重后逐行返回。 */
export function botRawReasons(status?: BotStatusSnapshot | null): string[] {
  if (!status) return [];
  const lines = [status.last_error, status.reason, status.last_error_code && `错误码：${status.last_error_code}`];
  return [...new Set(lines.filter((s): s is string => Boolean(s && s.trim())))];
}

export const isBotConnecting = (state?: BotConnectionState | null) => state === "connecting" || state === "reconnecting";

/** 接通超过 8 秒仍未完成时返回 true，用于切换「网络较慢」提示。 */
export function useSlowConnect(state?: BotConnectionState | null): boolean {
  const inFlight = isBotConnecting(state);
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    setSlow(false);
    if (!inFlight) return;
    const t = window.setTimeout(() => setSlow(true), 8000);
    return () => window.clearTimeout(t);
  }, [inFlight]);
  return slow;
}

export interface FriendlyCheck {
  id: string;
  status: FeishuDiagCheck["status"];
  title: string;
  summary: string;
  steps: string[];
  fixLabel: string | null;
  fixUrl: string | null;
  /** 需要去权限页批量导入权限清单。 */
  needsPermission: boolean;
  /** 原始体检文本，仅在「查看原因」中展示。 */
  raw: string[];
}

const CHECK_TITLE: Record<string, string> = {
  credentials: "机器人密钥",
  bot_release: "机器人发布与接通",
  scope_chats: "群聊与同事可见",
  doc_permissions: "表格 / 文档授权",
  verify_roundtrip: "飞书收发测试",
};

const SCOPE_STEPS = [
  "打开飞书后台，点「创建版本」",
  "把「可用范围」改成全部成员或所在部门，点「发布」",
  "发布生效后回到这里点「重新检查」",
];

const PERMISSION_STEPS = [
  "点「复制权限清单」",
  "打开飞书后台的「权限管理」，批量导入刚复制的内容",
  "到「版本管理与发布」创建版本并点「发布」",
];

/** 把单条体检结果翻译成人话；个人版只单聊时，「没进群」不算问题。 */
export function friendlyCheck(c: FeishuDiagCheck, scope: "personal" | "team"): FriendlyCheck {
  const out: FriendlyCheck = {
    id: c.id,
    status: c.status,
    title: CHECK_TITLE[c.id] ?? humanizeFeishuText(c.title),
    summary: humanizeFeishuText(c.summary),
    steps: c.fix_steps.map(humanizeFeishuText),
    fixLabel: c.fix_label ? humanizeFeishuText(c.fix_label) : null,
    fixUrl: c.fix_url ?? null,
    needsPermission: false,
    raw: [],
  };
  if (c.id === "credentials") {
    out.summary = c.status === "ok" ? "密钥有效" : c.status === "error" ? FEISHU_BAD_SECRET_TEXT : out.summary;
  } else if (c.id === "bot_release" && c.status === "ok") {
    out.summary = "已发布并接通";
  } else if (c.id === "bot_release" && c.status === "error") {
    out.summary = FEISHU_NOT_READY_TEXT;
    out.steps = SCOPE_STEPS;
    out.fixLabel = "打开飞书后台去发布";
  } else if (c.id === "scope_chats" && c.status === "error") {
    // 缺少读群权限要去权限页补齐，和「可用范围」不是同一处
    if (c.summary.includes("im:chat:read")) {
      out.summary = "机器人还没有查看群聊的权限";
      out.steps = PERMISSION_STEPS;
      out.needsPermission = true;
      out.fixLabel = "打开飞书后台补齐权限";
    } else {
      out.summary = FEISHU_NOT_VISIBLE_TEXT;
      out.steps = SCOPE_STEPS;
      out.fixLabel = "打开飞书后台去开放并发布";
    }
  } else if (c.id === "scope_chats" && c.status === "warn" && scope === "personal") {
    out.status = "ok";
    out.summary = "单聊现已可用，还没有加入飞书群（可选）";
    out.steps = [];
    out.fixLabel = null;
    out.fixUrl = null;
  }
  if (out.status === "error" || out.status === "warn") {
    const code = c.error_code ? `错误码：${c.error_code}` : null;
    out.raw = [c.summary, c.detail, code, ...c.fix_steps].filter((s): s is string => Boolean(s && s.trim()));
  }
  return out;
}

export interface FriendlyDoc {
  label: string;
  summary: string;
  steps: string[];
  fixLabel: string;
  raw: string[];
}

/** 把单篇表格 / 文档的检查结果翻译成人话。 */
export function friendlyDoc(d: FeishuDocDiagItem, botName?: string | null): FriendlyDoc {
  const bot = botName?.trim() || "机器人";
  const code = d.error_code ? `错误码：${d.error_code}` : null;
  const raw = d.status === "ok" ? [] : [d.summary, code, ...d.fix_steps].filter((s): s is string => Boolean(s));
  if (d.status === "ok") {
    return { label: "权限正常", summary: humanizeFeishuText(d.summary), steps: [], fixLabel: "", raw };
  }
  if (d.status === "missing_collaborator") {
    return {
      label: "还没加机器人",
      summary: "还没把机器人加进这篇飞书表格",
      steps: [`打开该表格点右上角「··· → 更多 → 添加文档应用」，搜「${bot}」加为可编辑。`],
      fixLabel: "打开这篇表格去添加",
      raw,
    };
  }
  if (d.status === "missing_app_scope") {
    return {
      label: "机器人缺少权限",
      summary: "机器人还没有读取飞书表格和文档的权限",
      steps: PERMISSION_STEPS,
      fixLabel: "打开飞书后台补齐权限",
      raw,
    };
  }
  return {
    label: "读取异常",
    summary: "暂时读不到这篇表格",
    steps: ["确认链接有效、文档没有被删除", `确认已在这篇表格里添加「${bot}」`],
    fixLabel: "打开这篇表格",
    raw,
  };
}

export const DEFAULT_FEISHU_OAUTH_REDIRECT = "http://127.0.0.1:17879/feishu/oauth/callback";

/** 构造飞书 / Lark 开放平台应用「版本管理与发布（可用范围）」直达链接。 */
export function feishuConsoleVersionUrl(brand?: FeishuBrand, appId?: string | null): string {
  const base = brand === "lark" ? "https://open.larksuite.com" : "https://open.feishu.cn";
  const cleanId = (appId ?? "").trim();
  return cleanId ? `${base}/app/${encodeURIComponent(cleanId)}/version` : `${base}/app`;
}

/** 构造飞书 / Lark 开放平台应用「安全设置（重定向 URL）」直达链接。 */
export function feishuConsoleSecurityUrl(brand?: FeishuBrand, appId?: string | null): string {
  const base = brand === "lark" ? "https://open.larksuite.com" : "https://open.feishu.cn";
  const cleanId = (appId ?? "").trim();
  return cleanId ? `${base}/app/${encodeURIComponent(cleanId)}/safe` : `${base}/app`;
}

const AVAILABILITY_ERROR_RE =
  /可用范围|拉群|发消息|未发布|无权限|不在群|availability|visible|not in chat|not in the group|permission|230002|230006|230013|230027|230028|232025|99991672|99991679|99991668|10012/i;

/** 判断飞书错误提示是否疑似由应用「可用范围」未开放或未发布版本引起。 */
export function isFeishuAvailabilityError(text?: string | null): boolean {
  if (!text) return false;
  return AVAILABILITY_ERROR_RE.test(text);
}

/** 剩余时间显示为 mm:ss；已到期返回 null。 */
export function countdownText(expiresAt: number | null | undefined, now: number): string | null {
  const left = Math.ceil(((expiresAt ?? 0) - now) / 1000);
  if (left <= 0) return null;
  return `${String(Math.floor(left / 60)).padStart(2, "0")}:${String(left % 60).padStart(2, "0")}`;
}

/** 旧版团队中心没有对应接口。 */
export const isMissingEndpoint = (msg: string) => msg.includes("404") || msg.includes("Not Found");
