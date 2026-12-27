import { openUrl } from "@tauri-apps/plugin-opener";
import { timeAgo, type BotStatusSnapshot, type FeishuBrand } from "../api";
import { toast, toastError } from "../store";
import { Icon } from "./Icon";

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

export interface FeishuBindGuideProps {
  scope: "personal" | "team";
  brand?: FeishuBrand;
  appId?: string | null;
  botName?: string | null;
  bound: boolean;
  justBound?: boolean;
  isAdmin?: boolean;
  status?: BotStatusSnapshot | null;
  scopeConfirmed?: boolean;
  oauthRedirectConfirmed?: boolean;
  confirmBusy?: boolean;
  onToggleScopeConfirmed?: (next: boolean) => void;
  onToggleOauthRedirectConfirmed?: (next: boolean) => void;
  onCopy?: (text: string, label: string) => void;
}

/**
 * 个人与团队共用的飞书绑定下一步清单 + 拉群/发消息失败可用范围排查提示。
 *
 * 扫码创建的企业自建应用默认「可用范围」仅创建者本人，且未配置本地 OAuth 重定向 URL；
 * 本组件将「配置可用范围并发布」与「添加重定向 URL http://127.0.0.1:17879/feishu/oauth/callback」
 * 一并列为必做步骤，并支持管理员同步确认状态到 Hub。
 */
export function FeishuBindGuide({
  scope,
  brand = "feishu",
  appId,
  botName,
  bound,
  justBound = false,
  isAdmin = true,
  status,
  scopeConfirmed = false,
  oauthRedirectConfirmed = false,
  confirmBusy = false,
  onToggleScopeConfirmed,
  onToggleOauthRedirectConfirmed,
  onCopy,
}: FeishuBindGuideProps) {
  const consoleUrl = feishuConsoleVersionUrl(brand, appId);
  const securityUrl = feishuConsoleSecurityUrl(brand, appId);
  const platformLabel = brand === "lark" ? "Lark 开放平台" : "飞书开放平台";
  const botLabel = botName?.trim() || (scope === "team" ? "团队机器人" : "机器人");

  const sendError = status?.last_send_error?.trim() || "";
  const connReason = status?.reason?.trim() || "";
  const showAvailabilityAlert =
    Boolean(sendError) ||
    status?.state === "not_ready" ||
    isFeishuAvailabilityError(connReason);
  const alertDetail = sendError || connReason;

  if (!bound && !showAvailabilityAlert) return null;

  const openTarget = (url: string, label: string) => {
    openUrl(url).catch((e) => toastError(e, `打开${label}失败`));
  };

  const copyText = async (text: string, label: string) => {
    if (onCopy) {
      onCopy(text, label);
      return;
    }
    try {
      await navigator.clipboard.writeText(text);
      toast("已复制", label, "success");
    } catch (e) {
      toastError(e, "复制失败");
    }
  };

  const checklistDone = (scopeConfirmed ? 1 : 0) + (oauthRedirectConfirmed ? 1 : 0);

  return (
    <div className="feishu-guide-stack">
      {showAvailabilityAlert && (
        <div className="feishu-scope-alert" role="alert">
          <div className="feishu-scope-alert-h">
            <Icon name="alert" size={15} />
            <b>{sendError ? "发消息/拉群失败 · 疑似应用「可用范围」未开放" : "机器人未就绪 · 疑似应用「可用范围」未开放或未发布版本"}</b>
            {sendError && status?.last_send_error_at && (
              <span className="small muted">{timeAgo(status.last_send_error_at)}</span>
            )}
          </div>
          <p className="feishu-scope-alert-p">
            扫码创建的企业自建应用默认仅创建者本人可用，会导致机器人拉不进群或发消息被拒。请前往{platformLabel}将「可用范围」改为<b>全部成员</b>或<b>指定部门</b>并<b>发布版本</b>，生效后再重试拉群或发消息。
          </p>
          {alertDetail && <div className="feishu-scope-alert-detail">{alertDetail}</div>}
          <div className="feishu-guide-actions">
            <button type="button" className="btn small primary" onClick={() => openTarget(consoleUrl, platformLabel)}>
              <Icon name="external" size={13} />前往{platformLabel}修改可用范围
            </button>
            <button type="button" className="btn small" onClick={() => copyText(consoleUrl, `${platformLabel}可用范围直达链接`)}>
              <Icon name="copy" size={13} />复制直达链接
            </button>
          </div>
        </div>
      )}

      {bound && (
        <div className={"feishu-next-card" + (justBound ? " fresh" : "")}>
          <div className="feishu-next-h">
            <Icon name="checkCircle" size={15} />
            <b>{justBound ? "绑定成功 · 必做完成清单" : "应用配置清单（必做项）"}</b>
            <span className={"pill " + (checklistDone === 2 ? "team-st-ok" : "team-st-warn")}>
              {scope === "team" ? `清单进度 ${checklistDone} / 2` : justBound ? "请完成以下必做配置" : "扫码应用需补全以下配置"}
            </span>
          </div>
          <p className="feishu-next-lead">
            扫码创建的企业自建应用默认仅创建者可用且未配本地 OAuth 回调，请按顺序完成以下必做步骤。
          </p>
          <ol className="feishu-next-steps">
            <li>
              <div className="feishu-step-title">
                <b>必做 1：设置应用可用范围并发布版本</b>
                <span className={"pill " + (scopeConfirmed ? "team-st-ok" : "team-st-warn")}>
                  {scopeConfirmed ? "已确认" : "待确认"}
                </span>
                {scope === "team" && !isAdmin && <span className="pill">需管理员操作</span>}
              </div>
              <p className="feishu-step-desc">
                在「版本管理与发布」创建版本，将可用范围改为全部成员或指定部门后发布（否则其他成员授权和拉群都会失败）。
              </p>
              <div className="feishu-guide-actions">
                <button type="button" className="btn small primary" onClick={() => openTarget(consoleUrl, `${platformLabel}版本管理`)}>
                  <Icon name="external" size={13} />打开{platformLabel}修改可用范围
                </button>
                <button type="button" className="btn small" onClick={() => copyText(consoleUrl, `${platformLabel}可用范围直达链接`)}>
                  <Icon name="copy" size={13} />复制直达链接
                </button>
                {scope === "team" && isAdmin && onToggleScopeConfirmed && (
                  <button
                    type="button"
                    className={"btn small" + (scopeConfirmed ? "" : " primary")}
                    disabled={confirmBusy}
                    onClick={() => onToggleScopeConfirmed(!scopeConfirmed)}
                  >
                    {scopeConfirmed ? "取消已开放标记" : "我已开放并发布"}
                  </button>
                )}
              </div>
            </li>
            <li>
              <div className="feishu-step-title">
                <b>必做 2：添加 OAuth 重定向 URL（启用成员浏览器授权）</b>
                <span className={"pill " + (oauthRedirectConfirmed ? "team-st-ok" : "team-st-warn")}>
                  {oauthRedirectConfirmed ? "已确认可用" : "未确认（成员默认走绑定码）"}
                </span>
                {scope === "team" && !isAdmin && <span className="pill">需管理员操作</span>}
              </div>
              <p className="feishu-step-desc">
                前往{platformLabel}「安全设置 → 重定向 URL」添加以下地址并保存（未配置会导致成员授权遇到 20029 报错）：
              </p>
              <div className="feishu-guide-actions">
                <code className="feishu-url-inline" title={DEFAULT_FEISHU_OAUTH_REDIRECT}>{DEFAULT_FEISHU_OAUTH_REDIRECT}</code>
                <button type="button" className="btn small" onClick={() => copyText(DEFAULT_FEISHU_OAUTH_REDIRECT, "OAuth 重定向 URL")}>
                  <Icon name="copy" size={13} />复制重定向 URL
                </button>
                <button type="button" className="btn small" onClick={() => openTarget(securityUrl, `${platformLabel}安全设置`)}>
                  <Icon name="external" size={13} />直达「安全设置」
                </button>
                {scope === "team" && isAdmin && onToggleOauthRedirectConfirmed && (
                  <button
                    type="button"
                    className={"btn small" + (oauthRedirectConfirmed ? "" : " primary")}
                    disabled={confirmBusy}
                    onClick={() => onToggleOauthRedirectConfirmed(!oauthRedirectConfirmed)}
                  >
                    {oauthRedirectConfirmed ? "取消已配置标记" : "我已配置重定向 URL"}
                  </button>
                )}
              </div>
            </li>
            <li>
              <div className="feishu-step-title">
                <b>把机器人拉入群并 @机器人 测试</b>
              </div>
              <p className="feishu-step-desc">
                在目标群的「群设置 → 群机器人 → 添加机器人」中添加「{botLabel}」，再发送
                {scope === "team"
                  ? `「@${botLabel} #项目名 提单 问题描述」或「@${botLabel} /help」测试。`
                  : `「@${botLabel} /help」，收到回复即可使用。`}
              </p>
            </li>
          </ol>
          <div className="feishu-next-foot">
            <Icon name="alert" size={13} />
            <span>
              若拉群失败、成员授权报权限不足或 20029，多半是<b>可用范围未开放发布</b>或<b>未添加重定向 URL</b>，点此{" "}
              <button type="button" className="link" onClick={() => openTarget(consoleUrl, platformLabel)}>
                前往{platformLabel}核对
              </button>
              。
            </span>
          </div>
        </div>
      )}
    </div>
  );
}
