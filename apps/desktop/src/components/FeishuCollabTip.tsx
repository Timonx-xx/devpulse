import { toast, toastError } from "../store";
import { Icon } from "./Icon";

/**
 * 关联飞书表格 / 文档前的提示：飞书文档要先把机器人加进去，机器人才读得到。
 * botName 只传飞书里能搜到的真名；不确定时留空，不给可能搜不到的名字。
 */
export function FeishuCollabTip({ botName, fallback = "你的飞书机器人" }: { botName?: string | null; fallback?: string }) {
  const name = botName?.trim() || "";
  const copyName = async () => {
    try {
      await navigator.clipboard.writeText(name);
      toast("已复制", "在飞书「添加文档应用」里粘贴搜索", "success");
    } catch (e) {
      toastError(e, "复制失败");
    }
  };
  return (
    <div className="banner info small" data-testid="feishu-collab-tip">
      <Icon name="link" size={14} />
      <span className="banner-t">
        关联前先把机器人加进去：打开该飞书表格/文档 → 右上角「···」→「更多」→「添加文档应用」→ 搜索添加
        {name ? <>「<b>{name}</b>」</> : fallback}（要自动改状态需选“可编辑”）。
      </span>
      {name && (
        <button type="button" className="btn small" onClick={copyName}>
          <Icon name="copy" size={13} />复制机器人名
        </button>
      )}
    </div>
  );
}
