import { useState } from "react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { timeAgo, type BotStatusSnapshot, type FeishuBrand } from "../api";
import { toast, toastError } from "../store";
import {
  FEISHU_NOT_READY_TEXT,
  FEISHU_NOT_VISIBLE_FIX,
  FEISHU_NOT_VISIBLE_TEXT,
  botRawReasons,
} from "../feishuText";
import { Icon } from "./Icon";
import { RawReason } from "./RawReason";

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
  /** 个人版：机器人已接通且认得主人，单聊可直接使用。 */
  chatReady?: boolean;
  status?: BotStatusSnapshot | null;
  scopeConfirmed?: boolean;
  confirmBusy?: boolean;
  onToggleScopeConfirmed?: (next: boolean) => void;
  onCopy?: (text: string, label: string) => void;
}

/**
 * 绑定后的下一步提示（个人版与团队管理员共用；团队普通成员不渲染本组件）：
 * - 个人版：单聊免配置即可用，仅在想拉群时才展开开放步骤；
 * - 团队版：唯一必做是对成员开放并发布，浏览器授权保留在高级设置，不计入必做；
 * - 发消息 / 拉群被拒或未发布时，单独浮出一张修复卡。
 */
export function FeishuBindGuide({
  scope,
  brand = "feishu",
  appId,
  botName,
  bound,
  justBound = false,
  chatReady = false,
  status,
  scopeConfirmed = false,
  confirmBusy = false,
  onToggleScopeConfirmed,
  onCopy,
}: FeishuBindGuideProps) {
  const [showGroup, setShowGroup] = useState(false);
  const consoleUrl = feishuConsoleVersionUrl(brand, appId);
  const botLabel = botName?.trim() || (scope === "team" ? "团队机器人" : "机器人");

  const sendError = status?.last_send_error?.trim() || "";
  const connReason = status?.reason?.trim() || "";
  const notReady = status?.state === "not_ready";
  const notVisible = isFeishuAvailabilityError(sendError) || isFeishuAvailabilityError(connReason);
  const showAlert = Boolean(sendError) || notReady || notVisible;

  if (!bound && !showAlert) return null;

  const openConsole = () => {
    openUrl(consoleUrl).catch((e) => toastError(e, "打开飞书后台失败"));
  };

  const copyLink = async () => {
    const label = "飞书后台链接";
    if (onCopy) {
      onCopy(consoleUrl, label);
      return;
    }
    try {
      await navigator.clipboard.writeText(consoleUrl);
      toast("已复制", label, "success");
    } catch (e) {
      toastError(e, "复制失败");
    }
  };

  const consoleActions = (primary: boolean) => (
    <>
      <button type="button" className={"btn small" + (primary ? " primary" : "")} onClick={openConsole}>
        <Icon name="external" size={13} />打开飞书后台去开放并发布
      </button>
      <button type="button" className="btn small" onClick={copyLink}>
        <Icon name="copy" size={13} />复制后台链接
      </button>
    </>
  );

  const publishStep = (
    <p className="feishu-step-desc">
      在飞书后台点「创建版本」，把「可用范围」改成全部成员或所在部门，再点「发布」。
    </p>
  );

  const groupStep = (
    <li>
      <div className="feishu-step-title">
        <b>把机器人拉进飞书群</b>
      </div>
      <p className="feishu-step-desc">
        在目标群的「群设置 → 群机器人 → 添加机器人」里添加「{botLabel}」，再发送「@{botLabel} /help」，收到回复即可使用。
      </p>
    </li>
  );

  return (
    <div className="feishu-guide-stack">
      {showAlert && (
        <div className="feishu-scope-alert" role="alert">
          <div className="feishu-scope-alert-h">
            <Icon name="alert" size={15} />
            <b>
              {notReady
                ? FEISHU_NOT_READY_TEXT
                : notVisible
                  ? FEISHU_NOT_VISIBLE_TEXT
                  : "机器人最近一条消息没有发出去"}
            </b>
            {sendError && status?.last_send_error_at && (
              <span className="small muted">{timeAgo(status.last_send_error_at)}</span>
            )}
          </div>
          <p className="feishu-scope-alert-p">
            {notReady || notVisible ? FEISHU_NOT_VISIBLE_FIX : "请先重试一次；仍不行时，检查机器人是否还在群里、是否已在飞书后台发布。"}
          </p>
          <div className="feishu-guide-actions">{consoleActions(true)}</div>
          <RawReason lines={[...new Set([sendError, ...botRawReasons(status)].filter(Boolean))]} />
        </div>
      )}

      {bound && scope === "personal" && (
        <div className={"feishu-next-card" + (justBound ? " fresh" : "")}>
          <div className={"feishu-next-h" + (chatReady ? "" : " todo")}>
            <Icon name={chatReady ? "checkCircle" : "clock"} size={15} />
            <b>{chatReady ? "单聊现已可用" : "机器人已创建，接通并认出你的账号后即可单聊"}</b>
          </div>
          <p className="feishu-next-lead">
            {chatReady
              ? `在飞书里直接给「${botLabel}」发消息就能派活，不需要再做其他设置。`
              : "单聊不需要去飞书后台做任何设置。"}
          </p>
          <div className="feishu-guide-actions">
            <button
              type="button"
              className="btn small"
              aria-expanded={showGroup}
              onClick={() => setShowGroup((v) => !v)}
            >
              {showGroup ? "收起群聊设置" : "想拉进飞书群？"}
            </button>
          </div>
          {showGroup && (
            <ol className="feishu-next-steps">
              <li>
                <div className="feishu-step-title">
                  <b>在飞书后台开放并发布</b>
                </div>
                {publishStep}
                <div className="feishu-guide-actions">{consoleActions(true)}</div>
              </li>
              {groupStep}
            </ol>
          )}
        </div>
      )}

      {bound && scope === "team" && (
        <div className={"feishu-next-card" + (justBound ? " fresh" : "")}>
          <div className={"feishu-next-h" + (scopeConfirmed ? "" : " todo")}>
            <Icon name={scopeConfirmed ? "checkCircle" : "alert"} size={15} />
            <b>{scopeConfirmed ? "团队成员现在可以绑定了" : "还差一步：让同事也能用这个机器人"}</b>
          </div>
          <ol className="feishu-next-steps">
            <li>
              <div className="feishu-step-title">
                <b>对团队成员开放并发布版本</b>
                <span className={"pill " + (scopeConfirmed ? "team-st-ok" : "team-st-warn")}>
                  {scopeConfirmed ? "已完成" : "待完成"}
                </span>
              </div>
              {!scopeConfirmed && (
                <p className="feishu-step-desc">刚创建的机器人只有你本人能看见，开放后同事才能搜到它、把它拉进群。</p>
              )}
              {publishStep}
              <div className="feishu-guide-actions">
                {consoleActions(!scopeConfirmed)}
                {onToggleScopeConfirmed && (
                  <button
                    type="button"
                    className="btn small"
                    disabled={confirmBusy}
                    onClick={() => onToggleScopeConfirmed(!scopeConfirmed)}
                  >
                    {scopeConfirmed ? "改回未发布" : "我已开放并发布"}
                  </button>
                )}
              </div>
            </li>
            {groupStep}
          </ol>
        </div>
      )}
    </div>
  );
}
