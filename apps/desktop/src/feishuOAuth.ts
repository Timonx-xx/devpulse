import { errText } from "./api";

export interface ClassifiedFeishuOAuthError {
  kind: "redirect_20029" | "scope" | "network" | "other";
  title: string;
  detail: string;
  raw: string;
}

/** 飞书浏览器授权失败分类：授权未开启（20029） / 机器人未对本人开放 / 网络异常；title 与 detail 不含内部机制词。 */
export function classifyFeishuOAuthError(rawInput: unknown): ClassifiedFeishuOAuthError {
  const raw = errText(rawInput);
  const low = raw.toLowerCase();
  if (
    low.includes("20029") ||
    low.includes("redirect_uri") ||
    low.includes("redirect url") ||
    raw.includes("重定向")
  ) {
    return {
      kind: "redirect_20029",
      title: "浏览器授权尚未开启",
      detail: "请直接用上方「绑定口令」发给机器人即可完成绑定（无需任何配置）。",
      raw,
    };
  }
  if (
    low.includes("20003") ||
    low.includes("20006") ||
    low.includes("20010") ||
    low.includes("20013") ||
    low.includes("20014") ||
    low.includes("20027") ||
    low.includes("20028") ||
    low.includes("20063") ||
    low.includes("99991672") ||
    low.includes("99991679") ||
    low.includes("access_denied") ||
    low.includes("no permission") ||
    low.includes("availability") ||
    low.includes("visible") ||
    raw.includes("可用范围") ||
    raw.includes("仅创建者") ||
    raw.includes("无权限")
  ) {
    return {
      kind: "scope",
      title: "机器人还没有对你开放",
      detail: "请管理员去飞书后台把「可用范围」改成全部成员或所在部门，并点「发布」，然后再试。",
      raw,
    };
  }
  if (
    low.includes("timeout") ||
    low.includes("timed out") ||
    low.includes("dns") ||
    low.includes("connect") ||
    low.includes("network") ||
    low.includes("tls") ||
    low.includes("reset") ||
    low.includes("502") ||
    low.includes("503") ||
    low.includes("504") ||
    raw.includes("网络") ||
    raw.includes("超时")
  ) {
    return {
      kind: "network",
      title: "网络异常导致授权失败",
      detail: "连接飞书或团队中心超时/中断，请检查本机网络与代理设置后重试，或改用绑定口令完成绑定。",
      raw,
    };
  }
  return {
    kind: "other",
    title: "飞书授权未完成",
    detail: "请重试，或直接用上方「绑定口令」完成绑定。",
    raw,
  };
}
