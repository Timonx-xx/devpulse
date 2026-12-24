import { openUrl } from "@tauri-apps/plugin-opener";
import { timeAgo, type BotStatusSnapshot, type FeishuBrand } from "../api";
import { toast, toastError } from "../store";
import { Icon } from "./Icon";

/** 构造飞书 / Lark 开放平台应用「版本管理与发布（可用范围）」直达链接。 */
export function feishuConsoleVersionUrl(brand?: FeishuBrand, appId?: string | null): string {
  const base = brand === "lark" ? "https://open.larksuite.com" : "https://open.feishu.cn";
  const cleanId = (appId ?? "").trim();
  return cleanId ? `${base}/app/${encodeURIComponent(cleanId)}/version` : `${base}/app`;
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
  onCopy?: (text: string, label: string) => void;
}

/**
 * 个人与团队共用的飞书绑定下一步清单 + 拉群/发消息失败可用范围排查提示。
 *
 * 扫码创建的企业自建应用默认「可用范围」仅创建者本人，机器人无法拉入群聊；
 * 本组件在个人与团队两处绑定页保持完全一致的引导步骤、直达链接与报错提示。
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
  onCopy,
}: FeishuBindGuideProps) {
  const consoleUrl = feishuConsoleVersionUrl(brand, appId);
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

  const openConsole = () => {
    openUrl(consoleUrl).catch((e) => toastError(e, `打开${platformLabel}失败`));
  };

  const copyConsole = async () => {
    if (onCopy) {
      onCopy(consoleUrl, `${platformLabel}可用范围直达链接`);
      return;
    }
    try {
      await navigator.clipboard.writeText(consoleUrl);
      toast("已复制", `${platformLabel}可用范围直达链接`, "success");
    } catch (e) {
      toastError(e, "复制链接失败");
    }
  };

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
            <button type="button" className="btn small primary" onClick={openConsole}>
              <Icon name="external" size={13} />前往{platformLabel}修改可用范围
            </button>
            <button type="button" className="btn small" onClick={copyConsole}>
              <Icon name="copy" size={13} />复制直达链接
            </button>
          </div>
        </div>
      )}

      {bound && (
        <div className={"feishu-next-card" + (justBound ? " fresh" : "")}>
          <div className="feishu-next-h">
            <Icon name="checkCircle" size={15} />
            <b>{justBound ? "绑定成功 · 下一步清单" : "绑定完成 · 下一步清单"}</b>
            <span className={"pill " + (justBound ? "team-st-ok" : "team-st-warn")}>
              {justBound ? "已绑定，请将机器人添加到群聊" : "扫码应用默认仅创建者可用"}
            </span>
          </div>
          <p className="feishu-next-lead">
            请先将群成员加入应用的<b>可用范围</b>，再添加机器人。
          </p>
          <ol className="feishu-next-steps">
            <li>
              <div className="feishu-step-title">
                <b>设置应用可用范围并发布</b>
                {scope === "team" && !isAdmin && <span className="pill">需管理员操作</span>}
              </div>
              <p className="feishu-step-desc">
                在「版本管理与发布」创建版本，选择全部成员或指定部门和成员后发布。
              </p>
              <div className="feishu-guide-actions">
                <button type="button" className="btn small primary" onClick={openConsole}>
                  <Icon name="external" size={13} />打开{platformLabel}修改可用范围
                </button>
                <button type="button" className="btn small" onClick={copyConsole}>
                  <Icon name="copy" size={13} />复制直达链接
                </button>
                <code className="feishu-url-inline" title={consoleUrl}>{consoleUrl}</code>
              </div>
            </li>
            <li>
              <div className="feishu-step-title">
                <b>把机器人拉入群</b>
              </div>
              <p className="feishu-step-desc">
                在目标群的「群设置 → 群机器人 → 添加机器人」中添加「{botLabel}」。
              </p>
            </li>
            <li>
              <div className="feishu-step-title">
                <b>在群里 @机器人 测试</b>
              </div>
              <p className="feishu-step-desc">
                {scope === "team"
                  ? `在群里发送「@${botLabel} #项目名 提单 问题描述」或「@${botLabel} /help」测试。`
                  : `在群里发送「@${botLabel} /help」，收到回复即可使用。`}
              </p>
            </li>
          </ol>
          <div className="feishu-next-foot">
            <Icon name="alert" size={13} />
            <span>
              若拉群失败、搜不到机器人或发消息报错，多半是<b>可用范围未开放</b>或新版本未发布生效，点此{" "}
              <button type="button" className="link" onClick={openConsole}>
                前往{platformLabel}检查并发布版本
              </button>
              。
            </span>
          </div>
        </div>
      )}
    </div>
  );
}
