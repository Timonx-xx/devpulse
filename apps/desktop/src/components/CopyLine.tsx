import { toast } from "../store";
import { Icon, type IconName } from "./Icon";

/** 完整显示的路径或地址：放不下时换行，点击复制。 */
export function CopyLine({ icon, label, value }: { icon: IconName; label: string; value: string }) {
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(value);
      toast(`已复制${label}`, value, "success");
    } catch {
      toast("复制失败", "请手动选中文本复制", "warn");
    }
  };
  return (
    <>
      <span className="copyline-l"><Icon name={icon} size={13} />{label}</span>
      <button type="button" className="copyline" title={`${value}\n点击复制`} aria-label={`复制${label}：${value}`} onClick={copy}>
        <code>{value}</code>
        <Icon name="copy" size={12} />
      </button>
    </>
  );
}
